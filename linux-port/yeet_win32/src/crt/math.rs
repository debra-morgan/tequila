//! The C runtime's math functions, bit for bit as the runtime the title has now gives them (Wine's
//! ucrtbase.dll, Proton Experimental; compared in against_wine.rs).
//!
//! PengVIn's versions (crates/pengvin-win32/src/crt.rs) call Rust's std, which in port.dll is that
//! same ucrtbase.dll. So the bodies are the `libm` crate (musl in Rust) where its results are the
//! same, and else translated from Wine's copy of musl (libs/musl/src/math: musl is
//! MIT, its exp, log and pow families are Copyright (c) 2017-2018 Arm Limited, MIT; its float trig
//! is FreeBSD's, Copyright (C) 1993 Sun Microsystems; Wine's changes are LGPL-2.1-or-later).
//! Wine reports errors through errno: `_DOMAIN` is EDOM, `_SING` and `_OVERFLOW` ERANGE.

// The constants stand as published.
#![allow(clippy::excessive_precision, clippy::approx_constant)]

use std::ffi::c_int;

use super::tables::*;
use super::{EDOM, ERANGE, set_errno};

/// What an invalid operation gives on x86.
const NAN32: f32 = f32::from_bits(0xffc0_0000);
const NAN64: f64 = f64::from_bits(0xfff8_0000_0000_0000);

#[cold]
fn domain32() -> f32 {
    set_errno(EDOM);
    NAN32
}

#[cold]
fn domain64() -> f64 {
    set_errno(EDOM);
    NAN64
}

/// The result of a pole or an overflow.
#[cold]
fn range<T>(value: T) -> T {
    set_errno(ERANGE);
    value
}

fn quiet32(x: f32) -> f32 {
    f32::from_bits(x.to_bits() | 0x40_0000)
}

fn quiet64(x: f64) -> f64 {
    f64::from_bits(x.to_bits() | 0x8_0000_0000_0000)
}

// Zeros are told by the bits: a subnormal is none, also on a thread that takes them for one.
// `opaque` is there because LLVM turns such a test back into a comparison of floats.

/// `bits`, about which the compiler knows nothing any more. Costs nothing, unlike `black_box`.
#[inline(always)]
fn opaque(mut bits: u64) -> u64 {
    // SAFETY: no instruction.
    unsafe { std::arch::asm!("/* {} */", inout(reg) bits, options(pure, nomem, nostack, preserves_flags)) };
    bits
}

/// The NaN an SSE operation gives when an operand is one: the first operand's if it is one.
#[cold]
fn nan_of32(first: f32, second: f32) -> f32 {
    quiet32(if first.is_nan() { first } else { second })
}

#[cold]
fn nan_of64(first: f64, second: f64) -> f64 {
    quiet64(if first.is_nan() { first } else { second })
}

/// C's `round` to an integer, for `|z| < 2^51`: half away from zero.
#[inline(always)]
fn round_i64(z: f64) -> i64 {
    // The largest double below 0.5: 0.5 itself would carry 0.49999999999999994 to 1.
    let near = z + f64::from_bits(0x3fdf_ffff_ffff_ffff).copysign(z);
    // SAFETY: finite and far inside i64, as the callers checked their range.
    unsafe { near.to_int_unchecked() }
}

// The float trigonometry, on doubles.

const PIO2: f64 = std::f64::consts::FRAC_PI_2;

#[inline(always)]
fn sindf(x: f64) -> f32 {
    const S1: f64 = f64::from_bits(0xbfc5_5555_5555_5555);
    const S2: f64 = f64::from_bits(0x3f81_1111_1111_1111);
    const S3: f64 = f64::from_bits(0xbf2a_01a0_1a01_a01a);
    const S4: f64 = f64::from_bits(0x3ec7_1de3_a556_c734);
    let z = x * x;
    if x > -7.817_583_158_612_251_3e-3 && x < 7.817_583_158_612_251_3e-3 {
        return (x * (1.0 + S1 * z)) as f32;
    }
    let w = z * z;
    let r = S3 + z * S4;
    let s = z * x;
    ((x + s * (S1 + z * S2)) + s * w * r) as f32
}

#[inline(always)]
fn cosdf(x: f64) -> f32 {
    const C0: f64 = -0.5;
    const C1: f64 = f64::from_bits(0x3fa5_5555_5555_5555);
    const C2: f64 = f64::from_bits(0xbf56_c16c_16c1_6c17);
    const C3: f64 = f64::from_bits(0x3efa_01a0_1a01_a01a);
    const C4: f64 = f64::from_bits(0xbe92_7e4f_b778_9f5c);
    let z = x * x;
    if x > -7.816_314_697_265_625e-3 && x < 7.816_314_697_265_625e-3 {
        return (1.0 + C0 * z) as f32;
    }
    (1.0 + z * (C0 + z * (C1 + z * (C2 + z * (C3 + z * C4))))) as f32
}

/// `x` less a multiple of pi/2, and that multiple's last bits. `x` is finite.
#[inline(always)]
fn rem_pio2f(x: f32) -> (i32, f64) {
    // 25+53 bits of pi are enough below 2^28 * pi/2.
    if x.to_bits() & 0x7fff_ffff < 0x4dc9_0fdb {
        const TOINT: f64 = 1.5 / f64::EPSILON;
        const PIO4: f64 = f64::from_bits(0x3fe9_21fb_6000_0000);
        const INVPIO2: f64 = f64::from_bits(0x3fe4_5f30_6dc9_c883);
        const PIO2_1: f64 = f64::from_bits(0x3ff9_21fb_5000_0000);
        const PIO2_1T: f64 = f64::from_bits(0x3e51_10b4_611a_6263);
        let x = f64::from(x);
        let mut f = x * INVPIO2 + TOINT - TOINT;
        // SAFETY: below 2^29.
        let mut n: i32 = unsafe { f.to_int_unchecked() };
        let mut y = x - f * PIO2_1 - f * PIO2_1T;
        if y < -PIO4 {
            n -= 1;
            f -= 1.0;
            y = x - f * PIO2_1 - f * PIO2_1T;
        } else if y > PIO4 {
            n += 1;
            f += 1.0;
            y = x - f * PIO2_1 - f * PIO2_1T;
        }
        return (n, y);
    }
    rem_pio2f_large(x)
}

/// The same from 2^28 * pi/2 up: 2/pi in 24-bit pieces (FreeBSD's k_rem_pio2.c for one piece of
/// `x` and one of the result, as in the libm crate).
#[cold]
fn rem_pio2f_large(x: f32) -> (i32, f64) {
    const TWO_OVER_PI: [i32; 12] = [
        0xa2_f983, 0x6e_4e44, 0x15_29fc, 0x27_57d1, 0xf5_34dd, 0xc0_db62, 0x95_993c, 0x43_9041,
        0xfe_5163, 0xab_debb, 0xc5_61b7, 0x24_6e3a,
    ];
    const PIO2_PARTS: [f64; 4] = [
        f64::from_bits(0x3ff9_21fb_4000_0000),
        f64::from_bits(0x3e74_442d_0000_0000),
        f64::from_bits(0x3cf8_4698_8000_0000),
        f64::from_bits(0x3b78_cc51_6000_0000),
    ];
    const P24: f64 = 16_777_216.0;
    const JK: usize = 3;
    let power = |e: i32| f64::from_bits(((0x3ff + e) as u64) << 52);

    // |x| = mantissa * 2^e0, the mantissa an integer of 24 bits.
    let ix = x.to_bits() & 0x7fff_ffff;
    let e0 = (ix >> 23) as i32 - (0x7f + 23);
    let mantissa = f64::from(f32::from_bits(ix - ((e0 as u32) << 23)));
    let jv = ((e0 - 3) / 24).max(0);
    let mut q0 = e0 - 24 * (jv + 1);
    let piece = |i: usize| mantissa * f64::from(TWO_OVER_PI[jv as usize + i]);
    let (mut q, mut iq) = ([0f64; 8], [0i32; 8]);
    let mut jz = JK;
    let (mut z, mut n, mut ih);
    loop {
        for (i, q) in q.iter_mut().enumerate().take(jz + 1) {
            *q = piece(i);
        }
        z = q[jz];
        for (i, j) in (1..=jz).rev().enumerate() {
            let fw = f64::from((z / P24) as i32);
            iq[i] = (z - P24 * fw) as i32;
            z = q[j - 1] + fw;
        }
        z *= power(q0);
        z -= 8.0 * (z * 0.125).floor();
        n = z as i32;
        z -= f64::from(n);
        ih = 0;
        if q0 > 0 {
            let i = iq[jz - 1] >> (24 - q0);
            n += i;
            iq[jz - 1] -= i << (24 - q0);
            ih = iq[jz - 1] >> (23 - q0);
        } else if q0 == 0 {
            ih = iq[jz - 1] >> 23;
        } else if z >= 0.5 {
            ih = 2;
        }
        if ih > 0 {
            // The fraction is above a half: 1 less it.
            n += 1;
            let mut carry = false;
            for i in &mut iq[..jz] {
                if carry {
                    *i = 0xff_ffff - *i;
                } else if *i != 0 {
                    carry = true;
                    *i = 0x100_0000 - *i;
                }
            }
            match q0 {
                1 => iq[jz - 1] &= 0x7f_ffff,
                2 => iq[jz - 1] &= 0x3f_ffff,
                _ => {}
            }
            if ih == 2 {
                z = 1.0 - z;
                if carry {
                    z -= power(q0);
                }
            }
        }
        if z == 0.0 && iq[JK..jz].iter().all(|&i| i == 0) {
            // Too many leading zeros: more terms.
            jz += (1..JK).find(|&k| iq[JK - k] != 0).unwrap_or(JK);
            continue;
        }
        break;
    }
    if z == 0.0 {
        loop {
            jz -= 1;
            q0 -= 24;
            if iq[jz] != 0 {
                break;
            }
        }
    } else {
        z *= power(-q0);
        if z >= P24 {
            let fw = f64::from((z / P24) as i32);
            iq[jz] = (z - P24 * fw) as i32;
            jz += 1;
            q0 += 24;
            iq[jz] = fw as i32;
        } else {
            iq[jz] = z as i32;
        }
    }
    let mut unit = power(q0);
    for i in (0..=jz).rev() {
        q[i] = unit * f64::from(iq[i]);
        unit /= P24;
    }
    // The smallest products first.
    let y: f64 = (0..=jz).fold(0.0, |sum, i| {
        sum + PIO2_PARTS.iter().zip(&q[i..=jz]).fold(0.0, |part, (p, q)| part + p * q)
    });
    let y = if ih == 0 { y } else { -y };
    if x < 0.0 { (-(n & 7), -y) } else { (n & 7, y) }
}

pub fn sinf(x: f32) -> f32 {
    let ix = x.to_bits() & 0x7fff_ffff;
    let negative = x.to_bits() >> 31 != 0;
    let d = f64::from(x);
    if ix <= 0x3f49_0fda {
        // |x| <= pi/4; below 2^-12 it is x.
        return if ix < 0x3980_0000 { x } else { sindf(d) };
    }
    if ix <= 0x407b_53d1 {
        if ix <= 0x4016_cbe3 {
            return if negative { -cosdf(d + PIO2) } else { cosdf(d - PIO2) };
        }
        return sindf(if negative { -(d + 2.0 * PIO2) } else { -(d - 2.0 * PIO2) });
    }
    if ix <= 0x40e2_31d5 {
        if ix <= 0x40af_eddf {
            return if negative { cosdf(d + 3.0 * PIO2) } else { -cosdf(d - 3.0 * PIO2) };
        }
        return sindf(if negative { d + 4.0 * PIO2 } else { d - 4.0 * PIO2 });
    }
    if ix >= 0x7f80_0000 {
        return if x.is_nan() { quiet32(x) } else { domain32() };
    }
    let (n, y) = rem_pio2f(x);
    match n & 3 {
        0 => sindf(y),
        1 => cosdf(y),
        2 => sindf(-y),
        _ => -cosdf(y),
    }
}

pub fn cosf(x: f32) -> f32 {
    let ix = x.to_bits() & 0x7fff_ffff;
    let negative = x.to_bits() >> 31 != 0;
    let d = f64::from(x);
    if ix <= 0x3f49_0fda {
        return if ix < 0x3980_0000 { 1.0 } else { cosdf(d) };
    }
    if ix <= 0x407b_53d1 {
        if ix > 0x4016_cbe3 {
            return -cosdf(if negative { d + 2.0 * PIO2 } else { d - 2.0 * PIO2 });
        }
        return sindf(if negative { d + PIO2 } else { PIO2 - d });
    }
    if ix <= 0x40e2_31d5 {
        if ix > 0x40af_eddf {
            return cosdf(if negative { d + 4.0 * PIO2 } else { d - 4.0 * PIO2 });
        }
        return sindf(if negative { -d - 3.0 * PIO2 } else { d - 3.0 * PIO2 });
    }
    if ix >= 0x7f80_0000 {
        return if x.is_nan() { quiet32(x) } else { domain32() };
    }
    let (n, y) = rem_pio2f(x);
    match n & 3 {
        0 => cosdf(y),
        1 => sindf(-y),
        2 => -cosdf(y),
        _ => sindf(y),
    }
}

/// The rational approximation asinf and acosf share.
#[inline(always)]
fn asin_ratio(z: f32) -> f32 {
    let p = z * (1.666_666_7e-1 + z * (-5.116_446e-2 + z * (-1.211_249_33e-2 + z * -3.587_422_5e-3)));
    let q = 1.0 + z * -7.569_827e-1;
    p / q
}

pub fn acosf(x: f32) -> f32 {
    const PIO2_HI: f32 = f32::from_bits(0x3fc9_0fda);
    const PIO2_LO: f32 = f32::from_bits(0x33a2_2168);
    let (hx, ix) = (x.to_bits(), x.to_bits() & 0x7fff_ffff);
    if ix >= 0x3f80_0000 {
        return match (ix == 0x3f80_0000, hx >> 31) {
            (true, 0) => 0.0,
            (true, _) => std::f32::consts::PI,
            _ if x.is_nan() => x,
            _ => domain32(),
        };
    }
    if ix < 0x3f00_0000 {
        if ix <= 0x3280_0000 {
            return std::f32::consts::FRAC_PI_2;
        }
        return PIO2_HI - (x - (PIO2_LO - x * asin_ratio(x * x)));
    }
    if hx >> 31 != 0 {
        let z = (1.0 + x) * 0.5;
        let s = z.sqrt();
        return 2.0 * (PIO2_HI - (s + (asin_ratio(z) * s - PIO2_LO)));
    }
    let z = (1.0 - x) * 0.5;
    let s = z.sqrt();
    let df = f32::from_bits(s.to_bits() & 0xffff_f000);
    let c = (z - df * df) / (s + df);
    let w = asin_ratio(z) * s + c;
    2.0 * (df + w)
}

pub fn asinf(x: f32) -> f32 {
    const PIO4_HI: f32 = 0.785_398_1;
    const PIO2_LO: f32 = 7.549_789_4e-8;
    let ix = x.to_bits() & 0x7fff_ffff;
    if ix >= 0x3f80_0000 {
        if ix == 0x3f80_0000 {
            return (f64::from(x) * PIO2) as f32;
        }
        return if x.is_nan() { x } else { domain32() };
    }
    if ix < 0x3f00_0000 {
        if (0x0080_0000..0x3980_0000).contains(&ix) {
            return x;
        }
        return x + x * asin_ratio(x * x);
    }
    let z = (1.0 - x.abs()) * 0.5;
    let s = z.sqrt();
    let f = f32::from_bits(s.to_bits() & 0xffff_0000);
    let c = (z - f * f) / (s + f);
    let y = PIO4_HI - (2.0 * s * asin_ratio(z) - (PIO2_LO - 2.0 * c) - (PIO4_HI - 2.0 * f));
    if x.is_sign_negative() { -y } else { y }
}

pub fn erff(x: f32) -> f32 {
    let ix = x.to_bits() & 0x7fff_ffff;
    let negative = x.to_bits() >> 31 != 0;
    if ix >= 0x7f80_0000 {
        return match (x.is_nan(), negative) {
            (true, _) => quiet32(x),
            (_, true) => -1.0,
            _ => 1.0,
        };
    }
    if ix < 0x3f58_0000 {
        if ix < 0x3180_0000 {
            return 0.125 * (8.0 * x + 1.027_033_3 * x);
        }
        let z = x * x;
        let r = 1.283_791_7e-1
            + z * (-3.250_421e-1 + z * (-2.848_175e-2 + z * (-5.770_270_2e-3 + z * -2.376_301_7e-5)));
        let s = 1.0
            + z * (3.979_172_1e-1
                + z * (6.502_225e-2 + z * (5.081_306_3e-3 + z * (1.324_947_4e-4 + z * -3.960_228_2e-6))));
        return x + x * (r / s);
    }
    let y = if ix < 0x40c0_0000 { 1.0 - erfc2(ix, x.abs()) } else { 1.0 };
    if negative { -y } else { y }
}

/// erfc for `0.84375 <= x < 28`.
fn erfc2(ix: u32, x: f32) -> f32 {
    if ix < 0x3fa0_0000 {
        const ERX: f32 = 8.450_629e-1;
        let s = x - 1.0;
        let p = -2.362_118_6e-3
            + s * (4.148_561e-1
                + s * (-3.722_078_8e-1
                    + s * (3.183_466_2e-1
                        + s * (-1.108_946_95e-1 + s * (3.547_830_5e-2 + s * -2.166_375_5e-3)))));
        let q = 1.0
            + s * (1.064_208_8e-1
                + s * (5.403_979_4e-1
                    + s * (7.182_865_6e-2
                        + s * (1.261_712_1e-1 + s * (1.363_708_4e-2 + s * 1.198_450_01e-2)))));
        return 1.0 - ERX - p / q;
    }
    let s = 1.0 / (x * x);
    let (r, d);
    if ix < 0x4036_db6d {
        r = -9.864_944e-3
            + s * (-6.938_585_6e-1
                + s * (-1.055_862_6e1
                    + s * (-6.237_533_2e1
                        + s * (-1.623_966_7e2
                            + s * (-1.846_050_9e2 + s * (-8.128_743_7e1 + s * -9.814_329))))));
        d = 1.0
            + s * (1.965_127_2e1
                + s * (1.376_577_6e2
                    + s * (4.345_658_9e2
                        + s * (6.453_872_7e2
                            + s * (4.290_081_5e2
                                + s * (1.086_350_02e2 + s * (6.570_249_6 + s * -6.042_441_4e-2)))))));
    } else {
        r = -9.864_943e-3
            + s * (-7.992_832_7e-1
                + s * (-1.775_795_6e1
                    + s * (-1.606_363_8e2
                        + s * (-6.375_664_7e2 + s * (-1.025_095_1e3 + s * -4.835_192e2)))));
        d = 1.0
            + s * (3.033_806e1
                + s * (3.257_925_1e2
                    + s * (1.536_729_6e3
                        + s * (3.199_858_2e3
                            + s * (2.553_050_3e3 + s * (4.745_285_3e2 + s * -2.244_095_2e1))))));
    }
    let z = f32::from_bits(x.to_bits() & 0xffff_e000);
    expf(-z * z - 0.5625) * expf((z - x) * (z + x) + r / d) / x
}

// The exponentials of floats, on doubles.

/// `2^(k/32) * 2^r`, `r` in 32nds of a unit scaled as `poly`.
#[inline(always)]
fn exp2f_near(ki: u64, sign_bias: u64, r: f64, poly: &[f64; 3]) -> f32 {
    let t = EXP2F_TAB[(ki % 32) as usize].wrapping_add(ki.wrapping_add(sign_bias) << 47);
    let s = f64::from_bits(t);
    let z = poly[0] * r + poly[1];
    let r2 = r * r;
    let y = poly[2] * r + 1.0;
    let y = z * r2 + y;
    (y * s) as f32
}

pub fn expf(x: f32) -> f32 {
    let top = x.to_bits() >> 20 & 0x7ff;
    if top >= 88f32.to_bits() >> 20 {
        if x == f32::NEG_INFINITY {
            return 0.0;
        }
        if top >= f32::INFINITY.to_bits() >> 20 {
            return if x.is_nan() { quiet32(x) } else { x };
        }
        if x > f32::from_bits(0x42b1_7217) {
            return range(f32::INFINITY);
        }
        if x < f32::from_bits(0xc2cf_f1b4) {
            return 0.0;
        }
    }
    let z = EXP2F_INVLN2_SCALED * f64::from(x);
    let k = round_i64(z);
    exp2f_near(k as u64, 0, z - k as f64, &EXP2F_POLY_SCALED)
}

pub fn exp2f(x: f32) -> f32 {
    let top = x.to_bits() >> 20 & 0x7ff;
    if top >= 128f32.to_bits() >> 20 {
        if x == f32::NEG_INFINITY {
            return 0.0;
        }
        if top >= f32::INFINITY.to_bits() >> 20 {
            return if x.is_nan() { quiet32(x) } else { x };
        }
        if x > 0.0 {
            return range(f32::INFINITY);
        }
        if x <= -150.0 {
            return 0.0;
        }
    }
    let x = f64::from(x);
    let kd = x + EXP2F_SHIFT_SCALED;
    exp2f_near(kd.to_bits(), 0, x - (kd - EXP2F_SHIFT_SCALED), &EXP2F_POLY)
}

pub fn sinhf(x: f32) -> f32 {
    let h = 0.5f32.copysign(x);
    let absx = x.abs();
    let w = absx.to_bits();
    if w < 0x42b1_7217 {
        let t = libm::expm1f(absx);
        if w < 0x3f80_0000 {
            if w < 0x3f80_0000 - (12 << 23) {
                return x;
            }
            return h * (2.0 * t - t * t / (t + 1.0));
        }
        return h * (t + t / (t + 1.0));
    }
    if x.is_nan() {
        return quiet32(x);
    }
    // exp(x - 235 ln2) * 2^234: 2^117 twice.
    const KLN2: f32 = f32::from_bits(0x4322_e3bc);
    let scale = f32::from_bits((0x7f + 117) << 23);
    expf(absx - KLN2) * (2.0 * h * scale) * scale
}

const LOGF_OFF: u32 = 0x3f33_0000;

/// The bits of `x`, positive, with a subnormal's exponent below zero.
#[inline(always)]
fn normal32(x: f32) -> u32 {
    if x.to_bits() < 0x0080_0000 { (x * 8_388_608.0).to_bits().wrapping_sub(23 << 23) } else { x.to_bits() }
}

pub fn logf(x: f32) -> f32 {
    let ix = x.to_bits();
    if ix == 0x3f80_0000 {
        return 0.0;
    }
    if ix.wrapping_sub(0x0080_0000) >= 0x7f00_0000 {
        if (opaque(ix.into()) as u32) << 1 == 0 {
            return range(f32::NEG_INFINITY);
        }
        if x.is_nan() || x == f32::INFINITY {
            return x;
        }
        if ix >> 31 != 0 {
            return domain32();
        }
    }
    let ix = normal32(x);
    let tmp = ix.wrapping_sub(LOGF_OFF);
    let [invc, logc] = LOGF_TAB[(tmp >> 19) as usize % 16];
    let k = tmp as i32 >> 23;
    let z = f64::from(f32::from_bits(ix.wrapping_sub(tmp & 0xff80_0000)));
    let r = z * invc - 1.0;
    let y0 = logc + f64::from(k) * LOGF_LN2;
    let r2 = r * r;
    let y = LOGF_POLY[1] * r + LOGF_POLY[2];
    let y = LOGF_POLY[0] * r2 + y;
    (y * r2 + (y0 + r)) as f32
}

pub fn log2f(x: f32) -> f32 {
    let ix = x.to_bits();
    if ix == 0x3f80_0000 {
        return 0.0;
    }
    if ix.wrapping_sub(0x0080_0000) >= 0x7f00_0000 {
        if (opaque(ix.into()) as u32) << 1 == 0 {
            return range(f32::NEG_INFINITY);
        }
        if x.is_nan() || x == f32::INFINITY {
            return x;
        }
        if ix >> 31 != 0 {
            return domain32();
        }
    }
    let ix = normal32(x);
    let tmp = ix.wrapping_sub(LOGF_OFF);
    let [invc, logc] = LOG2F_TAB[(tmp >> 19) as usize % 16];
    let k = tmp as i32 >> 23;
    let z = f64::from(f32::from_bits(ix.wrapping_sub(tmp & 0xff80_0000)));
    let r = z * invc - 1.0;
    let y0 = logc + f64::from(k);
    let r2 = r * r;
    let y = LOG2F_POLY[1] * r + LOG2F_POLY[2];
    let y = LOG2F_POLY[0] * r2 + y;
    let p = LOG2F_POLY[3] * r + y0;
    (y * r2 + p) as f32
}

/// Whether the float is 0, infinite or NaN.
fn zero_inf_nan32(bits: u32) -> bool {
    bits.wrapping_mul(2).wrapping_sub(1) >= 2 * 0x7f80_0000 - 1
}

#[derive(PartialEq)]
enum Int {
    No,
    Odd,
    Even,
}

fn int_kind32(bits: u32) -> Int {
    let e = bits >> 23 & 0xff;
    if e < 0x7f {
        return Int::No;
    }
    if e > 0x7f + 23 {
        return Int::Even;
    }
    let unit = 1u32 << (0x7f + 23 - e);
    if bits & (unit - 1) != 0 {
        Int::No
    } else if bits & unit != 0 {
        Int::Odd
    } else {
        Int::Even
    }
}

pub fn powf(x: f32, y: f32) -> f32 {
    let (mut ix, iy) = (x.to_bits(), y.to_bits());
    let mut sign_bias = 0;
    if ix.wrapping_sub(0x0080_0000) >= 0x7f00_0000 || zero_inf_nan32(iy) {
        if zero_inf_nan32(iy) {
            if y == 0.0 || x == 1.0 {
                return 1.0;
            }
            if x.is_nan() || y.is_nan() {
                return nan_of32(x, y);
            }
            if x == -1.0 {
                return 1.0;
            }
            return if (x.abs() < 1.0) == (y > 0.0) { 0.0 } else { f32::INFINITY };
        }
        if zero_inf_nan32(ix) {
            let mut x2 = if x.is_nan() { quiet32(x) } else { x * x };
            if ix >> 31 != 0 && int_kind32(iy) == Int::Odd {
                x2 = -x2;
            }
            if iy >> 31 == 0 {
                return x2;
            }
            return if x2 == 0.0 { range(1.0 / x2) } else { 1.0 / x2 };
        }
        if ix >> 31 != 0 {
            match int_kind32(iy) {
                Int::No => return domain32(),
                Int::Odd => sign_bias = 1 << 16,
                Int::Even => {}
            }
            ix &= 0x7fff_ffff;
        }
        ix = normal32(f32::from_bits(ix));
    }
    // y * log2(x), in 32nds.
    let tmp = ix.wrapping_sub(LOGF_OFF);
    let [invc, logc] = POWF_LOG2_TAB[(tmp >> 19) as usize % 16];
    let top = tmp & 0xff80_0000;
    let z = f64::from(f32::from_bits(ix.wrapping_sub(top)));
    let k = top as i32 >> 18;
    let r = z * invc - 1.0;
    let y0 = logc + f64::from(k);
    let r2 = r * r;
    let a = &POWF_LOG2_POLY;
    let p1 = a[0] * r + a[1];
    let p2 = a[2] * r + a[3];
    let r4 = r2 * r2;
    let q = a[4] * r + y0;
    let q = p2 * r2 + q;
    let ylogx = f64::from(y) * (p1 * r4 + q);
    if ylogx.to_bits() >> 47 & 0xffff >= (126.0f64 * 32.0).to_bits() >> 47 {
        let sign = if sign_bias != 0 { -1.0f32 } else { 1.0 };
        // 0x1.fffffffd1d571p+6 * 32.
        if ylogx > f64::from_bits(0x40af_ffff_ffd1_d571) {
            return range(sign * f32::INFINITY);
        }
        if ylogx <= -150.0 * 32.0 {
            return sign * 0.0;
        }
    }
    let k = round_i64(ylogx);
    exp2f_near(k as u64, sign_bias, ylogx - k as f64, &EXP2F_POLY_SCALED)
}

// The same family for doubles.

/// `scale * (1 + tmp)` where `scale` is out of a double's range.
#[inline(always)]
fn exp_subnormal(tmp: f64, bits: u64) -> (f64, bool) {
    let bits = bits.wrapping_add(1022 << 52);
    let scale = f64::from_bits(bits);
    let mut y = scale + scale * tmp;
    let small = y.abs() < 1.0;
    if small {
        // Rounds once, at the subnormal's precision.
        let one = if y < 0.0 { -1.0 } else { 1.0 };
        let lo = scale - y + scale * tmp;
        let hi = one + y;
        let lo = one - hi + y + lo;
        y = (hi + lo) - one;
        if y == 0.0 {
            y = f64::from_bits(bits & 1 << 63);
        }
    }
    (f64::MIN_POSITIVE * y, small)
}

#[cold]
fn exp_special(tmp: f64, bits: u64, k: i64) -> f64 {
    if k as i32 >= 0 {
        let scale = f64::from_bits(bits.wrapping_sub(1009 << 52));
        let y = f64::from_bits((1023 + 1009) << 52) * (scale + scale * tmp);
        return if y.is_infinite() { range(y) } else { y };
    }
    exp_subnormal(tmp, bits).0
}

const EXP_TINY: u32 = 0x3ff - 54;
const EXP_LARGE: u32 = 0x3ff + 9;

#[inline(always)]
fn top12(x: f64) -> u32 {
    (x.to_bits() >> 52) as u32
}

/// `exp(x + tail)`, times -1 when `sign_bias` is 0x800 << 7.
#[inline(always)]
fn exp_near(x: f64, xtail: f64, sign_bias: u64, special: bool) -> f64 {
    let z = EXP_INVLN2N * x;
    let k = round_i64(z);
    let kd = k as f64;
    let r = x + kd * EXP_NEGLN2HIN + kd * EXP_NEGLN2LON + xtail;
    let i = 2 * (k as usize % 128);
    let tail = f64::from_bits(EXP_TAB[i]);
    let bits = EXP_TAB[i + 1].wrapping_add((k as u64).wrapping_add(sign_bias) << 45);
    let r2 = r * r;
    let c = &EXP_POLY;
    let tmp = tail + r + r2 * (c[0] + r * c[1]) + r2 * r2 * (c[2] + r * c[3]);
    if special {
        return exp_special(tmp, bits, k);
    }
    let scale = f64::from_bits(bits);
    scale + scale * tmp
}

pub fn exp(x: f64) -> f64 {
    let top = top12(x) & 0x7ff;
    let mut special = false;
    if top.wrapping_sub(EXP_TINY) >= EXP_LARGE - EXP_TINY {
        if top < EXP_TINY {
            return 1.0 + x;
        }
        if top >= 0x409 {
            if x.is_nan() {
                set_errno(EDOM);
                return x;
            }
            return match (x > 0.0, x.is_infinite()) {
                (false, _) => 0.0,
                (true, true) => x,
                (true, false) => range(f64::INFINITY),
            };
        }
        special = true;
    }
    exp_near(x, 0.0, 0, special)
}

pub fn exp2(x: f64) -> f64 {
    let top = top12(x) & 0x7ff;
    let mut special = false;
    if top.wrapping_sub(EXP_TINY) >= EXP_LARGE - EXP_TINY {
        if top < EXP_TINY {
            return 1.0 + x;
        }
        if top >= 0x409 {
            if x == f64::NEG_INFINITY {
                return 0.0;
            }
            if top >= 0x7ff {
                return if x.is_nan() { quiet64(x) } else { x };
            }
            if x > 0.0 {
                return range(f64::INFINITY);
            }
            if x <= -2_147_483_648.0 {
                return 0.0;
            }
            if x <= -1075.0 {
                return range(0.0);
            }
        }
        special = x.abs() > 928.0;
    }
    let kd = x + EXP_EXP2_SHIFT;
    let ki = kd.to_bits();
    let r = x - (kd - EXP_EXP2_SHIFT);
    let i = 2 * (ki as usize % 128);
    let tail = f64::from_bits(EXP_TAB[i]);
    let bits = EXP_TAB[i + 1].wrapping_add(ki << 45);
    let r2 = r * r;
    let c = &EXP2_POLY;
    let tmp = tail + r * c[0] + r2 * (c[1] + r * c[2]) + r2 * r2 * (c[3] + r * c[4]);
    if special {
        if ki & 0x8000_0000 == 0 {
            let scale = f64::from_bits(bits.wrapping_sub(1 << 52));
            return 2.0 * (scale + scale * tmp);
        }
        return exp_subnormal(tmp, bits).0;
    }
    let scale = f64::from_bits(bits);
    scale + scale * tmp
}

const LOG_OFF: u64 = 0x3fe6_0000_0000_0000;
const TWO52: f64 = 4_503_599_627_370_496.0;

/// The bits of `x`, positive, with a subnormal's exponent below zero.
#[inline(always)]
fn normal64(x: f64) -> u64 {
    if x.to_bits() < 1 << 52 { (x * TWO52).to_bits().wrapping_sub(52 << 52) } else { x.to_bits() }
}

pub fn log(x: f64) -> f64 {
    let ix = x.to_bits();
    // Within 1 - 0x1p-4 .. 1 + 0x1.09p-4.
    const LO: u64 = 0x3fee_0000_0000_0000;
    const HI: u64 = 0x3ff1_0900_0000_0000;
    if ix.wrapping_sub(LO) < HI - LO {
        if x == 1.0 {
            return 0.0;
        }
        let b = &LOG_POLY1;
        let r = x - 1.0;
        let r2 = r * r;
        let r3 = r * r2;
        let y = r3
            * (b[1]
                + r * b[2]
                + r2 * b[3]
                + r3 * (b[4] + r * b[5] + r2 * b[6] + r3 * (b[7] + r * b[8] + r2 * b[9] + r3 * b[10])));
        let w = r * 134_217_728.0;
        let rhi = r + w - w;
        let rlo = r - rhi;
        let w = rhi * rhi * b[0];
        let hi = r + w;
        let mut lo = r - hi + w;
        lo += b[0] * rlo * (rhi + r);
        return (y + lo) + hi;
    }
    if (ix >> 48).wrapping_sub(0x10) >= 0x7fe0 {
        if opaque(ix) << 1 == 0 {
            return range(f64::NEG_INFINITY);
        }
        if x.is_nan() || x == f64::INFINITY {
            return x;
        }
        if ix >> 63 != 0 {
            return domain64();
        }
    }
    let ix = normal64(x);
    let tmp = ix.wrapping_sub(LOG_OFF);
    let i = (tmp >> 45) as usize % 128;
    let kd = (tmp as i64 >> 52) as f64;
    let z = f64::from_bits(ix.wrapping_sub(tmp & 0xfff << 52));
    let ([invc, logc], [chi, clo]) = (LOG_TAB[i], LOG_TAB2[i]);
    let r = (z - chi - clo) * invc;
    let w = kd * LOG_LN2HI + logc;
    let hi = w + r;
    let lo = w - hi + r + kd * LOG_LN2LO;
    let r2 = r * r;
    let a = &LOG_POLY;
    lo + r2 * a[0] + r * r2 * (a[1] + r * a[2] + r2 * (a[3] + r * a[4])) + hi
}

#[inline(always)]
fn high_half(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0xffff_ffff_0000_0000)
}

pub fn log2(x: f64) -> f64 {
    let ix = x.to_bits();
    // Within 1 - 0x1.5b51p-5 .. 1 + 0x1.6ab2p-5.
    const LO: u64 = (1.0f64 - 88_913.0 / 2_097_152.0).to_bits();
    const HI: u64 = (1.0f64 + 92_850.0 / 2_097_152.0).to_bits();
    if ix.wrapping_sub(LO) < HI - LO {
        if x == 1.0 {
            return 0.0;
        }
        let b = &LOG2_POLY1;
        let r = x - 1.0;
        let rhi = high_half(r);
        let rlo = r - rhi;
        let hi = rhi * LOG2_INVLN2HI;
        let mut lo = rlo * LOG2_INVLN2HI + r * LOG2_INVLN2LO;
        let r2 = r * r;
        let r4 = r2 * r2;
        let p = r2 * (b[0] + r * b[1]);
        let y = hi + p;
        lo += hi - y + p;
        lo += r4
            * (b[2]
                + r * b[3]
                + r2 * (b[4] + r * b[5])
                + r4 * (b[6] + r * b[7] + r2 * (b[8] + r * b[9])));
        return y + lo;
    }
    if (ix >> 48).wrapping_sub(0x10) >= 0x7fe0 {
        if opaque(ix) << 1 == 0 {
            return range(f64::NEG_INFINITY);
        }
        if x.is_nan() || x == f64::INFINITY {
            return x;
        }
        if ix >> 63 != 0 {
            return domain64();
        }
    }
    let ix = normal64(x);
    let tmp = ix.wrapping_sub(LOG_OFF);
    let i = (tmp >> 46) as usize % 64;
    let kd = (tmp as i64 >> 52) as f64;
    let z = f64::from_bits(ix.wrapping_sub(tmp & 0xfff << 52));
    let ([invc, logc], [chi, clo]) = (LOG2_TAB[i], LOG2_TAB2[i]);
    let r = (z - chi - clo) * invc;
    let rhi = high_half(r);
    let rlo = r - rhi;
    let t1 = rhi * LOG2_INVLN2HI;
    let t2 = rlo * LOG2_INVLN2HI + r * LOG2_INVLN2LO;
    let t3 = kd + logc;
    let hi = t3 + t1;
    let lo = t3 - hi + t1 + t2;
    let r2 = r * r;
    let r4 = r2 * r2;
    let a = &LOG2_POLY;
    let p = a[0] + r * a[1] + r2 * (a[2] + r * a[3]) + r4 * (a[4] + r * a[5]);
    lo + r2 * p + hi
}

fn zero_inf_nan64(bits: u64) -> bool {
    bits.wrapping_mul(2).wrapping_sub(1) >= 2 * (0x7ff << 52) - 1
}

fn int_kind64(bits: u64) -> Int {
    let e = bits >> 52 & 0x7ff;
    if e < 0x3ff {
        return Int::No;
    }
    if e > 0x3ff + 52 {
        return Int::Even;
    }
    let unit = 1u64 << (0x3ff + 52 - e);
    if bits & (unit - 1) != 0 {
        Int::No
    } else if bits & unit != 0 {
        Int::Odd
    } else {
        Int::Even
    }
}

/// log(x) as a sum, the second part about 15 bits below the first.
#[inline(always)]
fn log_pair(ix: u64) -> (f64, f64) {
    let tmp = ix.wrapping_sub(0x3fe6_9555_0000_0000);
    let i = (tmp >> 45) as usize % 128;
    let kd = (tmp as i64 >> 52) as f64;
    let iz = ix.wrapping_sub(tmp & 0xfff << 52);
    let z = f64::from_bits(iz);
    let [invc, logc, logctail] = POW_LOG_TAB[i];
    // rhi, rlo and rhi * rhi are exact.
    let zhi = high_half(f64::from_bits(iz.wrapping_add(1 << 31)));
    let zlo = z - zhi;
    let rhi = zhi * invc - 1.0;
    let rlo = zlo * invc;
    let r = rhi + rlo;
    let t1 = kd * LOG_LN2HI + logc;
    let t2 = t1 + r;
    let lo1 = kd * LOG_LN2LO + logctail;
    let lo2 = t1 - t2 + r;
    let a = &POW_LOG_POLY;
    let ar = a[0] * r;
    let ar2 = r * ar;
    let ar3 = r * ar2;
    let arhi = a[0] * rhi;
    let arhi2 = rhi * arhi;
    let hi = t2 + arhi2;
    let lo3 = rlo * (ar + arhi);
    let lo4 = t2 - hi + arhi2;
    let p = ar3 * (a[1] + r * a[2] + ar2 * (a[3] + r * a[4] + ar2 * (a[5] + r * a[6])));
    let lo = lo1 + lo2 + lo3 + lo4 + p;
    let y = hi + lo;
    (y, hi - y + lo)
}

pub fn pow(x: f64, y: f64) -> f64 {
    let (mut ix, iy) = (x.to_bits(), y.to_bits());
    let (topx, topy) = (top12(x), top12(y) & 0x7ff);
    let mut sign_bias = 0;
    let y_far = topy.wrapping_sub(0x3be) >= 0x43e - 0x3be;
    if topx.wrapping_sub(1) >= 0x7ff - 1 || y_far {
        if zero_inf_nan64(iy) {
            if y == 0.0 || x == 1.0 {
                return 1.0;
            }
            if x.is_nan() || y.is_nan() {
                return nan_of64(x, y);
            }
            if x == -1.0 {
                return 1.0;
            }
            return if (x.abs() < 1.0) == (y > 0.0) { 0.0 } else { f64::INFINITY };
        }
        if zero_inf_nan64(ix) {
            let mut x2 = if x.is_nan() { quiet64(x) } else { x * x };
            if ix >> 63 != 0 && int_kind64(iy) == Int::Odd {
                x2 = -x2;
            }
            if iy >> 63 == 0 {
                return x2;
            }
            return if x2 == 0.0 { range(1.0 / x2) } else { 1.0 / x2 };
        }
        if ix >> 63 != 0 {
            match int_kind64(iy) {
                Int::No => return domain64(),
                Int::Odd => sign_bias = 0x800 << 7,
                Int::Even => {}
            }
            ix &= !(1 << 63);
        }
        if y_far {
            const ONE: u64 = 1f64.to_bits();
            if ix == ONE {
                return 1.0;
            }
            if topy < 0x3be {
                return if ix > ONE { 1.0 + y } else { 1.0 - y };
            }
            return if (ix > ONE) == (y > 0.0) { range(f64::INFINITY) } else { 0.0 };
        }
        ix = normal64(f64::from_bits(ix));
    }
    let (hi, lo) = log_pair(ix);
    const TOP37: u64 = u64::MAX << 27;
    let yhi = f64::from_bits(iy & TOP37);
    let ylo = y - yhi;
    let lhi = f64::from_bits(hi.to_bits() & TOP37);
    let llo = hi - lhi + lo;
    let ehi = yhi * lhi;
    let elo = ylo * lhi + y * llo;

    let top = top12(ehi) & 0x7ff;
    let mut special = false;
    if top.wrapping_sub(EXP_TINY) >= EXP_LARGE - EXP_TINY {
        let sign = if sign_bias != 0 { -1.0 } else { 1.0 };
        if top < EXP_TINY {
            return sign * (1.0 + ehi);
        }
        if top >= 0x409 {
            return if ehi < 0.0 { sign * 0.0 } else { range(sign * f64::INFINITY) };
        }
        special = true;
    }
    exp_near(ehi, elo, sign_bias, special)
}

// The functions whose results are the `libm` crate's, with Wine's errors.

/// Of a function whose only error is an argument outside its domain.
#[inline(always)]
fn or_domain64(x: f64, result: f64) -> f64 {
    if result.is_nan() && !x.is_nan() { domain64() } else { result }
}

pub fn sin(x: f64) -> f64 {
    or_domain64(x, libm::sin(x))
}

pub fn cos(x: f64) -> f64 {
    or_domain64(x, libm::cos(x))
}

pub fn tan(x: f64) -> f64 {
    or_domain64(x, libm::tan(x))
}

pub fn tanf(x: f32) -> f32 {
    let y = libm::tanf(x);
    if y.is_nan() && !x.is_nan() { domain32() } else { y }
}

pub fn asin(x: f64) -> f64 {
    if x.is_nan() { x } else { or_domain64(x, libm::asin(x)) }
}

pub fn acos(x: f64) -> f64 {
    if x.is_nan() { x } else { or_domain64(x, libm::acos(x)) }
}

pub fn atan2(y: f64, x: f64) -> f64 {
    if x.is_nan() || y.is_nan() { nan_of64(x, y) } else { libm::atan2(y, x) }
}

pub fn atan2f(y: f32, x: f32) -> f32 {
    if x.is_nan() || y.is_nan() { nan_of32(x, y) } else { libm::atan2f(y, x) }
}

pub fn log10f(mut x: f32) -> f32 {
    let mut ix = x.to_bits();
    let mut k = 0;
    if ix.wrapping_sub(0x0080_0000) >= 0x7f00_0000 {
        if opaque(ix.into()) as u32 & 0x7fff_ffff == 0 {
            return range(f32::NEG_INFINITY);
        }
        if x.is_nan() || x == f32::INFINITY {
            return x;
        }
        if ix >> 31 != 0 {
            return domain32();
        }
        k = -25;
        x *= 33_554_432.0;
        ix = x.to_bits();
    } else if ix == 0x3f80_0000 {
        return 0.0;
    }
    ix = ix.wrapping_add(0x3f80_0000 - 0x3f35_04f3);
    k += (ix >> 23) as i32 - 0x7f;
    let f = f32::from_bits((ix & 0x007f_ffff) + 0x3f35_04f3) - 1.0;
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (0.400_009_721_52 + w * 0.242_790_788_41);
    let t2 = z * (0.666_666_626_93 + w * 0.284_987_866_88);
    let r = t2 + t1;
    let half = 0.5 * f * f;
    let hi = f32::from_bits((f - half).to_bits() & 0xffff_f000);
    let lo = f - hi - half + s * (half + r);
    let k = k as f32;
    const IVLN10HI: f32 = 4.343_261_718_8e-1;
    const IVLN10LO: f32 = -3.168_997_136_5e-5;
    k * 7.903_415_166_8e-7 + (lo + hi) * IVLN10LO + lo * IVLN10HI + hi * IVLN10HI + k * 3.010_292_053_2e-1
}

/// On the bits, so that a subnormal rounds up to 1 whatever the thread takes it for.
pub fn ceilf(x: f32) -> f32 {
    let ix = x.to_bits();
    let e = (ix >> 23 & 0xff) as i32 - 0x7f;
    if e >= 23 {
        return x;
    }
    if e >= 0 {
        let part = 0x007f_ffff >> e;
        if ix & part == 0 {
            return x;
        }
        let up = if ix >> 31 == 0 { part } else { 0 };
        return f32::from_bits((ix + up) & !part);
    }
    f32::from_bits(match ix {
        0 => 0,
        0x8000_0000.. => 0x8000_0000,
        _ => 0x3f80_0000,
    })
}

pub fn cbrtf(x: f32) -> f32 {
    let mut ix = x.to_bits();
    let mut hx = ix & 0x7fff_ffff;
    if hx >= 0x7f80_0000 {
        return x + x;
    }
    if hx < 0x0080_0000 {
        if hx == 0 {
            return x;
        }
        ix = (x * 16_777_216.0).to_bits();
        hx = (ix & 0x7fff_ffff) / 3 + 642_849_266;
    } else {
        hx = hx / 3 + 709_958_130;
    }
    let x = f64::from(x);
    let mut t = f64::from(f32::from_bits(ix & 0x8000_0000 | hx));
    for _ in 0..2 {
        let r = t * t * t;
        t = t * (x + x + r) / (x + r + r);
    }
    t as f32
}

pub fn fmod(x: f64, y: f64) -> f64 {
    if x.is_infinite() {
        set_errno(EDOM);
    }
    libm::fmod(x, y)
}

pub fn fmodf(x: f32, y: f32) -> f32 {
    if x.is_infinite() {
        set_errno(EDOM);
    }
    libm::fmodf(x, y)
}

pub fn ieee_remainderf(x: f32, y: f32) -> f32 {
    if y == 0.0 || x.is_infinite() {
        set_errno(EDOM);
    }
    let (sign_x, sign_y) = (x.to_bits() >> 31 != 0, y.to_bits() >> 31 != 0);
    let (mut ux, mut uy) = (x.to_bits() & 0x7fff_ffff, y.to_bits() & 0x7fff_ffff);
    if uy == 0 || uy > 0x7f80_0000 || ux >= 0x7f80_0000 {
        return if x.is_nan() || y.is_nan() { nan_of32(x, y) } else { NAN32 };
    }
    if ux == 0 {
        return x;
    }
    // The mantissa with its leading 1, and the exponent below 1 for a subnormal.
    let normal = |u: u32| match (u >> 23) as i32 {
        0 => {
            let shift = u.leading_zeros() as i32 - 8;
            (u << shift, 1 - shift)
        }
        e => (u & 0x007f_ffff | 0x0080_0000, e),
    };
    let ((mx, mut ex), (my, ey)) = (normal(ux), normal(uy));
    (ux, uy) = (mx, my);
    let mut q = 0u32;
    if ex < ey {
        if ex + 1 != ey {
            return x;
        }
    } else {
        while ex > ey {
            if ux >= uy {
                ux -= uy;
                q += 1;
            }
            ux <<= 1;
            q <<= 1;
            ex -= 1;
        }
        if ux >= uy {
            ux -= uy;
            q += 1;
        }
        if ux == 0 {
            ex = -30;
        } else {
            let shift = ux.leading_zeros() as i32 - 8;
            ux <<= shift;
            ex -= shift;
        }
    }
    let ux = if ex > 0 { (ux - 0x0080_0000) | ((ex as u32) << 23) } else { ux.checked_shr((1 - ex) as u32).unwrap_or(0) };
    let mut rest = f32::from_bits(ux);
    let y = if sign_y { -y } else { y };
    if ex == ey || ex + 1 == ey && (2.0 * rest > y || 2.0 * rest == y && q & 1 == 1) {
        rest -= y;
    }
    if sign_x { -rest } else { rest }
}

/// ERANGE for a neighbour that is infinite, subnormal or zero.
fn neighbour(y: f32) -> f32 {
    let e = y.to_bits() & 0x7f80_0000;
    if e == 0x7f80_0000 || e == 0 { range(y) } else { y }
}

pub fn nextafterf(x: f32, y: f32) -> f32 {
    if x.is_nan() || y.is_nan() {
        return nan_of32(y, x);
    }
    if x.to_bits() == y.to_bits() {
        return if y.to_bits() & 0x7f80_0000 == 0 { range(y) } else { y };
    }
    let (ax, ay) = (x.to_bits() & 0x7fff_ffff, y.to_bits() & 0x7fff_ffff);
    if ax == 0 && ay == 0 {
        return y;
    }
    neighbour(f32::from_bits(if ax == 0 {
        y.to_bits() & 0x8000_0000 | 1
    } else if ax > ay || x.is_sign_negative() != y.is_sign_negative() {
        x.to_bits() - 1
    } else {
        x.to_bits() + 1
    }))
}

/// `long double` is a double in the Windows ABI.
pub fn nexttowardf(x: f32, y: f64) -> f32 {
    if x.is_nan() || y.is_nan() {
        return if x.is_nan() { quiet32(x) } else { y as f32 };
    }
    let wide = f64::from(x);
    if wide == y {
        return y as f32;
    }
    let bits = x.to_bits();
    neighbour(f32::from_bits(if x == 0.0 {
        y.is_sign_negative().then_some(1 << 31).unwrap_or(0) | 1
    } else if (wide < y) == x.is_sign_positive() {
        bits + 1
    } else {
        bits - 1
    }))
}

/// `long` is 32 bits.
pub fn lroundf(x: f32) -> i32 {
    let y = libm::roundf(x);
    if y != (y as i32) as f32 || y >= 2_147_483_648.0 {
        set_errno(EDOM);
        return 0;
    }
    y as i32
}

pub fn modf(x: f64) -> (f64, f64) {
    let bits = x.to_bits();
    let sign = bits & 1 << 63;
    let e = (bits >> 52 & 0x7ff) as i32 - 0x3ff;
    if e >= 52 {
        return if x.is_nan() { (x, x) } else { (f64::from_bits(sign), x) };
    }
    if e < 0 {
        return (x, f64::from_bits(sign));
    }
    let mask = u64::MAX >> 12 >> e;
    if bits & mask == 0 {
        return (f64::from_bits(sign), x);
    }
    let whole = f64::from_bits(bits & !mask);
    (x - whole, whole)
}

pub fn modff(x: f32) -> (f32, f32) {
    let bits = x.to_bits();
    let sign = bits & 1 << 31;
    let e = (bits >> 23 & 0xff) as i32 - 0x7f;
    if e >= 23 {
        return if x.is_nan() { (x, x) } else { (f32::from_bits(sign), x) };
    }
    if e < 0 {
        return (x, f32::from_bits(sign));
    }
    let mask = 0x007f_ffffu32 >> e;
    if bits & mask == 0 {
        return (f32::from_bits(sign), x);
    }
    let whole = f32::from_bits(bits & !mask);
    (x - whole, whole)
}

/// `_FPCLASSIFY`'s classes.
fn class(is: std::num::FpCategory) -> i16 {
    match is {
        std::num::FpCategory::Nan => 2,
        std::num::FpCategory::Infinite => 1,
        std::num::FpCategory::Zero => 0,
        std::num::FpCategory::Subnormal => -2,
        std::num::FpCategory::Normal => -1,
    }
}

// The exports.

macro_rules! one {
    ($t:ident: $($name:literal $f:ident $inner:ident;)*) => { $(
        #[unsafe(export_name = $name)]
        pub extern "win64" fn $f(x: $t) -> $t {
            $inner(x)
        }
    )* };
}

macro_rules! two {
    ($t:ident: $($name:literal $f:ident $inner:ident;)*) => { $(
        #[unsafe(export_name = $name)]
        pub extern "win64" fn $f(x: $t, y: $t) -> $t {
            $inner(x, y)
        }
    )* };
}

use libm::{atan, atanf};

one! { f32:
    "pw32_acosf" crt_acosf acosf;
    "pw32_asinf" crt_asinf asinf;
    "pw32_atanf" crt_atanf atanf;
    "pw32_cbrtf" crt_cbrtf cbrtf;
    "pw32_ceilf" crt_ceilf ceilf;
    "pw32_cosf" crt_cosf cosf;
    "pw32_erff" crt_erff erff;
    "pw32_exp2f" crt_exp2f exp2f;
    "pw32_expf" crt_expf expf;
    "pw32_log10f" crt_log10f log10f;
    "pw32_log2f" crt_log2f log2f;
    "pw32_logf" crt_logf logf;
    "pw32_sinf" crt_sinf sinf;
    "pw32_sinhf" crt_sinhf sinhf;
    "pw32_tanf" crt_tanf tanf;
}

one! { f64:
    "pw32_acos" crt_acos acos;
    "pw32_asin" crt_asin asin;
    "pw32_atan" crt_atan atan;
    "pw32_cos" crt_cos cos;
    "pw32_exp" crt_exp exp;
    "pw32_exp2" crt_exp2 exp2;
    "pw32_log" crt_log log;
    "pw32_log2" crt_log2 log2;
    "pw32_sin" crt_sin sin;
    "pw32_tan" crt_tan tan;
}

two! { f32:
    "pw32_atan2f" crt_atan2f atan2f;
    "pw32_fmodf" crt_fmodf fmodf;
    "pw32_nextafterf" crt_nextafterf nextafterf;
    "pw32_powf" crt_powf powf;
    "pw32_remainderf" crt_remainderf ieee_remainderf;
}

two! { f64:
    "pw32_atan2" crt_atan2 atan2;
    "pw32_fmod" crt_fmod fmod;
    "pw32_pow" crt_pow pow;
}

#[unsafe(export_name = "pw32_nexttowardf")]
pub extern "win64" fn crt_nexttowardf(x: f32, y: f64) -> f32 {
    nexttowardf(x, y)
}

#[unsafe(export_name = "pw32_lroundf")]
pub extern "win64" fn crt_lroundf(x: f32) -> i32 {
    lroundf(x)
}

#[unsafe(export_name = "pw32_modf")]
pub unsafe extern "win64" fn crt_modf(x: f64, whole: *mut f64) -> f64 {
    let (part, int) = modf(x);
    // SAFETY: the caller's double.
    unsafe { whole.write(int) };
    part
}

#[unsafe(export_name = "pw32_modff")]
pub unsafe extern "win64" fn crt_modff(x: f32, whole: *mut f32) -> f32 {
    let (part, int) = modff(x);
    // SAFETY: the caller's float.
    unsafe { whole.write(int) };
    part
}

#[unsafe(export_name = "pw32__dtest")]
pub unsafe extern "win64" fn crt_dtest(x: *const f64) -> i16 {
    // SAFETY: the caller's double.
    class(unsafe { x.read() }.classify())
}

#[unsafe(export_name = "pw32__fdtest")]
pub unsafe extern "win64" fn crt_fdtest(x: *const f32) -> i16 {
    // SAFETY: the caller's float.
    class(unsafe { x.read() }.classify())
}

#[unsafe(export_name = "pw32__fdsign")]
pub extern "win64" fn crt_fdsign(x: f32) -> c_int {
    (x.to_bits() >> 16 & 0x8000) as c_int
}
