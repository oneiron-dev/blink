//! Exercise Linux linker selection through offline plans with a private PATH.
#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;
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
            "blink linkers {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let f = Self(path);
        for name in [
            "Cargo.toml",
            "hosts/home/Cargo.toml",
            "hosts/home/src/main.rs",
            "hosts/home/tests/lane_stamp_at_the_merge.rs",
            "workspace-hack/Cargo.toml",
        ] {
            let file = f.0.join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, "").unwrap();
        }
        fs::write(
            f.0.join("hosts/home/Cargo.toml"),
            "[package]\nname='host-home'\n[[bin]]\nname='oneiron'\npath='src/main.rs'\n",
        )
        .unwrap();
        f.tool(
            "rustc",
            r#"[ "$1" = -vV ] || exit 1
echo 'host: x86_64-unknown-linux-gnu'
echo 'release: 1.96.1'"#,
        );
        f.tool("mold", "echo 'mold 2.42.0'");
        f.tool(
            "lld",
            "case \"$0\" in */ld.lld) echo 'LLD 23.1.7';; *) exit 1;; esac",
        );
        symlink("lld", f.0.join("ld.lld")).unwrap();
        f
    }

    fn tool(&self, name: &str, script: &str) {
        let file = self.0.join(name);
        fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn plan(&self, args: &[&str]) -> Value {
        let result = Command::new(env!("CARGO_BIN_EXE_cargo-blink"))
            .current_dir(&self.0)
            .env_clear()
            .env("PATH", &self.0)
            .env("CARGO_HOME", self.0.join("cargo-home"))
            .env("CARGO_NET_OFFLINE", "true")
            .arg("--plan")
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        serde_json::from_slice(&result.stdout).unwrap()
    }
}

#[test]
fn workspace_dev_prefers_mold_then_elf_lld_then_cargo() {
    let f = Fixture::new();
    f.tool("clang", "echo 'clang version 23'");
    let dev = ["dev", "--preset", "workspace"];
    let stock = f.plan(&["dev", "--preset", "workspace", "--linker", "cargo"]);
    assert_eq!(stock["args"][0], "build");
    assert_eq!(stock["linker"]["name"], "cargo");
    let path = f.0.join("mold");
    let custom = f.plan(&["dev", "--linker", path.to_str().unwrap()]);
    assert_eq!(custom["linker"]["path"], json!(path));
    assert_eq!(custom["linker"]["scope"], "final-executable");
    for (name, file) in [("mold", "mold"), ("lld", "ld.lld")] {
        let plan = f.plan(&dev);
        let path = f.0.join(file);
        assert_eq!(plan["linker"]["name"], name);
        assert_eq!(plan["linker"]["path"], json!(path));
        assert_eq!(plan["linker"]["scope"], "final-executable");
        assert_eq!(plan["args"][0], "rustc");
        let mut expected = stock["args"].as_array().unwrap()[1..].to_vec();
        expected.extend([
            json!("--"),
            json!("-Clinker-features=-lld"),
            json!("-Clinker=clang"),
            json!(format!("-Clink-arg=--ld-path={}", path.display())),
        ]);
        assert_eq!(&plan["args"].as_array().unwrap()[1..], expected.as_slice());
        fs::remove_file(path).unwrap();
    }
    assert_eq!(f.plan(&dev)["args"], stock["args"]);
}

#[test]
fn gcc_needs_a_matching_alias_and_compatible_version() {
    let f = Fixture::new();
    f.tool("gcc", "echo '14.1.0'");
    let dev = || f.plan(&["dev"]);
    assert_eq!(dev()["linker"]["name"], "lld");
    symlink("lld", f.0.join("ld.mold")).unwrap();
    assert_eq!(dev()["linker"]["name"], "lld");
    fs::remove_file(f.0.join("ld.mold")).unwrap();
    symlink("mold", f.0.join("ld.mold")).unwrap();
    let mold = dev();
    assert_eq!(mold["linker"]["driver"], "gcc");
    assert_eq!(mold["linker"]["name"], "mold");
    assert_eq!(
        mold["args"].as_array().unwrap().last().unwrap(),
        "-Clink-arg=-fuse-ld=mold"
    );
    f.tool("gcc", "echo '11.2.0'");
    assert_eq!(dev()["linker"]["name"], "lld");
    f.tool("gcc", "echo '8.5.0'");
    assert_eq!(dev()["linker"]["name"], "cargo");
}

#[test]
fn balanced_app_and_test_flags_match_across_job_counts_and_precede_harness_args() {
    let f = Fixture::new();
    f.tool("clang", "echo 'clang version 23'");
    let build = f.plan(&["dev", "--for-tests", "-j1"]);
    let test = f.plan(&[
        "test",
        "--with-app",
        "-p",
        "pack-demo",
        "-j4",
        "--",
        "--test-threads=1",
    ]);
    assert_eq!(build["linker"]["scope"], "test-profile");
    assert_eq!(build["linker"], test["linker"]);
    let flags = json!([
        "-Clinker-features=-lld",
        "-Clinker=clang",
        format!("-Clink-arg=--ld-path={}", f.0.join("mold").display()),
        "-Clink-arg=-Wl,--threads=2",
    ]);
    let config = format!("target.x86_64-unknown-linux-gnu.rustflags={flags}");
    for args in [&build["args"], &test["prepare_args"], &test["args"]] {
        let args = args.as_array().unwrap();
        let end = args.iter().position(|v| v == "--").unwrap_or(args.len());
        assert!(
            args[..end].ends_with(&[json!("--config"), json!(config)]),
            "{args:?}"
        );
    }
    assert!(
        test["args"]
            .as_array()
            .unwrap()
            .ends_with(&[json!("--"), json!("--test-threads=1")])
    );
    assert_eq!(
        f.plan(&["test", "--preset", "workspace"])["linker"]["name"],
        "cargo"
    );
}
