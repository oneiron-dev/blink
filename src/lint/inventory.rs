//! Native target digest for the lint snapshot helper. It gives exactly the
//! result of `inventory()` in snapshot.py, format `blink-lint-linux-1`, and
//! makes the same checks in the same order. Only the helper starts it.
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const COMMAND: &str = "__blink-internal-inventory";

const FAILED: u8 = 2;
/// An output is not older than the edited sources. The helper reports a miss.
const TOO_NEW: u8 = 3;
/// This build has no native engine. The helper uses its own.
const ABSENT: u8 = 4;

// Kernel values from <asm/fcntl.h>. They differ between architectures.
#[cfg(target_arch = "x86_64")]
mod flags {
    pub const KNOWN: bool = true;
    pub const DIRECTORY: i32 = 0x1_0000;
    pub const NOFOLLOW: i32 = 0x2_0000;
    pub const NONBLOCK: i32 = 0x800;
}
#[cfg(target_arch = "aarch64")]
mod flags {
    pub const KNOWN: bool = true;
    pub const DIRECTORY: i32 = 0x4000;
    pub const NOFOLLOW: i32 = 0x8000;
    pub const NONBLOCK: i32 = 0x800;
}
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
mod flags {
    pub const KNOWN: bool = false;
    pub const DIRECTORY: i32 = 0;
    pub const NOFOLLOW: i32 = 0;
    pub const NONBLOCK: i32 = 0;
}

const BUFFER: usize = 256 * 1024;

#[derive(Debug)]
enum Stop {
    TooNew,
    Invalid(String),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Self::Invalid(error.to_string())
    }
}

fn require(ok: bool, reason: &str) -> Result<(), Stop> {
    if ok {
        Ok(())
    } else {
        Err(Stop::Invalid(reason.into()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Facts {
    mode: u32,
    dev: u64,
    ino: u64,
    size: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

impl From<&Metadata> for Facts {
    fn from(m: &Metadata) -> Self {
        let ns = |s: i64, n: i64| i128::from(s) * 1_000_000_000 + i128::from(n);
        Self {
            mode: m.mode(),
            dev: m.dev(),
            ino: m.ino(),
            size: m.size(),
            mtime_ns: ns(m.mtime(), m.mtime_nsec()),
            ctime_ns: ns(m.ctime(), m.ctime_nsec()),
        }
    }
}

fn lstat(path: &Path) -> io::Result<Metadata> {
    fs::symlink_metadata(path)
}

fn facts(path: &Path) -> io::Result<Facts> {
    Ok(Facts::from(&lstat(path)?))
}

/// The order of Python strings decoded as UTF-8 with surrogateescape.
fn surrogateescape_key(name: &[u8]) -> Vec<u32> {
    let mut key = Vec::with_capacity(name.len());
    for chunk in name.utf8_chunks() {
        key.extend(chunk.valid().chars().map(u32::from));
        key.extend(chunk.invalid().iter().map(|b| 0xDC00 + u32::from(*b)));
    }
    key
}

struct Record {
    path: PathBuf,
    relative: Vec<u8>,
    facts: Facts,
}

#[derive(Default)]
struct Catalog {
    dirs: Vec<(PathBuf, Facts)>,
    records: Vec<Record>,
}

impl Catalog {
    fn read(root: &Path, edited_at: Option<i128>) -> Result<Self, Stop> {
        check_dir(root)?;
        let mut catalog = Self::default();
        catalog.visit(root, &[], &lstat(root)?, edited_at)?;
        Ok(catalog)
    }

    fn visit(
        &mut self,
        folder: &Path,
        parent: &[u8],
        info: &Metadata,
        edited_at: Option<i128>,
    ) -> Result<(), Stop> {
        require(info.is_dir(), "non-directory or linked directory")?;
        let saved = Facts::from(info);
        check_age(&saved, edited_at)?;
        self.dirs.push((folder.to_owned(), saved));
        for (name, info) in scan(folder, &saved)? {
            let path = folder.join(&name);
            let mut relative = [parent, name.as_bytes()].concat();
            if info.is_dir() {
                relative.push(b'/');
                self.visit(&path, &relative, &info, edited_at)?;
            } else {
                require(info.is_file(), "linked or special file")?;
                let facts = Facts::from(&info);
                check_age(&facts, edited_at)?;
                self.records.push(Record {
                    path,
                    relative,
                    facts,
                });
            }
        }
        Ok(())
    }

    fn verify_dirs(&self, root: &Path) -> Result<(), Stop> {
        for (path, saved) in &self.dirs {
            require(facts(path)? == *saved, "directory changed")?;
        }
        check_dir(root)
    }
}

/// List one verified directory with one lstat for each entry. The descriptor
/// is closed before the caller goes deeper.
fn scan(folder: &Path, saved: &Facts) -> Result<Vec<(OsString, Metadata)>, Stop> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(flags::DIRECTORY | flags::NOFOLLOW)
        .open(folder)?;
    require(Facts::from(&dir.metadata()?) == *saved, "directory changed")?;
    // Resolve every name from the open descriptor, as with dir_fd in Python.
    let here = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()));
    let mut names = fs::read_dir(&here)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    names.sort_by_cached_key(|name| surrogateescape_key(name.as_bytes()));
    names
        .into_iter()
        .map(|name| {
            let info = lstat(&here.join(&name))?;
            Ok((name, info))
        })
        .collect()
}

fn check_dir(path: &Path) -> Result<(), Stop> {
    require(
        lstat(path)?.is_dir() && fs::canonicalize(path)? == path,
        "expected a real directory",
    )
}

fn check_age(facts: &Facts, edited_at: Option<i128>) -> Result<(), Stop> {
    if edited_at.is_some_and(|at| facts.mtime_ns >= at) {
        return Err(Stop::TooNew);
    }
    Ok(())
}

fn open_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(flags::NOFOLLOW | flags::NONBLOCK)
        .open(path)
}

/// Hash one file and verify the open descriptor before and after.
fn read_checked(path: &Path, expected: &Facts, buffer: &mut [u8]) -> Result<[u8; 32], Stop> {
    let mut file = open_file(path)?;
    require(
        Facts::from(&file.metadata()?) == *expected,
        "different input on open",
    )?;
    let mut h = Sha256::new();
    let mut total = 0;
    loop {
        match file.read(buffer) {
            Ok(0) => break,
            Ok(n) => {
                h.update(&buffer[..n]);
                total += n as u64;
                require(total <= expected.size, "file changed")?;
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    require(total == expected.size, "short read")?;
    require(
        Facts::from(&file.metadata()?) == *expected && facts(path)? == *expected,
        "file changed",
    )?;
    Ok(h.finalize().into())
}

/// Hash every file, the largest first. The caller is one of the workers.
fn read_all(records: &[Record], workers: usize) -> Result<Vec<[u8; 32]>, Stop> {
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(records[i].facts.size));
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let drain = || -> Result<Vec<(usize, [u8; 32])>, Stop> {
        let mut buffer = vec![0; BUFFER];
        let mut found = Vec::new();
        while !failed.load(Ordering::Relaxed) {
            let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) else {
                break;
            };
            match read_checked(&records[i].path, &records[i].facts, &mut buffer) {
                Ok(raw) => found.push((i, raw)),
                Err(stop) => {
                    failed.store(true, Ordering::Relaxed);
                    return Err(stop);
                }
            }
        }
        Ok(found)
    };
    let mut content = vec![None; records.len()];
    std::thread::scope(|scope| {
        let helpers: Vec<_> = (1..workers.min(records.len()))
            .map(|_| scope.spawn(drain))
            .collect();
        let mut results = vec![drain()];
        for helper in helpers {
            results.push(
                helper
                    .join()
                    .unwrap_or_else(|_| Err(Stop::Invalid("worker failed".into()))),
            );
        }
        for result in results {
            for (i, raw) in result? {
                content[i] = Some(raw);
            }
        }
        Ok::<_, Stop>(())
    })?;
    content
        .into_iter()
        .map(|raw| raw.ok_or_else(|| Stop::Invalid("unread file".into())))
        .collect()
}

fn feed(h: &mut Sha256, value: &[u8]) {
    h.update((value.len() as u64).to_le_bytes());
    h.update(value);
}

#[derive(Debug, PartialEq, Serialize)]
struct Inventory {
    files: usize,
    bytes: u64,
    digest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ids: Option<Vec<(u64, u64)>>,
}

/// Feed the results serially in catalog order and look at every path again.
fn aggregate(records: &[Record], content: &[[u8; 32]], with_ids: bool) -> Result<Inventory, Stop> {
    let mut h = Sha256::new();
    let mut bytes = 0;
    for (record, raw) in records.iter().zip(content) {
        let s = &record.facts;
        require(facts(&record.path)? == *s, "change during aggregate")?;
        feed(&mut h, &record.relative);
        feed(
            &mut h,
            format!("[{},{},{}]", s.mode, s.size, s.mtime_ns).as_bytes(),
        );
        feed(&mut h, raw);
        bytes += s.size;
    }
    Ok(Inventory {
        files: records.len(),
        bytes,
        digest: format!("{:x}", h.finalize()),
        ids: with_ids.then(|| records.iter().map(|r| (r.facts.dev, r.facts.ino)).collect()),
    })
}

struct Request {
    workers: usize,
    root: PathBuf,
    profile: String,
    edited_at: Option<i128>,
    with_ids: bool,
}

impl Request {
    fn parse(args: &[OsString]) -> Option<Self> {
        let [workers, root, profile, edited_at, ids] = args else {
            return None;
        };
        Some(Self {
            workers: match workers.to_str()? {
                "1" => 1,
                "2" => 2,
                "3" => 3,
                "4" => 4,
                _ => return None,
            },
            root: Path::new(root).is_absolute().then(|| root.into())?,
            profile: match profile.to_str()? {
                name @ ("debug" | "blink") => name.into(),
                _ => return None,
            },
            edited_at: match edited_at.to_str()? {
                "none" => None,
                ns => Some(ns.parse().ok()?),
            },
            with_ids: match ids.to_str()? {
                "ids" => true,
                "no-ids" => false,
                _ => return None,
            },
        })
    }

    fn run(&self) -> Result<Inventory, Stop> {
        let catalog = Catalog::read(&self.root, self.edited_at)?;
        let content = read_all(&catalog.records, self.workers)?;
        let found = aggregate(&catalog.records, &content, self.with_ids)?;
        let dir = self.root.join(&self.profile);
        require(
            found.files > 0
                && found.bytes > 0
                && dir.join("deps").is_dir()
                && dir.join(".fingerprint").is_dir(),
            "not a native dev target",
        )?;
        catalog.verify_dirs(&self.root)?;
        Ok(found)
    }
}

/// The arguments of the internal command, if this is one.
pub fn arguments() -> Option<Vec<OsString>> {
    let mut args = std::env::args_os().skip(1);
    (args.next()? == OsStr::new(COMMAND)).then(|| args.collect())
}

/// Print one JSON line. The exit code tells the helper what a failure means.
pub fn run(args: &[OsString]) -> ExitCode {
    if !flags::KNOWN {
        return ExitCode::from(ABSENT);
    }
    let result = Request::parse(args)
        .ok_or_else(|| Stop::Invalid("unexpected arguments".into()))
        .and_then(|request| request.run())
        .and_then(|found| {
            let mut line = serde_json::to_vec(&found).map_err(|e| Stop::Invalid(e.to_string()))?;
            line.push(b'\n');
            let mut out = io::stdout().lock();
            out.write_all(&line)?;
            Ok(out.flush()?)
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Stop::TooNew) => ExitCode::from(TOO_NEW),
        Err(Stop::Invalid(reason)) => {
            eprintln!("blink: target inventory stopped ({reason})");
            ExitCode::from(FAILED)
        }
    }
}

#[cfg(all(test, any(target_arch = "x86_64", target_arch = "aarch64")))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::time::Duration;

    const ELOOP: i32 = 40;
    const ENOTDIR: i32 = 20;

    struct Target(PathBuf);

    impl Target {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("blink-inventory-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            let root = path.canonicalize().unwrap();
            fs::create_dir_all(root.join("debug/deps")).unwrap();
            fs::create_dir(root.join("debug/.fingerprint")).unwrap();
            fs::write(root.join("debug/deps/a"), b"alpha").unwrap();
            fs::write(root.join("debug/deps/b"), vec![7; BUFFER * 2 + 1]).unwrap();
            fs::write(root.join("debug/empty"), b"").unwrap();
            Self(root)
        }

        fn request(&self, workers: usize, edited_at: Option<i128>) -> Request {
            Request {
                workers,
                root: self.0.clone(),
                profile: "debug".into(),
                edited_at,
                with_ids: true,
            }
        }

        fn reason(&self) -> String {
            match self.request(2, None).run() {
                Err(Stop::Invalid(reason)) => reason,
                other => panic!("{other:?}"),
            }
        }

        fn fifo(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            assert!(
                Command::new("mkfifo")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            path
        }
    }

    impl Drop for Target {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn open_flags_match_this_kernel() {
        let t = Target::new("flags");
        let open = |flags, path: &Path| {
            OpenOptions::new()
                .read(true)
                .custom_flags(flags)
                .open(path)
                .map_err(|e| e.raw_os_error().unwrap())
        };
        let file = t.0.join("debug/deps/a");
        let (link, folder) = (t.0.join("link"), t.0.join("folder"));
        symlink(&file, &link).unwrap();
        symlink(t.0.join("debug"), &folder).unwrap();
        for path in [&link, &folder] {
            assert!(open(0, path).is_ok());
            assert_eq!(open(flags::NOFOLLOW, path).unwrap_err(), ELOOP);
            assert_eq!(open_file(path).unwrap_err().raw_os_error(), Some(ELOOP));
        }
        assert!(open(flags::NOFOLLOW, &file).is_ok());
        assert_eq!(open(flags::DIRECTORY, &file).unwrap_err(), ENOTDIR);
        assert!(open(flags::DIRECTORY | flags::NOFOLLOW, &t.0).is_ok());
        assert!(open(flags::DIRECTORY | flags::NOFOLLOW, &folder).is_err());
        // Without O_NONBLOCK this waits for a writer that never comes.
        let fifo = t.fifo("fifo");
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || send.send(open_file(&fifo).is_ok()));
        assert!(receive.recv_timeout(Duration::from_secs(20)).unwrap());
    }

    #[test]
    fn names_sort_like_python_strings() {
        assert_eq!(surrogateescape_key(b"a/B"), [0x61, 0x2f, 0x42]);
        assert_eq!(surrogateescape_key("é😀".as_bytes()), [0xe9, 0x1f600]);
        assert_eq!(surrogateescape_key("e\u{301}".as_bytes()), [0x65, 0x301]);
        assert_eq!(surrogateescape_key(b"raw-\xff")[4..], [0xdcff]);
        assert_eq!(surrogateescape_key(b"\x80"), [0xdc80]);
        // Truncated, overlong, encoded surrogate and out of range sequences.
        for raw in [
            &b"\xe2\x82"[..],
            b"\xf0\x9f\x98",
            b"\xc0\xaf",
            b"\xed\xa0\x80",
            b"\xf4\x90\x80\x80",
        ] {
            let escaped: Vec<u32> = raw.iter().map(|b| 0xdc00 + u32::from(*b)).collect();
            assert_eq!(surrogateescape_key(raw), escaped);
            let inside = [b"a", raw, b"z"].concat();
            assert_eq!(surrogateescape_key(&inside)[1..=raw.len()], escaped);
        }
        // Raw bytes sort after U+D7FF and before U+E000, unlike in byte order.
        let mut names = [
            "\u{e000}".as_bytes(),
            b"\xff",
            "\u{d7ff}".as_bytes(),
            b"\x80",
            b"z",
        ];
        names.sort_by_cached_key(|n| surrogateescape_key(n));
        assert_eq!(
            names,
            [
                b"z",
                "\u{d7ff}".as_bytes(),
                b"\x80",
                b"\xff",
                "\u{e000}".as_bytes()
            ]
        );
    }

    #[test]
    fn python_orders_random_names_the_same_way() {
        // A fixed pseudorandom set of bytes near every UTF-8 boundary.
        const BYTES: &[u8] =
            b"aZ-.\x7f\x80\x8f\x90\x9f\xa0\xbf\xc0\xc2\xdf\xe0\xe2\xed\xee\xef\xf0\xf4\xf5\xff";
        let mut state = 7u32;
        let mut pick = |n: usize| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) as usize % n
        };
        let mut names: Vec<Vec<u8>> = (0..4000)
            .map(|_| (0..=pick(6)).map(|_| BYTES[pick(BYTES.len())]).collect())
            .collect();
        names.extend((0..4000).map(|_| {
            let c = char::from_u32(pick(0x8000) as u32 * 34).unwrap_or('\u{ffff}');
            format!("x{c}").into_bytes()
        }));
        names.sort();
        names.dedup();
        let hex = |names: &[Vec<u8>]| -> String {
            names
                .iter()
                .map(|n| n.iter().map(|b| format!("{b:02x}")).collect::<String>() + "\n")
                .collect()
        };
        let t = Target::new("order");
        let list = t.0.join("names");
        fs::write(&list, hex(&names)).unwrap();
        let out = Command::new("python3")
            .args(["-I", "-c", "import sys\nn=[bytes.fromhex(x).decode('utf-8','surrogateescape') for x in open(sys.argv[1])]\nfor x in sorted(n): print(x.encode('utf-8','surrogateescape').hex())"])
            .arg(&list)
            .output()
            .unwrap();
        assert!(out.status.success());
        names.sort_by_cached_key(|n| surrogateescape_key(n));
        assert!(String::from_utf8(out.stdout).unwrap() == hex(&names));
    }

    #[test]
    fn outputs_as_new_as_an_edit_are_a_miss() {
        let t = Target::new("age");
        let all = Catalog::read(&t.0, None).unwrap();
        let newest = all
            .dirs
            .iter()
            .map(|(_, f)| f.mtime_ns)
            .chain(all.records.iter().map(|r| r.facts.mtime_ns))
            .max()
            .unwrap();
        for workers in 1..=4 {
            assert!(t.request(workers, Some(newest + 1)).run().is_ok());
            assert!(matches!(
                t.request(workers, Some(newest)).run(),
                Err(Stop::TooNew)
            ));
        }
        // A directory alone counts too.
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        for path in all
            .records
            .iter()
            .map(|r| &r.path)
            .chain(all.dirs[1..].iter().map(|(p, _)| p))
        {
            File::open(path).unwrap().set_modified(old).unwrap();
        }
        let edited_at = facts(&t.0).unwrap().mtime_ns;
        assert!(matches!(
            t.request(1, Some(edited_at)).run(),
            Err(Stop::TooNew)
        ));
    }

    #[test]
    fn links_and_special_files_are_refused() {
        let t = Target::new("special");
        let good = t.request(1, None).run().unwrap();
        for target in ["debug/deps", "debug/deps/a", "absent"] {
            let link = t.0.join("debug/alias");
            symlink(t.0.join(target), &link).unwrap();
            assert_eq!(t.reason(), "linked or special file");
            fs::remove_file(link).unwrap();
        }
        let fifo = t.fifo("debug/fifo");
        assert_eq!(t.reason(), "linked or special file");
        fs::remove_file(fifo).unwrap();
        let socket = t.0.join("s");
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        assert_eq!(t.reason(), "linked or special file");
        fs::remove_file(socket).unwrap();
        assert_eq!(t.request(4, None).run().unwrap(), good);

        // The root itself has to be a real directory with a canonical name.
        let alias = t.0.join("debug/.fingerprint/root");
        symlink(&t.0, &alias).unwrap();
        for root in [alias, t.0.join("debug/.."), t.0.join("debug/deps/a")] {
            let request = Request {
                root,
                ..t.request(1, None)
            };
            assert!(matches!(request.run(), Err(Stop::Invalid(_))));
        }
    }

    #[test]
    fn a_change_at_any_stage_is_refused() {
        let t = Target::new("change");
        let deps = t.0.join("debug/deps");
        let victim = deps.join("b");
        let old = std::time::UNIX_EPOCH + Duration::from_secs(1_000);
        let invalid = |r: Result<(), Stop>, text: &str| match r {
            Err(Stop::Invalid(reason)) => assert_eq!(reason, text),
            other => panic!("{other:?}"),
        };
        for workers in 1..=4 {
            // Between the catalog and the read, with the same size.
            File::open(&victim).unwrap().set_modified(old).unwrap();
            let all = Catalog::read(&t.0, None).unwrap();
            fs::write(&victim, vec![workers as u8; BUFFER * 2 + 1]).unwrap();
            invalid(
                read_all(&all.records, workers).map(|_| ()),
                "different input on open",
            );
            // Between the read and the receipt.
            File::open(&victim).unwrap().set_modified(old).unwrap();
            let all = Catalog::read(&t.0, None).unwrap();
            let content = read_all(&all.records, workers).unwrap();
            fs::write(&victim, vec![0; BUFFER * 2 + 1]).unwrap();
            invalid(
                aggregate(&all.records, &content, false).map(|_| ()),
                "change during aggregate",
            );
            // A new entry after the catalog.
            File::open(&deps).unwrap().set_modified(old).unwrap();
            let all = Catalog::read(&t.0, None).unwrap();
            fs::write(deps.join("new"), b"").unwrap();
            invalid(all.verify_dirs(&t.0), "directory changed");
            fs::remove_file(deps.join("new")).unwrap();
        }
        // A file replaced by a link is never followed.
        let all = Catalog::read(&t.0, None).unwrap();
        fs::rename(&victim, t.0.join("moved")).unwrap();
        symlink(t.0.join("moved"), &victim).unwrap();
        assert!(read_all(&all.records, 2).is_err());
    }

    #[test]
    fn a_target_needs_content_and_its_folders() {
        let t = Target::new("shape");
        let request = Request {
            profile: "blink".into(),
            ..t.request(1, None)
        };
        assert!(matches!(request.run(), Err(Stop::Invalid(_))));
        for name in ["a", "b"] {
            fs::write(t.0.join("debug/deps").join(name), b"").unwrap();
        }
        assert_eq!(t.reason(), "not a native dev target");
        for name in ["debug/deps/a", "debug/deps/b", "debug/empty"] {
            fs::remove_file(t.0.join(name)).unwrap();
        }
        assert_eq!(t.reason(), "not a native dev target");
    }

    #[test]
    fn arguments_are_strict() {
        let parse = |args: &[&str]| {
            Request::parse(&args.iter().map(OsString::from).collect::<Vec<_>>()).is_some()
        };
        let good = ["4", "/x", "debug", "none", "ids"];
        assert!(parse(&good));
        assert!(parse(&[
            "1",
            "/x",
            "blink",
            "1600000000000000000",
            "no-ids"
        ]));
        assert!(!parse(&good[..4]));
        assert!(!parse(&["4", "/x", "debug", "none", "ids", "more"]));
        for (i, bad) in [
            (0, "0"),
            (0, "5"),
            (0, "04"),
            (0, "+4"),
            (1, "x"),
            (2, "release"),
            (2, "../debug"),
            (3, ""),
            (3, "1.5"),
            (4, "yes"),
        ] {
            let mut args = good;
            args[i] = bad;
            assert!(!parse(&args), "{bad}");
        }
    }
}
