//! The title's sound output on Linux: the `MMDeviceEnumerator` that `CoCreateInstance` makes, with one
//! device, which is whatever PipeWire plays on (notes/audio.md "Output on Linux").
//!
//! The title (1443aea20, 141e7f580) mixes everything itself. It asks an `IAudioClient` for the device's
//! format, and hands over 256 frames for each speaker, 187.5 times a second, through an
//! `ISpatialAudioClient` stream of static objects, each time the stream's event is signalled. That
//! is what exists here. A method the title does not call says so in the log and fails.
//!
//! The event never stops: without PipeWire, or while it does not play, the sound is taken in real time
//! and dropped. The title takes 100 ms without the event for a lost device and starts over.
//!
//! Adapted from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-hle/src/modules/audio: wasapi.rs, wasapi/spatial.rs, sink.rs, sink/pw_native.rs,
//! speakers.rs and rtkit.rs. The port's changes are in rust/pengvin/PORT-CHANGES.md.

mod device;
mod pipewire;
mod rtkit;
mod sink;
mod spatial;
mod speakers;
#[cfg(test)]
mod tests;

use std::ffi::{CStr, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use yeet_com::{E_POINTER, Guid, HResult, Interface, S_OK, query_logged};

pub use device::{CLSID_MMDEVICE_ENUMERATOR, create_enumerator};

use super::log;
use crate::sys::locked;

/// The device's rate, and what an object's samples come in.
const RATE: u32 = 48_000;

/// Always so in unit tests: they make no sound.
static SILENT: AtomicBool = AtomicBool::new(cfg!(test));

/// From now on no sound server is asked for: the device is there and plays to nobody. Call it before
/// the title starts its sound.
pub fn play_nothing() {
    SILENT.store(true, Relaxed);
}

fn silent() -> bool {
    SILENT.load(Relaxed)
}

/// Logs `line` the first time it comes.
fn log_once(line: &str) {
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut said = locked(&SAID);
    if !said.iter().any(|s| s == line) {
        log(line);
        said.push(line.to_owned());
    }
}

/// COM's QueryInterface.
///
/// # Safety
/// As [`yeet_com::query`].
unsafe extern "win64" fn query<T: Interface>(this: *mut T, iid: *const Guid, out: *mut *mut c_void) -> HResult {
    // SAFETY: the caller's.
    unsafe { query_logged("audio output", this, iid, out, log) }
}

/// Writes an answer: `E_POINTER` if there is no place for it.
///
/// # Safety
/// `out` is null or writable.
unsafe fn put<T>(out: *mut T, value: T) -> HResult {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: not null; the caller's promise.
    unsafe { out.write_unaligned(value) };
    S_OK
}

/// # Safety
/// `at` is null or readable.
unsafe fn get<T: Copy>(at: *const T) -> Option<T> {
    // SAFETY: not null; the caller's promise.
    (!at.is_null()).then(|| unsafe { at.read_unaligned() })
}

/// An object, its reference count and its table, whose methods follow IUnknown's.
macro_rules! object {
    ($object:ident: $vtbl:ident = $table:ident [$id:ident] { $($slots:tt)* }) => {
        yeet_com::interface! {
            @table $object: $vtbl = $table [$id] {
                QueryInterface: yeet_com::QueryFn<$object> = $crate::audio::out::query,
                AddRef: yeet_com::AddRefFn<$object> = yeet_com::com_addref,
                Release: yeet_com::ReleaseFn<$object> = yeet_com::com_release,
            } { $($slots)* }
        }
    };
}

/// Methods that only fail. The caller clears the stack in this convention, so what they are given
/// does not matter.
macro_rules! not_done {
    ($object:ident, $interface:literal: $($function:ident = $name:literal),+ $(,)?) => {$(
        unsafe extern "win64" fn $function(_this: *mut $object) -> yeet_com::HResult {
            $crate::audio::out::log_once(concat!($interface, "::", $name, ": not done; refused"));
            yeet_com::E_NOTIMPL
        }
    )+};
}

use {not_done, object};

/// A library of the host's, kept loaded.
struct Library(*mut c_void);

impl Library {
    fn open(name: &CStr) -> Result<Self, String> {
        // SAFETY: a NUL-terminated name.
        let library = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if library.is_null() { Err(format!("no {}", name.to_string_lossy())) } else { Ok(Self(library)) }
    }

    /// # Safety
    /// `F` is the type of the function called `name`.
    unsafe fn function<F: Copy>(&self, name: &CStr) -> Result<F, String> {
        const { assert!(size_of::<F>() == size_of::<usize>()) };
        // SAFETY: a library that stays loaded, a NUL-terminated name.
        let at = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if at.is_null() {
            return Err(format!("no {} in its library", name.to_string_lossy()));
        }
        // SAFETY: a function pointer, of the caller's type.
        Ok(unsafe { std::mem::transmute_copy(&at) })
    }
}

/// A struct of a library's functions, by their C names, and how to load it.
macro_rules! library {
    ($library:ident = $file:literal { $($(#[$note:meta])* $function:ident: $type:ty,)+ }) => {
        struct $library { $($(#[$note])* $function: $type,)+ }

        impl $library {
            /// # Safety
            /// Loads a library of the host, whose functions have the types given here.
            unsafe fn load() -> Result<Self, String> {
                let library = $crate::audio::out::Library::open($file)?;
                // SAFETY: the types are the C headers'.
                unsafe {
                    Ok(Self { $($function: library.function(
                        std::ffi::CStr::from_bytes_with_nul_unchecked(concat!(stringify!($function), "\0").as_bytes()),
                    )?,)+ })
                }
            }
        }
    };
}
use library;
