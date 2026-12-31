//! The text entry dialog: the description, an edit box holding the default text, OK and Cancel. Its
//! template is built in memory, as larp's xgameui.rs does.

#[cfg(any(windows, test))]
const EDIT: u16 = 100;
#[cfg(any(windows, test))]
const IDOK: u16 = 1;
#[cfg(any(windows, test))]
const IDCANCEL: u16 = 2;

/// A DLGTEMPLATE and its four items, in the u32s its alignment asks for.
#[cfg(any(windows, test))]
fn template(title: &str, description: &str, initial: &str) -> Vec<u32> {
    // WS_POPUP | WS_CAPTION | WS_SYSMENU | DS_MODALFRAME | DS_CENTER | DS_SETFOREGROUND
    const STYLE: u32 = 0x8000_0000 | 0x00C0_0000 | 0x0008_0000 | 0x80 | 0x800 | 0x200;
    const WS_EX_TOPMOST: u32 = 8;
    const WS_CHILD_VISIBLE: u32 = 0x5000_0000;
    const WS_BORDER: u32 = 0x0080_0000;
    const WS_TABSTOP: u32 = 0x0001_0000;
    const ES_AUTOHSCROLL: u32 = 0x80;
    const BS_DEFPUSHBUTTON: u32 = 1;
    const BUTTON: u16 = 0x80;
    const EDIT_BOX: u16 = 0x81;
    const STATIC: u16 = 0x82;

    fn dword(out: &mut Vec<u16>, value: u32) {
        out.extend([value as u16, (value >> 16) as u16]);
    }
    fn string(out: &mut Vec<u16>, text: &str) {
        out.extend(text.encode_utf16().chain([0]));
    }

    let mut out = Vec::new();
    dword(&mut out, STYLE);
    dword(&mut out, WS_EX_TOPMOST);
    // Four items; x, y, width, height; no menu, the default class.
    out.extend([4, 0, 0, 240, 62, 0, 0]);
    string(&mut out, title);
    let items = [
        (0, [7, 7, 226, 10], 0xffff, STATIC, description),
        (WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL, [7, 20, 226, 12], EDIT, EDIT_BOX, initial),
        (BS_DEFPUSHBUTTON | WS_TABSTOP, [129, 40, 50, 14], IDOK, BUTTON, "OK"),
        (WS_TABSTOP, [183, 40, 50, 14], IDCANCEL, BUTTON, "Cancel"),
    ];
    for (style, place, id, class, caption) in items {
        if out.len() % 2 == 1 {
            out.push(0); // items start on a DWORD
        }
        dword(&mut out, WS_CHILD_VISIBLE | style);
        dword(&mut out, 0);
        out.extend(place);
        out.extend([id, 0xffff, class]);
        string(&mut out, caption);
        out.push(0); // no creation data
    }
    out.chunks(2).map(|w| u32::from(w[0]) | u32::from(*w.get(1).unwrap_or(&0)) << 16).collect()
}

#[cfg(windows)]
pub use win::{ask, close};

/// Without Windows there is no dialog: dismissed.
#[cfg(not(windows))]
pub fn ask(_: &super::Entry) -> Option<Vec<u8>> {
    crate::sys::log("online: no dialog for text entry; dismissed");
    None
}
#[cfg(not(windows))]
pub fn close(_: usize) {}

#[cfg(windows)]
mod win {
    use std::cell::OnceCell;
    use std::ffi::c_void;
    use std::ptr::null;
    use std::sync::atomic::Ordering::SeqCst;

    use super::super::Entry;
    use super::{EDIT, IDCANCEL, IDOK, template};

    /// 0 is no window, as in input/host/win.rs.
    type Hwnd = usize;
    type Proc = unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize;

    const WM_INITDIALOG: u32 = 0x110;
    const WM_COMMAND: u32 = 0x111;
    const EM_SETSEL: u32 = 0xB1;
    const EM_LIMITTEXT: u32 = 0xC5;
    const GWLP_USERDATA: i32 = -21;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn DialogBoxIndirectParamW(
            instance: *mut c_void,
            template: *const u32,
            parent: Hwnd,
            dialog: Proc,
            param: isize,
        ) -> isize;
        fn EndDialog(dialog: Hwnd, result: isize) -> i32;
        fn GetDlgItem(dialog: Hwnd, id: i32) -> Hwnd;
        fn GetWindowLongPtrW(window: Hwnd, index: i32) -> isize;
        fn SetWindowLongPtrW(window: Hwnd, index: i32, value: isize) -> isize;
        fn GetWindowTextLengthW(window: Hwnd) -> i32;
        fn GetWindowTextW(window: Hwnd, text: *mut u16, cap: i32) -> i32;
        fn SendMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize;
        fn PostMessageW(window: Hwnd, message: u32, wparam: usize, lparam: isize) -> i32;
        fn SetFocus(window: Hwnd) -> Hwnd;
    }

    /// What the dialog's procedure works on.
    struct Shown<'a> {
        entry: &'a Entry,
        typed: OnceCell<Vec<u8>>,
    }

    /// Runs the dialog on this thread until it closes.
    pub fn ask(entry: &Entry) -> Option<Vec<u8>> {
        let template = template(&entry.title, &entry.description, &entry.initial);
        let shown = Shown { entry, typed: OnceCell::new() };
        // SAFETY: the template and `shown` outlive the call, which returns once the dialog is gone.
        let answer = unsafe {
            DialogBoxIndirectParamW(
                GetModuleHandleW(null()),
                template.as_ptr(),
                0,
                procedure,
                std::ptr::from_ref(&shown) as isize,
            )
        };
        shown.typed.into_inner().filter(|_| answer == IDOK as isize)
    }

    /// From any thread; 0 is no dialog.
    pub fn close(dialog: Hwnd) {
        if dialog != 0 {
            // SAFETY: a window handle, which may be gone by now.
            unsafe { PostMessageW(dialog, WM_COMMAND, IDCANCEL as usize, 0) };
        }
    }

    /// The edit box's text in UTF-8, with its NUL.
    fn text_of(edit: Hwnd) -> Vec<u8> {
        // SAFETY: the dialog's edit box; the buffer has the length it is given.
        let units = unsafe {
            let len = GetWindowTextLengthW(edit).max(0);
            let mut units = vec![0u16; len as usize + 1];
            let got = GetWindowTextW(edit, units.as_mut_ptr(), len + 1).clamp(0, len);
            units.truncate(got as usize);
            units
        };
        let mut text = String::from_utf16_lossy(&units).into_bytes();
        text.push(0);
        text
    }

    unsafe extern "system" fn procedure(dialog: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
        const HANDLED: isize = 1;
        // SAFETY: the dialog's own handle, on its thread. Its user data is `ask`'s `shown`, set below,
        // null before.
        unsafe {
            let edit = GetDlgItem(dialog, EDIT.into());
            match message {
                WM_INITDIALOG => {
                    SetWindowLongPtrW(dialog, GWLP_USERDATA, lparam);
                    let entry = (*(lparam as *const Shown)).entry;
                    entry.dialog.store(dialog, SeqCst);
                    // A cancel before the store could not find the window.
                    if !entry.is_open() {
                        EndDialog(dialog, IDCANCEL as isize);
                        return HANDLED;
                    }
                    if edit != 0 {
                        SendMessageW(edit, EM_LIMITTEXT, entry.max_length as usize, 0);
                        SendMessageW(edit, EM_SETSEL, 0, -1);
                        SetFocus(edit);
                    }
                    0 // the focus is set
                }
                WM_COMMAND if wparam as u16 == IDOK => {
                    let shown = (GetWindowLongPtrW(dialog, GWLP_USERDATA) as *const Shown).as_ref();
                    if let Some(shown) = shown.filter(|_| edit != 0) {
                        shown.typed.get_or_init(|| text_of(edit));
                    }
                    EndDialog(dialog, IDOK as isize);
                    HANDLED
                }
                WM_COMMAND if wparam as u16 == IDCANCEL => {
                    EndDialog(dialog, IDCANCEL as isize);
                    HANDLED
                }
                _ => 0,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    /// The real dialog, driven as a player would: Wine without a display needs its null graphics driver
    /// (HKCU\Software\Wine\Drivers, Graphics=null).
    #[cfg(windows)]
    #[test]
    fn the_dialog_gives_its_text_or_nothing() {
        use super::super::*;

        #[link(name = "user32")]
        unsafe extern "system" {
            fn SetDlgItemTextW(dialog: usize, id: i32, text: *const u16) -> i32;
            fn SendMessageW(window: usize, message: u32, wparam: usize, lparam: isize) -> isize;
        }
        const WM_COMMAND: u32 = 0x111;

        let asked = |initial: &str, press: Option<(Option<&str>, u16)>| {
            let entry = Arc::new(Entry {
                title: "Title".into(),
                description: "Describe".into(),
                initial: initial.into(),
                max_length: 0x400,
                ask: super::ask,
                dialog: AtomicUsize::new(0),
                state: AtomicU32::new(if press.is_some() { OPEN } else { CANCELLED }),
                typed: OnceLock::new(),
            });
            let shown = Arc::clone(&entry);
            let thread = std::thread::spawn(move || super::ask(&shown));
            if let Some((text, button)) = press {
                while entry.dialog.load(SeqCst) == 0 && !thread.is_finished() {
                    std::thread::yield_now();
                }
                let dialog = entry.dialog.load(SeqCst);
                let text = text.map(crate::sys::wide_nul);
                // SAFETY: the open dialog; these calls wait for its thread.
                unsafe {
                    if let Some(text) = &text {
                        SetDlgItemTextW(dialog, super::EDIT.into(), text.as_ptr());
                    }
                    match button {
                        super::IDOK => _ = SendMessageW(dialog, WM_COMMAND, button.into(), 0),
                        _ => super::close(dialog),
                    }
                }
            }
            thread.join().unwrap()
        };
        assert_eq!(asked("Größe 日本", Some((None, super::IDOK))), Some("Größe 日本\0".into()));
        assert_eq!(asked("a", Some((Some("typed 🚗"), super::IDOK))), Some("typed 🚗\0".into()));
        assert_eq!(asked("a", Some((Some(""), super::IDOK))), Some(vec![0]));
        assert_eq!(asked("a", Some((Some("typed"), super::IDCANCEL))), None);
        // Cancelled before the window was there.
        assert_eq!(asked("a", None), None);
    }

    /// dialog_c.txt: what the port's C built, before it went.
    #[test]
    fn the_template_is_the_c_ones() {
        let mut lines = include_str!("dialog_c.txt").lines();
        for (title, description, initial) in
            [("", "", ""), ("T", "Name:", "a"), ("Tag é", "Your car's name", "Größe 日本 🚗")]
        {
            let words: Vec<String> =
                super::template(title, description, initial).iter().map(|w| format!("{w:08x}")).collect();
            assert_eq!(lines.next(), Some(words.join(" ").as_str()), "{title:?}");
        }
        assert_eq!(lines.next(), None);
    }
}
