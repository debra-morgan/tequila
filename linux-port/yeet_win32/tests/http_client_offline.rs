//! The title's libHttpClient makes a request natively, on the port's own functions: it is set up, a
//! call is made and performed, the port's offline WinHTTP refuses the connection, and all of it is
//! cleaned up. No socket is ever opened: http.rs has none.
#![cfg(target_os = "linux")]

mod common;

use std::ffi::{CStr, c_char, c_void};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

type Hresult = i32;
type Call = *mut c_void;

/// `HRESULT_FROM_WIN32(ERROR_WINHTTP_CANNOT_CONNECT)`: what the game gets.
const CANNOT_CONNECT: Hresult = 0x8007_2EFD_u32 as i32;

#[repr(C)]
struct XAsyncBlock {
    queue: *mut c_void,
    context: *mut c_void,
    callback: Option<unsafe extern "win64" fn(*mut XAsyncBlock)>,
    internal: [u8; 32],
}

unsafe extern "win64" fn finished(block: *mut XAsyncBlock) {
    // A sender of its own: the test may end, with its sender, as soon as it has the message.
    // SAFETY: the block and its context are the test's, which waits for this message.
    let done = unsafe { (*(*block).context.cast::<SyncSender<()>>()).clone() };
    done.send(()).unwrap();
}

/// A block on `queue` that tells `done` when its work is over.
fn block(queue: *mut c_void, done: &SyncSender<()>) -> XAsyncBlock {
    XAsyncBlock {
        queue,
        context: std::ptr::from_ref(done).cast_mut().cast(),
        callback: Some(finished),
        internal: [0; 32],
    }
}

unsafe extern "win64" {
    /// The port's (src/xtask.rs).
    fn XTaskQueueCreate(work: u32, completion: u32, out: *mut *mut c_void) -> Hresult;
    fn XAsyncGetStatus(block: *mut XAsyncBlock, wait: u8) -> Hresult;
    fn XTaskQueueCloseHandle(queue: *mut c_void);
}

/// `XTaskQueueDispatchMode::ThreadPool`.
const THREAD_POOL: u32 = 1;

fn wait(told: &Receiver<()>, what: &str) {
    // The time limit is for a hang only.
    told.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|_| panic!("{what} never finished"));
}

fn requests(client: usize) {
    exports_of! { client;
        HCInitialize(*const c_void) -> Hresult;
        HCGetLibVersion(*mut *const c_char) -> Hresult;
        HCHttpCallCreate(*mut Call) -> Hresult;
        HCHttpCallRequestSetUrl(Call, *const c_char, *const c_char) -> Hresult;
        HCHttpCallRequestSetHeader(Call, *const c_char, *const c_char, u8) -> Hresult;
        HCHttpCallRequestSetRequestBodyString(Call, *const c_char) -> Hresult;
        HCHttpCallRequestSetRetryAllowed(Call, u8) -> Hresult;
        HCHttpCallRequestGetNumHeaders(Call, *mut u32) -> Hresult;
        HCHttpCallPerformAsync(Call, *mut XAsyncBlock) -> Hresult;
        HCHttpCallResponseGetNetworkErrorCode(Call, *mut Hresult, *mut u32) -> Hresult;
        HCHttpCallResponseGetStatusCode(Call, *mut u32) -> Hresult;
        HCHttpCallCloseHandle(Call) -> Hresult;
        HCCleanupAsync(*mut XAsyncBlock) -> Hresult;
    }
    let (done, told) = sync_channel(1);
    // SAFETY: strings are NUL-terminated, the rest are live locals that outlive the work, which is
    // waited for.
    unsafe {
        let mut queue = std::ptr::null_mut();
        assert_eq!(XTaskQueueCreate(THREAD_POOL, THREAD_POOL, &mut queue), 0);
        let mut version = std::ptr::null();
        assert_eq!(HCGetLibVersion(&mut version), 0);
        eprintln!("libHttpClient {}", CStr::from_ptr(version).to_string_lossy());

        assert_eq!(HCInitialize(std::ptr::null()), 0, "HCInitialize");
        // The last names no queue, so it runs on the process queue.
        for (method, url, queue) in [
            (c"GET", c"https://example.invalid/a?b=c", queue),
            (c"POST", c"http://127.0.0.1:9/", queue),
            (c"GET", c"https://example.invalid/", std::ptr::null_mut()),
        ] {
            let mut call = std::ptr::null_mut();
            assert_eq!(HCHttpCallCreate(&mut call), 0);
            assert!(!call.is_null());
            assert_eq!(HCHttpCallRequestSetUrl(call, method.as_ptr(), url.as_ptr()), 0);
            assert_eq!(HCHttpCallRequestSetHeader(call, c"Accept".as_ptr(), c"text/plain".as_ptr(), 1), 0);
            if method == c"POST" {
                assert_eq!(HCHttpCallRequestSetRequestBodyString(call, c"a body".as_ptr()), 0);
            }
            assert_eq!(HCHttpCallRequestSetRetryAllowed(call, 0), 0);
            let mut headers = 0;
            assert_eq!(HCHttpCallRequestGetNumHeaders(call, &mut headers), 0);
            assert!(headers >= 1);

            let mut work = block(queue, &done);
            assert_eq!(HCHttpCallPerformAsync(call, &mut work), 0, "HCHttpCallPerformAsync");
            wait(&told, "the request");
            let (mut error, mut platform, mut status) = (0, 0, 1);
            assert_eq!(HCHttpCallResponseGetNetworkErrorCode(call, &mut error, &mut platform), 0);
            assert_eq!(HCHttpCallResponseGetStatusCode(call, &mut status), 0);
            let result = XAsyncGetStatus(&mut work, 0);
            eprintln!("{url:?}: result {result:#x}, {error:#x}, platform {platform:#x}, status {status}");
            // The refusal is the result of the call. The library fills in the call's own error only
            // for a connection it had.
            assert_eq!((result, error, platform, status), (CANNOT_CONNECT, 0, 0, 0));
            assert_eq!(HCHttpCallCloseHandle(call), 0);
        }
        let mut work = block(queue, &done);
        assert_eq!(HCCleanupAsync(&mut work), 0, "HCCleanupAsync");
        wait(&told, "the clean-up");
        XTaskQueueCloseHandle(queue);
    }
}

#[test]
#[ignore = "set YEET_TITLE_DIR to the title's folder: runs its libHttpClient, msvcp140 and vcruntime140"]
fn a_request_is_refused_and_everything_is_cleaned_up() {
    common::with_title_dll("libHttpClient.GDK.dll", requests);
}
