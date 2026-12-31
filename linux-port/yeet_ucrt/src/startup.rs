//! Start-up and exit: initializer tables, functions to run at exit, `exit`.

use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicI32, AtomicPtr};
use std::sync::{LazyLock, Mutex};

use crate::{locked, stdio};

type Initializer = unsafe extern "win64" fn();
type InitializerE = unsafe extern "win64" fn() -> c_int;

/// # Safety
/// `first` to `last` is a table of functions or nulls that may be called.
unsafe extern "win64" fn _initterm(first: *const Option<Initializer>, last: *const Option<Initializer>) {
    let mut at = first;
    while at < last {
        // SAFETY: inside the caller's table.
        unsafe {
            if let Some(f) = *at {
                f();
            }
            at = at.add(1);
        }
    }
}

/// Stops at the first that fails, and answers its code.
///
/// # Safety
/// As [`_initterm`].
unsafe extern "win64" fn _initterm_e(first: *const Option<InitializerE>, last: *const Option<InitializerE>) -> c_int {
    let mut at = first;
    while at < last {
        // SAFETY: inside the caller's table.
        unsafe {
            if let Some(f) = *at {
                let code = f();
                if code != 0 {
                    return code;
                }
            }
            at = at.add(1);
        }
    }
    0
}

/// A DLL's own list of functions to run when it goes. The memory is the DLL's.
#[repr(C)]
struct OnexitTable {
    first: *mut usize,
    last: *mut usize,
    end: *mut usize,
}

/// Of all tables: a DLL's is only used through here.
static ONEXIT_LOCK: Mutex<()> = Mutex::new(());

/// # Safety
/// `table` is null or a table, zeroed or in use.
unsafe extern "win64" fn _initialize_onexit_table(table: *mut OnexitTable) -> c_int {
    if table.is_null() {
        return -1;
    }
    let _held = locked(&ONEXIT_LOCK);
    // SAFETY: not null; the caller's promise.
    unsafe {
        // As on Windows, one in use stays.
        if (*table).first == (*table).end {
            table.write(OnexitTable { first: null_mut(), last: null_mut(), end: null_mut() });
        }
    }
    0
}

/// # Safety
/// `table` is null or one that [`_initialize_onexit_table`] set up; `func` may be called when it runs.
unsafe extern "win64" fn _register_onexit_function(table: *mut OnexitTable, func: Option<InitializerE>) -> c_int {
    let (Some(func), false) = (func, table.is_null()) else {
        return -1;
    };
    let _held = locked(&ONEXIT_LOCK);
    // SAFETY: the caller's table; `first` is null or this function's allocation of `end - first`
    // entries, `last - first` of them used.
    unsafe {
        let t = &mut *table;
        let (used, room) = if t.first.is_null() {
            (0, 0)
        } else {
            (t.last.offset_from_unsigned(t.first), t.end.offset_from_unsigned(t.first))
        };
        if used == room {
            let grown = (room * 2).max(32);
            let first = libc::realloc(t.first.cast(), grown * size_of::<usize>()).cast::<usize>();
            if first.is_null() {
                return -1;
            }
            t.first = first;
            t.last = first.add(used);
            t.end = first.add(grown);
        }
        t.last.write(func as usize);
        t.last = t.last.add(1);
    }
    0
}

/// Runs them last to first, and also what they register meanwhile.
///
/// # Safety
/// As [`_register_onexit_function`].
unsafe extern "win64" fn _execute_onexit_table(table: *mut OnexitTable) -> c_int {
    if table.is_null() {
        return -1;
    }
    loop {
        let func = {
            let _held = locked(&ONEXIT_LOCK);
            // SAFETY: as in `_register_onexit_function`.
            unsafe {
                let t = &mut *table;
                if t.first == t.last {
                    libc::free(t.first.cast());
                    *t = OnexitTable { first: null_mut(), last: null_mut(), end: null_mut() };
                    return 0;
                }
                t.last = t.last.sub(1);
                t.last.read()
            }
        };
        // SAFETY: an entry `_register_onexit_function` wrote.
        let func: InitializerE = unsafe { std::mem::transmute(func) };
        // SAFETY: the caller's promise at registration.
        unsafe { func() };
    }
}

type ExitList = Mutex<Vec<Initializer>>;

static AT_EXIT: ExitList = Mutex::new(Vec::new());
static AT_QUICK_EXIT: ExitList = Mutex::new(Vec::new());

fn register(list: &ExitList, func: Option<Initializer>) -> c_int {
    let Some(func) = func else {
        return -1;
    };
    locked(list).push(func);
    0
}

fn run(list: &ExitList) {
    loop {
        // The lock is not held while it runs: it may register another.
        let Some(func) = locked(list).pop() else {
            return;
        };
        // SAFETY: what the title registered to be called now.
        unsafe { func() };
    }
}

extern "win64" fn _crt_atexit(func: Option<Initializer>) -> c_int {
    register(&AT_EXIT, func)
}

extern "win64" fn _crt_at_quick_exit(func: Option<Initializer>) -> c_int {
    register(&AT_QUICK_EXIT, func)
}

type ThreadExit = unsafe extern "win64" fn(*mut c_void, u32, *mut c_void);

/// Destroys the exe's thread-local objects of the thread that ends the process.
static THREAD_EXIT: Mutex<Option<ThreadExit>> = Mutex::new(None);

extern "win64" fn _register_thread_local_exe_atexit_callback(callback: Option<ThreadExit>) {
    *locked(&THREAD_EXIT) = callback;
}

/// All of `exit` but the end of the process.
extern "win64" fn _cexit() {
    const DLL_PROCESS_DETACH: u32 = 0;
    let callback = locked(&THREAD_EXIT).take();
    if let Some(callback) = callback {
        // SAFETY: what the exe registered to be called now, as a TLS callback is.
        unsafe { callback(null_mut(), DLL_PROCESS_DETACH, null_mut()) };
    }
    run(&AT_EXIT);
    stdio::flush_all();
}

extern "win64" fn _c_exit() {}

/// The DLLs' DllMain is not called with `DLL_PROCESS_DETACH`: nothing in the port ends that way yet.
extern "win64" fn exit(code: c_int) -> ! {
    _cexit();
    std::process::exit(code)
}

extern "win64" fn quick_exit(code: c_int) -> ! {
    run(&AT_QUICK_EXIT);
    _exit(code)
}

extern "win64" fn _exit(code: c_int) -> ! {
    // SAFETY: ends the process.
    unsafe { libc::_exit(code) }
}

/// `main`'s arguments are split when they are first asked for. Wildcards in them are not expanded, which
/// mode 2 would ask for.
extern "win64" fn _configure_narrow_argv(_mode: c_int) -> c_int {
    0
}

/// Console or window program: where `abort` and `assert` show their text. Here that is stderr for both.
extern "win64" fn _set_app_type(_kind: c_int) {}

/// The handler is asked by the C runtime's math functions to change an error's result. Ours
/// (rust/yeet_win32/src/crt/math.rs) ask nobody, so one has no effect here.
extern "win64" fn __setusermatherr(_handler: *const c_void) {}

/// The length of the program's name in `line`, with the spaces after it.
fn after_program(line: &[u8]) -> usize {
    let mut quoted = false;
    let is_end = |&b: &u8| {
        quoted ^= b == b'"';
        !quoted && b <= b' '
    };
    let name = line.iter().position(is_end).unwrap_or(line.len());
    let spaces = line[name..].iter().take_while(|&&b| b <= b' ').count();
    name + spaces
}

/// The program's name without its quotes, and the arguments, by Windows' rules: `\\"` is a quote, two
/// backslashes before one are one, and `""` inside quotes is a quote.
fn split_arguments(line: &[u8]) -> Vec<Vec<u8>> {
    let (name, mut rest) = line.split_at(after_program(line));
    let mut all = vec![name.trim_ascii_end().iter().copied().filter(|&b| b != b'"').collect()];
    let is_space = |b: u8| matches!(b, b' ' | b'\t');
    while let Some(start) = rest.iter().position(|&b| !is_space(b)) {
        rest = &rest[start..];
        let mut argument = Vec::new();
        let mut quoted = false;
        while let Some(&b) = rest.first()
            && (quoted || !is_space(b))
        {
            let slashes = rest.iter().take_while(|&&b| b == b'\\').count();
            rest = &rest[slashes..];
            let before_quote = rest.first() == Some(&b'"');
            argument.resize(argument.len() + if before_quote { slashes / 2 } else { slashes }, b'\\');
            if !before_quote {
                if slashes == 0 {
                    argument.push(b);
                    rest = &rest[1..];
                }
                continue;
            }
            rest = &rest[1..];
            if slashes % 2 == 1 {
                argument.push(b'"');
            } else if quoted && rest.first() == Some(&b'"') {
                argument.push(b'"');
                rest = &rest[1..];
            } else {
                quoted = !quoted;
            }
        }
        all.push(argument);
    }
    all
}

/// `__argc` and `__argv`, which the title may write.
struct Arguments {
    count: AtomicI32,
    list: AtomicPtr<*mut c_char>,
}

static ARGUMENTS: LazyLock<Arguments> = LazyLock::new(|| {
    let split = split_arguments(yeet_kernel32::command_line().to_bytes());
    let count = AtomicI32::new(split.len() as c_int);
    // For as long as the process: the title keeps the pointers.
    let list = split.into_iter().map(|a| CString::new(a).unwrap_or_default().into_raw()).chain([null_mut()]);
    Arguments { count, list: AtomicPtr::new(list.collect::<Vec<_>>().leak().as_mut_ptr()) }
});

extern "win64" fn __p___argc() -> *mut c_int {
    ARGUMENTS.count.as_ptr()
}

extern "win64" fn __p___argv() -> *mut *mut *mut c_char {
    ARGUMENTS.list.as_ptr()
}

/// The command line after the program's name: `WinMain`'s.
extern "win64" fn _get_narrow_winmain_command_line() -> *const c_char {
    let line = yeet_kernel32::command_line();
    line.to_bytes_with_nul()[after_program(line.to_bytes())..].as_ptr().cast()
}

/// Nothing here reads `_environ`.
extern "win64" fn _initialize_narrow_environment() -> c_int {
    0
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name;
        __p___argc, __p___argv, _initterm, _initterm_e, _initialize_onexit_table, _register_onexit_function,
        _execute_onexit_table, _crt_atexit, _crt_at_quick_exit, _cexit, _c_exit, exit, quick_exit,
        _exit, _configure_narrow_argv, _initialize_narrow_environment, _set_app_type, __setusermatherr,
        _register_thread_local_exe_atexit_callback, _get_narrow_winmain_command_line;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static RAN: AtomicU32 = AtomicU32::new(0);

    fn ran(digit: u32) -> c_int {
        RAN.store(RAN.load(Ordering::Relaxed) * 10 + digit, Ordering::Relaxed);
        0
    }

    #[test]
    fn a_table_runs_backwards_with_what_is_added_meanwhile() {
        static mut TABLE: OnexitTable = OnexitTable { first: null_mut(), last: null_mut(), end: null_mut() };
        extern "win64" fn one() -> c_int {
            ran(1)
        }
        extern "win64" fn two() -> c_int {
            // SAFETY: the test's table, on the test's thread.
            unsafe { _register_onexit_function(&raw mut TABLE, Some(three)) };
            ran(2)
        }
        extern "win64" fn three() -> c_int {
            ran(3)
        }
        // SAFETY: only this test uses the table.
        unsafe {
            let table = &raw mut TABLE;
            assert_eq!(_initialize_onexit_table(table), 0);
            assert_eq!(_register_onexit_function(table, Some(one)), 0);
            assert_eq!(_register_onexit_function(table, Some(two)), 0);
            assert_eq!(_initialize_onexit_table(table), 0, "keeps what is registered");
            assert_eq!(_execute_onexit_table(table), 0);
            assert_eq!(RAN.load(Ordering::Relaxed), 231);
            assert!((*table).first.is_null());
        }
    }

    #[test]
    fn initializers_stop_at_an_error() {
        extern "win64" fn fine() -> c_int {
            0
        }
        extern "win64" fn fails() -> c_int {
            7
        }
        extern "win64" fn never() -> c_int {
            panic!("after the one that failed")
        }
        let table: [Option<InitializerE>; 4] = [Some(fine), None, Some(fails), Some(never)];
        let range = table.as_ptr_range();
        // SAFETY: the table above.
        assert_eq!(unsafe { _initterm_e(range.start, range.end) }, 7);
    }

    #[test]
    fn the_program_name_is_skipped() {
        for (line, rest) in [
            (&b""[..], &b""[..]),
            (b"a.exe", b""),
            (b"a.exe  -x  y ", b"-x  y "),
            (b"\"C:\\a b\\c.exe\" -x", b"-x"),
            (b"\"C:\\a b\"\\c.exe\t\"q r\"", b"\"q r\""),
            (b"\"never closed -x", b""),
        ] {
            assert_eq!(&line[after_program(line)..], rest, "{}", String::from_utf8_lossy(line));
        }
    }

    #[test]
    fn arguments_by_windows_rules() {
        for (line, all) in [
            ("", &[""][..]),
            (r#""C:\a b\t.exe"  -x "q r" "#, &[r"C:\a b\t.exe", "-x", "q r"]),
            (r#"t "a\\" b\c "d\"e" f""g"#, &["t", r"a\", r"b\c", r#"d"e"#, "fg"]),
            (r#"t "a""b c" "" "open x"#, &["t", r#"a"b c"#, "", "open x"]),
        ] {
            let split = split_arguments(line.as_bytes()).into_iter().map(|a| String::from_utf8(a).unwrap());
            assert_eq!(split.collect::<Vec<_>>(), all, "{line}");
        }
        // SAFETY: the list ends with a null.
        unsafe { assert!((*__p___argv()).add(*__p___argc() as usize).read().is_null()) };
    }

    #[test]
    fn the_thread_callback_runs_once_with_process_detach() {
        static CALLS: Mutex<Vec<(usize, u32, usize)>> = Mutex::new(Vec::new());
        extern "win64" fn callback(module: *mut c_void, reason: u32, reserved: *mut c_void) {
            locked(&CALLS).push((module as usize, reason, reserved as usize));
        }
        _register_thread_local_exe_atexit_callback(Some(callback));
        _cexit();
        _cexit();
        assert_eq!(*locked(&CALLS), [(0, 0, 0)]);
    }
}
