//! Small offline stand-in for the Oneiron workspace, with a persistent target.
//! No application is launched. Check Cargo's JSON instead of assuming freshness.
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Rack(PathBuf);
impl Drop for Rack {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ok(o: Output) -> String {
    assert!(
        o.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8(o.stdout).unwrap()
}

impl Rack {
    fn create() -> Self {
        let r = Self(std::env::temp_dir().join(format!(
            "blink rack {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&r.0).unwrap();
        for d in [
            "cargo home",
            "src/.cargo",
            "src/hosts/home/src",
            "src/packs/demo/src",
        ] {
            fs::create_dir_all(r.0.join(d)).unwrap();
        }
        r.src("Cargo.toml","[workspace]\nresolver='2'\nmembers=['hosts/home','packs/demo']\n[profile.dev]\nopt-level=1\n");
        r.src(
            "hosts/home/Cargo.toml",
            r#"[package]
name="host-home"
version="0.0.1"
edition="2021"
[[bin]]
name="oneiron"
path="src/main.rs"
[dependencies]
pack-demo={path="../../packs/demo"}
"#,
        );
        r.src(
            "hosts/home/src/main.rs",
            "fn main(){panic!(\"never launch during build {}\",pack_demo::number());}",
        );
        r.src(
            "packs/demo/Cargo.toml",
            "[package]\nname='pack-demo'\nversion='0.1.0'\nedition='2021'\n",
        );
        r.src(
            "packs/demo/src/lib.rs",
            "pub fn number()->u8{41}\n#[test] fn passes(){assert_eq!(number(),41);}",
        );
        ok(r.cmd(env!("CARGO"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap());
        r
    }
    fn src(&self, name: &str, s: &str) {
        fs::write(self.0.join("src").join(name), s).unwrap();
    }
    fn cmd(&self, name: &str) -> Command {
        let mut c = Command::new(name);
        c.current_dir(self.0.join("src"))
            .env("CARGO", env!("CARGO"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_HOME", self.0.join("cargo home"))
            .env("CARGO_TARGET_DIR", self.0.join("far target"));
        for key in [
            "M1_PROGRAM",
            "CARGO_BUILD_BUILD_DIR",
            "CARGO_BUILD_JOBS",
            "BLINK_MEMORY_MIB",
            "CARGO_BUILD_TARGET",
            "CARGO_PROFILE_RELEASE_OPT_LEVEL",
            "CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS",
            "CARGO_ENCODED_RUSTFLAGS",
            "RUSTFLAGS",
            "CARGO_INCREMENTAL",
            "CARGO_BUILD_RUSTFLAGS",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER",
        ] {
            c.env_remove(key);
        }
        c
    }
    fn blink(&self) -> Command {
        self.cmd(env!("CARGO_BIN_EXE_cargo-blink"))
    }
    fn run(&self, a: &[&str]) -> String {
        ok(self.blink().args(a).output().unwrap())
    }
    fn plan(&self, a: &[&str]) -> Value {
        serde_json::from_str(&ok(self.blink().arg("--plan").args(a).output().unwrap())).unwrap()
    }
    fn bad(&self, a: &[&str]) {
        let o = self.blink().args(a).output().unwrap();
        assert_eq!(
            o.status.code(),
            Some(2),
            "{a:?} {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }

    fn with_home_tests() -> Self {
        let rack = Self::create();
        for dir in ["workspace-hack/src", "hosts/home/tests", "packs/demo/tests"] {
            fs::create_dir_all(rack.0.join("src").join(dir)).unwrap();
        }
        rack.src("Cargo.toml","[workspace]\nresolver='2'\nmembers=['hosts/home','packs/demo','workspace-hack']\n[workspace.metadata.tests]\nunify_features_with='workspace-hack'\n");
        rack.src("workspace-hack/Cargo.toml", "[package]\nname='workspace-hack'\nversion='0.0.1'\nedition='2021'\n[lib]\ntest=false\ndoctest=false\n");
        rack.src("workspace-hack/src/lib.rs", "");
        rack.src(
            "hosts/home/tests/lane_stamp_at_the_merge.rs",
            "#[test] fn preparation_does_not_run_me(){panic!();}",
        );
        rack.src("packs/demo/tests/with_home.rs",
            r#"#[test] fn finds_application(){
               let p=std::env::current_exe().unwrap();
               assert!(p.parent().unwrap().parent().unwrap().join(format!("oneiron{}",std::env::consts::EXE_SUFFIX)).is_file());
               assert!(std::env::var_os("M1_PROGRAM").is_none());
            }"#);
        ok(rack
            .cmd(env!("CARGO"))
            .args(["generate-lockfile", "--offline"])
            .output()
            .unwrap());
        rack
    }
}

#[test]
fn plan_both_commands_with_the_same_profile_and_limit() {
    let r = Rack::with_home_tests();
    r.src(
        "options.toml",
        "version=1\n[profiles.steady]\ninherits='test'\ndependencies=0\nmax-jobs=1\n",
    );
    let args = [
        "test",
        "--with-app",
        "--offline",
        "--profiles",
        "options.toml",
        "--preset",
        "steady",
        "-j8",
        "-ppack-demo",
        "--target-dir=space in path",
        "--test",
        "with_home",
        "--",
        "finds_application",
        "--exact",
    ];
    let plan = r.plan(&args);
    assert_eq!(plan["mode"], "test");
    assert_eq!(plan["production"], false);
    assert_eq!(plan["with_app"], true);
    assert_eq!(plan["profile"], "blink-steady");
    assert_eq!(plan["jobs"]["effective"], 1);
    for key in ["prepare_args", "args"] {
        let flags = plan[key].as_array().unwrap();
        assert_eq!(flags[0], "test");
        for token in [
            "--locked",
            "workspace-hack",
            "--offline",
            "blink-steady",
            "space in path",
        ] {
            assert!(flags.iter().any(|f| f == token), "{key}: {flags:?}");
        }
        assert!(flags.windows(2).any(|a| a[0] == "--jobs" && a[1] == "1"));
        assert_eq!(flags.iter().any(|x| x == "--no-run"), key == "prepare_args");
        assert_eq!(
            flags.iter().any(|x| x == "finds_application"),
            key == "args"
        );
    }
    assert!(!r.0.join("src/space in path").exists());
    let output = r.run(&args);
    assert!(output.contains("finds_application ... ok"));
    assert!(!output.contains("preparation_does_not_run_me"));
}

#[test]
fn with_app_reuses_the_test_build_and_fails_before_the_suite_on_error() {
    let r = Rack::with_home_tests();
    let args = [
        "test",
        "--with-app",
        "--offline",
        "-p",
        "pack-demo",
        "--no-run",
        "--message-format=json-render-diagnostics",
    ];
    let first = artifacts(&r.run(&args));
    assert_eq!(
        first.iter().filter(|e| !e["executable"].is_null()).count(),
        2
    );
    assert!(first.iter().all(|a| a["target"]["name"] != "oneiron"));
    let fresh = artifacts(&r.run(&args));
    assert!(fresh.iter().all(|r| r["fresh"] == true));
    let tests = [
        "test",
        "--with-app",
        "--package=pack-demo",
        "--offline",
        "--",
        "--test-threads=1",
    ];
    let result = r.run(&tests);
    assert!(result.contains("finds_application ... ok") && result.contains("passes ... ok"));
    r.src(
        "hosts/home/tests/lane_stamp_at_the_merge.rs",
        "compile_error!(\"refuse old app\");",
    );
    let fail = r.blink().args(tests).output().unwrap();
    assert_eq!(fail.status.code(), Some(101));
    assert!(fail.stdout.is_empty());
    assert!(String::from_utf8_lossy(&fail.stderr).contains("refuse old app"));
}

#[test]
fn reject_wrong_modes_overrides_and_missing_inputs() {
    let no_tests = Rack::create();
    no_tests.bad(&["test", "--with-app", "--plan", "-p", "pack-demo"]);
    no_tests.bad(&["focus", "--align-tests", "packs/demo", "--plan"]);
    let r = Rack::with_home_tests();
    for c in [
        "release", "dev", "check", "focus", "build", "profiles", "doctor",
    ] {
        r.bad(&[c, "--with-app", "--plan"]);
        if c != "focus" {
            r.bad(&[c, "--align-tests", "--plan"]);
        }
    }
    r.bad(&["test", "--align-tests", "--plan"]);
    r.bad(&["test", "--with-app", "--plan"]);
    for flags in [
        &["--release"][..],
        &["--once"],
        &["--preset", "workspace"],
        &["--profile=release"],
        &["--config", "build.jobs=5"],
        &["--target", "x86_64-unknown-linux-gnu"],
        &["--manifest-path=Cargo.toml"],
        &["--stage", "app"],
        &["--features", "unexpected"],
        &["--workspace"],
        &["--test"],
        &["-p", "*"],
        &["--for-tests"],
    ] {
        let mut args = vec!["test", "--with-app", "-p", "pack-demo", "--plan"];
        args.extend_from_slice(flags);
        r.bad(&args);
    }
    let args = ["test", "--with-app", "-p", "pack-demo", "--plan"];
    let bad = r
        .blink()
        .env("M1_PROGRAM", "an old program")
        .args(args)
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(2));
    r.src(
        ".cargo/config.toml",
        "[env]\nM1_PROGRAM={value='previous',force=true}\n",
    );
    r.bad(&args);
}

#[test]
fn aligned_focus_adds_test_code_and_respects_whole_workspace_fallback() {
    let r = Rack::with_home_tests();
    let flags = [
        "focus",
        "--align-tests",
        "packs/demo",
        "--locked",
        "--offline",
    ];
    let p = r.plan(&flags);
    assert_eq!(p["align_tests"], true);
    let args = p["args"].as_array().unwrap();
    assert_eq!(args.iter().filter(|x| **x == "--tests").count(), 1);
    assert!(args.iter().any(|v| v == "pack-demo") && args.iter().any(|v| v == "workspace-hack"));
    assert!(!args.iter().any(|v| v == "host-home"));
    let all = r.plan(&["focus", "--align-tests", "--all-targets", "Cargo.toml"]);
    assert!(
        all["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "--workspace")
    );
    assert!(
        !all["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "--tests")
    );
    let mut cmd = flags.to_vec();
    cmd.extend(["--tests", "--message-format=json"]);
    let rows = artifacts(&r.run(&cmd));
    assert!(rows.iter().all(|e| e["executable"].is_null()));
    assert!(rows.iter().any(|e| e["target"]["name"] == "with_home"));
}

fn artifacts(text: &str) -> Vec<Value> {
    let rows = text
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert!(
        rows.last()
            .is_some_and(|r| r["reason"] == "build-finished" && r["success"] == true)
    );
    let a = rows
        .into_iter()
        .filter(|r| r["reason"] == "compiler-artifact")
        .collect::<Vec<_>>();
    assert!(!a.is_empty());
    a
}

#[test]
fn only_the_oneiron_product_gets_its_defaults() {
    let r = Rack::create();
    let launch = r.plan(&["home", "--", "built-from"]);
    assert_eq!(r.plan(&["test"])["profile"], "blink-balanced");
    assert_eq!(r.plan(&["test", "--edit"])["profile"], "blink");
    assert_eq!(launch["binary"], r.plan(&["dev"])["binary"]);
    assert_eq!(launch["args"][0], "run");
    assert_eq!(launch["linker"]["name"], "cargo");
    assert!(
        r.plan(&["release", "-Fprod"])["production"]
            .as_bool()
            .unwrap()
    );

    // The directory, package and main file also exist in unrelated workspaces.
    for bins in [
        "",
        "[[bin]]\nname='elsewhere'\npath='src/main.rs'\n",
        "[[bin]]\nname='oneiron'\npath='src/other.rs'\n",
    ] {
        r.src(
            "hosts/home/Cargo.toml",
            &format!("[package]\nname='host-home'\nversion='1.0.0'\n{bins}"),
        );
        for mode in ["dev", "build", "check", "release", "test"] {
            let plan = r.plan(&[mode]);
            assert!(plan["binary"].is_null());
            assert!(
                !plan["args"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|a| a == "host-home" || a == "oneiron")
            );
        }
    }
}

#[test]
fn explicit_manifest_selects_the_other_catalog_but_keeps_invocation_config() {
    let r = Rack::create();
    let other = r.0.join("other");
    fs::create_dir_all(other.join("src")).unwrap();
    fs::write(
        other.join("Cargo.toml"),
        "[package]\nname='elsewhere'\nversion='1.0.0'\n[profile.release]\nopt-level='z'\n",
    )
    .unwrap();
    fs::write(other.join("src/lib.rs"), "").unwrap();
    fs::write(
        other.join("Blink.toml"),
        "version=1\n[profiles.away]\ninherits='test'\ndependencies=2\n",
    )
    .unwrap();
    r.src(".cargo/config.toml", "[build]\njobs=1\n");
    let plan = r.plan(&[
        "test",
        "--preset",
        "away",
        "--manifest-path",
        "../other/Cargo.toml",
    ]);
    let args = plan["args"].as_array().unwrap();
    assert!(args.iter().any(|a| a == "blink-away"));
    assert!(
        !args
            .iter()
            .any(|a| a == "--locked" || a.as_str().unwrap().contains("leaf-crypto"))
    );
    assert_eq!(plan["jobs"]["effective"], 1);
    let ordinary = r.plan(&["release", "--manifest-path=../other/Cargo.toml"]);
    assert!(
        !ordinary["args"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a == "host-home")
    );
    // Selecting Oneiron from an ordinary project retains the product restrictions.
    let failed = r
        .blink()
        .current_dir(&other)
        .args(["--plan", "release", "--manifest-path=../src/Cargo.toml"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(2));
}

#[test]
fn alias_and_cargo_modes_are_unambiguous() {
    let r = Rack::create();
    for mode in ["dev", "home", "build"] {
        let plan = r.plan(&[mode]);
        assert_eq!(plan["mode"], "dev");
        assert_eq!(plan["profile"], "blink");
        assert_eq!(plan["production"], false);
        assert!(
            plan["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "host-home")
        );
        assert_eq!(
            plan["binary"].as_str().unwrap(),
            r.0.join("far target/blink/oneiron").to_str().unwrap()
        );
    }
    let p = r.plan(&["check"]);
    assert_eq!(p["mode"], "check");
    assert!(p["binary"].is_null());
    assert_eq!(p["args"][0], "check");
    assert_eq!(
        r.plan(&["build", "-p", "host-home", "--bin", "oneiron"])["args"],
        r.plan(&["dev"])["args"]
    );
    assert_eq!(
        r.plan(&["build", "--package=host-home", "--bin=oneiron"])["args"],
        r.plan(&["dev"])["args"]
    );
    assert!(r.plan(&["build", "-p", "host-home"])["binary"].is_null());
    assert!(r.plan(&["build", "-p", "pack-demo"])["binary"].is_null());
    let rel = r.plan(&["release", "--offline", "-j1"]);
    assert_eq!(rel["mode"], "release");
    assert_eq!(rel["production"], true);
    assert!(rel["tuning"].is_null());
    assert_eq!(rel["linker"]["name"], "cargo");
    assert_eq!(
        rel["args"],
        serde_json::json!([
            "build",
            "--release",
            "-p",
            "host-home",
            "--bin",
            "oneiron",
            "--locked",
            "--offline",
            "--jobs",
            "1"
        ])
    );
    assert!(!r.0.join("far target").exists());
}

#[test]
fn release_refuses_dev_bits_and_mixed_intent() {
    let r = Rack::create();
    for cmd in [
        &["release", "--strip"][..],
        &["release", "--features", "core-gate/opened_for_its_tests"],
        &[
            "release",
            "--features=production,core-gate/opened_for_its_tests",
        ],
        &["release", "-F", "regular core-gate?/opened_for_its_tests"],
        &["release", "-F=opened_for_its_tests"],
        &["release", "-Fopened_for_its_tests"],
        &["release", "-Fprod,core-gate/opened_for_its_tests"],
        &["release", "-Fcore-gate?/opened_for_its_tests"],
        &["release", "--manifest-path=Cargo.toml"],
        &["--linker", "mold", "release"],
        &["--edit", "release"],
        &["release", "--preset", "test"],
        &["release", "--preset", "workspace"],
        &["dev", "--preset", "workspace", "--release"],
        &["release", "--", "run"],
        &["release", "--config", "profile.release.opt-level=0"],
        &["release", "-p", "pack-demo"],
        &["--once", "release"],
        &["release", "--profile=blink"],
        &["test", "--release"],
        &["dev", "--release"],
        &["dev", "--", "hello"],
        &["build", "--profile", "release"],
        &["dev", "--preset", "test"],
        &["test", "--preset", "once"],
        &["release", "--print", "--plan"],
        &[
            "release",
            "--features",
            "--config",
            "profile.release.opt-level=0",
        ],
    ] {
        r.bad(cmd);
    }
    for (key, v) in [
        ("CARGO_PROFILE_RELEASE_OPT_LEVEL", "0"),
        ("CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS", "true"),
        ("RUSTFLAGS", "-C opt-level=1"),
        ("RUSTFLAGS", "--codegen=debug-assertions=yes"),
        ("RUSTFLAGS", "-Copt_level=z"),
        ("CARGO_ENCODED_RUSTFLAGS", "-Copt-level=0"),
    ] {
        assert_eq!(
            r.blink()
                .env(key, v)
                .args(["release", "--plan"])
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    r.src(".cargo/config.toml", "[profile.release]\nopt-level=0");
    r.bad(&["release", "--plan"]);
    r.src(
        ".cargo/config.toml",
        "[profile.release.package.host-home]\ndebug-assertions=true",
    );
    r.bad(&["release", "--plan"]);
    r.src(
        ".cargo/config.toml",
        "[profile.release.build-override]\nopt-level=0",
    );
    assert_eq!(r.plan(&["release"])["profile"], "release");
    assert!(!r.0.join("far target").exists());
}

#[test]
fn included_configuration_preserves_job_precedence_and_custom_tooling() {
    let r = Rack::create();
    r.src(".cargo/a.toml", "[build]\njobs=4\n");
    r.src(".cargo/b.toml", "include=['a.toml']\n[build]\njobs=2\n");
    r.src(
        ".cargo/config.toml",
        "include=['a.toml', {path='b.toml'}, {path='optional.toml', optional=true}]\n",
    );
    let plan = r.plan(&["dev"]);
    assert_eq!(plan["jobs"]["request"], "2");
    r.src(
        ".cargo/config.toml",
        "include=['b.toml']\n[build]\njobs=1\n",
    );
    assert_eq!(r.plan(&["dev"])["jobs"]["effective"], 1);
    r.src(".cargo/a.toml", "[build]\nrustflags=['-C','opt-level=1']\n");
    assert_eq!(r.plan(&["dev"])["linker"]["name"], "cargo");
    r.bad(&["release", "--plan"]);
    r.src(".cargo/a.toml", "include=['b.toml']\n");
    let opaque = r.plan(&["dev"]);
    assert!(opaque["jobs"]["effective"].is_null());
    assert_eq!(opaque["linker"]["name"], "cargo");
}

#[test]
fn balanced_builds_and_tests_share_the_same_dependency_artifact() {
    let r = Rack::create();
    let opts = [
        "test",
        "-p",
        "pack-demo",
        "--lib",
        "--no-run",
        "--message-format=json",
    ];
    let build = ["dev", "--balanced", "--message-format=json"];
    let first = artifacts(&r.run(&build));
    assert!(
        first
            .iter()
            .any(|e| e["target"]["name"] == "pack_demo" && e["fresh"] == false)
    );
    let tests = artifacts(&r.run(&opts));
    assert!(tests.iter().any(|e| e["profile"]["test"] == true));
    let again = artifacts(&r.run(&build));
    assert!(again.iter().all(|e| e["fresh"] == true));
    let repeated = artifacts(&r.run(&opts));
    assert!(repeated.iter().all(|e| e["fresh"] == true));
    let linker = r.plan(&build);
    let test = r.plan(&opts);
    assert_eq!(linker["linker"], test["linker"]);
    assert_eq!(linker["profile"], test["profile"]);
}

#[test]
fn preparing_the_test_app_requires_a_matching_profile_and_never_runs_it() {
    let r = Rack::create();
    r.src(
        "catalog.toml",
        "version=1\n[profiles.quick]\ninherits='dev'\n[profiles.suite]\ninherits='test'\nmax-jobs=1\n[profiles.suite.packages]\npack-demo=1\n",
    );
    let opts = ["--profiles", "catalog.toml", "--preset", "suite", "-j2"];
    let app = [&["dev", "--for-tests"][..], &opts].concat();
    let tests = [&["test", "-p", "pack-demo", "--lib", "--no-run"][..], &opts].concat();
    let planned = r.plan(&app);
    let test = r.plan(&tests);
    assert_eq!(planned["mode"], "dev");
    assert_eq!(planned["production"], false);
    assert_eq!(planned["for_tests"], true);
    assert_eq!(test["for_tests"], false);
    assert_eq!(planned["profile"], "blink-suite");
    assert_eq!(planned["jobs"]["effective"], 1);
    assert_eq!(planned["args"][0], "build");
    for key in ["output_dir", "profile", "linker", "tuning", "jobs"] {
        assert_eq!(planned[key], test[key], "{key}");
    }
    assert_eq!(
        r.plan(&["dev", "--for-tests"])["args"],
        r.plan(&["dev", "--balanced"])["args"]
    );
    assert_eq!(
        r.plan(&["build", "--for-tests"])["args"],
        r.plan(&["dev", "--balanced"])["args"]
    );
    let build = [&app[..], &["--message-format=json"]].concat();
    let suite = [&tests[..], &["--message-format=json"]].concat();
    assert!(
        artifacts(&r.run(&build))
            .iter()
            .any(|a| a["target"]["name"] == "oneiron" && a["fresh"] == false)
    );
    assert!(
        artifacts(&r.run(&suite))
            .iter()
            .any(|a| a["profile"]["test"] == true)
    );
    for cmd in [&build, &suite] {
        assert!(artifacts(&r.run(cmd)).iter().all(|a| a["fresh"] == true));
    }
    assert!(r.0.join("far target/blink-suite/oneiron").is_file());
    assert!(!r.0.join("far target/release/oneiron").exists());
    for bad in [
        &["dev", "--for-tests", "--preset", "dev"][..],
        &["dev", "--for-tests", "--preset", "workspace"],
        &["dev", "--for-tests", "--once"],
        &["dev", "--for-tests", "--release"],
        &["dev", "--for-tests", "--", "x"],
        &["build", "--for-tests", "-p", "pack-demo"],
        &["home", "--for-tests", "--", "x"],
        &["run", "--for-tests"],
        &["test", "--for-tests"],
        &["check", "--for-tests"],
        &["focus", "--for-tests"],
        &["release", "--for-tests"],
        &["release", "--for-tests", "--stage", "test-app"],
    ] {
        r.bad(bad);
    }
}

#[test]
fn dev_does_not_replace_release_and_stock_can_reuse_it() {
    let r = Rack::create();
    let first = artifacts(&r.run(&["release", "--message-format=json"]));
    assert!(
        first
            .iter()
            .all(|e| e["profile"]["opt_level"] == "3" && e["profile"]["debug_assertions"] == false)
    );
    let bin = r.0.join("far target/release/oneiron");
    let bytes = fs::read(&bin).unwrap();
    let dev = artifacts(&r.run(&["build", "--message-format=json"]));
    assert!(
        dev.iter()
            .all(|e| e["profile"]["opt_level"] == "0" && e["profile"]["debug_assertions"] == true)
    );
    assert!(r.0.join("far target/blink/oneiron").is_file());
    assert!(!r.0.join("src/target").exists());
    assert_eq!(bytes, fs::read(&bin).unwrap());
    let reuse = artifacts(&ok(r
        .cmd(env!("CARGO"))
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "host-home",
            "--bin",
            "oneiron",
            "--message-format=json",
        ])
        .output()
        .unwrap()));
    assert!(reuse.iter().all(|e| e["fresh"] == true));
    let warm = artifacts(&r.run(&["dev", "-j1", "--message-format=json"]));
    assert!(warm.iter().all(|e| e["fresh"] == true));
    r.src(
        "packs/demo/src/lib.rs",
        "compile_error!(\"stale code is a bug\");",
    );
    assert!(!r.blink().arg("dev").output().unwrap().status.success());
    assert_eq!(bytes, fs::read(bin).unwrap());
}

#[test]
fn workspace_reuses_an_ordinary_cargo_build_and_test() {
    let r = Rack::create();
    let stock = |args: &[&str]| {
        artifacts(&ok(r
            .cmd(env!("CARGO"))
            .args(args)
            .args(["--locked", "--message-format=json"])
            .output()
            .unwrap()))
    };
    let dev = [
        "dev",
        "--preset",
        "workspace",
        "--linker",
        "cargo",
        "--message-format=json",
    ];
    let plan = r.plan(&dev);
    assert_eq!(plan["production"], false);
    assert_eq!(plan["profile"], "dev");
    assert_eq!(
        plan["binary"],
        r.0.join("far target/debug/oneiron").to_str().unwrap()
    );
    assert!(plan["tuning"].is_null());
    let first = stock(&["build", "-p", "host-home", "--bin", "oneiron"]);
    assert!(first.iter().any(|e| e["fresh"] == false));
    let warm = artifacts(&r.run(&dev));
    assert_eq!(first.len(), warm.len());
    assert!(warm.iter().all(|e| e["fresh"] == true));
    let auto = artifacts(&r.run(&["dev", "--preset", "workspace", "--message-format=json"]));
    assert!(
        auto.iter()
            .all(|e| e["fresh"] == true || e["target"]["name"] == "oneiron")
    );
    stock(&["test", "-p", "pack-demo", "--lib", "--no-run"]);
    let test = [
        "test",
        "--preset",
        "workspace",
        "-p",
        "pack-demo",
        "--lib",
        "--no-run",
        "--message-format=json",
    ];
    let plan = r.plan(&test);
    assert_eq!(plan["profile"], "test");
    assert_eq!(plan["linker"]["name"], "cargo");
    assert!(artifacts(&r.run(&test)).iter().all(|e| e["fresh"] == true));
    assert!(!r.0.join("far target/blink").exists());
}

#[test]
fn custom_profiles_are_explicit_and_separate() {
    let r = Rack::create();
    r.src(
        "Blink.toml",
        r#"
version=1
[profiles.agent]
inherits="dev"
debug="limited"
opt-level=1
max-jobs=1
incremental=false
[profiles.unit]
inherits="test"
dependencies=2
[profiles.unit.packages]
pack-demo=2
"#,
    );
    let catalog: Value = serde_json::from_str(&r.run(&["profiles", "--json"])).unwrap();
    assert_eq!(catalog["profiles"]["unit"]["packages"]["leaf-crypto"], 1);
    let v = r.plan(&["dev", "--preset=agent", "--jobs=8"]);
    assert_eq!(v["profile"], "blink-agent");
    assert_eq!(v["jobs"]["effective"], 1);
    assert_eq!(v["env"]["CARGO_INCREMENTAL"], "0");
    let built = artifacts(&r.run(&["--preset", "agent", "dev", "--message-format=json"]));
    assert!(built.iter().all(|v| v["profile"]["opt_level"] == "1"));
    let t = artifacts(&r.run(&[
        "--preset",
        "unit",
        "test",
        "--lib",
        "-p",
        "pack-demo",
        "--no-run",
        "--message-format=json",
    ]));
    assert!(
        t.iter()
            .any(|v| v["profile"]["test"] == true && v["profile"]["opt_level"] == "2")
    );
    assert!(r.0.join("far target/blink-agent/oneiron").exists());
    assert!(r.0.join("far target/blink-unit").exists());
    r.bad(&["dev", "--preset", "unit"]);
    r.bad(&["test", "--preset", "agent"]);
    r.bad(&["dev", "--preset", "typo"]);
    r.src("Blink.toml", "invalid syntax");
    assert_eq!(r.plan(&["release"])["profile"], "release");
    assert_eq!(r.plan(&["dev"])["profile"], "blink");
    r.bad(&["profiles"]);
}

#[test]
fn focus_accepts_job_controls_and_uses_declared_target() {
    let r = Rack::create();
    let opt = |a: &[&str]| {
        serde_json::from_str::<Value>(&ok(r
            .blink()
            .env("BLINK_MEMORY_MIB", "4096")
            .args(a)
            .output()
            .unwrap()))
        .unwrap()
    };
    for flags in [
        &["--plan", "focus", "--jobs=7", "packs/demo"][..],
        &["--plan", "-j", "7", "focus", "packs/demo"],
    ] {
        let p = opt(flags);
        let n = p["jobs"]["effective"].as_u64().unwrap();
        assert!((1..=2).contains(&n));
        assert!(p["binary"].is_null());
        assert!(
            p["args"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "pack-demo")
        );
    }
    assert_eq!(
        opt(&["--plan", "focus", "-j1", "packs/demo"])["jobs"]["effective"],
        1
    );
    r.run(&["focus", "-j1", "packs/demo", "--offline"]);
    assert!(!r.0.join("far target/blink/oneiron").exists());
    r.run(&[
        "focus",
        "-j1",
        "packs/demo",
        "--offline",
        "--target-dir",
        "different target",
        "--no-default-features",
    ]);
    assert!(r.0.join("src/different target/blink").is_dir());
    r.bad(&["-j4", "dev", "--jobs=3"]);
    r.bad(&["dev", "--jobs=0"]);
    assert_eq!(
        r.blink()
            .env("BLINK_MEMORY_MIB", "NaN")
            .arg("doctor")
            .output()
            .unwrap()
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn cargo_precedence_and_custom_toolchains() {
    let r = Rack::create();
    fs::write(r.0.join("cargo home/config.toml"), "[build]\njobs=4\n").unwrap();
    assert_eq!(r.plan(&["dev"])["jobs"]["source"], "cargo-config");
    r.src(
        ".cargo/config.toml",
        "[build]\njobs=2\n[target.'cfg(unix)']\nlinker='cc'\n",
    );
    let p = r.plan(&["dev"]);
    assert_eq!(p["jobs"]["request"], "2");
    assert_eq!(p["linker"]["name"], "cargo");
    let env: Value = serde_json::from_str(&ok(r
        .blink()
        .env("CARGO_BUILD_JOBS", "1")
        .args(["--plan", "dev"])
        .output()
        .unwrap()))
    .unwrap();
    assert_eq!(env["jobs"]["effective"], 1);
    r.src(".cargo/config.toml", "[build]\njobs=4\n");
    let p = r.plan(&["dev", "--target", "x86_64-unknown-linux-gnu"]);
    assert_eq!(p["linker"]["name"], "cargo");
    assert!(p["binary"].is_null());
    let p = r.plan(&["dev", "--target-dir", "more space"]);
    assert!(
        p["binary"]
            .as_str()
            .unwrap()
            .ends_with("more space/blink/oneiron")
    );
    let p = r.plan(&["test", "-p", "pack-demo", "--", "--jobs", "2", "--release"]);
    let values = p["args"].as_array().unwrap();
    assert_eq!(
        &values[values.len() - 4..],
        ["--", "--jobs", "2", "--release"]
    );
}
#[test]
fn staged_release_is_new_verified_and_failure_never_copies_stale_output() {
    let r = Rack::create();
    let dest = r.0.join("ship me");
    let name = dest.to_str().unwrap();
    r.bad(&["--stage", name, "dev"]);
    r.bad(&["test", "--stage", name]);
    r.bad(&["release", "--message-format=json", "--stage", name]);
    let plan = r.plan(&["release", "--stage", name]);
    assert_eq!(plan["stage"], name);
    assert!(!dest.exists());
    let first: Value = serde_json::from_str(&r.run(&["release", "--stage", name])).unwrap();
    assert_eq!(first["profile"], "release");
    assert_eq!(first["fresh"], false);
    assert!(first["bytes"].as_u64().unwrap() > 0);
    let src = r.0.join("far target/release/oneiron");
    let good = fs::read(&src).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), good);
    fs::write(&dest, "do not replace").unwrap();
    r.bad(&["release", "--stage", name]);
    assert_eq!(fs::read_to_string(&dest).unwrap(), "do not replace");
    assert_eq!(fs::read(&src).unwrap(), good);
    fs::remove_file(&dest).unwrap();
    let second: Value = serde_json::from_str(&r.run(&["release", "--stage", name])).unwrap();
    assert_eq!(second["fresh"], true);
    fs::remove_file(&dest).unwrap();
    r.src(
        "hosts/home/src/main.rs",
        "compile_error!(\"not a good release\");",
    );
    let fail = r
        .blink()
        .args(["release", "--stage", name])
        .output()
        .unwrap();
    assert_eq!(fail.status.code(), Some(101));
    assert!(!dest.exists());
    assert_eq!(fs::read(&src).unwrap(), good);
    r.src("hosts/home/src/main.rs", "fn main(){}");
    r.src("Cargo.toml","[workspace]\nresolver='2'\nmembers=['hosts/home','packs/demo']\n[profile.release]\nopt-level=0\n");
    r.bad(&["release", "--stage", name]);
    assert!(!dest.exists());
}

#[test]
fn derive_only_external_build_tools() {
    let r = Rack::create();
    for name in ["build-helper", "dual-use", "dev-only", "macrogen"] {
        let root = r.0.join(name);
        fs::create_dir_all(root.join("src")).unwrap();
        let extra = if name == "macrogen" {
            "[lib]\nproc-macro=true\n"
        } else {
            ""
        };
        fs::write(
            root.join("Cargo.toml"),
            format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{extra}"),
        )
        .unwrap();
        fs::write(root.join("src/lib.rs"), "").unwrap();
    }
    r.src(
        "packs/demo/Cargo.toml",
        r#"[package]
name='pack-demo'
version='0.1.0'
edition='2021'
[dependencies]
dual-use={path='../../../dual-use'}
macrogen={path='../../../macrogen'}
[build-dependencies]
build-helper={path='../../../build-helper'}
dual-use={path='../../../dual-use'}
[dev-dependencies]
dev-only={path='../../../dev-only'}
"#,
    );
    r.src("packs/demo/build.rs", "fn main() {}\n");
    ok(r.cmd(env!("CARGO"))
        .args(["generate-lockfile", "--offline"])
        .output()
        .unwrap());
    let before = fs::read(r.0.join("src/Cargo.lock")).unwrap();
    let input = [
        "profiles",
        "--derive-test",
        "gate",
        "-p",
        "pack-demo",
        "--offline",
    ];
    let body = r.run(&input);
    assert!(body.contains("[profiles.gate.packages]"));
    assert!(body.contains("build-helper = 0") && body.contains("macrogen = 0"));
    assert!(!body.contains("dual-use") && !body.contains("dev-only"));
    let value: Value = serde_json::from_str(&r.run(&[
        "profiles",
        "--derive-test",
        "gate",
        "--workspace",
        "--offline",
        "--json",
    ]))
    .unwrap();
    assert_eq!(
        value["profiles"]["gate"]["packages"],
        serde_json::json!({"build-helper":0,"macrogen":0})
    );
    assert_eq!(before, fs::read(r.0.join("src/Cargo.lock")).unwrap());
    assert!(!r.0.join("src/Blink.toml").exists());
    r.src("profiles.toml", &body);
    let args = [
        "test",
        "--preset",
        "gate",
        "--profiles",
        "profiles.toml",
        "-p",
        "pack-demo",
        "--offline",
        "--lib",
        "--no-run",
        "--message-format=json",
    ];
    let plan = r.plan(&args);
    assert_eq!(plan["profile"], "blink-gate");
    assert_eq!(plan["production"], false);
    let units = r.run(&args);
    let mut observed = std::collections::BTreeMap::new();
    for line in units.lines() {
        let event: Value = serde_json::from_str(line).unwrap();
        if event["reason"] == "compiler-artifact" {
            observed.insert(
                event["target"]["name"].as_str().unwrap().to_owned(),
                event["profile"]["opt_level"].as_str().unwrap().to_owned(),
            );
        }
    }
    for name in ["build_helper", "macrogen"] {
        assert_eq!(observed[name], "0");
    }
    for name in ["dual_use", "dev_only"] {
        assert_eq!(observed[name], "1");
    }
    assert_eq!(observed["pack_demo"], "0");
}

#[test]
fn derive_needs_an_explicit_selection_and_safe_catalog() {
    let r = Rack::create();
    for args in [
        vec!["profiles", "--derive-test", "x"],
        vec!["profiles", "--derive-test", "release", "--workspace"],
        vec![
            "profiles",
            "--derive-test",
            "x",
            "--workspace",
            "-p",
            "pack-demo",
        ],
        vec!["profiles", "--derive-test", "x", "--workspace", "--release"],
        vec![
            "profiles",
            "--derive-test",
            "x",
            "--workspace",
            "--config",
            "x",
        ],
        vec![
            "profiles",
            "--derive-test",
            "x",
            "-p",
            "no-such-package",
            "--offline",
        ],
        vec![
            "profiles",
            "--derive-test",
            "x",
            "--workspace",
            "--profiles",
            "file",
        ],
        vec!["profiles", "--derive-test", "x", "--workspace", "--print"],
    ] {
        r.bad(&args)
    }
    assert!(!r.0.join("src/Blink.toml").exists());
}

#[cfg(unix)]
#[test]
fn verify_the_application_before_starting_tests() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let r = Rack::with_home_tests();
    let dir = r.0.join("far target/blink-balanced");
    fs::create_dir_all(dir.join("deps")).unwrap();
    let exe = dir.join("oneiron");
    let harness = dir.join("deps/app-harness");
    let driver = r.0.join("fixture cargo");
    let reports = r.0.join("cargo-events");
    fs::write(
        &driver,
        r#"#!/bin/sh
if [ "$1" = metadata ]; then exec "$REAL_CARGO" "$@"; fi
for arg in "$@"; do
    if [ "$arg" = "--no-run" ]; then
        cat "$REPORTS"
        exit "$RESULT"
    fi
done
printf 'second phase'
"#,
    )
    .unwrap();
    for p in [&exe, &harness] {
        fs::write(p, "inert").unwrap();
    }
    for p in [&driver, &exe, &harness] {
        fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let app = json!({"reason":"compiler-artifact","target":{"kind":["bin"],"name":"oneiron","src_path":r.0.join("src/hosts/home/src/main.rs")},"profile":{"debug_assertions":true,"test":false},"executable":exe});
    let test = json!({"reason":"compiler-artifact","target":{"kind":["test"],"name":"lane_stamp_at_the_merge","src_path":r.0.join("src/hosts/home/tests/lane_stamp_at_the_merge.rs")},"profile":{"test":true},"executable":harness});
    let finish = json!({"reason":"build-finished","success":true});
    let run = |s: String, code: &str| {
        fs::write(&reports, s).unwrap();
        r.blink()
            .env("CARGO", &driver)
            .env("REAL_CARGO", env!("CARGO"))
            .env("REPORTS", &reports)
            .env("RESULT", code)
            .args(["test", "--with-app", "-p", "pack-demo", "--linker", "cargo"])
            .output()
            .unwrap()
    };
    let valid = format!("{app}\n{test}\n{finish}\n");
    assert_eq!(ok(run(valid.clone(), "0")), "second phase");
    // The new Cargo layout ties the executable hash to its build unit.
    // Materialize every bad file too, so mere existence cannot pass the test.
    let name = "lane_stamp_at_the_merge-0123456789abcdef";
    for (folder, file, accepted) in [
        ("build/host-home/0123456789abcdef/out", name, true),
        ("build/host-home/0123456789abcde0/out", name, false),
        ("build/pack-demo/0123456789abcdef/out", name, false),
        ("build/host-home/0123456789abcdef/scratch", name, false),
        (
            "build/host-home/123/out",
            "lane_stamp_at_the_merge-123",
            false,
        ),
        (
            "build/host-home/0123456789abcdef/out",
            "other-0123456789abcdef",
            false,
        ),
        (
            "build/host-home/0123456789abcdeg/out",
            "lane_stamp_at_the_merge-0123456789abcdeg",
            false,
        ),
    ] {
        let product = dir.join(folder).join(file);
        fs::create_dir_all(product.parent().unwrap()).unwrap();
        fs::copy(&harness, &product).unwrap();
        let mut event = test.clone();
        event["executable"] = json!(product);
        let outcome = run(format!("{app}\n{event}\n{finish}\n"), "0");
        if accepted {
            assert_eq!(ok(outcome), "second phase");
        } else {
            assert_eq!(outcome.status.code(), Some(2), "{product:?}");
            assert!(outcome.stdout.is_empty());
        }
    }
    let denied = run(valid.clone(), "17");
    assert_eq!(denied.status.code(), Some(17));
    assert!(denied.stdout.is_empty());
    for invalid in [
        format!("{test}\n{finish}"),
        format!("{app}\n{finish}"),
        format!("{app}\n{test}"),
        format!("{app}\n{app}\n{test}\n{finish}"),
        format!("{valid}{finish}"),
        format!("broken event\n{valid}"),
        valid.replace("\"test\":false", "\"test\":true"),
        valid.replace("\"debug_assertions\":true", "\"debug_assertions\":false"),
        valid.replace("hosts/home/src/main.rs", "packs/demo/src/lib.rs"),
        valid.replace("blink-balanced/oneiron", "release/oneiron"),
    ] {
        let outcome = run(invalid.clone(), "0");
        assert_eq!(outcome.status.code(), Some(2), "{invalid}");
        assert!(outcome.stdout.is_empty());
    }
    fs::remove_file(&exe).unwrap();
    assert_eq!(run(valid, "0").status.code(), Some(2));
}

#[test]
fn with_app_keeps_a_split_slot_together_for_only_that_command() {
    let r = Rack::with_home_tests();
    let target = r.0.join("far target");
    let build = r.0.join("private build/{workspace-path-hash}");
    let pair = ["test", "--with-app", "-p", "pack-demo", "--offline", "-j1"];
    let invoke = |flags: &[&str], plan: bool| {
        let mut cmd = r.blink();
        cmd.args(flags).env("CARGO_BUILD_BUILD_DIR", &build);
        if plan {
            cmd.arg("--plan");
        }
        ok(cmd.output().unwrap())
    };
    let app: Value = serde_json::from_str(&invoke(&pair, true)).unwrap();
    assert_eq!(
        app["env"],
        serde_json::json!({"CARGO_BUILD_BUILD_DIR":target})
    );
    assert!(app["prepare_args"].is_array());
    assert!(!target.exists());
    for args in [
        &["test", "-p", "pack-demo"][..],
        &["dev"],
        &["release"],
        &["check"],
    ] {
        let plan: Value = serde_json::from_str(&invoke(args, true)).unwrap();
        assert!(plan["env"].get("CARGO_BUILD_BUILD_DIR").is_none());
    }
    for _ in 0..2 {
        assert!(invoke(&pair, false).contains("test finds_application ... ok"));
    }
    assert!(target.join("blink-balanced/oneiron").is_file());
    assert!(!r.0.join("private build").exists());
}

#[test]
fn app_build_dir_obeys_config_and_command_line_target_precedence() {
    let r = Rack::with_home_tests();
    r.src(
        ".cargo/config.toml",
        "[build]\nbuild-dir='separate/{workspace-path-hash}'\n",
    );
    let args = [
        "test",
        "--with-app",
        "-p",
        "pack-demo",
        "--target-dir",
        "../different target",
        "--offline",
    ];
    let plan = r.plan(&args);
    let folder = PathBuf::from(plan["env"]["CARGO_BUILD_BUILD_DIR"].as_str().unwrap());
    assert_eq!(
        PathBuf::from(plan["output_dir"].as_str().unwrap()),
        folder.join("blink-balanced")
    );
    assert!(r.run(&args).contains("test finds_application ... ok"));
    assert!(
        r.0.join("different target/blink-balanced/oneiron")
            .is_file()
    );
    assert!(!r.0.join("far target").exists());
    assert!(!r.0.join("src/separate").exists());
    r.bad(&[
        "test",
        "--with-app",
        "-p",
        "pack-demo",
        "--plan",
        "--target-dir",
        "out/{workspace-path-hash}",
    ]);
}
