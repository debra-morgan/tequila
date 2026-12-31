//! The title's XCurl natively, on the port's own functions: it is set up, transfers are made and
//! refused, and all of it is cleaned up. No socket is ever opened: http.rs has none.
//!
//! The refusal comes before WinHTTP. XCurl first asks the runtime for the console's TLS settings for the
//! URL, whatever its scheme. There are none here (src/xnetworking.rs), which it reports as a
//! certificate problem.
#![cfg(target_os = "linux")]

mod common;

use std::ffi::{CStr, c_char, c_int, c_void};

type Easy = *mut c_void;

const CURL_GLOBAL_ALL: i32 = 3;
const CURLOPT_URL: c_int = 10002;
const CURLINFO_RESPONSE_CODE: c_int = 0x20_0002;
const CURLE_OK: c_int = 0;
const CURLE_SSL_CERTPROBLEM: c_int = 58;

fn requests(curl: usize) {
    // `setopt` and `getinfo` are variadic, which for one pointer is the same call.
    exports_of! { curl;
        curl_global_init(i32) -> c_int;
        curl_version() -> *const c_char;
        curl_easy_init() -> Easy;
        curl_easy_setopt(Easy, c_int, *const c_char) -> c_int;
        curl_easy_perform(Easy) -> c_int;
        curl_easy_getinfo(Easy, c_int, *mut i32) -> c_int;
        curl_easy_cleanup(Easy);
        curl_global_cleanup();
    }
    // SAFETY: strings are NUL-terminated, the rest are the library's handles and a live local.
    unsafe {
        assert_eq!(curl_global_init(CURL_GLOBAL_ALL), CURLE_OK, "curl_global_init");
        eprintln!("XCurl {}", CStr::from_ptr(curl_version()).to_string_lossy());
        for url in [c"http://127.0.0.1:9/", c"https://example.invalid/a?b=c"] {
            let easy = curl_easy_init();
            assert!(!easy.is_null());
            assert_eq!(curl_easy_setopt(easy, CURLOPT_URL, url.as_ptr()), CURLE_OK);
            assert_eq!(curl_easy_perform(easy), CURLE_SSL_CERTPROBLEM, "{url:?}");
            let mut status = 1;
            assert_eq!((curl_easy_getinfo(easy, CURLINFO_RESPONSE_CODE, &mut status), status), (CURLE_OK, 0));
            curl_easy_cleanup(easy);
        }
        curl_global_cleanup();
    }
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its XCurl"]
fn transfers_are_refused_and_everything_is_cleaned_up() {
    common::with_title_dll("XCurl.dll", requests);
}
