//! Explicitly opt into the Oneiron source change. Builds never edit the source tree.
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const PATCH: &[u8] = include_bytes!("../patches/oneiron-forms.patch");
const USAGE: &str = "usage: cargo blink split [--check | --diff | --apply]";

fn git_apply(check: bool) -> Result<(), String> {
    let mut cmd = Command::new("git");
    cmd.arg("apply").arg("--whitespace=error");
    if check {
        cmd.arg("--check");
    }
    let mut child = cmd
        .arg("-")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot start git apply ({e})"))?;
    let sent = child
        .stdin
        .take()
        .ok_or("missing git input")?
        .write_all(PATCH);
    let status = child
        .wait()
        .map_err(|e| format!("waiting for git apply failed ({e})"))?;
    if !status.success() {
        return Err(
            "git rejected the Oneiron patch. Check the source revision and existing changes."
                .into(),
        );
    }
    sent.map_err(|e| format!("writing patch failed ({e})"))
}

pub fn run(args: &[OsString], print: bool) -> Result<(), String> {
    let mode = match args {
        [] => "--check",
        [a] => a.to_str().ok_or(USAGE)?,
        _ => return Err(USAGE.into()),
    };
    if mode == "--diff" {
        io::stdout()
            .lock()
            .write_all(PATCH)
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    if !matches!(mode, "--check" | "--apply") {
        return Err(USAGE.into());
    }
    let apply = mode == "--apply";
    if print {
        println!("git apply --whitespace=error --check -  # embedded Oneiron patch");
        if apply {
            println!("git apply --whitespace=error -  # embedded Oneiron patch");
        }
        return Ok(());
    }
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let top = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("cannot locate git checkout ({e})"))?;
    if !top.status.success()
        || !Path::new("hosts/home/src/linked.rs").is_file()
        || !Path::new("hosts/node/src/forms.rs").is_file()
        || Path::new(String::from_utf8_lossy(&top.stdout).trim_end())
            .canonicalize()
            .ok()
            .as_ref()
            != Some(&root)
    {
        return Err("run split from the root of a Oneiron Git checkout".into());
    }
    git_apply(true)?;
    if apply {
        git_apply(false)?;
        eprintln!(
            "Applied the Oneiron form-reader patch to the working tree. Review new files with git status."
        );
    } else {
        eprintln!(
            "The Oneiron patch applies cleanly. Use split --diff to review or split --apply to apply."
        );
    }
    Ok(())
}
