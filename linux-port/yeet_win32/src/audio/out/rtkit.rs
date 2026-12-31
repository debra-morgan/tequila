//! A higher priority for a thread, from the system or, as most sessions may not raise one themselves,
//! from RealtimeKit on the system bus.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr::null_mut;

use super::{library, log};

type This = *mut c_void;

library! {
    Dbus = c"libdbus-1.so.3" {
        dbus_error_init: unsafe extern "C" fn(*mut Failure),
        dbus_error_free: unsafe extern "C" fn(*mut Failure),
        dbus_bus_get_private: unsafe extern "C" fn(c_int, *mut Failure) -> This,
        dbus_connection_set_exit_on_disconnect: unsafe extern "C" fn(This, u32),
        dbus_connection_close: unsafe extern "C" fn(This),
        dbus_connection_unref: unsafe extern "C" fn(This),
        dbus_message_new_method_call:
            unsafe extern "C" fn(*const c_char, *const c_char, *const c_char, *const c_char) -> This,
        dbus_message_append_args: unsafe extern "C" fn(This, c_int, ...) -> u32,
        dbus_connection_send_with_reply_and_block: unsafe extern "C" fn(This, This, c_int, *mut Failure) -> This,
        dbus_message_unref: unsafe extern "C" fn(This),
    }
}

/// `DBusError`, with room to spare for its flags.
#[repr(C)]
struct Failure {
    name: *const c_char,
    message: *const c_char,
    rest: [usize; 6],
}

/// Gives the calling thread this nice value, or has it done: the bus may take long to answer, and the
/// caller is the title's audio thread.
pub fn raise_this_thread(nice: i32) {
    // SAFETY: no pointers.
    let (thread, raised) = unsafe {
        let thread = libc::gettid();
        (thread, libc::setpriority(libc::PRIO_PROCESS, thread as u32, nice) == 0)
    };
    if raised {
        return;
    }
    let asked = std::thread::Builder::new().name("yeet rtkit".into()).spawn(move || {
        // SAFETY: a thread of this process.
        if let Err(why) = unsafe { ask(thread as u64, nice) } {
            log(&format!("output: the audio thread keeps its priority ({why})"));
        }
    });
    if let Err(why) = asked {
        log(&format!("output: no thread to ask for a priority: {why}"));
    }
}

/// # Safety
/// Loads a library of the host.
unsafe fn ask(thread: u64, nice: i32) -> Result<(), String> {
    const SYSTEM_BUS: c_int = 1;
    const PATIENCE_MS: c_int = 1000;
    const RTKIT: &CStr = c"org.freedesktop.RealtimeKit1";
    // SAFETY: the types are dbus.h's; the strings are NUL-terminated; arguments go by address, with
    // their types, up to the 0. What is made here is freed here.
    unsafe {
        let dbus = Dbus::load()?;
        let mut failure = Failure { name: std::ptr::null(), message: std::ptr::null(), rest: [0; 6] };
        (dbus.dbus_error_init)(&mut failure);
        let bus = (dbus.dbus_bus_get_private)(SYSTEM_BUS, &mut failure);
        let mut reply = null_mut();
        if !bus.is_null() {
            // The default ends the process.
            (dbus.dbus_connection_set_exit_on_disconnect)(bus, 0);
            let call = (dbus.dbus_message_new_method_call)(
                RTKIT.as_ptr(),
                c"/org/freedesktop/RealtimeKit1".as_ptr(),
                RTKIT.as_ptr(),
                c"MakeThreadHighPriority".as_ptr(),
            );
            if !call.is_null() {
                let (long, int) = (c_int::from(b't'), c_int::from(b'i'));
                if (dbus.dbus_message_append_args)(call, long, &raw const thread, int, &raw const nice, 0) != 0 {
                    reply = (dbus.dbus_connection_send_with_reply_and_block)(bus, call, PATIENCE_MS, &mut failure);
                }
                (dbus.dbus_message_unref)(call);
            }
            (dbus.dbus_connection_close)(bus);
            (dbus.dbus_connection_unref)(bus);
        }
        let why = if failure.message.is_null() {
            "no answer".to_owned()
        } else {
            CStr::from_ptr(failure.message).to_string_lossy().into_owned()
        };
        (dbus.dbus_error_free)(&mut failure);
        if reply.is_null() {
            return Err(why);
        }
        (dbus.dbus_message_unref)(reply);
        Ok(())
    }
}
