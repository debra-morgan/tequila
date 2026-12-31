//! Who answers the imports of the exe and its DLLs, and what an import without an answer is.

use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use yeet_kernel32::Kernel32;
use yeet_loader::pe::ImportSymbol;
use yeet_loader::{FirstOf, ImportResolver, Provenance, Resolution};
use yeet_ucrt::Ucrt;
use yeet_user32::User32;
use yeet_win32::linux::Win32;

pub(crate) const PORT: &str = "port.dll";

/// The console imports tools/patch.py turns into imports of port.dll.
static TABLE: &str = include_str!("imports.tsv");

struct Row {
    dll: &'static str,
    symbol: &'static str,
    /// The port's function, `-` for a stub that fails.
    target: &'static str,
}

/// By the name port.dll exports.
static ROWS: LazyLock<HashMap<String, Row>> = LazyLock::new(|| rows(TABLE));

/// As import_export_name in tools/titlesyms.py.
fn export_name(dll: &str, symbol: &str, dynamic: bool) -> String {
    if dynamic {
        return symbol.to_owned();
    }
    let dll = dll.to_ascii_lowercase();
    let stem = dll.strip_suffix(".dll").unwrap_or(&dll);
    let stem = stem.replace(|c: char| !c.is_ascii_alphanumeric() && c != '_', "_");
    match symbol.strip_prefix('#') {
        Some(ordinal) => format!("imp_{stem}_ord{ordinal}"),
        None => format!("imp_{stem}_{symbol}"),
    }
}

fn rows(table: &'static str) -> HashMap<String, Row> {
    let lines = || table.lines().filter(|l| !l.starts_with('#')).map(|l| l.split('\t').collect::<Vec<_>>());
    let dynamic: Vec<&str> = lines().filter(|f| f[0] == "dynamic").filter_map(|f| f.get(1).copied()).collect();
    lines()
        .filter(|f| f.len() >= 4)
        .map(|f| (export_name(f[0], f[1], dynamic.contains(&f[0])), Row { dll: f[0], symbol: f[1], target: f[2] }))
        .collect()
}

/// DLLs the title or port.dll loads by name, that exist here only as Rust functions: what answers their
/// function names. A DLL listed here is found by `LoadLibrary`, whatever file of its name there is.
type ByName = fn(&str) -> Option<usize>;
const SERVED: [(&str, ByName); 3] = [("d3d12.dll", crate::d3d12::export), ("dxgi.dll", crate::d3d12::dxgi), ("xinput1_4.dll", yeet_user32::xinput)];


/// Gives the DLLs answered by name a module handle.
pub(crate) fn serve_modules() {
    yeet_win32::linux::serve_modules();
    for (dll, _) in SERVED {
        yeet_loader::serve_module(dll);
    }
    for dll in ["ucrtbase.dll", "user32.dll", "gdi32.dll", "advapi32.dll", "ole32.dll", "combase.dll", "ws2_32.dll", "bcrypt.dll", "winmm.dll", "xaudio2_9.dll"] {
        yeet_loader::serve_module(dll);
    }
}

/// The port's Linux crates.
fn ours(dll: &str, symbol: &ImportSymbol) -> Resolution {
    if let Some((_, export)) = SERVED.iter().find(|(name, _)| name.eq_ignore_ascii_case(dll)) {
        return match export(&symbol.to_string()) {
            Some(address) => Resolution::Found { address, provenance: Provenance::Host },
            None => Resolution::Missing,
        };
    }
    // (This crate's first: yeet_win32 refuses the game a window, as yeet made that itself.)
    FirstOf(&[&crate::windows::Windows, &Kernel32, &Ucrt, &Win32, &User32]).resolve(dll, symbol)
}

/// Answers a Windows import with the port's Linux crates, and one of port.dll that stands for a console
/// import with their answer to that. port.dll's other functions have no answer here: they come from the
/// Windows port.dll, if that is mapped.
#[derive(Clone, Copy, Debug)]
pub struct Answers {
    /// port.dll is one of the mapped DLLs: all its names are its own, as in the game today. Half of them
    /// from here would split what its functions share.
    pub port_mapped: bool,
}

impl ImportResolver for Answers {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        if !dll.eq_ignore_ascii_case(PORT) {
            return ours(dll, symbol);
        }
        let row = match symbol {
            ImportSymbol::Name { name, .. } if !self.port_mapped => ROWS.get(name),
            _ => None,
        };
        let Some(row) = row else {
            return Resolution::Missing;
        };
        let symbol = match row.symbol.strip_prefix('#').and_then(|o| o.parse().ok()) {
            Some(ordinal) => ImportSymbol::Ordinal(ordinal),
            None => ImportSymbol::Name { name: row.symbol.to_owned(), hint: 0 },
        };
        ours(row.dll, &symbol)
    }
}

/// What an import without an answer is, and so where the answer has to come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A console import whose function in the port is not in the Linux crates' answers.
    Console { dll: &'static str, symbol: &'static str, target: &'static str },
    /// port.dll's own code: a rewritten function of the title, or a function the port adds.
    Port,
    /// A Windows function none of the crates has.
    Windows,
}

/// `import` as the loader names it: `dll!name`.
pub fn kind_of(import: &str) -> Kind {
    let Some((dll, name)) = import.split_once('!') else {
        return Kind::Windows;
    };
    if !dll.eq_ignore_ascii_case(PORT) {
        return Kind::Windows;
    }
    match ROWS.get(name) {
        Some(row) => Kind::Console { dll: row.dll, symbol: row.symbol, target: row.target },
        None => Kind::Port,
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Console { dll, symbol, target: "-" } => {
                write!(f, "console import {dll}!{symbol}, only a failing stub in port.dll")
            }
            Kind::Console { dll, symbol, target } => {
                write!(f, "console import {dll}!{symbol}, {target} in port.dll, not answered on Linux")
            }
            Kind::Port => f.write_str("port.dll's own code"),
            Kind::Windows => f.write_str("Windows function, not answered on Linux"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(name: &str) -> ImportSymbol {
        ImportSymbol::Name { name: name.to_owned(), hint: 0 }
    }

    #[test]
    fn export_names_are_those_of_titlesyms() {
        assert_eq!(
            export_name("api-ms-win-core-psm-appnotify-l1-1-0.dll", "RegisterAppStateChangeNotification", false),
            "imp_api_ms_win_core_psm_appnotify_l1_1_0_RegisterAppStateChangeNotification"
        );
        assert_eq!(export_name("WS2_32.dll", "#115", false), "imp_ws2_32_ord115");
        assert_eq!(export_name("MFPlat.DLL", "MFStartup", false), "imp_mfplat_MFStartup");
        assert_eq!(export_name("xgameruntime.dll", "QueryApiImpl", true), "QueryApiImpl");
    }

    #[test]
    fn a_console_import_gets_the_answer_of_its_own_name() {
        let answers = Answers { port_mapped: false };
        let direct = ours("api-ms-win-core-profile-l1-1-0.dll", &name("QueryPerformanceCounter"));
        assert_ne!(direct, Resolution::Missing);
        let renamed = name("imp_api_ms_win_core_profile_l1_1_0_QueryPerformanceCounter");
        assert_eq!(answers.resolve("port.dll", &renamed), direct);
        // The runtime is looked up by name, under its own function names.
        let runtime = ours("xgameruntime.dll", &name("QueryApiImpl"));
        assert_ne!(runtime, Resolution::Missing);
        assert_eq!(answers.resolve("PORT.dll", &name("QueryApiImpl")), runtime);
    }

    #[test]
    fn the_ports_own_code_is_never_answered_here() {
        for port_mapped in [false, true] {
            let answers = Answers { port_mapped };
            assert_eq!(answers.resolve("port.dll", &name("port_process_start")), Resolution::Missing);
            assert_eq!(answers.resolve("port.dll", &name("pc_140003a10")), Resolution::Missing);
        }
        let renamed = name("imp_api_ms_win_core_profile_l1_1_0_QueryPerformanceCounter");
        assert_eq!(Answers { port_mapped: true }.resolve("port.dll", &renamed), Resolution::Missing);
    }

    #[test]
    fn kinds() {
        assert_eq!(kind_of("port.dll!pc_140003a10"), Kind::Port);
        assert_eq!(kind_of("port.dll!port_process_start"), Kind::Port);
        assert_eq!(kind_of("api-ms-win-core-memory-l1-1-0.dll!VirtualAlloc"), Kind::Windows);
        let Kind::Console { dll, symbol, target } = kind_of("port.dll!imp_ws2_32_ord115") else {
            panic!("a console import");
        };
        assert_eq!((dll, symbol, target), ("ws2_32.dll", "#115", "pw32_WSAStartup"));
    }
}
