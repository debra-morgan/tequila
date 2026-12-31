//! ws2_32.dll: the title's sockets, offline. PengVIn makes sockets only where the process sees
//! nothing but the loopback network, and answers WSAENETDOWN anywhere else; the port is always
//! "anywhere else". So no socket exists here, and a call taking one answers WSAENOTSOCK. Names
//! resolve without asking the network: localhost and addresses only.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/winsock.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::sys::{last_error, locked, log, set_last_error};
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::ptr::null_mut;
use std::sync::Mutex;

const SOCKET_ERROR: c_int = -1;
const INVALID_SOCKET: usize = usize::MAX;

const WIN_AF_INET: u16 = 2;
const WIN_AF_INET6: u16 = 23;

const WSAEFAULT: u32 = 10014;
const WSAEINVAL: u32 = 10022;
const WSAENOTSOCK: u32 = 10038;
const WSAEAFNOSUPPORT: u32 = 10047;
const WSAENETDOWN: u32 = 10050;
const WSATYPE_NOT_FOUND: u32 = 10109;
const WSAHOST_NOT_FOUND: u32 = 11001;

fn fail<R>(code: u32, value: R) -> R {
    set_last_error(code);
    value
}

fn once(line: String) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    if locked(&SEEN).get_or_insert_default().insert(line.clone()) {
        log(&line);
    }
}

fn win_addr(a: SocketAddr) -> Vec<u8> {
    let mut b = Vec::new();
    match a {
        SocketAddr::V4(v4) => {
            b.extend_from_slice(&WIN_AF_INET.to_le_bytes());
            b.extend_from_slice(&v4.port().to_be_bytes());
            b.extend_from_slice(&v4.ip().octets());
            b.extend_from_slice(&[0; 8]);
        }
        SocketAddr::V6(v6) => {
            b.extend_from_slice(&WIN_AF_INET6.to_le_bytes());
            b.extend_from_slice(&v6.port().to_be_bytes());
            b.extend_from_slice(&v6.flowinfo().to_be_bytes());
            b.extend_from_slice(&v6.ip().octets());
            b.extend_from_slice(&v6.scope_id().to_le_bytes());
        }
    }
    b
}

#[unsafe(export_name = "pw32_WSAStartup")]
pub(crate) unsafe extern "win64" fn WSAStartup(version: u16, data: *mut u8) -> c_int {
    if data.is_null() {
        return WSAEFAULT as c_int;
    }
    // SAFETY: the caller's `WSADATA` (408 bytes on x64): wVersion, wHighVersion, iMaxSockets,
    // iMaxUdpDg, lpVendorInfo at 8 (null), szDescription[257] at 16, szSystemStatus[129] at 273.
    unsafe {
        std::ptr::write_bytes(data, 0, 408);
        data.cast::<u16>().write_unaligned(version.min(0x0202));
        data.add(2).cast::<u16>().write_unaligned(0x0202);
        let description = b"WinSock 2.0";
        std::ptr::copy_nonoverlapping(description.as_ptr(), data.add(16), description.len());
        let status = b"Running";
        std::ptr::copy_nonoverlapping(status.as_ptr(), data.add(16 + 257), status.len());
    }
    0
}

#[unsafe(export_name = "pw32_WSAGetLastError")]
pub(crate) extern "win64" fn WSAGetLastError() -> c_int {
    last_error() as c_int
}

#[unsafe(export_name = "pw32_socket")]
pub(crate) extern "win64" fn socket(af: c_int, kind: c_int, protocol: c_int) -> usize {
    if af != c_int::from(WIN_AF_INET) && af != c_int::from(WIN_AF_INET6) {
        return fail(WSAEAFNOSUPPORT, INVALID_SOCKET);
    }
    once(format!("socket(family {af}, type {kind}, protocol {protocol}) refused, offline"));
    fail(WSAENETDOWN, INVALID_SOCKET)
}

/// The calls that take a socket.
macro_rules! no_socket {
    ($($name:ident($($arg:ty),*) -> $ret:ty = $failed:expr;)*) => {$(
        #[unsafe(export_name = concat!("pw32_", stringify!($name)))]
        pub(crate) extern "win64" fn $name(_: usize $(, _: $arg)*) -> $ret {
            fail(WSAENOTSOCK, $failed)
        }
    )*};
}

no_socket! {
    accept(*mut u8, *mut c_int) -> usize = INVALID_SOCKET;
    bind(*const u8, c_int) -> c_int = SOCKET_ERROR;
    closesocket() -> c_int = SOCKET_ERROR;
    connect(*const u8, c_int) -> c_int = SOCKET_ERROR;
    getpeername(*mut u8, *mut c_int) -> c_int = SOCKET_ERROR;
    getsockname(*mut u8, *mut c_int) -> c_int = SOCKET_ERROR;
    getsockopt(c_int, c_int, *mut c_char, *mut c_int) -> c_int = SOCKET_ERROR;
    ioctlsocket(c_int, *mut u32) -> c_int = SOCKET_ERROR;
    listen(c_int) -> c_int = SOCKET_ERROR;
    recv(*mut c_char, c_int, c_int) -> c_int = SOCKET_ERROR;
    recvfrom(*mut c_char, c_int, c_int, *mut u8, *mut c_int) -> c_int = SOCKET_ERROR;
    send(*const c_char, c_int, c_int) -> c_int = SOCKET_ERROR;
    sendto(*const c_char, c_int, c_int, *const u8, c_int) -> c_int = SOCKET_ERROR;
    setsockopt(c_int, c_int, *const c_char, c_int) -> c_int = SOCKET_ERROR;
    shutdown(c_int) -> c_int = SOCKET_ERROR;
}

#[repr(C)]
pub struct FdSet {
    count: u32,
    sockets: [usize; 64],
}

fn set_sockets<'a>(set: *const FdSet) -> &'a [usize] {
    // SAFETY: the caller's `fd_set`, or null.
    match unsafe { set.as_ref() } {
        Some(set) => {
            let n = (set.count as usize).min(set.sockets.len());
            // SAFETY: the caller's set, read within the call.
            unsafe { std::slice::from_raw_parts(set.sockets.as_ptr(), n) }
        }
        None => &[],
    }
}

/// No set can hold a socket: one that is not empty is WSAENOTSOCK, none at all WSAEINVAL.
#[unsafe(export_name = "pw32_select")]
pub(crate) unsafe extern "win64" fn select(
    _nfds: c_int,
    read: *mut FdSet,
    write: *mut FdSet,
    except: *mut FdSet,
    _timeout: *const c_void,
) -> c_int {
    let empty = [read, write, except].iter().all(|&set| set_sockets(set).is_empty());
    fail(if empty { WSAEINVAL } else { WSAENOTSOCK }, SOCKET_ERROR)
}

#[unsafe(export_name = "pw32___WSAFDIsSet")]
pub(crate) unsafe extern "win64" fn __WSAFDIsSet(s: usize, set: *const FdSet) -> c_int {
    set_sockets(set).contains(&s).into()
}

#[unsafe(export_name = "pw32_htons")]
pub(crate) extern "win64" fn htons(value: u16) -> u16 {
    value.to_be()
}

#[unsafe(export_name = "pw32_inet_addr")]
pub(crate) unsafe extern "win64" fn inet_addr(text: *const c_char) -> u32 {
    if text.is_null() {
        return u32::MAX;
    }
    // SAFETY: a NUL-terminated string from the caller.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    text.trim()
        .parse::<Ipv4Addr>()
        .map_or(u32::MAX, |a| u32::from_ne_bytes(a.octets()))
}

#[unsafe(export_name = "pw32_gethostname")]
pub(crate) unsafe extern "win64" fn gethostname(name: *mut c_char, len: c_int) -> c_int {
    const NAME: &[u8] = b"localhost\0";
    if name.is_null() || (len as usize) < NAME.len() {
        return fail(WSAEFAULT, SOCKET_ERROR);
    }
    // SAFETY: `len` bytes of the caller's buffer, at least the name's.
    unsafe { std::ptr::copy_nonoverlapping(NAME.as_ptr().cast(), name, NAME.len()) };
    0
}

/// The addresses a name has without asking the network: `localhost` and the empty name (this
/// machine's addresses on Windows, its loopback ones here; IPv6 first, as Windows orders them),
/// an IP literal, or none (logged) for any other name.
fn addresses(name: &str) -> Option<Vec<IpAddr>> {
    let bare = name.trim_start_matches('[').trim_end_matches(']');
    if bare.is_empty() || bare.eq_ignore_ascii_case("localhost") {
        return Some(vec![Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()]);
    }
    match bare.parse::<IpAddr>() {
        Ok(ip) => Some(vec![ip]),
        Err(_) => {
            once(format!("name lookup of {name} refused, offline"));
            None
        }
    }
}

struct HostEnt {
    entry: [usize; 4],
    _name: CString,
    _aliases: Box<[usize; 1]>,
    _addresses: Vec<[u8; 4]>,
    _list: Vec<usize>,
}

thread_local! {
    static HOSTENT: RefCell<Option<Box<HostEnt>>> = const { RefCell::new(None) };
}

#[unsafe(export_name = "pw32_gethostbyname")]
pub(crate) unsafe extern "win64" fn gethostbyname(name: *const c_char) -> *mut c_void {
    let name = if name.is_null() {
        "localhost".to_owned()
    } else {
        // SAFETY: a NUL-terminated string from the caller.
        unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned()
    };
    let v4: Vec<[u8; 4]> = addresses(&name)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|ip| match ip {
            IpAddr::V4(v4) => Some(v4.octets()),
            IpAddr::V6(_) => None,
        })
        .collect();
    if v4.is_empty() {
        return fail(WSAHOST_NOT_FOUND, null_mut());
    }
    let c_name = CString::new(name).unwrap_or_default();
    let aliases = Box::new([0usize; 1]);
    let mut list: Vec<usize> = v4.iter().map(|a| a.as_ptr() as usize).collect();
    list.push(0);
    // h_name, h_aliases, h_addrtype (2) and h_length (4) packed as two shorts, h_addr_list.
    let entry = [
        c_name.as_ptr() as usize,
        aliases.as_ptr() as usize,
        usize::from(WIN_AF_INET) | (4 << 16),
        list.as_ptr() as usize,
    ];
    let mut kept = Box::new(HostEnt { entry, _name: c_name, _aliases: aliases, _addresses: v4, _list: list });
    let at = kept.entry.as_mut_ptr().cast();
    HOSTENT.with(|h| *h.borrow_mut() = Some(kept));
    at
}

#[repr(C)]
pub struct AddrInfo {
    flags: c_int,
    family: c_int,
    socktype: c_int,
    protocol: c_int,
    addrlen: usize,
    canonname: *mut c_char,
    addr: *mut u8,
    next: *mut AddrInfo,
}

const AI_PASSIVE: c_int = 0x1;
const AI_CANONNAME: c_int = 0x2;
const AI_NUMERICHOST: c_int = 0x4;

fn port(service: &str) -> Option<u16> {
    service.parse().ok().or(match service.to_ascii_lowercase().as_str() {
        "http" => Some(80),
        "https" => Some(443),
        "ftp" => Some(21),
        _ => None,
    })
}

#[unsafe(export_name = "pw32_getaddrinfo")]
pub(crate) unsafe extern "win64" fn getaddrinfo(
    node: *const c_char,
    service: *const c_char,
    hints: *const AddrInfo,
    res: *mut *mut AddrInfo,
) -> c_int {
    let fail = |code: u32| {
        set_last_error(code);
        code as c_int
    };
    if res.is_null() || (node.is_null() && service.is_null()) {
        return fail(WSAHOST_NOT_FOUND);
    }
    // SAFETY: the caller's writable pointer.
    unsafe { *res = null_mut() };
    // SAFETY: the caller's hints, or null.
    let hints = unsafe { hints.as_ref() };
    let (flags, family, socktype, protocol) =
        hints.map_or((0, 0, 0, 0), |h| (h.flags, h.family, h.socktype, h.protocol));
    if family != 0 && family != c_int::from(WIN_AF_INET) && family != c_int::from(WIN_AF_INET6) {
        return fail(WSAEAFNOSUPPORT);
    }
    let port = if service.is_null() {
        0
    } else {
        // SAFETY: a NUL-terminated string from the caller.
        let text = unsafe { CStr::from_ptr(service) }.to_string_lossy();
        match port(&text) {
            Some(port) => port,
            None => return fail(WSATYPE_NOT_FOUND),
        }
    };
    let name = (!node.is_null())
        // SAFETY: a NUL-terminated string from the caller.
        .then(|| unsafe { CStr::from_ptr(node) }.to_string_lossy().into_owned());
    let ips = match &name {
        None if flags & AI_PASSIVE != 0 => vec![Ipv6Addr::UNSPECIFIED.into(), Ipv4Addr::UNSPECIFIED.into()],
        None => vec![Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()],
        Some(name) if flags & AI_NUMERICHOST != 0 && name.parse::<IpAddr>().is_err() => {
            return fail(WSAHOST_NOT_FOUND);
        }
        Some(name) => match addresses(name) {
            Some(ips) => ips,
            None => return fail(WSAHOST_NOT_FOUND),
        },
    };
    let ips: Vec<IpAddr> = ips
        .into_iter()
        .filter(|ip| match family {
            0 => true,
            f if f == c_int::from(WIN_AF_INET) => ip.is_ipv4(),
            _ => ip.is_ipv6(),
        })
        .collect();
    if ips.is_empty() {
        return fail(WSAHOST_NOT_FOUND);
    }
    let mut next: *mut AddrInfo = null_mut();
    for (i, ip) in ips.iter().enumerate().rev() {
        let addr = Box::leak(win_addr(SocketAddr::new(*ip, port)).into_boxed_slice());
        let canonname = match (&name, i, flags & AI_CANONNAME != 0) {
            (Some(name), 0, true) => CString::new(name.as_str()).unwrap_or_default().into_raw(),
            _ => null_mut(),
        };
        next = Box::into_raw(Box::new(AddrInfo {
            flags: 0,
            family: c_int::from(if ip.is_ipv4() { WIN_AF_INET } else { WIN_AF_INET6 }),
            socktype,
            protocol,
            addrlen: addr.len(),
            canonname,
            addr: addr.as_mut_ptr(),
            next,
        }));
    }
    // SAFETY: the caller's writable pointer.
    unsafe { *res = next };
    0
}

#[unsafe(export_name = "pw32_freeaddrinfo")]
pub(crate) unsafe extern "win64" fn freeaddrinfo(mut info: *mut AddrInfo) {
    while !info.is_null() {
        // SAFETY: an entry `getaddrinfo` boxed, its address a boxed slice of `addrlen` bytes.
        let entry = unsafe { Box::from_raw(info) };
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(entry.addr, entry.addrlen)));
            if !entry.canonname.is_null() {
                drop(CString::from_raw(entry.canonname));
            }
        }
        info = entry.next;
    }
}

const _: () = assert!(size_of::<AddrInfo>() == 48 && size_of::<FdSet>() == 520);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sockets_are_refused() {
        assert_eq!(socket(2, 1, 6), INVALID_SOCKET);
        assert_eq!(WSAGetLastError(), WSAENETDOWN as c_int);
        assert_eq!(socket(1, 1, 0), INVALID_SOCKET);
        assert_eq!(WSAGetLastError(), WSAEAFNOSUPPORT as c_int);
        assert_eq!(connect(INVALID_SOCKET, std::ptr::null(), 0), SOCKET_ERROR);
        assert_eq!(WSAGetLastError(), WSAENOTSOCK as c_int);
        let mut set = FdSet { count: 1, sockets: [7; 64] };
        // SAFETY: a set of ours, null for the others.
        unsafe {
            assert_eq!(select(0, &mut set, null_mut(), null_mut(), std::ptr::null()), SOCKET_ERROR);
            assert_eq!(WSAGetLastError(), WSAENOTSOCK as c_int);
            assert_eq!(select(0, null_mut(), null_mut(), null_mut(), std::ptr::null()), SOCKET_ERROR);
            assert_eq!(WSAGetLastError(), WSAEINVAL as c_int);
            assert_eq!((__WSAFDIsSet(7, &set), __WSAFDIsSet(8, &set)), (1, 0));
        }
    }

    #[test]
    fn only_local_names_resolve() {
        let lookup = |name: &CStr, family: c_int| {
            let hints = AddrInfo {
                flags: AI_CANONNAME,
                family,
                socktype: 1,
                protocol: 6,
                addrlen: 0,
                canonname: null_mut(),
                addr: null_mut(),
                next: null_mut(),
            };
            let mut list = null_mut();
            // SAFETY: NUL-terminated strings, our hints and out pointer; the list is read, then freed.
            unsafe {
                let code = getaddrinfo(name.as_ptr(), c"80".as_ptr(), &hints, &mut list);
                let mut found = Vec::new();
                let mut at = list;
                while let Some(info) = at.as_ref() {
                    found.push(std::slice::from_raw_parts(info.addr, info.addrlen).to_vec());
                    at = info.next;
                }
                freeaddrinfo(list);
                (code, found)
            }
        };
        let v4 = vec![2, 0, 0, 80, 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(lookup(c"localhost", 2), (0, vec![v4]));
        assert_eq!(lookup(c"localhost", 0).1.len(), 2);
        assert_eq!(lookup(c"example.com", 0), (WSAHOST_NOT_FOUND as c_int, vec![]));
        // SAFETY: NUL-terminated strings; the entry lives until this thread's next call.
        unsafe {
            assert!(gethostbyname(c"example.com".as_ptr()).is_null());
            let entry = gethostbyname(c"10.1.2.3".as_ptr()).cast::<*const *const [u8; 4]>();
            assert_eq!(**entry.add(3).read(), [10, 1, 2, 3]);
            assert_eq!(inet_addr(c"1.2.3.4".as_ptr()), u32::from_ne_bytes([1, 2, 3, 4]));
            let mut data = [0xFFu8; 408];
            assert_eq!(WSAStartup(0x0101, data.as_mut_ptr()), 0);
            assert_eq!(data[..4], [1, 1, 2, 2]);
        }
    }
}
