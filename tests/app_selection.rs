//! Use real offline workspace metadata. Stop at the first attempted build.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

const AUDIT: &str = "a_proof_starts_the_trees_program_or_refuses";

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn write(&self, path: &str, text: &str) {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "blink selection {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let f = Self(path);
        f.write("Cargo.toml", "[workspace]\nresolver='2'\nmembers=['hosts/home','workspace-hack','members/*']\n[workspace.metadata.tests]\nunify_features_with='workspace-hack'\n");
        for (dir, name, extra) in [
            (
                "hosts/home",
                "host-home",
                "[[bin]]\nname='oneiron'\npath='src/main.rs'\ntest=false",
            ),
            ("workspace-hack", "workspace-hack", "[lib]\ntest=false"),
            ("members/a", "pack-a", ""),
            (
                "members/b",
                "pack-b",
                "autotests=false\n[[test]]\nname='suite'\npath='tests/group.rs'",
            ),
            (
                "members/empty",
                "no-tests",
                "[lib]\ntest=false\ndoctest=false",
            ),
            ("members/proofs", "proofs-host", ""),
        ] {
            f.write(
                &format!("{dir}/Cargo.toml"),
                &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{extra}\n"),
            );
            f.write(&format!("{dir}/src/lib.rs"), "");
        }
        f.write("hosts/home/src/main.rs", "fn main() {}");
        f.write("hosts/home/tests/lane_stamp_at_the_merge.rs", "");
        f.write("members/a/tests/alpha.rs", "");
        f.write("members/b/tests/group.rs", "");
        f.write("members/proofs/tests/other.rs", "");
        f.write(&format!("members/proofs/tests/{AUDIT}.rs"), "");
        f.write(
            "driver",
            r#"#!/bin/sh
set -eu
if [ "$1" = metadata ]; then
    printf '%s\n' "$@" > metadata-args
    exec "$REAL_CARGO" "$@"
fi
printf '%s\n' "$@" > build-args
exit 73
"#,
        );
        fs::set_permissions(f.0.join("driver"), fs::Permissions::from_mode(0o700)).unwrap();
        let status = Command::new(env!("CARGO"))
            .current_dir(&f.0)
            .env("CARGO_HOME", f.0.join("cargo-home"))
            .args(["generate-lockfile", "--offline"])
            .status()
            .unwrap();
        assert!(status.success());
        f
    }

    fn blink(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.current_dir(&self.0)
            .env("CARGO_HOME", self.0.join("cargo-home"))
            .env("CARGO", self.0.join("driver"))
            .env("REAL_CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true")
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("CARGO_BUILD_JOBS")
            .env_remove("M1_PROGRAM")
            .env_remove("BLINK_MEMORY_MIB")
            .args(["--linker", "cargo"]);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.blink()
            .args(["test", "--with-app"])
            .args(args)
            .output()
            .unwrap()
    }

    fn reject(&self, args: &[&str], reason: &str) {
        let out = self.run(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?} {err}");
        assert!(err.contains(reason), "{args:?} {err}");
        assert!(out.stdout.is_empty());
        assert!(!self.0.join("build-args").exists());
    }

    fn reaches_preparation(&self, args: &[&str]) {
        let out = self.run(args);
        assert_eq!(
            out.status.code(),
            Some(73),
            "{args:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let build = fs::read_to_string(self.0.join("build-args")).unwrap();
        assert!(build.starts_with("test\n") && build.contains("\n--no-run\n"));
        assert!(build.contains("\nlane_stamp_at_the_merge\n"));
    }
}

#[test]
fn typos_and_empty_selections_stop_before_the_home_build() {
    let f = Fixture::new();
    f.reject(&["-ppack-a", "-p", "missing"], "missing");
    f.reject(&["--package=pack-b", "--test=group"], "suite");
    f.reject(&["-ppack-a", "--test", "alpha", "--test", "suite"], "suite");
    f.reject(&["-p", "no-tests"], "no matching test targets");
    f.reject(&["-pno-tests", "--test", "alpha"], "no integration tests");
    f.reject(
        &["-pno-tests", "--tests", "--no-run"],
        "no matching test targets",
    );
    // The unifier has a library, but the selected package no longer does.
    f.write("members/a/src/main.rs", "fn main() {}");
    fs::remove_file(f.0.join("members/a/src/lib.rs")).unwrap();
    f.reject(&["-ppack-a", "--lib"], "no matching test targets");
    let meta = fs::read_to_string(f.0.join("metadata-args")).unwrap();
    assert!(meta.starts_with("metadata\n"));
    for flag in ["--locked", "--offline", "--no-deps"] {
        assert!(meta.lines().any(|arg| arg == flag));
    }
}

#[test]
fn failed_or_invalid_metadata_stops_preparation() {
    let f = Fixture::new();
    f.write("Cargo.toml", "[broken");
    f.reject(&["-ppack-a"], "cannot check test selection");
    f.write("driver", "#!/bin/sh\nprintf 'malformed metadata'\n");
    f.reject(&["-ppack-a"], "invalid Cargo metadata");
}

#[test]
fn named_targets_match_across_packages_and_stop_at_the_separator() {
    let f = Fixture::new();
    f.reaches_preparation(&[
        "--test=suite",
        "-ppack-a",
        "--package",
        "pack-b",
        "--test",
        "alpha",
    ]);
    f.reaches_preparation(&[
        "--package=pack-b",
        "-p",
        "no-tests",
        "--test",
        "suite",
        "--",
        "--test",
        "missing",
    ]);
    f.reaches_preparation(&["-p=no-tests", "--lib"]);
    f.reaches_preparation(&["-ppack-a", "-pno-tests", "--tests"]);
}

#[test]
fn the_dependency_audit_needs_an_explicit_app_build() {
    let f = Fixture::new();
    f.reject(&["-pproofs-host"], "dev --for-tests");
    f.reject(&["--package=proofs-host", "--test", AUDIT], "oneiron.d");
    f.reject(
        &["-ppack-a", "-pproofs-host", "--tests", "--", "--no-run"],
        "dev --for-tests",
    );
    f.reaches_preparation(&["-pproofs-host", "--test", "other"]);
    f.reaches_preparation(&["-pproofs-host", "--lib"]);
    f.reaches_preparation(&["-pproofs-host", "--no-run"]);
}

#[test]
fn plans_and_prints_do_not_query_metadata() {
    let f = Fixture::new();
    for flag in ["--plan", "--print"] {
        let out = f.run(&["-ppack-a", "--test", "alpha", flag]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("alpha"));
    }
    assert!(!f.0.join("metadata-args").exists());
    assert!(!f.0.join("build-args").exists());
}

#[test]
fn dedicated_app_build_rejects_a_persisted_program_override() {
    let f = Fixture::new();
    let args = ["dev", "--for-tests"];
    let env = f
        .blink()
        .env("M1_PROGRAM", "old")
        .args(args)
        .output()
        .unwrap();
    f.write(
        ".cargo/config.toml",
        "[env]\nM1_PROGRAM={value='old',force=true}\n",
    );
    let config = f.blink().args(args).output().unwrap();
    for out in [env, config] {
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&out.stderr).contains("M1_PROGRAM"));
    }
    assert!(!f.0.join("build-args").exists());
}
