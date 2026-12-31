//! Who answers each import of the title's exe and DLLs once Wine is gone: the to-do list for
//! dropping it. Reads import tables only; runs nothing.
//!
//! ```text
//! cd rust && cargo run -p yeet_kernel32 --target x86_64-unknown-linux-gnu --example imports -- \
//!     <the title's folder> <repository> [port.dll]
//! ```
//!
//! writes notes/wine-imports.tsv (every import) and notes/wine-imports.md (counts and what is
//! missing).

#[cfg(not(target_os = "linux"))]
fn main() {}

#[cfg(target_os = "linux")]
fn main() -> anyhow::Result<()> {
    census::run()
}

#[cfg(target_os = "linux")]
mod census {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};

    use anyhow::{Context as _, Result};
    use yeet_loader::own_export;
    use yeet_loader::pe::ImageInfo;

    const IMAGES: [&str; 10] = [
        "game_scarlett_master.exe",
        "msvcp140.dll",
        "vcruntime140.dll",
        "vcruntime140_1.dll",
        "libHttpClient.GDK.dll",
        "XCurl.dll",
        "Bink2Scarlett.dll",
        "XboxBvhBuilder.dll",
        "amd_fidelityfx_loader_xbox.dll",
        "amd_fidelityfx_upscaler_xbox.dll",
    ];

    /// The answers, in the order of the counts' columns.
    const ANSWERS: [(&str, &str); 7] = [
        ("rust", "a Rust function of ours (src/port/imports.tsv)"),
        ("c", "a C function in port.dll (src/port/imports.tsv)"),
        ("stub", "a stub that logs and fails (src/port/imports.tsv)"),
        ("dropped", "xmem.dll, which tools/patch.py takes out (DROPPED_IMPORTS, MEM_IMPORTS)"),
        ("title", "a DLL in the title's folder, which the loader maps"),
        ("loader", "rust/yeet_loader itself"),
        ("wine", "nothing of ours: Wine today"),
    ];

    /// One row of src/port/imports.tsv: its DLL (stem) and the function that answers.
    struct Row {
        dll: String,
        target: String,
        rust: bool,
    }

    /// Who answers in a Linux process without Wine, whoever does today; "-" is nobody yet.
    fn on_linux(shipped: &BTreeSet<String>, dll: &str, symbol: &str) -> &'static str {
        if shipped.contains(&stem(dll)) {
            "title"
        } else if yeet_kernel32::export(dll, symbol).is_some() {
            "kernel32"
        } else if yeet_ucrt::export(dll, symbol).is_some() {
            "ucrt"
        } else if yeet_win32::linux::export(dll, symbol).is_some() {
            "win32"
        } else if yeet_user32::export(dll, symbol).is_some() {
            "user32"
        } else if stem(dll) == "d3d12" && yeet_rootsig::export(symbol).is_some() {
            "rootsig"
        } else if own_export(dll, symbol).is_some() {
            "loader"
        } else {
            "-"
        }
    }

    fn stem(dll: &str) -> String {
        let dll = dll.to_ascii_lowercase();
        dll.strip_suffix(".dll").unwrap_or(&dll).to_owned()
    }

    /// kernel32 and the API sets are one set of functions under several names.
    fn is_kernel(stem: &str) -> bool {
        matches!(stem, "kernel32" | "kernelbase") || stem.starts_with("api-ms-win-core-")
    }

    fn rust_text(dir: &Path, out: &mut String) -> Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                if entry.file_name() != "target" {
                    rust_text(&path, out)?;
                }
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push_str(&std::fs::read_to_string(&path)?);
            }
        }
        Ok(())
    }

    fn rows(repository: &Path) -> Result<HashMap<String, Vec<Row>>> {
        let mut text = String::new();
        rust_text(&repository.join("rust"), &mut text)?;
        let table = std::fs::read_to_string(repository.join("src/port/imports.tsv"))?;
        let mut rows: HashMap<String, Vec<Row>> = HashMap::new();
        for line in table.lines().filter(|l| !l.starts_with('#')) {
            let mut fields = line.split('\t');
            let (Some(dll), Some(symbol), Some(target)) = (fields.next(), fields.next(), fields.next()) else {
                continue;
            };
            // yeet_win32 names its exports pw32_*, some through a macro that adds the prefix.
            let rust = target.starts_with("pw32_")
                || text.contains(&format!("fn {target}("))
                || text.contains(&format!("export_name = \"{target}\""));
            rows.entry(symbol.to_owned()).or_default().push(Row { dll: stem(dll), target: target.to_owned(), rust });
        }
        Ok(rows)
    }

    fn answer(
        rows: &HashMap<String, Vec<Row>>,
        shipped: &BTreeSet<String>,
        dll: &str,
        symbol: &str,
    ) -> (&'static str, String) {
        let stem = stem(dll);
        let row = rows.get(symbol).and_then(|rows| {
            rows.iter()
                .find(|r| r.dll == stem)
                .or_else(|| rows.iter().find(|r| is_kernel(&r.dll) && is_kernel(&stem)))
        });
        match row {
            Some(row) if row.target == "-" => ("stub", String::new()),
            Some(row) => (if row.rust { "rust" } else { "c" }, row.target.clone()),
            None if stem == "xmem" => ("dropped", String::new()),
            None if shipped.contains(&stem) => ("title", String::new()),
            None if own_export(dll, symbol).is_some() => ("loader", String::new()),
            None => ("wine", String::new()),
        }
    }

    pub fn run() -> Result<()> {
        let mut args = std::env::args_os().skip(1).map(PathBuf::from);
        let folder = args.next().context("the title's folder")?;
        let repository = args.next().context("the repository")?;
        let port = args.next();
        let shipped: BTreeSet<String> = std::fs::read_dir(&folder)?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .filter(|n| n.to_ascii_lowercase().ends_with(".dll"))
            .map(|n| stem(&n))
            .collect();
        let rows = rows(&repository)?;

        let mut tsv = String::from(
            "# Made by rust/yeet_kernel32/examples/imports.rs; notes/wine-imports.md has the counts.\n\
             # image\tdll\tfunction\tanswer\tby\tlinux\n",
        );
        let mut counts = String::from("| Image | Imports |");
        for (name, _) in ANSWERS {
            write!(counts, " {name} |")?;
        }
        counts.push_str(" Linux: kernel32 | Linux: ucrt | Linux: win32 | Linux: user32 | Linux: nobody |");
        counts.push_str(&format!("\n|---|{}\n", "---:|".repeat(6 + ANSWERS.len())));
        let mut lists = String::new();
        // The functions the title's own images miss, each once, whatever DLL name it goes by.
        let mut distinct = BTreeSet::new();

        let images = IMAGES.iter().map(|name| ((*name).to_owned(), folder.join(name)));
        for (image, path) in images.chain(port.map(|p| ("port.dll".to_owned(), p))) {
            let data = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let info = ImageInfo::parse(&data).with_context(|| image.clone())?;
            let mut found: BTreeMap<&str, usize> = BTreeMap::new();
            let mut native: BTreeMap<&str, usize> = BTreeMap::new();
            let mut missing: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            let mut seen = BTreeSet::new();
            for module in info.imports.iter().chain(&info.delay_imports) {
                for entry in &module.entries {
                    let symbol = entry.symbol.to_string();
                    if !seen.insert((stem(&module.dll), symbol.clone())) {
                        continue;
                    }
                    // port.dll is what holds our answers, so its own imports are what they call.
                    let (answer, by) = if image == "port.dll" {
                        let own = own_export(&module.dll, &symbol).is_some();
                        (if own { "loader" } else { "wine" }, String::new())
                    } else {
                        answer(&rows, &shipped, &module.dll, &symbol)
                    };
                    *found.entry(answer).or_default() += 1;
                    let linux = on_linux(&shipped, &module.dll, &symbol);
                    *native.entry(linux).or_default() += 1;
                    writeln!(tsv, "{image}\t{}\t{symbol}\t{answer}\t{by}\t{linux}", module.dll)?;
                    if answer == "wine" {
                        if image != "port.dll" {
                            distinct.insert(symbol.clone());
                        }
                        let mark = if linux == "-" { "" } else { "*" };
                        missing.entry(module.dll.to_ascii_lowercase()).or_default().insert(symbol + mark);
                    }
                }
            }
            write!(counts, "| {image} | {} |", seen.len())?;
            for (name, _) in ANSWERS {
                write!(counts, " {} |", found.get(name).unwrap_or(&0))?;
            }
            for answer in ["kernel32", "ucrt", "win32", "user32", "-"] {
                write!(counts, " {} |", native.get(answer).unwrap_or(&0))?;
            }
            counts.push('\n');
            let total: usize = missing.values().map(BTreeSet::len).sum();
            writeln!(lists, "\n## {image}: {total} from {} DLLs\n", missing.len())?;
            for (dll, names) in &missing {
                let names: Vec<&str> = names.iter().map(String::as_str).collect();
                writeln!(lists, "- **{dll}** ({}): `{}`", names.len(), names.join("`, `"))?;
            }
        }

        let mut page = String::from(
            "# What still comes from Wine\n\n\
             Made by rust/yeet_kernel32/examples/imports.rs from the import tables; don't edit. Every import, with \
             who answers it: wine-imports.tsv. What it means and what it can't see: native-loader.md.\n\n",
        );
        page.push_str(&counts);
        page.push('\n');
        for (name, what) in ANSWERS {
            writeln!(page, "- {name}: {what}.")?;
        }
        writeln!(
            page,
            "- Linux: kernel32: rust/yeet_kernel32 answers it in a Linux process, whoever answers it in the game today.\n\
             - Linux: ucrt: rust/yeet_ucrt does, likewise.\n\
             - Linux: win32: rust/yeet_win32 does (src/linux.rs, src/crt), likewise.\n\
             - Linux: user32: rust/yeet_user32 does, likewise.\n\
             - Linux: nobody: no answer yet in a Linux process. The rust, c and stub answers count here unless \
             one of these four has the function too: they are built for Windows."
        )?;
        writeln!(
            page,
            "\nWithout port.dll, the wine column is {} different functions, listed below by image. A `*` marks one \
             that one of the four answers on Linux; the game itself still gets it from Wine.",
            distinct.len()
        )?;
        page.push_str(&lists);
        std::fs::write(repository.join("notes/wine-imports.tsv"), tsv)?;
        std::fs::write(repository.join("notes/wine-imports.md"), page)?;
        print!("{counts}");
        Ok(())
    }
}
