//! Offline coverage checks for workspace boundaries and Cargo's target filters.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Tree(PathBuf);

fn ok(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

impl Tree {
    fn new() -> Self {
        let tree = Self(std::env::temp_dir().join(format!(
            "blink coverage {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&tree.0).unwrap();
        tree.write(
            "Cargo.toml",
            "[workspace]\nresolver='2'\nmembers=['pack','quiet','other','workspace-hack']\n\
             exclude=['vendor']\n[workspace.metadata.tests]\nunify_features_with='workspace-hack'\n",
        );
        tree.write(".gitignore", "/target\n");
        tree.package(
            "pack",
            "pack",
            "[dependencies]\nvendor={path='../vendor'}\n\
            [[test]]\nname='after_merge'\npath='src/after_merge.rs'\ntest=false\n",
        );
        tree.package("vendor", "vendor", "[workspace]\n");
        tree.package("other", "other", "");
        for name in ["quiet", "workspace-hack"] {
            tree.package(name, name, "[lib]\ntest=false\ndoctest=false\n");
        }
        tree.write("pack/tests/suite/main.rs", "mod case;\n");
        tree.write("pack/tests/suite/case.rs", "#[test] fn check() {}\n");
        tree.write("pack/examples/show.rs", "fn main() {}\n");
        tree.write("pack/src/after_merge.rs", "#[test] fn later() {}\n");
        ok(&tree
            .command(env!("CARGO"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap());
        tree
    }

    fn package(&self, dir: &str, name: &str, extra: &str) {
        self.write(
            &format!("{dir}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{extra}"),
        );
        self.write(&format!("{dir}/src/lib.rs"), "");
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn command(&self, exe: &str) -> Command {
        let mut cmd = Command::new(exe);
        cmd.current_dir(&self.0)
            .env("CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", self.0.join("target"));
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "CARGO_BUILD_TARGET",
            "CARGO_BUILD_BUILD_DIR",
            "CARGO_ENCODED_RUSTFLAGS",
            "RUSTFLAGS",
        ] {
            cmd.env_remove(key);
        }
        cmd
    }

    fn git(&self, args: &[&str]) {
        ok(&self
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

    fn focus(&self) -> Command {
        let mut cmd = self.command(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.args(["focus", "--offline"]);
        cmd
    }

    fn plan(&self, args: &[&str]) -> (Vec<String>, String) {
        let output = self.focus().arg("--plan").args(args).output().unwrap();
        ok(&output);
        let mut plan: Value = serde_json::from_slice(&output.stdout).unwrap();
        (
            serde_json::from_value(plan["args"].take()).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn independent_workspaces_are_detected_before_a_broad_fallback() {
    let tree = Tree::new();
    tree.package("pack/recipe", "recipe", "[workspace]\n");
    tree.package("tools/helper", "helper", "[workspace] # independent\n");
    tree.git(&["init", "-q"]);
    tree.git(&["add", "."]);
    tree.git(&["commit", "-qm", "initial"]);
    tree.write("README", "unmapped input sorts first");
    tree.write(
        "pack/recipe/src/lib.rs",
        "compile_error!(\"wrong workspace\");",
    );
    for args in [
        &["pack/recipe/src/lib.rs"][..],
        &["--align-tests", "tools/helper"],
        &["Cargo.toml", "tools/helper/src/lib.rs"],
        &["--since", "HEAD"],
    ] {
        let out = tree.focus().arg("--plan").args(args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?} {err}");
        assert!(
            err.contains("separate Cargo workspace") && err.contains("Cargo.toml"),
            "{err}"
        );
        assert!(out.stdout.is_empty());
    }
    let (args, _) = tree.plan(&["README"]);
    assert!(args.iter().any(|s| s == "--workspace"));
    assert!(!tree.0.join("target").exists());
}

#[test]
fn excluded_path_dependency_is_still_checked_through_its_consumer() {
    let tree = Tree::new();
    tree.write("vendor/src/lib.rs", "compile_error!(\"vendor input\");");
    let out = tree
        .focus()
        .current_dir(tree.0.join("pack"))
        .arg("../vendor/src/lib.rs")
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(101), "{err}");
    assert!(err.contains("vendor input"), "{err}");
}

#[test]
fn test_filters_keep_the_requested_library_even_when_it_has_no_tests() {
    let tree = Tree::new();
    tree.write(
        "quiet/src/lib.rs",
        "compile_error!(\"library must be checked\");",
    );
    for flag in ["--tests", "--align-tests"] {
        let (args, _) = tree.plan(&[flag, "quiet/src/lib.rs"]);
        assert!(args.iter().any(|arg| arg == "--lib"));
        assert!(args.iter().any(|arg| arg == "--tests"));
        assert!(
            !args
                .iter()
                .any(|arg| arg == "--all-targets" || arg == "--workspace")
        );
        let out = tree.focus().args([flag, "quiet"]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(101), "{err}");
        assert!(err.contains("library must be checked"), "{err}");
    }
    // The test unifier has test=false, too. It should not widen an ordinary check.
    let (args, _) = tree.plan(&["--align-tests", "pack"]);
    assert!(args.iter().any(|s| s == "workspace-hack"));
    assert!(!args.iter().any(|s| s == "--lib" || s == "--all-targets"));
    let (args, _) = tree.plan(&["--all-targets", "quiet"]);
    assert!(!args.iter().any(|s| s == "--lib"));
}

#[test]
fn target_warnings_stay_on_stderr_and_follow_the_requested_filters() {
    let tree = Tree::new();
    let test = "pack/tests/suite/case.rs";
    let example = "pack/examples/show.rs";
    let (_, err) = tree.plan(&[test, example]);
    assert!(err.contains("case.rs") && err.contains("--tests"), "{err}");
    assert!(
        err.contains("show.rs") && err.contains("--all-targets"),
        "{err}"
    );
    let (_, err) = tree.plan(&["--align-tests", test, example]);
    assert!(!err.contains("case.rs") && err.contains("show.rs"), "{err}");
    let (_, err) = tree.plan(&["--all-targets", test, example]);
    assert!(!err.contains("warning"), "{err}");
    let (_, err) = tree.plan(&["--all-targets", "pack/src/after_merge.rs"]);
    assert!(err.contains("check -p pack --test after_merge"), "{err}");
    tree.git(&["init", "-q"]);
    tree.git(&["add", "."]);
    tree.git(&["commit", "-qm", "initial"]);
    fs::remove_file(tree.0.join(test)).unwrap();
    let (_, err) = tree.plan(&[]);
    assert!(err.contains("case.rs") && err.contains("--tests"), "{err}");
}
