//! A display server of the test's own, where nothing of the desktop can be reached: bwrap gives it
//! an empty /run/user and /tmp, a network of its own (X11's abstract sockets), a cleared environment
//! and a /dev without graphics cards. It ends with everything in it when the test does.

use std::path::PathBuf;
use std::process::Command;

pub enum Server {
    /// Xvfb with nothing but itself: no window manager.
    X11,
    /// `kwin_wayland --virtual` with its Xwayland, at this scale.
    Kwin { scale: &'static str },
}

/// KWin's monitor.
pub const SCREEN: (u32, u32) = (1600, 900);
/// Xvfb's; it calls its monitor this size whatever its screen is.
pub const X11_SCREEN: (u32, u32) = (1280, 1024);
/// Set in a session, and nowhere else.
const INSIDE: &str = "YEET_WINDOW_SESSION";

/// False outside a session: a test that would open a window there does nothing.
pub fn inside() -> bool {
    std::env::var_os(INSIDE).is_some()
}

/// A directory that goes with the test.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs a program in a session of its own and gives its output; fails the test if it fails.
pub fn run(server: Server, program: &std::path::Path, arguments: &str) -> String {
    static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("yeet_window-{}-{count}", std::process::id());
    let folder = Folder(std::env::temp_dir().join(name));
    std::fs::create_dir(&folder.0).unwrap();
    let program_line = format!("/tmp/s/program {arguments} > /tmp/s/out 2>&1");
    let (script, scale) = match server {
        Server::X11 => (
            format!(
                "mkfifo /tmp/s/ready
                Xvfb :9 -screen 0 {}x{}x24 -nolisten tcp -displayfd 3 3> /tmp/s/ready &
                read -r display < /tmp/s/ready
                export DISPLAY=:$display
                {program_line}",
                X11_SCREEN.0, X11_SCREEN.1
            ),
            "",
        ),
        Server::Kwin { scale } => (program_line, scale),
    };
    std::fs::write(folder.0.join("script"), script).unwrap();

    let mut command = Command::new("timeout");
    command
        .env_clear()
        .args(["60", "/usr/bin/bwrap", "--die-with-parent"]);
    command.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
    command.args(["--tmpfs", "/run/user", "--tmpfs", "/tmp"]);
    command.args(["--perms", "1777", "--dir", "/tmp/.X11-unix"]);
    command.args(["--perms", "0700", "--dir", "/tmp/run"]);
    command.arg("--bind").arg(&folder.0).arg("/tmp/s");
    command.arg("--ro-bind").arg(program).arg("/tmp/s/program");
    command.args(["--unshare-net", "--unshare-pid", "--unshare-ipc"]);
    for (name, value) in [
        ("PATH", "/usr/bin"),
        ("HOME", "/tmp/s"),
        ("XDG_RUNTIME_DIR", "/tmp/run"),
        ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/none"),
        ("DBUS_SYSTEM_BUS_ADDRESS", "unix:path=/tmp/none"),
        // Mesa's EGL and lavapipe: other vendors' look for their card.
        (
            "__EGL_VENDOR_LIBRARY_FILENAMES",
            "/usr/share/glvnd/egl_vendor.d/50_mesa.json",
        ),
        ("VK_DRIVER_FILES", "/usr/share/vulkan/icd.d/lvp_icd.json"),
        ("VK_LOADER_LAYERS_DISABLE", "~implicit~"),
        // The tests' fake input.
        ("KWIN_WAYLAND_NO_PERMISSION_CHECKS", "1"),
        ("RUST_BACKTRACE", "1"),
        (INSIDE, "1"),
    ] {
        command.args(["--setenv", name, value]);
    }
    if scale.is_empty() {
        command.args(["sh", "/tmp/s/script"]);
    } else {
        // --width and --height count before the scale.
        let units = |pixels: u32| (f64::from(pixels) / scale.parse::<f64>().unwrap()).to_string();
        command.args([
            "kwin_wayland",
            "--virtual",
            "--xwayland",
            "--socket",
            "yeet-test",
        ]);
        command.args(["--width", &units(SCREEN.0), "--height", &units(SCREEN.1)]);
        command.args(["--scale", scale]);
        command.args([
            "--no-lockscreen",
            "--no-global-shortcuts",
            "--no-kactivities",
        ]);
        command.args(["--exit-with-session", "sh /tmp/s/script"]);
    }
    let done = command.output().expect("timeout and bwrap");
    let output = std::fs::read_to_string(folder.0.join("out")).unwrap_or_default();
    assert!(
        done.status.success(),
        "{}\n--- the server:\n{}\n--- the program:\n{output}",
        done.status,
        String::from_utf8_lossy(&done.stderr),
    );
    output
}

/// Runs one ignored test of this same file in a session.
pub fn run_test(server: Server, name: &str) {
    let program = std::env::current_exe().unwrap();
    let output = run(
        server,
        &program,
        &format!("--exact {name} --ignored --nocapture"),
    );
    println!("{output}");
    assert!(
        output.contains("test result: ok. 1 passed"),
        "{name} did not run:\n{output}"
    );
}
