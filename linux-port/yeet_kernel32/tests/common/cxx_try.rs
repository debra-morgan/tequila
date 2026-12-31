//! `try { function(argument); } catch (...) {}` as MSVC compiles it: the frame, its unwind data and its
//! C++ tables, with a catch block that goes on after the call. From PengVIn (GPL-3.0-or-later,
//! rust/pengvin/LICENSE, commit 868b0c8), crates/pengvin-loader/tests/native_cxx_throw.rs.

use yeet_loader::{RuntimeFunction, add_function_table};

core::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl cxx_try_base",
    "cxx_try_base:",

    // cxx_try_call(rcx = a function that throws, rdx = its argument): 0 if it returned,
    // 0xca7c4 from the catch's continuation if it threw.
    ".globl cxx_try_call",
    "cxx_try_call:",
    "push rbx",
    "sub rsp, 0x30",
    "mov qword ptr [rsp + 0x28], -2",
    "cxx_try_call_begin:",
    "mov rax, rcx",
    "mov rcx, rdx",
    "call rax",
    "nop",
    "cxx_try_call_end:",
    "xor eax, eax",
    "add rsp, 0x30",
    "pop rbx",
    "ret",
    "cxx_try_continuation:",
    "mov eax, 0xca7c4",
    "add rsp, 0x30",
    "pop rbx",
    "ret",
    "cxx_try_call_function_end:",

    "cxx_try_catch:",
    "lea rax, [rip + cxx_try_continuation]",
    "ret",
    "cxx_try_catch_end:",

    "cxx_try_handler:",
    "jmp qword ptr [rip + {frame_handler}]",

    ".p2align 2",
    "cxx_try_call_xdata:",
    ".byte 0x19, 5, 2, 0",
    ".byte 5, 0x52, 1, 0x30",
    ".long cxx_try_handler - cxx_try_base",
    ".long cxx_try_funcinfo - cxx_try_base",
    "cxx_try_catch_xdata:",
    ".byte 0x01, 0, 0, 0",

    // FuncInfo (magic 0x19930522, /EHs): two states, one try block (state 0) with one catch (...).
    "cxx_try_funcinfo:",
    ".long 0x19930522",
    ".long 2",
    ".long cxx_try_unwind_map - cxx_try_base",
    ".long 1",
    ".long cxx_try_call_map - cxx_try_base",
    ".long 3",
    ".long cxx_try_ip_map - cxx_try_base",
    ".long 0x28",
    ".long 0",
    ".long 1",
    "cxx_try_unwind_map:",
    ".long -1, 0",
    ".long -1, 0",
    "cxx_try_call_map:",
    ".long 0, 0, 1, 1, cxx_try_handlers - cxx_try_base",
    "cxx_try_handlers:",
    ".long 0, 0, 0, cxx_try_catch - cxx_try_base, 0x20",
    "cxx_try_ip_map:",
    ".long cxx_try_call - cxx_try_base, -1",
    ".long cxx_try_call_begin - cxx_try_base, 0",
    ".long cxx_try_call_end - cxx_try_base, -1",

    ".p2align 2",
    ".globl cxx_try_functions",
    "cxx_try_functions:",
    ".long cxx_try_call - cxx_try_base",
    ".long cxx_try_call_function_end - cxx_try_base",
    ".long cxx_try_call_xdata - cxx_try_base",
    ".long cxx_try_catch - cxx_try_base",
    ".long cxx_try_catch_end - cxx_try_base",
    ".long cxx_try_catch_xdata - cxx_try_base",
    frame_handler = sym FRAME_HANDLER,
);

static mut FRAME_HANDLER: usize = 0;

unsafe extern "win64" {
    fn cxx_try_call(thrower: usize, argument: *const u8) -> u32;
}

unsafe extern "C" {
    static cxx_try_base: u8;
    static cxx_try_functions: [RuntimeFunction; 2];
}

/// Once, before [`throws`]. `frame_handler` is vcruntime140's `__CxxFrameHandler3`.
pub fn set_up(frame_handler: usize) {
    // SAFETY: written before any code reads it.
    unsafe { FRAME_HANDLER = frame_handler };
    // SAFETY: the table and the code it describes are part of this test binary.
    assert!(unsafe {
        add_function_table(
            std::ptr::addr_of!(cxx_try_functions).cast(),
            2,
            std::ptr::addr_of!(cxx_try_base) as u64,
        )
    });
}

/// Whether `function(argument)` ended with an exception, on a thread that runs the title's code.
///
/// # Safety
/// `function` is an `extern "win64"` function that takes the one pointer.
pub unsafe fn throws(function: usize, argument: *const u8) -> bool {
    // SAFETY: the caller's promise, and [`set_up`] was called.
    match unsafe { cxx_try_call(function, argument) } {
        0 => false,
        0xca7c4 => true,
        other => panic!("{other:#x} is neither the return nor the catch"),
    }
}
