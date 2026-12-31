//! What the title asks about the machine: its RAM and its processors. Wine answers now; the kernel
//! does in the tests and in a build without Wine.
//!
//! Copied from PengVIn (GPL-3.0-or-later, rust/pengvin/LICENSE, commit 868b0c8),
//! crates/pengvin-win32/src/thread.rs; the port's changes are in rust/pengvin/PORT-CHANGES.md.

use crate::BOOL;
use crate::sys::{fail, memory_status, processor_information};

const ERROR_INVALID_PARAMETER: u32 = 87;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MEMORYSTATUSEX {
    pub dwLength: u32,
    pub dwMemoryLoad: u32,
    pub ullTotalPhys: u64,
    pub ullAvailPhys: u64,
    pub ullTotalPageFile: u64,
    pub ullAvailPageFile: u64,
    pub ullTotalVirtual: u64,
    pub ullAvailVirtual: u64,
    pub ullAvailExtendedVirtual: u64,
}

const _: () = assert!(size_of::<MEMORYSTATUSEX>() == 64);

/// # Safety
///
/// `lpBuffer` must be null or point to a writable [`MEMORYSTATUSEX`] whose
/// `dwLength` is initialized to `size_of::<MEMORYSTATUSEX>()`.
#[unsafe(export_name = "pw32_GlobalMemoryStatusEx")]
pub unsafe extern "win64" fn GlobalMemoryStatusEx(lpBuffer: *mut MEMORYSTATUSEX) -> BOOL {
    // SAFETY: caller guarantees `lpBuffer` is readable/writable.
    let sized = !lpBuffer.is_null()
        && unsafe { (*lpBuffer).dwLength } as usize == size_of::<MEMORYSTATUSEX>();
    if !sized {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: as above.
    unsafe { memory_status(&mut *lpBuffer) }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
    pub ProcessorMask: usize,
    pub Relationship: i32,
    pub _pad: u32,
    pub Payload: [u64; 2],
}

const _: () = assert!(size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>() == 32);

/// # Safety
///
/// `ReturnedLength` must be readable/writable; when `Buffer` is non-null, it
/// must point to `*ReturnedLength` writable bytes.
#[unsafe(export_name = "pw32_GetLogicalProcessorInformation")]
pub unsafe extern "win64" fn GetLogicalProcessorInformation(
    Buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION,
    ReturnedLength: *mut u32,
) -> BOOL {
    if ReturnedLength.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: the caller's buffer and length.
    unsafe { processor_information(Buffer, ReturnedLength) }
}

/// port.dll asks it, the title doesn't.
///
/// # Safety
/// `length` is null or readable and writable; `buffer` is null or holds `*length` writable bytes.
#[cfg(target_os = "linux")]
pub unsafe extern "win64" fn GetLogicalProcessorInformationEx(kind: i32, buffer: *mut u8, length: *mut u32) -> BOOL {
    if length.is_null() {
        return fail(ERROR_INVALID_PARAMETER);
    }
    // SAFETY: the caller's buffer and length.
    unsafe { host::processor_information_ex(kind, buffer, length) }
}

/// The kernel's answers, for a build without Wine.
#[cfg(not(windows))]
pub(crate) mod host {
    use super::{MEMORYSTATUSEX, SYSTEM_LOGICAL_PROCESSOR_INFORMATION};
    use crate::sys::fail;
    use crate::{BOOL, TRUE};
    use std::sync::LazyLock;

    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    const RELATION_PROCESSOR_CORE: i32 = 0;
    const RELATION_NUMA_NODE: i32 = 1;
    const RELATION_CACHE: i32 = 2;
    const RELATION_PROCESSOR_PACKAGE: i32 = 3;
    const LTP_PC_SMT: u8 = 1;
    const CACHE_UNIFIED: i32 = 0;
    const CACHE_INSTRUCTION: i32 = 1;
    const CACHE_DATA: i32 = 2;
    const CACHE_TRACE: i32 = 3;

    fn parse_proc_meminfo_bytes() -> Option<(u64, u64, u64, u64)> {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        let mut mem_total = None;
        let mut mem_avail = None;
        let mut swap_total = 0u64;
        let mut swap_free = 0u64;
        for line in text.lines() {
            let Some((key, rest)) = line.split_once(':') else {
                continue;
            };
            let kib = rest
                .split_whitespace()
                .next()
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            let bytes = kib.saturating_mul(1024);
            match key {
                "MemTotal" => mem_total = Some(bytes),
                "MemAvailable" => mem_avail = Some(bytes),
                "SwapTotal" => swap_total = bytes,
                "SwapFree" => swap_free = bytes,
                _ => {}
            }
        }
        let total = mem_total?;
        let avail = mem_avail.unwrap_or(total);
        Some((
            total,
            avail,
            total.saturating_add(swap_total),
            avail.saturating_add(swap_free),
        ))
    }

    pub fn memory_status(out: &mut MEMORYSTATUSEX) -> BOOL {
        let (total_phys, avail_phys, total_page, avail_page) =
            parse_proc_meminfo_bytes().unwrap_or((16 << 30, 8 << 30, 16 << 30, 8 << 30));
        let load = (total_phys.saturating_sub(avail_phys))
            .saturating_mul(100)
            .checked_div(total_phys)
            .unwrap_or(0)
            .min(100) as u32;
        const USER_VA: u64 = 1u64 << 47;
        *out = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            dwMemoryLoad: load,
            ullTotalPhys: total_phys,
            ullAvailPhys: avail_phys,
            ullTotalPageFile: total_page,
            ullAvailPageFile: avail_page,
            ullTotalVirtual: USER_VA,
            ullAvailVirtual: USER_VA,
            ullAvailExtendedVirtual: 0,
        };
        TRUE
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CacheDesc {
        level: u8,
        associativity: u8,
        line_size: u16,
        size_bytes: u32,
        cache_type: i32,
        mask: usize,
    }

    struct HostTopology {
        all_mask: usize,
        cores: Vec<usize>,
        packages: Vec<usize>,
        caches: Vec<CacheDesc>,
    }

    fn online_cpu_count() -> usize {
        std::thread::available_parallelism().map_or(1, usize::from).min(usize::BITS as usize)
    }

    fn full_cpu_mask(ncpus: usize) -> usize {
        if ncpus >= usize::BITS as usize {
            usize::MAX
        } else {
            (1usize << ncpus) - 1
        }
    }

    fn parse_cpu_list(text: &str) -> usize {
        let mut mask = 0usize;
        for part in text.trim().split(',') {
            let part = part.trim();
            if part.is_empty() {
                continue;
            }
            if let Some((a, b)) = part.split_once('-') {
                if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                    for cpu in start..=end.min(usize::BITS as usize - 1) {
                        mask |= 1usize << cpu;
                    }
                }
            } else if let Ok(cpu) = part.parse::<usize>()
                && cpu < usize::BITS as usize
            {
                mask |= 1usize << cpu;
            }
        }
        mask
    }

    fn parse_cache_size(text: &str) -> u32 {
        let s = text.trim();
        if let Some(k) = s.strip_suffix('K').or_else(|| s.strip_suffix('k')) {
            k.trim().parse::<u32>().unwrap_or(0).saturating_mul(1024)
        } else if let Some(m) = s.strip_suffix('M').or_else(|| s.strip_suffix('m')) {
            m.trim()
                .parse::<u32>()
                .unwrap_or(0)
                .saturating_mul(1024 * 1024)
        } else {
            s.parse::<u32>().unwrap_or(0)
        }
    }

    fn parse_cache_type(text: &str) -> i32 {
        match text.trim() {
            "Instruction" => CACHE_INSTRUCTION,
            "Data" => CACHE_DATA,
            "Trace" => CACHE_TRACE,
            _ => CACHE_UNIFIED,
        }
    }

    fn probe_host_topology() -> HostTopology {
        let ncpus = online_cpu_count();
        let all_mask = full_cpu_mask(ncpus);
        let mut cores: Vec<usize> = Vec::new();
        let mut packages: Vec<usize> = Vec::new();
        let mut caches: Vec<CacheDesc> = Vec::new();
        let cpus = |list: Option<String>, unknown: usize| {
            list.map(|list| parse_cpu_list(&list) & all_mask)
                .filter(|&mask| mask != 0)
                .unwrap_or(unknown)
        };
        for cpu in 0..ncpus {
            let read = |file: String| {
                std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{cpu}/{file}")).ok()
            };
            let topology = |first: &str, second: &str| {
                read(format!("topology/{first}")).or_else(|| read(format!("topology/{second}")))
            };
            let core = cpus(
                topology("core_cpus_list", "thread_siblings_list"),
                1usize << cpu,
            );
            if !cores.contains(&core) {
                cores.push(core);
            }
            let package = cpus(
                topology("package_cpus_list", "core_siblings_list"),
                all_mask,
            );
            if !packages.contains(&package) {
                packages.push(package);
            }
            for idx in 0..16 {
                let field = |name: &str| read(format!("cache/index{idx}/{name}"));
                let Some(level) = field("level") else {
                    break;
                };
                let level = level.trim().parse::<u8>().unwrap_or(0);
                if level == 0 {
                    continue;
                }
                let cache = CacheDesc {
                    level,
                    associativity: field("ways_of_associativity")
                        .and_then(|s| s.trim().parse::<u32>().ok())
                        .map_or(0xFF, |ways| ways.min(0xFF) as u8),
                    line_size: field("coherency_line_size")
                        .and_then(|s| s.trim().parse::<u16>().ok())
                        .unwrap_or(64),
                    size_bytes: field("size").map_or(0, |s| parse_cache_size(&s)),
                    cache_type: field("type").map_or(CACHE_UNIFIED, |s| parse_cache_type(&s)),
                    mask: cpus(field("shared_cpu_list"), 1usize << cpu),
                };
                let known = caches.iter().any(|c| {
                    c.level == level && c.cache_type == cache.cache_type && c.mask == cache.mask
                });
                if !known {
                    caches.push(cache);
                }
            }
        }
        if cores.is_empty() {
            cores.extend((0..ncpus).map(|cpu| 1usize << cpu));
        }
        if packages.is_empty() {
            packages.push(all_mask);
        }
        HostTopology {
            all_mask,
            cores,
            packages,
            caches,
        }
    }

    static HOST_TOPOLOGY: LazyLock<HostTopology> = LazyLock::new(probe_host_topology);

    fn smt_flag(mask: usize) -> u8 {
        if mask.count_ones() > 1 { LTP_PC_SMT } else { 0 }
    }

    /// # Safety
    /// As [`super::GetLogicalProcessorInformation`], with a length.
    pub unsafe fn processor_information(buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION, length: *mut u32) -> BOOL {
        let records = processor_records(&HOST_TOPOLOGY, BASIC);
        let needed = (records.len() * size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>()) as u32;
        // SAFETY: the caller's length.
        let avail = unsafe { length.replace(needed) };
        if buffer.is_null() || avail < needed {
            return fail(ERROR_INSUFFICIENT_BUFFER);
        }
        // SAFETY: the caller's buffer holds `avail >= needed` bytes.
        unsafe { std::ptr::copy_nonoverlapping(records.as_ptr(), buffer, records.len()) };
        TRUE
    }

    const BASIC: &[i32] = &[RELATION_PROCESSOR_CORE, RELATION_CACHE, RELATION_NUMA_NODE, RELATION_PROCESSOR_PACKAGE];
    fn processor_records(topo: &HostTopology, kinds: &[i32]) -> Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> {
        let mut records = Vec::new();
        for &relation in kinds {
            let mut push = |mask, payload| records.push(SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
                ProcessorMask: mask,
                Relationship: relation,
                _pad: 0,
                Payload: payload,
            });
            match relation {
                RELATION_PROCESSOR_CORE => {
                    for &mask in &topo.cores {
                        push(mask, [u64::from(smt_flag(mask)), 0]);
                    }
                }
                RELATION_CACHE => {
                    for cache in &topo.caches {
                        let mut header = [0; 8];
                        header[0] = cache.level;
                        header[1] = cache.associativity;
                        header[2..4].copy_from_slice(&cache.line_size.to_le_bytes());
                        header[4..].copy_from_slice(&cache.size_bytes.to_le_bytes());
                        push(cache.mask, [u64::from_le_bytes(header), u64::from(cache.cache_type as u32)]);
                    }
                }
                RELATION_PROCESSOR_PACKAGE => {
                    for &mask in &topo.packages {
                        push(mask, [0, 0]);
                    }
                }
                RELATION_NUMA_NODE => push(topo.all_mask, [0, 0]),
                _ => {}
            }
        }
        records
    }

    /// The processors of the slower cores, where the kernel tells two kinds apart.
    #[cfg(target_os = "linux")]
    static SLOWER: LazyLock<usize> =
        LazyLock::new(|| std::fs::read_to_string("/sys/devices/cpu_atom/cpus").map_or(0, |list| parse_cpu_list(&list)));

    /// SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX of each record, one after the other. All processors are
    /// in group 0.
    #[cfg(target_os = "linux")]
    pub(super) fn extended_records(kind: i32) -> Vec<u8> {
        const RELATION_GROUP: i32 = 4;
        const RELATION_ALL: i32 = 0xffff;
        let topo = &*HOST_TOPOLOGY;
        let mut bytes = Vec::new();
        // The record's header, `size` bytes and the mask at `mask` in it; the caller fills in the rest.
        let mut push = |relation: i32, size: usize, mask_at: usize, mask: usize, fill: &dyn Fn(&mut [u8])| {
            let start = bytes.len();
            bytes.resize(start + size, 0);
            let record = &mut bytes[start..];
            record[..4].copy_from_slice(&relation.to_le_bytes());
            record[4..8].copy_from_slice(&(size as u32).to_le_bytes());
            record[mask_at..mask_at + 8].copy_from_slice(&mask.to_le_bytes());
            fill(record);
        };
        let one = 1u16.to_le_bytes();
        for record in processor_records(topo, BASIC) {
            let (relation, mask) = (record.Relationship, record.ProcessorMask);
            if kind != relation && kind != RELATION_ALL {
                continue;
            }
            match relation {
                // The size, level and so on in the order of the shorter record, then the kind.
                RELATION_CACHE => push(relation, 56, 40, mask, &|out| {
                    out[8..16].copy_from_slice(&record.Payload[0].to_le_bytes());
                    out[16..20].copy_from_slice(&(record.Payload[1] as u32).to_le_bytes());
                    out[38..40].copy_from_slice(&one);
                }),
                // A core's flags and class; a package's and a node's are 0.
                _ => push(relation, 48, 32, mask, &|out| {
                    if relation == RELATION_PROCESSOR_CORE {
                        out[8] = record.Payload[0] as u8;
                        out[9] = u8::from(*SLOWER != 0 && mask & *SLOWER == 0);
                    }
                    out[30..32].copy_from_slice(&one);
                }),
            }
        }
        if kind == RELATION_GROUP || kind == RELATION_ALL {
            push(RELATION_GROUP, 80, 72, topo.all_mask, &|out| {
                out[8..10].copy_from_slice(&one);
                out[10..12].copy_from_slice(&one);
                out[32..34].fill(topo.all_mask.count_ones() as u8);
            });
        }
        bytes
    }

    /// # Safety
    /// As [`super::GetLogicalProcessorInformationEx`], with a length.
    #[cfg(target_os = "linux")]
    pub unsafe fn processor_information_ex(kind: i32, buffer: *mut u8, length: *mut u32) -> BOOL {
        let records = extended_records(kind);
        if records.is_empty() {
            return fail(super::ERROR_INVALID_PARAMETER);
        }
        // SAFETY: the caller's length.
        let room = unsafe { length.replace(records.len() as u32) };
        if buffer.is_null() || (room as usize) < records.len() {
            return fail(ERROR_INSUFFICIENT_BUFFER);
        }
        // SAFETY: the caller's buffer holds that many bytes.
        unsafe { std::ptr::copy_nonoverlapping(records.as_ptr(), buffer, records.len()) };
        TRUE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FALSE, TRUE};

    #[test]
    fn memory_and_processors() {
        let mut mem = MEMORYSTATUSEX::default();
        assert_eq!(unsafe { GlobalMemoryStatusEx(&mut mem) }, FALSE);
        mem.dwLength = 64;
        assert_eq!(unsafe { GlobalMemoryStatusEx(&mut mem) }, TRUE);
        assert!(mem.ullTotalPhys > mem.ullAvailPhys && mem.ullAvailPhys > 0 && mem.dwMemoryLoad <= 100);

        let mut len = 0;
        assert_eq!(unsafe { GetLogicalProcessorInformation(std::ptr::null_mut(), &mut len) }, FALSE);
        let zero = SYSTEM_LOGICAL_PROCESSOR_INFORMATION { ProcessorMask: 0, Relationship: -1, _pad: 0, Payload: [0; 2] };
        let mut records = vec![zero; len as usize / 32];
        assert_eq!(unsafe { GetLogicalProcessorInformation(records.as_mut_ptr(), &mut len) }, TRUE);
        let cores = records.iter().filter(|r| r.Relationship == 0);
        let threads: u32 = cores.map(|r| r.ProcessorMask.count_ones()).sum();
        assert_eq!(threads as usize, std::thread::available_parallelism().unwrap().get().min(64));
    }

    /// Walked as port.dll does: every core and every cache by its size and first group mask.
    #[test]
    #[cfg(target_os = "linux")]
    fn processors_in_records_of_their_own_sizes() {
        let ask = |kind| {
            let mut len = 0;
            // SAFETY: no buffer, then one of the length asked for.
            unsafe {
                assert_eq!(GetLogicalProcessorInformationEx(kind, std::ptr::null_mut(), &mut len), FALSE);
                let mut out = vec![0u8; len as usize];
                assert_eq!(GetLogicalProcessorInformationEx(kind, out.as_mut_ptr(), &mut len), TRUE);
                out
            }
        };
        let masks = |bytes: &[u8], groups: usize| {
            let (mut at, mut masks) = (0, Vec::new());
            while at < bytes.len() {
                let word = |from: usize| u64::from_le_bytes(bytes[at + from..at + from + 8].try_into().unwrap());
                assert_eq!(bytes[at + groups], 1);
                masks.push(word(groups + 2));
                at += (word(0) >> 32) as usize;
            }
            assert_eq!(at, bytes.len());
            masks
        };
        let cores = masks(&ask(0), 30);
        let all = cores.iter().fold(0, |all, mask| all | mask);
        assert_eq!(cores.iter().map(|mask| mask.count_ones()).sum::<u32>(), all.count_ones());
        assert!(masks(&ask(2), 38).iter().all(|mask| *mask != 0 && mask & !all == 0));
        let mut len = 0;
        // SAFETY: a local; there is no such kind.
        assert_eq!(unsafe { GetLogicalProcessorInformationEx(77, std::ptr::null_mut(), &mut len) }, FALSE);
        assert!(!ask(0xffff).is_empty());
    }
}
