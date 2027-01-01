//! Small disposable, offline packages. Exercise real Cargo and Git, with normal diagnostics.
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);

fn ok(o: Output) -> String {
    assert!(
        o.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}
impl Fixture {
    fn create() -> Self {
        let p = std::env::temp_dir().join(format!(
            "blink test {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        fs::write(
            p.join("Cargo.toml"),
            "[workspace]\nresolver='2'\nmembers=['a', 'b', 'c']\n",
        )
        .unwrap();
        fs::write(p.join(".gitignore"), "/target\n").unwrap();
        for n in ["a", "b", "c"] {
            fs::create_dir_all(p.join(n).join("src")).unwrap();
            let deps = if n == "b" {
                "[dependencies]\nrenamed = {package='qi-a',path='../a'}\n"
            } else {
                ""
            };
            let manifest =
                format!("[package]\nname='qi-{n}'\nversion='1.0.0'\nedition='2021'\n{deps}");
            fs::write(p.join(n).join("Cargo.toml"), manifest).unwrap();
            fs::write(p.join(n).join("src/lib.rs"), "pub fn value()->u8{2}\n").unwrap();
        }
        let f = Self(p);
        ok(f.command(env!("CARGO"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap());
        f
    }
    fn command(&self, name: &str) -> Command {
        let mut c = Command::new(name);
        c.current_dir(&self.0)
            .env("CARGO", env!("CARGO"))
            .env("CARGO_TARGET_DIR", self.0.join("target"))
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        c
    }
    fn qi(&self) -> Command {
        self.command(env!("CARGO_BIN_EXE_cargo-blink"))
    }
    fn git(&self, args: &[&str]) {
        ok(self
            .command("git")
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap());
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn explicit_and_downstream_checks() {
    let tree = Fixture::create();
    let p = ok(tree
        .qi()
        .args([
            "blink",
            "--print",
            "focus",
            "--offline",
            "--dependents",
            "a/src/lib.rs",
        ])
        .output()
        .unwrap());
    assert!(p.contains("qi-a") && p.contains("qi-b") && !p.contains("qi-c"));
    let root = ok(tree
        .qi()
        .args(["--print", "focus", "Cargo.toml"])
        .output()
        .unwrap());
    assert!(root.contains("--workspace"));
    assert!(
        !tree
            .qi()
            .args(["--print", "focus", "typo.rs"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert!(!tree.0.join("target").exists());
    fs::write(
        tree.0.join("c/src/lib.rs"),
        "compile_error!(\"expected failure in C\");",
    )
    .unwrap();
    ok(tree
        .qi()
        .args(["focus", "--offline", "b"])
        .output()
        .unwrap());
    assert!(tree.0.join("target/blink").is_dir());
    assert!(!tree.0.join("target/debug").exists());
    let failed = tree
        .qi()
        .args(["check", "--workspace", "--offline", "--locked"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(101));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("expected failure in C"));
}

#[test]
fn changed_files_include_staged_deletions_and_untracked() {
    let tree = Fixture::create();
    tree.git(&["init", "-q"]);
    tree.git(&["add", "."]);
    tree.git(&["commit", "-qm", "fixture"]);
    let changes = || {
        tree.qi()
            .args(["--print", "focus", "--offline"])
            .output()
            .unwrap()
    };
    assert!(!changes().status.success());
    fs::write(tree.0.join("a/src/file with spaces.rs"), "").unwrap();
    let a = ok(changes());
    assert!(a.contains("qi-a") && !a.contains("qi-b"));
    tree.git(&["add", "a"]);
    fs::remove_file(tree.0.join("b/src/lib.rs")).unwrap();
    // Retain the package's target so Cargo can still read its manifest.
    fs::write(tree.0.join("b/src/main.rs"), "fn main(){}").unwrap();
    let ab = ok(changes());
    assert!(ab.contains("qi-a") && ab.contains("qi-b") && !ab.contains("qi-c"));
    fs::write(tree.0.join("root-notes.txt"), "").unwrap();
    assert!(ok(changes()).contains("--workspace"));
}

#[test]
fn focus_since_includes_committed_and_untracked_changes() {
    let tree = Fixture::create();
    tree.git(&["init", "-q"]);
    tree.git(&["add", "."]);
    tree.git(&["commit", "-qm", "baseline"]);
    fs::write(tree.0.join("a/src/lib.rs"), "pub fn value()->u8{3}\n").unwrap();
    tree.git(&["commit", "-qam", "change a"]);
    let args = ["--print", "focus", "--offline", "--since", "HEAD~1"];
    let one = ok(tree.qi().args(args).output().unwrap());
    assert!(one.contains("qi-a") && !one.contains("qi-b") && !one.contains("qi-c"));
    fs::write(tree.0.join("c/new file.rs"), "").unwrap();
    let two = ok(tree.qi().args(args).output().unwrap());
    assert!(two.contains("qi-a") && !two.contains("qi-b") && two.contains("qi-c"));
    let all = ok(tree.qi().args(args).arg("--dependents").output().unwrap());
    assert!(all.contains("--workspace"));
    for bad in [
        &["--since"][..],
        &["--since", "no-such-branch"],
        &["--since", "HEAD..HEAD"],
        &["--since", "--all"],
        &["--since", "HEAD", "a"],
        &["--since", "HEAD", "--since", "HEAD~1"],
    ] {
        assert_eq!(
            tree.qi()
                .arg("focus")
                .args(bad)
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    assert!(!tree.0.join("target").exists());
}

#[test]
fn focus_emits_cargo_json_and_propagates_compile_errors() {
    let tree = Fixture::create();
    for format in [
        &["--message-format=json"][..],
        &["--message-format", "json"],
    ] {
        let out = ok(tree
            .qi()
            .args(["focus", "--offline", "a"])
            .args(format)
            .output()
            .unwrap());
        let rows: Vec<serde_json::Value> = out
            .lines()
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert!(
            rows.iter()
                .any(|r| r["reason"] == "build-finished" && r["success"] == true)
        );
    }
    fs::write(
        tree.0.join("a/src/lib.rs"),
        "compile_error!(\"intentional\");",
    )
    .unwrap();
    let out = tree
        .qi()
        .args(["focus", "--offline", "--message-format=json", "a"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(101));
    let body = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<serde_json::Value> = body
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    assert!(
        rows.iter()
            .any(|r| r["reason"] == "compiler-message" && r["message"]["message"] == "intentional")
    );
    assert!(
        rows.iter()
            .any(|r| r["reason"] == "build-finished" && r["success"] == false)
    );
}

#[test]
fn once_does_not_replace_incremental_output() {
    let tree = Fixture::create();
    ok(tree
        .qi()
        .args(["build", "--offline", "--locked", "-p", "qi-a"])
        .output()
        .unwrap());
    let first = tree.0.join("target/blink/libqi_a.rlib");
    let bytes = fs::read(&first).unwrap();
    ok(tree
        .qi()
        .args(["--once", "build", "--offline", "--locked", "-p", "qi-a"])
        .env("CARGO_INCREMENTAL", "1")
        .output()
        .unwrap());
    assert!(tree.0.join("target/blink-once/libqi_a.rlib").exists());
    assert_eq!(bytes, fs::read(first).unwrap());
    let p = tree.0.join("target/blink-once/incremental");
    assert!(!p.exists() || fs::read_dir(p).unwrap().next().is_none());
}

#[test]
fn cargo_subcommand_builds_without_starting_home() {
    let tree = Fixture::create();
    let manifest = "[package]\nname='host-home'\nversion='1.0.0'\nedition='2021'\n\n[[bin]]\nname='oneiron'\npath='src/main.rs'\n";
    fs::write(tree.0.join("c/Cargo.toml"), manifest).unwrap();
    fs::write(
        tree.0.join("c/src/main.rs"),
        r#"fn main() { panic!("unexpected launch") }"#,
    )
    .unwrap();
    ok(tree
        .command(env!("CARGO"))
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap());
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_cargo-blink"));
    let mut dirs = vec![exe.parent().unwrap().to_owned()];
    dirs.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let path = std::env::join_paths(dirs).unwrap();
    for extra in [&[][..], &["--strip"][..]] {
        ok(tree
            .command(env!("CARGO"))
            .env("PATH", &path)
            .arg("blink")
            .args(extra)
            .args(["home", "--offline"])
            .output()
            .unwrap());
        assert!(tree.0.join("target/blink/oneiron").is_file());
    }
    let failed = tree
        .qi()
        .args(["--strip", "home", "--", "built-from"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&failed.stderr).contains("build-only"));
}

#[test]
fn patch_is_explicit_and_fails_closed_outside_oneiron() {
    let tree = Fixture::create();
    tree.git(&["init", "-q"]);
    let bytes = tree.qi().args(["split", "--diff"]).output().unwrap();
    assert!(bytes.status.success());
    assert_eq!(
        bytes.stdout,
        include_bytes!("../patches/oneiron-forms.patch")
    );
    let before = fs::read(tree.0.join("Cargo.toml")).unwrap();
    for flag in ["--check", "--apply", "--force"] {
        let result = tree.qi().args(["split", flag]).output().unwrap();
        assert_eq!(result.status.code(), Some(2));
    }
    assert_eq!(before, fs::read(tree.0.join("Cargo.toml")).unwrap());
    assert!(!tree.0.join("hosts").exists());
}

#[test]
fn reports_compare_paths_with_spaces_and_emit_json() {
    let tree = Fixture::create();
    let training = r#"const UNIT_DATA = [{"i":3,"name":"reader","start":0,"duration":7}];"#;
    fs::write(tree.0.join("before build.html"), training).unwrap();
    fs::write(
        tree.0.join("after build.html"),
        training.replace(":7}", ":2}"),
    )
    .unwrap();
    let cli = || {
        let mut cmd = tree.qi();
        cmd.args([
            "report",
            "before build.html",
            "--compare",
            "after build.html",
        ]);
        cmd
    };
    let json: serde_json::Value =
        serde_json::from_str(&ok(cli().arg("--json").output().unwrap())).unwrap();
    assert_eq!(json["changes"][0]["delta_s"], -5.0);
    let text = ok(cli().output().unwrap());
    assert!(text.contains("-5.00s") && text.contains("reader"));
    assert_eq!(
        cli().arg("--unknown").output().unwrap().status.code(),
        Some(2)
    );
    let missing = tree
        .qi()
        .args(["report", "before build.html", "--compare"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn balanced_preserves_arguments_and_rejects_mixed_profiles() {
    let tree = Fixture::create();
    for prefix in [
        ["--once", "--balanced"],
        ["--balanced", "--once"],
        ["--edit", "--once"],
        ["--balanced", "--edit"],
    ] {
        let failed = tree.qi().args(prefix).arg("home").output().unwrap();
        assert_eq!(failed.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&failed.stderr).contains("choose one"));
    }
    let json = ok(tree
        .qi()
        .args([
            "--balanced",
            "test",
            "--locked",
            "--offline",
            "--no-run",
            "--lib",
            "-p",
            "qi-a",
            "--message-format=json",
        ])
        .output()
        .unwrap());
    let built: Vec<_> = json
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .collect();
    assert!(
        built
            .iter()
            .any(|row| row["reason"] == "compiler-artifact" && row["profile"]["test"] == true)
    );
    assert!(tree.0.join("target/blink-balanced").is_dir());
    assert!(!tree.0.join("target/blink").exists());
    assert!(!tree.0.join("target/debug").exists());
}

#[test]
fn ordinary_tests_reuse_dev_and_can_choose_balanced() {
    let tree = Fixture::create();
    let show = |args: &[&str]| ok(tree.qi().arg("--print").args(args).output().unwrap());
    for action in ["build", "check", "run", "home", "rustc"] {
        assert_eq!(show(&[action]), show(&["--edit", action]));
        assert!(!show(&[action]).contains("blink-balanced"));
    }
    assert_eq!(
        show(&["test", "--no-run"]),
        show(&["--edit", "test", "--no-run"])
    );
    assert_eq!(show(&["test", "--linker", "cargo"]), show(&["test"]));
    assert!(show(&["test", "--balanced"]).contains("blink-balanced"));
    assert!(show(&["test", "--preset", "test"]).contains("blink-balanced"));
    assert!(!show(&["--edit", "test"]).contains("blink-balanced"));
    assert!(show(&["--once", "test"]).contains("blink-once"));
}

#[test]
fn paths_are_offline_and_do_not_build_or_mutate_the_lock() {
    use serde_json::Value;
    let f = Fixture::create();
    let snap = f.0.join("visit a.json");
    let target = f.0.join("target");
    let lock = f.0.join("Cargo.lock");
    let original = fs::read(&lock).unwrap();
    let base = ok(f.qi().args(["paths", "--json"]).output().unwrap());
    fs::write(&snap, &base).unwrap();
    let layout: Value = serde_json::from_str(&base).unwrap();
    assert_eq!(layout["schema"], 1);
    assert!(layout["changed"].is_null());
    assert_eq!(layout["target_directory"], serde_json::json!(target));
    assert_eq!(
        layout["workspace_root"],
        serde_json::json!(f.0.canonicalize().unwrap())
    );
    if layout["build_directory"].is_string() {
        assert_eq!(layout["split"], false);
        let same = ok(f
            .qi()
            .args(["paths", "--compare"])
            .arg(&snap)
            .arg("--json")
            .output()
            .unwrap());
        assert_eq!(
            serde_json::from_str::<Value>(&same).unwrap()["changed"],
            serde_json::json!([])
        );
        let switched = f
            .qi()
            .args(["paths", "--json", "--compare"])
            .arg(&snap)
            .env("CARGO_BUILD_BUILD_DIR", f.0.join("other"))
            .output()
            .unwrap();
        assert_eq!(switched.status.code(), Some(1));
        let next: Value = serde_json::from_slice(&switched.stdout).unwrap();
        assert_eq!(next["changed"], serde_json::json!(["build_directory"]));
        assert_eq!(next["split"], true);
    }
    assert!(!target.exists());
    assert!(!f.0.join("other").exists());
    assert_eq!(fs::read(lock).unwrap(), original);
    fs::write(&snap, r#"{"schema":99}"#).unwrap();
    assert_eq!(
        f.qi()
            .args(["paths", "--compare"])
            .arg(&snap)
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
    for bad in [
        "--release",
        "--balanced",
        "--print",
        "--plan",
        "--linker",
        "--stage",
    ] {
        assert_eq!(
            f.qi().args(["paths", bad]).output().unwrap().status.code(),
            Some(2)
        );
    }
}
