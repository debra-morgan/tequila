//! The app life cycle: the title's suspend and constrain routines, who calls them and how the
//! process ends (api-ms-win-core-psm-appnotify, and the life-cycle half of src/window/window_pc.h).
//!
//! The routines run on one worker thread, never on the window's: the title hands a suspend to its
//! main thread and waits for it inside the routine.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/psm.rs; the port's changes, and what is left for a build without Wine,
//! are in rust/pengvin/PORT-CHANGES.md.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use crate::sys::{locked, log};

const ERROR_INVALID_PARAMETER: u32 = 87;

/// How long the routines have at a close. PengVIn gives 4 s; the port has larp's.
const EXIT_DEADLINE: Duration = Duration::from_secs(1);

/// `flag` 1: suspend, or constrain; 0: the way back.
pub type Routine = unsafe extern "win64" fn(flag: u8, context: *mut c_void);

pub type ExitHook = unsafe extern "C" fn();

#[derive(Clone, Copy)]
struct Registration {
    id: usize,
    routine: Routine,
    context: usize,
}

struct List {
    registered: Vec<Registration>,
    /// The calls under way: registration and thread.
    running: Vec<(usize, ThreadId)>,
}

struct Notifications {
    list: Mutex<List>,
    returned: Condvar,
}

impl Notifications {
    const fn new() -> Self {
        let list = List { registered: Vec::new(), running: Vec::new() };
        Self { list: Mutex::new(list), returned: Condvar::new() }
    }

    fn register(
        &self,
        what: &str,
        routine: Option<Routine>,
        context: *mut c_void,
        registration: *mut usize,
    ) -> u32 {
        let Some(routine) = routine else {
            return ERROR_INVALID_PARAMETER;
        };
        if registration.is_null() {
            return ERROR_INVALID_PARAMETER;
        }
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        log(&format!("{what}: registration {id}, routine {:#x}", routine as usize));
        let mut list = locked(&self.list);
        // Under the lock, so the caller has its token before its routine can run.
        // SAFETY: checked non-null; the caller passes room for its registration.
        unsafe { registration.write_unaligned(id) };
        list.registered.push(Registration { id, routine, context: context as usize });
        0
    }

    /// Waits for a call of the routine on another thread to return: its context may be freed next.
    fn unregister(&self, what: &str, registration: usize) {
        let me = std::thread::current().id();
        let mut list = locked(&self.list);
        list.registered.retain(|r| r.id != registration);
        while list.running.iter().any(|&(id, thread)| id == registration && thread != me) {
            list = self.returned.wait(list).unwrap_or_else(|e| e.into_inner());
        }
        drop(list);
        log(&format!("{what}: registration {registration}"));
    }

    /// Calls every routine registered now, in order, but for those unregistered before their turn.
    /// Returns how many it called.
    fn notify(&self, flag: u8) -> usize {
        let me = std::thread::current().id();
        let ids: Vec<usize> = locked(&self.list).registered.iter().map(|r| r.id).collect();
        let mut called = 0;
        for id in ids {
            let mut list = locked(&self.list);
            let current = list.registered.iter().find(|r| r.id == id).copied();
            let Some(Registration { routine, context, .. }) = current else { continue };
            list.running.push((id, me));
            drop(list);
            // SAFETY: a routine the title registered, with its own context.
            unsafe { routine(flag, context as *mut c_void) };
            called += 1;
            locked(&self.list).running.retain(|&call| call != (id, me));
            self.returned.notify_all();
        }
        called
    }
}

enum Request {
    Constrain(u8),
    /// Constrain, then suspend; answers with the routines called.
    Exit(Sender<(usize, usize)>),
}

struct LifeCycle {
    state: Notifications,
    constrained: Notifications,
    worker: Mutex<Option<Sender<Request>>>,
    exiting: AtomicBool,
    exit_hooks: Mutex<Vec<ExitHook>>,
}

static LIFE: LifeCycle = LifeCycle::new();

impl LifeCycle {
    const fn new() -> Self {
        Self {
            state: Notifications::new(),
            constrained: Notifications::new(),
            worker: Mutex::new(None),
            exiting: AtomicBool::new(false),
            exit_hooks: Mutex::new(Vec::new()),
        }
    }

    /// Requests run one after the other, in the order asked.
    fn post(&'static self, request: Request) -> bool {
        let mut worker = locked(&self.worker);
        if worker.is_none() {
            let (requests, inbox) = mpsc::channel();
            if crate::sys::spawn("port: life cycle", move || self.work(inbox)) {
                *worker = Some(requests);
            } else {
                log("no thread to run the life-cycle routines on");
            }
        }
        worker.as_ref().is_some_and(|worker| worker.send(request).is_ok())
    }

    fn work(&self, inbox: Receiver<Request>) {
        for request in inbox {
            match request {
                Request::Constrain(flag) => {
                    self.constrained.notify(flag);
                }
                Request::Exit(done) => {
                    // The console's order. The title's suspend routine waits for a state that only
                    // its constrained routine brings about; called alone it never returns.
                    let called = (self.constrained.notify(1), self.state.notify(1));
                    let _ = done.send(called);
                    return;
                }
            }
        }
    }

    fn on_exit(&self, hook: ExitHook) {
        let mut hooks = locked(&self.exit_hooks);
        if !self.exiting.load(Ordering::SeqCst) {
            hooks.push(hook);
        }
    }

    /// Only the first close counts. `end` ends the process.
    fn request_exit(&'static self, deadline: Duration, end: fn()) {
        if self.exiting.swap(true, Ordering::SeqCst) {
            return;
        }
        let close = move || {
            self.close(deadline);
            end();
        };
        if let Err(e) = std::thread::Builder::new().name("port: exit".into()).spawn(close) {
            log(&format!("no thread to end the title from: {e}"));
            close();
        }
    }

    fn close(&'static self, deadline: Duration) {
        let start = Instant::now();
        let (done, finished) = mpsc::channel();
        let called = if self.post(Request::Exit(done)) {
            finished.recv_timeout(deadline).ok()
        } else {
            None
        };
        let ms = start.elapsed().as_millis();
        log(&match called {
            Some((constrained, state)) => format!(
                "close: title suspended in {ms} ms ({constrained} constrained and {state} state \
                 routines called)"
            ),
            None => format!("close: the title did not finish suspending ({ms} ms); ending it"),
        });
        let hooks = std::mem::take(&mut *locked(&self.exit_hooks));
        for hook in hooks {
            // SAFETY: a hook of the port's own, which takes nothing.
            unsafe { hook() };
        }
    }
}

/// # Safety
/// `registration` is null or writable.
#[unsafe(export_name = "pw32_RegisterAppStateChangeNotification")]
pub unsafe extern "win64" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    LIFE.state.register("RegisterAppStateChangeNotification", routine, context, registration)
}

#[unsafe(export_name = "pw32_UnregisterAppStateChangeNotification")]
pub extern "win64" fn UnregisterAppStateChangeNotification(registration: usize) {
    LIFE.state.unregister("UnregisterAppStateChangeNotification", registration);
}

/// # Safety
/// `registration` is null or writable.
#[unsafe(export_name = "pw32_RegisterAppConstrainedChangeNotification")]
pub unsafe extern "win64" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let what = "RegisterAppConstrainedChangeNotification";
    LIFE.constrained.register(what, routine, context, registration)
}

#[unsafe(export_name = "pw32_UnregisterAppConstrainedChangeNotification")]
pub extern "win64" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    LIFE.constrained.unregister("UnregisterAppConstrainedChangeNotification", registration);
}

// The rest is for the window and the port's own code; contracts in src/window/window_pc.h.

#[unsafe(no_mangle)]
pub extern "C" fn window_pc_notify_constrained(constrained: i32) -> i32 {
    LIFE.post(Request::Constrain((constrained != 0).into())).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn window_pc_request_exit() {
    if !LIFE.exiting.load(Ordering::SeqCst) {
        // The window goes at once; the title draws on, unseen, until it is suspended.
        host::hide_window();
    }
    LIFE.request_exit(EXIT_DEADLINE, host::end_process);
}

#[unsafe(no_mangle)]
pub extern "C" fn window_pc_exiting() -> i32 {
    LIFE.exiting.load(Ordering::SeqCst).into()
}

#[unsafe(no_mangle)]
pub extern "C" fn window_pc_on_exit(hook: Option<ExitHook>) {
    if let Some(hook) = hook {
        LIFE.on_exit(hook);
    }
}

#[cfg(all(windows, not(test)))]
mod host {
    use std::ffi::c_void;

    unsafe extern "C" {
        fn window_pc_hwnd() -> *mut c_void;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn ShowWindowAsync(window: *mut c_void, show: i32) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, code: u32) -> i32;
    }

    pub fn hide_window() {
        const SW_HIDE: i32 = 0;
        // SAFETY: the port's window, or none.
        unsafe {
            let window = window_pc_hwnd();
            if !window.is_null() {
                ShowWindowAsync(window, SW_HIDE);
            }
        }
    }

    /// As the console ends a suspended title. ExitProcess would run DLL clean-up, which can wait
    /// for a lock a title thread holds.
    pub fn end_process() {
        // SAFETY: this process.
        unsafe { TerminateProcess(GetCurrentProcess(), 0) };
    }
}

#[cfg(any(test, not(windows)))]
mod host {
    pub fn hide_window() {}

    pub fn end_process() {
        std::process::exit(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;

    const LONG: Duration = Duration::from_secs(60);

    type Calls = Mutex<Vec<(&'static str, u8)>>;

    unsafe extern "win64" fn first(flag: u8, calls: *mut c_void) {
        // SAFETY: the test's own list.
        locked(unsafe { &*calls.cast::<Calls>() }).push(("first", flag));
    }

    unsafe extern "win64" fn second(flag: u8, calls: *mut c_void) {
        // SAFETY: the test's own list.
        locked(unsafe { &*calls.cast::<Calls>() }).push(("second", flag));
    }

    fn calls() -> &'static Calls {
        Box::leak(Box::default())
    }

    fn life() -> &'static LifeCycle {
        Box::leak(Box::new(LifeCycle::new()))
    }

    fn register(list: &Notifications, routine: Routine, calls: &'static Calls) -> usize {
        let mut token = 0;
        let context = std::ptr::from_ref(calls).cast_mut().cast();
        assert_eq!(list.register("test", Some(routine), context, &mut token), 0);
        assert_ne!(token, 0, "the title takes 0 for none");
        token
    }

    #[test]
    fn bad_arguments_are_refused_and_register_nothing() {
        let list = Notifications::new();
        let mut token = 7;
        assert_eq!(list.register("test", None, null_mut(), &mut token), ERROR_INVALID_PARAMETER);
        assert_eq!(token, 7, "left as it was");
        let refused = list.register("test", Some(first), null_mut(), null_mut());
        assert_eq!(refused, ERROR_INVALID_PARAMETER);
        assert_eq!(list.notify(1), 0);
    }

    #[test]
    fn the_exports_keep_two_lists() {
        let calls = calls();
        let context = std::ptr::from_ref(calls).cast_mut().cast();
        let (mut state, mut constrained) = (0, 0);
        // SAFETY: tokens of ours; the routines take the list.
        unsafe {
            assert_eq!(RegisterAppStateChangeNotification(Some(first), context, &mut state), 0);
            assert_eq!(
                RegisterAppConstrainedChangeNotification(Some(second), context, &mut constrained),
                0
            );
            assert_eq!(
                RegisterAppStateChangeNotification(None, context, &mut state),
                ERROR_INVALID_PARAMETER
            );
        }
        assert_ne!(state, constrained);
        // A token of the other list, none and an unknown one: nothing happens.
        for token in [constrained, 0, usize::MAX] {
            UnregisterAppStateChangeNotification(token);
        }
        assert_eq!((LIFE.state.notify(1), LIFE.constrained.notify(0)), (1, 1));
        assert_eq!(*locked(calls), [("first", 1), ("second", 0)]);
        UnregisterAppStateChangeNotification(state);
        UnregisterAppConstrainedChangeNotification(constrained);
        assert_eq!((LIFE.state.notify(1), LIFE.constrained.notify(1)), (0, 0));
    }

    #[test]
    fn routines_run_in_the_order_registered_until_unregistered() {
        let (list, calls) = (Notifications::new(), calls());
        let a = register(&list, second, calls);
        let b = register(&list, first, calls);
        assert_eq!(list.notify(1), 2);
        list.unregister("test", a);
        list.unregister("test", a);
        assert_eq!(list.notify(0), 1);
        list.unregister("test", b);
        assert_eq!(list.notify(1), 0);
        assert_eq!(*locked(calls), [("second", 1), ("first", 1), ("first", 0)]);
    }

    /// Unregisters itself and the next one from inside the routine.
    #[test]
    fn a_routine_may_unregister_itself_and_others() {
        struct Both {
            list: Notifications,
            tokens: Mutex<Vec<usize>>,
        }
        unsafe extern "win64" fn leave(_: u8, both: *mut c_void) {
            // SAFETY: the test's own.
            let both = unsafe { &*both.cast::<Both>() };
            for token in locked(&both.tokens).drain(..) {
                both.list.unregister("test", token);
            }
        }
        let both = Both { list: Notifications::new(), tokens: Mutex::default() };
        for _ in 0..2 {
            let mut token = 0;
            let context = std::ptr::from_ref(&both).cast_mut().cast();
            assert_eq!(both.list.register("test", Some(leave), context, &mut token), 0);
            locked(&both.tokens).push(token);
        }
        assert_eq!(both.list.notify(1), 1, "the second was gone before its turn");
        assert_eq!(both.list.notify(1), 0);
    }

    struct Gate {
        entered: Sender<()>,
        leave: Mutex<Receiver<()>>,
        left: AtomicBool,
    }

    unsafe extern "win64" fn held(_: u8, gate: *mut c_void) {
        // SAFETY: the test's own.
        let gate = unsafe { &*gate.cast::<Gate>() };
        gate.entered.send(()).unwrap();
        let _ = locked(&gate.leave).recv();
        gate.left.store(true, Ordering::SeqCst);
    }

    fn gate() -> (&'static Gate, Receiver<()>, Sender<()>) {
        let (entered, has_entered) = mpsc::channel();
        let (let_go, leave) = mpsc::channel();
        let gate = Gate { entered, leave: Mutex::new(leave), left: AtomicBool::new(false) };
        (Box::leak(Box::new(gate)), has_entered, let_go)
    }

    #[test]
    fn unregistering_waits_for_a_call_on_another_thread() {
        let (list, (gate, has_entered, let_go)) = (Notifications::new(), gate());
        let mut token = 0;
        let context = std::ptr::from_ref(gate).cast_mut().cast();
        assert_eq!(list.register("test", Some(held), context, &mut token), 0);
        std::thread::scope(|s| {
            s.spawn(|| list.notify(1));
            has_entered.recv().unwrap();
            let unregistering = s.spawn(|| {
                list.unregister("test", token);
                gate.left.load(Ordering::SeqCst)
            });
            // Taken off the list, and so at the wait or about to be, before the routine may leave.
            while !locked(&list.list).registered.is_empty() {
                std::thread::yield_now();
            }
            assert!(!unregistering.is_finished());
            let_go.send(()).unwrap();
            assert!(unregistering.join().unwrap(), "returned while the routine still ran");
        });
    }

    #[test]
    fn a_close_constrains_then_suspends_then_runs_the_hooks_once() {
        static ENDED: Mutex<Option<Sender<()>>> = Mutex::new(None);
        static HOOKS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn hook() {
            HOOKS.fetch_add(1, Ordering::SeqCst);
        }
        let (life, calls) = (life(), calls());
        register(&life.state, second, calls);
        register(&life.constrained, first, calls);
        life.on_exit(hook);
        assert!(life.post(Request::Constrain(1)) && life.post(Request::Constrain(0)));
        let (ended, end) = mpsc::channel();
        *locked(&ENDED) = Some(ended);
        for _ in 0..2 {
            life.request_exit(LONG, || locked(&ENDED).take().expect("one end").send(()).unwrap());
        }
        end.recv().unwrap();
        assert_eq!(*locked(calls), [("first", 1), ("first", 0), ("first", 1), ("second", 1)]);
        life.on_exit(hook);
        assert!(locked(&life.exit_hooks).is_empty(), "too late for a hook");
        assert_eq!(HOOKS.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_routine_that_does_not_return_does_not_stop_the_close() {
        static HOOKED: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn hook() {
            HOOKED.store(true, Ordering::SeqCst);
        }
        let (life, (gate, _has_entered, _let_go)) = (life(), gate());
        let mut token = 0;
        let context = std::ptr::from_ref(gate).cast_mut().cast();
        assert_eq!(life.constrained.register("test", Some(held), context, &mut token), 0);
        life.on_exit(hook);
        life.close(Duration::from_millis(20));
        assert!(HOOKED.load(Ordering::SeqCst));
        assert!(!gate.left.load(Ordering::SeqCst));
    }
}
