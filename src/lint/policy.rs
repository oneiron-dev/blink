//! Input files that can affect which crates and which Clippy rules are active.
//! Reading the manifests keeps --plan free of Cargo invocations or writes.
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

const FRESH: &str = "Use cargo clippy with a fresh target";
const BROAD: &str = "local package graph is too broad. Use cargo clippy";
const GLOB: &str = "unsupported workspace member glob. Use cargo clippy";
const POINTER: &str =
    "expected package.workspace to name a direct workspace root. Use cargo clippy";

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
        Err(e) => Err(unreadable(path, &e)),
    }
}

fn unreadable(path: &Path, error: &std::io::Error) -> String {
    format!("could not inspect {} ({error})", path.display())
}

fn absent(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

// Only a definite absence proves that a path is not part of the workspace.
// An unreadable or looping entry could hide a member from the inventory.
fn inspect(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if absent(&e) => Ok(None),
        Err(e) => Err(unreadable(path, &e)),
    }
}

fn is_directory(path: &Path) -> Result<bool, String> {
    Ok(inspect(path)?.is_some_and(|info| info.is_dir()))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Absent,
    Directory,
    Other,
}

// Cargo follows links. A dangling link exists without being a directory.
fn kind(path: &Path) -> Result<Kind, String> {
    match inspect(path)? {
        Some(info) if info.is_dir() => Ok(Kind::Directory),
        Some(_) => Ok(Kind::Other),
        None => match fs::symlink_metadata(path) {
            Ok(_) => Ok(Kind::Other),
            Err(e) if absent(&e) => Ok(Kind::Absent),
            Err(e) => Err(unreadable(path, &e)),
        },
    }
}

fn has_manifest(dir: &Path) -> Result<bool, String> {
    let path = dir.join("Cargo.toml");
    match inspect(&path)? {
        Some(info) if info.is_file() => return Ok(true),
        Some(_) => {}
        // A dangling link is not the same as a directory without a package.
        None => match fs::symlink_metadata(&path) {
            Ok(_) => {}
            Err(e) if absent(&e) => return Ok(false),
            Err(e) => return Err(unreadable(&path, &e)),
        },
    }
    Err(format!("uncertain manifest {}. {FRESH}", path.display()))
}

fn resolve(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize().map_err(|e| unreadable(path, &e))
}

// Answers of one planning pass. Members share most of their ancestors, and a
// failure ends the pass, so only successes are kept. The keys are the exact
// bytes: paths that differ in a trailing separator compare equal as `Path`,
// but the file system can answer differently for them.
#[derive(Default)]
struct Probes {
    kinds: HashMap<OsString, Kind>,
    manifests: HashMap<OsString, bool>,
    resolved: HashMap<OsString, PathBuf>,
}

fn once<T: Clone>(
    known: &mut HashMap<OsString, T>,
    path: &Path,
    ask: fn(&Path) -> Result<T, String>,
) -> Result<T, String> {
    if let Some(answer) = known.get(path.as_os_str()) {
        return Ok(answer.clone());
    }
    let answer = ask(path)?;
    known.insert(path.as_os_str().to_owned(), answer.clone());
    Ok(answer)
}

impl Probes {
    fn kind(&mut self, path: &Path) -> Result<Kind, String> {
        once(&mut self.kinds, path, kind)
    }

    fn has_manifest(&mut self, dir: &Path) -> Result<bool, String> {
        once(&mut self.manifests, dir, has_manifest)
    }

    fn resolve(&mut self, path: &Path) -> Result<PathBuf, String> {
        once(&mut self.resolved, path, resolve)
    }

    // Whether Cargo can load a package from this directory. Cargo stops when
    // it cannot, before it records results. Only a plain absence is passed
    // over, and the package changes the key once it appears. A link without a
    // target, a file or a directory without a manifest is never taken for an
    // absence.
    fn present(&mut self, dir: &Path) -> Result<bool, String> {
        match self.kind(dir)? {
            Kind::Absent => Ok(false),
            Kind::Directory if self.has_manifest(dir)? => Ok(true),
            Kind::Directory => Err(format!(
                "missing manifest {}. {FRESH}",
                dir.join("Cargo.toml").display()
            )),
            Kind::Other => Err(format!("uncertain member {}. {FRESH}", dir.display())),
        }
    }
}

// The set always holds every ancestor of its entries. The first known one
// means that the rest is known as well.
fn add_ancestors(parents: &mut BTreeSet<PathBuf>, path: &Path) {
    for dir in path.ancestors() {
        if parents.contains(dir) {
            break;
        }
        parents.insert(dir.to_owned());
    }
}

fn malformed(path: &Path) -> String {
    format!("could not parse {}. {FRESH}", path.display())
}

fn spend(budget: &mut usize) -> Result<(), String> {
    *budget = budget.checked_sub(1).ok_or(BROAD)?;
    Ok(())
}

// Clippy's Cargo lints read package metadata that rustc does not track. Cargo
// also discovers a README by presence alone. Hash complete manifests instead
// of guessing the relevant fields, including inherited and disabled ones.
// README contents are not part of the metadata, only which candidates exist.
fn metadata_key(rows: &mut [(&Path, &[u8])]) -> Result<[u8; 32], String> {
    rows.sort_unstable_by(|a, b| {
        a.0.as_os_str()
            .as_encoded_bytes()
            .cmp(b.0.as_os_str().as_encoded_bytes())
    });
    let mut hash = Sha256::new();
    input(&mut hash, b"blink-cargo-metadata-v1");
    input(&mut hash, &(rows.len() as u64).to_le_bytes());
    for (dir, manifest) in rows {
        input(&mut hash, dir.as_os_str().as_encoded_bytes());
        input(&mut hash, manifest);
        for name in ["README.md", "README.txt", "README"] {
            // Cargo follows links here, so a link's target could change the
            // result without changing this directory. Refuse to guess.
            let state = match fs::symlink_metadata(dir.join(name)) {
                Ok(info) if info.is_file() => 1_u8,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0_u8,
                _ => return Err("uncertain README; use a fresh Cargo target".into()),
            };
            input(&mut hash, name.as_bytes());
            input(&mut hash, &[state]);
        }
    }
    Ok(hash.finalize().into())
}

// Cargo resolves relative dependency and manifest paths lexically before
// following symlinks. A cancelled component need not exist on disk.
fn logical(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            result.pop();
        } else {
            result.push(part.as_os_str());
        }
    }
    result
}

fn wild(part: &str) -> bool {
    part.contains(['*', '?'])
}

// One path component of Cargo's glob syntax, limited to `*` and `?`.
fn matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    let mut retry = None;
    while n < name.len() {
        match pattern.get(p) {
            Some('*') => {
                retry = Some((p, n));
                p += 1;
            }
            Some(&c) if c == '?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => {
                let Some((star, at)) = retry else {
                    return false;
                };
                retry = Some((star, at + 1));
                p = star + 1;
                n = at + 1;
            }
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

// Cargo expands each member with the glob crate and keeps its order. The
// walk below repeats that crate's traversal for the forms it can reproduce
// exactly. Paths stay unnormalized, because the crate resolves `..` on disk.
struct Expansion<'a> {
    parts: Vec<&'a str>,
    root: &'a Path,
    // A pattern with a trailing separator only matches directories.
    strict: bool,
    budget: &'a mut usize,
    probes: &'a mut Probes,
    dirs: Vec<PathBuf>,
    other: bool,
}

impl Expansion<'_> {
    fn emit(&mut self, path: PathBuf, directory: bool) {
        if directory {
            self.dirs.push(path);
        } else {
            self.other |= !self.strict;
        }
    }

    fn children(&mut self, dir: &Path) -> Result<Vec<OsString>, String> {
        spend(self.budget)?;
        let mut names = Vec::new();
        for item in fs::read_dir(dir).map_err(|e| unreadable(dir, &e))? {
            names.push(item.map_err(|e| unreadable(dir, &e))?.file_name());
        }
        names.sort_unstable();
        Ok(names)
    }

    // `path` matched the component at `idx`.
    fn accept(&mut self, path: PathBuf, directory: bool, idx: usize) -> Result<(), String> {
        if idx + 1 == self.parts.len() {
            self.emit(path, directory);
            return Ok(());
        }
        self.below(&path, directory, idx + 1)
    }

    fn below(&mut self, path: &Path, directory: bool, idx: usize) -> Result<(), String> {
        let part = self.parts[idx];
        if part == ".." {
            if directory {
                let next = path.join(part);
                let directory = is_directory(&next)?;
                self.accept(next, directory, idx)?;
            }
            return Ok(());
        }
        if !wild(part) {
            let next = path.join(part);
            let found = self.probes.kind(&next)?;
            if found != Kind::Absent {
                self.accept(next, found == Kind::Directory, idx)?;
            }
            return Ok(());
        }
        if !directory {
            return Ok(());
        }
        if part == "**" {
            let boundary = resolve(self.root)?;
            return self.descend(path, idx, &boundary, &mut Vec::new());
        }
        for name in self.children(path)? {
            if name.to_str().is_some_and(|text| matches(part, text)) {
                let next = path.join(&name);
                let directory = is_directory(&next)?;
                self.accept(next, directory, idx)?;
            }
        }
        Ok(())
    }

    // Offer every directory below `path` to the component after `**`. Each
    // distinct route is kept. A link back into its own ancestors is refused.
    fn descend(
        &mut self,
        path: &Path,
        idx: usize,
        boundary: &Path,
        chain: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        let real = resolve(path)?;
        if !real.starts_with(boundary) {
            return Err("recursive member glob leaves the workspace. Use cargo clippy".into());
        }
        // The glob crate follows such a link until the path fails to resolve.
        if chain.contains(&real) {
            return Err("recursive symlink cycle in workspace members. Use cargo clippy".into());
        }
        chain.push(real);
        let mut last = idx;
        while self.parts.get(last + 1) == Some(&"**") {
            last += 1;
        }
        for name in self.children(path)? {
            let next = path.join(&name);
            let directory = is_directory(&next)?;
            if last + 1 == self.parts.len() {
                if directory {
                    self.emit(next.clone(), true);
                }
            } else if name
                .to_str()
                .is_some_and(|text| matches(self.parts[last + 1], text))
            {
                self.accept(next.clone(), directory, last + 1)?;
            }
            if directory {
                self.descend(&next, idx, boundary, chain)?;
            }
        }
        chain.pop();
        Ok(())
    }
}

// The directories that one `members` entry names, in Cargo's order, and
// whether Cargo fell back to the literal path because nothing matched. A
// match that is not a directory prevents the fallback, so it is reported.
fn expand(
    root: &Path,
    spec: &str,
    budget: &mut usize,
    probes: &mut Probes,
) -> Result<(Vec<PathBuf>, [u8; 2]), String> {
    // The glob crate keeps a `.` component that Path::components drops.
    if spec.contains(['*', '?', '[']) && spec.split(std::path::is_separator).any(|part| part == ".")
    {
        return Err(GLOB.into());
    }
    let full = root.join(spec);
    let mut start = PathBuf::new();
    let mut parts = Vec::new();
    for part in full.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => start.push(part),
            Component::CurDir => {}
            _ => parts.push(part.as_os_str().to_str().ok_or(GLOB)?),
        }
    }
    // Character classes and patterns that can match `.` or `..` are left to
    // Cargo. A recursive wildcard has to be a whole component.
    let unsupported = |part: &&str| {
        part.contains('[')
            || wild(part) && (part.starts_with('.') || part.contains("**") && *part != "**")
    };
    if parts.iter().any(unsupported) {
        return Err(GLOB.into());
    }
    let mut walk = Expansion {
        parts,
        root,
        strict: spec.ends_with(std::path::is_separator),
        budget,
        probes,
        dirs: Vec::new(),
        other: false,
    };
    if walk.parts.is_empty() {
        walk.emit(start, true);
    } else {
        walk.below(&start, true, 0)?;
    }
    let fallback = walk.dirs.is_empty() && !walk.other;
    let other = walk.other;
    let dirs = if fallback { vec![full] } else { walk.dirs };
    Ok((dirs, [other as u8, fallback as u8]))
}

// Cargo 1.96.1, WorkspaceRootConfig::is_excluded. The listed strings are
// compared as written. An explicitly listed member is never excluded.
fn is_excluded(manifest: &Path, members: &[PathBuf], exclude: &[PathBuf]) -> bool {
    let matches = |paths: &[PathBuf]| paths.iter().any(|path| manifest.starts_with(path));
    matches(exclude) && !matches(members)
}

fn prefixes(root: &Path, specs: &[String]) -> Vec<PathBuf> {
    specs.iter().map(|spec| root.join(spec)).collect()
}

fn package(table: &toml::Table) -> Option<&toml::Value> {
    table.get("package").or_else(|| table.get("project"))
}

fn package_workspace(table: &toml::Table) -> Option<&toml::Value> {
    package(table).and_then(|p| p.get("workspace"))
}

fn specs(table: &toml::Table, key: &str) -> Vec<String> {
    table
        .get("workspace")
        .and_then(|w| w.get(key))
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .map(str::to_owned)
        .collect()
}

// Cargo's get_ws_root. A workspace table claims the package that started the
// search unless it excludes it. Any other package can name a root elsewhere,
// which Cargo normalizes lexically before it follows any link.
fn claim(dir: &Path, table: &toml::Table, from: &Path) -> Result<Option<PathBuf>, String> {
    if table.contains_key("workspace") {
        let under = |key| prefixes(dir, &specs(table, key));
        let excluded = is_excluded(from, &under("members"), &under("exclude"));
        return Ok((!excluded).then(|| dir.to_owned()));
    }
    let Some(link) = package_workspace(table) else {
        return Ok(None);
    };
    Ok(Some(logical(&dir.join(link.as_str().ok_or(POINTER)?))))
}

type Shared<'a> = Option<(&'a Path, &'a toml::Table)>;

// Local packages that one manifest depends on. An inherited entry is declared
// by the workspace root and is relative to that root. Cargo only resolves the
// development dependencies of workspace members.
fn dependencies(
    dir: &Path,
    table: &toml::Table,
    shared: Shared<'_>,
    dev: bool,
    out: &mut Vec<PathBuf>,
) {
    // Older editions can still use underscores. Tracking both spellings
    // conservatively includes any shadowed entry in the policy inventory.
    for key in [
        "dependencies",
        "build-dependencies",
        "dev-dependencies",
        "build_dependencies",
        "dev_dependencies",
    ] {
        if !dev && key.starts_with("dev") {
            continue;
        }
        let deps = table.get(key).and_then(toml::Value::as_table);
        for (name, spec) in deps.into_iter().flatten() {
            if let Some(raw) = spec.get("path").and_then(toml::Value::as_str) {
                out.push(dir.join(raw));
            }
            if spec.get("workspace").and_then(toml::Value::as_bool) != Some(true) {
                continue;
            }
            let inherited = |(base, all): (&Path, &toml::Table)| {
                Some(base.join(all.get(name)?.get("path")?.as_str()?))
            };
            out.extend(shared.and_then(inherited));
        }
    }
    if let Some(opts) = table.get("target").and_then(toml::Value::as_table) {
        for plat in opts.values().filter_map(toml::Value::as_table) {
            dependencies(dir, plat, shared, dev, out);
        }
    }
}

fn shared_dependencies(table: &toml::Table) -> Option<&toml::Table> {
    table.get("workspace")?.get("dependencies")?.as_table()
}

// Local sources that replace packages anywhere in the resolution.
fn replacements(dir: &Path, table: &toml::Table, out: &mut Vec<PathBuf>) {
    let patches = table.get("patch").and_then(toml::Value::as_table);
    let groups = patches
        .into_iter()
        .flat_map(|sources| sources.values())
        .chain(table.get("replace"));
    for group in groups.filter_map(toml::Value::as_table) {
        for spec in group.values() {
            if let Some(raw) = spec.get("path").and_then(toml::Value::as_str) {
                out.push(dir.join(raw));
            }
        }
    }
}

// Whether any field or dependency is taken from a workspace root.
fn inherits(table: &toml::Table) -> bool {
    table.iter().any(|(key, item)| match item {
        toml::Value::Boolean(true) => key == "workspace",
        toml::Value::Table(inner) => inherits(inner),
        toml::Value::Array(items) => items.iter().filter_map(toml::Value::as_table).any(inherits),
        _ => false,
    })
}

struct Manifest {
    raw: Vec<u8>,
    table: toml::Table,
}

// One workspace as a single Cargo process loads it.
struct Root {
    dir: PathBuf,
    // A package without a workspace is the only member that Cargo loads.
    alone: bool,
    // The listed strings, joined once to the directory above.
    members: Vec<PathBuf>,
    exclude: Vec<PathBuf>,
    accepted: BTreeSet<PathBuf>,
    asked: BTreeSet<PathBuf>,
    order: Sha256,
}

// The local packages behind one invocation. Cargo decides membership from
// lexical paths. Clippy's own Cargo then starts again in the resolved
// directory of a member, where a link can lead to another workspace.
#[derive(Default)]
struct Graph<'a> {
    home: Option<&'a Path>,
    budget: usize,
    probes: Probes,
    manifests: BTreeMap<PathBuf, Rc<Manifest>>,
    roots: Vec<Root>,
    starts: Vec<PathBuf>,
    entered: BTreeSet<PathBuf>,
    work: Vec<(usize, PathBuf, bool)>,
    members: BTreeSet<PathBuf>,
    rows: BTreeMap<PathBuf, Rc<Manifest>>,
    outside: Vec<PathBuf>,
    reached: BTreeSet<PathBuf>,
    external: BTreeMap<PathBuf, Rc<Manifest>>,
}

impl Graph<'_> {
    // Cargo fails on a manifest that it cannot parse, so nothing is loaded
    // unless Cargo would load it as well.
    fn load(&mut self, path: &Path) -> Result<Rc<Manifest>, String> {
        if let Some(known) = self.manifests.get(path) {
            return Ok(known.clone());
        }
        let raw = fs::read(path).map_err(|e| unreadable(path, &e))?;
        let table = std::str::from_utf8(&raw)
            .ok()
            .and_then(|text| text.parse().ok())
            .ok_or_else(|| malformed(path))?;
        let manifest = Rc::new(Manifest { raw, table });
        self.manifests.insert(path.to_owned(), manifest.clone());
        Ok(manifest)
    }

    // Cargo's find_root. The search starts above the package directory and
    // never continues past Cargo's home or into a packaging directory.
    fn find_root(&mut self, path: &Path) -> Result<Option<PathBuf>, String> {
        let dir = path.parent().ok_or("expected a manifest file")?;
        let own = self.load(path)?;
        if let Some(root) = claim(dir, &own.table, path)? {
            return Ok(Some(root));
        }
        let mut last = None;
        for dir in path.ancestors().skip(2) {
            if dir.ends_with("target/package") || last.is_some() && last == self.home {
                break;
            }
            last = Some(dir);
            if !self.probes.has_manifest(dir)? {
                continue;
            }
            let found = self.load(&dir.join("Cargo.toml"))?;
            if let Some(root) = claim(dir, &found.table, path)? {
                return Ok(Some(root));
            }
        }
        Ok(None)
    }

    fn root(&mut self, dir: &Path, alone: bool) -> Result<usize, String> {
        let known = |root: &Root| root.dir == dir && root.alone == alone;
        if let Some(index) = self.roots.iter().position(known) {
            return Ok(index);
        }
        if !self.probes.has_manifest(dir)? {
            return Err(POINTER.into());
        }
        let found = self.load(&dir.join("Cargo.toml"))?;
        let table = &found.table;
        let index = self.roots.len();
        let mut root = Root {
            dir: dir.to_owned(),
            alone,
            members: Vec::new(),
            exclude: Vec::new(),
            accepted: BTreeSet::new(),
            asked: BTreeSet::new(),
            order: Sha256::new(),
        };
        let mut members = Vec::new();
        let mut defaults = None;
        if !alone {
            let valid = table.get("workspace").is_some_and(toml::Value::is_table);
            if !valid || package_workspace(table).is_some() {
                return Err(POINTER.into());
            }
            members = specs(table, "members");
            root.members = prefixes(dir, &members);
            root.exclude = prefixes(dir, &specs(table, "exclude"));
            let listed = table
                .get("workspace")
                .and_then(|w| w.get("default-members"));
            defaults = listed.map(|_| specs(table, "default-members"));
            // Cargo globs the joined path, so wildcard characters in the
            // root itself would match other directories.
            let plain = |text: &str| !text.contains(['*', '?', '[']);
            let globbed = !members.is_empty() || defaults.is_some();
            if globbed && !dir.to_str().is_some_and(plain) {
                return Err(GLOB.into());
            }
        }
        replacements(dir, table, &mut self.outside);
        for spec in &members {
            let (dirs, state) = expand(dir, spec, &mut self.budget, &mut self.probes)?;
            input(&mut root.order, spec.as_bytes());
            input(&mut root.order, &(dirs.len() as u64).to_le_bytes());
            for entry in dirs {
                input(&mut root.order, entry.as_os_str().as_encoded_bytes());
                self.work.push((index, logical(&entry), false));
            }
            input(&mut root.order, &state);
        }
        // Cargo expands default-members with the same globs. They select
        // the packages of an invocation without package selectors.
        if let Some(defaults) = defaults {
            input(&mut root.order, b"blink-default-members-v1");
            input(&mut root.order, &(defaults.len() as u64).to_le_bytes());
            for spec in &defaults {
                let (dirs, state) = expand(dir, spec, &mut self.budget, &mut self.probes)?;
                input(&mut root.order, spec.as_bytes());
                input(&mut root.order, &(dirs.len() as u64).to_le_bytes());
                for entry in dirs {
                    input(&mut root.order, entry.as_os_str().as_encoded_bytes());
                }
                input(&mut root.order, &state);
            }
        }
        self.work.push((index, dir.to_owned(), false));
        self.roots.push(root);
        Ok(index)
    }

    // A manifest where a Cargo process starts its workspace discovery.
    fn enter(&mut self, path: PathBuf) -> Result<(), String> {
        if !self.entered.insert(path.clone()) {
            return Ok(());
        }
        spend(&mut self.budget)?;
        let dir = path.parent().ok_or("expected a manifest file")?.to_owned();
        let index = match self.find_root(&path)? {
            Some(root) => self.root(&root, false)?,
            None => self.root(&dir, true)?,
        };
        // Cargo requires the starting package to be a member of this root.
        self.work.push((index, dir, false));
        Ok(())
    }

    // Cargo's find_path_deps for one candidate of one workspace.
    fn consider(&mut self, index: usize, dir: PathBuf, dependency: bool) -> Result<(), String> {
        let root = &mut self.roots[index];
        // One answer per candidate. A listed member is accepted without the
        // question that rejected it as a dependency, so it is asked again.
        if root.accepted.contains(&dir) || dependency && !root.asked.insert(dir.clone()) {
            return Ok(());
        }
        spend(&mut self.budget)?;
        let base = root.dir.clone();
        let path = dir.join("Cargo.toml");
        // A package without a workspace is Cargo's only member. Its path
        // dependencies are ordinary local packages of the resolution.
        if dependency && root.alone {
            self.outside.push(dir);
            return Ok(());
        }
        if dependency && !dir.starts_with(&base) {
            // Cargo loads an outside dependency to ask for its workspace. It
            // decides from the lexical path, whatever a link resolves to.
            if !self.probes.present(&dir)? {
                return Ok(());
            }
            if self.find_root(&path)?.as_deref() != Some(base.as_path()) {
                self.outside.push(dir);
                return Ok(());
            }
        }
        let root = &self.roots[index];
        if is_excluded(&path, &root.members, &root.exclude) {
            // Cargo never loads an excluded member. An excluded dependency
            // stays in the resolution as an ordinary local package.
            if dependency {
                self.outside.push(dir);
            }
            return Ok(());
        }
        if !self.probes.present(&dir)? {
            return Ok(());
        }
        let manifest = self.load(&path)?;
        let real = self.probes.resolve(&dir)?;
        self.roots[index].accepted.insert(dir.clone());
        if real != dir {
            self.members.insert(real.clone());
        }
        // Cargo's path_args: the compiler runs in the workspace root for a
        // member below it, and in the member's own directory otherwise.
        // Clippy's nested Cargo starts again from the resolved form of that.
        let (cwd, written) = if dir.starts_with(&base) {
            (self.probes.resolve(&base)?, &base)
        } else {
            (real.clone(), &dir)
        };
        if cwd != *written {
            self.starts.push(cwd.join("Cargo.toml"));
        }
        self.members.insert(dir.clone());
        self.rows.entry(real).or_insert_with(|| manifest.clone());
        let owner = self.manifests.get(&base.join("Cargo.toml")).cloned();
        let shared = owner
            .as_ref()
            .and_then(|root| Some((base.as_path(), shared_dependencies(&root.table)?)));
        let mut next = Vec::new();
        dependencies(&dir, &manifest.table, shared, true, &mut next);
        for dep in next {
            self.work.push((index, logical(&dep), true));
        }
        Ok(())
    }

    // A local package that is resolved without being a workspace member.
    // Only its manifest matters, and whatever that depends on in turn.
    fn reach(&mut self, dir: PathBuf) -> Result<(), String> {
        if self.members.contains(&dir) || !self.reached.insert(dir.clone()) {
            return Ok(());
        }
        spend(&mut self.budget)?;
        if !self.probes.present(&dir)? {
            return Ok(());
        }
        let path = dir.join("Cargo.toml");
        let manifest = self.load(&path)?;
        // Cargo only looks for the workspace of such a package when the
        // package inherits from it.
        let mut owner = None;
        if inherits(&manifest.table) {
            if let Some(base) = self.find_root(&path)? {
                if self.probes.has_manifest(&base)? {
                    owner = Some((self.load(&base.join("Cargo.toml"))?, base));
                }
            }
        }
        let shared = owner
            .as_ref()
            .and_then(|(root, base)| Some((base.as_path(), shared_dependencies(&root.table)?)));
        let mut next = Vec::new();
        dependencies(&dir, &manifest.table, shared, false, &mut next);
        self.outside.extend(next.iter().map(|dep| logical(dep)));
        self.external.insert(resolve(&path)?, manifest);
        Ok(())
    }

    // Also returns the resolved directories found on the way.
    fn finish(mut self, hash: &mut Sha256) -> Result<(BTreeSet<PathBuf>, Probes), String> {
        loop {
            if let Some((index, dir, dependency)) = self.work.pop() {
                self.consider(index, dir, dependency)?;
            } else if let Some(path) = self.starts.pop() {
                self.enter(path)?;
            } else if let Some(dir) = self.outside.pop() {
                self.reach(logical(&dir))?;
            } else {
                break;
            }
        }
        input(hash, b"blink-manifests-v1");
        input(hash, &(self.manifests.len() as u64).to_le_bytes());
        for (path, manifest) in &self.manifests {
            input(hash, path.as_os_str().as_encoded_bytes());
            input(hash, &manifest.raw);
        }
        // Cargo reports members in the order of this expansion, and one lint
        // reads only the first package. The sorted rows below cannot show a
        // reordering, so each root keeps its own ordered record.
        self.roots
            .sort_by(|a, b| (&a.dir, a.alone).cmp(&(&b.dir, b.alone)));
        for root in self.roots {
            input(hash, b"blink-member-order-v1");
            input(hash, root.dir.as_os_str().as_encoded_bytes());
            input(hash, &[root.alone as u8]);
            input(hash, &root.order.finalize());
            // The lock file pins every package that the resolution can name.
            let lock = file(hash, &root.dir.join("Cargo.lock"))?;
            input(hash, &[lock.is_some() as u8]);
        }
        let mut rows = Vec::new();
        for (dir, manifest) in &self.rows {
            // A member-only MSRV change can enable Clippy lints, even
            // when its sources and workspace policy are unchanged.
            let lints = manifest.table.get("lints");
            let msrv = package(&manifest.table).and_then(|p| p.get("rust-version"));
            if lints.is_some() || msrv.is_some() {
                let data = serde_json::to_vec(&(lints, msrv)).map_err(|e| e.to_string())?;
                input(hash, dir.join("Cargo.toml").as_os_str().as_encoded_bytes());
                input(hash, &data);
            }
            rows.push((dir.as_path(), manifest.raw.as_slice()));
        }
        input(hash, &metadata_key(&mut rows)?);
        // Dependency kinds of local packages outside the workspace are part
        // of the resolution, but nothing else about them is linted.
        input(hash, b"blink-external-deps-v1");
        input(hash, &(self.external.len() as u64).to_le_bytes());
        for (path, manifest) in &self.external {
            input(hash, path.as_os_str().as_encoded_bytes());
            input(hash, &manifest.raw);
        }
        Ok((self.members, self.probes))
    }
}

fn policy_directory(
    hash: &mut Sha256,
    parents: &mut BTreeSet<PathBuf>,
    path: &Path,
) -> Result<(), String> {
    add_ancestors(parents, path);
    match path.canonicalize() {
        Ok(real) => {
            // Clippy can walk parents of the resolved directory. Include
            // the resolution itself to distinguish a newly valid path.
            input(hash, path.as_os_str().as_encoded_bytes());
            input(hash, real.as_os_str().as_encoded_bytes());
            add_ancestors(parents, &real);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(unreadable(path, &e)),
    }
    Ok(())
}

pub(super) fn record(
    hash: &mut Sha256,
    cwd: &Path,
    requested: Option<&Path>,
    resolved: Option<&Path>,
    configs: &[(PathBuf, toml::Value)],
    home: Option<&Path>,
) -> Result<(), String> {
    // Cargo's own tests use this to cut every upward search short.
    if env::var_os("__CARGO_TEST_ROOT").is_some() {
        return Err("unsupported __CARGO_TEST_ROOT. Use cargo clippy".into());
    }
    // Cargo normalizes the manifest path lexically. A link in it can lead to
    // a different workspace than the one beside the backing directory.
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
        add_ancestors(&mut parents, start);
    }
    let mut graph = Graph {
        home,
        budget: 16_384,
        ..Graph::default()
    };
    graph.starts.extend(invoked.map(Path::to_owned));
    let (members, mut probes) = graph.finish(hash)?;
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
        // Discovery has already resolved every member that it accepted.
        let real = match probes.resolved.remove(member.as_os_str()) {
            Some(real) => real,
            None => member.canonicalize().map_err(|e| e.to_string())?,
        };
        input(hash, member.as_os_str().as_encoded_bytes());
        input(hash, real.as_os_str().as_encoded_bytes());
        add_ancestors(&mut parents, &member);
        add_ancestors(&mut parents, &real);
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);
    impl Scratch {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("blink-policy-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path.canonicalize().unwrap())
        }
        fn dir(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            path
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn metadata_rows_are_ordered_and_length_delimited() {
        let tmp = Scratch::new("rows");
        let (a, b, ab) = (tmp.dir("a"), tmp.dir("b"), tmp.dir("ab"));
        fn row<'a>(dir: &'a Path, raw: &'a str) -> (&'a Path, &'a [u8]) {
            (dir, raw.as_bytes())
        }
        let key = |mut rows: Vec<(&Path, &[u8])>| metadata_key(&mut rows).unwrap();
        let pair = key(vec![row(&a, "x"), row(&b, "y")]);
        assert_eq!(pair, key(vec![row(&b, "y"), row(&a, "x")]));
        assert_ne!(pair, key(vec![row(&a, "y"), row(&b, "x")]));
        assert_ne!(key(vec![row(&a, "bc")]), key(vec![row(&ab, "c")]));
        assert_ne!(key(vec![]), key(vec![row(&a, "")]));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_readme_state_is_never_absence() {
        use std::os::unix::fs::PermissionsExt;
        let dir = env::temp_dir().join(format!("blink-readme-state-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o600)).unwrap();
        // A privileged test runner can still search this directory.
        let enforced = fs::symlink_metadata(dir.join("README.md"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied);
        let result = metadata_key(&mut [(dir.as_path(), b"".as_slice())]);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir(&dir).unwrap();
        assert_eq!(result.is_err(), enforced);
    }

    #[test]
    fn wildcard_components_match_whole_names() {
        for (pattern, name, expected) in [
            ("*", "", true),
            ("*", ".hidden", true),
            ("pack-*", "pack-", true),
            ("pack-*", "pack", false),
            ("a*b*c", "a-b-b-c", true),
            ("a*b*c", "a-c", false),
            ("lib?", "liba", true),
            ("lib?", "lib", false),
            ("lib?", "lib\u{e9}", true),
            ("?", "ab", false),
            ("exact", "exact", true),
            ("exact", "exacts", false),
        ] {
            assert_eq!(matches(pattern, name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn an_explicit_member_overrides_an_exclusion() {
        let list = |items: &[&str]| {
            let specs: Vec<_> = items.iter().map(|s| s.to_string()).collect();
            prefixes(Path::new("/ws"), &specs)
        };
        let excluded = |path: &str, members: &[&str], exclude: &[&str]| {
            is_excluded(Path::new(path), &list(members), &list(exclude))
        };
        let sample = "/ws/sample/Cargo.toml";
        assert!(excluded(sample, &[], &["sample"]));
        assert!(excluded(sample, &["other"], &["sample"]));
        assert!(!excluded(sample, &["sample"], &["sample"]));
        assert!(!excluded(sample, &[], &[]));
        // The strings are compared by component and exactly as written.
        assert!(!excluded("/ws/sample2/Cargo.toml", &[], &["sample"]));
        assert!(!excluded(sample, &[], &["other/../sample"]));
        assert!(excluded(
            "/ws/crates/a/Cargo.toml",
            &["crates/*"],
            &["crates/a"]
        ));
    }

    #[test]
    fn probes_keep_exact_spellings_and_never_keep_a_failure() {
        let tmp = Scratch::new("probes");
        let file = tmp.0.join("file");
        fs::write(&file, "").unwrap();
        let mut probes = Probes::default();
        // Equal as paths, but only one of them names an existing entry.
        let slashed = tmp.0.join("file/");
        assert_eq!(file, slashed);
        assert!(probes.kind(&file).unwrap() == Kind::Other);
        assert!(probes.kind(&slashed).unwrap() == kind(&slashed).unwrap());
        let dir = tmp.0.join("later");
        let missing = probes.resolve(&dir).unwrap_err();
        assert_eq!(missing, resolve(&dir).unwrap_err());
        fs::create_dir(&dir).unwrap();
        assert_eq!(probes.resolve(&dir).unwrap(), dir);
        let uncertain = probes.present(&file).unwrap_err();
        assert!(uncertain.starts_with("uncertain member"), "{uncertain}");
        let bare = probes.present(&dir).unwrap_err();
        assert!(bare.starts_with("missing manifest"), "{bare}");
    }

    #[test]
    fn known_ancestors_end_the_walk_without_losing_one() {
        let mut parents = BTreeSet::new();
        let mut expected = BTreeSet::new();
        for path in ["/a/b/c", "/a/b/d/e", "/a", "/x/../a/b", "/a/b/c/f"] {
            add_ancestors(&mut parents, Path::new(path));
            expected.extend(Path::new(path).ancestors().map(Path::to_owned));
        }
        assert_eq!(parents, expected);
    }

    #[cfg(unix)]
    #[test]
    fn expansion_keeps_order_routes_and_the_literal_fallback() {
        use std::os::unix::fs::symlink;
        let tmp = Scratch::new("expand");
        let root = &tmp.0;
        for dir in ["b", "a", ".hidden", "store/leaf/deep", "nested/leaf"] {
            tmp.dir(dir);
        }
        fs::write(root.join("c"), "").unwrap();
        symlink("store", root.join("two")).unwrap();
        symlink("store", root.join("one")).unwrap();
        let attempt =
            |spec: &str, mut budget: usize| expand(root, spec, &mut budget, &mut Probes::default());
        let run = |spec: &str| attempt(spec, 1_000).unwrap();
        let paths = |names: &[&str]| names.iter().map(|n| root.join(n)).collect::<Vec<_>>();
        // A file prevents the fallback without becoming a member.
        assert_eq!(
            run("*"),
            (
                paths(&[".hidden", "a", "b", "nested", "one", "store", "two"]),
                [1, 0]
            )
        );
        assert_eq!(run("c"), (vec![], [1, 0]));
        assert_eq!(run("c/"), (paths(&["c/"]), [0, 1]));
        assert_eq!(run("a"), (paths(&["a"]), [0, 0]));
        // Every link is its own route to the same directory.
        assert_eq!(
            run("*/leaf"),
            (
                paths(&["nested/leaf", "one/leaf", "store/leaf", "two/leaf"]),
                [0, 0]
            )
        );
        assert_eq!(
            run("**/leaf"),
            (
                paths(&["nested/leaf", "one/leaf", "store/leaf", "two/leaf"]),
                [0, 0]
            )
        );
        assert_eq!(
            run("store/**"),
            (paths(&["store/leaf", "store/leaf/deep"]), [0, 0])
        );
        // Nothing matches, so Cargo uses the path as written.
        assert_eq!(run("missing*/../a"), (paths(&["missing*/../a"]), [0, 1]));
        assert_eq!(run("a*/../b"), (paths(&["a/../b"]), [0, 0]));
        for spec in [
            ".*/a", "lib[ab]", "a**", "**b/a", "***", "./*", "a/./*", "*/./leaf",
        ] {
            assert_eq!(attempt(spec, 1_000), Err(GLOB.into()), "{spec}");
        }
        // A literal path can still name the current directory.
        assert_eq!(run("./a"), (paths(&["a"]), [0, 0]));
        assert_eq!(attempt("**", 3), Err(BROAD.into()));
        // The glob crate would follow a link to an ancestor without end.
        symlink("..", root.join("nested/back")).unwrap();
        assert_eq!(run("*/leaf").0.len(), 4);
        let cycle = "recursive symlink cycle in workspace members. Use cargo clippy";
        assert_eq!(attempt("**/leaf", 1_000), Err(cycle.into()));
    }
}
