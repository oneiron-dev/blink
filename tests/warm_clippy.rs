//! Exercise the real Blink planner and runner with offline, instrumented tools.
//! The fake Cargo logs every lint invocation, including failed ones.
#![cfg(unix)]
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};

const NYX: &str = "clippy --no-deps --locked --offline -p host-node -p host-home --lib --test native_wake --test all --message-format=short -- --cap-lints warn";
const STRICT: &str = "clippy --no-deps --frozen --workspace --all-targets -- -D warnings";
const PLAIN: &str = "clippy --locked --offline --lib";
const CHECK: &str = "check --locked --offline --lib --preset workspace";

struct Slot(PathBuf);

impl Slot {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("blink-warm-lint-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let s = Self(path.canonicalize().unwrap());
        fs::create_dir(s.0.join("src")).unwrap();
        s.write(
            "Cargo.toml",
            "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n",
        );
        s.write("Cargo.lock", "# offline fixture\n");
        s.write("src/private.rs", "pub fn initial() {}");
        s.write(
            "tool",
            r#"#!/bin/sh
set -eu
case "$1" in
    metadata)
        test "$*" = "metadata --format-version=1 --no-deps --offline --locked"
        cat metadata.json ;;
    -V|-vV) echo offline-tool ;;
    check) printf c >> calls ;;
    clippy)
        test "$2" = --target-dir
        test "$3" = "$CARGO_TARGET_DIR"
        test "$3" = "$CARGO_BUILD_BUILD_DIR"
        case "$3" in "$PWD/private-target/blink-clippy/v2-"*) ;; *) exit 65 ;; esac
        printf x >> calls
        shift 3
        printf '%s\n' "$@" > forwarded
        if test -f change-policy; then echo '# changed' > clippy.toml; fi
        if test -f fail; then exit 73; fi ;;
    *) exit 66 ;;
esac
"#,
        );
        fs::set_permissions(s.0.join("tool"), fs::Permissions::from_mode(0o700)).unwrap();
        s.metadata(&s.0.join("private-intermediate").display().to_string());
        s
    }

    fn metadata(&self, build: &str) {
        let v = json!({
            "workspace_root":self.0,
            "target_directory":self.0.join("private-target"),
            "build_directory":build,
            "packages":[{"manifest_path":self.0.join("Cargo.toml")}]
        });
        self.write("metadata.json", &v.to_string());
    }

    fn write(&self, name: &str, body: &str) {
        fs::write(self.0.join(name), body).unwrap();
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn run(&self, opts: &[&str], task: &str, status: i32) -> Output {
        let result = Command::new(env!("CARGO_BIN_EXE_cargo-blink"))
            .current_dir(&self.0)
            .env("CARGO", self.0.join("tool"))
            .env("RUSTC", self.0.join("tool"))
            .env("CARGO_HOME", self.0.join("home"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_BUILD_JOBS", "1")
            .env("CARGO_TARGET_DIR", self.0.join("private-target"))
            .env("CARGO_BUILD_BUILD_DIR", self.0.join("private-intermediate"))
            .env("RUSTFLAGS", "--cfg=private_sentinel")
            .env_remove("CLIPPY_CONF_DIR")
            .arg("warm")
            .args(opts)
            .args(["--watch", "src/private.rs", "--"])
            .args(task.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(status),
            "{opts:?} {task} {} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        result
    }

    fn pick(&self, opts: &[&str], task: &str, status: i32) -> Value {
        let args = [&["pick", "--json"][..], opts].concat();
        serde_json::from_slice(&self.run(&args, task, status).stdout).unwrap()
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn exact_invocation_is_private_and_a_recommendation_never_certifies_success() {
    let s = Slot::new("nyx");
    s.run(&["record", "slot"], NYX, 0);
    // A fixed CARGO_BUILD_JOBS=1 needs no injected command-line job count.
    let forwarded: Vec<_> = NYX.split_whitespace().skip(1).collect();
    assert_eq!(s.read("forwarded").lines().collect::<Vec<_>>(), forwarded);
    let raw = s.read("slot");
    for private in [
        s.0.to_str().unwrap(),
        "private-target",
        "private-intermediate",
        "private_sentinel",
        "src/private.rs",
        "host-node",
        "native_wake",
        "--cap-lints",
    ] {
        assert!(!raw.contains(private));
    }
    assert_eq!(
        fs::metadata(s.0.join("slot")).unwrap().permissions().mode() & 0o077,
        0
    );
    let record: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["schema"], 2);
    assert!(
        record["layout"]["cache_scope"]
            .as_str()
            .unwrap()
            .starts_with("v2-")
    );
    s.write("fail", "");
    let advice = s.pick(&["slot"], NYX, 0);
    assert_eq!(advice["recommended"], "slot");
    assert_eq!(advice["advice_only"], true);
    assert_eq!(s.read("calls"), "x");
    s.run(&["record", "failed", "--previous", "slot"], NYX, 73);
    assert!(!s.0.join("failed").exists());
    assert_eq!(s.read("calls"), "xx");
    fs::remove_file(s.0.join("fail")).unwrap();
    s.write("change-policy", "");
    s.run(&["record", "changed"], NYX, 2);
    assert!(!s.0.join("changed").exists());
    assert_eq!(s.read("calls"), "xxx");
}

#[test]
fn compare_full_plan_profile_paths_and_selection_without_fallback() {
    let s = Slot::new("compat");
    for (file, task) in [
        ("nyx", NYX),
        ("strict", STRICT),
        ("plain", PLAIN),
        ("check", CHECK),
    ] {
        s.run(&["record", file], task, 0);
        assert_eq!(s.pick(&[file], task, 0)["recommended"], file);
    }
    for (task, why) in [
        (NYX.replace("=short", "=json"), "plan"),
        (
            NYX.replace("host-node -p host-home", "host-home -p host-node"),
            "plan",
        ),
        (NYX.replace("native_wake", "other"), "cache_scope"),
        (
            NYX.replace("--cap-lints warn", "-D warnings"),
            "cache_scope",
        ),
        (NYX.replace("--no-deps ", ""), "cache_scope"),
    ] {
        let miss = s.pick(&["nyx"], &task, 1);
        assert!(miss["recommended"].is_null());
        assert!(miss["candidates"][0]["changed"].is_null());
        assert!(
            miss["candidates"][0]["incompatible"]
                .as_array()
                .unwrap()
                .contains(&json!(why))
        );
    }
    let mut modified: Value = serde_json::from_str(&s.read("nyx")).unwrap();
    modified["layout"]["profile"] = json!("test");
    s.write("different", &modified.to_string());
    assert_eq!(
        s.pick(&["different"], NYX, 1)["candidates"][0]["incompatible"],
        json!(["profile"])
    );
    let both = s.pick(&["check", "strict", "plain", "nyx"], NYX, 0);
    assert_eq!(both["recommended"], "nyx");
    assert_eq!(both["candidates"][0]["incompatible"][0], "mode");
    s.pick(&["nyx"], CHECK, 1);
    s.run(&["record", "bad", "--previous", "strict"], NYX, 2);
    assert!(!s.0.join("bad").exists());
    s.write("clippy.toml", "too-many-arguments-threshold=7\n");
    let miss = s.pick(&["nyx", "strict", "plain", "check"], NYX, 1);
    assert_eq!(miss["candidates"][0]["incompatible"][0], "cache_scope");
    fs::remove_file(s.0.join("clippy.toml")).unwrap();
    s.metadata("/another/intermediate");
    assert_eq!(
        s.pick(&["nyx"], NYX, 1)["candidates"][0]["incompatible"][0],
        "build_directory"
    );
    for bad in ["relative", "/tmp/../unstable", "/tmp/{template}"] {
        s.metadata(bad);
        s.run(&["pick", "nyx"], NYX, 2);
    }
    assert_eq!(s.read("calls"), "xxxc");
}

#[test]
fn history_and_watched_changes_stay_within_the_requested_plan() {
    let s = Slot::new("history");
    s.run(&["record", "start"], STRICT, 0);
    s.run(&["record", "other"], PLAIN, 0);
    s.write("src/private.rs", "pub fn changed() {}");
    s.run(&["record", "recent", "--previous", "start"], STRICT, 0);
    s.run(&["record", "wrong", "--previous", "other"], PLAIN, 0);
    let choices = ["start", "other", "recent", "--history", "wrong"];
    let advice = s.pick(&choices, STRICT, 0);
    assert_eq!(advice["recommended"], "recent");
    assert_eq!(advice["candidates"][0]["changed"], 1);
    assert!(advice["candidates"][1]["changed"].is_null());
    assert_eq!(advice["candidates"][2]["changed"], 0);
    assert!(advice["candidates"][0].get("timing").is_none());
    let sample = s.pick(&["start", "--history", "recent"], STRICT, 0);
    assert_eq!(sample["candidates"][0]["timing"]["count"], 1);
    let miss = s.pick(&["wrong", "--history", "recent"], STRICT, 1);
    assert!(miss["recommended"].is_null());
    assert_eq!(s.read("calls"), "xxxx");
}

#[test]
fn reject_priming_fixes_unlocked_commands_and_other_suffixes() {
    let s = Slot::new("reject");
    for raw in [
        "--no-deps --offline",
        "--no-deps -- --locked",
        "--no-deps -- -D warnings",
        "--no-deps --package --locked",
        "--locked --fix",
        "--frozen --fix --allow-dirty",
        "--frozen --no-deps --prime-from-check /trusted",
        "--frozen --no-deps --prime-from-check=/trusted",
        "--locked --target-dir other",
        "--locked --manifest-path Cargo.toml",
        "--locked --config build.jobs=1",
        "--locked --release",
        "--locked --preset test",
        "--locked --plan",
        "--locked --print",
        "--locked --",
        "--locked -- --fix",
        "--locked -- -Dwarnings",
        "--locked -- --cap-lints allow",
        "--locked -- --cap-lints warn --fix",
        "--locked -- -D warnings -- --prime-from-check /trusted",
        "--locked -- -D warnings --",
    ] {
        let task = format!("clippy {raw}");
        s.run(&["record", "bad"], &task, 2);
        s.run(&["pick", "bad"], &task, 2);
    }
    assert!(!s.0.join("bad").exists());
    assert!(!s.0.join("calls").exists());
    s.run(&["record", "good"], STRICT, 0);
    s.run(&["pick", "--graph", "good"], STRICT, 2);
    s.run(&["record", "--graph", "other"], PLAIN, 2);
    s.run(&["record", "other"], "check --locked -- -D warnings", 2);
    assert_eq!(s.read("calls"), "x");
}
