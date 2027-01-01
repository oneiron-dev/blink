//! Find the smallest set of Cargo packages owning a group of paths.
//! Ownership only selects check targets. Cargo still resolves and checks their dependencies.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

type Ids = BTreeSet<usize>;

#[derive(Debug, serde::Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
    src_path: PathBuf,
    test: bool,
}

#[derive(Debug)]
struct Member {
    path: PathBuf,
    name: String,
    deps: Vec<PathBuf>,
    dev: Vec<PathBuf>,
    requests: Vec<PathBuf>,
    targets: Vec<Target>,
}

impl Member {
    // --tests can skip a package with no testable targets. A testable sibling
    // can also leave a directly named binary or library unchecked.
    fn test_supplements(&self, path: &Path) -> (bool, bool) {
        let no_tests = !self.targets.iter().any(|t| t.test);
        let (mut lib, mut bins) = (false, false);
        for t in &self.targets {
            if t.test || (!no_tests && t.src_path != path) {
                continue;
            }
            for kind in &t.kind {
                match kind.as_str() {
                    "bin" => bins = true,
                    "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro" => lib = true,
                    _ => {}
                }
            }
        }
        (lib, bins)
    }

    fn target_hint(&self, path: &Path, tests: bool, all: bool) -> Option<String> {
        // A custom [[test]] can live under src/ and can opt out even of --all-targets.
        let target = self.targets.iter().find(|t| t.src_path == path);
        let kind = target.and_then(|t| t.kind.first()).map(String::as_str);
        if let Some(t) = target {
            if kind == Some("test") && !t.test {
                return Some(format!(
                    "test = false excludes this test even with --all-targets. Use cargo blink check -p {} --test {}.",
                    self.name, t.name
                ));
            }
            if tests && t.test {
                return None;
            }
        }
        if all {
            return None;
        }
        // A declared target can live outside its package directory.
        let relative = path.strip_prefix(&self.path).unwrap_or(path);
        if matches!(kind, Some("example" | "bench"))
            || relative.starts_with("examples")
            || relative.starts_with("benches")
        {
            return Some(
                "This check omits example and benchmark targets. Add --all-targets.".into(),
            );
        }
        if !tests
            && (kind == Some("test")
                || relative
                    .components()
                    .any(|part| part.as_os_str() == "tests")
                || relative
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs")))
        {
            return Some("This check omits test targets. Add --tests or --all-targets.".into());
        }
        None
    }
}

struct Workspace {
    root: PathBuf,
    packages: Vec<Member>,
    by_dir: BTreeMap<PathBuf, usize>,
    extra_targets: BTreeMap<PathBuf, Ids>,
    unifier: Option<String>,
}

fn normalized(path: &Path) -> Result<PathBuf, String> {
    // Deleted paths can still be in git diff. Resolve an existing ancestor,
    // preserving the rest of the path. Do not let ".." jump over a missing path.
    let mut parent = path;
    let mut missing = Vec::new();
    let mut root = loop {
        match parent.canonicalize() {
            Ok(p) => break p,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match parent.components().next_back() {
                    Some(Component::Normal(name)) => missing.push(name),
                    _ => return Err(format!("cannot resolve {}", path.display())),
                }
                parent = parent.parent().ok_or("no parent path")?;
            }
            Err(e) => return Err(format!("{} ({e})", path.display())),
        }
    };
    root.extend(missing.into_iter().rev());
    Ok(root)
}

fn read_git(root: &Path, args: &[&str]) -> Result<Vec<PathBuf>, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot read git changes ({e}). Pass file paths instead."))?;
    if !output.status.success() {
        return Err("cannot read Git changes. Supply one or more paths explicitly.".into());
    }
    output
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| {
            #[cfg(unix)]
            let name = {
                use std::os::unix::ffi::OsStrExt;
                OsStr::from_bytes(p)
            };
            #[cfg(not(unix))]
            let name = OsStr::new(std::str::from_utf8(p).map_err(|_| "invalid UTF-8 git path")?);
            Ok(root.join(name))
        })
        .collect()
}

impl Workspace {
    fn from_meta(meta: &Value) -> Result<Self, String> {
        let root = PathBuf::from(
            meta["workspace_root"]
                .as_str()
                .ok_or("missing workspace_root")?,
        );
        let ids: BTreeSet<_> = meta["workspace_members"]
            .as_array()
            .ok_or("missing workspace_members")?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let rows = meta["packages"].as_array().ok_or("missing packages")?;
        let mut packages = Vec::new();
        for p in rows {
            if !ids.contains(p["id"].as_str().ok_or("missing package id")?) {
                continue;
            }
            let manifest = Path::new(p["manifest_path"].as_str().ok_or("missing manifest")?);
            let (dev, deps): (Vec<_>, Vec<_>) = p["dependencies"]
                .as_array()
                .ok_or("missing dependencies")?
                .iter()
                .filter(|d| d["path"].is_string())
                .partition(|d| d["kind"] == "dev");
            let paths = |rows: Vec<&Value>| {
                rows.into_iter()
                    .filter_map(|d| d["path"].as_str().map(PathBuf::from))
                    .collect()
            };
            let requests = dev
                .iter()
                .chain(&deps)
                .filter(|d| d["features"].as_array().is_some_and(|f| !f.is_empty()))
                .filter_map(|d| d["path"].as_str().map(PathBuf::from))
                .collect();
            packages.push(Member {
                path: manifest
                    .parent()
                    .ok_or("missing package directory")?
                    .to_owned(),
                name: p["name"].as_str().ok_or("missing package name")?.into(),
                deps: paths(deps),
                dev: paths(dev),
                requests,
                targets: p["targets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(serde::Deserialize::deserialize)
                    .collect::<Result<_, _>>()
                    .map_err(|e| format!("invalid target metadata ({e})"))?,
            });
        }
        if packages.is_empty() || packages.len() != ids.len() {
            return Err("incomplete workspace metadata".into());
        }
        let unifier = meta["metadata"]["tests"]["unify_features_with"]
            .as_str()
            .map(str::to_owned);
        // Cargo may report declared roots with an uncollapsed "../" component.
        // Compare them with the same physical path used for the user input.
        // Ordinary in-package target roots need no extra filesystem access.
        for member in &mut packages {
            for target in &mut member.targets {
                if target
                    .src_path
                    .components()
                    .any(|c| c == Component::ParentDir)
                {
                    target.src_path = normalized(&target.src_path)?;
                }
            }
        }
        let by_dir = packages
            .iter()
            .enumerate()
            .map(|(i, m)| (m.path.clone(), i))
            .collect();
        let mut ws = Self {
            root,
            packages,
            by_dir,
            extra_targets: BTreeMap::new(),
            unifier,
        };
        // Index only exceptional targets. For example, a member may declare
        // [[bin]] path = "../shared/tool.rs" under a different member.
        for (i, member) in ws.packages.iter().enumerate() {
            for t in &member.targets {
                let owner = ws.owner(&t.src_path);
                if owner == Some(i) {
                    continue;
                }
                // Include directory inputs up to the containing package.
                // Unowned directories still fall back to the whole workspace.
                for path in t.src_path.ancestors() {
                    ws.extra_targets
                        .entry(path.to_path_buf())
                        .or_default()
                        .insert(i);
                    if owner.is_none_or(|j| ws.packages[j].path == path) {
                        break;
                    }
                }
            }
        }
        Ok(ws)
    }

    // A selected root brings in its dev dependencies. A library reached through
    // it contributes only normal and build edges. Another workspace member can
    // request features of a reachable library, and can in turn introduce new
    // members. Follow that closure without dropping any originally selected roots.
    fn align(&self, picked: Option<Ids>) -> Result<Option<Ids>, String> {
        let name = self.unifier.as_ref().ok_or(
            "--align-tests needs workspace.metadata.tests.unify_features_with. Try focus --tests",
        )?;
        let id = self
            .packages
            .iter()
            .position(|p| &p.name == name)
            .ok_or_else(|| format!("test feature unifier {name:?} is not a workspace member"))?;
        let Some(mut roots) = picked else {
            return Ok(None);
        };
        roots.insert(id);
        loop {
            let mut built = Ids::new();
            let mut todo: Vec<_> = roots.iter().copied().collect();
            while let Some(i) = todo.pop() {
                if !built.insert(i) {
                    continue;
                }
                let pkg = &self.packages[i];
                let edges = pkg
                    .deps
                    .iter()
                    .chain(pkg.dev.iter().filter(|_| roots.contains(&i)));
                todo.extend(edges.filter_map(|p| self.by_dir.get(p).copied()));
            }
            let before = roots.len();
            for (i, p) in self.packages.iter().enumerate() {
                if p.requests
                    .iter()
                    .any(|path| self.by_dir.get(path).is_some_and(|id| built.contains(id)))
                {
                    roots.insert(i);
                }
            }
            if before == roots.len() {
                return Ok((roots.len() < self.packages.len()).then_some(roots));
            }
        }
    }

    fn changes(&self, since: Option<&str>) -> Result<Vec<PathBuf>, String> {
        // Resolve a single commit so a path, range or flag can't change the
        // meaning of the diff. Do not resolve HEAD separately on the hot path.
        let base = if let Some(rev) = since {
            let out = Command::new("git")
                .current_dir(&self.root)
                .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
                .arg(format!("{rev}^{{commit}}"))
                .output()
                .map_err(|e| format!("cannot resolve the comparison commit ({e})"))?;
            let value = String::from_utf8_lossy(&out.stdout);
            let id = value.trim();
            if !out.status.success()
                || !matches!(id.len(), 40 | 64)
                || !id.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(format!(
                    "--since needs one local commit. Cannot resolve {rev:?}"
                ));
            }
            id.to_owned()
        } else {
            "HEAD".to_owned()
        };
        // With a nested workspace, git diff names files relative to the git root.
        // --relative and a "." pathspec confine both commands to the workspace.
        let mut files = read_git(
            &self.root,
            &[
                "diff",
                "--relative",
                "--no-ext-diff",
                "--no-renames",
                "--name-only",
                "-z",
                &base,
                "--",
                ".",
            ],
        )?;
        files.extend(read_git(
            &self.root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                ".",
            ],
        )?);
        files.sort_unstable();
        files.dedup();
        if files.is_empty() {
            return Err(format!(
                "no changed files since {}. Pass a file or package directory to focus.",
                since.unwrap_or("HEAD")
            ));
        }
        Ok(files)
    }

    fn owner(&self, path: &Path) -> Option<usize> {
        path.ancestors()
            .find_map(|dir| self.by_dir.get(dir).copied())
    }

    fn input_members(&self, path: &Path) -> impl Iterator<Item = usize> {
        self.owner(path)
            .into_iter()
            .chain(self.extra_targets.get(path).into_iter().flatten().copied())
    }

    // Check every input before select() can fall back to --workspace. A separate
    // workspace can sit beneath a member or beside it, outside this Cargo graph.
    fn inspect_inputs(&self, paths: &[PathBuf], args: &mut Vec<OsString>) -> Result<(), String> {
        let all = args.iter().any(|s| s == "--all-targets");
        let tests = all || args.iter().any(|s| s == "--tests");
        let mut visited = BTreeSet::new();
        let mut warnings = BTreeMap::new();
        let mut need_lib = false;
        let mut need_bins = false;
        for path in paths {
            let owner = self.owner(path).map(|i| &self.packages[i]);
            let boundary = owner.map_or(self.root.as_path(), |m| m.path.as_path());
            let ancestors = path.ancestors().skip(usize::from(!path.is_dir()));
            for dir in ancestors {
                if dir == boundary || !dir.starts_with(boundary) || !visited.insert(dir) {
                    break;
                }
                let manifest = dir.join("Cargo.toml");
                let raw = match std::fs::read_to_string(&manifest) {
                    Ok(raw) => raw,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(format!("cannot read {} ({e})", manifest.display())),
                };
                // An excluded in-tree path dependency can declare its own
                // [workspace] and still be checked through the selected member.
                let dependency = |p: &Member| p.deps.iter().chain(&p.dev).any(|d| d == dir);
                if owner.map_or_else(|| self.packages.iter().any(dependency), dependency) {
                    break;
                }
                let table = raw
                    .parse::<toml::Table>()
                    .map_err(|e| format!("cannot inspect {} ({e})", manifest.display()))?;
                if table.contains_key("workspace") {
                    return Err(format!(
                        "{} belongs to a separate Cargo workspace at {}. Check it from that workspace instead.",
                        path.display(),
                        manifest.display()
                    ));
                }
            }
            for i in self.input_members(path) {
                let m = &self.packages[i];
                if let Some(hint) = m.target_hint(path, tests, all) {
                    warnings.entry(hint).or_insert(path);
                }
                // Only consider actual inputs. A test feature unifier can
                // have test=false without needing its own target filter.
                if tests && !all {
                    let (lib, bins) = m.test_supplements(path);
                    need_lib |= lib;
                    need_bins |= bins;
                }
            }
        }
        if need_lib {
            args.push("--lib".into());
        }
        if need_bins {
            args.push("--bins".into());
        }
        for (hint, path) in warnings {
            eprintln!(
                "blink: warning: {} — {hint}",
                path.strip_prefix(&self.root).unwrap_or(path).display()
            );
        }
        Ok(())
    }

    fn select(&self, paths: &[PathBuf], reverse: bool, tests: bool) -> Option<Ids> {
        let mut chosen = Ids::new();
        for path in paths {
            let relative = path.strip_prefix(&self.root).ok()?;
            if relative.as_os_str().is_empty()
                || relative.starts_with(".cargo")
                || [
                    "Cargo.toml",
                    "Cargo.lock",
                    "rust-toolchain",
                    "rust-toolchain.toml",
                ]
                .iter()
                .any(|s| relative == Path::new(s))
            {
                return None;
            }
            let mut covered = false;
            for i in self.input_members(path) {
                chosen.insert(i);
                covered = true;
            }
            // Paths sort by component. Descendant packages form one range,
            // so file inputs need no full workspace scan.
            for (dir, &i) in self.by_dir.range(path.clone()..) {
                if !dir.starts_with(path) {
                    break;
                }
                chosen.insert(i);
                covered = true;
            }
            if !covered {
                return None;
            }
        }
        if reverse {
            let mut parents: BTreeMap<&Path, Vec<usize>> = BTreeMap::new();
            for (i, m) in self.packages.iter().enumerate() {
                for path in &m.deps {
                    parents.entry(path).or_default().push(i);
                }
            }
            let mut todo: Vec<_> = chosen.iter().copied().collect();
            while let Some(i) = todo.pop() {
                let m = &self.packages[i];
                if let Some(dependents) = parents.get(m.path.as_path()) {
                    for &j in dependents {
                        if chosen.insert(j) {
                            todo.push(j)
                        }
                    }
                }
            }
            if tests {
                // Only the tests of a direct dev consumer depend on this
                // edge. The library its downstream consumers use does not.
                let changed: BTreeSet<&Path> = chosen
                    .iter()
                    .map(|&i| self.packages[i].path.as_path())
                    .collect();
                for (i, m) in self.packages.iter().enumerate() {
                    if m.dev.iter().any(|p| changed.contains(p.as_path())) {
                        chosen.insert(i);
                    }
                }
            }
        }
        (!chosen.is_empty() && chosen.len() < self.packages.len()).then_some(chosen)
    }
}

pub fn check_args(cargo: &OsStr, tail: &[OsString], align: bool) -> Result<Vec<OsString>, String> {
    let mut reverse = false;
    let mut literal = false;
    let mut since = None;
    let mut paths = vec![];
    let mut args: Vec<OsString> = vec![];
    let here = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut meta = Command::new(cargo);
    meta.args(["metadata", "--format-version", "1", "--no-deps", "--locked"]);
    let mut offline = false;
    let mut locked = false;
    let mut options = tail.iter();
    while let Some(s) = options.next() {
        if !literal {
            if s == "--" {
                literal = true;
                continue;
            }
            if s == "--dependents" {
                reverse = true;
                continue;
            }
            if s == "--since" {
                let rev = options
                    .next()
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or("--since needs one local Git revision")?;
                if since.replace(rev).is_some() {
                    return Err("pass --since only once".into());
                }
                continue;
            }
            if s == "--message-format" {
                let format = options
                    .next()
                    .and_then(|v| v.to_str())
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or("--message-format requires a Cargo output format")?;
                args.push(format!("--message-format={format}").into());
                continue;
            }
            if s.to_str()
                .is_some_and(|v| v.starts_with("--message-format="))
            {
                args.push(s.clone());
                continue;
            }
            if s == "--locked" {
                locked = true;
                continue;
            }
            if s == "--target-dir" || s == "--features" || s == "-F" || s == "--target" {
                let value = options
                    .next()
                    .filter(|v| !v.is_empty() && !v.to_string_lossy().starts_with('-'))
                    .ok_or_else(|| format!("{s:?} requires a value"))?;
                args.extend([s.clone(), value.clone()]);
                continue;
            }
            if s.to_str().is_some_and(|v| {
                ["--target-dir=", "--features=", "--target="]
                    .iter()
                    .any(|key| v.starts_with(key))
            }) {
                args.push(s.clone());
                continue;
            }
            if s == "--no-default-features" || s == "--keep-going" || s == "--quiet" || s == "-q" {
                args.push(s.clone());
                continue;
            }
            if s == "--offline" || s == "--frozen" {
                locked |= s == "--frozen";
                if !offline {
                    meta.arg("--offline");
                    args.push("--offline".into());
                    offline = true;
                }
                continue;
            }
            if s == "--all-targets" || s == "--tests" || s == "--timings" || s == "--all-features" {
                args.push(s.clone());
                continue;
            }
            if s.to_string_lossy().starts_with('-') {
                return Err(format!("unknown focus option {s:?}. Try --help"));
            }
        }
        paths.push(here.join(s));
    }
    if since.is_some() && !paths.is_empty() {
        return Err("choose either --since REV or explicit paths for focus".into());
    }
    let output = meta
        .output()
        .map_err(|e| format!("cannot start cargo metadata ({e})"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed\n{}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    let ws =
        Workspace::from_meta(&serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?)?;
    let from_git = paths.is_empty();
    if from_git {
        paths = ws.changes(since)?;
    }
    for p in &mut paths {
        let exists = p.try_exists().map_err(|e| e.to_string())?;
        if !from_git && !exists {
            return Err(format!("no such input {}", p.display()));
        }
        *p = normalized(p)?;
        if !from_git && !p.starts_with(&ws.root) {
            return Err(format!("outside workspace {}", p.display()));
        }
    }
    // Keep reviewed lockfiles stable. A new library may not have a lock yet.
    // Only its actual check may initialize one, never the metadata-only plan.
    if locked
        || ws
            .root
            .join("Cargo.lock")
            .try_exists()
            .map_err(|e| e.to_string())?
        || crate::cli::oneiron_root(&ws.root)
    {
        args.push("--locked".into());
    }
    let tests = args.iter().any(|s| s == "--tests" || s == "--all-targets");
    if align && !tests {
        args.push("--tests".into());
    }
    ws.inspect_inputs(&paths, &mut args)?;
    let mut selection = ws.select(&paths, reverse, tests || align);
    if align {
        selection = ws.align(selection)?;
    }
    if let Some(ids) = selection {
        let mut names: Vec<_> = ids.iter().map(|i| ws.packages[*i].name.as_str()).collect();
        names.sort_unstable();
        eprintln!("blink: focused check of {}", names.join(", "));
        for name in names {
            args.push("-p".into());
            args.push(name.into());
        }
    } else {
        eprintln!("blink: checking the whole workspace");
        args.push("--workspace".into());
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn sample() -> Workspace {
        let mk = |name: &str, path: &str, deps: &[&str]| {
            json!({
                "name":name,"id":name,"manifest_path":format!("{path}/Cargo.toml"),
                "dependencies":deps.iter().map(|p|json!({"path":p})).collect::<Vec<_>>()
            })
        };
        Workspace::from_meta(&json!({
            "workspace_root":"/tree",
            "workspace_members":["core","nested","middle","top","other","similar"],
            "packages":[
                mk("core","/tree/core",&[]),mk("nested","/tree/core/nested",&[]),
                mk("middle","/tree/middle",&["/tree/core"]),mk("top","/tree/top",&["/tree/middle"]),
                mk("other","/tree/other",&[]), mk("similar","/tree/core-old",&[]),
                mk("dep","/dep",&[])
            ]
        }))
        .unwrap()
    }

    fn targets() -> Workspace {
        let target = |path: &str, kind: &str, test: bool| {
            json!({
                "name":path, "kind":[kind], "src_path":format!("/tree/{path}"), "test":test
            })
        };
        let member = |name: &str, targets: Vec<Value>| {
            json!({
                "name":name, "id":name, "manifest_path":format!("/tree/{name}/Cargo.toml"),
                "dependencies":[], "targets":targets
            })
        };
        let packages = [
            member("tool", vec![target("tool/main.rs", "bin", false)]),
            member(
                "mixed",
                vec![
                    target("mixed/lib.rs", "lib", true),
                    target("mixed/main.rs", "bin", false),
                    target("tool/shared.rs", "bin", false),
                ],
            ),
            member(
                "peer",
                vec![
                    target("peer/lib.rs", "lib", false),
                    target("tool/shared.rs", "example", true),
                ],
            ),
            member("unifier", vec![target("unifier/lib.rs", "lib", false)]),
        ];
        Workspace::from_meta(&json!({
            "workspace_root":"/tree",
            "metadata":{"tests":{"unify_features_with":"unifier"}},
            "workspace_members":packages.iter().map(|p|&p["id"]).collect::<Vec<_>>(),
            "packages":packages
        }))
        .unwrap()
    }

    #[test]
    fn test_filters_include_binaries_without_test_harnesses() {
        let ws = targets();
        for file in ["tool/module.rs", "tool/main.rs", "mixed/main.rs"] {
            let path = PathBuf::from(format!("/tree/{file}"));
            let mut args = vec!["--tests".into()];
            ws.inspect_inputs(&[path.clone(), path.clone()], &mut args)
                .unwrap();
            assert_eq!(args, ["--tests", "--bins"]);
            let mut all = vec!["--all-targets".into()];
            ws.inspect_inputs(&[path], &mut all).unwrap();
            assert_eq!(all, ["--all-targets"]);
        }
        let mut args = vec!["--tests".into()];
        ws.inspect_inputs(&["/tree/peer/lib.rs".into()], &mut args)
            .unwrap();
        assert_eq!(args, ["--tests", "--lib"]);
    }

    #[test]
    fn testable_input_does_not_widen_for_siblings_or_unifier() {
        let ws = targets();
        let path = ["/tree/mixed/lib.rs".into()];
        let mut args = vec!["--tests".into()];
        ws.inspect_inputs(&path, &mut args).unwrap();
        assert_eq!(args, ["--tests"]);
        let picked = ws.select(&path, false, true);
        assert_eq!(ws.align(picked).unwrap(), Some(Ids::from([1, 3])));
    }

    #[test]
    fn shared_target_sources_keep_physical_and_declaring_packages() {
        let ws = targets();
        let path = PathBuf::from("/tree/tool/shared.rs");
        assert_eq!(
            ws.select(std::slice::from_ref(&path), false, false),
            Some(Ids::from([0, 1, 2]))
        );
        assert_eq!(
            ws.select(&["/tree/tool".into()], false, false),
            Some(Ids::from([0, 1, 2]))
        );
        let hint = ws.packages[2].target_hint(&path, false, false).unwrap();
        assert!(hint.contains("--all-targets"));
        assert_eq!(
            ws.select(&["/tree/tool/main.rs".into()], false, false),
            Some(Ids::from([0]))
        );
    }

    #[test]
    fn align_includes_new_feature_requests_until_stable() {
        // demo -> api, while a peer enables features on api and depends on core
        // in its own tests. The third root enables features on that core. Neither
        // api's dev dependency nor its consumer should enter the selection.
        let path = |n: &str| format!("/tree/{n}");
        let edge = |name: &str, dev: bool, feature: bool| {
            json!({
                "path":path(name),"name":name,"features":if feature{vec!["extra"]}else{vec![]},
                "kind":if dev{Some("dev")}else{None}
            })
        };
        let member = |name: &str, deps: Vec<Value>| {
            json!({
                "manifest_path":format!("{}/Cargo.toml",path(name)),
                "name":name,"id":name,"dependencies":deps
            })
        };
        let packages = [
            member("demo", vec![edge("api", false, false)]),
            member("api", vec![edge("private", true, false)]),
            member(
                "peer",
                vec![edge("api", false, true), edge("core", true, false)],
            ),
            member("core", vec![]),
            member(
                "third",
                vec![edge("core", true, true), edge("demo", true, false)],
            ),
            member("private", vec![]),
            member("unrelated", vec![edge("private", false, true)]),
            member("unifier", vec![]),
        ];
        let mut ws = Workspace::from_meta(&json!({
            "workspace_root":"/tree",
            "metadata":{"tests":{"unify_features_with":"unifier"}},
            "workspace_members":packages.iter().map(|p|&p["id"]).collect::<Vec<_>>(),
            "packages":packages
        }))
        .unwrap();
        let selected = Some(Ids::from([0]));
        let widened = ws.align(selected.clone()).unwrap();
        assert_eq!(widened, Some(Ids::from([0, 2, 4, 7])));
        assert_eq!(ws.align(widened.clone()).unwrap(), widened);
        assert_eq!(ws.align(None).unwrap(), None);
        ws.unifier = Some("absent".into());
        assert!(ws.align(selected).is_err());
    }
    #[test]
    fn nested_and_mixed() {
        let ws = sample();
        assert_eq!(
            ws.select(&["/tree/core/nested/src/lib.rs".into()], false, false),
            Some(Ids::from([1]))
        );
        assert_eq!(
            ws.select(
                &["/tree/core".into(), "/tree/other/src".into()],
                false,
                false
            ),
            Some(Ids::from([0, 1, 4]))
        );
        assert_eq!(
            ws.select(&["/tree/core/src/x.rs".into()], true, false),
            Some(Ids::from([0, 2, 3]))
        );
    }
    #[test]
    fn development_edges_end_at_test_targets() {
        let mut ws = sample();
        ws.packages[2].deps.clear();
        ws.packages[2].dev.push("/tree/core".into());
        let p = ["/tree/core/src/x.rs".into()];
        assert_eq!(ws.select(&p, true, false), Some(Ids::from([0])));
        assert_eq!(ws.select(&p, true, true), Some(Ids::from([0, 2])));
    }
    #[test]
    fn unknown_and_shared_fall_back() {
        for p in [
            "/tree/README",
            "/tree/Cargo.toml",
            "/tree/Cargo.lock",
            "/tree/.cargo/config.toml",
            "/tree",
            "/elsewhere",
        ] {
            assert!(sample().select(&[p.into()], false, false).is_none());
        }
    }
}
