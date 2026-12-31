//! XStore without a store: the title itself is fully licensed, no add-on, durable or consumable is
//! owned, and what needs the service fails as the console does when it cannot reach it.
//!
//! Adapted from PengVIn 868b0c8 crates/pengvin-hle/src/modules/xstore.rs (GPL-3.0-or-later). From the
//! port's C: an empty SKU, no licence but the title's, no package.

use std::ffi::{CStr, c_char, c_void};

use super::{Handle, S_OK, handle, handle_bytes, note, put, register, take};
use crate::HRESULT;
use crate::xasync::{self, XAsyncBlock};

const E_ILLEGAL_METHOD_CALL: HRESULT = 0x8000_000E_u32 as i32;
const NO_PACKAGE_IDENTIFIER: HRESULT = 0x8924_5208_u32 as i32;
const NETWORK_ERROR: HRESULT = 0x8924_5301_u32 as i32;

/// Contexts and product queries hold nothing. The one licence handle is for content not owned.
static CONTEXT: u8 = 0;
static QUERY: u8 = 0;
static NOT_OWNED: u8 = 0;

/// Identifies our calls on a block: one per result shape.
static FAILED: u8 = 0;
static QUERY_CALL: u8 = 0;
static LICENSE_CALL: u8 = 0;
static GAME_LICENSE: u8 = 0;

/// `XStoreGameLicense`. The title reads the SKU, the trial id, the expiry and the three flags after
/// `is_active` (FUN_143db4e80).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GameLicense {
    pub sku_store_id: [u8; 18],
    pub is_active: u8,
    pub is_trial_owned_by_this_user: u8,
    pub is_disc_license: u8,
    pub is_trial: u8,
    _pad0: [u8; 2],
    pub trial_seconds_remaining: u32,
    pub trial_unique_id: [u8; 64],
    _pad1: [u8; 4],
    pub expiration: i64,
}
const LICENSE_SIZE: usize = size_of::<GameLicense>();
const _: () = {
    use std::mem::offset_of;
    assert!(LICENSE_SIZE == 104 && align_of::<GameLicense>() == 8);
    assert!(offset_of!(GameLicense, is_active) == 18);
    assert!(offset_of!(GameLicense, is_trial) == 21);
    assert!(offset_of!(GameLicense, trial_seconds_remaining) == 24);
    assert!(offset_of!(GameLicense, trial_unique_id) == 28);
    assert!(offset_of!(GameLicense, expiration) == 96);
};

/// A full, active licence: not a trial, no expiry. The SKU stays empty, as a PC has no store id.
const FULL_GAME: GameLicense = GameLicense {
    sku_store_id: [0; 18],
    is_active: 1,
    is_trial_owned_by_this_user: 0,
    is_disc_license: 0,
    is_trial: 0,
    _pad0: [0; 2],
    trial_seconds_remaining: 0,
    trial_unique_id: [0; 64],
    _pad1: [0; 4],
    expiration: 0,
};

/// `XStorePackageUpdate`.
#[repr(C)]
pub struct PackageUpdate {
    pub package_identifier: [u8; 33],
    pub is_mandatory: u8,
}
const _: () = assert!(size_of::<PackageUpdate>() == 34);

fn offline(block: *mut XAsyncBlock, name: &'static CStr) -> HRESULT {
    note(name, "no store offline");
    xasync::finished(block, &FAILED, name, Err(NETWORK_ERROR))
}

fn not_owned(block: *mut XAsyncBlock, name: &'static CStr) -> HRESULT {
    note(name, "not owned");
    xasync::finished(block, &LICENSE_CALL, name, Ok(handle_bytes(&NOT_OWNED)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreCreateContext(_user: Handle, out: *mut Handle) -> HRESULT {
    // SAFETY: the title's.
    unsafe { put(out, handle(&CONTEXT)) }
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreCloseContextHandle(_context: Handle) {}

// ---- products

/// What the title could sell: the catalogue is on the service.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryAssociatedProductsAsync(
    _context: Handle,
    _kinds: u32,
    _per_page: u32,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreQueryAssociatedProductsAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryAssociatedProductsResult(
    block: *mut XAsyncBlock,
    out: *mut Handle,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &FAILED, 1, out) }
}

/// The user owns no add-ons: an empty query.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryEntitledProductsAsync(
    _context: Handle,
    _kinds: u32,
    _per_page: u32,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let name = c"XStoreQueryEntitledProductsAsync";
    note(name, "no add-ons owned");
    xasync::finished(block, &QUERY_CALL, name, Ok(handle_bytes(&QUERY)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryEntitledProductsResult(
    block: *mut XAsyncBlock,
    out: *mut Handle,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &QUERY_CALL, 1, out) }
}

/// The only query is empty: the callback never runs.
#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreEnumerateProductsQuery(
    _query: Handle,
    _context: *mut c_void,
    _callback: *const c_void,
) -> HRESULT {
    S_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreProductsQueryHasMorePages(_query: Handle) -> bool {
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreProductsQueryNextPageAsync(
    _query: Handle,
    block: *mut XAsyncBlock,
) -> HRESULT {
    xasync::finished(block, &QUERY_CALL, c"XStoreProductsQueryNextPageAsync", Err(E_ILLEGAL_METHOD_CALL))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreProductsQueryNextPageResult(
    block: *mut XAsyncBlock,
    out: *mut Handle,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &QUERY_CALL, 1, out) }
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreCloseProductsQueryHandle(_query: Handle) {}

// ---- licences

/// The title asks only after `online_pc_XStoreQueryPackageIdentifier` knew an add-on's store id
/// (FUN_141d82fe0, FUN_143db5980), which it never does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreAcquireLicenseForPackageAsync(
    _context: Handle,
    _package: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    not_owned(block, c"XStoreAcquireLicenseForPackageAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreAcquireLicenseForPackageResult(
    block: *mut XAsyncBlock,
    out: *mut Handle,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &LICENSE_CALL, 1, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreAcquireLicenseForDurablesAsync(
    _context: Handle,
    _store_id: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    not_owned(block, c"XStoreAcquireLicenseForDurablesAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreAcquireLicenseForDurablesResult(
    block: *mut XAsyncBlock,
    out: *mut Handle,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &LICENSE_CALL, 1, out) }
}

/// The only licence handle is for content not owned.
#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreIsLicenseValid(_license: Handle) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreCloseLicenseHandle(_license: Handle) {}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryGameLicenseAsync(
    _context: Handle,
    block: *mut XAsyncBlock,
) -> HRESULT {
    let name = c"XStoreQueryGameLicenseAsync";
    note(name, "the full game");
    // SAFETY: plain data, its padding is in fields.
    let bytes: [u8; LICENSE_SIZE] = unsafe { std::mem::transmute(FULL_GAME) };
    xasync::finished(block, &GAME_LICENSE, name, Ok(bytes.to_vec()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryGameLicenseResult(
    block: *mut XAsyncBlock,
    out: *mut GameLicense,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &GAME_LICENSE, 1, out) }
}

/// Licences never change offline, so the callbacks never run.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreRegisterLicenseEvent(
    _owner: *mut c_void,
    _queue: *mut c_void,
    _context: *mut c_void,
    _callback: *mut c_void,
    token: *mut u64,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { register(token) }
}

#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreUnregisterLicenseEvent(_owner: *mut c_void, _token: u64, _wait: bool) -> bool {
    true
}

// ---- consumables and the user's store ids

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryConsumableBalanceRemainingAsync(
    _context: Handle,
    _product: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreQueryConsumableBalanceRemainingAsync")
}

/// The answer is `XStoreConsumableResult`, one quantity.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryConsumableBalanceRemainingResult(
    block: *mut XAsyncBlock,
    out: *mut u32,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &FAILED, 1, out) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreReportConsumableFulfillmentAsync(
    _context: Handle,
    _product: *const c_char,
    _quantity: u32,
    _tracking_id: *const c_void,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreReportConsumableFulfillmentAsync")
}

/// The collections id and the purchase id.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreGetUserIdAsync(
    _context: Handle,
    _ticket: *const c_char,
    _publisher_user_id: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreGetUserIdAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreGetUserIdResultSize(block: *mut XAsyncBlock, size: *mut usize) -> HRESULT {
    // SAFETY: the title's.
    unsafe { xasync::result_size(block, size) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreGetUserIdResult(
    block: *mut XAsyncBlock,
    size: usize,
    out: *mut u8,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &FAILED, size, out) }
}

// ---- store pages

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreShowPurchaseUIAsync(
    _context: Handle,
    _store_id: *const c_char,
    _name: *const c_char,
    _json: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreShowPurchaseUIAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreShowRedeemTokenUIAsync(
    _context: Handle,
    _token: *const c_char,
    _allowed: *const *const c_char,
    _allowed_count: usize,
    _disallow_csv: bool,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreShowRedeemTokenUIAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreShowProductPageUIAsync(
    _context: Handle,
    _store_id: *const c_char,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreShowProductPageUIAsync")
}

// ---- packages

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryGameAndDlcPackageUpdatesAsync(
    _context: Handle,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreQueryGameAndDlcPackageUpdatesAsync")
}

/// The count of a call that failed: its status.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreResultCount(block: *mut XAsyncBlock, _count: *mut u32) -> HRESULT {
    // SAFETY: the title's.
    unsafe { xasync::status(block) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreQueryGameAndDlcPackageUpdatesResult(
    block: *mut XAsyncBlock,
    count: u32,
    out: *mut PackageUpdate,
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &FAILED, count as usize, out) }
}

/// Updates, or packages by store id.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreDownloadAndInstallAsync(
    _context: Handle,
    _ids: *const *const c_char,
    _count: usize,
    block: *mut XAsyncBlock,
) -> HRESULT {
    offline(block, c"XStoreDownloadAndInstallAsync")
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreDownloadAndInstallPackageUpdatesResult(block: *mut XAsyncBlock) -> HRESULT {
    // SAFETY: the title's; there is no answer to copy.
    unsafe { take::<u8>(block, &FAILED, 0, std::ptr::null_mut()) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn online_pc_XStoreDownloadAndInstallPackagesResult(
    block: *mut XAsyncBlock,
    count: u32,
    out: *mut [u8; 33],
) -> HRESULT {
    // SAFETY: the title's.
    unsafe { take(block, &FAILED, count as usize, out) }
}

/// No store id has an installed package: the title asks only for add-ons (FUN_141d82fe0,
/// FUN_143db5980), and this error is its "not installed".
#[unsafe(no_mangle)]
pub extern "C" fn online_pc_XStoreQueryPackageIdentifier(
    _store_id: *const c_char,
    _size: usize,
    _out: *mut u8,
) -> HRESULT {
    NO_PACKAGE_IDENTIFIER
}
