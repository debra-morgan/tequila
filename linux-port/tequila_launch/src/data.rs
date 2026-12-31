//! The one folder a run of the title writes to: its saves, caches and temporary files, and the folder it
//! takes for its package.
//!
//! ```text
//! <data>/yeet-launch-data              says that the folder is the launcher's; locked while a launch uses it
//! <data>/package/                      G:, and the current folder: links to the title's files and the patched ones
//! <data>/local/                        %LOCALAPPDATA%
//! <data>/local/game_scarlett_master/   what the port keeps: saves, storage, shader-objects, ...
//!     temp/                            T:
//!     scratch/                         D:
//! ```

use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use yeet_kernel32::{ResolveMode, mount_at, resolve_path, set_variable, write_only_in};

const MARKER: &str = "yeet-launch-data";
/// In the port's folder: `<shader-objects>/<v1- or spirv-><id>/<key>`, and the literals-*.bin they count on.
const SHADERS: &str = "shader-objects";
/// The switches that name a file or folder the port writes to.
const OUTPUTS: [&str; 6] = [
    "SCARLETT_PRESENT_DUMP_DIR",
    "SCARLETT_VK_IMAGE_DUMP",
    "SCARLETT_VK_ONLY_DRAWS_DIR",
    "SCARLETT_VA_LEDGER_DUMP",
    "SCARLETT_VA_EXPLAIN_FILE",
    "SCARLETT_GPU_VA_LOG",
];
/// storage_pc.c's folder in %LOCALAPPDATA%.
const PORT_FOLDER: &str = "game_scarlett_master";
/// Where storage_pc.c looks for another program's saves of the title, to take them over on a first run.
const OTHER_SAVES: [&str; 3] = ["LARP_DATA_DIR", "XDG_DATA_HOME", "HOME"];

/// A data folder, held by this launch.
pub struct DataFolder {
    pub exe: PathBuf,
    pub package: PathBuf,
    local: PathBuf,
    /// The title's own folder and the build's.
    theirs: [PathBuf; 2],
    _held: File,
}

impl DataFolder {
    /// Opens `data`, or makes it, and links the package anew. Refuses a folder that has anything in it and
    /// isn't the launcher's, one in a Wine prefix, and one that shares files with the title's or the exe's.
    pub fn open(data: &Path, exe: &Path, title: &Path) -> Result<Self> {
        let real = |path: &Path| path.canonicalize().with_context(|| path.display().to_string());
        let (exe, title) = (real(exe)?, real(title)?);
        let build = exe.parent().context("the exe has no folder")?;
        // Where it is, before anything is made there.
        let data = match data.canonicalize() {
            Ok(data) => data,
            Err(_) => {
                let data = std::path::absolute(data)?;
                let name = data.file_name().context("the data folder has no name")?;
                real(data.parent().context("the data folder has no parent")?)?.join(name)
            }
        };
        for (other, what) in [(title.as_path(), "the title's folder"), (build, "the exe's folder")] {
            ensure!(
                !data.starts_with(other) && !other.starts_with(&data),
                "the data folder {} and {what} {} are one in the other",
                data.display(),
                other.display()
            );
        }
        if let Some(prefix) = data.ancestors().find(|a| a.ends_with("drive_c") || a.join("system.reg").exists()) {
            bail!("the data folder {} is in a Wine prefix, {}", data.display(), prefix.display());
        }
        match fs::create_dir(&data) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                return Err(e).with_context(|| format!("making {}", data.display()));
            }
            _ => {}
        }
        let marker = data.join(MARKER);
        ensure!(
            marker.is_file() || fs::read_dir(&data)?.next().is_none(),
            "{} has files in it, and none of them is {MARKER}: it isn't a data folder of the launcher",
            data.display()
        );
        let held = File::options().create(true).truncate(false).write(true).open(&marker)?;
        held.try_lock().with_context(|| format!("{} is used by another launch", data.display()))?;

        let folder = Self {
            exe: data.join("package").join(exe.file_name().context("the exe has no name")?),
            package: data.join("package"),
            local: data.join("local"),
            theirs: [title.clone(), build.to_owned()],
            _held: held,
        };
        for made in [&folder.package, &folder.temp(), &folder.scratch()] {
            fs::create_dir_all(made)?;
        }
        unlink_all(&folder.package)?;
        // The build's first: a file of the title's with such a name is the unpatched one.
        fs::canonicalize(&exe).and_then(|exe| symlink(exe, &folder.exe))?;
        for entry in fs::read_dir(build)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
                link(&path, &folder.package)?;
            }
        }
        let is_exe = |path: &Path| path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        for entry in fs::read_dir(&title)? {
            let path = entry?.path();
            if !is_exe(&path) {
                link(&path, &folder.package)?;
            }
        }
        Ok(folder)
    }

    fn temp(&self) -> PathBuf {
        self.local.join(PORT_FOLDER).join("temp")
    }

    fn scratch(&self) -> PathBuf {
        self.local.join(PORT_FOLDER).join("scratch")
    }

    /// Gives a data folder without a shader cache the one in `from`: links to its programs, and copies of the
    /// literals files, which the port adds to. Only once: later the two files' slots may differ, and a program
    /// goes with its own.
    pub fn start_shaders_from(&self, from: &Path) -> Result<()> {
        let to = self.local.join(PORT_FOLDER).join(SHADERS);
        if to.exists() {
            println!("shaders        {} is there; {} isn't used", to.display(), from.display());
            return Ok(());
        }
        let from = from.canonicalize().with_context(|| from.display().to_string())?;
        // Under another name until it is whole.
        let part = to.with_extension("part");
        if part.exists() {
            fs::remove_dir_all(&part)?;
        }
        fs::create_dir(&part)?;
        let (mut programs, mut literals) = (0, Vec::new());
        for entry in fs::read_dir(&from)? {
            let entry = entry?;
            if !entry.path().is_dir() {
                literals.push(entry);
                continue;
            }
            let folder = part.join(entry.file_name());
            fs::create_dir(&folder)?;
            for program in fs::read_dir(entry.path())? {
                let program = program?;
                symlink(program.path(), folder.join(program.file_name()))?;
                programs += 1;
            }
        }
        // Last: a literal is on disk before a program that uses it.
        for file in &literals {
            fs::copy(file.path(), part.join(file.file_name()))?;
        }
        ensure!(programs > 0 && !literals.is_empty(), "{} is no shader-objects folder", from.display());
        fs::rename(&part, &to)?;
        println!("shaders        {programs} programs linked from {}", from.display());
        Ok(())
    }

    /// The files and folders outside this one that switches tell the port to write to.
    fn outputs() -> Vec<PathBuf> {
        let mut outputs = Vec::new();
        let mut add = |value: &str| match resolve_path(value, ResolveMode::Create) {
            Ok(path) => outputs.push(path),
            Err(code) => eprintln!("launch: {value} can't be written to: Windows error {code}"),
        };
        let set = |name| std::env::var(name).ok().filter(|v: &String| !v.is_empty());
        for name in OUTPUTS {
            match set(name) {
                // Beside VKD3D's log (gpu_va_log_pc.c).
                Some(value) if name == "SCARLETT_GPU_VA_LOG" && value == "1" => {
                    if let Some(log) = set("VKD3D_LOG_FILE") {
                        add(&format!("{}.gpuva.log", log.strip_suffix(".vkd3d.log").unwrap_or(&log)));
                    }
                }
                Some(value) if name == "SCARLETT_VA_EXPLAIN_FILE" => {
                    add(&format!("{value}.done"));
                    add(&value);
                }
                Some(value) => add(&value),
                None => {}
            }
        }
        outputs
    }

    /// Makes this process's drives, current folder and the title's environment those of the folder. The host's
    /// environment stays, for the Linux libraries.
    pub(crate) fn give_to_title(&self) -> Result<()> {
        for (letter, root) in [('G', &self.package), ('T', &self.temp()), ('D', &self.scratch())] {
            mount_at(letter, root);
            println!("drive          {letter}: is {}", root.display());
        }
        std::env::set_current_dir(&self.package)?;
        for name in OTHER_SAVES {
            set_variable(name, None);
        }
        let local = windows_path(&self.local)?;
        for name in ["LOCALAPPDATA", "APPDATA", "USERPROFILE"] {
            set_variable(name, Some(&local));
        }
        for name in ["TEMP", "TMP"] {
            set_variable(name, Some(&windows_path(&self.temp())?));
        }
        let mut only = vec![self.package.clone(), self.local.clone()];
        only.extend(Self::outputs());
        ensure!(write_only_in(&only, &self.theirs)?, "where the title may write was set before");
        for path in &only {
            println!("writes         {}", path.display());
        }
        println!("saves, caches  {}", self.local.join(PORT_FOLDER).display());
        Ok(())
    }
}

/// On `Z:`, which is the host's root, as under Wine.
fn windows_path(path: &Path) -> Result<String> {
    let path = path.to_str().with_context(|| format!("{} isn't UTF-8", path.display()))?;
    ensure!(!path.contains('\\'), "{path} has a backslash in it");
    Ok(format!("Z:{}", path.replace('/', "\\")))
}

/// Takes the links of an earlier launch away, and leaves what the title wrote.
fn unlink_all(folder: &Path) -> Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            fs::remove_file(entry.path())?;
        } else if kind.is_dir() {
            unlink_all(&entry.path())?;
        }
    }
    Ok(())
}

/// Links `from` into the folder `to`, unless a file of its name, in any case, is there. A folder becomes a real
/// one with links in it: a new file in it is not made in the title's.
fn link(from: &Path, to: &Path) -> Result<()> {
    let name = from.file_name().context("a path without a name")?;
    let there = fs::read_dir(to)?
        .filter_map(|entry| Some(entry.ok()?.file_name()))
        .find(|other| other.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase());
    if !fs::metadata(from).with_context(|| from.display().to_string())?.is_dir() {
        if there.is_none() {
            symlink(from, to.join(name)).with_context(|| format!("linking {}", from.display()))?;
        }
        return Ok(());
    }
    let folder = to.join(there.as_deref().unwrap_or(name));
    fs::create_dir_all(&folder)?;
    for entry in fs::read_dir(from)? {
        link(&entry?.path(), &folder)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A title, a build and a place for data, in the temp folder.
    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("yeet-launch-{name}-{}", std::process::id()));
            for folder in ["title/pack", "build"] {
                fs::create_dir_all(root.join(folder)).unwrap();
            }
            let root = root.canonicalize().unwrap();
            for file in ["title/a.rpf", "title/pack/b.rpf", "title/Patched.DLL", "title/plain.dll", "title/title.exe"] {
                fs::write(root.join(file), "title").unwrap();
            }
            for file in ["build/yeet.exe", "build/patched.dll", "build/patched.tsv"] {
                fs::write(root.join(file), "build").unwrap();
            }
            Self(root)
        }

        fn open(&self, data: &str) -> Result<DataFolder> {
            DataFolder::open(&self.0.join(data), &self.0.join("build/yeet.exe"), &self.0.join("title"))
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_package_is_the_title_with_the_patched_files() {
        let place = Place::new("package");
        let data = place.open("data").unwrap();
        let mut names: Vec<_> =
            fs::read_dir(&data.package).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["a.rpf", "pack", "patched.dll", "plain.dll", "yeet.exe"]);
        let read = |file: &str| fs::read_to_string(data.package.join(file)).unwrap();
        assert_eq!([read("patched.dll"), read("yeet.exe"), read("pack/b.rpf")], ["build", "build", "title"]);

        fs::write(data.package.join("pack/new.txt"), "new").unwrap();
        assert!(!place.0.join("title/pack/new.txt").exists());
        assert!(place.open("data").is_err(), "in use");
        drop(data);
        fs::remove_file(place.0.join("title/a.rpf")).unwrap();
        let again = place.open("data").unwrap();
        assert!(again.package.join("pack/new.txt").is_file(), "what the title wrote stays");
        assert!(again.package.join("a.rpf").symlink_metadata().is_err(), "the link went with its file");
        assert!(place.0.join("title/pack/b.rpf").is_file());
    }

    #[test]
    fn folders_that_are_not_ours_are_refused_and_left_alone() {
        let place = Place::new("refused");
        for folder in ["saves", "prefix/drive_c/data", "registry/data"] {
            fs::create_dir_all(place.0.join(folder)).unwrap();
        }
        fs::write(place.0.join("saves/SAVE"), "").unwrap();
        fs::write(place.0.join("registry/system.reg"), "").unwrap();
        symlink(place.0.join("title"), place.0.join("alias")).unwrap();
        for data in
            ["saves", "prefix/drive_c/data", "registry/data", "title", "title/data", "alias/data", "build/data", "", "no/such"]
        {
            assert!(place.open(data).is_err(), "{data}");
        }
        assert_eq!(fs::read_dir(place.0.join("saves")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(place.0.join("title")).unwrap().count(), 5);
        assert!(!place.0.join("build/data").exists());
    }

    #[test]
    fn shaders_start_from_another_run_once() {
        let place = Place::new("shaders");
        let warm = place.0.join("warm");
        fs::create_dir_all(warm.join("v1-a")).unwrap();
        fs::write(warm.join("v1-a/one.sobj"), "one").unwrap();
        let data = place.open("data").unwrap();
        assert!(data.start_shaders_from(&warm).is_err(), "no literals");
        fs::write(warm.join("literals-b.bin"), "literals").unwrap();
        data.start_shaders_from(&warm).unwrap();
        let ours = data.local.join("game_scarlett_master/shader-objects");
        assert_eq!(fs::read_to_string(ours.join("v1-a/one.sobj")).unwrap(), "one");
        assert!(!ours.join("literals-b.bin").is_symlink());
        fs::write(warm.join("v1-a/two.sobj"), "two").unwrap();
        data.start_shaders_from(&warm).unwrap();
        assert!(!ours.join("v1-a/two.sobj").exists());
    }

    #[test]
    fn paths_as_wine_gives_them() {
        assert_eq!(windows_path(Path::new("/a b/c")).unwrap(), r"Z:\a b\c");
        assert!(windows_path(Path::new("/a\\b")).is_err());
    }
}
