use std::io::BufRead;
use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// A folder of the test's own, removed at its end.
struct Temp(PathBuf);
impl Temp {
    fn new() -> Temp {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("port-win32-saves-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Long-path form on Windows, as the port has it.
        Temp(if cfg!(windows) { format!(r"\\?\{}", dir.display()).into() } else { dir })
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl std::ops::Deref for Temp {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

const NO_SEEDS: Seeds = Seeds { given: None, larp: || None };

type State = Option<(String, Vec<(String, String)>)>;

fn change(name: &str, data: Option<&str>) -> Change {
    (name.into(), data.map(|d| Arc::from(d.as_bytes())))
}

fn slot(root: &Path) -> Container {
    Provider { root: root.into() }.container("Slot")
}

fn update(root: &Path, display: &str, changes: &[(&str, Option<&str>)]) -> HRESULT {
    let changes: Vec<Change> = changes.iter().map(|(n, d)| change(n, *d)).collect();
    submit(&slot(root), Some(display), &changes).map_or_else(|(hr, _)| hr, |_| S_OK)
}

fn state(root: &Path) -> State {
    let c = slot(root);
    let display = current_named(&c.dir, "Slot").unwrap()?.display;
    let text = |(n, d): (String, Vec<u8>)| (n, String::from_utf8(d).unwrap());
    Some((display, read(&c, None).0.unwrap().into_iter().map(text).collect()))
}

fn expect(display: &str, blobs: &[(&str, &str)]) -> State {
    Some((display.into(), blobs.iter().map(|(n, d)| (n.to_string(), d.to_string())).collect()))
}

// ---- a process killed at any step

static STEPS: AtomicU32 = AtomicU32::new(0);

fn child_arg(marker: &str) -> Option<String> {
    std::env::var(marker).ok()
}

pub(super) fn crash_point() {
    let Some(stop) = child_arg("SAVE_TEST_STOP") else {
        return;
    };
    if stop.parse() == Ok(STEPS.fetch_add(1, Ordering::SeqCst) + 1) {
        println!("STOPPED");
        let _ = std::io::stdout().flush();
        loop {
            std::thread::park();
        }
    }
}

#[test]
fn crash_child() {
    let (Some(root), Some(op)) = (child_arg("SAVE_TEST_ROOT"), child_arg("SAVE_TEST_OP")) else {
        return;
    };
    let root = PathBuf::from(root);
    let hr = if op == "update" {
        update(&root, "two", &[("a", Some("new a")), ("b", None), ("c", Some("new c"))])
    } else {
        delete(&root, "Slot")
    };
    assert_eq!(hr, S_OK);
    println!("FINISHED");
}

#[test]
fn a_kill_at_any_step_leaves_old_or_new() {
    let old = expect("one", &[("a", "old a"), ("b", "old b"), ("kept", "k")]);
    let new = expect("two", &[("a", "new a"), ("c", "new c"), ("kept", "k")]);
    for (op, after) in [("update", new), ("delete", None)] {
        let mut seen = (0, 0);
        for stop in 1.. {
            let root = Temp::new();
            assert_eq!(update(&root, "one", &[("a", Some("old a")), ("b", Some("old b")), ("kept", Some("k"))]), S_OK);
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "gamesave::tests::crash_child", "--nocapture", "--test-threads=1"])
                .env("SAVE_TEST_ROOT", &*root)
                .env("SAVE_TEST_OP", op)
                .env("SAVE_TEST_STOP", stop.to_string())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let mut finished = false;
            for line in std::io::BufReader::new(child.stdout.take().unwrap()).lines() {
                let line = line.unwrap();
                if line.contains("STOPPED") {
                    break;
                }
                finished |= line.contains("FINISHED");
            }
            let _ = child.kill();
            child.wait().unwrap();
            let left = state(&root);
            if left == old {
                seen.0 += 1;
            } else {
                assert_eq!(left, after, "{op}, killed at step {stop}");
                seen.1 += 1;
            }
            if finished {
                break;
            }
        }
        assert!(seen.0 > 0 && seen.1 > 1, "{op}: {seen:?}");
    }
}

// ---- names and layout

#[test]
fn names_are_exact() {
    for name in ["Save_1", "slot/2", "a.b c%", "\u{e9}t\u{e9}"] {
        let file = file_name(name);
        assert!(!file.contains(['.', '/', ' ']), "{file}");
        assert_eq!(decode(&file).as_deref(), Some(name));
    }
    for not_ours in ["x.new", "", "a%2", "a%zz", "a%00", "%ff"] {
        assert_eq!(decode(not_ours), None, "{not_ours}");
    }
    for good in ["Profile/Slot_1", "a/b/Save-2.sav", "x", &"a".repeat(256)] {
        assert!(valid_container(good), "{good}");
    }
    for bad in ["a b", "", "a/", "a.", "a..b", "a.b/c", "a-b/c", &"a".repeat(257)] {
        assert!(!valid_container(bad), "{bad}");
    }
    // As the C version and larp wrote them.
    assert_eq!(container_folder("Player"), "Player~333dc56ddffd8ea0");
    assert_eq!(container_folder("SettingsProfileSettings"), "SettingsProfileSettings~0b4e25fca06268d0");
    for (file, n) in [("v1", Some(1)), ("v0", None), ("v01", None), ("v+1", None), ("v1.new", None), ("w1", None)] {
        assert_eq!(version_number(file), n, "{file}");
    }
}

#[test]
fn containers_and_blobs_with_awkward_names() {
    let root = Temp::new();
    let p = Provider { root: root.to_owned() };
    let long = "n".repeat(300);
    let blobs = ["A", "a", "CON", "nul.txt", "x/y:z*?\"<>|", long.as_str(), "end. "];
    let data = |c: &str, b: &str| format!("{c}:{b}");
    let all = ["Save", "save", "SAVE/CON.x"];
    for c in all {
        let changes: Vec<Change> = blobs.iter().map(|b| change(b, Some(&data(c, b)))).collect();
        submit(&p.container(c), None, &changes).unwrap();
    }
    let listed: Vec<String> = containers(&root, None).unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(listed, ["SAVE/CON.x", "Save", "save"]);
    for c in all {
        let mut expected: Blobs = blobs.iter().map(|b| (b.to_string(), data(c, b).into_bytes())).collect();
        expected.sort();
        assert_eq!(read(&p.container(c), None).0.unwrap(), expected, "{c}");
    }
}

#[test]
fn a_version_on_disk() {
    let root = Temp::new();
    assert_eq!(update(&root, "One", &[("b", Some("bee")), ("a", Some(""))]), S_OK);
    let v1 = slot(&root).dir.join("v1");
    let file = |name: &str| std::fs::read(v1.join(name)).unwrap();
    assert_eq!(file("manifest"), b"\x04\0\0\0Slot\x03\0\0\0One\x01\0\0\0a\x01\0\0\0b");
    assert_eq!(file("blobs"), 2u32.to_le_bytes());
    assert_eq!((file("0"), file("1")), (Vec::new(), b"bee".to_vec()));
    assert_eq!(std::fs::read_dir(&v1).unwrap().count(), 4);
}

// ---- recovery

#[test]
fn a_broken_newer_version_costs_nothing() {
    let old = || expect("one", &[("a", "old"), ("b", "bee")]);
    type Break = fn(&Path);
    let breaks: [(&str, Break); 5] = [
        ("no manifest", |v| std::fs::remove_file(v.join("manifest")).unwrap()),
        // Cut after "a": it parses, and only the count tells.
        ("manifest cut at a name", |v| {
            let bytes = std::fs::read(v.join("manifest")).unwrap();
            std::fs::write(v.join("manifest"), &bytes[..bytes.len() - 5]).unwrap();
        }),
        ("manifest cut in a name", |v| {
            let bytes = std::fs::read(v.join("manifest")).unwrap();
            std::fs::write(v.join("manifest"), &bytes[..bytes.len() - 1]).unwrap();
        }),
        ("a blob missing", |v| std::fs::remove_file(v.join("1")).unwrap()),
        ("another's manifest", |v| std::fs::write(v.join("manifest"), b"\x01\0\0\0X\0\0\0\0").unwrap()),
    ];
    for (what, damage) in breaks {
        let root = Temp::new();
        assert_eq!(update(&root, "one", &[("a", Some("old")), ("b", Some("bee"))]), S_OK);
        let dir = slot(&root).dir;
        copy_tree(&dir.join("v1"), &dir.join("v7")).unwrap();
        damage(&dir.join("v7"));
        std::fs::create_dir(dir.join("v9.new")).unwrap();
        assert_eq!(state(&root), old(), "{what}");
        assert!(!dir.join("v9.new").exists(), "{what}");
        assert!(dir.join("v7").exists(), "{what}");
        // The next goes above the broken one.
        assert_eq!(update(&root, "two", &[("a", Some("new"))]), S_OK, "{what}");
        assert!(dir.join("v8").is_dir(), "{what}");
        assert_eq!(state(&root), expect("two", &[("a", "new"), ("b", "bee")]), "{what}");
    }
}

#[test]
fn no_whole_version_is_refused_and_kept() {
    let root = Temp::new();
    assert_eq!(update(&root, "one", &[("a", Some("x"))]), S_OK);
    let dir = slot(&root).dir;
    std::fs::remove_file(dir.join("v1").join("0")).unwrap();
    assert!(matches!(current(&dir), Err(Fail::Invalid)));
    assert!(containers(&root, None).unwrap().is_empty());
    assert_eq!(update(&root, "two", &[("a", Some("y"))]), NO_ACCESS);
    assert_eq!(read(&slot(&root), None).0, Err(NO_ACCESS));
    assert!(dir.join("v1").is_dir());
}

#[test]
fn a_version_without_a_count_is_accepted() {
    let root = Temp::new();
    assert_eq!(update(&root, "one", &[("a", Some("x"))]), S_OK);
    std::fs::remove_file(slot(&root).dir.join("v1").join("blobs")).unwrap();
    assert_eq!(state(&root), expect("one", &[("a", "x")]));
}

#[test]
fn limits() {
    assert_eq!(no_room(10, 0, QUOTA - 10, 100), None);
    assert_eq!(no_room(11, 0, QUOTA - 10, 100), Some(QUOTA_EXCEEDED));
    assert_eq!(no_room(11, 1, QUOTA - 10, 100), None);
    assert_eq!(no_room(11, 1, QUOTA - 10, 10), Some(OUT_OF_LOCAL_STORAGE));
    let root = Temp::new();
    let half: Arc<[u8]> = vec![0; MAX_UPDATE / 2 + 1].into();
    let changes = [("a".to_owned(), Some(half.clone())), ("b".to_owned(), Some(half))];
    assert_eq!(submit(&slot(&root), None, &changes).unwrap_err().0, UPDATE_TOO_BIG);
    submit(&slot(&root), None, &changes[..1]).unwrap();
    let p = Provider { root: root.to_owned() };
    assert_eq!(p.remaining(), (QUOTA - (MAX_UPDATE as u64 / 2 + 1)).min(sys::disk_free(&root)));
}

// ---- providers

fn older_layout(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("Save%20Game%20Data"), b"data").unwrap();
    std::fs::write(dir.join("Save%20Game%20Header"), b"header").unwrap();
    std::fs::write(dir.join("Save%20Game%20Data.new"), b"half").unwrap();
    std::fs::write(dir.join(".display"), b"Chapter 1").unwrap();
}

fn check_migrated(p: &Provider) {
    let c = p.container("Player");
    let blobs = read(&c, None).0.unwrap();
    assert_eq!(blobs, [("Save Game Data".into(), b"data".to_vec()), ("Save Game Header".into(), b"header".to_vec())]);
    let v = current_named(&c.dir, "Player").unwrap().unwrap();
    assert_eq!((v.dir.file_name(), v.display.as_str()), (Some("v1".as_ref()), "Chapter 1"));
}

#[test]
fn the_older_layout_moves_over() {
    let saves = Temp::new();
    let old = saves.join(USER_FOLDER).join("scid").join("Player");
    older_layout(&old);
    let p = Provider::open(&saves, Some("scid"), &NO_SEEDS).unwrap();
    assert!(!old.exists());
    check_migrated(&p);
}

#[test]
fn the_ports_first_layout_moves_over_and_stays() {
    let saves = Temp::new();
    let old = saves.join("scid");
    older_layout(&old.join("Player"));
    std::fs::write(old.join("Player").join(".commit"), b"").unwrap();
    older_layout(&old.join("Half"));
    let p = Provider::open(&saves, Some("scid"), &NO_SEEDS).unwrap();
    check_migrated(&p);
    assert_eq!(containers(&p.root, None).unwrap().len(), 1);
    assert!(!old.exists());
    assert!(saves.join("scid.pre-r111").join("Player").join(".display").exists());
}

#[test]
fn a_new_folder_is_seeded_once() {
    let source = Temp::new();
    let larp = source.join(USER_FOLDER).join("scid");
    std::fs::create_dir_all(&larp).unwrap();
    assert_eq!(update(&larp, "larp's", &[("a", Some("1"))]), S_OK);
    for given in [source.to_owned(), source.join(USER_FOLDER), larp.clone()] {
        let saves = Temp::new();
        let seeds = Seeds { given: Some(given), larp: || None };
        let p = Provider::open(&saves, Some("scid"), &seeds).unwrap();
        assert_eq!(state(&p.root), expect("larp's", &[("a", "1")]));
        assert_eq!(update(&p.root, "ours", &[("a", Some("2"))]), S_OK);
        let p = Provider::open(&saves, Some("scid"), &seeds).unwrap();
        assert_eq!(state(&p.root), expect("ours", &[("a", "2")]));
    }
    assert_eq!(state(&larp), expect("larp's", &[("a", "1")]));
    let root = Temp::new();
    let ours = root.join("scid");
    std::fs::create_dir(&ours).unwrap();
    let title = source.join("title");
    copy_tree(&source.join(USER_FOLDER), &title.join("saves").join(USER_FOLDER)).unwrap();
    seed_from_larp(Some(title), "scid", &ours);
    assert_eq!(state(&ours), expect("larp's", &[("a", "1")]));
}

#[test]
fn an_empty_configuration_id_is_the_default_one() {
    let saves = Temp::new();
    let open = |config| Provider::open(&saves, config, &NO_SEEDS).unwrap();
    let scid = open(Some("scid"));
    assert_eq!(update(&scid.root, "one", &[("a", Some("kept"))]), S_OK);
    let empty = open(Some(""));
    assert_eq!(empty.root, open(None).root);
    assert_ne!(empty.root, scid.root);
    assert_eq!(state(&empty.root), None);
    assert_eq!(state(&open(Some("other")).root), None);
    assert_eq!(state(&scid.root), expect("one", &[("a", "kept")]));
}

// ---- the title's calls

#[test]
fn saves_persist_across_providers() {
    let saves = Temp::new();
    let open = || give(Provider::open(&saves, Some("scid"), &NO_SEEDS).unwrap());
    // SAFETY: the calls as the title makes them, with handles and buffers that live through them.
    unsafe {
        let provider = open();
        let mut container = std::ptr::null();
        let create = PC_XGameSaveCreateContainer;
        assert_eq!(create(provider, c"bad name".as_ptr(), &mut container), INVALID_CONTAINER_NAME);
        assert_eq!(create(provider, c"Slot_1".as_ptr(), &mut container), S_OK);
        let mut update = std::ptr::null();
        assert_eq!(PC_XGameSaveCreateUpdate(container, c"Chapter 1".as_ptr(), &mut update), S_OK);
        let write = |name: &CStr, data: &[u8]| {
            PC_XGameSaveSubmitBlobWrite(update, name.as_ptr(), data.as_ptr(), data.len())
        };
        assert_eq!(write(c"world", b"hello"), S_OK);
        assert_eq!(write(c"player.dat", b"xy"), S_OK);
        assert_eq!(write(c"gone", b"z"), S_OK);
        assert_eq!(write(c"", b"z"), E_INVALIDARG);
        assert_eq!(PC_XGameSaveSubmitBlobDelete(update, c"gone".as_ptr()), S_OK);
        // Closed first: the handles hold what they need.
        PC_XGameSaveCloseContainer(container);
        PC_XGameSaveCloseProvider(provider);
        let mut b = XAsyncBlock::new();
        assert_eq!(PC_XGameSaveSubmitUpdateAsync(update, &mut b), S_OK);
        PC_XGameSaveCloseUpdate(update);
        assert_eq!(PC_XGameSaveSubmitUpdateResult(&mut b), S_OK);

        let provider = open();
        type Found = Vec<(String, String, u32, u64)>;
        unsafe extern "C" fn seen(info: *const ContainerInfo, context: *mut c_void) -> u8 {
            // SAFETY: valid during the callback; the context is the test's vector.
            let (info, out) = unsafe { (&*info, &mut *context.cast::<Found>()) };
            assert!(info.last_modified > 1_700_000_000 && !info.needs_sync);
            out.push((text(info.name).unwrap(), text(info.display_name).unwrap(), info.blob_count, info.total_size));
            1
        }
        let mut found = Found::new();
        let context = (&raw mut found).cast();
        assert_eq!(PC_XGameSaveEnumerateContainerInfo(provider, context, Some(seen)), S_OK);
        assert_eq!(PC_XGameSaveGetContainerInfo(provider, c"Slot_1".as_ptr(), context, Some(seen)), S_OK);
        assert_eq!(PC_XGameSaveGetContainerInfo(provider, c"None".as_ptr(), context, Some(seen)), S_OK);
        assert_eq!(found, vec![("Slot_1".into(), "Chapter 1".into(), 2, 7); 2]);

        assert_eq!(create(provider, c"Slot_1".as_ptr(), &mut container), S_OK);
        unsafe extern "C" fn blob_seen(info: *const BlobInfo, context: *mut c_void) -> u8 {
            // SAFETY: as in `seen`.
            unsafe { (*context.cast::<Vec<(String, u32)>>()).push((text((*info).name).unwrap(), (*info).size)) };
            1
        }
        let mut blobs: Vec<(String, u32)> = Vec::new();
        let context = (&raw mut blobs).cast();
        assert_eq!(PC_XGameSaveEnumerateBlobInfoByName(container, c"wor".as_ptr(), context, Some(blob_seen)), S_OK);
        assert_eq!(blobs, [("world".into(), 5)]);

        let mut b = XAsyncBlock::new();
        let wanted = [c"world".as_ptr(), c"player.dat".as_ptr()];
        assert_eq!(PC_XGameSaveReadBlobDataAsync(container, wanted.as_ptr(), 2, &mut b), S_OK);
        let size = b.answer_size();
        assert_eq!(size, 2 * BLOB + "world\0hello".len() + "player.dat\0xy".len());
        let check = |buffer: &[u64]| {
            let blob = |i: usize| {
                let entry = buffer.as_ptr().cast::<u8>().add(i * BLOB);
                let name = text(entry.cast::<*const c_char>().read_unaligned()).unwrap();
                let len = entry.add(8).cast::<u32>().read_unaligned() as usize;
                let data = entry.add(16).cast::<*const u8>().read_unaligned();
                (name, std::slice::from_raw_parts(data, len).to_vec())
            };
            assert_eq!(blob(0), ("world".into(), b"hello".to_vec()));
            assert_eq!(blob(1), ("player.dat".into(), b"xy".to_vec()));
        };
        let mut buffer = vec![0u64; size.div_ceil(8)];
        let out = buffer.as_mut_ptr().cast();
        let mut count = 0;
        assert_eq!(PC_XGameSaveReadBlobDataResult(&mut b, 8, out, &mut count), BUFFER_TOO_SMALL);
        assert_eq!(PC_XGameSaveReadBlobDataResult(&mut b, size, out, &mut count), S_OK);
        assert_eq!(count, 2);
        check(&buffer);

        let mut buffer = vec![0u64; size.div_ceil(8)];
        let out = buffer.as_mut_ptr().cast();
        let missing = [c"nothing".as_ptr()];
        let read = PC_XGameSaveReadBlobData;
        assert_eq!(read(container, missing.as_ptr(), &mut 1, size, out), BLOB_NOT_FOUND);
        assert_eq!(read(container, wanted.as_ptr(), &mut 2, 8, out), BUFFER_TOO_SMALL);
        assert_eq!(read(container, wanted.as_ptr(), &mut 2, size, out), S_OK);
        check(&buffer);

        let mut b = XAsyncBlock::new();
        let mut left = 0;
        assert_eq!(PC_XGameSaveGetRemainingQuotaAsync(provider, &mut b), S_OK);
        assert_eq!(PC_XGameSaveGetRemainingQuotaResult(&mut b, &mut left), S_OK);
        assert_eq!(left as u64, (QUOTA - 7).min(sys::disk_free(&saves)));

        for _ in 0..2 {
            assert_eq!(PC_XGameSaveDeleteContainerAsync(provider, c"Slot_1".as_ptr(), &mut b), S_OK);
            assert_eq!(PC_XGameSaveDeleteContainerResult(&mut b), S_OK);
        }
        assert!(containers(&(*provider).root, None).unwrap().is_empty());
        PC_XGameSaveCloseContainer(container);
        PC_XGameSaveCloseProvider(provider);
    }
}

#[test]
fn long_log_lines_go_out_whole() {
    let line = format!("{}{}", "dir\\".repeat(60), "\u{e9}".repeat(200));
    let pieces = pieces(&line);
    assert_eq!(pieces.concat(), line);
    assert!(pieces.iter().all(|p| p.len() <= PIECE));
}

/// Every container in SAVE_TEST_PROVIDER (a provider folder another version wrote; only read) comes
/// out of a commit here byte for byte.
#[test]
#[ignore = "needs a real save folder"]
fn real_saves_are_written_alike() {
    let real = PathBuf::from(child_arg("SAVE_TEST_PROVIDER").unwrap());
    let (ours, copy) = (Temp::new(), Temp::new());
    copy_tree(&real, &copy).unwrap();
    let found = containers(&copy, None).unwrap();
    assert!(!found.is_empty());
    for s in &found {
        let (from, to) = (container_dir(&copy, &s.name), container_dir(&ours, &s.name));
        let v = current_named(&from, &s.name).unwrap().unwrap();
        let data: Vec<Vec<u8>> = (0..v.blobs.len()).map(|i| std::fs::read(v.blob(i)).unwrap()).collect();
        let sources = v.blobs.iter().zip(&data).map(|(b, d)| (b.name.as_str(), Source::Data(d))).collect();
        commit(&to, 1, &v.name, &v.display, &sources).unwrap();
        let mut files: Vec<_> = std::fs::read_dir(&v.dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        files.sort();
        assert_eq!(files.len(), v.blobs.len() + 2);
        for file in files {
            let alike = std::fs::read(v.dir.join(&file)).unwrap() == std::fs::read(to.join("v1").join(&file)).unwrap();
            assert!(alike, "{} {file:?}", s.name);
        }
    }
    println!("{} containers alike", found.len());
}
