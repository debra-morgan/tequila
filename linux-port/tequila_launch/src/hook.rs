//! Sends a function of a mapped image to one of ours, until the hook is removed.

use anyhow::{Result, ensure};

const PAGE: usize = 4096;

pub(crate) struct Hook {
    address: usize,
    code: [u8; 12],
}

impl Hook {
    /// Makes the function at `address` go to `target`.
    ///
    /// # Safety
    /// 12 bytes at `address` are code, writable now, and nobody runs them meanwhile. `target` takes the
    /// function's arguments.
    pub(crate) unsafe fn put(address: usize, target: usize) -> Self {
        let mut jump = [0x48, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xe0]; // mov rax, target; jmp rax
        jump[2..10].copy_from_slice(&target.to_le_bytes());
        let mut code = [0; 12];
        let at = address as *mut u8;
        // SAFETY: the caller's promise.
        unsafe {
            std::ptr::copy_nonoverlapping(at, code.as_mut_ptr(), code.len());
            std::ptr::copy_nonoverlapping(jump.as_ptr(), at, jump.len());
        }
        Self { address, code }
    }

    /// Puts the function's own code back, in pages that may be read and run by now, and gives its address.
    /// The pages stay runnable meanwhile, for threads in the code around it.
    pub(crate) fn remove(self) -> Result<usize> {
        let start = self.address & !(PAGE - 1);
        let len = (self.address + self.code.len() - start).next_multiple_of(PAGE);
        let protect = |bits| {
            // SAFETY: pages of code, `put`'s caller says, which keep being readable and runnable.
            let done = unsafe { libc::mprotect(start as *mut _, len, libc::PROT_READ | libc::PROT_EXEC | bits) };
            ensure!(done == 0, "mprotect at {start:#x}: {}", std::io::Error::last_os_error());
            Ok(())
        };
        protect(libc::PROT_WRITE)?;
        // SAFETY: writable now; the bytes `put` replaced.
        unsafe { std::ptr::copy_nonoverlapping(self.code.as_ptr(), self.address as *mut u8, self.code.len()) };
        protect(0)?;
        Ok(self.address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "win64" fn ours() -> i32 {
        2
    }

    #[test]
    fn a_function_is_replaced_and_comes_back() {
        // SAFETY: two pages of our own; the function lies across their border.
        unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            let pages = libc::mmap(std::ptr::null_mut(), 2 * PAGE, libc::PROT_READ | libc::PROT_WRITE, flags, -1, 0);
            assert_ne!(pages, libc::MAP_FAILED);
            let address = pages as usize + PAGE - 4;
            let own = [0xb8u8, 1, 0, 0, 0, 0xc3]; // mov eax, 1; ret
            std::ptr::copy_nonoverlapping(own.as_ptr(), address as *mut u8, own.len());
            let hook = Hook::put(address, ours as *const () as usize);
            assert_eq!(libc::mprotect(pages, 2 * PAGE, libc::PROT_READ | libc::PROT_EXEC), 0);
            let function: extern "win64" fn() -> i32 = std::mem::transmute(address);
            assert_eq!(function(), 2);
            assert_eq!(hook.remove().unwrap(), address);
            assert_eq!(function(), 1);
            libc::munmap(pages, 2 * PAGE);
        }
    }
}
