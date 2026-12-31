//! ```text
//! tequila-linux --check|--until-entry|--until-main [--data <folder>] [--no-port] [--relocated] <tequila.exe> <the title's folder> [-- arguments of the title]
//! tequila-linux --run --data <folder> [--shaders <folder>] [--relocated] <tequila.exe> <the title's folder> [-- arguments of the title]
//! ```
//! `--run` starts the title for real, window and graphics included; the others stop at its main function.
//! Exit codes: 0 the stage was reached, 1 an error, 2 a wrong command line, 3 an import without an
//! answer was called, 4 the title ended the process before
//! its main function. Past it the exit code is the title's own.

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    use tequila_launch::{Launch, PortDll, Stage, run, show_progress};

    let mut stage = None;
    let mut data = None;
    let mut shaders = None;
    let mut port = PortDll::Mapped;
    let mut relocated = false;
    let mut paths = Vec::new();
    let mut understood = true;
    let mut given = std::env::args_os().skip(1);
    while let Some(argument) = given.next() {
        match argument.to_str() {
            Some("--check") if stage.is_none() => stage = Some(Stage::Check),
            Some("--until-entry") if stage.is_none() => stage = Some(Stage::UntilEntry),
            Some("--until-main") if stage.is_none() => stage = Some(Stage::UntilMain),
            Some("--run") if stage.is_none() => stage = Some(Stage::Run),
            Some("--data") if data.is_none() => {
                data = given.next().map(std::path::PathBuf::from);
                understood &= data.is_some();
            }
            Some("--shaders") if shaders.is_none() => {
                shaders = given.next().map(std::path::PathBuf::from);
                understood &= shaders.is_some();
            }
            Some("--") => break,
            Some("--no-port") => port = PortDll::None,
            Some("--relocated") => relocated = true,
            Some(option) if option.starts_with('-') => understood = false,
            _ => paths.push(std::path::PathBuf::from(argument)),
        }
    }
    // Each as it is: what needs quotes brings them.
    let arguments: Vec<String> = given.map(|a| a.to_string_lossy().into_owned()).collect();
    let arguments = arguments.join(" ");
    let runs = stage == Some(Stage::Run);
    understood &= shaders.is_none() || data.is_some();
    understood &= !runs || data.is_some() || port == PortDll::None;
    let (true, Some(stage), Ok([exe, title])) = (understood, stage, <[_; 2]>::try_from(paths)) else {
        eprintln!(
            "usage: tequila-linux --check|--until-entry|--until-main [--data <folder>] [--no-port] [--relocated] \
             <build/tequila.exe> <the title's folder> [-- arguments of the title]\n       \
             tequila-linux --run --no-port (with LARP_GAME_DIR, LARP_DATA_DIR and LARP_CACHE_DIR), or --data <folder for all it writes> \
             [--shaders <a shader-objects folder to start from>] [--relocated] \
             <build/tequila.exe> <the title's folder> [-- arguments of the title]"
        );
        return ExitCode::from(2);
    };
    // SAFETY: no core of a process this large; the limit is ours to lower.
    unsafe { libc::setrlimit(libc::RLIMIT_CORE, &libc::rlimit { rlim_cur: 0, rlim_max: 0 }) };
    if runs {
        // SAFETY: the only thread so far.
        unsafe { show_progress() };
    }
    // SAFETY: the user names the title to run; nothing else is mapped.
    match unsafe { run(&Launch { stage, exe, title, data, shaders, port, relocated, arguments }) } {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("launch: {error:#}");
            ExitCode::FAILURE
        }
    }
}
