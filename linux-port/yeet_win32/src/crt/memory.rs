//! Memory: the copies, `memcmp` and `memchr`. Hot: no log, no lock, no allocation.

use std::arch::asm;
use std::arch::x86_64::*;
use std::ffi::c_int;

type Block = __m128i;
const BLOCK: usize = size_of::<Block>();
const LINE: usize = 4 * BLOCK;

#[inline(always)]
unsafe fn get<T: Copy>(p: *const u8) -> T {
    // SAFETY: the caller's.
    unsafe { p.cast::<T>().read_unaligned() }
}

#[inline(always)]
unsafe fn put<T: Copy>(p: *mut u8, value: T) {
    // SAFETY: the caller's.
    unsafe { p.cast::<T>().write_unaligned(value) }
}

/// Copies the first and the last `T` of `n` bytes, which may overlap: all of them for
/// `size_of::<T>() <= n <= 2 * size_of::<T>()`. Both are read before either is written.
#[inline(always)]
unsafe fn ends<T: Copy>(dst: *mut u8, src: *const u8, n: usize) {
    // SAFETY: the caller's `n` bytes.
    unsafe {
        let last = n - size_of::<T>();
        let (a, b): (T, T) = (get(src), get(src.add(last)));
        put(dst, a);
        put(dst.add(last), b);
    }
}

/// `memmove`.
#[inline(always)]
pub unsafe fn copy(dst: *mut u8, src: *const u8, n: usize) {
    // SAFETY: the caller's `n` bytes, by the bounds on each call.
    unsafe {
        match n {
            0 => {}
            1 => *dst = *src,
            2..4 => ends::<u16>(dst, src, n),
            4..8 => ends::<u32>(dst, src, n),
            8..16 => ends::<u64>(dst, src, n),
            16..=32 => ends::<Block>(dst, src, n),
            33..=64 => ends::<[Block; 2]>(dst, src, n),
            65..=128 => ends::<[Block; 4]>(dst, src, n),
            _ => copy_lines(dst, src, n),
        }
    }
}

/// More than two lines.
unsafe fn copy_lines(dst: *mut u8, src: *const u8, n: usize) {
    const STRING_FROM: usize = 2048;
    let distance = dst.addr().wrapping_sub(src.addr());
    // SAFETY: the caller's `n` bytes. The ends are read before anything is written over them, and
    // each loop runs in the direction that reads before it writes. In asm so that no compiler
    // makes them calls of memcpy.
    unsafe {
        if distance >= n {
            if n >= STRING_FROM && distance >= LINE {
                asm!("rep movsb", inout("rcx") n => _, inout("rdi") dst => _, inout("rsi") src => _,
                    options(nostack, preserves_flags));
                return;
            }
            let first: Block = get(src);
            let tail: [Block; 4] = get(src.add(n - LINE));
            let skip = BLOCK - dst.addr() % BLOCK;
            let lines = (n - skip - 1) / LINE;
            let (to, from) = (dst.add(skip), src.add(skip));
            asm!(
                "2:",
                "movups {a}, [{s}]", "movups {b}, [{s} + 16]",
                "movups {c}, [{s} + 32]", "movups {e}, [{s} + 48]",
                "add {s}, 64",
                "movaps [{d}], {a}", "movaps [{d} + 16], {b}",
                "movaps [{d} + 32], {c}", "movaps [{d} + 48], {e}",
                "add {d}, 64",
                "dec {k}",
                "jnz 2b",
                s = inout(reg) from => _, d = inout(reg) to => _, k = inout(reg) lines => _,
                a = out(xmm_reg) _, b = out(xmm_reg) _, c = out(xmm_reg) _, e = out(xmm_reg) _,
                options(nostack),
            );
            put(dst, first);
            put(dst.add(n - LINE), tail);
        } else {
            let head: [Block; 4] = get(src);
            let last: Block = get(src.add(n - BLOCK));
            let end = (dst.addr() + n - 1) % BLOCK + 1;
            let lines = (n - end - 1) / LINE;
            let (to, from) = (dst.add(n - end), src.add(n - end));
            asm!(
                "2:",
                "movups {a}, [{s} - 16]", "movups {b}, [{s} - 32]",
                "movups {c}, [{s} - 48]", "movups {e}, [{s} - 64]",
                "sub {s}, 64",
                "movaps [{d} - 16], {a}", "movaps [{d} - 32], {b}",
                "movaps [{d} - 48], {c}", "movaps [{d} - 64], {e}",
                "sub {d}, 64",
                "dec {k}",
                "jnz 2b",
                s = inout(reg) from => _, d = inout(reg) to => _, k = inout(reg) lines => _,
                a = out(xmm_reg) _, b = out(xmm_reg) _, c = out(xmm_reg) _, e = out(xmm_reg) _,
                options(nostack),
            );
            put(dst.add(n - BLOCK), last);
            put(dst, head);
        }
    }
}

/// `memset`.
#[inline(always)]
pub unsafe fn fill(dst: *mut u8, c: u8, n: usize) {
    const STRING_FROM: usize = 1024;
    let word = u64::from(c) * 0x0101_0101_0101_0101;
    // SAFETY: the caller's `n` bytes, by the bounds on each arm.
    unsafe {
        let twice = |size: usize, write: &dyn Fn(*mut u8)| {
            write(dst);
            write(dst.add(n - size));
        };
        let block = _mm_set1_epi8(c as i8);
        match n {
            0 => {}
            1 => *dst = c,
            2..4 => twice(2, &|p| put(p, word as u16)),
            4..8 => twice(4, &|p| put(p, word as u32)),
            8..16 => twice(8, &|p| put(p, word)),
            16..=32 => twice(16, &|p| put(p, block)),
            33..=64 => twice(32, &|p| put(p, [block; 2])),
            65..=128 => twice(64, &|p| put(p, [block; 4])),
            STRING_FROM.. => asm!("rep stosb", inout("rcx") n => _, inout("rdi") dst => _, in("al") c,
                options(nostack, preserves_flags)),
            _ => {
                put(dst, block);
                put(dst.add(n - LINE), [block; 4]);
                let skip = BLOCK - dst.addr() % BLOCK;
                asm!(
                    "2:",
                    "movaps [{d}], {a}", "movaps [{d} + 16], {a}",
                    "movaps [{d} + 32], {a}", "movaps [{d} + 48], {a}",
                    "add {d}, 64",
                    "dec {k}",
                    "jnz 2b",
                    d = inout(reg) dst.add(skip) => _, k = inout(reg) (n - skip - 1) / LINE => _,
                    a = in(xmm_reg) block,
                    options(nostack),
                );
            }
        }
    }
}

#[unsafe(export_name = "pw32_memcpy")]
pub unsafe extern "win64" fn memcpy(dst: *mut u8, src: *const u8, n: usize) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe { copy(dst, src, n) }
    dst
}

#[unsafe(export_name = "pw32_memset")]
pub unsafe extern "win64" fn memset(dst: *mut u8, c: c_int, n: usize) -> *mut u8 {
    // SAFETY: the caller's.
    unsafe { fill(dst, c as u8, n) }
    dst
}

/// -1, 0 or 1, as the vcruntime140.dll the title ships with.
#[unsafe(export_name = "pw32_memcmp")]
pub unsafe extern "win64" fn memcmp(a: *const u8, b: *const u8, n: usize) -> c_int {
    // SAFETY: the caller's `n` bytes at both.
    unsafe {
        let differ = |at: usize| (*a.add(at)).cmp(&*b.add(at)) as c_int;
        if n < BLOCK {
            if n >= 8 {
                let words = |at| (get::<u64>(a.add(at)).swap_bytes(), get::<u64>(b.add(at)).swap_bytes());
                let ((x, y), (z, w)) = (words(0), words(n - 8));
                return x.cmp(&y).then(z.cmp(&w)) as c_int;
            }
            return (0..n).map(differ).find(|&c| c != 0).unwrap_or(0);
        }
        let block = |at: usize| {
            let same = _mm_cmpeq_epi8(get(a.add(at)), get(b.add(at)));
            _mm_movemask_epi8(same) as u32 ^ 0xffff
        };
        let mut at = 0;
        while n - at >= LINE {
            let (x, y): ([Block; 4], [Block; 4]) = (get(a.add(at)), get(b.add(at)));
            let [p, q, r, s]: [Block; 4] = std::array::from_fn(|i| _mm_cmpeq_epi8(x[i], y[i]));
            if _mm_movemask_epi8(_mm_and_si128(_mm_and_si128(p, q), _mm_and_si128(r, s))) != 0xffff {
                break;
            }
            at += LINE;
        }
        while at < n {
            // The last block ends at the last byte.
            let from = at.min(n - BLOCK);
            let mask = block(from);
            if mask != 0 {
                return differ(from + mask.trailing_zeros() as usize);
            }
            at += BLOCK;
        }
    }
    0
}

#[unsafe(export_name = "pw32_memchr")]
pub unsafe extern "win64" fn memchr(s: *const u8, c: c_int, n: usize) -> *const u8 {
    let c = c as u8;
    // SAFETY: the caller's `n` bytes; C lets a match come before unreadable ones, so the blocks are
    // aligned ones.
    unsafe {
        let wanted = _mm_set1_epi8(c as i8);
        let mut at = 0;
        while at < n {
            let p = s.add(at);
            let skip = p.addr() % BLOCK;
            let block = _mm_load_si128(p.wrapping_sub(skip).cast());
            let mask = _mm_movemask_epi8(_mm_cmpeq_epi8(block, wanted)) as u32 >> skip;
            if mask != 0 {
                let found = at + mask.trailing_zeros() as usize;
                return if found < n { s.add(found) } else { std::ptr::null() };
            }
            at += BLOCK - skip;
            // The rest is in whole blocks.
            while n.saturating_sub(at) >= LINE {
                let line: [Block; 4] = s.add(at).cast::<[Block; 4]>().read();
                let [p, q, r, t] = line.map(|b| _mm_cmpeq_epi8(b, wanted));
                if _mm_movemask_epi8(_mm_or_si128(_mm_or_si128(p, q), _mm_or_si128(r, t))) != 0 {
                    break;
                }
                at += LINE;
            }
        }
    }
    std::ptr::null()
}
