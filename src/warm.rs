//! Optional scheduling advice for isolated slots mounted at the same paths.
//! A record cannot authorize reuse. Every build still goes through Cargo.
mod clippy;
mod graph;
mod history;
use crate::paths::{self, Layout};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, hash_map::DefaultHasher};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::{ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

const HELP: &str = "cargo blink warm record NEW.json [--previous LAST.json] [--watch FILE.rs] ... -- check ... --locked
cargo blink warm pick [--json] [--graph] [--history RUN.json] SLOT.json ... [--watch FILE.rs] ... -- check ... --locked

  record   Run a locked check, focus, build, dev, test or clippy. Write a new record on success.
  pick     Compare those records with this checkout. Never builds or switches a slot.
  --watch  Repeat the same workspace-relative Rust paths on both commands. Absent files count.
  --previous  For record only, give the previous successful record from this exact slot.
              Adds the measured build time and changed watch set to NEW.json.
  --history   For pick only, repeat for comparable recent records made with --previous.
              Use trusted records from the same worker class and resource limits.
              Prefer a clearly faster measured change set with >=3 samples per pattern
              and nonoverlapping observed ranges. Otherwise keep ordinary file counts.
  --graph  On a file-count tie, prefer a strict subset of affected local packages.
           For one dev binary or named check packages. Caller order wins if uncertain.
           Use explicit --watch paths under src/. Measured advice takes priority.
  --json   Print the candidates and recommendation (pick only).

Compare tools, configuration, Cargo paths and the planned invocation. Among compatible
records prefer fewer changed watched files, then caller order. Pass available slots only.
For clippy use --locked or --frozen. Optional lint flags are -- --cap-lints warn or -- -D warnings.
Clippy needs the same plan and isolated selection. It cannot use --graph, fixes or a check primer.
Keep records private. Callers must authenticate slots and records before supplying them.
Run the requested command normally even when a slot matches. A match never certifies a result.
No match exits 1. Invalid inputs exit 2. Use the usual Blink commands for release and run.";

#[derive(Deserialize)]
struct Package {
    manifest_path: PathBuf,
}
#[derive(Deserialize)]
struct Workspace {
    #[serde(flatten)]
    layout: Layout,
    packages: Vec<Package>,
}

// Keep the original Cargo record format intact. Clippy records carry only
// path digests and may appear alongside Cargo records in a candidate list.
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
enum SlotLayout {
    Clippy(clippy::LayoutKey),
    Cargo(Layout),
}

impl SlotLayout {
    fn schema(&self) -> u32 {
        match self {
            Self::Cargo(_) => 1,
            Self::Clippy(_) => 2,
        }
    }

    fn compare(&self, old: &Self) -> Result<Vec<&'static str>, String> {
        match (self, old) {
            (Self::Cargo(a), Self::Cargo(b)) => a.compare(b),
            (Self::Clippy(a), Self::Clippy(b)) => Ok(a.compare(b)),
            _ => Ok(vec!["mode"]),
        }
    }
}

#[derive(Deserialize, Serialize, PartialEq)]
struct Record {
    schema: u32,
    layout: SlotLayout,
    inputs: BTreeMap<String, String>,
    watched: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observation: Option<history::Observation>,
}

// Local, non-cryptographic performance hints. Avoid persisting raw flags or
// config contents. These digests must never be treated as an integrity check.
fn digest(v: &impl Hash) -> String {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    format!("{:016x}", h.finish())
}

fn contents(path: &Path) -> Result<String, String> {
    match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok("absent".into()),
        Err(e) => Err(format!("{} ({e})", path.display())),
        Ok(m) if !m.is_file() => Err(format!("expected a file at {}", path.display())),
        Ok(_) => fs::read(path)
            .map(|v| digest(&v))
            .map_err(|e| format!("{} ({e})", path.display())),
    }
}

fn files(paths: BTreeSet<PathBuf>) -> Result<String, String> {
    let mut all = Vec::new();
    for p in paths {
        let value = contents(&p)?;
        all.push((p, value));
    }
    Ok(digest(&all))
}

fn watch(root: &Path, relative: &Path) -> Result<String, String> {
    if relative.extension().is_none_or(|s| s != "rs") {
        return Err("--watch expects a relative .rs path".into());
    }
    let mut path = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return Err("--watch paths must stay inside the workspace".into());
        };
        path.push(name);
        match path.symlink_metadata() {
            Ok(m) if m.is_symlink() => return Err("--watch does not follow symlinks".into()),
            Ok(_) => (),
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(format!("{} ({e})", path.display())),
        }
    }
    contents(&path)
}

fn capture(command: &mut Command, name: &str) -> Result<Vec<u8>, String> {
    let out = command
        .output()
        .map_err(|e| format!("could not start {name} ({e})"))?;
    if !out.status.success() {
        return Err(format!(
            "{name} failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

fn environment(lint: bool) -> String {
    let pairs = env::vars_os()
        .filter(|(k, _)| {
            let k = k.to_string_lossy();
            matches!(
                k.as_ref(),
                "CARGO"
                    | "CARGO_HOME"
                    | "CARGO_INCREMENTAL"
                    | "CARGO_ENCODED_RUSTFLAGS"
                    | "RUSTFLAGS"
                    | "RUSTUP_TOOLCHAIN"
                    | "CC"
                    | "CXX"
                    | "AR"
                    | "CFLAGS"
                    | "CXXFLAGS"
                    | "LDFLAGS"
            ) || (lint && (k.starts_with("CLIPPY_") || k == "PATH"))
                || ["RUSTC", "CARGO_TARGET_", "CARGO_PROFILE_", "CARGO_BUILD_"]
                    .iter()
                    .any(|p| k.starts_with(p))
        })
        .collect::<BTreeMap<_, _>>();
    digest(&pairs)
}

fn snapshot(
    exe: &Path,
    args: &[OsString],
    watch_list: &BTreeSet<PathBuf>,
    want_graph: bool,
) -> Result<(Record, Option<graph::Graph>), String> {
    let argv = capture(Command::new(exe).arg("--plan").args(args), "Blink plan")?;
    let plan: Value = serde_json::from_slice(&argv).map_err(|_| "invalid Blink plan")?;
    let lint = args[0] == "clippy";
    let plan_key = if lint {
        clippy::plan_key(&plan, &args[1..])?
    } else {
        if plan["schema"] != 1
            || plan["production"] != false
            || plan["stage"] != Value::Null
            || !matches!(plan["mode"].as_str(), Some("check" | "test" | "dev"))
        {
            return Err("warm requires a development plan".into());
        }
        digest(
            &[
                "command",
                "mode",
                "args",
                "cargo",
                "linker",
                "prepare_args",
                "env",
                "tuning",
                "profile",
            ]
            .map(|key| plan[key].to_string()),
        )
    };
    let metadata = paths::metadata()?;
    let workspace: Workspace =
        serde_json::from_slice(&metadata).map_err(|e| format!("invalid Cargo metadata ({e})"))?;
    let layout = workspace.layout;
    layout.compare(&layout)?;
    let lint_layout = lint
        .then(|| clippy::LayoutKey::new(&layout, &plan))
        .transpose()?;
    let root = &layout.workspace_root;
    let cwd = env::current_dir().map_err(|e| e.to_string())?;
    let mut manifests = BTreeSet::from([root.join("Cargo.toml"), root.join("Cargo.lock")]);
    for p in workspace.packages {
        manifests.insert(p.manifest_path);
    }
    let mut configs = BTreeSet::from([root.join("Blink.toml")]);
    for dir in cwd.ancestors() {
        for name in [
            ".cargo/config",
            ".cargo/config.toml",
            "rust-toolchain",
            "rust-toolchain.toml",
        ] {
            configs.insert(dir.join(name));
        }
    }
    if let Some(home) = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
    {
        configs.insert(home.join("config"));
        configs.insert(home.join("config.toml"));
    }
    let rustc = env::var_os("RUSTC")
        .or_else(|| env::var_os("CARGO_BUILD_RUSTC"))
        .unwrap_or_else(|| "rustc".into());
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let tools = (
        capture(Command::new(cargo).arg("-V"), "Cargo version")?,
        capture(Command::new(rustc).arg("-vV"), "rustc version")?,
        env!("CARGO_PKG_VERSION"),
    );
    let inputs = BTreeMap::from([
        ("cwd".into(), digest(&cwd)),
        ("environment".into(), environment(lint)),
        ("tools".into(), digest(&tools)),
        ("config".into(), files(configs)?),
        ("manifests".into(), files(manifests)?),
        ("plan".into(), plan_key),
    ]);
    let mut watched = BTreeMap::new();
    for relative in watch_list {
        watched.insert(digest(relative), watch(root, relative)?);
    }
    let graph = if want_graph {
        Some(graph::Graph::new(&metadata, &plan, root, watch_list).ok_or(
            "--graph needs one dev binary or a check with named packages and local Cargo metadata",
        )?)
    } else {
        None
    };
    let layout = lint_layout.map_or(SlotLayout::Cargo(layout), SlotLayout::Clippy);
    Ok((
        Record {
            schema: layout.schema(),
            layout,
            inputs,
            watched,
            observation: None,
        },
        graph,
    ))
}

fn validate(args: &[OsString]) -> Result<(), String> {
    let Some((action, tail)) = args.split_first() else {
        return Err(HELP.into());
    };
    if action == "clippy" {
        return clippy::validate(tail);
    }
    if !matches!(
        action.to_str(),
        Some("check" | "build" | "dev" | "focus" | "test")
    ) {
        return Err("warm supports check, focus, build, dev, test and clippy".into());
    }
    let mut locked = false;
    let mut it = tail.iter();
    while let Some(arg) = it.next() {
        let raw = arg.to_str().ok_or("warm needs UTF-8 arguments")?;
        match raw {
            "--locked" | "--frozen" => locked = true,
            "--lib"
            | "--bins"
            | "--tests"
            | "--examples"
            | "--benches"
            | "--all-targets"
            | "--workspace"
            | "--all-features"
            | "--no-default-features"
            | "--offline"
            | "--no-run"
            | "--dependents"
            | "--align-tests"
            | "--for-tests"
            | "--edit"
            | "--balanced"
            | "--once"
            | "-q"
            | "--quiet" => (),
            "-p" | "--package" | "--bin" | "--test" | "--example" | "--bench" | "--exclude"
            | "--features" | "-F" | "--preset" | "--profiles" | "--linker" | "--jobs" | "-j"
            | "--message-format" => {
                it.next()
                    .filter(|x| !x.to_string_lossy().starts_with('-'))
                    .ok_or("missing warm command option value")?;
            }
            x if x
                .strip_prefix("-j")
                .is_some_and(|n| n.parse::<usize>().is_ok()) => {}
            x if x.starts_with("--message-format=") || x.starts_with("--jobs=") => (),
            x if action == "focus" && !x.starts_with('-') => (),
            _ => {
                return Err(format!(
                    "unsupported warm command option {raw:?}. Use the regular Blink command for other options"
                ));
            }
        }
    }
    if !locked {
        return Err("pass --locked or --frozen to the nested command".into());
    }
    Ok(())
}

#[derive(Serialize)]
struct Candidate<'a> {
    record: &'a Path,
    incompatible: Vec<String>,
    changed: Option<usize>,
    #[serde(skip)]
    pattern: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timing: Option<history::Range>,
    #[serde(skip_serializing_if = "Option::is_none")]
    affected: Option<graph::Count>,
}

fn compare<'a>(here: &Record, path: &'a Path) -> Result<Candidate<'a>, String> {
    compare_record(here, path, &read_record(here, path)?)
}

fn read_record(here: &Record, path: &Path) -> Result<Record, String> {
    let bytes = fs::read(path).map_err(|e| format!("{} ({e})", path.display()))?;
    let old: Record = serde_json::from_slice(&bytes)
        .map_err(|e| format!("invalid warm record {} ({e})", path.display()))?;
    if old.schema != old.layout.schema() || old.inputs.keys().ne(here.inputs.keys()) {
        return Err("unrecognized warm record schema".into());
    }
    Ok(old)
}

fn compare_record<'a>(
    here: &Record,
    path: &'a Path,
    old: &Record,
) -> Result<Candidate<'a>, String> {
    let mut incompatible = here
        .layout
        .compare(&old.layout)?
        .into_iter()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    for (name, value) in &here.inputs {
        if old.inputs.get(name) != Some(value) {
            incompatible.push(name.clone());
        }
    }
    if here.watched.keys().ne(old.watched.keys()) {
        incompatible.push("watch_list".into());
    }
    let pattern = incompatible.is_empty().then(|| {
        here.watched
            .iter()
            .filter(|(k, v)| old.watched.get(*k) != Some(*v))
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    });
    let changed = pattern.as_ref().map(Vec::len);
    Ok(Candidate {
        pattern,
        timing: None,
        affected: None,
        record: path,
        incompatible,
        changed,
    })
}

fn record(path: &Path, value: &Record) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| format!("cannot create {} ({e})", path.display()))?;
    file.write_all(&bytes)
        .map_err(|e| format!("could not write record ({e})"))
}

pub fn run(args: &[OsString]) -> Result<ExitCode, String> {
    let Some((action, rest)) = args.split_first() else {
        return Err(HELP.into());
    };
    if matches!(action.to_str(), Some("-h" | "--help")) {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let save = action == "record";
    if !save && action != "pick" {
        return Err(HELP.into());
    }
    let i = rest.iter().position(|x| x == "--").ok_or(HELP)?;
    let mut list = rest[..i].iter();
    let args = &rest[i + 1..];
    validate(args)?;
    let mut paths = vec![];
    let mut watch_list = BTreeSet::new();
    let mut json = false;
    let mut use_graph = false;
    let mut previous = None;
    let mut histories = Vec::new();
    while let Some(opt) = list.next() {
        match opt.to_str() {
            Some("--json") if !json && !save => json = true,
            Some("--graph") if !save && !use_graph => use_graph = true,
            Some("--previous") if save && previous.is_none() => {
                previous = Some(Path::new(list.next().ok_or(HELP)?));
            }
            Some("--history") if !save => histories.push(Path::new(list.next().ok_or(HELP)?)),
            Some("--watch") => {
                watch_list.insert(PathBuf::from(list.next().ok_or(HELP)?));
            }
            Some(p) if !p.starts_with('-') => paths.push(Path::new(p)),
            _ => return Err(HELP.into()),
        }
    }
    if paths.is_empty() || (save && paths.len() != 1) {
        return Err(HELP.into());
    }
    if use_graph && args[0] == "clippy" {
        return Err("--graph needs one dev binary or a check with named packages".into());
    }
    if save && paths[0].try_exists().map_err(|e| e.to_string())? {
        return Err("record needs a new file".into());
    }
    let exe = env::current_exe().map_err(|e| format!("cannot locate Blink ({e})"))?;
    let (mut here, graph) = snapshot(&exe, args, &watch_list, use_graph)?;
    if save {
        let delta = previous
            .map(|p| {
                let old = compare(&here, p)?;
                old.pattern.ok_or_else(|| {
                    format!(
                        "incompatible previous record ({})",
                        old.incompatible.join(", ")
                    )
                })
            })
            .transpose()?;
        let before = Instant::now();
        let status = Command::new(&exe)
            .args(args)
            .status()
            .map_err(|e| format!("cannot run Blink ({e})"))?;
        let elapsed = before.elapsed();
        if !status.success() {
            return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
        }
        if here != snapshot(&exe, args, &watch_list, false)?.0 {
            return Err("inputs changed during build. No record written".into());
        }
        if let Some(pattern) = delta {
            here.observation = Some(history::Observation::new(pattern, elapsed)?);
        }
        record(paths[0], &here)?;
        return Ok(ExitCode::SUCCESS);
    }
    let mut candidates = paths
        .into_iter()
        .map(|p| compare(&here, p))
        .collect::<Result<Vec<_>, _>>()?;
    let measured = history::advise(&here, &mut candidates, &histories)?;
    let by_graph = if measured.is_none() {
        graph.as_ref().and_then(|g| g.advise(&mut candidates))
    } else {
        None
    };
    let winner = measured.or(by_graph).or_else(|| {
        candidates
            .iter()
            .enumerate()
            .filter_map(|(i, c)| c.changed.map(|n| (i, n)))
            .min_by_key(|&(_, n)| n)
            .map(|(i, _)| i)
    });
    let best = winner.map(|i| candidates[i].record);
    let strategy = if measured.is_some() {
        "observed-range"
    } else if by_graph.is_some() {
        "package-subset"
    } else {
        "changed-files"
    };
    if json {
        let mut value = json!({"schema":1,"recommended":best,"watched":watch_list.len(),"candidates":candidates});
        if args[0] == "clippy" {
            value["advice_only"] = json!(true);
        }
        if use_graph || !histories.is_empty() {
            value["strategy"] = json!(strategy);
        }
        println!("{value}");
    } else {
        for c in candidates {
            match c.changed {
                Some(n) => println!(
                    "{}   {n} of {} watched files changed",
                    c.record.display(),
                    watch_list.len()
                ),
                None => println!(
                    "{}   incompatible ({})",
                    c.record.display(),
                    c.incompatible.join(", ")
                ),
            }
        }
        if use_graph || !histories.is_empty() {
            println!("Selection   {strategy}");
        }
        if let Some(p) = best {
            println!("Recommended slot   {}", p.display())
        } else {
            println!("No compatible record. Use the usual scheduler.")
        }
    }
    Ok(if best.is_some() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
