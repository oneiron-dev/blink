//! Prepare the real Oneiron binary via a Home integration test, then run a
//! package's tests. Cargo resolves both with the workspace's test features.
//! The program remains beside the harnesses. Do not set M1_PROGRAM, which
//! would opt out of the project's own lookup and source check.
use crate::settings::{Settings, before_separator};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::{Command, ExitCode, Stdio};

const UNIFIER: &str = "workspace-hack";
const HARNESS: &str = "lane_stamp_at_the_merge";
const AUDIT: &str = "a_proof_starts_the_trees_program_or_refuses";

pub struct Pair {
    pub prepare: Vec<OsString>,
    pub tests: Vec<OsString>,
    selection: Selection,
}

#[derive(Default)]
struct Selection {
    packages: Vec<String>,
    integrations: Vec<String>,
    lib: bool,
    tests: bool,
}

// With --no-deps Cargo lists just the workspace members. Keep only the target
// information we need, including the manifest's test flag for --tests.
#[derive(Deserialize)]
struct Workspace {
    packages: Vec<Package>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    name: String,
    kind: Vec<String>,
    test: bool,
}

impl Target {
    fn library(&self) -> bool {
        self.kind.iter().any(|k| {
            matches!(
                k.as_str(),
                "lib" | "rlib" | "dylib" | "cdylib" | "staticlib" | "proc-macro"
            )
        })
    }
}

pub fn check_program(settings: &Settings) -> Result<(), String> {
    if settings.program_override || std::env::var_os("M1_PROGRAM").is_some_and(|v| !v.is_empty()) {
        return Err("unset M1_PROGRAM and remove any Cargo env override so Oneiron can check its own program".into());
    }
    Ok(())
}

fn name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

impl Pair {
    pub fn new(root: &Path, tail: &[OsString], settings: &Settings) -> Result<Self, String> {
        if !root.join("workspace-hack/Cargo.toml").is_file()
            || !root
                .join(format!("hosts/home/tests/{HARNESS}.rs"))
                .is_file()
        {
            return Err("--with-app needs Oneiron's workspace-hack and Home integration test. Use dev --for-tests followed by test with CARGO_BUILD_BUILD_DIR and CARGO_TARGET_DIR set to the same absolute path for both commands".into());
        }
        if settings.target.is_some() || settings.unknown {
            return Err("--with-app needs a known native Cargo target. For custom toolchains use dev --for-tests and test with CARGO_BUILD_BUILD_DIR and CARGO_TARGET_DIR set to the same absolute path for both commands".into());
        }
        check_program(settings)?;
        Self::parse(tail)
    }

    fn parse(tail: &[OsString]) -> Result<Self, String> {
        let mut prepare: Vec<OsString> = [
            "-p",
            UNIFIER,
            "-p",
            "host-home",
            "--test",
            HARNESS,
            "--no-run",
            "--message-format=json-render-diagnostics",
        ]
        .map(Into::into)
        .into();
        let mut tests: Vec<OsString> = vec!["-p".into(), UNIFIER.into()];
        let mut selection = Selection::default();
        let cargo = before_separator(tail);
        let mut it = cargo.iter();
        while let Some(arg) = it.next() {
            let raw = arg.to_str().ok_or("expected UTF-8 option")?;
            let (key, value) = raw
                .split_once('=')
                .map_or((raw, None), |(k, v)| (k, Some(v)));
            let mut take = || {
                value
                    .or_else(|| it.next()?.to_str())
                    .filter(|v| !v.is_empty() && !v.starts_with('-'))
                    .ok_or_else(|| format!("{key} requires a value"))
            };
            match key {
                "-p" | "--package" | "--test" => {
                    let v = take()?;
                    if !name(v) || v == UNIFIER {
                        return Err(format!(
                            "use an explicit package or test name for --with-app, got {v:?}"
                        ));
                    }
                    if key == "--test" {
                        selection.integrations.push(v.to_owned());
                    } else {
                        selection.packages.push(v.to_owned());
                    }
                    tests.extend([key.into(), v.into()]);
                }
                _ if raw.starts_with("-p")
                    && value.is_none()
                    && name(&raw[2..])
                    && &raw[2..] != UNIFIER =>
                {
                    selection.packages.push(raw[2..].to_owned());
                    tests.push(arg.clone());
                }
                "--tests" | "--lib" if value.is_none() => {
                    selection.lib |= key == "--lib";
                    selection.tests |= key == "--tests";
                    tests.push(arg.clone());
                }
                "--no-run" | "--no-fail-fast" | "--timings" if value.is_none() => {
                    tests.push(arg.clone())
                }
                "--message-format" => {
                    let v = take()?;
                    tests.push(format!("--message-format={v}").into());
                }
                "--target-dir" | "--color" => {
                    let v = take()?;
                    prepare.extend([key.into(), v.into()]);
                    tests.extend([key.into(), v.into()]);
                }
                "--offline" | "--locked" | "--frozen" | "--quiet" | "-q" | "-v" | "--verbose"
                | "--keep-going"
                    if value.is_none() =>
                {
                    prepare.push(arg.clone());
                    tests.push(arg.clone());
                }
                _ => {
                    return Err(format!(
                        "unsupported test --with-app option {raw:?}. Use -p PACKAGE [--tests | --test NAME] [-- FILTER] or plain cargo blink test"
                    ));
                }
            }
        }
        if selection.packages.is_empty() {
            return Err(
                "test --with-app needs an explicit package, for example -p pack-notes".into(),
            );
        }
        if !selection.tests && !selection.lib && selection.integrations.is_empty() {
            selection.tests = true;
            tests.push("--tests".into());
        }
        tests.extend_from_slice(&tail[cargo.len()..]);
        Ok(Self {
            prepare,
            tests,
            selection,
        })
    }

    pub fn preflight(&self, cargo: &OsStr, root: &Path) -> Result<(), String> {
        let output = Command::new(cargo)
            .current_dir(root)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--locked",
                "--offline",
            ])
            .output()
            .map_err(|e| format!("cannot start cargo metadata ({e})"))?;
        if !output.status.success() {
            return Err(format!(
                "cannot check test selection with cargo metadata\n{}",
                String::from_utf8_lossy(&output.stderr).trim_end()
            ));
        }
        let workspace: Workspace = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("invalid Cargo metadata for test selection ({e})"))?;
        let selection = &self.selection;
        let mut eligible = false;
        let mut integrations = BTreeSet::new();
        let mut audit = false;
        for name in &selection.packages {
            let member = workspace
                .packages
                .iter()
                .find(|p| p.name == *name)
                .ok_or_else(|| format!("no workspace package named {name:?} for --with-app"))?;
            for target in &member.targets {
                // An explicit target can be selected even when test = false.
                eligible |= (selection.tests && target.test) || (selection.lib && target.library());
                if target.kind.iter().any(|k| k == "test") {
                    integrations.insert(target.name.as_str());
                    if name == "proofs-host" && target.name == AUDIT {
                        audit = (selection.tests && target.test)
                            || selection.integrations.contains(&target.name);
                    }
                }
            }
        }
        // Cargo matches each --test name against the union of selected packages.
        // The automatically added workspace-hack must never satisfy a selector.
        for name in &selection.integrations {
            if !integrations.contains(name.as_str()) {
                let hint = if integrations.is_empty() {
                    "The selection has no integration tests".to_owned()
                } else {
                    format!(
                        "Choose from {}",
                        integrations.iter().copied().collect::<Vec<_>>().join(", ")
                    )
                };
                return Err(format!(
                    "no --test target named {name:?} in {}. {hint}",
                    selection.packages.join(", ")
                ));
            }
            eligible = true;
        }
        if !eligible {
            return Err(format!(
                "no matching test targets in {}",
                selection.packages.join(", ")
            ));
        }
        // Cargo's implicit integration-test binary may lack a current oneiron.d.
        // The proofs-host audit silently skips its check when that file is absent.
        if audit
            && !before_separator(&self.tests)
                .iter()
                .any(|arg| arg == "--no-run")
        {
            return Err(format!(
                "proofs-host --test {AUDIT} needs a fresh oneiron.d. Run cargo blink dev --for-tests, then cargo blink test -p proofs-host --test {AUDIT} with the same profile. For both commands set CARGO_BUILD_BUILD_DIR and CARGO_TARGET_DIR to the same absolute path"
            ));
        }
        Ok(())
    }
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if m.permissions().mode() & 0o111 == 0 {
                return false;
            }
        }
        m.is_file() && m.len() > 0
    })
}

// Cargo 1.100 moved test executables out of deps/. Match the exact package,
// unit hash, output directory and harness Cargo reported in the chosen profile.
// Never accept an arbitrary executable somewhere below the target directory.
fn home_harness(path: &Path, profile: &Path) -> bool {
    let Some(parent) = path.parent().and_then(|p| p.canonicalize().ok()) else {
        return false;
    };
    if parent == profile.join("deps") {
        return true;
    }
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let Some(hash) = name
        .strip_prefix(HARNESS)
        .and_then(|s| s.strip_prefix('-'))
        .and_then(|s| s.strip_suffix(std::env::consts::EXE_SUFFIX))
    else {
        return false;
    };
    hash.len() == 16
        && hash.bytes().all(|c| c.is_ascii_hexdigit())
        && parent == profile.join("build/host-home").join(hash).join("out")
}

fn verify(events: &[u8], root: &Path, dir: &Path) -> Result<(), String> {
    let dir = dir
        .canonicalize()
        .map_err(|e| format!("missing test output directory ({e})"))?;
    let main = root
        .join("hosts/home/src/main.rs")
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let source_test = root
        .join(format!("hosts/home/tests/{HARNESS}.rs"))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let mut found = false;
    let mut harness = false;
    let mut done = false;
    for line in events.split(|b| *b == b'\n').filter(|s| !s.is_empty()) {
        if done {
            return Err("unexpected output after test preparation".into());
        }
        let row: Value = serde_json::from_slice(line)
            .map_err(|_| "invalid Cargo event during test preparation")?;
        match row["reason"].as_str() {
            Some("compiler-artifact") if !row["executable"].is_null() => {
                let target = &row["target"];
                let path = Path::new(
                    row["executable"]
                        .as_str()
                        .ok_or("invalid executable path")?,
                );
                if target["name"] == "oneiron" {
                    let source = Path::new(
                        target["src_path"]
                            .as_str()
                            .ok_or("missing test app source")?,
                    );
                    let profile = &row["profile"];
                    let file = format!("oneiron{}", std::env::consts::EXE_SUFFIX);
                    if found
                        || target["kind"] != json!(["bin"])
                        || profile["test"] != false
                        || profile["debug_assertions"] != true
                        || source.canonicalize().ok().as_ref() != Some(&main)
                        || !path.is_absolute()
                        || path.file_name() != Some(file.as_ref())
                        || !regular(path)
                        || path.parent().and_then(|d| d.canonicalize().ok()).as_ref() != Some(&dir)
                    {
                        return Err("unexpected Oneiron test application. No tests started".into());
                    }
                    found = true;
                } else if target["name"] == HARNESS {
                    if harness
                        || target["kind"] != json!(["test"])
                        || row["profile"]["test"] != true
                        || target["src_path"]
                            .as_str()
                            .and_then(|p| Path::new(p).canonicalize().ok())
                            .as_ref()
                            != Some(&source_test)
                        || !path.is_absolute()
                        || !regular(path)
                        || !home_harness(path, &dir)
                    {
                        return Err("unexpected Home integration harness".into());
                    }
                    harness = true;
                }
            }
            Some("build-finished") => {
                if row["success"] != true {
                    return Err("test app preparation failed".into());
                }
                done = true;
            }
            Some(_) => {}
            None => return Err("missing Cargo event type".into()),
        }
    }
    if !found || !harness || !done {
        return Err(
            "Cargo did not confirm the Oneiron test application and Home harness. No tests started"
                .into(),
        );
    }
    Ok(())
}

pub fn prepare(cmd: &mut Command, root: &Path, dir: &Path) -> Result<Option<ExitCode>, String> {
    let result = cmd
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("could not prepare Oneiron ({e})"))?;
    if !result.status.success() {
        eprintln!("blink: failed to prepare the test app. No tests started.");
        return Ok(Some(
            ExitCode::from(result.status.code().unwrap_or(1) as u8),
        ));
    }
    verify(&result.stdout, root, dir)?;
    Ok(None)
}
