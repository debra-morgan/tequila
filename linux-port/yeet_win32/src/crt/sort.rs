//! `qsort`, `bsearch`, `rand` (Wine's dlls/msvcrt/misc.c).
//!
//! `qsort` is not stable and the order it leaves equal elements in shows, so this is Wine's own
//! algorithm: PengVIn's (crates/pengvin-win32/src/crt.rs) is a merge sort and leaves another.

use std::cell::Cell;
use std::cmp::Ordering;
use std::ffi::{c_int, c_void};

use super::{EINVAL, in_use, invalid_parameter};

/// It may throw: the exception passes through `qsort` as it does through Wine's.
pub type Compare = unsafe extern "win64-unwind" fn(*const c_void, *const c_void) -> c_int;

struct Array {
    base: *mut u8,
    size: usize,
    compare: Compare,
}

impl Array {
    fn at(&self, i: usize) -> *mut u8 {
        self.base.wrapping_add(i * self.size)
    }

    unsafe fn compare(&self, a: usize, b: usize) -> Ordering {
        // SAFETY: elements of the caller's array, to its own function.
        unsafe { (self.compare)(self.at(a).cast(), self.at(b).cast()) }.cmp(&0)
    }

    unsafe fn swap(&self, a: usize, b: usize) {
        // SAFETY: two elements.
        unsafe {
            let (a, b) = (self.at(a), self.at(b));
            let words = self.size / 8;
            for i in 0..words {
                let (a, b) = (a.cast::<u64>().add(i), b.cast::<u64>().add(i));
                let kept = a.read_unaligned();
                a.write_unaligned(b.read_unaligned());
                b.write_unaligned(kept);
            }
            for i in words * 8..self.size {
                let kept = *a.add(i);
                *a.add(i) = *b.add(i);
                *b.add(i) = kept;
            }
        }
    }

    /// Selection sort of `first..=last`.
    unsafe fn small_sort(&self, first: usize, last: usize) {
        // SAFETY: elements.
        unsafe {
            for end in (first + 1..=last).rev() {
                let mut max = first;
                for i in first + 1..=end {
                    if self.compare(i, max).is_gt() {
                        max = i;
                    }
                }
                if max != end {
                    self.swap(end, max);
                }
            }
        }
    }

    /// The two parts of `first..=last` still to sort: up to the first, from the second.
    unsafe fn split(&self, first: usize, last: usize) -> (usize, usize) {
        let (mut lo, mut hi) = (first, last);
        let mut middle = lo + (hi - lo).div_ceil(2);
        // SAFETY: elements.
        unsafe {
            for (a, b) in [(lo, middle), (lo, hi), (middle, hi)] {
                if self.compare(a, b).is_gt() {
                    self.swap(a, b);
                }
            }
            lo += 1;
            hi -= 1;
            loop {
                while lo <= hi && (lo == middle || self.compare(lo, middle).is_le()) {
                    lo += 1;
                }
                while middle != hi && self.compare(hi, middle).is_gt() {
                    hi -= 1;
                }
                if hi < lo {
                    break;
                }
                self.swap(lo, hi);
                if hi == middle {
                    middle = lo;
                }
                lo += 1;
                hi -= 1;
            }
            while hi > first && (hi == middle || self.compare(hi, middle).is_eq()) {
                hi -= 1;
            }
        }
        (hi, lo)
    }

    unsafe fn sort(&self, count: usize) {
        // The longer part waits, so half the bits of a length are enough.
        let mut waiting = [(0usize, 0usize); usize::BITS as usize];
        let mut depth = 0;
        let (mut first, mut last) = (0, count - 1);
        loop {
            // SAFETY: elements.
            unsafe {
                if last - first >= 8 {
                    let (hi, lo) = self.split(first, last);
                    let (left, right) = ((first, hi), (lo, last));
                    // Wrapping, as Wine's: `lo` may be one past `last`.
                    let left_longer = hi.wrapping_sub(first) >= last.wrapping_sub(lo);
                    let (later, now) = if left_longer { (left, right) } else { (right, left) };
                    waiting[depth] = later;
                    depth += 1;
                    (first, last) = now;
                    continue;
                }
                self.small_sort(first, last);
            }
            if depth == 0 {
                return;
            }
            depth -= 1;
            (first, last) = waiting[depth];
        }
    }
}

#[unsafe(export_name = "pw32_qsort")]
pub unsafe extern "win64-unwind" fn qsort(
    base: *mut c_void,
    count: usize,
    size: usize,
    compare: Option<Compare>,
) {
    in_use();
    if base.is_null() && count != 0 || size == 0 {
        invalid_parameter(EINVAL);
        return;
    }
    if count < 2 || count.checked_mul(size).is_none() {
        return;
    }
    let Some(compare) = compare else {
        // Wine would call it.
        invalid_parameter(EINVAL);
        return;
    };
    // SAFETY: the caller's array and function.
    unsafe { Array { base: base.cast(), size, compare }.sort(count) }
}

#[unsafe(export_name = "pw32_bsearch")]
pub unsafe extern "win64-unwind" fn bsearch(
    key: *const c_void,
    base: *const c_void,
    count: usize,
    size: usize,
    compare: Option<Compare>,
) -> *const c_void {
    if count == 0 && size != 0 {
        return std::ptr::null();
    }
    let Some(compare) = compare.filter(|_| size != 0) else {
        invalid_parameter(EINVAL);
        return std::ptr::null();
    };
    let (mut first, mut end) = (0, count);
    while first < end {
        // Wine's middle: of `first..=end - 1`, rounded down.
        let middle = first + (end - 1 - first) / 2;
        let at = base.cast::<u8>().wrapping_add(middle * size).cast();
        // SAFETY: an element, to the caller's own function.
        match unsafe { compare(key, at) }.cmp(&0) {
            Ordering::Equal => return at,
            Ordering::Less => end = middle,
            Ordering::Greater => first = middle + 1,
        }
    }
    std::ptr::null()
}

thread_local!(static SEED: Cell<u32> = const { Cell::new(1) });

#[unsafe(export_name = "pw32_srand")]
pub extern "win64" fn srand(seed: u32) {
    in_use();
    SEED.set(seed);
}

#[unsafe(export_name = "pw32_rand")]
pub extern "win64" fn rand() -> c_int {
    let seed = SEED.get().wrapping_mul(214_013).wrapping_add(2_531_011);
    SEED.set(seed);
    (seed >> 16 & 0x7fff) as c_int
}
