//! XUser: one local user, signed in, an adult, every privilege granted. Tokens come from Xbox Live, so
//! there are none.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xuser.rs (GPL-3.0-or-later). From the
//! port's C: the gamertag and no token for any address.

use std::ffi::{c_char, c_void};
use std::sync::OnceLock;

use super::{Handle, handle, handle_bytes, note, put, put_string, register, take};
use crate::xasync::{self, XAsyncBlock};
use crate::{HRESULT, sys};

const USER_NOT_FOUND: HRESULT = 0x8924_5104_u32 as i32;
const FAILED_TO_GET_TOKEN: HRESULT = 0x8924_5111_u32 as i32;

/// The player's saves lie in a folder named after it (gamesave.rs `USER_FOLDER`): never change it.
pub const XUID: u64 = 0x0009_0000_0000_0001;
pub const LOCAL_ID: u64 = 1;

const SIGNED_IN: u32 = 0;
const ADULT: u32 = 3;
const DENY_NONE: u32 = 0;
const MODERN_SUFFIX: u32 = 2;

/// The only user; a handle is its address, duplicating and closing are free.
static USER: u8 = 0;

static ADD: u8 = 0;
static RESOLVE: u8 = 0;
static TOKEN: u8 = 0;

/// A classic gamertag has at most this many characters.
const GAMERTAG_MAX: usize = 15;

/// `name` as a classic gamertag: its ASCII letters, digits and spaces, starting with a letter.
pub fn gamertag_from(name: &str) -> String {
    let mut tag = String::new();
    for c in name.chars() {
        if tag.len() == GAMERTAG_MAX {
            break;
        }
        if c.is_ascii_alphabetic() || (!tag.is_empty() && (c.is_ascii_digit() || c == ' ')) {
            tag.push(c);
        }
    }
    tag.truncate(tag.trim_end_matches(' ').len());
    tag
}

/// The first of the names that gives a gamertag.
pub fn gamertag_of(given: Option<String>, account: impl FnOnce() -> Option<String>) -> String {
    const LONGEST: usize = 255;
    let given = given.filter(|name| name.encode_utf16().count() <= LONGEST);
    let tag = |name: Option<String>| name.map(|n| gamertag_from(&n)).filter(|t| !t.is_empty());
    tag(given).or_else(|| tag(account())).unwrap_or_else(|| "Player".into())
}

/// SCARLETT_GAMERTAG, else the Windows account's name.
fn gamertag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        let given = std::env::var_os("SCARLETT_GAMERTAG").map(|v| v.to_string_lossy().into_owned());
        gamertag_of(given, sys::account_name)
    })
}

unsafe fn found(found: bool, out: *mut Handle) -> HRESULT {
    if !found && !out.is_null() {
        return USER_NOT_FOUND;
    }
    // SAFETY: the title's pointer to a handle.
    unsafe { put(out, handle(&USER)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserDuplicateHandle(_user: Handle, out: *mut Handle) -> HRESULT {
    // SAFETY: the title's.
    unsafe { found(true, out) }
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XUserCloseHandle(_user: Handle) {}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XUserCompare(a: Handle, b: Handle) -> i32 {
    i32::from(a != b)
}

/// Any options add the one user, without UI.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserAddAsync(_options: u32, block: *mut XAsyncBlock) -> HRESULT {
    let name = c"XUserAddAsync";
    note(name, "the one offline user");
    xasync::finished(block, &ADD, name, Ok(handle_bytes(&USER)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserAddResult(block: *mut XAsyncBlock, out: *mut Handle) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &ADD, 1, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetLocalId(_user: Handle, out: *mut u64) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, LOCAL_ID) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserFindUserByLocalId(id: u64, out: *mut Handle) -> HRESULT {
    // SAFETY: the title's.
    unsafe { found(id == LOCAL_ID, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetId(_user: Handle, out: *mut u64) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, XUID) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserFindUserById(id: u64, out: *mut Handle) -> HRESULT {
    // SAFETY: the title's.
    unsafe { found(id == XUID, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetIsGuest(_user: Handle, out: *mut bool) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetState(_user: Handle, out: *mut u32) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, SIGNED_IN) }
}

/// The name has no suffix, so the modern suffix is empty and every other component is the name.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetGamertag(
    _user: Handle,
    component: u32,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> HRESULT {
    let text = if component == MODERN_SUFFIX { "" } else { gamertag() };
    // SAFETY: the title's.
    unsafe { put_string(text, size, buffer, used) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetAgeGroup(_user: Handle, out: *mut u32) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, ADULT) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserCheckPrivilege(
    _user: Handle,
    _options: u32,
    _privilege: u32,
    has: *mut bool,
    reason: *mut u32,
) -> HRESULT {
    // SAFETY: the title's; the reason is optional.
    unsafe {
        let hr = put(has, true);
        if hr >= 0 && !reason.is_null() {
            reason.write(DENY_NONE);
        }
        hr
    }
}

/// Nothing to resolve: every privilege is granted.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserResolvePrivilegeWithUiAsync(
    _user: Handle,
    _options: u32,
    _privilege: u32,
    block: *mut XAsyncBlock,
) -> HRESULT {
    xasync::finished(block, &RESOLVE, c"XUserResolvePrivilegeWithUiAsync", Ok(Vec::new()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserResolvePrivilegeWithUiResult(block: *mut XAsyncBlock) -> HRESULT {
    // SAFETY: the title's; there is no answer to copy.
    unsafe { take::<u8>(block, &RESOLVE, 0, std::ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetTokenAndSignatureAsync(
    _user: Handle,
    _options: u32,
    _method: *const c_char,
    _url: *const c_char,
    _header_count: usize,
    _headers: *const c_void,
    _body_size: usize,
    _body: *const c_void,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let name = c"XUserGetTokenAndSignatureAsync";
    note(name, "no tokens offline");
    xasync::finished(block, &TOKEN, name, Err(FAILED_TO_GET_TOKEN))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetTokenAndSignatureResultSize(
    block: *mut XAsyncBlock,
    size: *mut usize,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { xasync::result_size(block, size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserGetTokenAndSignatureResult(
    block: *mut XAsyncBlock,
    size: usize,
    buffer: *mut c_void,
    data: *mut *mut c_void,
    used: *mut usize,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe {
        let hr = xasync::result(block, &TOKEN, size, buffer, used);
        if hr >= 0 && !data.is_null() {
            data.write(buffer);
        }
        hr
    }
}

/// The user never changes, so the callback is never called.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XUserRegisterForChangeEvent(
    _queue: *mut c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    token: *mut u64,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { register(token) }
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XUserUnregisterForChangeEvent(_token: u64, _wait: bool) -> bool {
    true
}
