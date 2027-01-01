//! End-to-end checks of the explicit Clippy command. No global Cargo settings.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Project(PathBuf);
impl Project {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("blink-lint-{}-{test}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let p = Self(path.canonicalize().unwrap());
        fs::create_dir(p.0.join("src")).unwrap();
        p.write(
            "Cargo.toml",
            "[package]\nname='lint_demo'\nversion='0.1.0'\nedition='2021'\n",
        );
        p.write("src/lib.rs", "pub fn x(b:bool)->bool { b }\n");
        p
    }
    fn write(&self, path: &str, data: &str) {
        fs::write(self.0.join(path), data).unwrap();
    }
    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        cmd.current_dir(&self.0)
            .arg("blink")
            .arg("clippy")
            .env("CARGO", env!("CARGO"))
            .env("CARGO_HOME", self.0.join("cargo"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", self.0.join("seed"))
            .env("CARGO_BUILD_BUILD_DIR", self.0.join("intermediates"))
            .env("CARGO_BUILD_JOBS", "2");
        cmd
    }
    fn checked(cmd: &mut Command, code: i32) -> Output {
        let out = cmd.output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{cmd:?} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }
    fn plan(&self, args: &[&str]) -> Value {
        let out = Self::checked(self.command().arg("--plan").args(args), 0);
        serde_json::from_slice(&out.stdout).unwrap()
    }
}
impl Drop for Project {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn compiler_overrides_get_their_own_lint_selection() {
    let p = Project::new("compiler-overrides");
    let mut seen = std::collections::BTreeSet::new();
    for (key, setting) in [
        ("RUSTC_WRAPPER", None),
        ("RUSTC", Some("blink-test-alternate")),
        ("CARGO_BUILD_RUSTC", Some("blink-test-alternate")),
        ("RUSTC_WRAPPER", Some("blink-test-alternate")),
        ("RUSTC_WRAPPER", Some("blink-test-changed")),
        ("RUSTC_WORKSPACE_WRAPPER", Some("blink-test-alternate")),
        ("CARGO_BUILD_RUSTC_WRAPPER", Some("blink-test-alternate")),
        (
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            Some("blink-test-alternate"),
        ),
        ("CARGO_INCREMENTAL", Some("0")),
        ("CARGO_INCREMENTAL", Some("1")),
        ("CARGO_BUILD_INCREMENTAL", Some("0")),
        ("CARGO_BUILD_TARGET", Some("x86_64-unknown-linux-gnu")),
        ("RUSTFLAGS", Some("--cfg=blink_alternate")),
        ("CARGO_ENCODED_RUSTFLAGS", Some("--cfg=blink_alternate")),
        ("CARGO_BUILD_RUSTFLAGS", Some("--cfg=blink_alternate")),
    ] {
        let mut cmd = p.command();
        cmd.arg("--plan")
            .arg("--no-deps")
            .env_remove("RUSTC_WRAPPER")
            .env_remove("CARGO_INCREMENTAL")
            .env_remove("CARGO_BUILD_INCREMENTAL");
        if let Some(value) = setting {
            cmd.env(key, value);
        }
        let out = Project::checked(&mut cmd, 0);
        let plan = String::from_utf8(out.stdout).unwrap();
        assert!(!plan.contains("blink-test-"));
        let v = serde_json::from_str::<Value>(&plan).unwrap();
        assert!(seen.insert(v["cache_scope"].as_str().unwrap().to_owned()));
    }
}

#[test]
fn same_wrapper_gets_a_distinct_lint_target_per_mode() {
    let p = Project::new("wrapper-mode");
    let target = |mode: Option<&str>| {
        let mut cmd = p.command();
        cmd.args(["--plan", "--no-deps", "--lib"])
            .env("RUSTC_WRAPPER", "blink-test-required")
            .env_remove("ENGINE_CHECK_COMPILE");
        if let Some(value) = mode {
            cmd.env("ENGINE_CHECK_COMPILE", value);
        }
        let out = Project::checked(&mut cmd, 0);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("blink-test-"));
        let plan: Value = serde_json::from_str(&text).unwrap();
        let scope = plan["cache_scope"].as_str().unwrap();
        let dir = p.0.join("seed/blink-clippy").join(scope);
        assert_eq!(plan["output_dir"], dir.to_str().unwrap());
        dir
    };
    let quick = target(Some("quick"));
    let mut seen = std::collections::BTreeSet::from([quick.clone()]);
    for mode in [None, Some(""), Some("ordinary"), Some("blink-test-mode")] {
        assert!(seen.insert(target(mode)));
    }
    assert_eq!(quick, target(Some("quick")));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn same_primary_set_in_different_orders() {
    let p = Project::new("normalized");
    let first = p.plan(&[
        "--no-deps",
        "-p",
        "host-home",
        "-p",
        "host-node",
        "--lib",
        "--test",
        "native_wake",
        "--test",
        "all",
    ]);
    let swapped = p.plan(&[
        "--no-deps",
        "--test=all",
        "--package=host-node",
        "--lib",
        "--test=native_wake",
        "--package",
        "host-home",
    ]);
    let compact = p.plan(&[
        "-phost-home",
        "--no-deps",
        "--test=all",
        "-p=host-node",
        "--lib",
        "--test",
        "native_wake",
    ]);
    for other in [swapped, compact] {
        assert_eq!(first["cache_scope"], other["cache_scope"]);
        assert_ne!(first["args"], other["args"]);
    }
    let changed = p.plan(&[
        "--no-deps",
        "-p",
        "host-home",
        "-p",
        "host-node",
        "--lib",
        "--test",
        "native_wake",
        "--test",
        "other",
    ]);
    assert_ne!(first["cache_scope"], changed["cache_scope"]);
}

#[test]
fn normalized_kinds_and_duplicates_stay_distinct() {
    let p = Project::new("kinds");
    let mut keys = std::collections::BTreeSet::new();
    for args in [
        vec!["-p", "x", "--lib", "--test", "y"],
        vec!["-p", "x", "--lib", "--bin", "y"],
        vec!["-p", "x", "--lib", "--test", "y", "-p", "x"],
        vec!["-p", "y", "--lib", "--test", "x"],
        vec!["-p", "x", "--lib", "--test", "y", "--features", "more"],
        vec!["-p", "x", "--lib", "--test", "y", "--no-deps"],
    ] {
        assert!(keys.insert(p.plan(&args)["cache_scope"].as_str().unwrap().to_owned()));
    }
}

#[test]
fn lint_policy_is_independent_of_presentation() {
    let p = Project::new("levels");
    let warn = p.plan(&["--no-deps", "--lib", "--", "--cap-lints", "warn"]);
    let deny = p.plan(&["--no-deps", "--lib", "--", "-Dwarnings"]);
    assert_ne!(warn["cache_scope"], deny["cache_scope"]);
    let color = p.plan(&[
        "--no-deps",
        "--color",
        "always",
        "--lib",
        "--",
        "--cap-lints",
        "warn",
    ]);
    assert_eq!(warn["cache_scope"], color["cache_scope"]);
}

#[test]
fn adding_and_removing_clippy_toml_changes_the_key() {
    let p = Project::new("config");
    let a = p.plan(&["--no-deps", "--lib"]);
    p.write(
        "clippy.toml",
        "disallowed-methods=['std::process::abort']\n",
    );
    let b = p.plan(&["--no-deps", "--lib"]);
    assert_ne!(a["cache_scope"], b["cache_scope"]);
    p.write("clippy.toml", "disallowed-methods=['std::process::exit']\n");
    assert_ne!(
        b["cache_scope"],
        p.plan(&["--no-deps", "--lib"])["cache_scope"]
    );
    fs::remove_file(p.0.join("clippy.toml")).unwrap();
    assert_eq!(
        a["cache_scope"],
        p.plan(&["--no-deps", "--lib"])["cache_scope"]
    );
}

#[test]
fn new_member_policy_inside_glob() {
    let p = Project::new("config-member");
    p.write("Cargo.toml", "[workspace]\nmembers=['apps/*']\n");
    fs::create_dir_all(p.0.join("apps/task")).unwrap();
    p.write(
        "apps/task/Cargo.toml",
        "[package]\nname='task'\nversion='0.1.0'\n",
    );
    let flags = ["--no-deps", "-p", "task", "--lib"];
    let a = p.plan(&flags);
    p.write("apps/task/.clippy.toml", "too-many-arguments-threshold=4\n");
    let b = p.plan(&flags);
    assert_ne!(a["cache_scope"], b["cache_scope"]);
    fs::create_dir_all(p.0.join("apps/other")).unwrap();
    p.write(
        "apps/other/Cargo.toml",
        "[package]\nname='other'\nversion='0.1.0'\n",
    );
    assert_ne!(b["cache_scope"], p.plan(&flags)["cache_scope"]);
}

#[test]
fn configuration_of_an_implicit_member() {
    let p = Project::new("implicit-policy");
    p.write("Cargo.toml", "[workspace]\nmembers=['app']\n");
    for sub in ["app", "helper"] {
        fs::create_dir(p.0.join(sub)).unwrap();
    }
    p.write(
        "app/Cargo.toml",
        "[package]\nname='app'\nversion='1.0.0'\n[dependencies]\nhelper={path='../helper'}\n",
    );
    p.write(
        "helper/Cargo.toml",
        "[package]\nname='helper'\nversion='1.0.0'\n",
    );
    let flags = ["--no-deps", "-p", "helper"];
    let old = p.plan(&flags);
    p.write("helper/clippy.toml", "too-many-arguments-threshold=4\n");
    assert_ne!(old["cache_scope"], p.plan(&flags)["cache_scope"]);
}

#[test]
fn roots_across_a_git_boundary() {
    let p = Project::new("nested-git");
    p.write("Cargo.toml", "[workspace]\nmembers=['client']\n");
    fs::create_dir_all(p.0.join("client/.git")).unwrap();
    p.write(
        "client/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\n",
    );
    let scope = || {
        let o = Project::checked(
            p.command().current_dir(p.0.join("client")).args([
                "--plan",
                "--workspace",
                "--no-deps",
                "--lib",
            ]),
            0,
        );
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["cache_scope"].clone()
    };
    let old = scope();
    p.write("Cargo.toml", "[workspace]\nmembers=['client','helper']\n");
    assert_ne!(old, scope());
}

#[test]
fn explicit_clippy_conf_dir_is_observed() {
    let p = Project::new("config-env");
    let path = p.0.join("policy");
    fs::create_dir(&path).unwrap();
    let key = || {
        let o = Project::checked(
            p.command()
                .env("CLIPPY_CONF_DIR", &path)
                .args(["--plan", "--no-deps"]),
            0,
        );
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["cache_scope"].clone()
    };
    let old = key();
    assert_ne!(old, p.plan(&["--no-deps"])["cache_scope"]);
    p.write("policy/clippy.toml", "too-many-arguments-threshold=5\n");
    assert_ne!(old, key());
}

#[cfg(target_os = "linux")]
#[test]
fn primer_is_one_time_and_not_a_cargo_flag() {
    let p = Project::new("primer-plan");
    let name = p.0.join("check-copy");
    let s = name.to_str().unwrap();
    let basic = ["--no-deps", "--locked", "--offline", "--lib"];
    let old = p.plan(&basic);
    let with = [
        "--no-deps",
        "--prime-from-check",
        s,
        "--locked",
        "--offline",
        "--lib",
    ];
    let plan = p.plan(&with);
    assert_eq!(plan["check_primer"]["source"], s);
    assert_eq!(plan["check_primer"]["needed"], true);
    assert_eq!(plan["args"], old["args"]);
    assert_eq!(plan["output_dir"], old["output_dir"]);
    assert!(old["check_primer"].is_null());
    assert!(!p.0.join("seed").exists());
    fs::create_dir_all(plan["output_dir"].as_str().unwrap()).unwrap();
    let next = p.plan(&[
        "--no-deps",
        "--frozen",
        "--lib",
        &format!("--prime-from-check={s}"),
    ]);
    assert_eq!(next["output_dir"], old["output_dir"]);
    assert_eq!(next["check_primer"]["needed"], false);
}

#[cfg(target_os = "linux")]
#[test]
fn never_prime_under_an_aliased_target() {
    let p = Project::new("primer-alias");
    let source = p.0.join("private-check");
    fs::create_dir(&source).unwrap();
    std::os::unix::fs::symlink(&source, p.0.join("seed")).unwrap();
    let dest = p.plan(&["--no-deps", "--frozen"]);
    fs::create_dir_all(dest["output_dir"].as_str().unwrap()).unwrap();
    let out = p
        .command()
        .args(["--plan", "--no-deps", "--frozen", "--prime-from-check"])
        .arg(&source)
        .output()
        .unwrap();
    assert!(!out.status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn reject_configured_target_in_primer() {
    let p = Project::new("primer-config");
    let run = || {
        let mut c = p.command();
        c.args(["--plan", "--no-deps", "--frozen", "--prime-from-check"])
            .arg(p.0.join("check"));
        c
    };
    let first = run().env("CARGO_BUILD_TARGET", "other").output().unwrap();
    assert!(!first.status.success());
    fs::create_dir(p.0.join(".cargo")).unwrap();
    p.write(".cargo/config.toml", "[build]\ntarget=['other']\n");
    assert!(!run().output().unwrap().status.success());
}

#[test]
fn forward_suffix_named_like_primer() {
    let p = Project::new("primer-tail");
    let plan = p.plan(&["--no-deps", "--", "--prime-from-check", "source"]);
    assert!(plan["check_primer"].is_null());
    let args = plan["args"].as_array().unwrap();
    assert_eq!(args[args.len() - 2], "--prime-from-check");
    assert_eq!(args.last().unwrap(), "source");
}

#[test]
fn primer_rejects_overlap_and_unlocked_inputs() {
    let p = Project::new("primer-bad");
    let src = p.0.join("old");
    let valid = src.to_str().unwrap();
    let overlap = p.0.join("seed");
    let overlap = overlap.to_str().unwrap();
    for args in [
        vec!["--prime-from-check"],
        vec!["--prime-from-check", "--no-deps", "--frozen"],
        vec!["--prime-from-check", "relative", "--no-deps", "--frozen"],
        vec!["--prime-from-check", "/", "--no-deps", "--frozen"],
        vec!["--prime-from-check", overlap, "--no-deps", "--frozen"],
        vec!["--prime-from-check", valid, "--locked", "--offline"],
        vec!["--prime-from-check", valid, "--no-deps", "--locked"],
        vec![
            "--prime-from-check",
            valid,
            "--no-deps",
            "--offline",
            "--",
            "--locked",
        ],
        vec![
            "--prime-from-check",
            valid,
            "--no-deps",
            "--frozen",
            "--target=x86_64-unknown-linux-gnu",
        ],
        vec![
            "--prime-from-check",
            valid,
            "--no-deps",
            "--frozen",
            "--prime-from-check",
            valid,
        ],
    ] {
        let o = p.command().arg("--plan").args(&args).output().unwrap();
        assert!(!o.status.success() && o.stdout.is_empty(), "{args:?}");
    }
    assert!(!p.0.join("seed").exists());
}

#[cfg(target_os = "linux")]
#[test]
fn absent_seed_never_falls_through() {
    let p = Project::new("primer-absent");
    let cmd = p
        .command()
        .args(["--no-deps", "--frozen", "--prime-from-check"])
        .arg(p.0.join("absent"))
        .output()
        .unwrap();
    assert!(!cmd.status.success());
    assert!(String::from_utf8_lossy(&cmd.stderr).contains("primer"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn verification_preserves_all_targets_and_the_exact_lint_suffix() {
    let p = Project::new("representative");
    let input = "--no-deps --locked --offline -p host-node -p host-home --lib --test native_wake --test all --message-format=short -- --cap-lints warn";
    let a: Vec<_> = input.split_whitespace().collect();
    let plan = p.plan(&a);
    let other = p.plan(&[&["--preset", "workspace"][..], &a].concat());
    assert_eq!(plan, other);
    assert_eq!(plan["mode"], "clippy");
    assert_eq!(plan["profile"], "dev");
    assert_eq!(plan["production"], false);
    assert_eq!(plan["no_deps"], true);
    assert!(plan["binary"].is_null() && plan["prepare_args"].as_array().unwrap().is_empty());
    let args = plan["args"].as_array().unwrap();
    assert_eq!(args[0], "clippy");
    assert_eq!(args[1], "--target-dir");
    let dest =
        p.0.join("seed/blink-clippy")
            .join(plan["cache_scope"].as_str().unwrap());
    for field in [
        &args[2],
        &plan["output_dir"],
        &plan["env"]["CARGO_TARGET_DIR"],
        &plan["env"]["CARGO_BUILD_BUILD_DIR"],
    ] {
        assert_eq!(field, dest.to_str().unwrap());
    }
    let mut forwarded = vec![];
    let mut j = 3;
    while j < args.len() {
        if args[j] == "--jobs" {
            j += 2;
            continue;
        }
        forwarded.push(args[j].as_str().unwrap());
        j += 1;
    }
    assert_eq!(forwarded, a);
    assert!(!dest.exists());
    assert!(!p.0.join("intermediates").exists());
}
#[test]
fn plain_clippy_preserves_defaults_and_cargo_lock_policy() {
    let p = Project::new("default");
    p.write("Cargo.toml", "[workspace]\nmembers=[]\n");
    fs::create_dir_all(p.0.join("hosts/home")).unwrap();
    p.write("hosts/home/Cargo.toml", "[package]\nname='host-home'\n");
    let plan = p.plan(&[]);
    assert_eq!(plan["no_deps"], false);
    for arg in [
        "--locked",
        "--frozen",
        "--no-deps",
        "-p",
        "--lib",
        "--bin",
        "--workspace",
        "--profile",
        "--config",
    ] {
        assert!(
            !plan["args"].as_array().unwrap().iter().any(|x| x == arg),
            "{arg}"
        );
    }
}

#[test]
fn follows_cargo_target_precedence_and_separate_build_directory() {
    let p = Project::new("paths");
    fs::create_dir(p.0.join(".cargo")).unwrap();
    p.write(
        ".cargo/config.toml",
        "[build]\ntarget-dir='from-config'\nbuild-dir='third-output'\n",
    );
    let a = p.plan(&["--target-dir", "a b", "--no-deps"]);
    assert_eq!(
        a["output_dir"],
        p.0.join("a b/blink-clippy")
            .join(a["cache_scope"].as_str().unwrap())
            .to_str()
            .unwrap()
    );
    assert_eq!(a, p.plan(&["--target-dir=a b", "--no-deps"]));
    let b = Project::checked(
        p.command()
            .arg("--plan")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CARGO_BUILD_TARGET_DIR"),
        0,
    );
    let plan: Value = serde_json::from_slice(&b.stdout).unwrap();
    assert_eq!(
        plan["output_dir"],
        p.0.join("from-config/blink-clippy")
            .join(plan["cache_scope"].as_str().unwrap())
            .to_str()
            .unwrap()
    );
    assert_eq!(plan["env"]["CARGO_BUILD_BUILD_DIR"], plan["output_dir"]);
    assert!(!p.0.join("third-output").exists());
}
#[test]
fn jobs_and_lint_arguments_are_separate() {
    let p = Project::new("jobs");
    let plan = p.plan(&[
        "-qj1",
        "--frozen",
        "-plint_demo",
        "--lib",
        "--",
        "--cap-lints",
        "warn",
        "--jobs",
        "7",
        "--plan",
        "--preset",
        "test",
        "-Dwarnings",
    ]);
    let v = plan["args"].as_array().unwrap();
    let split = v.iter().position(|x| x == "--").unwrap();
    assert_eq!(plan["jobs"]["effective"], 1);
    assert_eq!(v[split - 1], "1");
    assert_eq!(v[split - 2], "--jobs");
    assert_eq!(v[split - 3], "--lib");
    assert_eq!(v[split - 4], "-plint_demo");
    assert_eq!(v[split - 5], "--frozen");
    assert_eq!(v[split - 6], "-q");
    assert_eq!(
        v[split + 1..],
        [
            "--cap-lints",
            "warn",
            "--jobs",
            "7",
            "--plan",
            "--preset",
            "test",
            "-Dwarnings"
        ]
    );
    let out = Project::checked(
        p.command()
            .env("BLINK_MEMORY_MIB", "4000")
            .args(["--plan", "-j24"]),
        0,
    );
    let cap: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(cap["jobs"]["limited"] == true && cap["jobs"]["effective"].as_u64().unwrap() <= 2);
}

#[test]
fn unsupported_or_ambiguous_options_fail_before_cargo() {
    let p = Project::new("refusals");
    for raw in [
        "--fix",
        "--allow-dirty",
        "--allow-staged",
        "--release",
        "-qr",
        "--profile=release",
        "--edit",
        "--strip",
        "--linker mold",
        "--balanced",
        "--once",
        "--preset test",
        "--preset workspace --profiles custom.toml",
        "--config build.build-dir='dev'",
        "--config=path",
        "--build-dir shared",
        "-Zunstable-options",
        "--target-dir",
        "--target-dir=",
        "--target-dir {workspace-root}",
        "--target-dir a --target-dir=b",
        "--target-dir --fix",
        "--test --test x",
        "-j0",
        "-j1 --jobs=5",
        "--manifest-path=a --manifest-path b",
        "--future-unknown",
        "--for-tests",
        "--with-app",
        "--align-tests",
        "--stage package",
    ] {
        let result = Project::checked(
            p.command()
                .arg("--plan")
                .args(raw.split_ascii_whitespace())
                .env("CARGO", "unused-blink-cargo-sentinel"),
            2,
        );
        assert!(result.stdout.is_empty(), "{raw}");
        assert!(
            !String::from_utf8_lossy(&result.stderr).contains("could not start"),
            "{raw}"
        );
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn same_working_directory_new_nearest_manifest() {
    let p = Project::new("implicit");
    p.write(
        "Cargo.toml",
        "[workspace]\nmembers=['a','b']\ndefault-members=['a']\n",
    );
    fs::create_dir(p.0.join("b")).unwrap();
    p.write("b/Cargo.toml", "[package]\nname='b'\nversion='0.0.0'\n");
    let scope = || {
        let out = Project::checked(
            p.command()
                .current_dir(p.0.join("b"))
                .args(["--plan", "--no-deps"]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let one = scope();
    fs::remove_file(p.0.join("b/Cargo.toml")).unwrap();
    assert_ne!(one, scope());
}

#[test]
fn opaque_settings_respect_the_known_ceiling() {
    let p = Project::new("budget");
    fs::create_dir(p.0.join(".cargo")).unwrap();
    p.write(".cargo/config.toml", "include=['missing.toml']\n");
    let env = Project::checked(
        p.command()
            .arg("--plan")
            .env("BLINK_MEMORY_MIB", "4000")
            .env("CARGO_BUILD_JOBS", "24"),
        0,
    );
    let v: Value = serde_json::from_slice(&env.stdout).unwrap();
    assert_eq!(v["jobs"]["source"], "CARGO_BUILD_JOBS");
    assert!(v["jobs"]["effective"].as_u64().unwrap() <= 2);
    let other = Project::checked(p.command().arg("--plan").env_remove("CARGO_BUILD_JOBS"), 0);
    let v: Value = serde_json::from_slice(&other.stdout).unwrap();
    assert_eq!(v["jobs"]["source"], "opaque-config");
    assert_eq!(v["jobs"]["effective"], 1);
    assert_eq!(v["args"].as_array().unwrap().last().unwrap(), "1");
}

#[test]
fn legacy_no_deps_is_visible() {
    let p = Project::new("legacy");
    let original = p.plan(&["--lib"]);
    let next = p.plan(&["--lib", "--", "--no-deps"]);
    assert_eq!(next["no_deps"], true);
    assert_ne!(original["cache_scope"], next["cache_scope"]);
}

#[test]
fn selection_changes_have_distinct_roots() {
    let p = Project::new("selections");
    let reference = p.plan(&["--no-deps", "-p", "client", "--lib"]);
    let cases = &[
        "--no-deps -p helper --lib",
        "--no-deps -p client -p helper --lib",
        "--no-deps -p client --tests",
        "--no-deps -p client --lib --features extra",
        "-p client --lib",
        "--workspace --lib",
        "--workspace --exclude client",
        "--workspace --exclude helper",
        "--workspace --lib --no-deps",
        "--no-deps -p client --test trial",
        "--no-deps -p client --test unit",
    ];
    let mut dirs = std::collections::BTreeSet::new();
    dirs.insert(reference["output_dir"].as_str().unwrap().to_owned());
    for case in cases {
        let r = p.plan(&case.split_ascii_whitespace().collect::<Vec<_>>());
        assert!(
            dirs.insert(r["output_dir"].as_str().unwrap().to_owned()),
            "{case}"
        );
        assert!(r["cache_scope"].as_str().unwrap().starts_with("v2-"));
        assert!(r["cache_scope"].as_str().unwrap().len() == 67);
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn reuse_selection_when_presentation_or_jobs_change() {
    let p = Project::new("styles");
    let a = p.plan(&[
        "--no-deps",
        "--lib",
        "--message-format=short",
        "--color",
        "never",
        "-j1",
        "--",
        "--cap-lints",
        "warn",
    ]);
    let b = p.plan(&[
        "--no-deps",
        "--offline",
        "--locked",
        "--lib",
        "--message-format",
        "json",
        "-j2",
        "--",
        "--cap-lints",
        "warn",
    ]);
    assert_eq!(a["cache_scope"], b["cache_scope"]);
    assert_eq!(a["output_dir"], b["output_dir"]);
}

#[test]
fn default_members_and_working_directory_matter() {
    let p = Project::new("members");
    let a = p.plan(&["--no-deps"]);
    p.write("Cargo.toml", "[workspace]\nmembers=['member']\n");
    let b = p.plan(&["--no-deps"]);
    assert_ne!(a["cache_scope"], b["cache_scope"]);
    fs::create_dir(p.0.join("member")).unwrap();
    p.write(
        "member/Cargo.toml",
        "[package]\nname='sub'\nversion='0.1.0'\n",
    );
    let out = Project::checked(
        p.command()
            .current_dir(p.0.join("member"))
            .args(["--plan", "--no-deps"]),
        0,
    );
    let c: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_ne!(b["output_dir"], c["output_dir"]);
}

#[cfg(unix)]
#[test]
fn refuse_selection_alias() {
    let p = Project::new("leaf");
    let plan = p.plan(&["--no-deps"]);
    fs::create_dir_all(p.0.join("seed/blink-clippy")).unwrap();
    std::os::unix::fs::symlink(p.0.join("seed"), plan["output_dir"].as_str().unwrap()).unwrap();
    Project::checked(p.command().args(["--plan", "--no-deps"]), 2);
}

#[cfg(unix)]
#[test]
fn refuse_target_alias() {
    let p = Project::new("link");
    fs::create_dir(p.0.join("seed")).unwrap();
    std::os::unix::fs::symlink(p.0.join("seed"), p.0.join("seed/blink-clippy")).unwrap();
    Project::checked(p.command().args(["--plan", "--workspace"]), 2);
}

#[cfg(unix)]
#[test]
fn executes_once_and_preserves_nonzero_exit_and_streams() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new("exit");
    let file = p.0.join("cargo-sentinel");
    p.write(
        "cargo-sentinel",
        r#"#!/bin/sh
set -eu
test "$1" = clippy
test "$RUSTC_WRAPPER" = blink-test-required
test "$ENGINE_CHECK_COMPILE" = quick
test "$2" = --target-dir
test "$3" = "$CARGO_BUILD_BUILD_DIR"
test "$3" = "$CARGO_TARGET_DIR"
case "$3" in "$PWD/seed/blink-clippy/v2-"*) ;; *) exit 64 ;; esac
test "$4" = --no-deps
test "$5" = --locked
test "$6" = --jobs
test "$7" = 1
test "$8" = --
test "$9" = --cap-lints
test "${10}" = warn
test "$#" = 10
printf x >> called
printf stdout
printf stderr >&2
exit 73
"#,
    );
    fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
    let out = Project::checked(
        p.command()
            .env("CARGO", &file)
            .env("RUSTC_WRAPPER", "blink-test-required")
            .env("ENGINE_CHECK_COMPILE", "quick")
            .args([
                "--preset",
                "workspace",
                "--no-deps",
                "--locked",
                "-j1",
                "--",
                "--cap-lints",
                "warn",
            ]),
        73,
    );
    assert_eq!(out.stdout, b"stdout");
    assert_eq!(out.stderr, b"stderr");
    assert_eq!(fs::read(p.0.join("called")).unwrap(), b"x");
}

#[test]
fn partial_globs_watch_member_lints_and_ignore_metadata() {
    let p = Project::new("partial-glob");
    p.write("Cargo.toml", "[workspace]\nmembers=['crates/pack-*']\n");
    for name in ["pack-user", "driver"] {
        fs::create_dir_all(p.0.join("crates").join(name)).unwrap();
        p.write(
            &format!("crates/{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\n"),
        );
    }
    let key = || p.plan(&["--no-deps", "-p", "pack-user"])["cache_scope"].clone();
    let initial = key();
    p.write(
        "crates/driver/clippy.toml",
        "too-many-arguments-threshold=3\n",
    );
    assert_eq!(initial, key());
    let manifest = "crates/pack-user/Cargo.toml";
    let pkg = "[package]\nname='pack-user'\nversion='0.1.0'\n";
    p.write(manifest, &format!("{pkg}description='docs'\n"));
    assert_eq!(initial, key());
    p.write(manifest, &format!("{pkg}[lints.clippy]\neq_op='warn'\n"));
    let warning = key();
    assert_ne!(initial, warning);
    p.write(manifest, &format!("{pkg}[lints.clippy]\neq_op='deny'\n"));
    assert_ne!(warning, key());
}

#[test]
fn multiple_wildcards_watch_leaves_and_parents() {
    let p = Project::new("nested-glob");
    p.write(
        "Cargo.toml",
        "[workspace]\nmembers=['groups/*/plugins/*','fixed']\n",
    );
    for (folder, name) in [("groups/mail/plugins/send", "send"), ("fixed", "fixed")] {
        fs::create_dir_all(p.0.join(folder)).unwrap();
        p.write(
            &format!("{folder}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\n"),
        );
    }
    let key = || p.plan(&["--workspace", "--no-deps"])["cache_scope"].clone();
    let initial = key();
    for file in [
        "groups/mail/plugins/send/.clippy.toml",
        "groups/mail/clippy.toml",
        "fixed/.clippy.toml",
    ] {
        p.write(file, "too-many-arguments-threshold=3\n");
        assert_ne!(initial, key(), "{file}");
        fs::remove_file(p.0.join(file)).unwrap();
        assert_eq!(initial, key(), "{file}");
    }
    fs::create_dir_all(p.0.join("groups/chat/plugins/text")).unwrap();
    p.write(
        "groups/chat/plugins/text/Cargo.toml",
        "[package]\nname='text'\nversion='0.1.0'\n",
    );
    assert_ne!(initial, key());
}

#[test]
fn recursive_glob_handles_zero_and_many_directories() {
    let p = Project::new("deep-glob");
    p.write("Cargo.toml", "[workspace]\nmembers=['groups/**/mod-*']\n");
    for (folder, name) in [
        ("groups/mod-top", "mod-top"),
        ("groups/a/b/mod-deep", "mod-deep"),
        ("groups/target/debug/mod-build", "mod-build"),
    ] {
        fs::create_dir_all(p.0.join(folder)).unwrap();
        p.write(
            &format!("{folder}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.1.0'\n"),
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("../..", p.0.join("groups/a/b/loop")).unwrap();
    let key = || p.plan(&["--workspace", "--no-deps"])["cache_scope"].clone();
    let initial = key();
    p.write(
        "groups/target/debug/mod-build/.clippy.toml",
        "too-many-arguments-threshold=3\n",
    );
    assert_ne!(initial, key());
    fs::remove_file(p.0.join("groups/target/debug/mod-build/.clippy.toml")).unwrap();
    assert_eq!(initial, key());
    p.write(
        "groups/mod-top/clippy.toml",
        "too-many-arguments-threshold=3\n",
    );
    let after = key();
    assert_ne!(initial, after);
    p.write(
        "groups/a/b/mod-deep/clippy.toml",
        "too-many-arguments-threshold=3\n",
    );
    assert_ne!(after, key());
}

#[cfg(target_os = "linux")]
mod snapshots {
    use super::*;
    const LOCKED: &[&str] = &["--no-deps", "--locked", "--offline", "--lib"];

    #[test]
    fn snapshot_scans_share_the_effective_job_grant() {
        let p = Project::new("snapshot-grant");
        let out = Project::new("snapshot-grant-output");
        p.write("Cargo.lock", "version = 4\n");
        out.write("config.toml", "[build]\njobs = 4\n");
        let dest = out.0.join("lint");
        for (env, cli, budget, source, max) in [
            (None, None, "7168", "cargo-config", 4),
            (Some("3"), None, "7168", "CARGO_BUILD_JOBS", 3),
            (Some("1"), None, "7168", "CARGO_BUILD_JOBS", 1),
            (None, Some("-j12"), "4096", "cli", 2),
            (Some("12"), None, "2048", "CARGO_BUILD_JOBS", 1),
            (Some("12"), Some("-j1"), "7168", "cli", 1),
        ] {
            let plan = |record| {
                let mut cmd = p.command();
                cmd.env("CARGO_HOME", &out.0)
                    .env_remove("CARGO_BUILD_JOBS")
                    .env("BLINK_MEMORY_MIB", budget)
                    .args(["--plan", "--target-dir"])
                    .arg(&dest)
                    .args(LOCKED)
                    .args(cli);
                if let Some(value) = env {
                    cmd.env("CARGO_BUILD_JOBS", value);
                }
                if record {
                    cmd.arg("--record-lint");
                }
                cmd.args(["--", "-Dwarnings"]);
                let packet = Project::checked(&mut cmd, 0);
                serde_json::from_slice::<Value>(&packet.stdout).unwrap()
            };
            let ordinary = plan(false);
            let snapshot = plan(true);
            assert!(ordinary["lint_snapshot"].is_null());
            for field in ["jobs", "args", "output_dir", "env", "cache_scope"] {
                assert_eq!(snapshot[field], ordinary[field]);
            }
            assert_eq!(snapshot["jobs"]["source"], source);
            let effective = snapshot["jobs"]["effective"].as_u64().unwrap();
            let cpus = snapshot["limits"]["cpu"].as_u64().unwrap();
            assert!((1..=max).contains(&effective));
            assert_eq!(
                snapshot["lint_snapshot"]["scan_workers"],
                effective.min(cpus).min(4)
            );
            if cli.is_none() && snapshot["jobs"]["limited"] == false {
                assert!(
                    !snapshot["args"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|arg| arg == "--jobs")
                );
            }
        }
        assert!(!dest.exists());
    }

    #[test]
    fn only_the_snapshot_helper_receives_the_worker_count() {
        use std::os::unix::fs::PermissionsExt;
        let p = Project::new("snapshot-argv");
        let out = Project::new("snapshot-argv-stubs");
        p.write("Cargo.lock", "version = 4\n");
        out.write("config.toml", "[build]\njobs = 4\n");
        out.write(
            "python3",
            r#"#!/bin/sh
set -eu
test "$1" = -I
test "$2" = -B
test "$3" = -c
test "$5" = "$EXPECTED_WORKERS"
mode=$6
test "$9" = "$CARGO"
target=${10}
shift 10
test "$1" = clippy
test "$2" = --target-dir
test "$3" = "$target"
printf '%s\n' "$@" > "$TRACE/$mode"
case "$mode" in
  start) printf '%064d\n' 0 ;;
  finish) printf 'saved\n' ;;
  restore|delta) printf 'miss\n' ;;
  *) exit 48 ;;
esac
"#,
        );
        out.write(
            "cargo-stub",
            r#"#!/bin/sh
set -eu
printf '%s\n' "$@" > "$TRACE/cargo-call"
"#,
        );
        for name in ["python3", "cargo-stub"] {
            fs::set_permissions(out.0.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let dest = out.0.join("new");
        let receipt = out
            .0
            .join("donor/blink-clippy")
            .join(format!("{}.blink", "a".repeat(64)));
        for (option, phases) in [
            ("--record-lint", &["start", "finish"][..]),
            ("--prime-from-lint", &["restore"][..]),
            ("--prime-from-base", &["delta"][..]),
        ] {
            let command = || {
                let mut cmd = p.command();
                cmd.env("PATH", &out.0)
                    .env("CARGO_HOME", &out.0)
                    .env("TRACE", &out.0)
                    .env("CARGO", out.0.join("cargo-stub"))
                    .env_remove("CARGO_BUILD_JOBS")
                    .env("BLINK_MEMORY_MIB", "7168")
                    .arg("--target-dir")
                    .arg(&dest)
                    .arg(option);
                if option != "--record-lint" {
                    cmd.arg(&receipt);
                }
                cmd.args(LOCKED);
                cmd
            };
            let lint = ["--", "-Dwarnings"];
            let packet = Project::checked(command().arg("--plan").args(lint), 0);
            let plan: Value = serde_json::from_slice(&packet.stdout).unwrap();
            let workers = plan["lint_snapshot"]["scan_workers"].as_u64().unwrap();
            assert!((1..=4).contains(&workers));
            let actual = Project::checked(
                command()
                    .env("EXPECTED_WORKERS", workers.to_string())
                    .args(lint),
                0,
            );
            assert!(actual.stdout.is_empty());
            assert!(actual.stderr.is_empty());
            let mut expected = vec![
                "clippy",
                "--target-dir",
                plan["output_dir"].as_str().unwrap(),
            ];
            expected.extend_from_slice(LOCKED);
            let jobs = plan["jobs"]["effective"].as_u64().unwrap().to_string();
            if plan["jobs"]["limited"] == true {
                expected.extend(["--jobs", jobs.as_str()]);
            }
            expected.extend(lint);
            for trace in phases.iter().copied().chain(["cargo-call"]) {
                let path = out.0.join(trace);
                let argv = fs::read_to_string(&path).unwrap();
                assert_eq!(argv.lines().collect::<Vec<_>>(), expected);
                fs::remove_file(path).unwrap();
            }
        }
        assert!(!dest.exists());
    }

    #[test]
    fn outside_a_quiet_checkout_only() {
        let p = Project::new("snapshot-source");
        let out = Project::new("snapshot-dest");
        p.write("Cargo.lock", "version = 4\n");
        Project::checked(
            p.command().args(LOCKED).args(["--plan", "--record-lint"]),
            2,
        );
        let dest = out.0.join("new-base");
        let args = [
            &[
                "--plan",
                "--record-lint",
                "--target-dir",
                dest.to_str().unwrap(),
            ][..],
            LOCKED,
        ]
        .concat();
        let result = Project::checked(p.command().args(args), 0);
        let plan: Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(plan["lint_snapshot"]["action"], "record");
        assert_eq!(plan["lint_snapshot"]["requires_success"], true);
        assert!(
            !plan["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a == "--record-lint")
        );
        assert!(!dest.exists());
        fs::create_dir_all(plan["output_dir"].as_str().unwrap()).unwrap();
        Project::checked(
            p.command()
                .args(LOCKED)
                .args(["--plan", "--record-lint", "--target-dir"])
                .arg(dest),
            2,
        );
    }

    #[test]
    fn receipts_have_one_exact_origin() {
        let p = Project::new("snapshot-select");
        let out = Project::new("snapshot-private");
        p.write("Cargo.lock", "version = 4\n");
        let dest = out.0.join("new");
        let seed = out
            .0
            .join("donor/blink-clippy")
            .join(format!("{}.blink", "a".repeat(64)));
        let args = [
            "--no-deps",
            "--frozen",
            "--lib",
            "--target-dir",
            dest.to_str().unwrap(),
            "--prime-from-lint",
            seed.to_str().unwrap(),
        ];
        let plan = p.plan(&args);
        assert_eq!(plan["lint_snapshot"]["action"], "restore");
        assert_eq!(plan["lint_snapshot"]["receipt"], seed.to_str().unwrap());
        assert_eq!(
            plan["cache_scope"],
            p.plan(&["--no-deps", "--lib"])["cache_scope"]
        );
        assert!(!dest.exists());
        for bad in [
            "--record-lint",
            "--prime-from-lint",
            "--prime-from-lint=/other",
        ] {
            Project::checked(p.command().arg("--plan").args(args).arg(bad), 2);
        }
        Project::checked(
            p.command()
                .args(LOCKED)
                .arg("--plan")
                .arg("--target-dir")
                .arg(out.0.join("donor"))
                .arg("--prime-from-lint")
                .arg(seed),
            2,
        );
    }

    #[test]
    fn base_receipt_is_explicit_and_keeps_the_cargo_invocation() {
        let p = Project::new("base-source");
        let out = Project::new("base-target");
        p.write("Cargo.lock", "version = 4\n");
        let dest = out.0.join("new");
        let check = out.0.join("check");
        let seed = out
            .0
            .join("donor/blink-clippy")
            .join(format!("{}.blink", "a".repeat(64)));
        let pin = seed.to_str().unwrap();
        let target = ["--target-dir", dest.to_str().unwrap()];
        let plan = |extra: &[&str]| p.plan(&[LOCKED, &target, extra].concat());
        let plain = plan(&[]);
        let delta = plan(&["--prime-from-base", pin]);
        let fallback = plan(&[
            "--prime-from-check",
            check.to_str().unwrap(),
            &format!("--prime-from-base={pin}"),
        ]);
        let snapshot = &delta["lint_snapshot"];
        assert_eq!(snapshot["action"], "delta");
        assert_eq!(snapshot["receipt"], pin);
        assert_eq!(snapshot["new_selection"], true);
        assert_eq!(snapshot["checked_at_runtime"], true);
        assert_eq!(&fallback["lint_snapshot"], snapshot);
        assert_eq!(fallback["check_primer"]["needed"], true);
        assert!(delta["check_primer"].is_null());
        for field in ["args", "cache_scope", "output_dir"] {
            assert_eq!(delta[field], plain[field]);
            assert_eq!(fallback[field], plain[field]);
        }
        let exact = plan(&["--prime-from-lint", pin]);
        let record = plan(&["--record-lint"]);
        let requires = |v: &Value| {
            v["lint_snapshot"]["requires"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r == "complete-cargo-input-tracking")
        };
        assert!(requires(&delta) && !requires(&exact) && !requires(&record));
        assert!(!dest.exists() && !seed.exists() && !check.exists());
    }

    #[test]
    fn base_receipt_rejects_conflicts_and_unsafe_paths() {
        let p = Project::new("base-conflicts");
        let out = Project::new("base-private");
        p.write("Cargo.lock", "version = 4\n");
        let dest = out.0.join("new");
        let file = format!("{}.blink", "a".repeat(64));
        let seed = out.0.join("donor/blink-clippy").join(&file);
        let pin = seed.to_str().unwrap();
        let target = ["--target-dir", dest.to_str().unwrap()];
        let base = ["--prime-from-base", pin];
        let reject = |flags: &[&str]| {
            Project::checked(
                p.command()
                    .arg("--plan")
                    .args(target)
                    .args(LOCKED)
                    .args(flags),
                2,
            );
        };
        let valid = p.plan(&[LOCKED, &target, &base].concat());
        for other in [
            "--record-lint",
            &format!("--prime-from-lint={pin}"),
            &format!("--prime-from-base={pin}"),
        ] {
            reject(&["--prime-from-base", pin, other]);
            reject(&[other, "--prime-from-base", pin]);
        }
        reject(&["--prime-from-base"]);
        reject(&["--prime-from-base", pin, "--manifest-path=Cargo.toml"]);
        for path in [
            PathBuf::from("blink-clippy").join(&file),
            out.0.join("donor/blink-clippy/short.blink"),
            p.0.join("blink-clippy").join(&file),
            dest.join("blink-clippy").join(&file),
        ] {
            reject(&["--prime-from-base", path.to_str().unwrap()]);
        }
        assert!(!dest.exists());
        fs::create_dir_all(valid["output_dir"].as_str().unwrap()).unwrap();
        reject(&base);
    }

    #[test]
    fn requires_locked_local_job() {
        let p = Project::new("snapshot-policy");
        let out = Project::new("snapshot-options");
        p.write("Cargo.lock", "version = 4\n");
        for bad in [
            &["--locked", "--offline"][..],
            &["--no-deps", "--locked"],
            &["--no-deps", "--offline"],
            &[
                "--no-deps",
                "--frozen",
                "--target",
                "x86_64-unknown-linux-gnu",
            ],
            &["--no-deps", "--frozen", "--manifest-path", "Cargo.toml"],
        ] {
            Project::checked(
                p.command()
                    .args(["--plan", "--record-lint", "--target-dir"])
                    .arg(&out.0)
                    .args(bad),
                2,
            );
        }
        for bad in ["not-absolute", "/tmp/a.blink", "/tmp/blink-clippy/file.txt"] {
            Project::checked(
                p.command()
                    .args(LOCKED)
                    .arg("--target-dir")
                    .arg(&out.0)
                    .args(["--plan", "--prime-from-lint", bad]),
                2,
            );
        }
    }

    #[test]
    fn suffix_does_not_publish_a_receipt() {
        let p = Project::new("snapshot-args");
        let a = p.plan(&["--no-deps", "--", "--record-lint", "--prime-from-lint"]);
        assert!(a["lint_snapshot"].is_null());
        let args = a["args"].as_array().unwrap();
        assert_eq!(args[args.len() - 1], "--prime-from-lint");
    }
}

#[test]
fn base_receipt_after_separator_is_a_lint_argument() {
    let p = Project::new("base-suffix");
    let plan = p.plan(&["--no-deps", "--", "--prime-from-base", "file"]);
    assert!(plan["lint_snapshot"].is_null());
    let args = plan["args"].as_array().unwrap();
    assert_eq!(args[args.len() - 2], "--prime-from-base");
    assert_eq!(args.last().unwrap(), "file");
}

#[test]
fn explicit_dev_lints_the_same_packages_in_a_separate_profile() {
    let p = Project::new("lint-profile");
    let policy = [
        "--no-deps",
        "--locked",
        "--offline",
        "-p",
        "lint_demo",
        "--lib",
        "--",
        "-D",
        "warnings",
    ];
    let normal = p.plan(&policy);
    let named = p.plan(&[&["--preset", "workspace"][..], &policy].concat());
    assert_eq!(normal["cache_scope"], named["cache_scope"]);
    assert_eq!(normal["profile"], "dev");
    assert_eq!(normal["advisory_profile"], false);
    let quick = p.plan(&[&["--preset", "dev"][..], &policy].concat());
    assert_eq!(quick["preset"], "dev");
    assert_eq!(quick["profile"], "blink");
    assert_eq!(quick["advisory_profile"], true);
    assert_ne!(normal["cache_scope"], quick["cache_scope"]);
    let args = quick["args"].as_array().unwrap();
    let fields = args.iter().map(|q| q.as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(&fields[..2], &["clippy", "--target-dir"]);
    assert_eq!(&fields[fields.len() - 3..], &["--", "-D", "warnings"]);
    assert!(fields.windows(2).any(|s| s == ["--profile", "blink"]));
    assert!(fields.contains(&r#"profile.blink.package."*".opt-level=0"#));
    assert!(fields.windows(2).any(|s| s == ["-p", "lint_demo"]));
    assert!(!fields.contains(&"--release"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn snapshots_and_check_primers_can_be_planned_independently() {
    let p = Project::new("lint-profiles-clean");
    let out = Project::new("lint-profiles-dir");
    let check = out.0.join("from");
    let target = out.0.join("to");
    p.write("Cargo.lock", "version = 4\n");
    if cfg!(target_os = "linux") {
        let plan = p.plan(&[
            "--no-deps",
            "--locked",
            "--offline",
            "--record-lint",
            "--prime-from-check",
            check.to_str().unwrap(),
            "--target-dir",
            target.to_str().unwrap(),
            "--preset",
            "dev",
        ]);
        assert_eq!(plan["lint_snapshot"]["action"], "record");
        assert_eq!(plan["check_primer"]["needed"], true);
        assert_eq!(plan["profile"], "blink");
        assert!(!target.exists());
        assert!(!check.exists());
    }
}

#[test]
fn cargo_env_relative_clippy_policy_and_legacy_precedence() {
    let p = Project::new("cargo-env-policy");
    for dir in [".cargo", "rules", "other"] {
        fs::create_dir(p.0.join(dir)).unwrap();
    }
    let key = || {
        let o = Project::checked(
            p.command()
                .env_remove("CLIPPY_CONF_DIR")
                .args(["--plan", "--no-deps", "--lib"]),
            0,
        );
        assert!(!String::from_utf8_lossy(&o.stdout).contains("rules"));
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["cache_scope"].clone()
    };
    let plain = key();
    let config = "[env]\nCLIPPY_CONF_DIR={value='rules', relative=true}\n";
    p.write(".cargo/config.toml", config);
    let missing = key();
    assert_ne!(plain, missing);
    p.write(
        "rules/clippy.toml",
        "disallowed-methods=['std::process::abort']\n",
    );
    let rule = key();
    assert_ne!(missing, rule);
    p.write(".cargo/config", "[env]\nCLIPPY_CONF_DIR='other'\n");
    let legacy = key();
    assert_ne!(legacy, rule);
    p.write(
        "rules/clippy.toml",
        "disallowed-methods=['std::process::exit']\n",
    );
    assert_eq!(legacy, key());
    p.write("other/.clippy.toml", "too-many-arguments-threshold=6\n");
    assert_ne!(legacy, key());
    fs::remove_file(p.0.join(".cargo/config")).unwrap();
    assert_ne!(rule, key());
    fs::remove_file(p.0.join("rules/clippy.toml")).unwrap();
    assert_eq!(missing, key());
    assert!(!p.0.join("seed").exists());
}

#[test]
fn cargo_home_clippy_policy_tracks_force_and_external_files() {
    let p = Project::new("cargo-home-policy");
    for dir in ["cargo", "forced", "ambient"] {
        fs::create_dir(p.0.join(dir)).unwrap();
    }
    let key = || {
        let o = Project::checked(
            p.command()
                .env("CLIPPY_CONF_DIR", p.0.join("ambient"))
                .args(["--plan", "--no-deps"]),
            0,
        );
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["cache_scope"].clone()
    };
    let forced = p.0.join("forced");
    let path = forced.display();
    let configure = |force| {
        p.write(
            "cargo/config.toml",
            &format!("[env]\nCLIPPY_CONF_DIR={{value='{path}', force={force}}}\n"),
        );
    };
    configure(false);
    let prior = key();
    p.write("ambient/clippy.toml", "too-many-arguments-threshold=4\n");
    let inherited = key();
    assert_ne!(prior, inherited);
    configure(true);
    let override_key = key();
    assert_ne!(inherited, override_key);
    p.write("forced/.clippy.toml", "too-many-arguments-threshold=5\n");
    assert_ne!(override_key, key());
    assert!(!p.0.join("seed").exists());
}

#[test]
fn cargo_included_clippy_policy_and_unsupported_value() {
    let p = Project::new("included-cargo-policy");
    for dir in [".cargo", "rules"] {
        fs::create_dir(p.0.join(dir)).unwrap();
    }
    p.write(".cargo/config.toml", "include=['team.toml']\n");
    p.write(
        ".cargo/team.toml",
        "[env]\nCLIPPY_CONF_DIR={value='rules', relative=true}\n",
    );
    let key = || p.plan(&["--lib"])["cache_scope"].clone();
    let initial = key();
    p.write("rules/clippy.toml", "too-many-arguments-threshold=4\n");
    assert_ne!(initial, key());
    p.write(".cargo/team.toml", "[env]\nCLIPPY_CONF_DIR={value=5}\n");
    let out = Project::checked(p.command().args(["--plan", "--lib"]), 2);
    assert!(String::from_utf8_lossy(&out.stderr).contains("CLIPPY_CONF_DIR"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn legacy_dependencies_contribute_member_clippy_policy() {
    let p = Project::new("legacy-member");
    fs::create_dir_all(p.0.join("sample/src")).unwrap();
    p.write(
        "sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n",
    );
    p.write("sample/src/lib.rs", "pub fn x() {}\n");
    let key = || p.plan(&["--no-deps", "-p", "sample", "--lib"])["cache_scope"].clone();
    for spelling in [
        "dev-dependencies",
        "dev_dependencies",
        "build-dependencies",
        "build_dependencies",
        "target.'cfg(unix)'.dev_dependencies",
        "target.'cfg(unix)'.build_dependencies",
    ] {
        p.write(
            "Cargo.toml",
            &format!(
                "[package]\nname='client'\nversion='0.1.0'\nedition='2021'\n[workspace]\n[{spelling}]\nsample={{path='sample'}}\n"
            ),
        );
        let start = key();
        p.write(
            "sample/clippy.toml",
            "disallowed-methods=['std::process::abort']\n",
        );
        assert_ne!(start, key(), "{spelling}");
        fs::remove_file(p.0.join("sample/clippy.toml")).unwrap();
        assert_eq!(start, key(), "{spelling}");
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn explicit_sibling_workspace_contributes_member_and_root_policy() {
    let p = Project::new("sibling-workspace");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for dir in ["client/src", "graph/sample/src"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    let manifest = "[workspace]\nresolver='2'\nmembers=['../client','sample']\n";
    p.write("graph/Cargo.toml", manifest);
    p.write(
        "client/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\nedition='2021'\nworkspace='../graph'\n",
    );
    p.write("client/src/lib.rs", "pub fn x() {}\n");
    p.write(
        "graph/sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n",
    );
    p.write("graph/sample/src/lib.rs", "pub fn x() {}\n");
    let key = |explicit: bool| {
        let mut cmd = p.command();
        if explicit {
            cmd.args(["--manifest-path", "client/Cargo.toml"]);
        } else {
            cmd.current_dir(p.0.join("client/src"));
        }
        let out = Project::checked(
            cmd.args(["--plan", "--no-deps", "-p", "sample", "--lib"]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    for explicit in [false, true] {
        let initial = key(explicit);
        p.write(
            "graph/sample/.clippy.toml",
            "too-many-arguments-threshold=4\n",
        );
        let changed = key(explicit);
        assert_ne!(initial, changed);
        assert_eq!(changed, key(explicit));
        fs::remove_file(p.0.join("graph/sample/.clippy.toml")).unwrap();
        assert_eq!(initial, key(explicit));
        p.write(
            "graph/Cargo.toml",
            &format!("{manifest}\n[workspace.lints.clippy]\neq_op='deny'\n"),
        );
        assert_ne!(initial, key(explicit));
        p.write("graph/Cargo.toml", manifest);
        assert_eq!(initial, key(explicit));
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn invalid_workspace_links_stop_before_target_creation() {
    let p = Project::new("cyclic-workspace");
    fs::create_dir(p.0.join("second")).unwrap();
    p.write(
        "second/Cargo.toml",
        "[package]\nname='second'\nworkspace='..'\n",
    );
    for hint in [".", "second", "missing"] {
        p.write(
            "Cargo.toml",
            &format!("[package]\nname='first'\nversion='0.1.0'\nworkspace='{hint}'\n"),
        );
        let out = Project::checked(p.command().args(["--plan", "--no-deps", "--lib"]), 2);
        assert!(String::from_utf8_lossy(&out.stderr).contains("package.workspace"));
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn ordinary_glob_tracks_members_under_target_named_directory() {
    let p = Project::new("target-glob");
    p.write("Cargo.toml", "[workspace]\nmembers=['groups/*/*']\n");
    fs::create_dir_all(p.0.join("groups/target/sample/src")).unwrap();
    p.write(
        "groups/target/sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("groups/target/sample/src/lib.rs", "pub fn x() {}\n");
    let key = || p.plan(&["--no-deps", "-p", "sample"])["cache_scope"].clone();
    let empty = key();
    let file = "groups/target/sample/.clippy.toml";
    p.write(file, "too-many-arguments-threshold=4\n");
    assert_ne!(empty, key());
    fs::remove_file(p.0.join(file)).unwrap();
    assert_eq!(empty, key());
}

#[test]
fn external_members_can_introduce_internal_path_dependencies() {
    let p = Project::new("member-bridge");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for dir in ["graph/sample/src", "client/src"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write("graph/Cargo.toml", "[workspace]\nmembers=['../client']\n");
    p.write(
        "client/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\nworkspace='../graph'\n[dependencies]\nsample={path='../graph/sample'}\n",
    );
    p.write("client/src/lib.rs", "pub fn x() {}\n");
    p.write(
        "graph/sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("graph/sample/src/lib.rs", "pub fn x() {}\n");
    let key = || {
        let out = Project::checked(
            p.command().current_dir(p.0.join("graph")).args([
                "--plan",
                "--no-deps",
                "-p",
                "sample",
            ]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let original = key();
    let file = "graph/sample/clippy.toml";
    p.write(file, "too-many-arguments-threshold=4\n");
    assert_ne!(original, key());
    fs::remove_file(p.0.join(file)).unwrap();
    assert_eq!(original, key());
    p.write(
        "client/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\nworkspace='../graph'\n[dependencies]\nsample={path='../graph/sample'}\n[lints.clippy]\neq_op='deny'\n",
    );
    assert_ne!(original, key());
}

#[test]
fn sibling_members_by_explicit_opt_in_and_legacy_project_link() {
    let p = Project::new("member-opt-in");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for dir in ["graph/src", "sample/src"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write(
        "graph/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\n[workspace]\n[dependencies]\nsample={path='../sample'}\n",
    );
    p.write("graph/src/lib.rs", "pub fn x() {}\n");
    p.write(
        "sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\nworkspace='../graph'\n",
    );
    p.write("sample/src/lib.rs", "pub fn x() {}\n");
    let key = |dir: &str| {
        let out = Project::checked(
            p.command()
                .current_dir(p.0.join(dir))
                .args(["--plan", "--no-deps", "--workspace"]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let original = key("graph");
    p.write("sample/clippy.toml", "too-many-arguments-threshold=4\n");
    assert_ne!(original, key("graph"));
    p.write(
        "graph/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\n[workspace]\nmembers=['../sample']\n",
    );
    p.write(
        "sample/Cargo.toml",
        "[project]\nname='sample'\nversion='0.1.0'\nedition='2021'\nworkspace='../graph'\n",
    );
    let legacy = key("sample");
    p.write("graph/clippy.toml", "too-many-arguments-threshold=5\n");
    assert_ne!(legacy, key("sample"));
}

#[cfg(unix)]
#[test]
fn clippy_conf_symlink_tracks_policy_in_a_real_parent() {
    let p = Project::new("conf-symlink-parent");
    fs::create_dir_all(p.0.join("real/inner")).unwrap();
    std::os::unix::fs::symlink("real/inner", p.0.join("link")).unwrap();
    let key = || {
        let out = Project::checked(
            p.command()
                .env("CLIPPY_CONF_DIR", p.0.join("link"))
                .args(["--plan", "--lib"]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let plain = key();
    p.write("real/clippy.toml", "too-many-arguments-threshold=4\n");
    assert_ne!(plain, key());
    fs::remove_file(p.0.join("real/clippy.toml")).unwrap();
    assert_eq!(plain, key());
}

#[test]
fn merged_env_can_inherit_relative_from_a_lower_priority_file() {
    let p = Project::new("conf-merged");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for dir in [".cargo", "cargo", "inner/src", "policy"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write(
        "inner/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("inner/src/lib.rs", "pub fn x() {}\n");
    p.write(
        "cargo/config.toml",
        "[env]\nCLIPPY_CONF_DIR={value='first',relative=true}\n",
    );
    p.write(
        ".cargo/config.toml",
        "[env]\nCLIPPY_CONF_DIR={value='policy'}\n",
    );
    let key = || {
        let out = Project::checked(
            p.command()
                .current_dir(p.0.join("inner"))
                .env_remove("CLIPPY_CONF_DIR")
                .args(["--plan", "--lib"]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let plain = key();
    p.write("policy/.clippy.toml", "too-many-arguments-threshold=5\n");
    assert_ne!(plain, key());
}

#[test]
fn cargo_wrapper_overrides_select_distinct_private_scopes() {
    let p = Project::new("configured-wrapper");
    fs::create_dir(p.0.join(".cargo")).unwrap();
    let key = |config: &str| {
        p.write(".cargo/config.toml", config);
        let out = Project::checked(
            p.command()
                .env_remove("ENGINE_CHECK_COMPILE")
                .args(["--plan", "--lib"]),
            0,
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("private-mode"));
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let plain = key("");
    let quick = key("[env]\nENGINE_CHECK_COMPILE='quick'\n");
    assert_ne!(plain, quick);
    assert_ne!(quick, key("[env]\nENGINE_CHECK_COMPILE='private-mode'\n"));
    assert_ne!(
        quick,
        key("[env]\nENGINE_CHECK_COMPILE={value='quick',force=true}\n")
    );
    assert_ne!(plain, key("[build]\nrustc-wrapper='wrapper'\n"));
    assert_ne!(plain, key("[build]\nrustc-workspace-wrapper='wrapper'\n"));
    assert_eq!(plain, key("[build]\njobs=1\n"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn opaque_policy_cannot_run_a_warm_lint_even_with_explicit_jobs() {
    let p = Project::new("opaque-lint");
    fs::create_dir(p.0.join(".cargo")).unwrap();
    p.write(".cargo/config.toml", "include=['missing.toml']\n");
    let out = Project::checked(
        p.command()
            .env("CARGO", p.0.join("unreachable"))
            .args(["--lib", "-j1"]),
        2,
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot determine the Clippy policy"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn relative_nested_include_covers_both_policy_locations() {
    let p = Project::new("nested-include-policy");
    for dir in [".cargo/more", ".cargo/policy", "policy"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write(".cargo/config.toml", "include=['more/team.toml']\n");
    p.write(
        ".cargo/more/team.toml",
        "[env]\nCLIPPY_CONF_DIR={value='policy',relative=true}\n",
    );
    let key = || p.plan(&["--no-deps", "--lib"])["cache_scope"].clone();
    let initial = key();
    for file in ["policy/.clippy.toml", ".cargo/policy/.clippy.toml"] {
        p.write(file, "too-many-arguments-threshold=4\n");
        assert_ne!(initial, key());
        fs::remove_file(p.0.join(file)).unwrap();
        assert_eq!(initial, key());
    }
}

#[test]
fn seeded_wrapper_inputs_change_scope_without_exposing_values() {
    let p = Project::new("seeded-wrapper-inputs");
    let keys = [
        "ENGINE_INCREMENTAL",
        "ENGINE_INCREMENTAL_DIR",
        "CARGO_RESOLVER_FEATURE_UNIFICATION",
        "CARGO_UNSTABLE_FEATURE_UNIFICATION",
        "__CARGO_TEST_CHANNEL_OVERRIDE_DO_NOT_USE_THIS",
        "CARGO_PROFILE_DEV_BUILD_OVERRIDE_DEBUG",
    ];
    let scope = |override_key: Option<&str>| {
        let mut cmd = p.command();
        cmd.args(["--plan", "--lib"])
            .env("RUSTC_WRAPPER", "private-wrapper");
        for key in keys {
            cmd.env_remove(key);
        }
        if let Some(key) = override_key {
            cmd.env(key, "private-setting");
        }
        let out = Project::checked(&mut cmd, 0);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("private-setting"));
        let plan: Value = serde_json::from_str(&text).unwrap();
        plan["cache_scope"].as_str().unwrap().to_owned()
    };
    let initial = scope(None);
    let mut seen = std::collections::BTreeSet::from([initial.clone()]);
    for key in keys {
        assert!(seen.insert(scope(Some(key))));
    }
    assert_eq!(initial, scope(None));
    assert!(!p.0.join("seed").exists());
}

#[cfg(unix)]
#[test]
fn wrapper_identity_tracks_contents_and_path_without_execution() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new("wrapper-identity");
    let name = "blink-private-wrapper";
    let file = |dir: &str| p.0.join(dir).join(name);
    let first = "#!/bin/sh\necho private-body-1 >ran\n";
    let second = "#!/bin/sh\necho private-body-2 >ran\n";
    for dir in ["one", "two"] {
        fs::create_dir(p.0.join(dir)).unwrap();
        fs::write(file(dir), first).unwrap();
        fs::set_permissions(file(dir), fs::Permissions::from_mode(0o700)).unwrap();
    }
    p.write("cargo-sentinel", first);
    fs::set_permissions(
        p.0.join("cargo-sentinel"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    let scope = |path: &str, program: Option<&std::path::Path>| {
        let mut command = p.command();
        command
            .args(["--plan", "--lib"])
            .env("CARGO", p.0.join("cargo-sentinel"))
            .env("PATH", path);
        for key in [
            "RUSTC_WRAPPER",
            "RUSTC_WORKSPACE_WRAPPER",
            "CARGO_BUILD_RUSTC_WRAPPER",
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        ] {
            command.env_remove(key);
        }
        if let Some(wrapper) = program {
            command.env("RUSTC_WRAPPER", wrapper);
        }
        let out = Project::checked(&mut command, 0);
        let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(!text.contains("private-body"));
        assert!(!text.contains(name));
        assert!(!p.0.join("ran").exists());
        plan["cache_scope"].clone()
    };
    let one = p.0.join("one");
    let two = p.0.join("two");
    let a = one.to_str().unwrap();
    let b = two.to_str().unwrap();
    let bare = std::path::Path::new(name);
    assert_eq!(scope(a, None), scope(b, None));
    let before = scope(a, Some(bare));
    assert_ne!(before, scope(b, Some(bare)));
    assert_ne!(
        scope(&format!("{a}:{b}"), Some(bare)),
        scope(&format!("{b}:{a}"), Some(bare))
    );
    let absolute = scope(a, Some(&file("one")));
    assert_eq!(absolute, scope(b, Some(&file("one"))));
    let at = fs::metadata(file("one")).unwrap().modified().unwrap();
    fs::write(file("one"), second).unwrap();
    fs::File::options()
        .write(true)
        .open(file("one"))
        .unwrap()
        .set_modified(at)
        .unwrap();
    assert_ne!(before, scope(a, Some(bare)));
    assert_ne!(absolute, scope(a, Some(&file("one"))));
    fs::write(file("one"), first).unwrap();
    assert_eq!(before, scope(a, Some(bare)));
    fs::set_permissions(file("one"), fs::Permissions::from_mode(0o600)).unwrap();
    assert_ne!(before, scope(a, Some(bare)));
    fs::set_permissions(file("one"), fs::Permissions::from_mode(0o700)).unwrap();
    let link = p.0.join("alias");
    std::os::unix::fs::symlink(file("one"), &link).unwrap();
    let linked = scope(a, Some(&link));
    fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(file("two"), &link).unwrap();
    assert_ne!(linked, scope(a, Some(&link)));
    fs::remove_file(file("one")).unwrap();
    assert_ne!(before, scope(a, Some(bare)));
    assert!(!p.0.join("seed").exists());
}

#[cfg(unix)]
#[test]
fn configured_wrappers_are_hashed_without_leaking_inputs() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new("config-wrapper-identity");
    fs::create_dir(p.0.join(".cargo")).unwrap();
    let file = p.0.join("private-compiler-hook");
    let scope = |config: &str, code: &str| {
        p.write(".cargo/config.toml", config);
        fs::write(&file, code).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        let out = Project::checked(p.command().args(["--plan", "--lib"]).env("PATH", &p.0), 0);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("private-compiler-hook"));
        assert!(!text.contains("wrapper-code"));
        let plan: Value = serde_json::from_str(&text).unwrap();
        plan["cache_scope"].clone()
    };
    for config in [
        "[build]\nrustc-wrapper='private-compiler-hook'\n",
        "[build]\nrustc-workspace-wrapper='./private-compiler-hook'\n",
        "[env]\nRUSTC_WRAPPER={value='private-compiler-hook',relative=true}\n",
        "[env]\nCARGO_BUILD_RUSTC_WRAPPER='private-compiler-hook'\n",
    ] {
        let original = scope(config, "# wrapper-code-a\n");
        assert_ne!(original, scope(config, "# wrapper-code-b\n"));
        assert_eq!(original, scope(config, "# wrapper-code-a\n"));
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn wrapper_file_and_path_budgets_stop_before_cargo() {
    let p = Project::new("wrapper-budgets");
    let file = p.0.join("private-compiler-hook");
    fs::File::create(&file)
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    let too_many = std::env::join_paths(std::iter::repeat_n(&p.0, 257)).unwrap();
    for (key, wrapper, path) in [
        ("RUSTC_WRAPPER", file.clone(), p.0.clone().into_os_string()),
        (
            "RUSTC_WORKSPACE_WRAPPER",
            PathBuf::from("missing-name"),
            too_many,
        ),
        (
            "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
            p.0.clone(),
            p.0.clone().into_os_string(),
        ),
    ] {
        let out = Project::checked(
            p.command()
                .arg("--lib")
                .env(key, wrapper)
                .env("PATH", path)
                .env("CARGO", p.0.join("unreachable")),
            2,
        );
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("cannot verify the compiler wrapper"));
        assert!(!text.contains("private-compiler-hook"));
        assert!(!text.contains("missing-name"));
    }
    assert!(!p.0.join("seed").exists());
}

#[test]
fn compiler_response_files_are_rejected_before_output_or_execution() {
    let p = Project::new("response-files");
    let blocked = |command: &mut Command| {
        let out = Project::checked(command.env("CARGO", p.0.join("unreachable")), 2);
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(text.contains("compiler response files"));
        assert!(!text.contains("private-policy"));
        assert!(out.stdout.is_empty());
    };
    for mode in ["--plan", "--print", "--lib"] {
        blocked(
            p.command()
                .args([mode, "--", "-Dwarnings", "@private-policy"]),
        );
    }
    for (key, raw) in [
        ("RUSTFLAGS", "--cfg=ordinary @private-policy"),
        (
            "CARGO_ENCODED_RUSTFLAGS",
            "--cfg=ordinary\x1f@private-policy",
        ),
        ("CARGO_BUILD_RUSTFLAGS", "@private-policy"),
        (
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
            "@private-policy",
        ),
    ] {
        blocked(p.command().arg("--plan").env("RUSTFLAGS", "").env(key, raw));
    }
    fs::create_dir(p.0.join(".cargo")).unwrap();
    for config in [
        "[build]\nrustflags=['@private-policy']\n",
        "[target.'cfg(unix)']\nrustflags='--cfg=ordinary @private-policy'\n",
        "[env]\nRUSTFLAGS={value='@private-policy',force=true}\n",
    ] {
        p.write(".cargo/config.toml", config);
        blocked(p.command().arg("--plan"));
    }
    p.write(".cargo/config.toml", "");
    assert!(p.plan(&["-p", "lint_demo@0.1.0"])["cache_scope"].is_string());
    assert!(!p.0.join("seed").exists());
}

#[test]
fn clippy_observes_member_msrv_without_rekeying_unrelated_metadata() {
    let p = Project::new("msrv");
    fs::create_dir_all(p.0.join("sample/src")).unwrap();
    p.write(
        "Cargo.toml",
        "[workspace]\nmembers=['sample']\n[workspace.package]\nrust-version='1.80'\n",
    );
    p.write(
        "sample/src/lib.rs",
        "pub fn batches(n:u32)->u32 {(n+7)/8}\n",
    );
    let key = |version: &str, description: &str| {
        p.write(
            "sample/Cargo.toml",
            &format!(
                "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\n{version}\ndescription='{description}'\n"
            ),
        );
        p.plan(&["--no-deps", "-p", "sample", "--lib"])["cache_scope"].clone()
    };
    let low = key("rust-version='1.65'", "first");
    assert_eq!(low, key("rust-version='1.65'", "second"));
    assert_ne!(low, key("rust-version='1.80'", "second"));
    assert_ne!(low, key("rust-version.workspace=true", "second"));
    assert_ne!(low, key("", "second"));
    assert_eq!(low, key("rust-version='1.65'", "first"));
    assert!(!p.0.join("seed").exists());
}

#[test]
fn cancelled_dependency_component_does_not_hide_policy() {
    let p = Project::new("cancelled-path");
    p.write(
        "Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\n[workspace]\n[dependencies]\nsample={path='missing/../sample'}\n",
    );
    fs::create_dir_all(p.0.join("sample/src")).unwrap();
    p.write(
        "sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("sample/src/lib.rs", "pub fn x() {}\n");
    let key = || p.plan(&["--no-deps", "-p", "sample"])["cache_scope"].clone();
    let initial = key();
    p.write("sample/.clippy.toml", "too-many-arguments-threshold=4\n");
    assert_ne!(initial, key());
    assert!(!p.0.join("missing").exists());
    assert!(!p.0.join("seed").exists());
}

#[cfg(unix)]
#[test]
fn clippy_covers_implicit_symlink_and_lexically_relative_dependencies() {
    let p = Project::new("linked-members");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for sub in ["graph/src", "vendor/sample/src", "store/client/src"] {
        fs::create_dir_all(p.0.join(sub)).unwrap();
    }
    std::os::unix::fs::symlink("../vendor/sample", p.0.join("graph/sample")).unwrap();
    std::os::unix::fs::symlink("../store/client", p.0.join("graph/client")).unwrap();
    p.write(
        "vendor/sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("vendor/sample/src/lib.rs", "pub fn x() {}\n");
    p.write(
        "store/client/Cargo.toml",
        "[package]\nname='client'\nversion='0.1.0'\n[dependencies]\nsample={path='../sample'}\n",
    );
    p.write("store/client/src/lib.rs", "pub fn x() {}\n");
    p.write("graph/src/lib.rs", "pub fn x() {}\n");
    let key = || {
        let out = Project::checked(
            p.command().current_dir(p.0.join("graph")).args([
                "--plan",
                "--no-deps",
                "-p",
                "sample",
            ]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    for manifest in [
        "[package]\nname='client'\nversion='0.1.0'\n[workspace]\n[dependencies]\nsample={path='sample'}\n",
        "[workspace]\nmembers=['client']\n",
    ] {
        p.write("graph/Cargo.toml", manifest);
        let initial = key();
        p.write(
            "vendor/sample/clippy.toml",
            "too-many-arguments-threshold=5\n",
        );
        assert_ne!(initial, key());
        fs::remove_file(p.0.join("vendor/sample/clippy.toml")).unwrap();
        assert_eq!(initial, key());
    }
    assert!(!p.0.join("seed").exists());
}

#[cfg(unix)]
#[test]
fn clippy_observes_workspace_beside_an_explicit_manifest_symlink() {
    let p = Project::new("manifest-link");
    fs::remove_file(p.0.join("Cargo.toml")).unwrap();
    for dir in ["store", "caller", "graph/sample/src"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write("store/Cargo.toml", "[workspace]\nmembers=['sample']\n");
    std::os::unix::fs::symlink("../store/Cargo.toml", p.0.join("graph/Cargo.toml")).unwrap();
    p.write(
        "graph/sample/Cargo.toml",
        "[package]\nname='sample'\nversion='0.1.0'\n",
    );
    p.write("graph/sample/src/lib.rs", "pub fn x() {}\n");
    let key = || {
        let out = Project::checked(
            p.command().current_dir(p.0.join("caller")).args([
                "--plan",
                "--no-deps",
                "-p",
                "sample",
                "--manifest-path",
                "../graph/Cargo.toml",
            ]),
            0,
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["cache_scope"].clone()
    };
    let initial = key();
    p.write(
        "graph/sample/clippy.toml",
        "too-many-arguments-threshold=4\n",
    );
    assert_ne!(initial, key());
    fs::remove_file(p.0.join("graph/sample/clippy.toml")).unwrap();
    assert_eq!(initial, key());
    assert!(!p.0.join("seed").exists());
}
