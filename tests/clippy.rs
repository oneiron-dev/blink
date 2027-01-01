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
        "[workspace]\nmembers=['a']\nexclude=['b']\ndefault-members=['a']\n",
    );
    for name in ["a", "b"] {
        fs::create_dir_all(p.0.join(name).join("src")).unwrap();
        p.write(&format!("{name}/src/lib.rs"), "pub fn x() {}\n");
        p.write(
            &format!("{name}/Cargo.toml"),
            &format!("[package]\nname='{name}'\nversion='0.0.0'\n"),
        );
    }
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
fn partial_globs_watch_member_lints_and_metadata() {
    let p = Project::new("partial-glob");
    p.write("Cargo.toml", "[workspace]\nmembers=['crates/pack-*']\n");
    for name in ["pack-user", "driver"] {
        fs::create_dir_all(p.0.join("crates").join(name).join("src")).unwrap();
        p.write(&format!("crates/{name}/src/lib.rs"), "pub fn x() {}\n");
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
    assert_ne!(initial, key());
    p.write(manifest, pkg);
    assert_eq!(initial, key());
    // The pattern does not select this package. Its metadata is irrelevant.
    let other = "crates/driver/Cargo.toml";
    let original = fs::read_to_string(p.0.join(other)).unwrap();
    p.write(other, &format!("{original}description='docs'\n"));
    assert_eq!(initial, key());
    p.write(other, &original);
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
    // The glob crate would follow a link to an ancestor without end.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("../..", p.0.join("groups/a/b/loop")).unwrap();
        let out = Project::checked(p.command().args(["--plan", "--workspace", "--no-deps"]), 2);
        assert!(String::from_utf8_lossy(&out.stderr).contains("recursive symlink cycle"));
    }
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

    const HELPER: &str = include_str!("../src/lint/snapshot.py");
    // Builds a fixed target tree and a fixed Git checkout, compares the
    // helper with a plain path-based digest of blink-lint-linux-1 for every
    // worker count and copy method, and prints both digests.
    const FORMAT_CHECK: &str = r##"import hashlib, json, os, stat, subprocess, sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

snap = {"__name__": "blink_snapshot_format"}
exec(compile(sys.argv[1], "snapshot.py", "exec"), snap)
base = Path(sys.argv[2]).resolve(strict=True)
new = "replicate" in snap


def feed(h, value):
    h.update(len(value).to_bytes(8, "little"))
    h.update(value)


def body(i, size):
    seed = hashlib.sha256(str(i).encode()).digest()
    return (seed * (size // 32 + 1))[:size]


def reference_inventory(root):
    # blink-lint-linux-1 target digest, serial and path based.
    h, files, total = hashlib.sha256(), 0, 0
    paths = [p for p in root.rglob("*") if not p.is_dir()]
    for p in sorted(paths, key=lambda p: p.relative_to(root).parts):
        s = p.lstat()
        feed(h, os.fsencode(str(p.relative_to(root))))
        feed(h, json.dumps([s.st_mode, s.st_size, s.st_mtime_ns], separators=(",", ":")).encode())
        feed(h, hashlib.sha256(p.read_bytes()).digest())
        files, total = files + 1, total + s.st_size
    return dict(files=files, bytes=total, digest=h.hexdigest())


def reference_checkout(root):
    # blink-lint-linux-1 source digest of a clean checkout, path based.
    git = lambda *a: subprocess.run(["git", *a], cwd=root, check=True, capture_output=True).stdout
    h = hashlib.sha256()
    feed(h, git("rev-parse", "--verify", "HEAD"))
    for row in git("ls-files", "--stage", "-z").split(b"\0"):
        if row:
            p = root/os.fsdecode(row.split(b"\t", 1)[1])
            s = p.lstat()
            feed(h, row)
            feed(h, json.dumps([s.st_mode, s.st_size], separators=(",", ":")).encode())
            feed(h, hashlib.sha256(p.read_bytes()).digest())
    return h.hexdigest()


# A fixed target tree: names, bytes, modes and times give a fixed digest.
target = base/"target"
sizes = [0, 1, 31, 1000, 4096, 65537, 256 * 1024, 300 * 1024, 1024 * 1024 + 3, 2 * 1024 * 1024 + 7]
folders = ["debug", "debug/deps", "debug/.fingerprint/demo-0f", "debug/build/odd name \u00e9", "debug/incremental"]
for f in folders:
    (target/f).mkdir(parents=True, exist_ok=True)
for i in range(60):
    p = target/folders[i % len(folders)]/f"out-{i:02d}{['', '.rmeta', '.d', '-x', 'B'][i % 5]}"
    p.write_bytes(body(i, sizes[i % len(sizes)]))
    os.chmod(p, [0o644, 0o755, 0o600, 0o444][i % 4])
    os.utime(p, ns=(1_600_000_000_000_000_000, 1_600_000_000_123_456_789 + i))
raw = os.fsencode(str(target/"debug/deps")) + b"/raw-\xff\xfe"
fd = os.open(raw, os.O_CREAT | os.O_WRONLY, 0o644)
os.write(fd, b"raw")
os.close(fd)
os.chmod(raw, 0o644)
os.utime(raw, ns=(1_600_000_000_000_000_000, 1_600_000_000_999_999_999))

golden = snap["inventory"](target, "debug")[0]
assert golden == reference_inventory(target), (golden, reference_inventory(target))
print("inventory", json.dumps(golden, sort_keys=True))
if new:
    for workers in (1, 2, 3, 4):
        assert snap["inventory"](target, "debug", workers=workers)[0] == golden, workers
    # Another task holds one thread of the grant. Its share is used only once
    # it is done, the grant is never exceeded, and nobody waits for it.
    import threading, time
    from concurrent.futures import Future
    read, lock = snap["read_checked"], threading.Lock()
    for workers in (1, 2, 3):
        for state in ("before", "during", "never"):
            other, active, seen, most = Future(), 0, 0, [0, 0]

            def counted(*args):
                global active, seen
                with lock:
                    done = other.done()
                    active, seen = active + 1, seen + 1
                    most[done] = max(most[done], active)
                    if state == "during" and seen == 20:
                        other.set_result(None)
                time.sleep(0.002)
                try:
                    return read(*args)
                finally:
                    with lock:
                        active -= 1
            if state == "before":
                other.set_result(None)
            snap["read_checked"] = counted
            try:
                assert snap["inventory"](target, "debug", None, workers, other)[0] == golden
            finally:
                snap["read_checked"] = read
            assert seen == golden["files"] and most[0] <= workers and most[1] <= workers + 1
            assert state == "never" or most[1] == workers + 1, (workers, state, most)
    # A linked or replaced directory is refused.
    (target/"debug/alias").symlink_to("deps")
    try:
        snap["catalog"](target)
    except ValueError as error:
        assert str(error) == "linked or special file", error
    else:
        raise AssertionError("followed a linked directory")
    (target/"debug/alias").unlink()

# A fixed Git checkout. Dates, names and contents give a fixed HEAD.
os.umask(0o022)
repo = base/"repo"
(repo/"crates/demo/src/nested").mkdir(parents=True)
(repo/"crates/demo/tests").mkdir(parents=True)
files = {"Cargo.toml": "[workspace]\nmembers = ['crates/demo']\n", "Cargo.lock": "version = 4\n",
         "crates/demo/Cargo.toml": "[package]\nname = 'demo'\nversion = '0.1.0'\n",
         "crates/demo/build.rs": "fn main() {}\n", "run.sh": "#!/bin/sh\nexit 0\n",
         "crates/demo/tests/t.rs": "#[test]\nfn t() {}\n"}
for i in range(120):
    files[f"crates/demo/src/{'nested/' if i % 3 else ''}m{i:03d}.rs"] = f"pub fn f{i}() {{}}\n" * (i % 40 + 1)
files["crates/demo/src/big.rs"] = "// " + "x" * (1536 * 1024) + "\n"
for name, text in files.items():
    (repo/name).write_text(text)
os.chmod(repo/"run.sh", 0o755)
env = dict(os.environ, GIT_AUTHOR_NAME="Blink", GIT_AUTHOR_EMAIL="blink@example.invalid",
           GIT_COMMITTER_NAME="Blink", GIT_COMMITTER_EMAIL="blink@example.invalid",
           GIT_AUTHOR_DATE="2027-01-01T00:00:00+0000", GIT_COMMITTER_DATE="2027-01-01T00:00:00+0000")
cfg = ["-c", "init.defaultObjectFormat=sha1", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", "-c", "core.hooksPath=/dev/null"]
for argv in (["init", "-q"], ["add", "-A"], ["commit", "-q", "-m", "fixed"]):
    subprocess.run(["git", *cfg, *argv], cwd=repo, env=env, check=True, capture_output=True)
os.chdir(repo)
clean = snap["checkout"](repo)
assert clean == reference_checkout(repo)
print("checkout", clean)
if new:
    for workers in (1, 2, 3, 4):
        with ThreadPoolExecutor(max_workers=max(workers - 1, 1)) as pool:
            assert snap["checkout"](repo, None, workers, pool if workers > 1 else None) == clean, workers

# Delta: the receipt covers the reconstructed baseline, so it equals the clean key.
edited = ["crates/demo/src/m000.rs", "crates/demo/src/nested/m001.rs", "crates/demo/tests/t.rs"]
for name in edited:
    with open(repo/name, "a") as f:
        f.write("// edited\n")
reference = {}
assert snap["checkout"](repo, reference) == clean
assert sorted(str(p.relative_to(repo)) for p in reference) == sorted(edited)
if new:
    for workers in (1, 2, 3, 4):
        edits, blobs = {}, {}
        with ThreadPoolExecutor(max_workers=max(workers - 1, 1)) as pool:
            assert snap["checkout"](repo, edits, workers, pool if workers > 1 else None, None, blobs) == clean
        assert edits == reference and len(blobs) == len(edited), workers
        again = {}
        assert snap["checkout"](repo, again, 1, None, None, dict(blobs)) == clean and again == reference
    # Misses keep their class: a manifest edit and an untracked file.
    for change, reason in ((repo/"crates/demo/build.rs", "non-source edit"),
                           (repo/"untracked.rs", "untracked or ignored input")):
        change.write_text("fn main() { }\n")
        for workers in (1, 4):
            try:
                with ThreadPoolExecutor(max_workers=3) as pool:
                    snap["checkout"](repo, {}, workers, pool if workers > 1 else None)
            except snap["Unsupported"] as error:
                assert str(error) == reason, error
            else:
                raise AssertionError(reason)
        subprocess.run(["git", "checkout", "-q", "--", "."], cwd=repo, check=True)
        if change.name == "untracked.rs":
            change.unlink()

    # The parallel copy reproduces the verified facts with each copy method.
    (target/"debug/readonly").mkdir()
    (target/"debug/readonly/kept").write_bytes(b"kept")
    os.utime(target/"debug/readonly/kept", ns=(1, 1_600_000_000_000_000_001))
    os.link(target/"debug/deps/out-01.rmeta", target/"debug/linked")
    os.chmod(target/"debug/readonly", 0o500)
    expected = snap["inventory"](target, "debug")[0]
    folders, files, size, original = snap["donor"](target)
    assert size == expected["bytes"] and len(files) == expected["files"]
    import fcntl

    def refuse(*_):
        raise OSError(95, "unsupported")
    real = fcntl.ioctl, os.copy_file_range
    for method, patch in (("clone", {}), ("range", {"ioctl": refuse}),
                          ("read", {"ioctl": refuse, "copy_file_range": refuse})):
        fcntl.ioctl = patch.get("ioctl", real[0])
        os.copy_file_range = patch.get("copy_file_range", real[1])
        for workers in (2, 4):
            copy = base/f"copy-{method}-{workers}"
            snap["replicate"](str(target), str(copy), folders, files, workers)
            stamp, private = snap["inventory"](copy, "debug", workers=workers)
            assert stamp == expected and private.isdisjoint(original), (method, workers)
            assert stat.S_IMODE(os.lstat(copy/"debug/readonly").st_mode) == 0o500
            assert os.lstat(copy/"debug/linked").st_ino == os.lstat(copy/"debug/deps/out-01.rmeta").st_ino
            for rel, s in folders:
                assert os.lstat(os.path.join(copy, rel)).st_mtime_ns == s.st_mtime_ns, rel
            os.chmod(copy/"debug/readonly", 0o700)
    fcntl.ioctl, os.copy_file_range = real
    os.chmod(target/"debug/readonly", 0o700)
print("ok")
"##;
    // Runs the helper with one change made right after the private copy.
    const TAMPER: &str = r##"import os, sys
from pathlib import Path

snap = {"__name__": "blink_snapshot_tamper"}
exec(compile(sys.argv[1], "snapshot.py", "exec"), snap)
kind, victim = sys.argv[2], sys.argv[3]
copy = snap["duplicate"]


def tampered(origin, clone, *rest):
    # Change an input or the private copy after the copy, before verification.
    copy(origin, clone, *rest)
    if kind == "source":
        with open(victim, "a") as f:
            f.write("// changed during the copy\n")
    else:
        path = max((p for p in Path(clone).rglob("*") if p.is_file()), key=lambda p: p.stat().st_size)
        s = path.stat()
        os.chmod(path, 0o600)
        with open(path, "r+b") as f:
            f.seek(-1, 2)
            last = f.read(1)[0]
            f.seek(-1, 2)
            f.write(bytes([last ^ 1]))
        os.chmod(path, s.st_mode & 0o7777)
        os.utime(path, ns=(s.st_atime_ns, s.st_mtime_ns))


snap["duplicate"] = tampered
print(snap["cli"](sys.argv[4:]))
"##;
    const E2E: &[&str] = &[
        "--no-deps",
        "--locked",
        "--offline",
        "--all-targets",
        "--message-format=json",
    ];

    #[test]
    fn receipt_digests_are_golden_for_every_worker_count() {
        let out = Project::new("snapshot-format");
        let scratch = out.0.join("scratch");
        fs::create_dir(&scratch).unwrap();
        let run = Command::new("python3")
            .args(["-I", "-B", "-X", "utf8", "-c", FORMAT_CHECK, HELPER])
            .arg(&scratch)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .output()
            .unwrap();
        // A failed check can leave a read-only directory behind.
        Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(&scratch)
            .status()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(
            String::from_utf8(run.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                r#"inventory {"bytes": 22714485, "digest": "cb3d559ddde5182b5b579459057adc2d737b41140999b0f05b4d362b2a2c2f9c", "files": 61}"#,
                "checkout 9123e12105d932e4d3c922386e722e9d78a3b1d2e3101b11ded624fef2289b7c",
                "ok",
            ]
        );
    }

    // Continues after the fixed target of FORMAT_CHECK and compares both
    // engines on it, then on odd names, links, read-only folders and failures.
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    const NATIVE: &str = r##"
tool = sys.argv[3]
native, python = snap["native_inventory"], snap["inventory"]
Unsupported = snap["Unsupported"]
AGE = ("Unsupported", "edited Rust sources must be newer than every copied output")


def raw_call(*args):
    return subprocess.run([tool, "__blink-internal-inventory", *args], stdin=subprocess.DEVNULL,
                          capture_output=True)


def attempt(task, *args):
    try:
        return task(*args)
    except (ValueError, OSError, Unsupported) as error:
        return type(error).__name__, str(error)


def same(root, profile="debug", expected=None):
    want = python(root, profile)
    assert expected is None or want[0] == expected
    newest = max(p.lstat().st_mtime_ns for p in [root, *root.rglob("*")])
    for workers in (1, 2, 3, 4):
        assert python(root, profile, None, workers) == want
        assert native(tool, root, profile, None, workers) == want, workers
        for edited_at in (newest, newest - 1, 1, 0, -5):
            assert attempt(python, root, profile, edited_at, workers) == AGE
            assert attempt(native, tool, root, profile, edited_at, workers) == AGE
    assert python(root, profile, newest + 1, 4) == want
    assert native(tool, root, profile, newest + 1, 4) == want
    assert native(tool, root, profile, newest + 1, 3, False) == (want[0], set())
    done = raw_call("4", str(root), profile, "none", "ids")
    found = json.loads(done.stdout)
    assert done.returncode == 0 and done.stdout.count(b"\n") == 1 and not done.stderr
    assert list(found) == ["files", "bytes", "digest", "ids"] and len(found["ids"]) == found["files"]
    done = raw_call("1", str(root), profile, "none", "no-ids")
    assert list(json.loads(done.stdout)) == ["files", "bytes", "digest"]
    assert raw_call("2", str(root), profile, str(newest), "ids").returncode == 3
    return want


def refused(root, profile="debug"):
    for workers in (1, 2, 3, 4):
        assert attempt(python, root, profile, None, workers)[0] not in ("Unsupported", dict)
        found = attempt(native, tool, root, profile, None, workers)
        assert found == ("ValueError", "native target verification failed"), found
    done = raw_call("4", str(root), profile, "none", "ids")
    assert done.returncode == 2 and not done.stdout and done.stderr


print(json.dumps(golden, sort_keys=True))
same(target, expected=golden)

# Names that sort differently as bytes, as code points and as path text.
names = [b"raw-\xff", b"raw-\xff\xfe", b"\x80", b"\xff", b"\xc3", b"\xc3\xa9", b"e\xcc\x81", b"\xe2\x82",
         b"\xe2\x82\xac", b"\xed\x9f\xbf", b"\xed\xa0\x80", b"\xee\x80\x80", b"\xef\xbf\xbd", b"\xf0\x9f\x98\x80",
         b"\xf0\x9f\x98", b"\xf4\x90\x80\x80", b"a", b"a-b", b"a.b", b"A", b" ", b"new\nline", b'quo"te\\', b"~"]
odd = base/"odd"
for folder in ("blink/deps", "blink/.fingerprint", "blink/a", "blink/a-", "blink/only/empty/folders"):
    (odd/folder).mkdir(parents=True)
for i, folder in enumerate((b"blink/deps", b"blink")):
    top = os.fsencode(odd) + b"/" + folder
    for j, name in enumerate(names):
        path = top + b"/" + name
        if i:
            # The same names as folders, each with one file. "a" is there already.
            os.makedirs(path, exist_ok=True)
            path += b"/x"
        with open(path, "wb") as f:
            f.write(body(j, [0, 5, 262143, 262144, 262145, 1048576, 1048577, 3 << 20][j % 8]))
        os.utime(path, ns=(0, [0, 1, -1, -1_500_000_000, 1_700_000_000_000_000_001][j % 5]))
os.link(odd/"blink/deps/a", odd/"blink/twin")
os.chmod(odd/"blink/deps/a-b", 0o4711)
os.chmod(odd/"blink/deps/a.b", 0o400)
os.chmod(odd/"blink/deps", 0o500)
os.chmod(odd/"blink/only", 0o555)
info, ids = same(odd, "blink")
assert info["files"] == 2 * len(names) + 1 and len(ids) == info["files"] - 1

# Neither engine accepts these, and neither calls them a miss.
refused(odd)
refused(odd/"blink")
refused(base/"absent")
(base/"alias").symlink_to(odd)
refused(base/"alias", "blink")
for make in (lambda p: p.symlink_to("deps"), lambda p: p.symlink_to("absent"), os.mkfifo):
    make(odd/"blink/extra")
    refused(odd, "blink")
    (odd/"blink/extra").unlink()
if os.geteuid():
    os.chmod(odd/"blink/deps/a.b", 0)
    refused(odd, "blink")
    os.chmod(odd/"blink/deps/a.b", 0o400)
same(odd, "blink")
for args in ((), ("4",), ("0", str(odd), "blink", "none", "ids"), ("4", "odd", "blink", "none", "ids"),
             ("4", str(odd), "blink", "soon", "ids"), ("4", str(odd), "blink", "none", "ids", "x")):
    done = raw_call(*args)
    assert done.returncode == 2 and not done.stdout, args

# The helper chooses by the program it was given. Only a program without an
# engine falls back, and a failed check never does.
verify, calls = snap["verify_target"], []
snap["inventory"] = lambda *args: calls.append(args) or "python"
assert verify(tool, odd, "blink", None, 2) == (info, ids) and not calls
# Non-UTF-8 filesystem encodings fall back to Python so sort order matches scandir.
real_fsenc = sys.getfilesystemencoding
sys.getfilesystemencoding = lambda: "iso-8859-1"
try:
    assert native(tool, odd, "blink", None, 2) is None
    assert verify(tool, odd, "blink", None, 2) == "python" and calls.pop()[0] == odd
finally:
    sys.getfilesystemencoding = real_fsenc
assert attempt(verify, tool, odd, "debug")[0] == "ValueError" and not calls
assert attempt(verify, tool, odd, "blink", 1) == AGE and not calls
fake = base/"fake"
for code, text in ((4, ""), (1, ""), (101, ""), (0, "{}"), (0, "")):
    fake.write_text(f"#!/bin/sh\necho '{text}'\nexit {code}\n")
    fake.chmod(0o600)
    assert verify(str(fake), odd, "blink") == "python" and calls.pop()[0] == odd
    fake.chmod(0o700)
    try:
        assert verify(str(fake), odd, "blink") == "python" and code == 4 and calls.pop()[0] == odd
    except (ValueError, KeyError):
        assert code != 4 and not calls
print("ok")
"##;

    #[test]
    fn native_inventory_is_bit_for_bit_the_same() {
        let out = Project::new("native-inventory");
        let scratch = out.0.join("scratch");
        fs::create_dir(&scratch).unwrap();
        let (fixture, _) = FORMAT_CHECK.split_once("if new:\n").unwrap();
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let tail = r#"
tool = sys.argv[3]
done = subprocess.run([tool, "__blink-internal-inventory", "2", str(target), "debug", "none", "ids"],
                      stdin=subprocess.DEVNULL, capture_output=True)
assert done.returncode == 4 and not done.stdout, done
assert snap["native_inventory"](tool, target, "debug", None, 2) is None
assert snap["verify_target"](tool, target, "debug", None, 2) == snap["inventory"](target, "debug", None, 2)
print(json.dumps(golden, sort_keys=True))
print("ok")
"#;
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let tail = NATIVE;
        let run = Command::new("python3")
            .args(["-I", "-B", "-X", "utf8", "-c"])
            .arg(format!("{fixture}{tail}"))
            .arg(HELPER)
            .arg(&scratch)
            .arg(env!("CARGO_BIN_EXE_cargo-blink"))
            .output()
            .unwrap();
        Command::new("chmod")
            .args(["-R", "u+rwx"])
            .arg(&scratch)
            .status()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        let golden = r#"{"bytes": 22714485, "digest": "cb3d559ddde5182b5b579459057adc2d737b41140999b0f05b4d362b2a2c2f9c", "files": 61}"#;
        assert_eq!(
            String::from_utf8(run.stdout).unwrap(),
            format!("inventory {golden}\n{golden}\nok\n")
        );
        // The command is internal. Only its exact first argument starts it.
        for args in [&["--help"][..], &["clippy", "--help"]] {
            let help = Project::checked(
                Command::new(env!("CARGO_BIN_EXE_cargo-blink")).args(args),
                0,
            );
            assert!(!String::from_utf8_lossy(&help.stdout).contains("internal"));
        }
        Project::checked(
            Command::new(env!("CARGO_BIN_EXE_cargo-blink")).args([
                "blink",
                "__blink-internal-inventory",
                "1",
            ]),
            2,
        );
    }

    // Compares the quick local listing of both helpers with Cargo's complete
    // graph for many workspace shapes, and checks which query was used.
    const GRAPH: &str = r##"import copy, hashlib, json, os, subprocess, sys
from pathlib import Path

snap, prime = {"__name__": "snap"}, {"__name__": "prime"}
exec(compile(sys.argv[1], "snapshot.py", "exec"), snap)
exec(compile(sys.argv[2], "prime.py", "exec"), prime)
base, cargo = Path(sys.argv[3]).resolve(strict=True), sys.argv[4]
Unsupported = snap["Unsupported"]
calls, start = [], subprocess.run


def traced(argv, *args, **kwargs):
    if argv[0] == cargo and argv[1] == "metadata":
        calls.append("quick" if "--no-deps" in argv else "full")
    return start(argv, *args, **kwargs)


subprocess.run = traced


def package(name, rest="", version="1.0.0"):
    return f"[package]\nname='{name}'\nversion='{version}'\nedition='2021'\n{rest}"


def crate(path, name, rest="", version="1.0.0"):
    (path/"src").mkdir(parents=True)
    (path/"src/lib.rs").write_text("")
    (path/"Cargo.toml").write_text(package(name, rest, version))


def build(shape):
    root = base/shape/"ws"
    extra, tail, member = "", "", ""
    if shape == "aside":
        extra = "aside={path='aside'}\n"
    elif shape == "platform":
        tail = "[target.'cfg(windows)'.dependencies]\naside={path='aside'}\n"
    elif shape == "optional":
        extra = "aside={path='aside', optional=true}\n"
    elif shape == "outside":
        extra = "outside={path='../outside'}\n"
        crate(base/shape/"outside", "outside")
    elif shape == "indirect":
        member = "[dev-dependencies]\noutside={path='../../outside'}\n"
        crate(base/shape/"outside", "outside")
    elif shape == "patch":
        extra = "aside='1'\n"
        tail = "[patch.crates-io]\naside={path='aside'}\n"
    elif shape == "patch-outside":
        extra = "outside='1'\n"
        tail = "[patch.crates-io]\noutside={path='../outside'}\n"
        crate(base/shape/"outside", "outside")
    crate(root, "top", "[dependencies]\nrenamed={path='member', package='member'}\n" + extra
          + "[target.'cfg(windows)'.dev-dependencies]\nother={path='other'}\n" * (shape != "platform")
          + tail + "[workspace]\nmembers=['member', 'other']\nexclude=['aside']\n")
    crate(root/"member", "member", member)
    (root/"member/build.rs").write_text("fn main() {}\n")
    crate(root/"other", "other", "[dependencies]\nmember={path='../member', optional=true}\n", "0.2.0")
    crate(root/"aside", "aside")
    os.chdir(root)
    start([cargo, "generate-lockfile", "--offline"], check=True, capture_output=True)
    return root


def attempt(task, *args):
    del calls[:]
    try:
        value = task(*args)
    except (ValueError, Unsupported, subprocess.CalledProcessError) as error:
        value = type(error).__name__, str(error) if type(error) in (ValueError, Unsupported) else ""
    return value, list(calls)


def snapshot_graph(root):
    return snap["workspace"](snap["local_graph"](cargo), root, True)


def primer_graph(root):
    probe = base/"probe"
    env = dict(os.environ, CARGO_TARGET_DIR=str(probe), CARGO_BUILD_TARGET_DIR=str(probe),
               CARGO_BUILD_BUILD_DIR=str(probe))
    return prime["local_packages"](cargo, probe, env, ["--manifest-path", str(root/"Cargo.toml")])


def compare(root, route):
    """Each helper returns exactly what the complete graph alone gives it."""
    found = []
    for helper, task in ((snap, snapshot_graph), (prime, primer_graph)):
        quick, used = attempt(task, root)
        assert used == route, (root, task.__name__, used, quick)
        closed = helper["closed_workspace"]
        helper["closed_workspace"] = lambda _: False
        full, used = attempt(task, root)
        helper["closed_workspace"] = closed
        assert used == ["quick", "full"] and quick == full, (root, task.__name__, quick, full)
        found.append(quick)
    return found


QUICK, BOTH = ["quick"], ["quick", "full"]
root = build("plain")
(packages, scripts), primer = compare(root, QUICK)
assert packages == {root, root/"member", root/"other"} and scripts == {root/"member/build.rs"}
assert primer == ({"top", "member", "other"}, [])
for shape in ("aside", "platform", "optional", "patch"):
    root = build(shape)
    (packages, scripts), primer = compare(root, BOTH)
    assert primer == ({"top", "member", "other"}, ["aside"]), (shape, primer)
    assert (root/"aside" in packages) == (shape in ("aside", "patch")), (shape, packages)
for shape in ("outside", "indirect", "patch-outside"):
    found, primer = compare(build(shape), BOTH)
    assert found == ("Unsupported", "external source tree"), (shape, found)
    assert primer == ({"top", "member", "other"}, ["outside"]), (shape, primer)

# Cargo also accepts [root] and explicit path+file://... source encodings in Cargo.lock.
patch_root = base/"patch-outside/ws"
os.chdir(patch_root)
patch_lock = patch_root/"Cargo.lock"
patch_good = patch_lock.read_text()
outside_row = '[[package]]\nname = "outside"\nversion = "1.0.0"\n'
assert outside_row in patch_good
outside_uri = (base/"patch-outside/outside").resolve().as_uri()
for variant, text in (
    ("root-table", patch_good.replace(outside_row, '[root]\nname = "outside"\nversion = "1.0.0"\n', 1)),
    ("path-source", patch_good.replace(outside_row, outside_row + f'source = "path+{outside_uri}"\n', 1)),
):
    patch_lock.write_text(text)
    found, primer = compare(patch_root, BOTH)
    assert found == ("Unsupported", "external source tree"), (variant, found)
    assert primer == ({"top", "member", "other"}, ["outside"]), (variant, primer)
patch_lock.write_text(patch_good)

# A lockfile that does not fit is rejected by the complete query, as before.
root = base/"plain/ws"
os.chdir(root)
lock = root/"Cargo.lock"
good = lock.read_text()
row = '[[package]]\nname = "other"\nversion = "0.2.0"\n'
assert row in good
for text in ("version = 4\n", "", "][", good.replace('"0.2.0"', '"0.2.1"'), good.replace("version = 4", "version = 99"),
             good + "\n" + row, good.replace(' "other",\n', "")):
    assert text != good
    lock.write_text(text)
    found, primer = compare(root, BOTH)
    assert found[0] == "Unsupported" and primer[0] == "CalledProcessError", (text, found, primer)
lock.unlink()
found, primer = compare(root, BOTH)
assert found[0] == "Unsupported" and primer[0] == "CalledProcessError"
lock.write_text(good)
manifest = (root/"Cargo.toml").read_text()
for added in ("stable='1'\n", "aside={path='aside'}\n"):
    (root/"Cargo.toml").write_text(manifest.replace("[dependencies]\n", "[dependencies]\n" + added, 1))
    found, primer = compare(root, BOTH)
    assert found[0] == "Unsupported" and primer[0] == "CalledProcessError", added
(root/"Cargo.toml").write_text(manifest)
# A linked lockfile needs the complete query.
lock.rename(root/"kept.lock")
lock.symlink_to("kept.lock")
assert attempt(snapshot_graph, root)[1] == BOTH
found, used = attempt(primer_graph, root)
assert used == BOTH and found == ("ValueError", "expected a regular workspace Cargo.lock")
lock.unlink()
(root/"kept.lock").rename(lock)
# Configuration can replace a package without any trace in the lockfile.
(root/".cargo").mkdir()
for text, route in (("[build]\njobs=2\n", QUICK), ("paths=[]\n", BOTH), ('"p\\u0061ths"=[]\n', BOTH)):
    (root/".cargo/config.toml").write_text(text)
    found, used = attempt(primer_graph, root)
    assert found == ({"top", "member", "other"}, []) and used == route, (text, used, found)
(root/".cargo/config.toml").unlink()
(root/".cargo").rmdir()

# Every single condition of the quick listing matters.
listing = json.loads(start([cargo, "metadata", "--format-version=1", "--no-deps", "--locked", "--offline"],
                           check=True, capture_output=True).stdout)


def member(name, data):
    return next(p for p in data["packages"] if p["name"] == name)


def duplicate(data):
    data["packages"].append(data["packages"][0])


def same_name(data):
    twin = copy.deepcopy(data["packages"][0])
    twin["id"] += "-twin"
    data["packages"].append(twin)
    data["workspace_members"].append(twin["id"])


changes = [
    lambda d: d.update(version=2), lambda d: d.pop("version"), lambda d: d.pop("packages"),
    lambda d: d.update(workspace_members=[]), lambda d: d["workspace_members"].pop(),
    lambda d: d["workspace_members"].append("unknown"), lambda d: d["packages"].pop(), duplicate, same_name,
    lambda d: d.update(workspace_root=str(base)), lambda d: d.update(workspace_root="."),
    lambda d: d.update(workspace_root=None),
    lambda d: member("member", d).update(source="registry+x"), lambda d: member("member", d).pop("source"),
    lambda d: member("member", d).update(version="1.0.1"), lambda d: member("member", d).update(name="else"),
    lambda d: member("top", d)["dependencies"].pop(),
    lambda d: member("top", d)["dependencies"][0].update(path=str(root/"aside")),
    lambda d: member("top", d)["dependencies"][0].update(path=str(root/"absent")),
    lambda d: member("top", d)["dependencies"][0].update(path=str(root/"member/src")),
]
for helper in (snap, prime):
    closed = helper["closed_workspace"]
    assert closed(listing) is True
    for i, change in enumerate(changes):
        data = copy.deepcopy(listing)
        change(data)
        assert data != listing and closed(data) is False, i

# The receipt key and the reusable facts are the same on either route.
tool, target = base/"tool", base/"store/blink-clippy/v2-x"
tool.write_bytes(b"tool")
git = ["git", "-c", "user.name=Blink", "-c", "user.email=blink@example.invalid", "-c", "commit.gpgsign=false",
       "-c", "core.hooksPath=/dev/null"]
for shape, route in (("plain", QUICK), ("aside", BOTH)):
    root = base/shape/"ws"
    os.chdir(root)
    for step in (["init", "-q"], ["add", "-A"], ["commit", "-q", "-m", "fixed"]):
        start([*git, *step], check=True, capture_output=True)
    args = ["clippy", "--target-dir", str(target), "--no-deps", "--locked", "--offline"]
    closed, results = snap["closed_workspace"], []
    for check, expected in ((closed, route), (lambda _: False, BOTH)):
        snap["closed_workspace"] = check
        for workers in (1, 2, 3, 4):
            found, used = attempt(lambda: snap["identity"](str(tool), cargo, target, args, None, workers))
            assert used == expected, (shape, workers, used, found)
            results.append(found)
            again, used = attempt(lambda: snap["identity"](str(tool), cargo, target, args, None, workers, found[1]))
            assert used == [] and again[0] == found[0]
    snap["closed_workspace"] = closed
    assert all(r == results[0] for r in results), shape
for shape in ("outside", "patch-outside"):
    os.chdir(base/shape/"ws")
    for step in (["init", "-q"], ["add", "-A"], ["commit", "-q", "-m", "fixed"]):
        start([*git, *step], check=True, capture_output=True)
    for workers in (1, 2, 3, 4):
        found, used = attempt(lambda: snap["identity"](str(tool), cargo, target, args, None, workers))
        assert found == ("Unsupported", "external source tree") and used == BOTH, (shape, workers, found)
print("ok")
"##;

    #[test]
    fn quick_listing_agrees_with_the_complete_graph() {
        // Both helpers run alone, so each one carries the same check.
        let rule = |text: &'static str| {
            let start = text.find("def closed_workspace(").unwrap();
            &text[start..start + text[start..].find("\n\n\n").unwrap()]
        };
        let primer = include_str!("../src/lint/prime.py");
        assert_eq!(rule(HELPER), rule(primer));
        let Some(bed) = Bed::new("quick-listing") else {
            return;
        };
        let scratch = bed.out.0.join("scratch");
        fs::create_dir(&scratch).unwrap();
        let mut cmd = Command::new("python3");
        let run = bed
            .env(&mut cmd)
            .args(["-I", "-B", "-c", GRAPH, HELPER, primer])
            .arg(&scratch)
            .arg(env!("CARGO"))
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{stderr}");
        assert_eq!(run.stdout, b"ok\n");
    }

    // A version requirement is outside the quick listing. Cargo refuses it
    // before a receipt or a primed selection can exist.
    #[test]
    fn stale_requirement_never_yields_a_receipt_or_a_selection() {
        let Some(bed) = Bed::new("stale-requirement") else {
            return;
        };
        // 1. --record-lint (no external registry config allowed by snapshot policy).
        fs::create_dir_all(bed.p.0.join("member/src")).unwrap();
        bed.p.write("member/src/lib.rs", "");
        bed.p.write(
            "member/Cargo.toml",
            "[package]\nname='member'\nversion='1.0.0'\nedition='2021'\n",
        );
        let plain_manifest = |req: &str| {
            format!(
                "[package]\nname='lint_demo'\nversion='1.0.0'\nedition='2021'\n\
                 [dependencies]\nmember={{path='member',version='{req}'}}\n\
                 [workspace]\nmembers=['member']\n"
            )
        };
        bed.p.write("Cargo.toml", &plain_manifest("1"));
        let mut lock_cmd = Command::new(env!("CARGO"));
        bed.env(&mut lock_cmd);
        Project::checked(lock_cmd.args(["generate-lockfile", "--offline"]), 0);
        bed.p.write("Cargo.toml", &plain_manifest("2"));
        bed.git(&["add", "-A"]);
        bed.git(&["commit", "-q", "-m", "stale"]);
        {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
            bed.env(&mut cmd)
                .args(["blink", "clippy", "--target-dir"])
                .arg(bed.slot())
                .arg("--record-lint")
                .args(E2E);
            let run = cmd.output().unwrap();
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(!run.status.success(), "--record-lint {stderr}");
            assert!(!stderr.contains("private receipt"), "{stderr}");
            assert!(
                stderr.contains("Cargo.lock") || stderr.contains("failed to select a version"),
                "--record-lint expected lock/version error: {stderr}"
            );
            let parent = bed.slot().join("blink-clippy");
            if parent.exists() {
                for path in walk(&parent) {
                    assert!(path.extension().is_none_or(|e| e != "blink"), "{path:?}");
                }
                bed.clear();
            }
        }
        // 2. --prime-from-check with a reusable registry dependency so failure
        // proves lock/version refusal rather than absence of reusable metadata.
        let vendor = bed.out.0.join("vendor/stable");
        fs::create_dir_all(vendor.join("src")).unwrap();
        fs::write(
            vendor.join("Cargo.toml"),
            "[package]\nname='stable'\nversion='1.0.0'\nedition='2021'\n",
        )
        .unwrap();
        fs::write(vendor.join("src/lib.rs"), "pub fn s() -> u8 { 1 }\n").unwrap();
        fs::write(
            vendor.join(".cargo-checksum.json"),
            format!("{{\"files\":{{}},\"package\":\"{:064}\"}}", 0),
        )
        .unwrap();
        fs::write(
            bed.out.0.join("home/config.toml"),
            format!(
                "[source.crates-io]\nreplace-with='local'\n[source.local]\ndirectory='{}'\n",
                bed.out.0.join("vendor").display()
            ),
        )
        .unwrap();
        bed.p
            .write("member/src/lib.rs", "pub fn m() -> u8 { stable::s() }\n");
        bed.p.write(
            "member/Cargo.toml",
            "[package]\nname='member'\nversion='1.0.0'\nedition='2021'\n[dependencies]\nstable='1'\n",
        );
        let manifest = |req: &str| {
            format!(
                "[package]\nname='lint_demo'\nversion='1.0.0'\nedition='2021'\n\
                 [dependencies]\nmember={{path='member',version='{req}'}}\nstable='1'\n\
                 [workspace]\nmembers=['member']\n"
            )
        };
        bed.p.write("Cargo.toml", &manifest("1"));
        fs::remove_file(bed.p.0.join("Cargo.lock")).unwrap();
        let check = bed.out.0.join("check");
        for args in [
            vec!["generate-lockfile", "--offline"],
            vec!["check", "--workspace", "--all-targets", "--locked"],
        ] {
            let mut cmd = Command::new(env!("CARGO"));
            bed.env(&mut cmd).env("CARGO_TARGET_DIR", &check);
            Project::checked(cmd.args(args), 0);
        }
        bed.p.write("Cargo.toml", &manifest("2"));
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
        bed.env(&mut cmd)
            .args(["blink", "clippy", "--target-dir"])
            .arg(bed.slot())
            .arg("--prime-from-check")
            .arg(&check)
            .args(E2E);
        let run = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(!run.status.success(), "--prime-from-check {stderr}");
        assert!(
            !stderr.contains("Cargo left no reusable metadata"),
            "--prime-from-check failed for wrong reason: {stderr}"
        );
        assert!(
            stderr.contains("Cargo.lock") || stderr.contains("failed to select a version"),
            "--prime-from-check expected lock/version error: {stderr}"
        );
        let parent = bed.slot().join("blink-clippy");
        if parent.exists() {
            assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
            bed.clear();
        }
    }

    fn diagnostics(stdout: &[u8]) -> Vec<String> {
        let mut found = Vec::new();
        let mut finished = false;
        for line in stdout
            .split(|b| *b == b'\n')
            .filter(|l| l.starts_with(b"{"))
        {
            let v: Value = serde_json::from_slice(line).unwrap();
            match v["reason"].as_str() {
                Some("build-finished") => finished = v["success"] == true,
                Some("compiler-message") => {
                    let m = &v["message"];
                    if let Some(code) = m["code"]["code"].as_str() {
                        let span = m["spans"]
                            .as_array()
                            .and_then(|s| s.iter().find(|s| s["is_primary"] == true))
                            .cloned()
                            .unwrap_or_default();
                        found.push(format!(
                            "{} {} {code} {} {}:{}",
                            v["target"]["name"],
                            m["level"],
                            m["message"],
                            span["file_name"],
                            span["line_start"]
                        ));
                    }
                }
                _ => {}
            }
        }
        assert!(finished, "{}", String::from_utf8_lossy(stdout));
        found.sort();
        found
    }

    struct Bed {
        p: Project,
        out: Project,
    }

    impl Bed {
        fn new(test: &str) -> Option<Self> {
            let bed = Self {
                p: Project::new(test),
                out: Project::new(&format!("{test}-store")),
            };
            fs::create_dir(bed.out.0.join("home")).unwrap();
            let probe = bed
                .env(&mut Command::new(env!("CARGO")))
                .args(["clippy", "--version"])
                .output()
                .unwrap();
            if !probe.status.success() {
                eprintln!("skipping: Clippy is not installed for this toolchain");
                return None;
            }
            bed.p.write(
                "src/lib.rs",
                "mod extra;\npub use extra::*;\npub fn x(b: bool) -> bool {\n    if b { true } else { false }\n}\n",
            );
            bed.p.write(
                "src/extra.rs",
                "pub fn y(v: &Vec<u8>) -> usize {\n    v.len()\n}\n",
            );
            fs::create_dir(bed.p.0.join("tests")).unwrap();
            bed.p.write(
                "tests/t.rs",
                "#[test]\nfn t() {\n    assert!(lint_demo::x(true));\n}\n",
            );
            Project::checked(
                bed.env(&mut Command::new(env!("CARGO")))
                    .args(["generate-lockfile", "--offline"]),
                0,
            );
            bed.git(&["init", "-q"]);
            bed.git(&["add", "-A"]);
            bed.git(&["commit", "-q", "-m", "base"]);
            Some(bed)
        }

        // One fixed environment for Cargo, Blink, Git and the helper, so
        // that a direct helper run computes the same key as Blink.
        fn env<'a>(&self, cmd: &'a mut Command) -> &'a mut Command {
            for key in [
                "RUSTC_WRAPPER",
                "RUSTC_WORKSPACE_WRAPPER",
                "RUSTC",
                "RUSTDOC",
                "RUSTFLAGS",
                "CARGO_ENCODED_RUSTFLAGS",
                "CARGO_BUILD_RUSTC_WRAPPER",
                "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
                "CARGO_BUILD_RUSTC",
                "CARGO_BUILD_RUSTDOC",
                "CARGO_BUILD_TARGET",
                "CARGO_TARGET_DIR",
                "CARGO_BUILD_TARGET_DIR",
                "CARGO_BUILD_BUILD_DIR",
                "CLIPPY_CONF_DIR",
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_INDEX_FILE",
            ] {
                cmd.env_remove(key);
            }
            cmd.current_dir(&self.p.0)
                .env("CARGO", env!("CARGO"))
                .env("CARGO_HOME", self.out.0.join("home"))
                .env("CARGO_NET_OFFLINE", "true")
                .env("CARGO_TERM_COLOR", "never")
                .env("CARGO_BUILD_JOBS", "4")
        }

        fn git(&self, args: &[&str]) {
            Project::checked(
                self.env(&mut Command::new("git"))
                    .args([
                        "-c",
                        "user.name=Blink",
                        "-c",
                        "user.email=blink@example.invalid",
                    ])
                    .args([
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "core.hooksPath=/dev/null",
                    ])
                    .args(args),
                0,
            );
        }

        fn slot(&self) -> PathBuf {
            self.out.0.join("slot")
        }

        fn blink(&self, extra: &[&std::ffi::OsStr]) -> Output {
            let mut cmd = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
            self.env(&mut cmd)
                .args(["blink", "clippy", "--target-dir"])
                .arg(self.slot())
                .args(extra)
                .args(E2E);
            Project::checked(&mut cmd, 0)
        }

        fn oracle(&self, name: &str) -> Vec<String> {
            let mut cmd = Command::new(env!("CARGO"));
            self.env(&mut cmd)
                .arg("clippy")
                .args(E2E)
                .env("CARGO_TARGET_DIR", self.out.0.join(name));
            diagnostics(&Project::checked(&mut cmd, 0).stdout)
        }

        // Call the helper exactly as Blink does, with any worker count.
        fn helper(
            &self,
            tamper: Option<(&str, &std::path::Path)>,
            workers: &str,
            mode: &str,
            value: &std::path::Path,
        ) -> (String, String) {
            let mut plan = Command::new(env!("CARGO_BIN_EXE_cargo-blink"));
            self.env(&mut plan)
                .args(["blink", "clippy", "--plan", "--target-dir"])
                .arg(self.slot())
                .args(E2E);
            let plan: Value =
                serde_json::from_slice(&Project::checked(&mut plan, 0).stdout).unwrap();
            let mut cmd = Command::new("python3");
            self.env(&mut cmd).args(["-I", "-B", "-c"]);
            match tamper {
                None => cmd.arg(HELPER),
                Some((kind, victim)) => cmd.args([TAMPER, HELPER, kind]).arg(victim),
            };
            cmd.args([workers, mode])
                .arg(value)
                .arg(fs::canonicalize(env!("CARGO_BIN_EXE_cargo-blink")).unwrap())
                .arg(env!("CARGO"))
                .arg(plan["output_dir"].as_str().unwrap())
                .args(
                    plan["args"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|a| a.as_str().unwrap()),
                );
            let out = cmd.output().unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{stderr}");
            (
                String::from_utf8(out.stdout).unwrap().trim().to_owned(),
                stderr,
            )
        }

        // A miss leaves no selection and no partial copy behind.
        fn missed(&self, result: (String, String), reason: &str) {
            assert_eq!(result.0, "miss", "{}", result.1);
            assert!(
                result
                    .1
                    .contains(&format!("{reason}, running without a lint snapshot")),
                "{}",
                result.1
            );
            let parent = self.slot().join("blink-clippy");
            if parent.exists() {
                assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
                fs::remove_dir_all(self.slot()).unwrap();
            }
            assert!(!self.slot().exists());
        }

        fn append(&self, file: &str, extra: &str) {
            let path = self.p.0.join(file);
            let text = fs::read_to_string(&path).unwrap() + extra;
            fs::write(path, text).unwrap();
        }

        fn clear(&self) {
            fs::remove_dir_all(self.slot()).unwrap();
        }
    }

    #[test]
    fn recorded_lint_round_trips_through_copy_and_delta() {
        use std::ffi::OsStr;
        let Some(bed) = Bed::new("snapshot-e2e") else {
            return;
        };
        let slot = bed.slot();
        let base = bed.oracle("oracle-base");
        assert!(base.len() >= 2, "{base:?}");

        let record = bed.blink(&[OsStr::new("--record-lint")]);
        assert_eq!(diagnostics(&record.stdout), base);
        let stderr = String::from_utf8(record.stderr).unwrap();
        let receipt = stderr
            .lines()
            .find_map(|l| l.strip_prefix("Blink lint snapshot: private receipt "))
            .map(PathBuf::from)
            .unwrap_or_else(|| panic!("{stderr}"));
        let donor = bed.out.0.join("donor");
        fs::rename(&slot, &donor).unwrap();
        let pin = donor
            .join("blink-clippy")
            .join(receipt.file_name().unwrap());
        let recorded: Value = serde_json::from_slice(&fs::read(&pin).unwrap()).unwrap();
        // The input key is the same for every worker count.
        for workers in ["1", "2", "3", "4"] {
            let (key, _) = bed.helper(None, workers, "start", std::path::Path::new(""));
            assert_eq!(key, recorded["inputs"].as_str().unwrap());
        }

        // Exact restore through Blink, then through the helper with one worker.
        let hit = bed.blink(&[OsStr::new("--prime-from-lint"), pin.as_os_str()]);
        assert!(String::from_utf8_lossy(&hit.stderr).contains("verified private copy"));
        assert_eq!(diagnostics(&hit.stdout), base);
        bed.clear();
        for workers in ["1", "3"] {
            let (status, _) = bed.helper(None, workers, "restore", &pin);
            assert_eq!(status, "hit");
            bed.clear();
        }

        // One edit, through Blink and through the serial helper.
        let lib = bed.p.0.join("src/lib.rs");
        bed.append(
            "src/lib.rs",
            "pub fn z(n: u32) -> bool {\n    if n > 3 { true } else { false }\n}\n",
        );
        let one = bed.oracle("oracle-one");
        assert_ne!(one, base);
        let delta = bed.blink(&[OsStr::new("--prime-from-base"), pin.as_os_str()]);
        assert!(
            String::from_utf8_lossy(&delta.stderr)
                .contains("delta verified 1 edited Rust source file(s)")
        );
        assert_eq!(diagnostics(&delta.stdout), one);
        bed.clear();
        let (status, stderr) = bed.helper(None, "1", "delta", &pin);
        assert_eq!(status, "hit");
        assert!(stderr.contains("delta verified 1 edited Rust source file(s)"));
        bed.clear();
        // An edit that changes while the copy is made is a clean miss.
        let edited = fs::read_to_string(&lib).unwrap();
        for workers in ["1", "4"] {
            let result = bed.helper(Some(("source", lib.as_path())), workers, "delta", &pin);
            bed.missed(result, "inputs changed during copy");
            fs::write(&lib, &edited).unwrap();
        }

        // Several edits, including an integration test.
        bed.append(
            "src/extra.rs",
            "pub fn w(v: &Vec<u16>) -> usize {\n    v.len()\n}\n",
        );
        bed.append(
            "tests/t.rs",
            "#[test]\nfn u() {\n    let n = lint_demo::y(&vec![1]);\n    assert!(if n > 0 { true } else { false });\n}\n",
        );
        let three = bed.oracle("oracle-three");
        assert_ne!(three, one);
        let delta = bed.blink(&[OsStr::new("--prime-from-base"), pin.as_os_str()]);
        assert!(
            String::from_utf8_lossy(&delta.stderr)
                .contains("delta verified 3 edited Rust source file(s)")
        );
        assert_eq!(diagnostics(&delta.stdout), three);
        bed.clear();

        // An edit older than the donor outputs never reuses the donor.
        fs::File::options()
            .write(true)
            .open(&lib)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000))
            .unwrap();
        let cold = bed.blink(&[OsStr::new("--prime-from-base"), pin.as_os_str()]);
        assert!(
            String::from_utf8_lossy(&cold.stderr)
                .contains("newer than every copied output, running without a lint snapshot")
        );
        assert_eq!(diagnostics(&cold.stdout), three);
        bed.clear();
        bed.git(&["checkout", "-q", "--", "."]);

        // Changed inputs and a changed private copy are clean misses.
        bed.p.write("notes.txt", "untracked\n");
        let result = bed.helper(None, "4", "restore", &pin);
        bed.missed(result, "untracked or ignored input");
        fs::remove_file(bed.p.0.join("notes.txt")).unwrap();
        let extra = bed.p.0.join("src/extra.rs");
        for workers in ["1", "4"] {
            let result = bed.helper(Some(("source", extra.as_path())), workers, "restore", &pin);
            bed.missed(result, "inputs changed during copy");
            bed.git(&["checkout", "-q", "--", "."]);
            let result = bed.helper(Some(("copy", extra.as_path())), workers, "restore", &pin);
            bed.missed(result, "copy content changed");
        }
        let (status, _) = bed.helper(None, "4", "restore", &pin);
        assert_eq!(status, "hit");
        bed.clear();

        // A changed donor is refused, and Cargo still runs from scratch.
        let selection = donor
            .join("blink-clippy")
            .join(recorded["selection"].as_str().unwrap());
        let mut files: Vec<_> = walk(&selection);
        files.sort_by_key(|p| std::cmp::Reverse(fs::metadata(p).unwrap().len()));
        let victim = &files[0];
        let mut bytes = fs::read(victim).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        fs::write(victim, &bytes).unwrap();
        let cold = bed.blink(&[OsStr::new("--prime-from-lint"), pin.as_os_str()]);
        assert!(
            String::from_utf8_lossy(&cold.stderr)
                .contains("copy content changed, running without a lint snapshot")
        );
        assert_eq!(diagnostics(&cold.stdout), base);
        bed.clear();
        bytes.push(0);
        fs::write(victim, &bytes).unwrap();
        let result = bed.helper(None, "4", "restore", &pin);
        bed.missed(result, "donor changed");
    }

    fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files.extend(walk(&path));
            } else {
                files.push(path);
            }
        }
        files
    }

    mod primer {
        use super::*;
        use std::collections::BTreeMap;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        use std::path::Path;

        const PRIMER: &str = include_str!("../src/lint/prime.py");
        // Runs the primer with one fault injected at a fixed point.
        const FAULT: &str = r##"import os, sys, threading
from pathlib import Path

prime = {"__name__": "blink_primer_fault"}
exec(compile(sys.argv[1], "prime.py", "exec"), prime)
kind = sys.argv[2]
copy, clean, scan = prime["duplicate"], prime["clean_copy"], prime["tree"]
w3_done = threading.Event()
source_scans = 0
scan_lock = threading.Lock()


def tree(root):
    global source_scans
    result = scan(root)
    if str(root) == source_root:
        with scan_lock:
            source_scans += 1
            if source_scans >= 2:
                w3_done.set()
    return result


def smallest(root):
    return min((p for p in Path(root).rglob("*.d")), key=str)


def grow(path):
    with open(path, "ab") as f:
        f.write(b"# changed\n")


def duplicate(source, clone, *rest):
    if kind == "before-copy":
        grow(smallest(source))
    copy(source, clone, *rest)
    if kind == "after-copy":
        grow(smallest(source))
    elif kind == "new-directory":
        (Path(source)/"debug/added").mkdir()
    elif kind == "copy":
        grow(smallest(clone))
    elif kind == "linked":
        path = smallest(clone)
        path.unlink()
        os.link(smallest(source), path)


def clean_copy(*args):
    if kind != "no-cleanup":
        clean(*args)
    if kind == "after-cleanup":
        assert w3_done.wait(30), "W3 did not finish before W5 fault injection"
        grow(smallest(source_root))
    elif kind == "bare-rmeta-w4":
        clone = Path(args[3][1])
        for folder, _, names in os.walk(clone / "debug"):
            for name in names:
                if name.endswith(".rmeta"):
                    (Path(folder) / name).unlink()
        other = clone / "debug/other"
        other.mkdir(parents=True, exist_ok=True)
        (other / ".rmeta").write_bytes(b"bare")


source_root = sys.argv[5]
prime["duplicate"], prime["clean_copy"], prime["tree"] = duplicate, clean_copy, tree
try:
    prime["cli"](sys.argv[3:])
except ValueError as error:
    print(error, file=sys.stderr)
    sys.exit(2)
"##;
        // Copies a fixed tree with every copy method and checks each fact.
        const COPY: &str = r##"import errno, fcntl, os, shutil, stat, sys, tempfile
from pathlib import Path

prime = {"__name__": "blink_primer_copy"}
exec(compile(sys.argv[1], "prime.py", "exec"), prime)
base = Path(sys.argv[2]).resolve(strict=True)
source = base/"source"
sizes = [0, 1, 4096, 65537, 1024 * 1024 + 3, 2 * 1024 * 1024 + 7]
folders = ["debug", "debug/deps", "debug/odd name \u00e9", "debug/readonly", "debug/empty"]
for f in folders:
    (source/f).mkdir(parents=True)
for i in range(40):
    p = source/folders[i % 4]/f"out-{i:02d}"
    p.write_bytes(bytes([i + 1]) * sizes[i % len(sizes)])
    os.chmod(p, [0o644, 0o755, 0o600, 0o444][i % 4])
    os.utime(p, ns=(1_600_000_000_000_000_000, 1_600_000_000_123_456_789 + i))
(Path(os.fsdecode(os.fsencode(str(source/"debug/deps")) + b"/raw-\xff"))).write_bytes(b"raw")
os.link(source/"debug/readonly/out-03", source/"debug/deps/linked")
os.chmod(source/"debug/readonly", 0o500)
os.utime(source/"debug/deps", ns=(1, 1_500_000_000_000_000_001))
initial = prime["tree"](source)
folders, files, _ = initial
assert len(files) == 42 and len(folders) == 6


def refuse(code):
    def call(*_):
        raise OSError(code, os.strerror(code))
    return call


def verify(copy, label):
    assert prime["same_copy"](initial, prime["tree"](copy)), label
    for rel, s in files.items():
        assert (source/rel).read_bytes() == (copy/rel).read_bytes(), (label, rel)
    for rel, s in folders.items():
        t = os.lstat(copy/rel)
        assert (t.st_mode, t.st_mtime_ns) == (s.st_mode, s.st_mtime_ns), (label, rel)
    assert os.lstat(copy/"debug/readonly/out-03").st_ino == os.lstat(copy/"debug/deps/linked").st_ino
    assert prime["unchanged"](initial, prime["tree"](source)), label
    os.chmod(copy/"debug/readonly", 0o700)


def partial(fd, out, size, *at):
    # The first bytes arrive, then the file system refuses the rest.
    if at[0]:
        raise OSError(errno.EXDEV, "cross-device")
    return real[1](fd, out, min(size, 4096), *at)


real = fcntl.ioctl, os.copy_file_range, os.pwrite
cross = refuse(errno.EXDEV)
methods = {"clone": real[:2], "range": (cross, real[1]), "read": (cross, cross), "resume": (cross, partial)}
for name, (fcntl.ioctl, os.copy_file_range) in methods.items():
    for workers in (2, 3, 4):
        copy = base/f"{name}-{workers}"
        prime["replicate"](str(source), str(copy), folders, files, workers)
        verify(copy, (name, workers))

# Short writes are continued, and a write without progress is an error.
fcntl.ioctl, os.copy_file_range = cross, cross
os.pwrite = lambda fd, data, at: real[2](fd, data[:70_000], at)
prime["replicate"](str(source), str(base/"short"), folders, files, 4)
verify(base/"short", "short")
os.pwrite = lambda *_: 0
try:
    prime["replicate"](str(source), str(base/"stuck"), folders, files, 4)
except OSError as error:
    assert str(error) == "zero-byte write", error
else:
    raise AssertionError("accepted a write without progress")
fcntl.ioctl, os.copy_file_range, os.pwrite = real

# A single worker and small trees use cp.
prime["duplicate"](source, base/"cp", folders, files, 1)
verify(base/"cp", "cp")

# A second file system, when the host has one, without any replacement.
shm = Path("/dev/shm")
if shm.is_dir() and os.access(shm, os.W_OK) and shm.stat().st_dev != base.stat().st_dev:
    with tempfile.TemporaryDirectory(dir=shm, prefix="blink-copy-") as other:
        prime["replicate"](str(source), other + "/copy", folders, files, 4)
        verify(Path(other)/"copy", "cross")

# Changed, replaced and linked sources are refused.
victim = source/"debug/deps/out-01"
for change in ("grow", "replace", "link"):
    kept = base/"kept"
    shutil.copy2(victim, kept)
    before = prime["tree"](source)
    if change == "grow":
        with open(victim, "ab") as f:
            f.write(b"x")
    else:
        victim.unlink()
        shutil.copy2(kept, victim) if change == "replace" else victim.symlink_to(kept)
    try:
        prime["replicate"](str(source), str(base/change), before[0], before[1], 4)
    except (ValueError, OSError):
        pass
    else:
        raise AssertionError(change)
    if change == "link":
        try:
            prime["tree"](source)
        except ValueError as error:
            assert "only ordinary files" in str(error), error
        else:
            raise AssertionError("followed a link")
    else:
        assert not prime["unchanged"](before, prime["tree"](source)), change
for argv in ([], ["0"], ["5"], ["04"], [""]):
    try:
        prime["cli"](argv)
    except ValueError as error:
        assert str(error) == "unexpected worker count", error
    else:
        raise AssertionError(argv)
print("ok")
"##;

        // Read-only directories would stop the removal of a project.
        struct Writable(Vec<PathBuf>);
        impl Drop for Writable {
            fn drop(&mut self) {
                let _ = Command::new("chmod")
                    .args(["-R", "u+rwx"])
                    .args(&self.0)
                    .status();
            }
        }

        #[test]
        fn every_copy_method_keeps_the_checked_tree() {
            let out = Project::new("primer-copy");
            let _open = Writable(vec![out.0.clone()]);
            let scratch = out.0.join("scratch");
            fs::create_dir(&scratch).unwrap();
            let run = Command::new("python3")
                .args(["-I", "-B", "-c", COPY, PRIMER])
                .arg(&scratch)
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(run.status.success(), "{stderr}");
            assert_eq!(run.stdout, b"ok\n");
        }

        // A workspace with two members, an excluded local package with a
        // build script and a registry package from a directory source.
        fn checked(test: &str) -> Option<(Bed, PathBuf)> {
            let bed = Bed::new(test)?;
            let vendor = bed.out.0.join("vendor/stable");
            for dir in [
                bed.p.0.join("member/src"),
                bed.p.0.join("aside/src"),
                vendor.join("src"),
            ] {
                fs::create_dir_all(dir).unwrap();
            }
            let package = |name: &str, rest: &str| {
                format!("[package]\nname='{name}'\nversion='1.0.0'\nedition='2021'\n{rest}")
            };
            fs::write(vendor.join("Cargo.toml"), package("stable", "")).unwrap();
            fs::write(vendor.join("src/lib.rs"), "pub fn s() -> u8 { 1 }\n").unwrap();
            fs::write(
                vendor.join(".cargo-checksum.json"),
                format!("{{\"files\":{{}},\"package\":\"{:064}\"}}", 0),
            )
            .unwrap();
            fs::write(
                bed.out.0.join("home/config.toml"),
                format!(
                    "[source.crates-io]\nreplace-with='local'\n[source.local]\ndirectory='{}'\n",
                    bed.out.0.join("vendor").display()
                ),
            )
            .unwrap();
            bed.p.write(
                "Cargo.toml",
                &package(
                    "lint_demo",
                    "[dependencies]\nmember={path='member'}\naside={path='aside'}\nstable='1'\n\
                     [workspace]\nmembers=['member']\nexclude=['aside']\n",
                ),
            );
            bed.p.write(
                "member/Cargo.toml",
                &package("member", "[dependencies]\nstable='1'\n"),
            );
            bed.p.write(
                "member/src/lib.rs",
                "pub fn m(v: &Vec<u8>) -> usize {\n    v.len() + stable::s() as usize\n}\n",
            );
            bed.p.write("aside/Cargo.toml", &package("aside", ""));
            bed.p.write("aside/build.rs", "fn main() {}\n");
            bed.p
                .write("aside/src/lib.rs", "pub fn a(b: bool) -> bool { b }\n");
            bed.append(
                "src/lib.rs",
                "pub fn all() -> usize {\n    member::m(&vec![stable::s()]) + aside::a(true) as usize\n}\n",
            );
            fs::remove_file(bed.p.0.join("Cargo.lock")).unwrap();
            let check = bed.out.0.join("check");
            for args in [
                vec!["generate-lockfile", "--offline"],
                vec!["check", "--workspace", "--all-targets", "--locked"],
            ] {
                let mut cmd = Command::new(env!("CARGO"));
                bed.env(&mut cmd).env("CARGO_TARGET_DIR", &check);
                Project::checked(cmd.args(args), 0);
            }
            // Cargo leaves these alone. Blink has to copy them faithfully.
            let sealed = check.join("debug/readonly");
            fs::create_dir(&sealed).unwrap();
            fs::write(sealed.join("kept"), "kept").unwrap();
            fs::hard_link(sealed.join("kept"), check.join("debug/linked")).unwrap();
            fs::set_permissions(&sealed, fs::Permissions::from_mode(0o500)).unwrap();
            assert!(walk(&check).len() >= 16);
            Some((bed, check))
        }

        type Facts = (u32, u64, i64, i64, u64, u64, Option<Vec<u8>>);

        fn snapshot(root: &Path) -> BTreeMap<PathBuf, Facts> {
            fn visit(root: &Path, path: &Path, all: &mut BTreeMap<PathBuf, Facts>) {
                let s = fs::symlink_metadata(path).unwrap();
                let data = s.is_file().then(|| fs::read(path).unwrap());
                let name = path.strip_prefix(root).unwrap().to_owned();
                let size = if s.is_file() { s.size() } else { 0 };
                let facts = (
                    s.mode(),
                    size,
                    s.mtime(),
                    s.mtime_nsec(),
                    s.dev(),
                    s.ino(),
                    data,
                );
                all.insert(name, facts);
                if s.is_dir() {
                    for entry in fs::read_dir(path).unwrap() {
                        visit(root, &entry.unwrap().path(), all);
                    }
                }
            }
            let mut all = BTreeMap::new();
            visit(root, root, &mut all);
            all
        }

        fn packages(root: &Path, kind: &str) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(root.join("debug").join(kind))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .map(|n| n.rsplit_once('-').unwrap().0.to_owned())
                .collect();
            names.sort();
            names.dedup();
            names
        }

        // Call the primer exactly as Blink does, with any worker count.
        fn prime(
            bed: &Bed,
            fault: Option<&str>,
            workers: &str,
            source: &Path,
        ) -> (PathBuf, Output) {
            let base = bed.slot().join("blink-clippy");
            let out = base.join(format!("v2-{:064}", 0));
            let mut cmd = Command::new("python3");
            bed.env(&mut cmd).args(["-I", "-B", "-c"]);
            match fault {
                None => cmd.arg(PRIMER),
                Some(kind) => cmd.args([FAULT, PRIMER, kind]),
            };
            cmd.args([workers, env!("CARGO")]).arg(source).arg(&out);
            (out, cmd.output().unwrap())
        }

        #[test]
        fn primed_clippy_matches_fresh_cargo_and_reuses_the_registry() {
            let Some((bed, check)) = checked("primer-e2e") else {
                return;
            };
            let _open = Writable(vec![bed.out.0.clone()]);
            let base = bed.oracle("oracle");
            for (target, lint) in [("lint_demo", "needless_bool"), ("lint_demo", "ptr_arg")] {
                assert!(
                    base.iter()
                        .any(|d| d.contains(target) && d.contains(&format!("clippy::{lint}"))),
                    "{base:?}"
                );
            }
            let before = snapshot(&check);
            for jobs in ["-j1", "-j4"] {
                let run = bed.blink(&[
                    jobs.as_ref(),
                    "--prime-from-check".as_ref(),
                    check.as_os_str(),
                ]);
                assert_eq!(diagnostics(&run.stdout), base, "{jobs}");
                // Only the registry package is taken from the check.
                let mut fresh = BTreeMap::new();
                for line in run.stdout.split(|b| *b == b'\n') {
                    let Ok(v) = serde_json::from_slice::<Value>(line) else {
                        continue;
                    };
                    if v["reason"] == "compiler-artifact" {
                        let name = v["target"]["name"].as_str().unwrap().to_owned();
                        let all = fresh.entry(name).or_insert(true);
                        *all &= v["fresh"].as_bool().unwrap();
                    }
                }
                for (name, expected) in [
                    ("stable", true),
                    ("member", false),
                    ("aside", false),
                    ("lint_demo", false),
                ] {
                    assert_eq!(fresh.get(name), Some(&expected), "{jobs} {name} {fresh:?}");
                }
                assert!(snapshot(&check) == before, "changed check target");
                Writable(vec![bed.slot()]);
                bed.clear();
            }
        }

        #[test]
        fn primer_cleans_local_packages_in_a_private_copy() {
            let Some((bed, check)) = checked("primer-copy-facts") else {
                return;
            };
            let _open = Writable(vec![bed.out.0.clone()]);
            let before = snapshot(&check);
            let known = packages(&check, ".fingerprint");
            assert_eq!(known, ["aside", "lint_demo", "member", "stable"]);
            assert_eq!(packages(&check, "build"), ["aside"]);
            let mut results = Vec::new();
            for workers in ["1", "2", "3", "4"] {
                let (out, run) = prime(&bed, None, workers, &check);
                let stderr = String::from_utf8_lossy(&run.stderr);
                assert!(run.status.success(), "{workers} {stderr}");
                assert_eq!(packages(&out, ".fingerprint"), ["stable"]);
                assert!(packages(&out, "build").is_empty());
                let copy = snapshot(&out);
                let inodes = |tree: &BTreeMap<PathBuf, Facts>| {
                    tree.values()
                        .map(|f| (f.4, f.5))
                        .collect::<std::collections::BTreeSet<_>>()
                };
                assert!(inodes(&copy).is_disjoint(&inodes(&before)));
                // What Cargo keeps has the exact bytes, mode and time.
                let mut kept = 0;
                for (path, facts) in &copy {
                    if facts.6.is_some() && path.starts_with("debug/deps") {
                        let old = &before[path];
                        assert_eq!((facts.0, facts.2, facts.3), (old.0, old.2, old.3));
                        assert!(facts.6 == old.6, "{}", path.display());
                        let name = path.file_name().unwrap().to_str().unwrap();
                        assert!(name.contains("stable-"), "{name}");
                        kept += name.ends_with(".rmeta") as usize;
                    }
                }
                assert_eq!(kept, 1);
                let (sealed, file) = (Path::new("debug/readonly"), Path::new("debug/linked"));
                assert_eq!(copy[sealed].0 & 0o7777, 0o500);
                assert_eq!(copy[sealed].2, before[sealed].2);
                assert_eq!(copy[&sealed.join("kept")].5, copy[file].5);
                assert!(snapshot(&check) == before, "changed check target");
                results.push(copy.into_keys().collect::<Vec<_>>());
                let parent = out.parent().unwrap();
                assert_eq!(fs::read_dir(parent).unwrap().count(), 1);
                // A second primer never replaces a selection.
                let (_, again) = prime(&bed, None, workers, &check);
                assert!(!again.status.success());
                Writable(vec![bed.slot()]);
                bed.clear();
            }
            assert!(results.windows(2).all(|pair| pair[0] == pair[1]));
        }

        #[test]
        fn primer_receives_the_worker_count_first() {
            let p = Project::new("primer-argv");
            let out = Project::new("primer-argv-stubs");
            p.write("Cargo.lock", "version = 4\n");
            let source = out.0.join("check");
            fs::create_dir(&source).unwrap();
            let stub = out.0.join("python3");
            out.write(
                "python3",
                "#!/bin/sh\nshift 4\nprintf '%s\\n' \"$@\" > \"$TRACE\"\nexit 1\n",
            );
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o700)).unwrap();
            let trace = out.0.join("trace");
            for (jobs, most) in [("-j1", 1), ("-j2", 2), ("-j12", 4)] {
                let command = |plan: bool| {
                    let mut cmd = p.command();
                    cmd.env("BLINK_MEMORY_MIB", "7168")
                        .env("PATH", &out.0)
                        .env("TRACE", &trace)
                        .args(plan.then_some("--plan"))
                        .args([jobs, "--target-dir"])
                        .arg(out.0.join("lint"))
                        .arg("--prime-from-check")
                        .arg(&source)
                        .args(LOCKED);
                    cmd
                };
                let plan = Project::checked(&mut command(true), 0);
                let plan: Value = serde_json::from_slice(&plan.stdout).unwrap();
                let grant = plan["jobs"]["effective"].as_u64().unwrap();
                let workers = grant.min(plan["limits"]["cpu"].as_u64().unwrap()).min(4);
                assert!((1..=most).contains(&workers));
                let run = command(false).output().unwrap();
                assert!(!run.status.success());
                let seen = fs::read_to_string(&trace).unwrap();
                let expected = [
                    workers.to_string().as_str(),
                    env!("CARGO"),
                    source.to_str().unwrap(),
                    plan["output_dir"].as_str().unwrap(),
                ]
                .join("\n");
                assert_eq!(seen.trim_end(), expected);
            }
        }

        #[test]
        fn primer_faults_never_create_a_selection() {
            let Some((bed, check)) = checked("primer-faults") else {
                return;
            };
            let _open = Writable(vec![bed.out.0.clone()]);
            let donor = bed.out.0.join("donor");
            let renew = || {
                if donor.exists() {
                    Writable(vec![donor.clone()]);
                    fs::remove_dir_all(&donor).unwrap();
                }
                Project::checked(Command::new("cp").arg("-a").args([&check, &donor]), 0);
            };
            let refused = |fault: Option<&str>, workers: &str, reason: &str| {
                let (out, run) = prime(&bed, fault, workers, &donor);
                let stderr = String::from_utf8_lossy(&run.stderr);
                assert_eq!(run.status.code(), Some(2), "{fault:?} {workers} {stderr}");
                assert!(stderr.contains(reason), "{fault:?} {workers} {stderr}");
                // Neither a selection nor a partial copy is left behind.
                assert!(fs::symlink_metadata(&out).is_err());
                let parent = out.parent().unwrap();
                if parent.exists() {
                    assert_eq!(fs::read_dir(parent).unwrap().count(), 0);
                }
            };
            for workers in ["1", "4"] {
                for (fault, reason) in [
                    ("before-copy", "copy"),
                    ("after-copy", "check target changed during copy"),
                    ("new-directory", "check target changed during copy"),
                    ("copy", "incomplete or linked copy"),
                    ("linked", "incomplete or linked copy"),
                    ("no-cleanup", "Cargo left a local package fingerprint"),
                    ("after-cleanup", "source integrity failed"),
                    ("bare-rmeta-w4", "Cargo left no reusable metadata"),
                ] {
                    renew();
                    refused(Some(fault), workers, reason);
                }
                // A target without a finished check (including a bare `.rmeta` file).
                let incomplete = "expected a completed debug check";
                renew();
                fs::remove_dir_all(donor.join("debug/.fingerprint")).unwrap();
                refused(None, workers, incomplete);
                renew();
                for path in walk(&donor.join("debug/deps")) {
                    if path.extension().is_some_and(|e| e == "rmeta") {
                        fs::remove_file(path).unwrap();
                    }
                }
                refused(None, workers, incomplete);
                fs::write(donor.join("debug/deps/.rmeta"), b"bare").unwrap();
                refused(None, workers, incomplete);
                renew();
                std::os::unix::fs::symlink("linked", donor.join("debug/alias")).unwrap();
                refused(None, workers, "only ordinary files and directories");
                // A lock file that does not fit the workspace stops Cargo's
                // graph query while the copy is being made.
                renew();
                let lock = fs::read(bed.p.0.join("Cargo.lock")).unwrap();
                bed.p.write("Cargo.lock", "version = 4\n");
                refused(None, workers, "Blink could not prepare");
                fs::write(bed.p.0.join("Cargo.lock"), lock).unwrap();
                // A compiler wrapper that creates and logs inside CARGO_TARGET_DIR
                // during cargo metadata must not race copy/W2 on the cloned target.
                renew();
                let wrapper = bed.out.0.join(format!("log-wrapper-{workers}.sh"));
                let wrap_trace = bed.out.0.join(format!("log-wrapper-{workers}.trace"));
                let _ = fs::remove_file(&wrap_trace);
                fs::write(
                    &wrapper,
                    "#!/bin/sh\nset -eu\nif [ -n \"${CARGO_TARGET_DIR:-}\" ]; then\n  mkdir -p \"$CARGO_TARGET_DIR\"\n  printf 'wrap\\n' >> \"$CARGO_TARGET_DIR/wrapper.log\"\n  printf '%s\\n' \"$CARGO_TARGET_DIR\" >> \"$WRAP_TRACE\"\nfi\nexec \"$@\"\n",
                )
                .unwrap();
                fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();
                let wrap_out = bed
                    .slot()
                    .join("blink-clippy")
                    .join(format!("v2-{}", "b".repeat(64)));
                let mut wrap_cmd = Command::new("python3");
                bed.env(&mut wrap_cmd)
                    .env("RUSTC_WRAPPER", &wrapper)
                    .env("WRAP_TRACE", &wrap_trace)
                    .args(["-I", "-B", "-c", PRIMER, workers, env!("CARGO")])
                    .arg(&donor)
                    .arg(&wrap_out);
                let wrap_run = wrap_cmd.output().unwrap();
                assert!(
                    wrap_run.status.success(),
                    "logging wrapper failed at workers={workers}: {}",
                    String::from_utf8_lossy(&wrap_run.stderr)
                );
                assert!(wrap_out.is_dir());
                let trace_text = fs::read_to_string(&wrap_trace).unwrap();
                assert!(
                    trace_text.lines().any(|line| line.ends_with("/meta")),
                    "expected metadata probe to run isolated in /meta: {trace_text}"
                );
                Writable(vec![wrap_out.clone()]);
                fs::remove_dir_all(&wrap_out).unwrap();
            }
        }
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
fn clippy_observes_member_msrv_and_description_separately() {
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
    assert_ne!(low, key("rust-version='1.65'", "second"));
    assert_eq!(low, key("rust-version='1.65'", "first"));
    let mut seen = std::collections::BTreeSet::from([low.as_str().unwrap().to_owned()]);
    for version in ["rust-version='1.80'", "rust-version.workspace=true", ""] {
        let scope = key(version, "first");
        assert!(seen.insert(scope.as_str().unwrap().to_owned()), "{version}");
    }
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

// Package metadata is an input to Clippy's Cargo lints, but rustc does not
// track it. A changed answer must select another private target.
// Together with a description and a README, these fields satisfy
// clippy::cargo_common_metadata, so each edit below is one denial.
const SAMPLE: &str = "[package]\nname='sample'\nversion='0.1.0'\nedition='2021'\nlicense='MIT'\nrepository='https://example.invalid/sample'\nkeywords=['sample']\ncategories=['development-tools']\n";
const ABOUT: &str = "description='sample crate'\n";
const LINT_SAMPLE: &[&str] = &["--no-deps", "-p", "sample", "--lib"];

fn named(name: &str) -> String {
    SAMPLE.replacen("sample", name, 1)
}

fn described(name: &str) -> String {
    named(name) + ABOUT
}

impl Project {
    fn member(&self, dir: &str, manifest: &str) {
        fs::create_dir_all(self.0.join(dir).join("src")).unwrap();
        self.write(&format!("{dir}/src/lib.rs"), "pub fn x() {}\n");
        self.write(&format!("{dir}/Cargo.toml"), manifest);
    }
    fn package(test: &str, dir: &str, root: &str, manifest: &str) -> Self {
        let p = Self::new(test);
        p.write("Cargo.toml", root);
        p.member(dir, manifest);
        p
    }
    // A directory without the default package.
    fn bare(test: &str) -> Self {
        let p = Self::new(test);
        fs::remove_file(p.0.join("Cargo.toml")).unwrap();
        fs::remove_dir_all(p.0.join("src")).unwrap();
        p
    }
    // Plan from a subdirectory. Any attempt to start Cargo fails the test.
    fn scope_in(&self, dir: &str, args: &[&str]) -> String {
        let out = Self::checked(
            self.command()
                .current_dir(self.0.join(dir))
                .env("CARGO", self.0.join("unreachable"))
                .arg("--plan")
                .args(args),
            0,
        );
        let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
        let scope = plan["cache_scope"].as_str().unwrap().to_owned();
        let digest = scope.strip_prefix("v2-").unwrap();
        assert_eq!(digest.len(), 64);
        assert!(
            digest
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
        );
        self.untouched();
        scope
    }
    fn sample_scope(&self) -> String {
        self.scope_in(".", LINT_SAMPLE)
    }
    fn untouched(&self) {
        for path in ["seed", "intermediates", "target", "cargo"] {
            assert!(!self.0.join(path).exists(), "{path}");
        }
    }
    fn refused_in(&self, dir: &str, reason: &str) {
        for mode in ["--plan", "--print", "--locked"] {
            let out = Self::checked(
                self.command()
                    .current_dir(self.0.join(dir))
                    .env("CARGO", self.0.join("unreachable"))
                    .arg(mode)
                    .args(LINT_SAMPLE),
                2,
            );
            let text = String::from_utf8(out.stderr).unwrap();
            assert!(text.contains(reason), "{mode}: {text}");
            assert!(out.stdout.is_empty());
        }
        self.untouched();
    }
    fn refused(&self, reason: &str) {
        self.refused_in(".", reason);
    }
    // A, B, B, A for one edit to one file.
    fn edit_changes_scope(&self, file: &str, edited: &str, key: impl Fn() -> String) {
        let original = fs::read_to_string(self.0.join(file)).unwrap();
        assert_ne!(original, edited);
        let before = key();
        self.write(file, edited);
        let changed = key();
        assert_ne!(before, changed, "{file}");
        assert_eq!(changed, key(), "{file}");
        self.write(file, &original);
        assert_eq!(before, key(), "{file}");
    }
    // Present, absent, present for a file that only has to exist.
    fn presence_changes_scope(&self, file: &str, key: impl Fn() -> String) {
        let path = self.0.join(file);
        let words = fs::read_to_string(&path).unwrap();
        let present = key();
        fs::remove_file(&path).unwrap();
        assert_ne!(present, key(), "{file}");
        self.write(file, &words);
        assert_eq!(present, key(), "{file}");
    }
}

#[test]
fn member_description_selects_another_scope_on_every_membership_route() {
    let plain = described("sample");
    let client = described("client");
    for (name, dir, root) in [
        (
            "listed",
            "sample",
            "[workspace]\nmembers=['sample']\n".to_owned(),
        ),
        (
            "glob",
            "crates/sample",
            "[workspace]\nmembers=['crates/*']\n".to_owned(),
        ),
        (
            "implied",
            "sample",
            format!("{client}[workspace]\n[dependencies]\nsample={{path='sample'}}\n"),
        ),
        (
            "shared-dependency",
            "sample",
            format!(
                "{client}[workspace]\n[workspace.dependencies]\nsample={{path='sample'}}\n[dependencies]\nsample.workspace=true\n"
            ),
        ),
    ] {
        let p = Project::package(&format!("about-{name}"), dir, &root, &plain);
        p.write("README.md", "Client\n");
        p.write(&format!("{dir}/README.md"), "Sample\n");
        let file = format!("{dir}/Cargo.toml");
        for edited in [
            SAMPLE.to_owned(),
            format!("{SAMPLE}description='other'\n"),
            format!("{SAMPLE}description=''\n"),
        ] {
            p.edit_changes_scope(&file, &edited, || p.sample_scope());
            p.edit_changes_scope(&file, &edited, || p.scope_in(dir, LINT_SAMPLE));
            p.edit_changes_scope(&file, &edited, || {
                p.scope_in(".", &["--no-deps", "--lib", "--manifest-path", &file])
            });
        }
    }
}

#[test]
fn sibling_member_description_selects_another_scope() {
    let p = Project::bare("about-sibling");
    p.member("sample", &format!("{SAMPLE}workspace='../ws'\n{ABOUT}"));
    p.write("sample/README.md", "Sample\n");
    fs::create_dir(p.0.join("ws")).unwrap();
    p.write("ws/Cargo.toml", "[workspace]\nmembers=['../sample']\n");
    let edited = format!("{SAMPLE}workspace='../ws'\n");
    for dir in ["ws", "sample"] {
        p.edit_changes_scope("sample/Cargo.toml", &edited, || {
            p.scope_in(dir, LINT_SAMPLE)
        });
    }
    p.edit_changes_scope("sample/Cargo.toml", &edited, || {
        p.scope_in(".", &["--lib", "--manifest-path", "sample/Cargo.toml"])
    });
    // README discovery follows the member outside the workspace directory.
    p.presence_changes_scope("sample/README.md", || p.scope_in("ws", LINT_SAMPLE));
}

#[test]
fn inherited_description_tracks_the_definition_and_the_opt_in() {
    let root = "[workspace]\nmembers=['sample']\n[workspace.package]\n";
    let p = Project::package(
        "about-inherited",
        "sample",
        &format!("{root}{ABOUT}"),
        &format!("{SAMPLE}description.workspace=true\n"),
    );
    p.write("sample/README.md", "Sample\n");
    p.edit_changes_scope(
        "Cargo.toml",
        &format!("{root}description='other'\n"),
        || p.sample_scope(),
    );
    p.edit_changes_scope("sample/Cargo.toml", SAMPLE, || p.sample_scope());
}

#[test]
fn metadata_scope_does_not_depend_on_lint_flags() {
    for (name, extra, suffix) in [
        ("flag", "", &["--", "-Dclippy::cargo_common_metadata"][..]),
        (
            "manifest",
            "[lints.clippy]\ncargo_common_metadata='deny'\n",
            &[],
        ),
    ] {
        let p = Project::package(
            &format!("about-lint-{name}"),
            "sample",
            "[workspace]\nmembers=['sample']\n",
            &format!("{SAMPLE}{ABOUT}{extra}"),
        );
        p.write("sample/README.md", "Sample\n");
        p.edit_changes_scope("sample/Cargo.toml", &format!("{SAMPLE}{extra}"), || {
            p.scope_in(".", &[LINT_SAMPLE, suffix].concat())
        });
    }
}

#[test]
fn implicit_readme_presence_selects_scope_but_contents_do_not() {
    for (name, dir) in [("member", "sample"), ("root", ".")] {
        let p = Project::package(
            &format!("readme-{name}"),
            "sample",
            "[workspace]\nmembers=['sample']\n",
            &described("sample"),
        );
        if dir == "." {
            fs::remove_dir_all(p.0.join("sample")).unwrap();
            p.write("Cargo.toml", &format!("{SAMPLE}{ABOUT}[workspace]\n"));
        }
        let absent = p.sample_scope();
        let mut seen = std::collections::BTreeSet::from([absent.clone()]);
        for file in ["README.md", "README.txt", "README"] {
            let path = format!("{dir}/{file}");
            p.write(&path, "Sample\n");
            let present = p.sample_scope();
            assert!(seen.insert(present.clone()), "{path}");
            p.write(&path, "Other words\n");
            assert_eq!(present, p.sample_scope(), "{path}");
            fs::remove_file(p.0.join(&path)).unwrap();
            assert_eq!(absent, p.sample_scope(), "{path}");
            p.write(&path, "Sample\n");
            assert_eq!(present, p.sample_scope(), "{path}");
            fs::remove_file(p.0.join(&path)).unwrap();
        }
        // Names that Cargo does not discover leave the selection warm.
        p.write(&format!("{dir}/README.rst"), "Sample\n");
        assert_eq!(absent, p.sample_scope());
    }
}

#[test]
fn readme_fallback_and_rename_select_distinct_scopes() {
    let p = Project::package(
        "readme-fallback",
        "sample",
        "[workspace]\nmembers=['sample']\n",
        &described("sample"),
    );
    for file in ["README.md", "README.txt"] {
        p.write(&format!("sample/{file}"), "Sample\n");
    }
    let both = p.sample_scope();
    let hidden = p.0.join("sample/hidden");
    let md = p.0.join("sample/README.md");
    let txt = p.0.join("sample/README.txt");
    let plain = p.0.join("sample/README");
    fs::rename(&md, &hidden).unwrap();
    let fallback = p.sample_scope();
    assert_ne!(both, fallback);
    fs::rename(&txt, &plain).unwrap();
    let renamed = p.sample_scope();
    assert!(renamed != fallback && renamed != both);
    fs::rename(&plain, &txt).unwrap();
    assert_eq!(fallback, p.sample_scope());
    fs::rename(&hidden, &md).unwrap();
    assert_eq!(both, p.sample_scope());
}

#[test]
fn readme_declarations_are_tracked_with_presence() {
    let p = Project::package(
        "readme-declared",
        "sample",
        "[workspace]\nmembers=['sample']\n",
        &described("sample"),
    );
    let mut seen = std::collections::BTreeSet::new();
    for field in [
        "",
        "readme=false\n",
        "readme=true\n",
        "readme='README.md'\n",
    ] {
        p.write("sample/Cargo.toml", &format!("{SAMPLE}{ABOUT}{field}"));
        let absent = p.sample_scope();
        // Discovery state is always tracked. An explicit field can only
        // cost an extra cold selection, never hide a changed answer.
        p.write("sample/README.md", "Sample\n");
        let present = p.sample_scope();
        p.write("sample/README.md", "Other words\n");
        assert_eq!(present, p.sample_scope(), "{field}");
        fs::remove_file(p.0.join("sample/README.md")).unwrap();
        assert_eq!(absent, p.sample_scope(), "{field}");
        assert!(seen.insert(absent) && seen.insert(present), "{field}");
    }
}

#[cfg(unix)]
#[test]
fn uncertain_readme_is_refused_before_output_or_execution() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let p = Project::package(
        "readme-uncertain",
        "sample",
        "[workspace]\nmembers=['sample']\n",
        &described("sample"),
    );
    let absent = p.sample_scope();
    p.write("words", "Sample\n");
    // Even a shadowed candidate must be known. The root counts as well.
    for dir in ["sample", "."] {
        for file in ["README.md", "README.txt", "README"] {
            let path = p.0.join(dir).join(file);
            for target in [p.0.join("words"), p.0.join("missing"), path.clone()] {
                symlink(target, &path).unwrap();
                p.refused("uncertain README");
                fs::remove_file(&path).unwrap();
            }
            fs::create_dir(&path).unwrap();
            p.refused("uncertain README");
            fs::remove_dir(&path).unwrap();
        }
    }
    assert_eq!(absent, p.sample_scope());
    // Presence does not require permission to read the contents.
    p.write("sample/README.md", "Sample\n");
    let present = p.sample_scope();
    let readme = p.0.join("sample/README.md");
    fs::set_permissions(&readme, fs::Permissions::from_mode(0o000)).unwrap();
    assert_eq!(present, p.sample_scope());
}

// Cargo takes the first README that exists. The later names are tracked all
// the same, so a shadowed one can cost a cold selection but never hides.
#[cfg(unix)]
#[test]
fn shadowed_readme_candidates_select_or_refuse() {
    use std::os::unix::fs::symlink;
    let p = Project::package(
        "readme-shadowed",
        "sample",
        "[workspace]\nmembers=['sample']\n",
        &described("sample"),
    );
    p.write("sample/README.md", "Sample\n");
    let only = p.sample_scope();
    for file in ["README.txt", "README"] {
        let path = p.0.join("sample").join(file);
        p.write(&format!("sample/{file}"), "Other\n");
        assert_ne!(only, p.sample_scope(), "{file}");
        fs::remove_file(&path).unwrap();
        assert_eq!(only, p.sample_scope(), "{file}");
        for target in ["README.md", "missing"] {
            symlink(target, &path).unwrap();
            p.refused("uncertain README");
            fs::remove_file(&path).unwrap();
        }
        fs::create_dir(&path).unwrap();
        p.refused("uncertain README");
        fs::remove_dir(&path).unwrap();
        assert_eq!(only, p.sample_scope(), "{file}");
    }
}

#[cfg(unix)]
#[test]
fn uncertain_members_are_refused_instead_of_dropped() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let client = "[package]\nname='client'\nversion='0.1.0'\n[workspace]\n[dependencies]\nsample={path='crates/sample'}\n";
    for (name, root) in [
        ("listed", "[workspace]\nmembers=['crates/sample']\n"),
        ("glob", "[workspace]\nmembers=['crates/*']\n"),
        ("deep", "[workspace]\nmembers=['crates/**/sample']\n"),
        ("dependency", client),
    ] {
        let p = Project::package(&format!("uncertain-{name}"), "crates/sample", root, SAMPLE);
        let initial = p.sample_scope();
        let file = p.0.join("crates/sample/Cargo.toml");

        p.write("crates/sample/Cargo.toml", "[package\n");
        p.refused("could not parse");

        fs::remove_file(&file).unwrap();
        symlink("missing", &file).unwrap();
        p.refused("uncertain manifest");

        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        p.refused("uncertain manifest");
        fs::remove_dir(&file).unwrap();

        // Cargo stops on a selected directory that has no manifest.
        p.refused("missing manifest");
        p.write("crates/sample/Cargo.toml", SAMPLE);
        assert_eq!(initial, p.sample_scope());

        // A directory that nothing selects is an ordinary nonmember.
        fs::create_dir(p.0.join("crates/sample/notes")).unwrap();
        assert_eq!(initial, p.sample_scope());

        for dir in ["crates/sample", "crates"] {
            let path = p.0.join(dir);
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            // A privileged test runner can still search this directory.
            let enforced = fs::metadata(path.join(".")).is_err();
            let out = p
                .command()
                .arg("--plan")
                .args(LINT_SAMPLE)
                .output()
                .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            let text = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(if enforced { 2 } else { 0 }));
            assert_eq!(text.contains("could not inspect"), enforced, "{text}");
        }
        assert_eq!(initial, p.sample_scope());
    }
}

// A link without a target is neither a missing package nor a present one.
#[cfg(unix)]
#[test]
fn dangling_member_link_is_never_taken_for_an_absence() {
    use std::os::unix::fs::symlink;
    let client = "[package]\nname='client'\nversion='0.1.0'\n[workspace]\n[dependencies]\nsample={path='crates/sample'}\ngone={path='crates/gone'}\n";
    for (name, root, refusal) in [
        (
            "listed",
            "[workspace]\nmembers=['crates/sample','crates/gone']\n",
            None,
        ),
        ("dependency", client, Some("uncertain member")),
    ] {
        let p = Project::package(&format!("dangling-{name}"), "crates/sample", root, SAMPLE);
        let initial = p.sample_scope();
        let link = p.0.join("crates/gone");
        symlink("missing", &link).unwrap();
        match refusal {
            Some(reason) => p.refused(reason),
            // Cargo drops a listed entry that exists without being a
            // directory, which is a different answer than a missing one.
            None => assert_ne!(initial, p.sample_scope()),
        }
        fs::remove_file(&link).unwrap();
        assert_eq!(initial, p.sample_scope());
    }
}

#[test]
fn malformed_manifests_outside_the_workspace_do_not_block_clippy() {
    let p = Project::package(
        "malformed-outside",
        "ws/sample",
        "[package\n",
        &described("sample"),
    );
    let blocked = |dir: &str| {
        let out = Project::checked(
            p.command()
                .current_dir(p.0.join(dir))
                .arg("--plan")
                .args(LINT_SAMPLE),
            2,
        );
        assert!(String::from_utf8_lossy(&out.stderr).contains("could not parse"));
    };
    // The manifest of the invocation itself has to parse.
    blocked(".");
    // The same manifest is above the governing root, whatever that excludes.
    for exclude in ["", "exclude=[]\n", "exclude=['fixtures/broken']\n"] {
        p.write(
            "ws/Cargo.toml",
            &format!("[workspace]\nmembers=['sample']\n{exclude}"),
        );
        for dir in ["ws", "ws/sample"] {
            p.edit_changes_scope("ws/sample/Cargo.toml", SAMPLE, || {
                p.scope_in(dir, LINT_SAMPLE)
            });
        }
        // It is also unrelated to an explicit manifest elsewhere.
        p.scope_in(".", &["--lib", "--manifest-path", "ws/sample/Cargo.toml"]);
    }
    // Cargo loads a broken member unless its own workspace excludes it.
    fs::create_dir_all(p.0.join("ws/fixtures/broken")).unwrap();
    p.write("ws/fixtures/broken/Cargo.toml", "[package\n");
    let root = "[workspace]\nmembers=['sample','fixtures/*']\n";
    p.write("ws/Cargo.toml", root);
    blocked("ws");
    p.write("ws/Cargo.toml", &format!("{root}exclude=[]\n"));
    blocked("ws");
    p.write(
        "ws/Cargo.toml",
        &format!("{root}exclude=['fixtures/broken']\n"),
    );
    p.edit_changes_scope("ws/sample/Cargo.toml", SAMPLE, || {
        p.scope_in("ws", LINT_SAMPLE)
    });
    p.untouched();
}

// Cargo looks for the workspace of a dependency outside the root by walking
// up from it, and a package on the way can name the root.
#[test]
fn outside_dependency_joins_the_workspace_through_its_parent() {
    let p = Project::bare("parent-pointer");
    fs::create_dir(p.0.join("ws")).unwrap();
    p.write("ws/Cargo.toml", "[workspace]\nmembers=['../client']\n");
    let client = described("client");
    p.member(
        "client",
        &format!("{client}workspace='../ws'\n[dependencies]\nsample={{path='sample'}}\n"),
    );
    p.write("client/README.md", "Client\n");
    p.member("client/sample", &described("sample"));
    p.write("client/sample/README.md", "Sample\n");
    for dir in ["ws", "client/sample"] {
        let key = || p.scope_in(dir, LINT_SAMPLE);
        p.edit_changes_scope("client/sample/Cargo.toml", SAMPLE, key);
        p.presence_changes_scope("client/sample/README.md", key);
    }
}

// Cargo cancels `..` in package.workspace before it follows any link.
#[cfg(unix)]
#[test]
fn declared_workspace_is_normalized_before_links_are_followed() {
    let p = Project::bare("lexical-pointer");
    for dir in ["ws", "decoy/sub", "decoy/ws"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    std::os::unix::fs::symlink("decoy/sub", p.0.join("alias")).unwrap();
    p.write(
        "ws/Cargo.toml",
        "[workspace]\nmembers=['../sample','other']\n",
    );
    p.member("ws/other", &described("other"));
    p.write("ws/other/README.md", "Other\n");
    p.member(
        "sample",
        &format!("{SAMPLE}workspace='../alias/../ws'\n{ABOUT}"),
    );
    p.write("sample/README.md", "Sample\n");
    // Following the link first would load this directory instead.
    p.write("decoy/ws/Cargo.toml", "[workspace\n");
    let key = || p.scope_in("sample", LINT_SAMPLE);
    p.edit_changes_scope("ws/other/Cargo.toml", &named("other"), key);
    p.presence_changes_scope("ws/other/README.md", key);
    let settled = key();
    p.write(
        "decoy/ws/Cargo.toml",
        "[workspace]\nmembers=['../sample']\n",
    );
    assert_eq!(settled, key());
}

// Cargo uses the path as written when a member glob matches nothing.
#[test]
fn unmatched_member_glob_falls_back_to_the_written_path() {
    let p = Project::package(
        "glob-fallback",
        "sample",
        "[workspace]\nmembers=['missing*/../sample']\n",
        &described("sample"),
    );
    p.write("sample/README.md", "Sample\n");
    p.edit_changes_scope("sample/Cargo.toml", SAMPLE, || p.sample_scope());
    p.presence_changes_scope("sample/README.md", || p.sample_scope());
    assert!(!p.0.join("missing").exists());
}

// A leading-dot wildcard also matches `.` and `..`, and a class or a wildcard
// in the root's own path matches other directories. Those are left to Cargo.
#[test]
fn ambiguous_member_globs_are_refused() {
    let reason = "unsupported workspace member glob";
    for (name, member) in [
        ("dot", ".*/sample"),
        ("hidden", "crates/.?"),
        ("class", "crates/lib[ab]"),
        ("partial", "crates**/sample"),
    ] {
        let root = format!("[workspace]\nmembers=['sample','{member}']\n");
        let p = Project::package(&format!("glob-{name}"), "sample", &root, SAMPLE);
        p.refused(reason);
        // The same characters are ordinary in an exclusion.
        p.write(
            "Cargo.toml",
            &format!("[workspace]\nmembers=['sample']\nexclude=['{member}']\n"),
        );
        p.sample_scope();
    }
    for odd in ["odd[1]", "odd*", "odd?"] {
        let p = Project::bare("glob-root");
        p.member(&format!("{odd}/sample"), SAMPLE);
        p.write(
            &format!("{odd}/Cargo.toml"),
            "[workspace]\nmembers=['sample']\n",
        );
        p.refused_in(odd, reason);
        // Cargo only globs the members that a root lists.
        p.write(
            &format!("{odd}/Cargo.toml"),
            &format!("{}[workspace]\n", named("client")),
        );
        p.scope_in(odd, &["--no-deps", "--lib"]);
    }
}

// Two links to one directory are two routes. Cargo excludes one by its path
// and still finds the member behind the other, with that route's neighbors.
#[cfg(unix)]
#[test]
fn every_linked_route_of_a_member_glob_is_kept() {
    let p = Project::bare("glob-routes");
    p.write(
        "Cargo.toml",
        "[workspace]\nmembers=['groups/*/crates/*']\nexclude=['groups/a']\n",
    );
    let lib = described("lib");
    p.member(
        "store/lib",
        &format!("{lib}[dependencies]\nsample={{path='../../sample'}}\n"),
    );
    p.write("store/lib/README.md", "Lib\n");
    for group in ["a", "b"] {
        let dir = p.0.join("groups").join(group);
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("../../store", dir.join("crates")).unwrap();
    }
    p.member("groups/b/sample", &described("sample"));
    p.write("groups/b/sample/README.md", "Sample\n");
    p.edit_changes_scope("groups/b/sample/Cargo.toml", SAMPLE, || p.sample_scope());
    p.presence_changes_scope("groups/b/sample/README.md", || p.sample_scope());
}

// Cargo lists members in expansion order, and one Clippy lint reads only the
// first package. A file behind the link is matched, is not a package, and so
// moves zeta from the front to the back without any manifest changing.
#[cfg(unix)]
#[test]
fn member_order_selects_the_scope() {
    let p = Project::bare("member-order");
    fs::create_dir_all(p.0.join("outer/sub")).unwrap();
    std::os::unix::fs::symlink("outer/sub", p.0.join("link")).unwrap();
    p.write(
        "Cargo.toml",
        "[workspace]\nmembers=['link/../zeta','alpha','zeta']\n",
    );
    for name in ["alpha", "zeta"] {
        p.member(name, &described(name));
        p.write(&format!("{name}/README.md"), "Words\n");
    }
    let key = || p.scope_in(".", &["--no-deps", "--workspace"]);
    let first = key();
    p.write("outer/zeta", "");
    let last = key();
    assert_ne!(first, last);
    assert_eq!(last, key());
    fs::remove_file(p.0.join("outer/zeta")).unwrap();
    assert_eq!(first, key());
}

#[test]
fn listed_member_overrides_its_own_exclusion() {
    let p = Project::package(
        "exclude-listed",
        "sample",
        "[workspace]\nmembers=['sample']\nexclude=['sample']\n",
        &described("sample"),
    );
    p.write("sample/README.md", "Sample\n");
    p.edit_changes_scope("sample/Cargo.toml", SAMPLE, || p.sample_scope());
    p.presence_changes_scope("sample/README.md", || p.sample_scope());
}

// Cargo never opens an excluded directory, so nothing in it can refuse.
#[cfg(unix)]
#[test]
fn excluded_directories_are_never_inspected() {
    use std::os::unix::fs::symlink;
    let p = Project::package(
        "exclude-glob",
        "crates/sample",
        "[workspace]\nmembers=['crates/*']\nexclude=['crates/skip']\n",
        &described("sample"),
    );
    p.member("crates/skip", &described("skip"));
    let initial = p.sample_scope();
    symlink("src/lib.rs", p.0.join("crates/skip/README.md")).unwrap();
    assert_eq!(initial, p.sample_scope());
    p.write("crates/skip/Cargo.toml", "[package\n");
    assert_eq!(initial, p.sample_scope());
    // The same link in a member is an unknown answer.
    symlink("src/lib.rs", p.0.join("crates/sample/README.md")).unwrap();
    p.refused("uncertain README");
}

// Clippy reads the whole resolution. The lock file pins it, and the local
// packages outside the workspace contribute their dependency kinds.
#[test]
fn lock_file_and_outside_packages_select_the_scope() {
    let p = Project::bare("resolution");
    fs::create_dir(p.0.join("ws")).unwrap();
    let root = "[workspace]\nmembers=['sample']\n";
    p.write("ws/Cargo.toml", root);
    let sample = described("sample");
    p.member(
        "ws/sample",
        &format!("{sample}[dependencies]\next={{path='../../ext'}}\n"),
    );
    p.write("ws/sample/README.md", "Sample\n");
    let (ext, leaf, fixed) = (described("ext"), described("leaf"), described("fixed"));
    let built = format!("{ext}[build-dependencies]\nleaf={{path='../leaf'}}\n");
    p.member("ext", &built);
    p.member("leaf", &leaf);
    p.member("fixed", &fixed);
    p.member("spare", &described("spare"));
    let key = || p.scope_in("ws", LINT_SAMPLE);

    let unlocked = key();
    p.write("ws/Cargo.lock", "version = 4\n");
    assert_ne!(unlocked, key());
    p.edit_changes_scope(
        "ws/Cargo.lock",
        "version = 4\n\n[[package]]\nname = \"sample\"\nversion = \"0.1.0\"\n",
        key,
    );

    // Neither edit changes the lock file or any member.
    p.edit_changes_scope(
        "ext/Cargo.toml",
        &built.replace("[build-dependencies]", "[dependencies]"),
        key,
    );
    p.edit_changes_scope(
        "leaf/Cargo.toml",
        &format!("{leaf}[features]\nextra=[]\n"),
        key,
    );

    // Such a package is not linted, and one that nothing names is not read.
    let settled = key();
    p.write("ext/README.md", "Ext\n");
    p.write("ext/clippy.toml", "too-many-arguments-threshold=3\n");
    p.write("spare/Cargo.toml", "[package\n");
    assert_eq!(settled, key());

    for section in [
        "[patch.crates-io]\nfixed={path='../fixed'}\n",
        "[replace]\n'fixed:0.1.0'={path='../fixed'}\n",
    ] {
        p.write("ws/Cargo.toml", &format!("{root}{section}"));
        assert_ne!(settled, key());
        p.edit_changes_scope(
            "fixed/Cargo.toml",
            &format!("{fixed}[features]\nextra=[]\n"),
            key,
        );
    }
    // Cargo cannot resolve through a manifest that does not parse.
    p.write("fixed/Cargo.toml", "[package\n");
    p.refused_in("ws", "could not parse");
}

// Cargo does not search for a workspace above its own home directory.
#[test]
fn cargo_home_bounds_the_workspace_search() {
    let p = Project::bare("home-boundary");
    let root = "[workspace]\nmembers=['home/sample','other']\n";
    p.write("Cargo.toml", root);
    p.member("home/sample", &described("sample"));
    p.member("other", &described("other"));
    let plan = |home: &str, code: i32| {
        let mut cmd = p.command();
        cmd.current_dir(p.0.join("home/sample"))
            .env("CARGO", p.0.join("unreachable"))
            .env("CARGO_HOME", p.0.join(home))
            .arg("--plan")
            .args(LINT_SAMPLE);
        let out = Project::checked(&mut cmd, code);
        p.untouched();
        let text = if code == 0 { out.stdout } else { out.stderr };
        String::from_utf8(text).unwrap()
    };
    let key = |home: &str| {
        let plan: Value = serde_json::from_str(&plan(home, 0)).unwrap();
        plan["cache_scope"].as_str().unwrap().to_owned()
    };
    // With the home in between, the package stands alone.
    let (alone, joined) = (key("home"), key("cargo"));
    assert_ne!(alone, joined);
    assert_ne!(joined, key("elsewhere"));
    p.write("other/README.md", "Other\n");
    assert_eq!(alone, key("home"));
    assert_ne!(joined, key("cargo"));
    // Cargo then never reads the manifest above the home either.
    p.write("Cargo.toml", "[workspace\n");
    key("home");
    assert!(plan("cargo", 2).contains("could not parse"));
    // The default home is bound the same way.
    p.write("Cargo.toml", root);
    let fallback = |home: &str| {
        let mut cmd = p.command();
        cmd.current_dir(p.0.join("home/sample"))
            .env_remove("CARGO_HOME")
            .env("HOME", p.0.join(home))
            .arg("--plan")
            .args(LINT_SAMPLE);
        let out = Project::checked(&mut cmd, 0);
        let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
        plan["cache_scope"].clone()
    };
    assert_ne!(fallback("one"), fallback("two"));
}

// Cargo runs Clippy in the resolved directory of a member outside the root.
// Clippy's own Cargo starts there and finds the workspace behind the link.
// A member below the root runs in the root, so the parent of a link target
// inside the workspace is never read.
#[cfg(unix)]
#[test]
fn linked_member_brings_the_workspace_behind_the_link() {
    let p = Project::bare("linked-workspace");
    for dir in ["a/ws", "b/ws", "ws", "store"] {
        fs::create_dir_all(p.0.join(dir)).unwrap();
    }
    p.write("ws/Cargo.toml", "[workspace]\nmembers=['app']\n");
    p.member("store/app", &described("app"));
    p.write("store/app/README.md", "App\n");
    p.write("store/Cargo.toml", "[package\n");
    std::os::unix::fs::symlink("../store/app", p.0.join("ws/app")).unwrap();
    let inner = || p.scope_in("ws", &["--no-deps", "-p", "app", "--lib"]);
    p.presence_changes_scope("store/app/README.md", inner);
    p.edit_changes_scope("store/app/Cargo.toml", &named("app"), inner);
    let settled = inner();
    p.write("store/Cargo.toml", "[workspace]\nmembers=['app']\n");
    assert_eq!(settled, inner());
    p.write("a/ws/Cargo.toml", "[workspace]\nmembers=['../app']\n");
    p.write(
        "b/ws/Cargo.toml",
        "[workspace]\nmembers=['../app','other']\n",
    );
    p.member("b/app", &format!("{}workspace='../ws'\n", described("app")));
    p.write("b/app/README.md", "App\n");
    p.member("b/ws/other", &described("other"));
    p.write("b/ws/other/README.md", "Other\n");
    std::os::unix::fs::symlink("../b/app", p.0.join("a/app")).unwrap();
    let key = || p.scope_in("a/ws", &["--no-deps", "-p", "app", "--lib"]);
    p.presence_changes_scope("b/ws/other/README.md", key);
    p.edit_changes_scope("b/ws/other/Cargo.toml", &named("other"), key);
    p.edit_changes_scope(
        "b/app/Cargo.toml",
        &format!("{}workspace='../ws'\n", named("app")),
        key,
    );
}

// A target-specific flag variable used to make the settings ask the compiler
// for its host. Nothing that plans or refuses may start a compiler.
#[cfg(unix)]
#[test]
fn planning_and_refusal_never_start_the_compiler() {
    use std::os::unix::fs::PermissionsExt;
    let p = Project::new("no-probe");
    let sentinel = p.0.join("compiler-sentinel");
    p.write(
        "compiler-sentinel",
        "#!/bin/sh\nprintf x >> \"${0%/*}/probed\"\nexit 1\n",
    );
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o700)).unwrap();
    for (args, code) in [
        (&["--plan", "--lib"][..], 0),
        (&["--print", "--lib"], 0),
        (&["--plan", "--lib", "--", "@private-policy"], 2),
        (&["--print", "--lib", "--", "@private-policy"], 2),
        (&["--lib", "--", "@private-policy"], 2),
    ] {
        for key in ["RUSTC", "CARGO_BUILD_RUSTC"] {
            let mut cmd = p.command();
            cmd.args(args)
                .env("CARGO", p.0.join("unreachable"))
                .env(key, &sentinel)
                .env(
                    "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
                    "--cfg=probe",
                )
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env_remove("CARGO_BUILD_RUSTFLAGS");
            Project::checked(&mut cmd, code);
        }
    }
    assert!(!p.0.join("probed").exists());
    assert!(!p.0.join("seed").exists());
}

// Cargo verifies a packaged crate under target/package and keeps it apart
// from the workspace that it was packaged from.
#[test]
fn packaging_directory_bounds_the_workspace_search() {
    let p = Project::bare("package-boundary");
    p.write("Cargo.toml", "[workspace\n");
    for dir in ["target/package/sample", "build/package/sample"] {
        p.member(dir, &described("sample"));
    }
    let plan = |dir: &str, code: i32| {
        let mut cmd = p.command();
        cmd.current_dir(p.0.join(dir))
            .env("CARGO", p.0.join("unreachable"))
            .arg("--plan")
            .args(LINT_SAMPLE);
        String::from_utf8(Project::checked(&mut cmd, code).stderr).unwrap()
    };
    plan("target/package/sample", 0);
    assert!(plan("build/package/sample", 2).contains("could not parse"));
    assert!(!p.0.join("seed").exists());
}

// Cargo's own test suite cuts every upward search short with this variable.
#[test]
fn cargo_test_root_is_left_to_cargo() {
    let p = Project::new("test-root");
    let out = Project::checked(
        p.command()
            .env("__CARGO_TEST_ROOT", &p.0)
            .args(["--plan", "--lib"]),
        2,
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported __CARGO_TEST_ROOT"));
    assert!(out.stdout.is_empty());
}

// Cargo's glob keeps a `.` component that lexical normalization drops, and
// it follows a link back to an ancestor without end. Both are left to Cargo.
#[cfg(unix)]
#[test]
fn dotted_and_cyclic_member_globs_are_refused() {
    let p = Project::package(
        "glob-dotted",
        "sample",
        "[workspace]\nmembers=['sample','g/**/./tag/../../pkg']\n",
        SAMPLE,
    );
    fs::create_dir_all(p.0.join("g/inner/tag")).unwrap();
    p.refused("unsupported workspace member glob");
    p.write("Cargo.toml", "[workspace]\nmembers=['sample','g/**/pkg']\n");
    let initial = p.sample_scope();
    let link = p.0.join("g/inner/back");
    std::os::unix::fs::symlink("..", &link).unwrap();
    p.refused("recursive symlink cycle in workspace members");
    fs::remove_file(&link).unwrap();
    assert_eq!(initial, p.sample_scope());
}

// A package without a workspace is Cargo's only member. Its local
// dependencies resolve as outside packages, without their dev-dependencies.
#[cfg(unix)]
#[test]
fn standalone_path_dependencies_are_outside_packages() {
    let p = Project::bare("standalone-deps");
    let sample = format!(
        "{}[dependencies]\next={{path='ext'}}\n",
        described("sample")
    );
    p.member("sample", &sample);
    p.write("sample/README.md", "Sample\n");
    let ext = format!(
        "{}[dev-dependencies]\nbroken={{path='broken'}}\n",
        named("ext")
    );
    p.member("sample/ext", &ext);
    fs::create_dir(p.0.join("sample/ext/broken")).unwrap();
    p.write("sample/ext/broken/Cargo.toml", "[package\n");
    // A member would refuse this README. An outside package has none.
    std::os::unix::fs::symlink("Cargo.toml", p.0.join("sample/ext/README.md")).unwrap();
    let key = || p.scope_in("sample", LINT_SAMPLE);
    let edited = format!("{ext}[features]\nextra=[]\n");
    p.edit_changes_scope("sample/ext/Cargo.toml", &edited, key);
    p.presence_changes_scope("sample/README.md", key);
    // A development dependency of a member is still resolved.
    p.write(
        "sample/Cargo.toml",
        &format!("{sample}[dev-dependencies]\nbroken={{path='ext/broken'}}\n"),
    );
    p.refused_in("sample", "could not parse");
}

// Cargo asks an outside dependency for its workspace from the lexical path.
// A link into the workspace directory does not make the target a member.
#[cfg(unix)]
#[test]
fn outside_dependency_link_into_the_workspace_stays_outside() {
    let p = Project::bare("outside-link");
    fs::create_dir(p.0.join("ws")).unwrap();
    p.write("ws/Cargo.toml", "[workspace]\nmembers=['sample']\n");
    let sample = described("sample");
    p.member(
        "ws/sample",
        &format!("{sample}[dependencies]\ninner={{path='../../link'}}\n"),
    );
    p.write("ws/sample/README.md", "Sample\n");
    p.member("ws/inner", &named("inner"));
    std::os::unix::fs::symlink("Cargo.toml", p.0.join("ws/inner/README.md")).unwrap();
    std::os::unix::fs::symlink("ws/inner", p.0.join("link")).unwrap();
    let key = || p.scope_in("ws", LINT_SAMPLE);
    let edited = format!("{}[features]\nextra=[]\n", named("inner"));
    p.edit_changes_scope("ws/inner/Cargo.toml", &edited, key);
    p.presence_changes_scope("ws/sample/README.md", key);
}

// Cargo configuration can replace local package sources. Those are not
// part of the policy key, so a warm target is never reused for them.
#[test]
fn cargo_config_package_overrides_are_refused() {
    let p = Project::package(
        "config-overrides",
        "sample",
        "[workspace]\nmembers=['sample']\n",
        SAMPLE,
    );
    fs::create_dir(p.0.join(".cargo")).unwrap();
    let initial = p.sample_scope();
    for config in [
        "[patch.crates-io]\nfixed={path='fixed'}\n",
        "paths=['fixed']\n",
    ] {
        p.write(".cargo/config.toml", config);
        p.refused("Cargo configuration [patch] or paths");
        fs::remove_file(p.0.join(".cargo/config.toml")).unwrap();
        assert_eq!(initial, p.sample_scope());
    }
}

// Cargo expands default-members with the member globs. They select the
// packages of an invocation without package selectors.
#[test]
fn default_member_expansion_selects_the_scope() {
    let p = Project::bare("default-members");
    let root = "[workspace]\nmembers=['crates/a','crates/b']\n";
    p.write(
        "Cargo.toml",
        &format!("{root}default-members=['crates/*']\n"),
    );
    for name in ["a", "b"] {
        p.member(&format!("crates/{name}"), &described(name));
    }
    let key = || p.scope_in(".", &["--no-deps", "--lib"]);
    let initial = key();
    fs::create_dir(p.0.join("crates/c")).unwrap();
    let wider = key();
    assert_ne!(initial, wider);
    assert_eq!(wider, key());
    fs::remove_dir(p.0.join("crates/c")).unwrap();
    assert_eq!(initial, key());
    p.write(
        "Cargo.toml",
        &format!("{root}default-members=['crates/[ab]']\n"),
    );
    p.refused("unsupported workspace member glob");
}

// Clippy's nested Cargo can run in another directory than the invocation.
#[test]
fn relative_cargo_home_is_refused() {
    let p = Project::new("relative-home");
    for mode in ["--plan", "--print", "--locked"] {
        let out = Project::checked(
            p.command()
                .env("CARGO", p.0.join("unreachable"))
                .env("CARGO_HOME", "cargo")
                .args([mode, "--lib"]),
            2,
        );
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(text.contains("relative CARGO_HOME"), "{mode}: {text}");
        assert!(out.stdout.is_empty());
    }
    p.plan(&["--lib"]);
    for path in ["seed", "cargo"] {
        assert!(!p.0.join(path).exists(), "{path}");
    }
}
