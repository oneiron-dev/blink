//! Explicit, isolated Clippy. Cargo remains the only freshness authority.
mod policy;
mod prime;
mod snapshot;
use crate::cli::{self, Cli};
use crate::limits::Limits;
use crate::settings::{self, Jobs, Settings};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const HELP: &str = "\
cargo blink clippy [--preset workspace|dev] [--plan | --print] [CARGO OPTIONS] [-- LINT FLAGS]

Runs cargo clippy in the workspace dev profile. Select packages explicitly.
The default workspace preset keeps Cargo's gate profile. Use --preset dev for advisory
feedback with the same profile as Blink check. Use the gate's workspace settings before merging.
Use --no-deps to lint only the selected packages. Dependencies may still need checking.
Optional --prime-from-check /ABSOLUTE/CHECK copies a quiet trusted check target once.\n\
Use a separate BASE and --no-deps --locked --offline. Requires Linux, Python 3.11+ and GNU coreutils.\n\
An existing selection is reused. Only the new copy undergoes workspace and local path cleanup.\n\
Cargo writes both intermediate and final artifacts under BASE/blink-clippy/SELECTION.
BASE is --target-dir, the configured Cargo target directory or the workspace target.
Keep the same writable BASE and selectors across runs. New selections start cold without a primer.
Use --plan to see the directory. Changing jobs or output format reuses the selection.
Snapshot plans show scan_workers, including the caller. The cap is four and respects the job grant.
Keep separate bases for short and JSON output if a parser requires one fixed rendering.
Experimental, Linux, fresh selections only, trusted operators with stable private paths:
  --record-lint             After success, print a pinned receipt for this new selection.
  --prime-from-lint FILE    Try that exact receipt.
  --prime-from-base FILE    Try a clean receipt from the same checkout and commit.
                            Only 1-32 unstaged edits to existing .rs files under src/ or tests/.
                            Edits must be newer than all verified outputs. Requires trusted,
                            deterministic inputs and complete Cargo input tracking.
Either receipt can fall back to --prime-from-check or an empty selection on a miss.
These require a Git root with no untracked files and targets outside it. Use a quiet read-only
donor mounted separately. Restore at the original absolute output path.
Omit snapshot options after the first invocation.
Blink respects job limits and leaves lock policy, targets and lint levels to Cargo.
Use cargo clippy directly for fixes, alternate profiles or custom --config settings.
Use a fresh Cargo target for compiler response files or unverified wrapper inputs.

  cargo blink clippy --no-deps --locked --offline -p host-node -p host-home \\
    --lib --test native_wake --test all --message-format=short -- --cap-lints warn
  cargo blink clippy --no-deps --workspace --all-targets --locked -- -D warnings";

const CACHE: &str = "blink-clippy";

fn unsupported(arg: &str) -> String {
    format!("unsupported Clippy option {arg:?}. Use cargo clippy directly for this invocation")
}

// Accept only unambiguous Cargo selectors. In particular, --config could send
// intermediate products back into a build/test directory. Do not parse lint
// levels or their values as Cargo or Blink switches.
fn arguments(raw: &[OsString]) -> Result<Vec<OsString>, String> {
    let mut result = vec![OsString::from("clippy")];
    let mut inputs = raw.iter();
    let mut target = false;
    let mut manifest = false;
    while let Some(arg) = inputs.next() {
        if arg == "--" {
            result.push(arg.clone());
            result.extend(inputs.cloned());
            break;
        }
        let text = arg.to_str().ok_or("Clippy arguments must be UTF-8")?;
        let (flag, inline) = match text.split_once('=') {
            Some((left, right)) => (left, Some(right)),
            None => (text, None),
        };
        let value = match flag {
            "-p" | "--package" | "--exclude" | "-F" | "--features" | "--bin" | "--test"
            | "--bench" | "--example" | "--target" | "--message-format" | "--color"
            | "--manifest-path" | "--target-dir" => {
                let extra = if inline.is_none() {
                    inputs.next()
                } else {
                    None
                };
                let v = inline
                    .or_else(|| extra.and_then(|x| x.to_str()))
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| format!("{flag} requires a value"))?;
                if flag == "--target-dir" {
                    if std::mem::replace(&mut target, true) {
                        return Err("pass --target-dir once".into());
                    }
                    literal(Path::new(v))?;
                    continue;
                }
                if flag == "--manifest-path" && std::mem::replace(&mut manifest, true) {
                    return Err("pass --manifest-path once".into());
                }
                extra
            }
            "--no-deps"
            | "--locked"
            | "--offline"
            | "--frozen"
            | "--all"
            | "--workspace"
            | "--no-default-features"
            | "--all-features"
            | "--lib"
            | "--bins"
            | "--tests"
            | "--examples"
            | "--benches"
            | "--all-targets"
            | "--keep-going"
            | "--timings"
            | "-v"
            | "--verbose"
            | "-q"
            | "--quiet"
                if inline.is_none() =>
            {
                None
            }
            _ if flag.starts_with("-p") || flag.starts_with("-F") => None,
            _ => return Err(unsupported(text)),
        };
        result.push(arg.clone());
        if let Some(v) = value {
            result.push(v.clone());
        }
    }
    Ok(result)
}

fn literal(dir: &Path) -> Result<(), String> {
    if dir
        .to_str()
        .is_none_or(|s| s.is_empty() || s.contains(['{', '}']))
    {
        return Err("Clippy needs a literal UTF-8 target directory without braces".into());
    }
    Ok(())
}

// In 1.96.1 a workspace member built as a dependency of --no-deps can be
// reused without linting when it becomes primary. The reverse transition can
// replay spurious warnings. Give each selection a separate Cargo namespace.
// Output style and scheduling don't change the primary set. Cargo still checks
// all source files, toolchain inputs, feature resolution and lint levels.
fn selection(
    cwd: &Path,
    root: &Path,
    args: &[OsString],
    settings: &Settings,
) -> Result<String, String> {
    let mut selected = Vec::new();
    // Cargo's named target and package selectors are additive. Canonicalize
    // only these values in the key. Forward the exact original arguments.
    let mut named = Vec::new();
    let mut iter = settings::before_separator(args).iter();
    while let Some(raw) = iter.next() {
        let value = raw.to_str().ok_or("Clippy selections must be UTF-8")?;
        let (name, inline) = value
            .split_once('=')
            .map_or((value, None), |(k, v)| (k, Some(v)));
        let key = match name {
            "-p" | "--package" => Some("--package"),
            "--test" | "--bin" | "--bench" | "--example" | "--exclude" => Some(name),
            _ => None,
        };
        if let Some(kind) = key {
            let id = inline
                .or_else(|| iter.next().and_then(|s| s.to_str()))
                .ok_or("missing selection")?;
            named.push((kind, id));
            continue;
        }
        if let Some(id) = value.strip_prefix("-p") {
            named.push(("--package", id));
            continue;
        }
        match value {
            "--color" | "--message-format" => {
                iter.next();
            }
            "-q" | "--quiet" | "-v" | "--verbose" | "--timings" | "--keep-going" | "--locked"
            | "--offline" | "--frozen" => {}
            _ if value.starts_with("--color=") || value.starts_with("--message-format=") => {}
            _ => selected.push(value),
        }
    }
    named.sort_unstable();
    let explicit = settings::option(args, "--manifest-path").map(|p| cwd.join(p));
    let invoked = explicit.clone().or_else(|| {
        cwd.ancestors()
            .map(|p| p.join("Cargo.toml"))
            .find(|f| f.is_file())
    });
    let resolved = invoked
        .as_deref()
        .map(|p| {
            p.canonicalize()
                .map_err(|e| format!("invocation manifest: {e}"))
        })
        .transpose()?;
    let manifest = explicit.as_deref().and_then(Path::parent);
    let base = if let Some(path) = manifest {
        cli::workspace(
            &path
                .canonicalize()
                .map_err(|e| format!("manifest directory: {e}"))?,
        )
    } else {
        root.to_owned()
    };
    let file = base.join("Cargo.toml");
    let contents = match fs::read(&file) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("cannot inspect workspace manifest: {e}")),
    };
    let no_deps = args.iter().any(|arg| arg == "--no-deps");
    let bytes = serde_json::to_vec(&(
        "blink-clippy-v2",
        cwd,
        &base,
        &resolved,
        &settings.lint_overrides,
        selected,
        named,
        no_deps,
        args.iter().skip_while(|x| *x != "--").collect::<Vec<_>>(),
    ))
    .map_err(|e| format!("Clippy selection: {e}"))?;
    let mut hash = Sha256::new();
    hash.update((bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
    hash.update((contents.len() as u64).to_le_bytes());
    hash.update(contents);
    // A quick wrapper or a change to incremental compilation can change
    // the diagnostics that Cargo stores for a nominally identical request.
    // Keep launcher-specific work apart, including the default unwrapped
    // lane. Hash the values without putting them in the plan or path.
    // Older selections may have used either mode at the same wrapper path.
    // Invalidate them even when the launcher leaves the mode unset.
    hash.update(b"local-path-clean-v2/wrapper-mode-v1");
    for key in [
        "RUSTC",
        "CARGO_BUILD_RUSTC",
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC_WRAPPER",
        "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "ENGINE_CHECK_COMPILE",
        "CARGO_INCREMENTAL",
        "CARGO_BUILD_INCREMENTAL",
        "CARGO_BUILD_TARGET",
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "ENGINE_INCREMENTAL",
        "ENGINE_INCREMENTAL_DIR",
        "CARGO_RESOLVER_FEATURE_UNIFICATION",
        "CARGO_UNSTABLE_FEATURE_UNIFICATION",
        "__CARGO_TEST_CHANNEL_OVERRIDE_DO_NOT_USE_THIS",
        "CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG",
    ] {
        if let Some(value) = env::var_os(key) {
            let data = value.as_encoded_bytes();
            hash.update(key.as_bytes());
            hash.update((data.len() as u64).to_le_bytes());
            hash.update(data);
        }
    }
    // Cargo ends its upward search for a workspace at its home directory,
    // so the same tree can resolve differently under another home.
    let home = settings::cargo_home(cwd);
    let place = home
        .as_ref()
        .map(|path| path.as_os_str().as_encoded_bytes());
    for part in [Some(b"blink-cargo-home-v1".as_slice()), place] {
        let data = part.unwrap_or_default();
        hash.update([part.is_some() as u8]);
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(data);
    }
    policy::wrapper_files(&mut hash, cwd, settings)?;
    policy::record(
        &mut hash,
        cwd,
        invoked.as_deref(),
        resolved.as_deref(),
        &settings.clippy_configs,
        home.as_deref(),
    )?;
    if let Some(invoked) = resolved.filter(|path| path != &file) {
        hash.update(fs::read(invoked).map_err(|e| format!("cannot read member manifest: {e}"))?);
    }
    Ok(format!("v2-{:x}", hash.finalize()))
}

fn directory(
    cwd: &Path,
    root: &Path,
    s: &Settings,
    tail: &[OsString],
    scope: &str,
) -> Result<PathBuf, String> {
    let explicit = settings::option(tail, "--target-dir").is_some()
        || env::var_os("CARGO_TARGET_DIR").is_some()
        || env::var_os("CARGO_BUILD_TARGET_DIR").is_some();
    if !explicit && s.unknown {
        return Err("unknown Cargo configuration. Set an explicit --target-dir for Clippy".into());
    }
    let base = if let Some(dir) = &s.target_dir {
        dir.clone()
    } else if let Some(manifest) = settings::option(tail, "--manifest-path") {
        let file = cwd.join(manifest);
        let parent = file
            .parent()
            .ok_or("expected a manifest file")?
            .canonicalize()
            .map_err(|e| format!("manifest directory: {e}"))?;
        cli::workspace(&parent).join("target")
    } else {
        root.join("target")
    };
    literal(&base)?;
    if !base.is_absolute() {
        return Err("cannot resolve a stable Clippy target directory".into());
    }
    let parent = base.join(CACHE);
    let dir = parent.join(scope);
    for location in [&parent, &dir] {
        match fs::symlink_metadata(location) {
            Ok(meta) if !meta.is_dir() => {
                return Err("blink-clippy must be a directory, not a file or symlink".into());
            }
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("Clippy directory: {e}"));
            }
            _ => {}
        }
    }
    Ok(dir)
}

pub fn run(mut c: Cli, cwd: &Path, root: &Path) -> Result<ExitCode, String> {
    if c.preset
        .as_deref()
        .is_some_and(|n| !matches!(n, "workspace" | "dev"))
        || c.base.is_some()
        || c.catalog.is_some()
        || c.link.active()
    {
        return Err(
            "Clippy uses the workspace linker. Select --preset workspace or --preset dev".into(),
        );
    }
    if matches!(c.tail.as_slice(), [x] if x == "-h" || x == "--help") {
        println!("{HELP}");
        return Ok(ExitCode::SUCCESS);
    }
    let snapshot = snapshot::Intent::take(&mut c.tail)?;
    let source = prime::take(&mut c.tail)?;
    if source.is_some() && c.print {
        return Err("use --plan with --prime-from-check".into());
    }
    let asked = settings::take_jobs(&mut c.tail)?;
    let mut args = arguments(&c.tail)?;
    let fast = c.preset.as_deref() == Some("dev");
    if fast {
        let mut overlay = Vec::new();
        crate::profile::Profile::builtin(crate::profile::Base::Dev, cli::oneiron_root(root))
            .append(&mut overlay);
        args.splice(1..1, overlay);
    }
    let mut s = Settings::read_lint(cwd, &c.tail);
    // A compiler response file can change while its argument stays equal.
    // Do not read its contents, print its path, or reuse a target for it.
    if s.lint_response
        || args
            .iter()
            .skip_while(|a| *a != "--")
            .any(|arg| arg.as_encoded_bytes().starts_with(b"@"))
        || env::vars_os().any(|(name, value)| {
            settings::response_flag(&name.to_string_lossy(), &value.to_string_lossy())
        })
    {
        return Err("compiler response files need cargo clippy with a fresh target".into());
    }
    // Local package sources from Cargo configuration are not in the key.
    if s.lint_config_override {
        return Err(
            "Cargo configuration [patch] or paths needs cargo clippy with a fresh target".into(),
        );
    }
    // Clippy's nested Cargo can run in another directory, where a relative
    // home would name another location than the one in the key.
    if env::var_os("CARGO_HOME")
        .is_some_and(|home| !home.is_empty() && Path::new(&home).is_relative())
    {
        return Err("relative CARGO_HOME needs cargo clippy with a fresh target".into());
    }
    // An explicit job ceiling can resolve the scheduling question below.
    // It cannot make an uninspected Cargo include safe for lint reuse.
    if s.unknown && !c.plan {
        return Err(
            "cannot determine the Clippy policy. Use cargo clippy with a fresh target".into(),
        );
    }
    let scope = selection(cwd, root, &args, &s)?;
    let dir = directory(cwd, root, &s, &c.tail, &scope)?;
    snapshot.validate(&s, cwd, root, &dir, c.print)?;
    if let Some(from) = &source {
        prime::check(&s, from, &dir)?;
    }
    let prime_now = source.is_some() && !dir.try_exists().map_err(|e| e.to_string())?;
    let limits = Limits::detect()?;
    // The environment takes precedence even if a config include is opaque.
    // With an unknown job count the only safe positive cap is one.
    if s.job_source == "CARGO_BUILD_JOBS" {
        s.unknown = false;
    }
    let fallback = asked.is_none() && s.unknown;
    let mut jobs = Jobs::choose(
        &s,
        &limits,
        if fallback { Some("1".into()) } else { asked },
        None,
    )?;
    if fallback {
        jobs.source = "opaque-config";
        jobs.request = None;
    }
    let workers = snapshot::worker_limit(jobs.effective, limits.cpu);
    args.splice(
        1..1,
        [OsString::from("--target-dir"), dir.as_os_str().to_owned()],
    );
    jobs.append(&mut args);
    let exe = env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    // CARGO_BUILD_BUILD_DIR can point at a shared seed independently of
    // --target-dir. Never use the dev or test intermediate directory here.
    let mut cmd = Command::new(&exe);
    cmd.args(&args)
        .env("CARGO_TARGET_DIR", &dir)
        .env("CARGO_BUILD_BUILD_DIR", &dir);
    if c.plan {
        let words = args
            .iter()
            .map(|x| x.to_str().ok_or("Clippy arguments must be UTF-8"))
            .collect::<Result<Vec<_>, _>>()?;
        println!(
            "{}",
            json!({
                "version":env!("CARGO_PKG_VERSION"),"mode":"clippy","production":false,
                "cargo":exe.to_str().ok_or("expected a UTF-8 Cargo path")?,
                "profile":if fast {"blink"} else {"dev"},"preset":if fast {"dev"} else {"workspace"},
                "advisory_profile":fast,"args":words,"output_dir":dir,"cache_scope":scope,
                "binary":null,"isolated":true,"prepare_args":[],"jobs":jobs,"limits":limits,
                "check_primer":source.as_ref().map(|from|json!({
                    "source":from,"needed":prime_now,"clean":"workspace in temporary copy","original":"read only"
                })),
                "lint_snapshot":snapshot.plan(workers),
                "no_deps":args.iter().any(|a| a == "--no-deps"),
                "env":{"CARGO_TARGET_DIR":dir,"CARGO_BUILD_BUILD_DIR":dir}
            })
        );
        return Ok(ExitCode::SUCCESS);
    }
    if c.print {
        println!("{cmd:?}");
        return Ok(ExitCode::SUCCESS);
    }
    let visit = snapshot.enter(&exe, &dir, &args, workers)?;
    if let Some(from) = source.filter(|_| prime_now && !matches!(visit, snapshot::Visit::Restored))
    {
        prime::prepare(&exe, &from, &dir, &args)?;
    }
    if let snapshot::Visit::Capture(before) = visit {
        let status = cmd
            .status()
            .map_err(|e| format!("could not start cargo clippy ({e})"))?;
        if status.success() {
            snapshot::finish(&before, &exe, &dir, &args, workers)?;
        }
        return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(format!("could not start cargo clippy ({})", cmd.exec()))
    }
    #[cfg(not(unix))]
    {
        let status = cmd
            .status()
            .map_err(|e| format!("could not start cargo clippy ({e})"))?;
        Ok(ExitCode::from(status.code().unwrap_or(1) as u8))
    }
}
