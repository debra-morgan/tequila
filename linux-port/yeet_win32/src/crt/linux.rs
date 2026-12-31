//! The functions here by the name a DLL imports them by, for a Linux process that runs the title's
//! DLLs without Wine (notes/native-loader.md). yeet_ucrt has the rest of the C runtime.

use super::{convert, for_port, math, memory, printf, scanf, sort, string, time};

macro_rules! exports {
    ($($name:ident => $module:ident::$function:ident,)+) => {
        /// The function that answers the C runtime's `name`, if it is here.
        pub fn export(name: &str) -> Option<usize> {
            match name {
                $(stringify!($name) => Some($module::$function as *const () as usize),)+
                _ => None,
            }
        }
    };
}

exports! {
    _itoa => convert::itoa,
    _strtoi64 => convert::strtoi64,
    _strtoui64 => convert::strtoui64,
    _wcstoui64 => convert::wcstoui64,
    _wtoi => convert::wtoi,
    wcstoul => convert::wcstoul,
    mbrtowc => for_port::mbrtowc,
    wcrtomb => for_port::wcrtomb,
    atof => convert::atof,
    atoi => convert::atoi,
    atol => convert::atoi,
    atoll => convert::atoll,
    strtod => convert::strtod,
    strtof => convert::strtof,
    strtol => convert::strtol,
    strtoll => convert::strtoi64,
    strtoul => convert::strtoul,
    strtoull => convert::strtoui64,
    wcstoull => convert::wcstoui64,
    _dtest => math::crt_dtest,
    _fdsign => math::crt_fdsign,
    _fdtest => math::crt_fdtest,
    acos => math::crt_acos,
    acosf => math::crt_acosf,
    asin => math::crt_asin,
    asinf => math::crt_asinf,
    atan => math::crt_atan,
    atan2 => math::crt_atan2,
    atan2f => math::crt_atan2f,
    atanf => math::crt_atanf,
    cbrtf => math::crt_cbrtf,
    ceilf => math::crt_ceilf,
    cos => math::crt_cos,
    cosf => math::crt_cosf,
    erff => math::crt_erff,
    exp => math::crt_exp,
    exp2 => math::crt_exp2,
    exp2f => math::crt_exp2f,
    expf => math::crt_expf,
    fmod => math::crt_fmod,
    fmodf => math::crt_fmodf,
    log => math::crt_log,
    log10f => math::crt_log10f,
    log2 => math::crt_log2,
    log2f => math::crt_log2f,
    logf => math::crt_logf,
    lroundf => math::crt_lroundf,
    modf => math::crt_modf,
    modff => math::crt_modff,
    nextafterf => math::crt_nextafterf,
    nexttowardf => math::crt_nexttowardf,
    pow => math::crt_pow,
    powf => math::crt_powf,
    remainderf => math::crt_remainderf,
    sin => math::crt_sin,
    sinf => math::crt_sinf,
    sinhf => math::crt_sinhf,
    tan => math::crt_tan,
    tanf => math::crt_tanf,
    __stdio_common_vfprintf => printf::vfprintf,
    __stdio_common_vfwprintf => printf::vfwprintf,
    __stdio_common_vsnprintf_s => printf::vsnprintf_s,
    __stdio_common_vsnwprintf_s => printf::vsnwprintf_s,
    __stdio_common_vsprintf => printf::vsprintf,
    __stdio_common_vsprintf_s => printf::vsprintf_s,
    __stdio_common_vswprintf => printf::vswprintf,
    __stdio_common_vswprintf_s => printf::vswprintf_s,
    __stdio_common_vsscanf => scanf::vsscanf,
    __stdio_common_vswscanf => scanf::vswscanf,
    bsearch => sort::bsearch,
    qsort => sort::qsort,
    rand => sort::rand,
    srand => sort::srand,
    _stricmp => string::stricmp,
    _strnicmp => string::strnicmp,
    _wcsicoll => string::wcsicoll,
    _wcsnicmp => string::wcsnicmp,
    isalnum => string::isalnum,
    isalpha => string::isalpha,
    isdigit => string::isdigit,
    islower => string::islower,
    isspace => string::isspace,
    isxdigit => string::isxdigit,
    strcat => string::strcat,
    strcat_s => string::strcat_s,
    strcmp => string::strcmp,
    strcpy => string::strcpy,
    strcpy_s => string::strcpy_s,
    strcspn => string::strcspn,
    strlen => string::strlen,
    strncat => string::strncat,
    strncmp => string::strncmp,
    strncpy => string::strncpy,
    strncpy_s => string::strncpy_s,
    strpbrk => string::strpbrk,
    strspn => string::strspn,
    strtok => string::strtok,
    strtok_s => string::strtok_s,
    tolower => string::tolower,
    toupper => string::toupper,
    wcscat_s => string::wcscat_s,
    wcscmp => string::wcscmp,
    wcscoll => string::wcscoll,
    wcslen => string::wcslen,
    wcsncmp => string::wcsncmp,
    wcsncpy => string::wcsncpy,
    _wcsicmp => string::wcsicoll,
    strchr => string::strchr,
    strrchr => string::strrchr,
    wcsrchr => string::wcsrchr,
    memcmp => memory::memcmp,
    // `copy` is `memmove`.
    memcpy => memory::memcpy,
    memmove => memory::memcpy,
    memset => memory::memset,
    _hypot => for_port::hypot,
    ceil => for_port::ceil,
    floor => for_port::floor,
    floorf => for_port::floorf,
    fma => for_port::fma,
    fmaf => for_port::fmaf,
    rint => for_port::rint,
    rintf => for_port::rintf,
    round => for_port::round,
    roundf => for_port::roundf,
    trunc => for_port::trunc,
    truncf => for_port::truncf,
    _difftime64 => time::difftime64,
    _gmtime64 => time::gmtime64,
    _gmtime64_s => time::gmtime64_s,
    _mkgmtime64 => time::mkgmtime64,
    _time64 => time::time64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_of_the_exes_c_runtime_is_here() {
        let table = include_str!("../../../tequila_launch/src/imports.tsv");
        let rows = table.lines().map(|line| line.split('\t').collect::<Vec<_>>());
        let names: Vec<&str> = rows
            .filter(|row| row.len() > 2 && row[0].starts_with("api-ms-win-crt-") && row[2].starts_with("pw32_"))
            .map(|row| row[1])
            .collect();
        assert!(names.len() > 90);
        for name in names {
            assert!(export(name).is_some(), "{name}");
        }
    }

    #[test]
    fn wide_numbers() {
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let read = |text: &str, base| {
            let text = wide(text);
            let mut end = std::ptr::null();
            // SAFETY: the string above.
            let value = unsafe { convert::wcstoui64(text.as_ptr(), &mut end, base) };
            (value, (end.addr() - text.as_ptr().addr()) / 2)
        };
        assert_eq!(read(" \u{a0}0x1Fg", 0), (31, 6));
        assert_eq!(read("-1;", 10), (u64::MAX, 2));
        assert_eq!(read("  x", 10), (0, 0));
        yeet_ucrt::set_errno(0);
        assert_eq!(read("99999999999999999999", 10), (u64::MAX, 20));
        assert_eq!(yeet_ucrt::errno(), 34);
        // SAFETY: as above.
        unsafe {
            assert_eq!(convert::wtoi(wide(" -42 7").as_ptr()), -42);
            assert_eq!(convert::wtoi(wide("\u{416}").as_ptr()), 0);
        }
    }

    #[test]
    fn a_bad_argument_reaches_the_titles_handler() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        type Handler = extern "win64" fn(*const u16, *const u16, *const u16, u32, usize);
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn handler(_: *const u16, _: *const u16, _: *const u16, _: u32, _: usize) {
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        let set = yeet_ucrt::export("api-ms-win-crt-runtime-l1-1-0.dll", "_set_invalid_parameter_handler").unwrap();
        // SAFETY: the function of that name, which takes a handler or null and returns the last one.
        let set: extern "win64" fn(Option<Handler>) -> Option<Handler> = unsafe { std::mem::transmute(set) };
        set(Some(handler));
        yeet_ucrt::set_errno(0);
        // SAFETY: null is what is refused.
        assert_eq!(unsafe { convert::wtoi(std::ptr::null()) }, 0);
        assert_eq!((CALLS.load(Ordering::Relaxed), yeet_ucrt::errno()), (1, 22));
        set(None);
    }

    #[test]
    fn text_into_a_stream() {
        use std::ffi::{c_char, c_void};
        let crt = |name: &str| yeet_ucrt::export("ucrtbase.dll", name).unwrap();
        let host = std::env::temp_dir().join(format!("yeet-printf-{}", std::process::id()));
        let path = std::ffi::CString::new(format!("Z:{}", host.display())).unwrap();
        type Open = unsafe extern "win64" fn(*const c_char, *const c_char) -> *mut c_void;
        // SAFETY: the functions of those names with their types, an open stream, and as many arguments as
        // the formats ask for.
        unsafe {
            let open: Open = std::mem::transmute(crt("fopen"));
            let close: unsafe extern "win64" fn(*mut c_void) -> i32 = std::mem::transmute(crt("fclose"));
            let file = open(path.as_ptr(), c"w".as_ptr());
            assert!(!file.is_null());
            let args = [7u64, c"it".as_ptr() as u64];
            assert_eq!(printf::vfprintf(0x24, file, c"%03d %s\n".as_ptr().cast(), 0, args.as_ptr()), 7);
            let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
            assert_eq!(printf::vfwprintf(0x24, file, wide("<%d>").as_ptr(), 0, args.as_ptr()), 3);
            assert_eq!(printf::vfwprintf(0x24, file, wide("\u{416}").as_ptr(), 0, args.as_ptr()), -1);
            assert_eq!(close(file), 0);
        }
        assert_eq!(std::fs::read(&host).unwrap(), b"007 it\r\n<7>");
        std::fs::remove_file(host).unwrap();
    }

    #[test]
    fn spans_and_bounded_text() {
        // SAFETY: NUL-terminated strings, and a buffer of the size given.
        unsafe {
            assert_eq!(string::strspn(c"aabc".as_ptr().cast(), c"ab".as_ptr().cast()), 3);
            assert_eq!(string::strspn(c"ab".as_ptr().cast(), c"ab".as_ptr().cast()), 2);
            let (a, b) = ([97u16, 98, 0], [97u16, 99, 0]);
            assert_eq!(string::wcsncmp(a.as_ptr(), b.as_ptr(), 1), 0);
            assert!(string::wcsncmp(a.as_ptr(), b.as_ptr(), 2) < 0);
            let print = |size, max, value: u64| {
                let mut out = [b'#'; 8];
                let n = printf::vsnprintf_s(0x24, out.as_mut_ptr(), size, max, c"%d".as_ptr().cast(), 0, &value);
                (n, out)
            };
            assert_eq!(print(8, usize::MAX, 123), (3, *b"123\0####"));
            assert_eq!(print(4, usize::MAX, 12345), (-1, *b"123\0####"));
            assert_eq!(print(8, 2, 12345), (-1, *b"12\0#####"));
        }
    }
}
