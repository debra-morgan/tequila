//! `getenv` over the variables yeet_kernel32 keeps for the process.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char};
use std::ptr::null;
use std::sync::{LazyLock, Mutex};

use crate::error::refuse;
use crate::locked;
use crate::text::narrow_string;

/// The text of `name`'s value, the same as long as the value is. What was given out once stays
/// valid: Windows gives a pointer into the environment, which callers keep.
fn text_of(name: &str) -> Option<&'static CStr> {
    static GIVEN: LazyLock<Mutex<HashMap<String, &'static CStr>>> = LazyLock::new(Mutex::default);
    let value = CString::new(yeet_kernel32::variable(name)?).ok()?;
    let mut given = locked(&GIVEN);
    match given.get(name) {
        Some(&text) if *text == *value => Some(text),
        _ => {
            let text: &'static CStr = Box::leak(value.into_boxed_c_str());
            given.insert(name.to_owned(), text);
            Some(text)
        }
    }
}

/// # Safety
/// `name` is null or NUL-terminated.
unsafe extern "win64" fn getenv(name: *const c_char) -> *const c_char {
    // SAFETY: the caller's promise.
    let Some(name) = (unsafe { narrow_string(name) }) else {
        return refuse(libc::EINVAL, null());
    };
    text_of(&name).map_or(null(), CStr::as_ptr)
}

pub(crate) fn export(name: &str) -> Option<usize> {
    resolve_exports! { name; getenv; }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_keeps_its_place_until_it_changes() {
        // SAFETY: NUL-terminated names, and texts that stay.
        unsafe {
            assert!(getenv(c"YEET_NOT_SET".as_ptr()).is_null());
            yeet_kernel32::set_variable("YEET_GETENV", Some("one"));
            let first = getenv(c"yeet_getenv".as_ptr());
            assert_eq!((CStr::from_ptr(first), getenv(c"yeet_getenv".as_ptr())), (c"one", first));
            yeet_kernel32::set_variable("YEET_GETENV", Some("two"));
            assert_eq!((CStr::from_ptr(getenv(c"yeet_getenv".as_ptr())), CStr::from_ptr(first)), (c"two", c"one"));
        }
    }
}
