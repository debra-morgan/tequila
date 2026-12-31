//! The monitor: the one the window is on. Before there is a window there is none.

use yeet_window::Monitor;

use crate::window::window;
use crate::{Bool, ERROR_INVALID_PARAMETER, FALSE, Hwnd, Point, Rect, TRUE, fail};

const ERROR_INVALID_MONITOR_HANDLE: u32 = 1461;

const HANDLE: usize = 0x1_0001;
const NAME: &str = r"\\.\DISPLAY1";

fn monitor() -> Option<Monitor> {
    match window() {
        Some(window) => window.native.monitor(),
        None => connected(),
    }
}

/// Before there is a window (tequila makes its own as large as the screen): the largest mode of the first screen the
/// kernel has as connected. (The first one listed is what the screen prefers, which on a very wide one may be half of it.) Its rate isn't told.
fn connected() -> Option<Monitor> {
    static FIRST: std::sync::OnceLock<Option<Monitor>> = std::sync::OnceLock::new();
    *FIRST.get_or_init(|| {
        let mut screens: Vec<_> = std::fs::read_dir("/sys/class/drm").ok()?.filter_map(|e| Some(e.ok()?.path())).collect();
        screens.sort();
        screens.iter().find_map(|screen| {
            let said = |file| std::fs::read_to_string(screen.join(file)).ok();
            said("status").filter(|status| status.trim() == "connected")?;
            let (width, height) = largest(&said("modes")?)?;
            Some(Monitor { width, height, refresh_mhz: 0 })
        })
    })
}

/// Of the kernel's lines, such as `2560x1440` or `1920x1080i`.
fn largest(modes: &str) -> Option<(u32, u32)> {
    let size = |line: &str| {
        let (width, height) = line.split_once('x')?;
        Some((width.parse().ok()?, height.trim_end_matches('i').parse().ok()?))
    };
    modes.lines().filter_map(size).max_by_key(|&(width, height): &(u32, u32)| u64::from(width) * u64::from(height))
}

#[test]
fn a_screen_is_as_large_as_its_largest_mode() {
    assert_eq!(largest("2560x1440\n5120x1440\n5120x1440\n1920x1080i\n"), Some((5120, 1440)));
    assert_eq!(largest(""), None);
}

extern "win64" fn MonitorFromWindow(_window: Hwnd, _flags: u32) -> usize {
    monitor().map_or(0, |_| HANDLE)
}

extern "win64" fn MonitorFromPoint(_point: Point, _flags: u32) -> usize {
    monitor().map_or(0, |_| HANDLE)
}

type Name = [u16; 32];

fn name() -> Name {
    let mut name = [0; 32];
    for (to, unit) in name.iter_mut().zip(NAME.encode_utf16()) {
        *to = unit;
    }
    name
}

/// `MONITORINFO`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Info {
    size: u32,
    whole: Rect,
    work: Rect,
    flags: u32,
}

/// `MONITORINFOEXW`.
#[repr(C)]
struct InfoEx {
    info: Info,
    name: Name,
}
const _: () = assert!(size_of::<Info>() == 40 && size_of::<InfoEx>() == 104);

/// The work area is the whole monitor: rust/yeet_window itself makes a window fit that is too large.
///
/// # Safety
/// `out` is null or a `MONITORINFO` or `MONITORINFOEXW`, as its size says.
unsafe extern "win64" fn GetMonitorInfoW(handle: usize, out: *mut Info) -> Bool {
    const PRIMARY: u32 = 1;
    let Some(monitor) = monitor().filter(|_| handle == HANDLE) else {
        return fail(ERROR_INVALID_MONITOR_HANDLE, FALSE);
    };
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    let whole = Rect::of((monitor.width, monitor.height));
    // SAFETY: not null; the caller's promise.
    let size = unsafe { (*out).size };
    let info = Info { size, whole, work: whole, flags: PRIMARY };
    if size as usize == size_of::<Info>() {
        // SAFETY: the size of this one.
        unsafe { out.write(info) };
    } else if size as usize == size_of::<InfoEx>() {
        // SAFETY: the size of this one.
        unsafe { out.cast::<InfoEx>().write(InfoEx { info, name: name() }) };
    } else {
        return fail(ERROR_INVALID_PARAMETER, FALSE);
    }
    TRUE
}

/// Asked only where the display's path (below) has no refresh rate, and then nobody knows it.
extern "win64" fn EnumDisplaySettingsW(_device: *const u16, _mode: u32, _out: *mut u8) -> Bool {
    FALSE
}

// ---- the display's path, which has the exact refresh rate. These return their error.

const SUCCESS: i32 = 0;
const INVALID_PARAMETER: i32 = ERROR_INVALID_PARAMETER as i32;
const INSUFFICIENT_BUFFER: i32 = 122;

/// `DISPLAYCONFIG_PATH_INFO`, as its 32-bit parts.
type Path = [u32; 18];
const PATH_REFRESH: usize = 12;
const PATH_AVAILABLE: usize = 15;
const PATH_FLAGS: usize = 17;

/// One path, no modes.
///
/// # Safety
/// The pointers are null or writable.
unsafe extern "win64" fn GetDisplayConfigBufferSizes(_flags: u32, paths: *mut u32, modes: *mut u32) -> i32 {
    if paths.is_null() || modes.is_null() {
        return INVALID_PARAMETER;
    }
    // SAFETY: not null; the caller's promise.
    unsafe {
        paths.write(monitor().is_some().into());
        modes.write(0);
    }
    SUCCESS
}

/// As a fraction; 0/0 if it isn't known.
fn refresh(mhz: u32) -> [u32; 2] {
    match mhz {
        0 => [0, 0],
        _ if mhz.is_multiple_of(1000) => [mhz / 1000, 1],
        _ => [mhz, 1000],
    }
}

/// # Safety
/// The counts are null or writable, and `paths` is null or has room for as many as its count says.
unsafe extern "win64" fn QueryDisplayConfig(
    _flags: u32,
    path_count: *mut u32,
    paths: *mut Path,
    mode_count: *mut u32,
    _modes: *mut u8,
    _topology: *mut u32,
) -> i32 {
    if path_count.is_null() || paths.is_null() || mode_count.is_null() {
        return INVALID_PARAMETER;
    }
    let monitor = monitor();
    // SAFETY: not null; the caller's promise.
    unsafe {
        if monitor.is_some() && path_count.read() == 0 {
            return INSUFFICIENT_BUFFER;
        }
        path_count.write(monitor.is_some().into());
        mode_count.write(0);
        if let Some(monitor) = monitor {
            let mut path = [0; 18];
            path[PATH_REFRESH..][..2].copy_from_slice(&refresh(monitor.refresh_mhz));
            path[PATH_AVAILABLE] = 1;
            path[PATH_FLAGS] = 1; // active
            paths.write(path);
        }
    }
    SUCCESS
}

/// `DISPLAYCONFIG_SOURCE_DEVICE_NAME`.
#[repr(C)]
struct SourceName {
    kind: u32,
    size: u32,
    adapter: [u32; 2],
    id: u32,
    name: Name,
}
const _: () = assert!(size_of::<SourceName>() == 84);

/// The source's name only.
///
/// # Safety
/// `packet` is null or a request of the size it says.
unsafe extern "win64" fn DisplayConfigGetDeviceInfo(packet: *mut SourceName) -> i32 {
    const GET_SOURCE_NAME: u32 = 1;
    if packet.is_null() {
        return INVALID_PARAMETER;
    }
    // SAFETY: not null, with a header; the name is written if the size says there is one.
    unsafe {
        if (*packet).kind != GET_SOURCE_NAME || (*packet).size as usize != size_of::<SourceName>() {
            return INVALID_PARAMETER;
        }
        (*packet).name = name();
    }
    SUCCESS
}

pub(crate) fn export(function: &str) -> Option<usize> {
    functions!(function;
        MonitorFromWindow, MonitorFromPoint, GetMonitorInfoW, EnumDisplaySettingsW, GetDisplayConfigBufferSizes,
        QueryDisplayConfig, DisplayConfigGetDeviceInfo,
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_refresh_rate_is_exact() {
        assert_eq!(super::refresh(60_000), [60, 1]);
        assert_eq!(super::refresh(59_951), [59_951, 1000]);
        assert_eq!(super::refresh(0), [0, 0]);
    }
}
