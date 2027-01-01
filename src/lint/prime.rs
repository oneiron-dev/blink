//! Explicit, one-time check primer. Never clean the supplied source.
use crate::settings;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

const FLAG: &str = "--prime-from-check";

pub(super) fn take(args: &mut Vec<OsString>) -> Result<Option<PathBuf>, String> {
    let mut src = None;
    let mut i = 0;
    while i < args.len() && args[i] != "--" {
        if args[i] != FLAG
            && !args[i]
                .to_str()
                .is_some_and(|x| x.starts_with("--prime-from-check="))
        {
            i += 1;
            continue;
        }
        if src.is_some() {
            return Err("pass --prime-from-check once".into());
        }
        let path = settings::option(&args[i..], FLAG)
            .map(PathBuf::from)
            .ok_or("expected an absolute check target")?;
        super::literal(&path)?;
        if !path.is_absolute()
            || path.parent().is_none()
            || path
                .components()
                .any(|c| c == std::path::Component::ParentDir)
        {
            return Err("use the absolute path to a dedicated check target".into());
        }
        if args[i] == FLAG {
            args.remove(i);
        }
        args.remove(i);
        src = Some(path);
    }
    if src.is_some() {
        if !cfg!(target_os = "linux") {
            return Err("the check primer currently supports Linux".into());
        }
        let first = settings::before_separator(args);
        let has = |name: &str| first.iter().any(|x| x == name);
        if !has("--no-deps")
            || !(has("--frozen") || (has("--locked") && has("--offline")))
            || settings::option(args, "--target").is_some()
        {
            return Err(
                "use --prime-from-check with --no-deps --locked --offline and a native target"
                    .into(),
            );
        }
    }
    Ok(src)
}

// A bind of check/debug has no visible check ancestor. Match the filesystem
// and its internal paths instead. This assumes quiet, trusted mounts, just
// as the copier assumes a quiet, trusted check target.
#[cfg(target_os = "linux")]
mod mounts {
    use std::borrow::Cow;
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::{Component, Path, PathBuf};

    const UNKNOWN: &str = "cannot verify primer paths in /proc/self/mountinfo";
    const OVERLAP: &str =
        "check and Clippy trees overlap through a mount, choose a separate --target-dir";

    fn literal(path: &Path) -> bool {
        path.is_absolute() && !path.components().any(|c| c == Component::ParentDir)
    }

    // mountinfo is byte-oriented. Unescape exactly once, even for a literal
    // backslash followed by octal digits. Borrow the common unescaped case.
    fn field(raw: &[u8]) -> Result<Cow<'_, Path>, &'static str> {
        let path: Cow<'_, Path> = if raw.contains(&b'\\') {
            let mut chunks = raw.split(|b| *b == b'\\');
            let mut bytes = chunks.next().unwrap_or_default().to_vec();
            for part in chunks {
                let (code, tail) = part.split_at_checked(3).ok_or(UNKNOWN)?;
                bytes.push(match code {
                    b"040" => b' ',
                    b"011" => b'\t',
                    b"012" => b'\n',
                    b"134" => b'\\',
                    _ => return Err(UNKNOWN),
                });
                bytes.extend_from_slice(tail);
            }
            Cow::Owned(PathBuf::from(OsString::from_vec(bytes)))
        } else {
            Cow::Borrowed(Path::new(OsStr::from_bytes(raw)))
        };
        if !literal(&path) {
            return Err(UNKNOWN);
        }
        Ok(path)
    }

    pub(super) fn separate(table: &[u8], source: &Path, dir: &Path) -> Result<(), &'static str> {
        let base = dir.parent().ok_or(UNKNOWN)?;
        if !literal(source) || !literal(dir) {
            return Err("use absolute primer paths without '..'");
        }
        let (mut read, mut write) = (Vec::new(), Vec::new());
        let mut covered = [false; 2];
        for line in table.split(|c| *c == b'\n').filter(|s| !s.is_empty()) {
            let mut fields = line.splitn(6, |c| *c == b' ');
            let dev = fields.nth(2).ok_or(UNKNOWN)?;
            let root = fields.next().ok_or(UNKNOWN)?;
            let point = field(fields.next().ok_or(UNKNOWN)?)?;
            let mut pair = dev.split(|c| *c == b':');
            let valid = |n: &[u8]| !n.is_empty() && n.iter().all(u8::is_ascii_digit);
            if !pair.next().is_some_and(valid)
                || !pair.next().is_some_and(valid)
                || pair.next().is_some()
                || !fields
                    .next()
                    .is_some_and(|v| v.split(|c| *c == b' ').any(|f| f == b"-"))
            {
                return Err(UNKNOWN);
            }
            // Include every covering mount, even when stacked. Also inspect
            // submounts in either tree. Staging uses base, but other selections
            // beneath base are never opened by this invocation.
            for (i, path, tree, regions) in
                [(0, source, source, &mut read), (1, base, dir, &mut write)]
            {
                let suffix = if let Ok(rest) = path.strip_prefix(&*point) {
                    covered[i] = true;
                    rest
                } else if point.starts_with(tree) {
                    Path::new("")
                } else {
                    continue;
                };
                regions.push((dev, field(root)?.join(suffix)));
            }
        }
        if !covered[0] || !covered[1] {
            return Err(UNKNOWN);
        }
        for (dev, a) in &read {
            for (other, b) in &write {
                if dev == other && (a.starts_with(b) || b.starts_with(a)) {
                    return Err(OVERLAP);
                }
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn check(extra: &str) -> Result<(), &'static str> {
            let table = format!("1 0 8:1 / / rw - ext4 disk rw\n{extra}");
            separate(
                table.as_bytes(),
                Path::new("/check"),
                Path::new("/dest/blink-clippy/selection"),
            )
        }

        #[test]
        fn catches_descendant_binds_in_either_tree() {
            for extra in [
                "2 1 8:1 /check/debug /dest rw - ext4 disk rw\n",
                "2 1 8:1 /dest/blink-clippy/sub /check ro - ext4 disk rw\n",
                "2 1 8:1 /check/debug /dest/blink-clippy/selection rw - ext4 disk rw\n",
                "2 1 8:1 /check/debug/deps /dest/blink-clippy/selection/debug rw - ext4 disk rw\n",
                "2 1 8:2 /seed /check/debug ro - ext4 disk rw\n\
                 3 1 8:2 /seed/deps /dest rw - ext4 disk rw\n",
                "2 1 8:2 /host\\040disk/check /check ro - ext4 disk rw\n\
                 3 1 8:2 /host\\040disk/check/debug /dest rw - ext4 disk rw\n",
            ] {
                assert_eq!(check(extra), Err(OVERLAP));
            }
        }

        #[test]
        fn permits_sibling_mounts_and_unrelated_selections() {
            check("").unwrap();
            check(
                "2 1 8:2 /host/check /check ro - ext4 disk rw\n\
                 3 1 8:2 /host/check2 /dest rw - ext4 disk rw\n\
                 4 3 8:2 /host/check/debug /dest/blink-clippy/other rw - ext4 disk rw\n",
            )
            .unwrap();
            check("2 1 8:2 /check/debug /dest rw - ext4 disk rw\n").unwrap();
        }

        #[test]
        fn refuses_incomplete_coverage_and_ambiguous_paths() {
            let source = Path::new("/check");
            let dir = Path::new("/dest/blink-clippy/selection");
            assert!(separate(b"", source, dir).is_err());
            assert!(separate(b"1 0 8:1 / /check rw - ext4 disk rw\n", source, dir).is_err());
            assert!(check("2 1 8:1 /../hidden /dest rw - ext4 disk rw\n").is_err());
            assert!(check("2 1 :1 / /dest rw - ext4 disk rw\n").is_err());
            assert!(check("2 1 8:1 / /dest rw\n").is_err());
            assert_eq!(
                &*field(br"/a\134040b\040c").unwrap(),
                Path::new(r"/a\040b c")
            );
        }
    }
}

// Check even on a repeat, when the Python copier is not invoked.
pub(super) fn check(s: &settings::Settings, source: &Path, dir: &Path) -> Result<(), String> {
    if s.unknown || s.target.is_some() || !s.target_list.is_empty() {
        return Err("a check primer needs known Cargo settings without a configured target".into());
    }
    let parent = dir.parent().ok_or("expected a scoped Clippy directory")?;
    if parent.starts_with(source) || source.starts_with(parent) {
        return Err("choose a Clippy base separate from the supplied check directory".into());
    }
    #[cfg(target_os = "linux")]
    {
        use std::fs;
        use std::os::unix::fs::MetadataExt;
        let table = fs::read("/proc/self/mountinfo")
            .map_err(|e| format!("cannot inspect primer mounts ({e})"))?;
        mounts::separate(&table, source, dir)?;
        let identity = |p: &Path| -> Result<Option<(u64, u64)>, String> {
            match fs::symlink_metadata(p) {
                Ok(meta) if meta.is_dir() => Ok(Some((meta.dev(), meta.ino()))),
                Ok(_) => {
                    Err("primer paths must contain only real directories, without symlinks".into())
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("could not inspect primer paths ({e})")),
            }
        };
        let left = identity(source)?;
        let right = identity(parent)?;
        for (path, other) in [(dir, left), (source, right)] {
            for entry in path.ancestors() {
                if let Some(id) = identity(entry)? {
                    if other == Some(id) {
                        return Err("the primer and check paths overlap".into());
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn prepare(
    cargo: &OsStr,
    source: &Path,
    dir: &Path,
    args: &[OsString],
    workers: usize,
) -> Result<(), String> {
    let mut command = Command::new("python3");
    command
        .args(["-I", "-B", "-c", include_str!("prime.py")])
        .arg(workers.to_string())
        .arg(cargo)
        .arg(source)
        .arg(dir);
    if settings::option(args, "--profile").is_some_and(|n| n == "blink") {
        command.arg("--blink-dev");
    }
    if let Some(manifest) = settings::option(args, "--manifest-path") {
        command.arg(manifest);
    }
    let result = command
        .status()
        .map_err(|e| format!("could not start the Python 3 check primer ({e})"))?;
    if !result.success() {
        return Err("check primer stopped before running Clippy".into());
    }
    Ok(())
}
