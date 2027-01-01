//! The example graph from bench/test_tune.py, using only local path dependencies.
//! Exercise Cargo's own feature resolution without building any package.
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const BLINK: &str = env!("CARGO_BIN_EXE_cargo-blink");
const CARGO: &str = env!("CARGO");
static NEXT: AtomicUsize = AtomicUsize::new(0);
struct Fixture(PathBuf);

fn output(cmd: &mut Command) -> String {
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{cmd:?}\n{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = env::temp_dir().join(format!(
            "blink tuning {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root);
        fs::write(
            fixture.0.join("Cargo.toml"),
            "[workspace]\nresolver='2'\nmembers=['members/*']\n",
        )
        .unwrap();
        let app = r#"[dependencies]
hot = { path = "../hot" }
untouched = { path = "../untouched" }
addon = { path = "../addon", optional = true }
mac = { path = "../mac" }
[build-dependencies]
builder = { path = "../builder" }
[dev-dependencies]
suite = { path = "../suite" }
"#;
        for (name, manifest) in [
            ("app", app),
            ("hot", "[dependencies]\nshared = { path = '../shared' }\n"),
            ("mac", "[lib]\nproc-macro = true\n"),
            ("shared", ""),
            ("untouched", ""),
            ("addon", ""),
            ("builder", ""),
            ("suite", ""),
            ("spare", ""),
        ] {
            let member = fixture.0.join("members").join(name);
            fs::create_dir_all(member.join("src")).unwrap();
            fs::write(member.join("src/lib.rs"), "").unwrap();
            fs::write(
                member.join("Cargo.toml"),
                format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{manifest}"),
            )
            .unwrap();
        }
        fs::write(fixture.0.join("members/app/build.rs"), "fn main(){}").unwrap();
        output(
            fixture
                .command(CARGO)
                .args(["generate-lockfile", "--offline"]),
        );
        fixture
    }

    fn command(&self, exe: &str) -> Command {
        let mut cmd = Command::new(exe);
        cmd.current_dir(&self.0)
            .env("CARGO", CARGO)
            .env("CARGO_HOME", self.0.join("cargo home"))
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_TARGET_DIR", self.0.join("target"))
            .env_remove("CARGO_BUILD_TARGET")
            .env_remove("CARGO_BUILD_BUILD_DIR")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("RUSTFLAGS");
        cmd
    }

    fn native(&self, args: &[&str]) -> Command {
        let mut cmd = self.command(BLINK);
        cmd.args(["profiles", "--derive"]).args(args);
        cmd
    }

    fn python(&self, args: &[&str]) -> Command {
        // Use the just-built Blink binary when the Python reference validates
        // its temporary catalog. No installation or user configuration needed.
        let dirs = [BLINK, CARGO].map(|path| Path::new(path).parent().unwrap().to_path_buf());
        let path = env::join_paths(
            dirs.into_iter()
                .chain(env::split_paths(&env::var_os("PATH").unwrap_or_default())),
        )
        .unwrap();
        let mut cmd = self.command("python3");
        cmd.env("PATH", path)
            .args(["-I", "-B"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("rack/tune.py"))
            .args(args);
        cmd
    }
}

#[test]
fn catalogs_match_the_python_fixtures_and_resolve_without_building() {
    let f = Fixture::new();
    let lock = fs::read(f.0.join("Cargo.lock")).unwrap();
    // Fixed expectations always run. Compare the live reference too when available.
    let has_python = f
        .command("python3")
        .args([
            "-I",
            "-B",
            "-c",
            "import sys; sys.exit(sys.version_info < (3, 9))",
        ])
        .output()
        .is_ok_and(|o| o.status.success());
    let cases: &[(&[&str], &str, Value)] = &[
        (
            &[
                "tryout",
                "-p",
                "app",
                "--optimize",
                "hot",
                "--also",
                "suite",
            ],
            "test",
            json!({"hot":1,"shared":1,"suite":1}),
        ),
        (
            &[
                "run",
                "--package=app",
                "--base=dev",
                "--optimize=app",
                "--features=addon",
                "--level=2",
            ],
            "dev",
            json!({"app":2,"hot":2,"shared":2,"addon":2,"untouched":2}),
        ),
        (
            &[
                "all",
                "--workspace",
                "--also",
                "hot",
                "--also",
                "spare",
                "--base",
                "once",
                "--level",
                "3",
            ],
            "once",
            json!({"hot":3,"spare":3}),
        ),
        (
            &[
                "combined",
                "-papp",
                "-pspare",
                "-Fapp/addon",
                "--optimize",
                "hot",
                "--optimize",
                "spare",
                "--also",
                "addon",
            ],
            "test",
            json!({"addon":1,"hot":1,"shared":1,"spare":1}),
        ),
    ];
    for &(args, base, ref packages) in cases {
        let name = args[0];
        let toml = output(&mut f.native(args));
        let doc: Value = serde_json::from_str(&output(f.native(args).arg("--json"))).unwrap();
        assert_eq!(
            doc,
            json!({"version":1,"profiles":{(name):{
                "inherits":base,"dependencies":0,"packages":packages
            }}})
        );
        let mut expected = format!(
            "version = 1\n\n[profiles.{name}]\ninherits = \"{base}\"\ndependencies = 0\n\n[profiles.{name}.packages]\n"
        );
        for (key, level) in packages.as_object().unwrap() {
            expected += &format!("{key} = {level}\n");
        }
        assert_eq!(toml, expected);
        if has_python {
            assert_eq!(toml, output(&mut f.python(args)));
            let reference: Value =
                serde_json::from_str(&output(f.python(args).arg("--json"))).unwrap();
            assert_eq!(doc, reference);
        }
        fs::write(f.0.join("catalog.toml"), toml).unwrap();
        let listing: Value = serde_json::from_str(&output(f.command(BLINK).args([
            "profiles",
            "--profiles",
            "catalog.toml",
            "--json",
        ])))
        .unwrap();
        let resolved = &listing["profiles"][name];
        assert_eq!(resolved["base"], base);
        assert_eq!(resolved["dependencies"], 0);
        assert!(resolved["packages"].get("leaf-crypto").is_none());
        for (key, level) in packages.as_object().unwrap() {
            assert_eq!(&resolved["packages"][key], level);
        }
    }
    assert_eq!(fs::read(f.0.join("Cargo.lock")).unwrap(), lock);
    assert!(!f.0.join("Blink.toml").exists());
    assert!(!f.0.join("target").exists());
}

#[test]
fn bad_inputs_and_missing_dependencies_produce_no_catalog() {
    let f = Fixture::new();
    let bad = |cmd: &mut Command| {
        let result = cmd.output().unwrap();
        assert_eq!(result.status.code(), Some(2), "{cmd:?}");
        assert!(result.stdout.is_empty(), "{cmd:?}");
        assert!(!result.stderr.is_empty());
    };
    for args in [
        &["x", "-papp"][..],
        &["x", "--also", "app"],
        &["x", "--workspace", "-papp", "--also", "app"],
        &["x", "-papp", "--also=mac"],
        &["x", "-papp", "--optimize=builder"],
        &["x", "-papp", "--also=addon"],
        &["x", "-papp", "--also=spare"],
        &["x", "-papp", "--base=dev", "--also=suite"],
        &["x", "-papp", "--base=once", "--optimize=suite"],
        &["x", "-papp", "--base=release", "--also=hot"],
        &["x", "-papp", "--base=bad", "--also=hot"],
        &["release", "-papp", "--also=hot"],
        &["a.b", "-papp", "--also=hot"],
        &["x", "-papp", "--level=0", "--optimize=hot"],
        &["x", "-papp", "--level=4", "--optimize=hot"],
        &["x", "-papp", "--optimize=hot", "--also"],
        &["x", "-papp", "--also=hot", "--config", "a.b=1"],
        &["x", "-papp", "--also=hot", "--release"],
        &["x", "-papp", "--also=hot", "--profiles", "missing.toml"],
        &["x", "-papp", "--also=hot", "--print"],
    ] {
        bad(&mut f.native(args));
    }
    for invalid in [
        "-p=",
        "--package=",
        "--target=",
        "--features=",
        "-F=",
        "--json=1",
        "--workspace=no",
        "--offline=false",
        "--also=hot",
        "--base=dev",
    ] {
        bad(f.command(BLINK).args([
            "profiles",
            "--derive-test",
            "x",
            "-papp",
            "--offline",
            invalid,
        ]));
    }
    let args = ["x", "-papp", "--also=hot"];
    bad(f.native(&args).env("CARGO", f.0.join("nonexistent-cargo")));
    fs::remove_file(f.0.join("Cargo.lock")).unwrap();
    bad(&mut f.native(&args));
    assert!(!f.0.join("Cargo.lock").exists());
}
