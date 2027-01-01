//! Stage only a verified Cargo release artifact. Never take an arbitrary
//! previous executable from the target folder. Never overwrite a destination.
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

struct Artifact {
    path: PathBuf,
    handle: File,
    fresh: bool,
}

fn verify_input(reported: &Value, expected: &Path) -> Result<(), String> {
    let actual = reported
        .as_str()
        .map(Path::new)
        .filter(|p| p.is_absolute())
        .and_then(|p| p.canonicalize().ok());
    let expected = expected
        .canonicalize()
        .map_err(|e| format!("missing Oneiron release input {} ({e})", expected.display()))?;
    if !expected.is_file() || actual.as_deref() != Some(&expected) {
        return Err(format!(
            "expected Oneiron release input {}",
            expected.display()
        ));
    }
    Ok(())
}

fn artifact(row: &Value, root: &Path) -> Result<Artifact, String> {
    let path = PathBuf::from(
        row["executable"]
            .as_str()
            .ok_or("expected executable path")?,
    );
    let p = &row["profile"];
    if row["target"]["kind"] != json!(["bin"])
        || row["target"]["name"] != "oneiron"
        || p["opt_level"] != "3"
        || p["debug_assertions"] != false
        || p["test"] != false
        || !path.is_absolute()
        || path.file_name().is_none_or(|n| n != "oneiron")
        || path
            .parent()
            .and_then(Path::file_name)
            .is_none_or(|n| n != "release")
    {
        return Err("refusing to stage anything except an optimized Oneiron release (opt-level=3, debug assertions off)".into());
    }
    let home = root.join("hosts/home");
    verify_input(&row["manifest_path"], &home.join("Cargo.toml"))?;
    verify_input(&row["target"]["src_path"], &home.join("src/main.rs"))?;
    // Reject symlinks and special files before opening the reported path.
    if !fs::symlink_metadata(&path)
        .map_err(|e| e.to_string())?
        .is_file()
    {
        return Err("expected a regular Oneiron release file".into());
    }
    let handle = File::open(&path).map_err(|e| e.to_string())?;
    Ok(Artifact {
        path,
        handle,
        fresh: row["fresh"] == true,
    })
}

fn collect(mut input: impl BufRead, root: &Path) -> Result<Artifact, String> {
    let mut candidate = None;
    let mut success = false;
    let mut buf = Vec::new();
    while {
        buf.clear();
        input
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?
            != 0
    } {
        let row: Value =
            serde_json::from_slice(&buf).map_err(|_| "unexpected Cargo output while staging")?;
        match row["reason"].as_str() {
            Some("compiler-artifact") => {
                // Dependency features can be enabled transitively, even on a fresh build.
                if row["target"]["name"] == "core_gate" {
                    let features = row["features"]
                        .as_array()
                        .ok_or("missing core-gate features")?;
                    if features.iter().any(|f| f == "opened_for_its_tests") {
                        return Err("refusing to stage core-gate with the test-only opened_for_its_tests feature".into());
                    }
                }
                if !row["executable"].is_null() {
                    if candidate.is_some() || success {
                        return Err("ambiguous release artifact stream".into());
                    }
                    candidate = Some(artifact(&row, root)?);
                }
            }
            Some("build-finished") => {
                if success || row["success"] != true {
                    return Err("Cargo did not finish the release successfully".into());
                }
                success = true;
            }
            Some(_) => {}
            None => return Err("unexpected Cargo message".into()),
        }
    }
    if !success {
        return Err("missing successful Cargo build-finished event".into());
    }
    candidate.ok_or_else(|| "Cargo did not report the Oneiron release executable".into())
}

fn write_new(source: &mut File, dest: &Path) -> io::Result<u64> {
    // Check the same open file we will copy, after Cargo has exited.
    let meta = source.metadata()?;
    if !meta.is_file() || meta.len() == 0 {
        return Err(io::Error::other("expected a regular nonempty executable"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::other("Oneiron release is not executable"));
        }
    }
    let dir = dest.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".blink-stage-{}", std::process::id()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let result = (|| {
        let size = io::copy(source, &mut file)?;
        if size == 0 || size != meta.len() {
            return Err(io::Error::other("source changed while staging"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(
                meta.permissions().mode() & 0o777,
            ))?;
        }
        file.sync_all()?;
        // A hard link is atomic and fails if a competing job won the name.
        // Both names are in the destination directory, even across mounts.
        fs::hard_link(&tmp, dest)?;
        Ok(size)
    })();
    let _ = fs::remove_file(&tmp);
    result
}

pub fn run(cmd: &mut Command, dest: &Path, root: &Path) -> Result<ExitCode, String> {
    let dest = std::path::absolute(dest).map_err(|e| e.to_string())?;
    if dest.parent().is_none_or(|p| !p.is_dir()) || fs::symlink_metadata(&dest).is_ok() {
        return Err("--stage needs a new file name in an existing directory".into());
    }
    let mut child = cmd
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start Cargo ({e})"))?;
    let mut reader = BufReader::new(child.stdout.take().expect("stdout piped"));
    let outcome = collect(&mut reader, root);
    // Drain the pipe after an invalid event so Cargo can finish normally.
    if outcome.is_err() {
        let _ = io::copy(&mut reader, &mut io::sink());
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Ok(ExitCode::from(status.code().unwrap_or(1) as u8));
    }
    let mut artifact = outcome?;
    let bytes = write_new(&mut artifact.handle, &dest)
        .map_err(|e| format!("could not stage {} ({e})", dest.display()))?;
    println!(
        "{}",
        json!({"profile":"release","binary":artifact.path,"staged":dest,"bytes":bytes,"fresh":artifact.fresh})
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_incomplete_or_misleading_success() {
        for input in [
            r#"{"reason":"build-finished","success":true}"#,
            r#"{"reason":"build-finished","success":false}"#,
            r#"{"reason":"compiler-artifact","executable":"/work/blink/oneiron"}"#,
            r#"garbage"#,
            "",
        ] {
            assert!(collect(input.as_bytes(), Path::new(".")).is_err());
        }
    }
}
