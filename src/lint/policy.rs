//! Input files that can affect which crates and which Clippy rules are active.
//! Reading the manifests keeps --plan free of Cargo invocations or writes.
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn input(hash: &mut Sha256, data: &[u8]) {
    hash.update((data.len() as u64).to_le_bytes());
    hash.update(data);
}

fn file(hash: &mut Sha256, path: &Path) -> Result<Option<Vec<u8>>, String> {
    match fs::read(path) {
        Ok(raw) => {
            input(hash, path.as_os_str().as_encoded_bytes());
            input(hash, &raw);
            Ok(Some(raw))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not inspect {} ({e})", path.display())),
    }
}

// Use a superset of Cargo's possible matches. The two common cases (a
// leading or trailing star) are exact. Unusual classes or several wildcards
// may include an extra manifest, which can only cause an extra invalidation.
fn possible(pattern: &str, name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return true;
    };
    let prefix = pattern.split(['*', '?', '[']).next().unwrap_or_default();
    let suffix = pattern.rsplit(['*', '?']).next().unwrap_or_default();
    name.starts_with(prefix) && (pattern.contains('[') || name.ends_with(suffix))
}

// Cargo resolves relative dependency and manifest paths lexically before
// following symlinks. A cancelled component need not exist on disk.
fn logical(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        if part == std::path::Component::ParentDir {
            result.pop();
        } else {
            result.push(part.as_os_str());
        }
    }
    result
}

fn expand(root: &Path, spec: &str, members: &mut BTreeSet<PathBuf>) -> Result<(), String> {
    let mut dirs = vec![root.to_owned()];
    for part in Path::new(spec).components() {
        let pattern = part.as_os_str().to_string_lossy();
        if !pattern.contains(['*', '?', '[']) {
            for dir in &mut dirs {
                if part == std::path::Component::ParentDir {
                    dir.pop();
                } else {
                    dir.push(part.as_os_str());
                }
            }
            continue;
        }
        let deep = pattern == "**";
        let boundary = deep
            .then(|| root.canonicalize())
            .transpose()
            .map_err(|e| e.to_string())?;
        let mut pending: BTreeSet<_> = dirs.drain(..).collect();
        let mut visited = BTreeSet::new();
        if deep {
            // A recursive component can also match zero directories.
            dirs.extend(pending.iter().cloned());
        }
        while let Some(dir) = pending.pop_first() {
            if !dir.is_dir() {
                continue;
            }
            let real = dir.canonicalize().map_err(|e| e.to_string())?;
            if boundary
                .as_ref()
                .is_some_and(|root| !real.starts_with(root))
            {
                return Err("recursive member glob leaves the workspace. Use cargo clippy".into());
            }
            if !visited.insert(real) {
                continue;
            }
            if deep && visited.len() > 16_384 {
                return Err("recursive member glob is too broad. Use cargo clippy".into());
            }
            for item in fs::read_dir(dir).map_err(|e| e.to_string())? {
                let item = item.map_err(|e| e.to_string())?;
                let name = item.file_name();
                if !possible(&pattern, &name) {
                    continue;
                }
                // A directory called target can contain matching workspace
                // crates. The recursive budget above limits broad globs.
                let path = item.path();
                if path.is_dir() {
                    if deep {
                        pending.insert(path.clone());
                    }
                    dirs.push(path);
                }
            }
        }
    }
    members.extend(
        dirs.into_iter()
            .filter(|dir| dir.join("Cargo.toml").is_file()),
    );
    Ok(())
}

fn manifest(bytes: &[u8]) -> Option<toml::Table> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

fn workspace(
    root: &Path,
    table: &toml::Table,
    members: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let Some(paths) = table
        .get("workspace")
        .and_then(|w| w.get("members"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(());
    };
    for spec in paths.iter().filter_map(toml::Value::as_str) {
        expand(root, spec, members)?;
    }
    Ok(())
}

fn dependencies(dir: &Path, table: &toml::Table, queue: &mut Vec<PathBuf>) {
    // Older editions can still use underscores. Tracking both spellings
    // conservatively includes any shadowed entry in the policy inventory.
    for key in [
        "dependencies",
        "build-dependencies",
        "dev-dependencies",
        "build_dependencies",
        "dev_dependencies",
    ] {
        if let Some(deps) = table.get(key).and_then(toml::Value::as_table) {
            for spec in deps.values() {
                if let Some(raw) = spec.get("path").and_then(toml::Value::as_str) {
                    queue.push(dir.join(raw));
                }
            }
        }
    }
    if let Some(opts) = table.get("workspace").and_then(toml::Value::as_table) {
        dependencies(dir, opts, queue);
    }
    if let Some(opts) = table.get("target").and_then(toml::Value::as_table) {
        for plat in opts.values().filter_map(toml::Value::as_table) {
            dependencies(dir, plat, queue);
        }
    }
}

fn package(table: &toml::Table) -> Option<&toml::Value> {
    table.get("package").or_else(|| table.get("project"))
}

fn package_workspace(table: &toml::Table) -> Option<&toml::Value> {
    package(table).and_then(|p| p.get("workspace"))
}

// A path dependency can become a member even when omitted from members.
fn implicit(
    hash: &mut Sha256,
    roots: &[PathBuf],
    members: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let mut queue: Vec<_> = members
        .iter()
        .cloned()
        .chain(roots.iter().cloned())
        .collect();
    let mut scanned = BTreeSet::new();
    let mut seen = BTreeSet::new();
    while let Some(path) = queue.pop() {
        let next = logical(&path);
        if !seen.insert(next.clone()) {
            continue;
        }
        if seen.len() > 16_384 {
            return Err("local dependency graph is too broad. Use cargo clippy".into());
        }
        let Ok(dir) = next.canonicalize() else {
            continue;
        };
        let path = dir.join("Cargo.toml");
        if !path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&path)
            .map_err(|e| format!("could not inspect {} ({e})", path.display()))?;
        if let Ok(table) = raw.parse::<toml::Table>() {
            // An implicit member can be a symlink inside the workspace
            // with a backing directory outside it. Resolve dependencies
            // from both directory names but fingerprint each file once.
            if !members.contains(&next)
                && !roots
                    .iter()
                    .any(|root| next.starts_with(root) || dir.starts_with(root))
                && !package_workspace(&table)
                    .and_then(toml::Value::as_str)
                    .is_some_and(|hint| {
                        [next.join(hint), dir.join(hint)].iter().any(|link| {
                            roots.contains(&logical(link))
                                || link.canonicalize().is_ok_and(|p| roots.contains(&p))
                        })
                    })
            {
                continue;
            }
            if next != dir {
                dependencies(&next, &table, &mut queue);
                members.insert(next);
            }
            if !scanned.insert(dir.clone()) {
                continue;
            }
            members.insert(dir.clone());
            // A member-only MSRV change can enable Clippy lints, even
            // when its sources and workspace policy are unchanged.
            let lints = table.get("lints");
            let msrv = package(&table).and_then(|p| p.get("rust-version"));
            if lints.is_some() || msrv.is_some() {
                let data = serde_json::to_vec(&(lints, msrv)).map_err(|e| e.to_string())?;
                input(hash, path.as_os_str().as_encoded_bytes());
                input(hash, &data);
            }
            dependencies(&dir, &table, &mut queue);
        }
    }
    Ok(())
}

fn policy_directory(
    hash: &mut Sha256,
    parents: &mut BTreeSet<PathBuf>,
    path: &Path,
) -> Result<(), String> {
    parents.extend(path.ancestors().map(Path::to_owned));
    match path.canonicalize() {
        Ok(real) => {
            // Clippy can walk parents of the resolved directory. Include
            // the resolution itself to distinguish a newly valid path.
            input(hash, path.as_os_str().as_encoded_bytes());
            input(hash, real.as_os_str().as_encoded_bytes());
            parents.extend(real.ancestors().map(Path::to_owned));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("could not inspect {} ({e})", path.display())),
    }
    Ok(())
}

pub(super) fn record(
    hash: &mut Sha256,
    cwd: &Path,
    requested: Option<&Path>,
    resolved: Option<&Path>,
    configs: &[(PathBuf, toml::Value)],
) -> Result<(), String> {
    // A Cargo.toml symlink can sit in a different workspace from its
    // backing file. Keep both routes and resolve declarations at the call.
    let request = requested.map(logical);
    let invoked = request.as_deref().or(resolved);
    let mut parents = BTreeSet::new();
    for start in [
        Some(cwd),
        invoked.and_then(Path::parent),
        resolved.and_then(Path::parent),
    ]
    .into_iter()
    .flatten()
    {
        parents.extend(start.ancestors().map(Path::to_owned));
    }
    let mut members = BTreeSet::new();
    let mut roots = Vec::new();
    let mut declared = None;
    let invalid = "expected package.workspace to name a direct workspace root. Use cargo clippy";
    for dir in &parents {
        let path = dir.join("Cargo.toml");
        if let Some(raw) = file(hash, &path)? {
            if let Some(table) = manifest(&raw) {
                workspace(dir, &table, &mut members)?;
                if let Some(link) =
                    package_workspace(&table).filter(|_| invoked == Some(path.as_path()))
                {
                    declared = Some(dir.join(link.as_str().ok_or(invalid)?));
                }
            }
            if dir.parent().is_some() {
                roots.push(dir.clone());
            }
        }
    }
    // A package can belong to a sibling workspace. Follow one explicit link
    // from the invocation only. A second hint (including a cycle) is invalid.
    if let Some(link) = declared {
        let dir = link.canonicalize().map_err(|_| invalid)?;
        let path = dir.join("Cargo.toml");
        if dir.parent().is_none() || !path.is_file() {
            return Err(invalid.into());
        }
        let raw = file(hash, &path)?.ok_or(invalid)?;
        let table = manifest(&raw).ok_or(invalid)?;
        if table
            .get("workspace")
            .and_then(toml::Value::as_table)
            .is_none()
            || package_workspace(&table).is_some()
        {
            return Err(invalid.into());
        }
        if !roots.contains(&dir) {
            workspace(&dir, &table, &mut members)?;
            roots.push(dir);
        }
    }
    implicit(hash, &roots, &mut members)?;
    let mut search = |hash: &mut Sha256, extra: &Path| -> Result<(), String> {
        if !extra.is_absolute() {
            for member in &members {
                policy_directory(hash, &mut parents, &member.join(extra))?;
            }
        }
        policy_directory(hash, &mut parents, &cwd.join(extra))
    };
    if let Some(path) = env::var_os("CLIPPY_CONF_DIR") {
        input(hash, path.as_encoded_bytes());
        search(hash, Path::new(&path))?;
    }
    // Cargo can set CLIPPY_CONF_DIR only in the compiler child. Track every
    // candidate and its declaration in load order. A shadowed file can cost
    // an extra miss. Changing force or relative must also select a new key.
    for (base, spec) in configs {
        let invalid = "unsupported Cargo [env] CLIPPY_CONF_DIR. Use cargo clippy";
        let value = spec
            .as_str()
            .or_else(|| spec.get("value").and_then(toml::Value::as_str))
            .ok_or(invalid)?;
        for key in ["force", "relative"] {
            if spec.get(key).is_some_and(|v| v.as_bool().is_none()) {
                return Err(invalid.into());
            }
        }
        input(hash, b"cargo-env-clippy-v1");
        input(hash, base.as_os_str().as_encoded_bytes());
        input(hash, &serde_json::to_vec(spec).map_err(|e| e.to_string())?);
        let relative = spec.get("relative").and_then(toml::Value::as_bool) == Some(true);
        // Cargo can merge table fields across levels. Include both possible
        // interpretations when another file could supply the relative flag.
        if relative || configs.len() > 1 {
            search(hash, &base.join(value))?;
        }
        if !relative || configs.len() > 1 {
            search(hash, Path::new(value))?;
        }
    }
    for member in members {
        let real = member.canonicalize().map_err(|e| e.to_string())?;
        input(hash, member.as_os_str().as_encoded_bytes());
        input(hash, real.as_os_str().as_encoded_bytes());
        parents.extend(member.ancestors().map(Path::to_owned));
        parents.extend(real.ancestors().map(Path::to_owned));
    }
    for dir in parents {
        for name in [".clippy.toml", "clippy.toml"] {
            file(hash, &dir.join(name))?;
        }
    }
    Ok(())
}

// Cargo can reuse a cached result without running a wrapper again. Its
// spelling is already in the policy key. Include the wrapper files too.
// Only inspect declared wrappers, never run them or probe Cargo here.
const WRAPPER_ERROR: &str =
    "cannot verify the compiler wrapper. Use cargo clippy with a fresh target";
const MAX_WRAPPER_BYTES: u64 = 64 * 1024 * 1024;
const MAX_WRAPPER_PROBES: usize = 256;

struct Wrappers<'a> {
    hash: &'a mut Sha256,
    remaining: u64,
    probes: usize,
    child_path: bool,
}

impl Wrappers<'_> {
    fn file(&mut self, path: &Path) -> Result<(), &'static str> {
        use std::io::Read;
        self.probes = self.probes.checked_sub(1).ok_or(WRAPPER_ERROR)?;
        let info = match fs::metadata(path) {
            Ok(info) => info,
            // Preserve command planning for missing executables. A wrapper
            // appearing at this location on a later visit changes the key.
            Err(error) => {
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) {
                    return Ok(());
                }
                return Err(WRAPPER_ERROR);
            }
        };
        if !info.is_file() || info.len() > self.remaining {
            return Err(WRAPPER_ERROR);
        }
        let real = path.canonicalize().map_err(|_| WRAPPER_ERROR)?;
        let mut file = fs::File::open(&real).map_err(|_| WRAPPER_ERROR)?;
        let mut stream = file.by_ref().take(info.len() + 1);
        let mut bytes = 0;
        let mut digest = Sha256::new();
        let mut buf = [0_u8; 32 * 1024];
        loop {
            let n = stream.read(&mut buf).map_err(|_| WRAPPER_ERROR)?;
            if n == 0 {
                break;
            }
            digest.update(&buf[..n]);
            bytes += n as u64;
        }
        let after = file.metadata().map_err(|_| WRAPPER_ERROR)?;
        if bytes != info.len()
            || after.len() != info.len()
            || after.modified().map_err(|_| WRAPPER_ERROR)?
                != info.modified().map_err(|_| WRAPPER_ERROR)?
            || path.canonicalize().map_err(|_| WRAPPER_ERROR)? != real
        {
            return Err(WRAPPER_ERROR);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let facts = |m: &fs::Metadata| (m.dev(), m.ino(), m.mode(), m.ctime(), m.ctime_nsec());
            if facts(&info) != facts(&after)
                || facts(&after) != facts(&fs::metadata(path).map_err(|_| WRAPPER_ERROR)?)
            {
                return Err(WRAPPER_ERROR);
            }
            input(self.hash, &info.mode().to_le_bytes());
        }
        self.remaining -= bytes;
        input(self.hash, path.as_os_str().as_encoded_bytes());
        input(self.hash, real.as_os_str().as_encoded_bytes());
        input(self.hash, &digest.finalize());
        Ok(())
    }

    fn add(&mut self, base: &Path, path: &Path) -> Result<(), &'static str> {
        if path.as_os_str().is_empty() {
            return Ok(());
        }
        input(self.hash, b"wrapper-files-v1");
        input(self.hash, path.as_os_str().as_encoded_bytes());
        if path.file_name() != Some(path.as_os_str()) {
            return self.file(&base.join(path));
        }
        // Record every matching file in lookup order, including shadowed
        // paths. Avoid guessing when a launcher's search path is ambiguous.
        if self.child_path {
            return Err(WRAPPER_ERROR);
        }
        let search = env::var_os("PATH").ok_or(WRAPPER_ERROR)?;
        for folder in env::split_paths(&search) {
            if !folder.is_absolute() {
                return Err(WRAPPER_ERROR);
            }
            self.file(&folder.join(path))?;
        }
        Ok(())
    }
}

pub(super) fn wrapper_files(
    hash: &mut Sha256,
    cwd: &Path,
    settings: &crate::settings::Settings,
) -> Result<(), String> {
    let mut files = Wrappers {
        hash,
        remaining: MAX_WRAPPER_BYTES,
        probes: MAX_WRAPPER_PROBES,
        child_path: settings.lint_child_path,
    };
    for key in crate::settings::WRAPPER_ENV {
        if let Some(value) = env::var_os(key) {
            files.add(cwd, Path::new(&value))?;
        }
    }
    for (base, name, spec) in &settings.lint_overrides {
        if !crate::settings::wrapper_key(name) {
            continue;
        }
        let raw = spec
            .as_str()
            .or_else(|| spec.get("value").and_then(toml::Value::as_str))
            .ok_or(WRAPPER_ERROR)?;
        let path = Path::new(raw);
        if spec.get("relative").and_then(toml::Value::as_bool) == Some(true) {
            files.add(base, &base.join(path))?;
        } else {
            files.add(base, path)?;
            if base != cwd && path.is_relative() && path.file_name() != Some(path.as_os_str()) {
                files.add(cwd, path)?;
            }
        }
    }
    Ok(())
}
