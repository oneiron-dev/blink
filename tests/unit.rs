//! Stop at the workspace pin check. No Cargo, Oneiron checkout or network required.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "blink unit {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let f = Self(path);
        fs::write(f.0.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        // Isolated Python must ignore both the checkout and PYTHONPATH for imports.
        fs::write(f.0.join("argparse.py"), "raise SystemExit(71)\n").unwrap();
        f
    }

    fn blink(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.current_dir(&self.0)
            .env("CARGO", self.0.join("missing-cargo"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", self.0.join("target"))
            .env("PYTHONPATH", &self.0)
            .arg("blink");
        cmd
    }

    fn unit(&self, args: &[&str], code: i32) -> Output {
        let out = self.blink().arg("unit").args(args).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if code != 0 {
            assert!(out.stdout.is_empty() && !out.stderr.is_empty(), "{args:?}");
        }
        out
    }
}

fn python_available() -> bool {
    Command::new("python3")
        .args([
            "-IB",
            "-c",
            "import sys; sys.exit(sys.version_info < (3, 11))",
        ])
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn missing_python_only_affects_the_optional_command() {
    let f = Fixture::new();
    let help = f.blink().env("PATH", &f.0).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("cargo blink unit"));
    let out = f
        .blink()
        .env("PATH", &f.0)
        .args(["unit", "-p", "pack-notes"])
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("ython") && err.contains("3.11"), "{err}");
}

#[test]
fn supported_unit_commands_reach_the_revision_guard() {
    if !python_available() {
        return;
    }
    let f = Fixture::new();
    let help = String::from_utf8(f.unit(&["--help"], 0).stdout).unwrap();
    assert!(help.contains("cargo blink unit") && help.contains("--package"));
    let mut all = vec!["--plan", "--no-run", "--json", "--jobs=2"];
    for package in [
        "pack-notes",
        "pack-model-routing",
        "pack-experiment-loop",
        "pack-sandbox-runner",
        "pack-vault-federation",
    ] {
        assert!(help.contains(package));
        all.extend(["-p", package]);
    }
    for args in [
        all.as_slice(),
        &["--group", "main", "--plan"],
        &["--group", "lean", "--plan"],
        &["--group", "light", "--plan"],
        &["--package=pack-talk", "--no-run", "--json"],
        &["-p", "pack-notes", "-j", "2", "--plan"],
        &["--package=pack-notes", "--list"],
        &[
            "-ppack-notes",
            "-j3",
            "--test-threads",
            "2",
            "--filter",
            "matching case",
        ],
    ] {
        let out = f.unit(args, 1);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("wrong Oneiron revision or modified Cargo.toml"),
            "{args:?} {err}"
        );
    }
    assert!(!f.0.join("target").exists());
}

#[test]
fn unit_requires_explicit_packs_and_rejects_incompatible_flags() {
    if !python_available() {
        return;
    }
    let f = Fixture::new();
    f.unit(&["--plan"], 2);
    f.unit(&["--group", "all"], 2);
    f.unit(&["--group", "lean", "--release"], 2);
    f.unit(&["--group", "lean", "--group", "light"], 2);
    f.unit(&["--group", "main", "--group", "main"], 2);
    f.unit(&["--group", "main", "--release"], 2);
    f.unit(&["--group", "light", "--group", "main"], 2);
    f.unit(&["--group", "light", "--release"], 2);
    for bad in [
        &["-p", "pack-unknown"][..],
        &["-p", "pack-talk"],
        &["--group", "main"],
        &["--group", "unknown"],
        &["--group", "light"],
        &["-p", "pack-notes"],
        &["--release"],
        &["--profile", "release"],
        &["--preset", "workspace"],
        &["--stage", "out"],
        &["--print"],
        &["--linker", "cargo"],
        &["--edit"],
        &["--with-app"],
        &["--json"],
        &["--"],
        &["--no-run", "--list"],
        &["--no-run", "--filter", "name"],
        &["--no-run", "--test-threads", "1"],
        &["--list", "--test-threads", "2"],
        &["--filter=--ignored"],
        &["--filter", " "],
        &["--test-threads", "0"],
        &["--test-threads=2", "--test-threads=3"],
        &["-j0"],
        &["-j1", "--jobs=2"],
    ] {
        let mut args = vec!["-p", "pack-notes"];
        args.extend_from_slice(bad);
        f.unit(&args, 2);
    }
}
