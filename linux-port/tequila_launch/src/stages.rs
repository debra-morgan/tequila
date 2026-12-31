//! Maps, binds and runs, as far as asked.
//!
//! The order of the calls on the title's main thread is PengVIn's (GPL-3.0-or-later,
//! rust/pengvin/LICENSE, commit 868b0c8), apps/pengvin/src/title.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::convert::Infallible;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::{Context as _, Result, bail, ensure};
use yeet_kernel32::{host_to_win_path, set_command_line, set_default_stack_reserve, set_library_folder, spawn_title_thread};
use yeet_loader::{
    DLL_PROCESS_ATTACH, NativeBindReport, NativeLoadedImage, NativeTitle, NativeTitleDlls, map_native_title_from,
    module_at, module_attached, on_unresolved, run_module_tls_callbacks, serve_module,
};

use crate::answers::{Answers, PORT, kind_of};
use crate::data::DataFolder;
use crate::find_main::find_main;
use crate::hook::Hook;
use crate::stop::on_signals;

/// How far to go. Only `Run` goes past the call of the main function: there the title makes its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Stage {
    /// Map and bind, and name every import without an answer; no code of the title runs.
    Check,
    /// The DLLs' start and the exe's TLS callbacks.
    UntilEntry,
    /// The C runtime's start-up and the constructors, to the call of the main function.
    UntilMain,
    /// All of it: the title runs until it ends itself.
    Run,
}

/// Where port.dll's own code comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortDll {
    /// The Windows port.dll beside the exe, mapped like the title's DLLs.
    Mapped,
    /// Nowhere: calling it ends the process.
    None,
}

#[derive(Clone, Debug)]
pub struct Launch {
    pub stage: Stage,
    /// build/yeet.exe, with the DLLs tools/patch.py wrote beside it.
    pub exe: PathBuf,
    /// The title's folder, for the DLLs that needed no patch.
    pub title: PathBuf,
    /// Where everything the title writes goes, by the drives and folders the port and Windows name. Needed
    /// for [`Stage::Run`]; without it the current folder is a temporary one, and nothing else is set up.
    pub data: Option<PathBuf>,
    /// A `shader-objects` folder of another run, for a data folder that has none yet.
    pub shaders: Option<PathBuf>,
    pub port: PortDll,
    /// Keep the exe's preferred address taken, so that it is relocated.
    pub relocated: bool,
    /// The title's command line after the program's name, as it is.
    pub arguments: String,
}

const REACHED: i32 = 0;
const FAILED: i32 = 1;
/// 2 is a wrong command line.
const MISSING_CALLED: i32 = 3;
const ENDED_EARLY: i32 = 4;

/// What runs now, for a message about the process's end.
static AT: AtomicU8 = AtomicU8::new(0);
const AT_MAIN: u8 = 4;
const PLACES: [&str; 5] = [
    "mapping and binding",
    "the DLLs' start",
    "the exe's TLS callbacks",
    "the exe's start-up code",
    "the main function",
];

fn at(place: u8) {
    AT.store(place, Ordering::Release);
}

fn place() -> &'static str {
    PLACES[usize::from(AT.load(Ordering::Acquire))]
}

/// The process's current folder while title code runs: what it writes by a relative name lands here.
static SCRATCH: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Ends the process without the title's own exit code, which would run half-started.
fn end(code: i32) -> ! {
    if let Some(folder) = SCRATCH.lock().unwrap_or_else(|e| e.into_inner()).take()
        && std::fs::remove_dir(&folder).is_err()
    {
        eprintln!("launch: files were written to {}", folder.display());
    }
    // A closed stdout is no reason to stay.
    let _ = std::io::stdout().flush();
    // SAFETY: ends the process.
    unsafe { libc::_exit(code) }
}

fn where_is(address: usize) -> String {
    match module_at(address) {
        Some((name, base)) => format!("{name}+{:#x}", address - base),
        None => format!("{address:#x}, no mapped image"),
    }
}

/// An import nobody answers was called.
fn missing_called(import: &str, site: usize) -> ! {
    eprintln!("launch: stopped in {}: {import} called, returning to {}", place(), where_is(site));
    eprintln!("launch: {import}: {}", kind_of(import));
    end(MISSING_CALLED)
}

/// Ends the process if the main function hasn't been reached: nothing before it may use `what`.
pub(crate) fn only_after_main(what: &str) {
    if AT.load(Ordering::Acquire) < AT_MAIN {
        eprintln!("launch: stopped in {}: {what} was asked for before the main function", place());
        end(FAILED);
    }
}

/// The title's code called `exit`.
extern "C" fn title_ended(code: c_int, _: *mut c_void) {
    eprintln!("launch: the title ended the process in {}, code {code}", place());
    end(if AT.load(Ordering::Acquire) < AT_MAIN { ENDED_EARLY } else { code })
}

unsafe extern "C" {
    /// glibc's `atexit` that gets the exit code.
    fn on_exit(function: extern "C" fn(c_int, *mut c_void), argument: *mut c_void) -> c_int;
}

type Main = extern "win64" fn(usize, usize, *const c_char, i32) -> i32;

/// The title's main function while [`enter_main`] stands in its place.
static MAIN: Mutex<Option<Hook>> = Mutex::new(None);

/// [`Stage::Run`]: marks that the main function is reached, then calls it.
extern "win64" fn enter_main(instance: usize, previous: usize, command_line: *const c_char, show: i32) -> i32 {
    let hook = MAIN.lock().unwrap_or_else(|e| e.into_inner()).take();
    let main = match hook.context("called twice").and_then(Hook::remove) {
        Ok(main) => main,
        Err(error) => {
            eprintln!("launch: the main function: {error:#}");
            end(FAILED);
        }
    };
    at(AT_MAIN);
    println!("reached        the main function, {}; it runs now", where_is(main));
    // SAFETY: the title's WinMain, its own code back in place.
    let main: Main = unsafe { std::mem::transmute(main) };
    main(instance, previous, command_line, show)
}

/// Stands where the title's main function was.
extern "win64" fn reached_main(instance: usize, _previous: usize, command_line: *const c_char, show: i32) -> i32 {
    at(AT_MAIN);
    let line = if command_line.is_null() {
        "none".to_owned()
    } else {
        // SAFETY: the C runtime's command line, NUL-terminated.
        format!("{:?}", unsafe { CStr::from_ptr(command_line) })
    };
    println!(
        "reached        the main function: instance {} ({instance:#x}), command line {line}, show {show}",
        where_is(instance)
    );
    end(REACHED)
}

/// Holds `address` so that nothing is mapped there.
fn occupy(address: u64) -> Result<()> {
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE;
    // SAFETY: an inaccessible page that replaces nothing, for the life of the process.
    let got = unsafe { libc::mmap(address as *mut _, 4096, libc::PROT_NONE, flags, -1, 0) };
    ensure!(got as u64 == address, "{address:#x} was not free");
    Ok(())
}

fn print_binding(reports: &[(String, NativeBindReport)], names: bool) {
    let mut total = 0;
    for (name, bound) in reports {
        println!(
            "bound          {name}: {} by the port and mapped DLLs, {} by the loader, {} missing",
            bound.first,
            bound.own,
            bound.missing.len()
        );
        for import in bound.missing.iter().filter(|_| names) {
            println!("  missing      {import}: {}", kind_of(import));
        }
        total += bound.missing.len();
    }
    println!("missing        {total} imports without an answer; each stops the process when it is called");
}

fn map(launch: &Launch) -> Result<NativeTitle> {
    let bytes = std::fs::read(&launch.exe).with_context(|| format!("reading {}", launch.exe.display()))?;
    if launch.relocated {
        occupy(yeet_loader::pe::ImageInfo::parse(&bytes)?.image_base)?;
    }
    let beside = launch.exe.parent().unwrap_or(Path::new("."));
    let wanted = |dll: &str| launch.port == PortDll::Mapped || !dll.eq_ignore_ascii_case(PORT);
    // SAFETY: the loader maps where nothing is; the images stay mapped, as `run` leaks them or the
    // process ends.
    let title = unsafe { map_native_title_from(&launch.exe, &bytes, &[beside, &launch.title], &wanted)? };
    ensure!(
        launch.port == PortDll::None || title.dlls.iter().any(|d| d.name.eq_ignore_ascii_case(PORT)),
        "no {PORT} beside {}, or the exe doesn't import it",
        launch.exe.display()
    );
    for image in std::iter::once(&title.main).chain(&title.dlls) {
        println!(
            "mapped         {} at {:#x}, {} KiB{}",
            image.name,
            image.image_base as usize,
            image.size_of_image >> 10,
            if image.image_base as u64 == image.info.image_base { "" } else { ", relocated" }
        );
    }
    Ok(title)
}

/// Runs title code only on a thread of its own, and only past [`Stage::Check`]. Doesn't return when the
/// stage was reached or an import without an answer was called: the process ends, as the title's
/// threads may be in its code.
///
/// # Safety
/// The exe and the DLLs of both folders may run in this process, which has mapped no other title.
pub unsafe fn run(launch: &Launch) -> Result<()> {
    crate::log::to_stderr();
    // (Tequila has folders of its own for what it writes: LARP_DATA_DIR and LARP_CACHE_DIR.)
    let folders = ["LARP_DATA_DIR", "LARP_CACHE_DIR"].iter().all(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    ensure!(
        launch.stage != Stage::Run || launch.data.is_some() || launch.port == PortDll::None && folders,
        "the title doesn't run without a data folder"
    );
    let data = launch.data.as_deref().map(|data| DataFolder::open(data, &launch.exe, &launch.title)).transpose()?;
    if let (Some(data), Some(shaders)) = (&data, &launch.shaders) {
        data.start_shaders_from(shaders)?;
    }
    // Run, the title finds its files beside its exe.
    let launch = &match &data {
        Some(data) => Launch { exe: data.exe.clone(), title: data.package.clone(), ..launch.clone() },
        None => launch.clone(),
    };
    if launch.stage == Stage::Run {
        on_signals(yeet_user32::close, end)?;
        if std::env::var_os("YEET_DEBUGGER").is_some() {
            // Else only a parent process may attach one (Yama's ptrace_scope).
            // SAFETY: a setting of this process; a kernel without Yama refuses it.
            unsafe { libc::prctl(libc::PR_SET_PTRACER, libc::PR_SET_PTRACER_ANY, 0, 0, 0) };
        }
    }
    let title = map(launch)?;
    let base = title.main.image_base as usize;

    let port_mapped = launch.port == PortDll::Mapped;
    let answers: &'static Answers = if port_mapped {
        &Answers { port_mapped: true }
    } else {
        &Answers { port_mapped: false }
    };
    let reports = title.bind(&NativeTitleDlls { inner: answers, dlls: &title.dlls })?;
    print_binding(&reports, launch.stage == Stage::Check);

    if launch.stage >= Stage::UntilMain {
        // SAFETY: the mapped image; nobody writes to it.
        let image = unsafe { std::slice::from_raw_parts(base as *const u8, title.main.size_of_image) };
        let main = find_main(image, &title.main.info)?;
        let run = launch.stage == Stage::Run;
        let ours: Main = if run { enter_main } else { reached_main };
        // SAFETY: a function in the bound image, which isn't protected yet; none of its code has run, and
        // `ours` is a WinMain too.
        let hook = unsafe { Hook::put(base + main, ours as usize) };
        println!("main           {}, {}", where_is(base + main), if run { "to be run" } else { "replaced by the end of this stage" });
        *MAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    // SAFETY: bound above; no title code has run.
    unsafe { title.finish()? };
    if launch.stage == Stage::Check {
        println!("reached        mapped and bound; no title code ran");
        return Ok(());
    }

    on_unresolved(missing_called);
    if !port_mapped {
        // The patched files look the console's runtime up by this name.
        serve_module(PORT);
    }
    crate::answers::serve_modules();
    let beside = launch.exe.parent().unwrap_or(Path::new(".")).to_owned();
    // SAFETY: the caller's promise for the folder; the answers are those the DLLs were bound to.
    ensure!(unsafe { set_library_folder(beside, answers) }, "the library folder was set before");
    if let Some(data) = data {
        data.give_to_title()?;
        for (name, value) in switches() {
            println!("switch         {name}={value}");
        }
        // Another launch may not use the folder while this process lives.
        std::mem::forget(data);
    } else {
        let scratch = std::env::temp_dir().join(format!("yeet-launch-{}", std::process::id()));
        std::fs::create_dir(&scratch).with_context(|| format!("making {}", scratch.display()))?;
        std::env::set_current_dir(&scratch)?;
        *SCRATCH.lock().unwrap_or_else(|e| e.into_inner()) = Some(scratch);
    }
    // SAFETY: a function without conditions.
    ensure!(unsafe { on_exit(title_ended, std::ptr::null_mut()) } == 0, "on_exit");

    let program = host_to_win_path(&std::path::absolute(&launch.exe)?);
    let line = format!("\"{program}\" {}", launch.arguments);
    ensure!(set_command_line(line.trim_end()), "the command line was set before");

    let reserve = usize::try_from(title.main.info.stack_reserve)?;
    set_default_stack_reserve(reserve);
    // The port's Linux code and signal frames use it too, so not less than Linux' own default.
    let stack = reserve.max(8 << 20);
    let stage = launch.stage;
    let started = Started::of(&title);
    // Mapped for the rest of the process: any thread may be in its code.
    std::mem::forget(title);
    let main = spawn_title_thread("title main", stack, move || -> Infallible {
        let Err(error) = start(&started, stage);
        eprintln!("launch: stopped in {}: {error:#}", place());
        end(FAILED)
    })?;
    match main.join() {
        Ok(Err(code)) => eprintln!("launch: the title's main thread called ExitThread({code}) in {}", place()),
        Ok(Ok(never)) => match never {},
        Err(_) => eprintln!("launch: the port panicked in {}", place()),
    }
    end(FAILED)
}

/// The port's own switches, which the title gets from the launcher's environment as they are.
fn switches() -> Vec<(String, String)> {
    let text = |s: std::ffi::OsString| s.to_string_lossy().into_owned();
    let mut all: Vec<_> = std::env::vars_os().map(|(name, value)| (text(name), text(value))).collect();
    all.retain(|(name, _)| ["SCARLETT_", "PORT_", "LARP_"].iter().any(|p| name.starts_with(p)));
    all.sort();
    all
}

/// What starting the mapped images takes.
struct Started {
    /// Name, base and entry point (0: none), each after those it needs.
    dlls: Vec<(String, usize, usize)>,
    base: usize,
    entry: usize,
    callbacks: usize,
}

impl Started {
    fn of(title: &NativeTitle) -> Self {
        let entry = |image: &NativeLoadedImage| match image.info.entry_rva {
            0 => 0,
            rva => image.image_base as usize + rva as usize,
        };
        Self {
            dlls: title.dlls.iter().map(|d| (d.name.clone(), d.image_base as usize, entry(d))).collect(),
            base: title.main.image_base as usize,
            entry: entry(&title.main),
            callbacks: title.main.info.tls.as_ref().map_or(0, |tls| tls.callback_rvas.len()),
        }
    }
}

/// On the title's main thread.
fn start(title: &Started, stage: Stage) -> Result<Infallible> {
    at(1);
    for &(ref name, base, entry) in &title.dlls {
        run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
        if entry != 0 {
            // SAFETY: the DLL's entry point, its imports bound; `reserved` is not null for a DLL that comes
            // with the exe.
            let dll_main: extern "win64" fn(usize, u32, usize) -> i32 = unsafe { std::mem::transmute(entry) };
            if dll_main(base, DLL_PROCESS_ATTACH, 1) == 0 {
                bail!("{name}'s DllMain refused");
            }
        }
        module_attached(base);
        println!("started        {name}");
    }

    at(2);
    let &Started { base, entry, callbacks, .. } = title;
    run_module_tls_callbacks(base, DLL_PROCESS_ATTACH);
    module_attached(base);
    ensure!(entry != 0, "the exe has no entry point");
    println!("reached        the entry point, {}: {callbacks} TLS callbacks ran", where_is(entry));
    if stage < Stage::UntilMain {
        end(REACHED);
    }

    at(3);
    // SAFETY: the exe's entry point, its imports bound; this thread has a TEB.
    let start: extern "win64" fn(usize) -> u32 = unsafe { std::mem::transmute(entry) };
    // Windows passes the PEB; the title's entry reads nothing.
    let code = start(0);
    bail!("the start-up code returned {code} and never called the main function")
}
