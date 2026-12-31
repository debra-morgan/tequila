use std::ffi::c_void;
use std::ptr::{null, null_mut};

use super::store::*;
use super::user::*;
use super::*;
use crate::xgameruntime::E_NOT_SUFFICIENT_BUFFER;

const NETWORK_ERROR: HRESULT = 0x8924_5301_u32 as i32;
const STALE: Handle = 0x1234 as Handle;

fn user() -> Handle {
    let mut out = null();
    // SAFETY: a local to write to.
    assert_eq!(unsafe { online_pc_XUserDuplicateHandle(null(), &mut out) }, S_OK);
    assert!(!out.is_null());
    out
}

/// The player's saves are in the folder of this id: a change loses them.
#[test]
fn the_user_is_the_one_the_saves_belong_to() {
    let (mut id, mut local) = (0, 0);
    // SAFETY: locals to write to.
    unsafe {
        assert_eq!(online_pc_XUserGetId(user(), &mut id), S_OK);
        assert_eq!(online_pc_XUserGetLocalId(user(), &mut local), S_OK);
    }
    assert_eq!((id, local), (0x0009_0000_0000_0001, 1));
    assert_eq!(format!("{id:016x}"), crate::gamesave::USER_FOLDER);
    assert_eq!(crate::gamesave::USER_FOLDER, "0009000000000001");
}

#[test]
fn the_user_is_signed_in_and_unrestricted() {
    let (mut guest, mut state, mut age, mut has, mut reason) = (true, 9, 9, false, 9);
    // SAFETY: locals to write to, or null, which each call answers for.
    unsafe {
        assert_eq!(online_pc_XUserGetIsGuest(user(), &mut guest), S_OK);
        assert_eq!(online_pc_XUserGetState(user(), &mut state), S_OK);
        assert_eq!(online_pc_XUserGetAgeGroup(user(), &mut age), S_OK);
        assert_eq!(online_pc_XUserCheckPrivilege(user(), 0, 254, null_mut(), &mut reason), E_INVALIDARG);
        assert_eq!(reason, 9);
        assert_eq!(online_pc_XUserCheckPrivilege(user(), 0, 254, &mut has, null_mut()), S_OK);
        assert_eq!(online_pc_XUserCheckPrivilege(user(), 0, 254, &mut has, &mut reason), S_OK);
        assert_eq!(online_pc_XUserGetId(user(), null_mut()), E_INVALIDARG);
        assert_eq!(online_pc_XUserGetState(user(), null_mut()), E_INVALIDARG);
    }
    assert_eq!((guest, state, age, has, reason), (false, 0, 3, true, 0));
}

#[test]
fn a_user_is_found_by_its_ids_only() {
    let not_found = 0x8924_5104_u32 as i32;
    let mut out = STALE;
    // SAFETY: a local to write to, or null.
    unsafe {
        assert_eq!(online_pc_XUserFindUserById(XUID + 1, &mut out), not_found);
        assert_eq!(online_pc_XUserFindUserByLocalId(0, &mut out), not_found);
        assert_eq!(out, STALE);
        assert_eq!(online_pc_XUserFindUserById(XUID, &mut out), S_OK);
        assert_eq!(online_pc_XUserCompare(out, user()), 0);
        assert_eq!(online_pc_XUserFindUserByLocalId(LOCAL_ID, &mut out), S_OK);
        assert_eq!(online_pc_XUserCompare(out, user()), 0);
        assert_eq!(online_pc_XUserCompare(out, null()), 1);
        assert_eq!(online_pc_XUserFindUserById(XUID + 1, null_mut()), E_INVALIDARG);
    }
}

#[test]
fn a_name_becomes_a_classic_gamertag() {
    // The same names through the port's C gave the same tags.
    for (name, tag) in [
        ("Player One", "Player One"),
        ("  12Ab 3  ", "Ab 3"),
        ("abcdefghijklmnopqrst", "abcdefghijklmno"),
        ("abcdefghijklmn  xyz", "abcdefghijklmn"),
        ("J\u{f6}rg_\u{65e5}-7", "Jrg7"),
        ("1234", ""),
        ("", ""),
    ] {
        assert_eq!(gamertag_from(name), tag, "{name:?}");
    }
    let account = || Some("account".to_owned());
    assert_eq!(gamertag_of(Some("Given".into()), account), "Given");
    assert_eq!(gamertag_of(Some("77".into()), account), "account");
    assert_eq!(gamertag_of(Some("a".repeat(255)), account), "a".repeat(15));
    assert_eq!(gamertag_of(Some("a".repeat(256)), account), "account");
    assert_eq!(gamertag_of(None, || Some("\u{65e5}".into())), "Player");
    assert_eq!(gamertag_of(None, || None), "Player");
}

#[test]
fn a_gamertag_fits_its_buffer_or_is_refused() {
    let (mut buffer, mut used) = ([0xffu8; 0x15], 0);
    // SAFETY: the buffer has the size it is given.
    unsafe {
        assert_eq!(online_pc_XUserGetGamertag(user(), 0, buffer.len(), buffer.as_mut_ptr(), &mut used), S_OK);
        assert!((2..=16).contains(&used) && buffer[used - 1] == 0 && buffer[used] == 0xff);
        assert_eq!(
            online_pc_XUserGetGamertag(user(), 0, used - 1, buffer.as_mut_ptr(), null_mut()),
            E_NOT_SUFFICIENT_BUFFER
        );
        assert_eq!(online_pc_XUserGetGamertag(user(), 0, 99, null_mut(), null_mut()), E_NOT_SUFFICIENT_BUFFER);
        // The modern suffix.
        assert_eq!(online_pc_XUserGetGamertag(user(), 2, 1, buffer.as_mut_ptr(), &mut used), S_OK);
        assert_eq!((used, buffer[0]), (1, 0));
    }
}

#[test]
fn the_user_is_added_through_the_async_call() {
    let (mut block, mut out) = (XAsyncBlock::new(), null());
    // SAFETY: this test's block and local.
    unsafe {
        assert_eq!(online_pc_XUserAddAsync(0, null_mut()), E_INVALIDARG);
        assert_eq!(online_pc_XUserAddAsync(0, &mut block), S_OK);
        assert_eq!(block.answer_size(), 8);
        assert_eq!(online_pc_XUserAddResult(&mut block, null_mut()), E_INVALIDARG);
        // Another call's result function does not take this answer.
        assert_eq!(online_pc_XStoreQueryEntitledProductsResult(&mut block, &mut out), E_INVALIDARG);
        assert_eq!(online_pc_XUserAddResult(&mut block, &mut out), S_OK);
        assert_eq!(out, user());
        assert_eq!(online_pc_XUserResolvePrivilegeWithUiAsync(user(), 0, 254, &mut block), S_OK);
        assert_eq!(online_pc_XUserResolvePrivilegeWithUiResult(&mut block), S_OK);
    }
}

#[test]
fn there_are_no_tokens_whatever_the_address() {
    let failed = 0x8924_5111_u32 as i32;
    let mut block = XAsyncBlock::new();
    for url in [c"https://achievements.xboxlive.com/users", c"https://example.invalid/"] {
        let (mut size, mut data) = (99, null_mut::<c_void>());
        // SAFETY: this test's block, strings and locals.
        unsafe {
            let (get, none) = (c"GET".as_ptr(), null());
            let hr = online_pc_XUserGetTokenAndSignatureAsync(
                user(), 0, get, url.as_ptr(), 0, none, 0, none, &mut block,
            );
            assert_eq!(hr, S_OK);
            assert_eq!(online_pc_XUserGetTokenAndSignatureResultSize(&mut block, &mut size), failed);
            assert_eq!(size, 0);
            let hr = online_pc_XUserGetTokenAndSignatureResult(&mut block, 0, null_mut(), &mut data, null_mut());
            assert_eq!(hr, failed);
        }
        assert!(data.is_null());
    }
}

#[test]
fn registrations_have_tokens_of_their_own() {
    let (none, mut a, mut b) = (null_mut(), 0, 0);
    // SAFETY: locals to write to, or null.
    unsafe {
        assert_eq!(online_pc_XUserRegisterForChangeEvent(none, none, null(), &mut a), S_OK);
        assert_eq!(online_pc_XStoreRegisterLicenseEvent(none, none, none, none, &mut b), S_OK);
        assert_eq!(online_pc_XUserRegisterForChangeEvent(none, none, null(), null_mut()), E_INVALIDARG);
        assert_eq!(online_pc_XStoreRegisterLicenseEvent(none, none, none, none, null_mut()), E_INVALIDARG);
    }
    assert!(a != 0 && b != 0 && a != b);
    assert!(online_pc_XUserUnregisterForChangeEvent(a, true));
    assert!(online_pc_XStoreUnregisterLicenseEvent(none, b, true));
}

#[test]
fn the_game_is_licensed_in_full() {
    let mut block = XAsyncBlock::new();
    let mut license = [0xffu8; 104];
    // SAFETY: this test's block; the array is as large as the structure.
    unsafe {
        assert_eq!(online_pc_XStoreQueryGameLicenseAsync(null(), &mut block), S_OK);
        let out = (&raw mut license).cast::<GameLicense>();
        assert!(out.is_aligned() || cfg!(target_arch = "x86_64"));
        assert_eq!(online_pc_XStoreQueryGameLicenseResult(&mut block, out), S_OK);
    }
    // isActive and nothing else: no SKU, no trial, no expiry.
    let mut expected = [0; 104];
    expected[18] = 1;
    assert_eq!(license, expected);
}

#[test]
fn nothing_else_is_owned() {
    let (mut block, mut out) = (XAsyncBlock::new(), null());
    // SAFETY: this test's block and local.
    unsafe {
        assert_eq!(online_pc_XStoreQueryEntitledProductsAsync(null(), 0, 25, &mut block), S_OK);
        assert_eq!(online_pc_XStoreQueryEntitledProductsResult(&mut block, &mut out), S_OK);
        assert!(!out.is_null() && !online_pc_XStoreProductsQueryHasMorePages(out));
        assert_eq!(online_pc_XStoreEnumerateProductsQuery(out, null_mut(), null()), S_OK);
        assert_eq!(online_pc_XStoreProductsQueryNextPageAsync(out, &mut block), S_OK);
        let illegal = 0x8000_000E_u32 as i32;
        assert_eq!(online_pc_XStoreProductsQueryNextPageResult(&mut block, &mut out), illegal);

        assert_eq!(online_pc_XStoreAcquireLicenseForPackageAsync(null(), c"id".as_ptr(), &mut block), S_OK);
        assert_eq!(online_pc_XStoreAcquireLicenseForPackageResult(&mut block, &mut out), S_OK);
        assert!(!out.is_null() && !online_pc_XStoreIsLicenseValid(out));
        assert_eq!(online_pc_XStoreAcquireLicenseForDurablesAsync(null(), c"id".as_ptr(), &mut block), S_OK);
        assert_eq!(online_pc_XStoreAcquireLicenseForDurablesResult(&mut block, &mut out), S_OK);
        assert!(!online_pc_XStoreIsLicenseValid(out));

        let mut id = [0u8; 33];
        let hr = online_pc_XStoreQueryPackageIdentifier(c"id".as_ptr(), id.len(), id.as_mut_ptr());
        assert_eq!(hr, 0x8924_5208_u32 as i32);
    }
}

#[test]
fn the_store_cannot_be_reached() {
    type Begin = unsafe fn(*mut XAsyncBlock) -> HRESULT;
    let calls: [Begin; 9] = [
        |b| unsafe { online_pc_XStoreQueryAssociatedProductsAsync(null(), 0, 25, b) },
        |b| unsafe { online_pc_XStoreQueryConsumableBalanceRemainingAsync(null(), null(), b) },
        |b| unsafe { online_pc_XStoreReportConsumableFulfillmentAsync(null(), null(), 1, null(), b) },
        |b| unsafe { online_pc_XStoreGetUserIdAsync(null(), null(), null(), b) },
        |b| unsafe { online_pc_XStoreShowPurchaseUIAsync(null(), null(), null(), null(), b) },
        |b| unsafe { online_pc_XStoreShowRedeemTokenUIAsync(null(), null(), null(), 0, false, b) },
        |b| unsafe { online_pc_XStoreShowProductPageUIAsync(null(), null(), b) },
        |b| unsafe { online_pc_XStoreQueryGameAndDlcPackageUpdatesAsync(null(), b) },
        |b| unsafe { online_pc_XStoreDownloadAndInstallAsync(null(), null(), 0, b) },
    ];
    let mut block = XAsyncBlock::new();
    for (i, begin) in calls.into_iter().enumerate() {
        let (mut count, mut size) = (7, 7);
        // SAFETY: this test's block and locals.
        unsafe {
            assert_eq!(begin(null_mut()), E_INVALIDARG, "{i}");
            assert_eq!(begin(&mut block), S_OK, "{i}");
            assert_eq!(online_pc_XStoreResultCount(&mut block, &mut count), NETWORK_ERROR);
            assert_eq!(online_pc_XStoreGetUserIdResultSize(&mut block, &mut size), NETWORK_ERROR);
            assert_eq!((count, size), (7, 0));
            assert_eq!(online_pc_XStoreDownloadAndInstallPackageUpdatesResult(&mut block), NETWORK_ERROR);
        }
    }
}

#[test]
fn the_handles_are_different_things() {
    let (mut context, mut block) = (null(), XAsyncBlock::new());
    let (mut query, mut license) = (null(), null());
    // SAFETY: this test's block and locals.
    unsafe {
        assert_eq!(online_pc_XStoreCreateContext(user(), &mut context), S_OK);
        assert_eq!(online_pc_XStoreCreateContext(user(), null_mut()), E_INVALIDARG);
        online_pc_XStoreQueryEntitledProductsAsync(context, 0, 25, &mut block);
        online_pc_XStoreQueryEntitledProductsResult(&mut block, &mut query);
        online_pc_XStoreAcquireLicenseForDurablesAsync(context, null(), &mut block);
        online_pc_XStoreAcquireLicenseForDurablesResult(&mut block, &mut license);
    }
    let all = [user(), context, query, license];
    for (i, a) in all.iter().enumerate() {
        assert!(!a.is_null() && !all[i + 1..].contains(a));
    }
}
