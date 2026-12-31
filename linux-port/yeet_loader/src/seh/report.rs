//! What an unhandled exception says, on standard error.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-loader/src/seh/report.rs; the port's changes are in
//! rust/pengvin/PORT-CHANGES.md.

use std::ffi::{CStr, c_char};
use std::fmt::Write;

use super::dispatch::frames_from;
use super::*;
use crate::linux::mem::PAGE;

pub(crate) fn place(address: u64) -> String {
    if crate::native_loader::module_at(address as usize).is_some() {
        return crate::native_loader::place(address as usize);
    }
    match table::find(address) {
        Some(t) => format!("{address:#x} ({}+{:#x})", t.name, address as usize - t.base),
        None => format!("{address:#x} (no mapped image)"),
    }
}

/// At most 15 bytes (the longest x86 instruction), none past its page, read through `fault::read` so an unreadable page never faults.
fn instruction_bytes(at: usize) -> String {
    let mut bytes = [0u8; 15];
    let bytes = &mut bytes[..15.min(PAGE - at % PAGE)];
    if !crate::linux::fault::read(at, bytes) {
        return "<unreadable>".into();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ")
}

/// # Safety
/// `p` are the parameters of a live MSVC throw.
unsafe fn thrown(p: &[usize]) -> Option<String> {
    let image = crate::native_loader::image_range(p[2])?;
    let rva = |at: usize| -> Option<usize> {
        (at >= image.start && at + 4 <= image.end)
            // SAFETY: four bytes inside the throwing image.
            .then(|| unsafe { (at as *const u32).read_unaligned() } as usize)
    };
    let types = p[3] + rva(p[2] + 12)?;
    let name = |i: usize| -> Option<String> {
        let descriptor = p[3] + rva(p[3] + rva(types + 4 + 4 * i)? + 4)?;
        (descriptor + 16 < image.end)
            // SAFETY: the descriptor's name, NUL-terminated inside its image.
            .then(|| unsafe { CStr::from_ptr((descriptor + 16) as *const c_char) }.to_string_lossy().into_owned())
    };
    let first = name(0)?;
    let count = rva(types)?;
    let value = match first.as_str() {
        ".H" | ".I" | ".J" | ".K" if p[1] != 0 => {
            // SAFETY: the thrown integer.
            format!(" = {:#010x}", unsafe { (p[1] as *const u32).read_unaligned() })
        }
        // std::exception keeps its message after the table pointer.
        _ if (0..count.min(16)).any(|i| name(i).as_deref() == Some(".?AVexception@std@@")) => {
            // SAFETY: a std::exception's data member.
            let message = unsafe { (p[1] as *const *const c_char).add(1).read() };
            if message.is_null() {
                String::new()
            } else {
                // SAFETY: its message, NUL-terminated.
                format!(": {}", unsafe { CStr::from_ptr(message) }.to_string_lossy())
            }
        }
        _ => String::new(),
    };
    Some(format!("{first}{value}"))
}

/// # Safety
/// `record` and `context` describe an exception of this thread.
pub(crate) unsafe fn describe(what: &str, record: &ExceptionRecord, context: &Context) -> String {
    let count = (record.count as usize).min(record.information.len());
    let p = &record.information[..count];
    let detail = match record.code {
        EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR if p.len() >= 2 => {
            let kind = match p[0] {
                0 => "read",
                1 => "write",
                _ => "execute",
            };
            format!(" ({kind} {:#x})", p[1])
        }
        // SAFETY: a live MSVC throw: its magic checked.
        CXX_EXCEPTION if p.len() >= 4 && (0x1993_0520..=0x1993_0522).contains(&p[0]) => match unsafe { thrown(p) } {
            Some(t) => format!(" (C++ {t} thrown)"),
            None => " (C++)".to_owned(),
        },
        EXCEPTION_ILLEGAL_INSTRUCTION | EXCEPTION_PRIV_INSTRUCTION => {
            format!(" (code {})", instruction_bytes(record.address))
        }
        STATUS_STACK_BUFFER_OVERRUN if !p.is_empty() => format!(" (fail-fast code {})", p[0]),
        _ => String::new(),
    };
    let mut text = format!("[seh] {what} {:#010x} at {}{detail}\n", record.code, place(record.address as u64));
    let g = &context.gpr;
    let _ = writeln!(
        text,
        "  rax {:#x} rbx {:#x} rcx {:#x} rdx {:#x} rsi {:#x} rdi {:#x} rsp {:#x} rbp {:#x}",
        g[RAX], g[RBX], g[RCX], g[RDX], g[RSI], g[RDI], g[RSP], g[RBP]
    );
    let _ = writeln!(
        text,
        "  r8 {:#x} r9 {:#x} r10 {:#x} r11 {:#x} r12 {:#x} r13 {:#x} r14 {:#x} r15 {:#x}",
        g[R8], g[R9], g[10], g[11], g[R12], g[R13], g[R14], g[R15]
    );
    let mut walk = *context;
    for pc in frames_from(&mut walk).take(40) {
        let _ = writeln!(text, "  frame {}", place(pc));
    }
    text
}

/// # Safety
/// `pointers` is an exception being dispatched on this thread.
pub(crate) unsafe fn unhandled(pointers: *const ExceptionPointers) {
    // SAFETY: the caller's contract.
    let Some(pointers) = (unsafe { pointers.as_ref() }) else {
        return;
    };
    // SAFETY: as above.
    let (Some(record), Some(context)) = (unsafe { pointers.record.as_ref() }, unsafe { pointers.context.as_ref() }) else {
        return;
    };
    // SAFETY: as above.
    eprint!("{}", unsafe { describe("unhandled exception", record, context) });
}

pub(crate) fn abort(why: &str) -> ! {
    eprintln!("[seh] {why} - aborting");
    std::process::abort()
}
