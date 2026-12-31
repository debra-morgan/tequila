//! What needs no other runtime to compare with; against_wine.rs is the thorough one.

use super::*;
use std::ptr::null_mut;

#[test]
fn errors_set_errno() {
    set_errno(0);
    let huge = unsafe { convert::strtod(c"1e999".as_ptr().cast(), null_mut()) };
    assert_eq!((huge, yeet_ucrt::errno()), (f64::INFINITY, ERANGE));
    set_errno(0);
    assert_eq!(unsafe { convert::strtol(c"99999999999".as_ptr().cast(), null_mut(), 10) }, i32::MAX);
    assert_eq!(yeet_ucrt::errno(), ERANGE);
    set_errno(0);
    assert!(math::logf(-1.0).is_nan());
    assert_eq!(yeet_ucrt::errno(), EDOM);
}

#[test]
fn logarithms_of_both_zeros() {
    for log in [math::logf, math::log2f, math::log10f] {
        assert_eq!([log(0.0), log(-0.0)], [f32::NEG_INFINITY; 2]);
    }
    for log in [math::log, math::log2] {
        assert_eq!([log(0.0), log(-0.0)], [f64::NEG_INFINITY; 2]);
    }
}

#[test]
fn formats_like_the_64_bit_abi() {
    // Each argument takes 8 bytes, floats included.
    let args = [42u64, 1.5f64.to_bits(), c"text".as_ptr().addr() as u64];
    let mut out = [0u8; 32];
    let print = |out: &mut [u8]| unsafe {
        printf::vsprintf(0x24, out.as_mut_ptr(), out.len(), c"%04d %.2f %-6s|".as_ptr().cast(), 0, args.as_ptr())
    };
    assert_eq!(print(&mut out), 17);
    assert_eq!(&out[..18], b"0042 1.50 text  |\0");
}

#[test]
fn copies_overlap() {
    for n in [5, 40, 200, 5000] {
        let bytes: Vec<u8> = (0..n + 9).map(|i| i as u8).collect();
        let (mut up, mut down) = (bytes.clone(), bytes.clone());
        unsafe {
            memory::memcpy(up.as_mut_ptr().add(9), up.as_ptr(), n);
            memory::memcpy(down.as_mut_ptr(), down.as_ptr().add(9), n);
        }
        assert_eq!(up[9..], bytes[..n]);
        assert_eq!(down[..n], bytes[9..]);
    }
}

#[test]
fn finds_and_compares() {
    let text = [b'a'; 300];
    let mut other = text;
    other[299] = b'b';
    unsafe {
        assert_eq!(memory::memcmp(text.as_ptr(), other.as_ptr(), 300), -1);
        assert_eq!(memory::memcmp(text.as_ptr(), other.as_ptr(), 299), 0);
        assert_eq!(memory::memchr(other.as_ptr(), b'b'.into(), 300), other.as_ptr().add(299));
        assert!(memory::memchr(other.as_ptr(), b'b'.into(), 299).is_null());
        assert_eq!(string::strlen(c"seven..".as_ptr().cast()), 7);
    }
}
