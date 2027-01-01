//! Exercise release checks with controlled Cargo messages. The real Cargo
//! build, warm handoff and failure paths run in tests/rack.rs.
#![cfg(unix)]

use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::Command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn staging_checks_home_inputs_gate_features_and_executable() {
    let dir = std::env::temp_dir().join(format!("blink staging {}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let fixture = Fixture(dir);
    let root = &fixture.0;
    let home = root.join("hosts/home");
    let bin = root.join("far target/release/oneiron");
    let dest = root.join("handoff");
    let driver = root.join("fixture cargo");
    fs::create_dir_all(home.join("src")).unwrap();
    fs::create_dir_all(bin.parent().unwrap()).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nmembers=['hosts/home']\n",
    )
    .unwrap();
    fs::write(
        home.join("Cargo.toml"),
        "[package]\nname='host-home'\n[[bin]]\nname='oneiron'\npath='src/main.rs'\n",
    )
    .unwrap();
    fs::write(home.join("src/main.rs"), "fn main(){}").unwrap();
    fs::write(home.join("src/other.rs"), "fn main(){}").unwrap();
    symlink(&home, root.join("alias")).unwrap();
    fs::write(&driver, "#!/bin/sh\ncat events\n").unwrap();
    fs::write(&bin, "inert fixture").unwrap();
    for path in [&driver, &bin] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let app = json!({
        "reason": "compiler-artifact", "executable": bin, "fresh": true,
        "manifest_path": root.join("alias/Cargo.toml"),
        "target": {"kind": ["bin"], "name": "oneiron", "src_path": root.join("alias/src/main.rs")},
        "profile": {"opt_level": "3", "debug_assertions": false, "test": false}
    });
    let gate = json!({
        "reason": "compiler-artifact", "target": {"kind": ["lib"], "name": "core_gate"},
        "features": [], "executable": null, "fresh": true
    });
    let finish = json!({"reason": "build-finished", "success": true});
    let stage = |dependency: &Value, product: &Value| {
        fs::write(
            root.join("events"),
            format!("{dependency}\n{product}\n{finish}\n"),
        )
        .unwrap();
        Command::new(env!("CARGO_BIN_EXE_cargo-blink"))
            .current_dir(root)
            .env("CARGO", &driver)
            .env("CARGO_HOME", root.join("cargo-home"))
            .env("CARGO_TARGET_DIR", root.join("far target"))
            .args(["release", "--stage"])
            .arg(&dest)
            .output()
            .unwrap()
    };
    let ok = stage(&gate, &app);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    assert_eq!(fs::read(&dest).unwrap(), fs::read(&bin).unwrap());
    assert_ne!(fs::metadata(&dest).unwrap().permissions().mode() & 0o111, 0);
    fs::remove_file(&dest).unwrap();

    let reject = |dependency: &Value, product: &Value, why: &str| {
        let outcome = stage(dependency, product);
        let stderr = String::from_utf8_lossy(&outcome.stderr);
        assert_eq!(outcome.status.code(), Some(2), "{stderr}");
        assert!(stderr.contains(why), "{stderr}");
        assert!(outcome.stdout.is_empty() && !dest.exists());
    };
    let mut wrong = app.clone();
    wrong["manifest_path"] = json!(root.join("Cargo.toml"));
    reject(&gate, &wrong, "Cargo.toml");
    let mut wrong = app.clone();
    wrong["target"]["src_path"] = json!(home.join("src/other.rs"));
    reject(&gate, &wrong, "src/main.rs");
    let mut test_gate = gate.clone();
    test_gate["features"] = json!(["default", "opened_for_its_tests"]);
    reject(&test_gate, &app, "opened_for_its_tests");
    test_gate["fresh"] = json!(false);
    reject(&test_gate, &app, "opened_for_its_tests");

    fs::set_permissions(&bin, fs::Permissions::from_mode(0o644)).unwrap();
    reject(&gate, &app, "not executable");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(&bin, "").unwrap();
    reject(&gate, &app, "nonempty");
    fs::remove_file(&bin).unwrap();
    symlink(&driver, &bin).unwrap();
    reject(&gate, &app, "regular");
}
