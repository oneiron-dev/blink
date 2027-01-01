//! Exercise settings through a plan in an isolated child environment.
use serde_json::Value;
use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const MAC_FLAGS: &str = "CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS";

struct Slot(PathBuf);

impl Slot {
    fn new(name: &str) -> Self {
        let root = env::temp_dir().join(format!("blink-settings-{}-{name}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let slot = Self(root.canonicalize().unwrap());
        fs::create_dir_all(slot.0.join("src/.cargo")).unwrap();
        let home = slot.0.join("src/hosts/home");
        fs::create_dir_all(home.join("src")).unwrap();
        fs::write(home.join("src/main.rs"), "fn main(){}").unwrap();
        fs::write(
            home.join("Cargo.toml"),
            "[package]\nname='host-home'\n[[bin]]\nname='oneiron'\npath='src/main.rs'\n",
        )
        .unwrap();
        fs::write(slot.0.join("src/Cargo.toml"), "[workspace]\n").unwrap();
        slot
    }

    fn plan(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.current_dir(self.0.join("src"))
            .env_clear()
            .env("CARGO_HOME", self.0.join("src/.cargo"))
            .args(["--plan", "release", "--stage", "oneiron"]);
        cmd
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn accepted(cmd: &mut Command) -> Value {
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn refused(cmd: &mut Command) {
    let out = cmd.output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("release optimization"));
}

#[test]
fn local_cargo_home_keeps_its_nearest_config_priority() {
    let slot = Slot::new("jobs");
    fs::create_dir(slot.0.join(".cargo")).unwrap();
    fs::write(slot.0.join(".cargo/config.toml"), "[build]\njobs=16\n").unwrap();
    fs::write(slot.0.join("src/.cargo/config.toml"), "[build]\njobs=4\n").unwrap();
    assert_eq!(accepted(&mut slot.plan())["jobs"]["request"], "4");
    assert_eq!(
        accepted(slot.plan().env("CARGO_BUILD_JOBS", "2"))["jobs"]["request"],
        "2"
    );
}

#[test]
fn release_checks_selected_targets_and_env_precedence() {
    let slot = Slot::new("flags");
    let mut cmd = slot.plan();
    cmd.env(MAC_FLAGS, "-Copt-level=0");
    fs::write(
        slot.0.join("src/.cargo/config.toml"),
        "[build]\ntarget=['aarch64-apple-darwin']\n",
    )
    .unwrap();
    refused(&mut cmd);
    accepted(cmd.env("CARGO_BUILD_TARGET", "x86_64-unknown-linux-gnu"));
    refused(cmd.args(["--target", "aarch64-apple-darwin"]));
    accepted(cmd.env("RUSTFLAGS", "-Copt-level=3"));
    refused(cmd.env("RUSTFLAGS", "-Cdebug-assertions=yes"));
    accepted(cmd.env("CARGO_ENCODED_RUSTFLAGS", "-C\x1fopt-level=3"));

    refused(
        slot.plan()
            .args([
                "--target=wasm32-unknown-unknown",
                "--target=aarch64-apple-darwin",
            ])
            .env(MAC_FLAGS, "--codegen debug-assertions=on"),
    );
    accepted(
        slot.plan()
            .arg("--target=aarch64-apple-darwin")
            .env(MAC_FLAGS, "-Copt-level=3")
            .env("CARGO_BUILD_RUSTFLAGS", "-Copt-level=0"),
    );
}

#[cfg(unix)]
#[test]
fn native_flags_follow_the_compilers_host() {
    use std::os::unix::fs::PermissionsExt;
    let slot = Slot::new("native");
    let compiler = slot.0.join("rustc");
    fs::write(
        &compiler,
        "#!/bin/sh\n[ \"$1\" = -vV ] && echo 'host: aarch64-apple-darwin'\n",
    )
    .unwrap();
    fs::set_permissions(&compiler, fs::Permissions::from_mode(0o755)).unwrap();
    let mut cmd = slot.plan();
    cmd.env("RUSTC", compiler);
    accepted(cmd.env(
        "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
        "-Copt-level=0",
    ));
    refused(cmd.env(MAC_FLAGS, "-Copt-level=0"));
}
