//! Resolve Cargo's own path templates before comparing two visits to a build slot.
use serde::Deserialize;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

#[derive(Deserialize, serde::Serialize, PartialEq)]
pub(crate) struct Layout {
    pub(crate) workspace_root: PathBuf,
    pub(crate) target_directory: PathBuf,
    pub(crate) build_directory: Option<PathBuf>,
}

impl Layout {
    fn validate(&self) -> Result<(), String> {
        if !self.workspace_root.is_absolute()
            || !self.target_directory.is_absolute()
            || self
                .build_directory
                .as_ref()
                .is_some_and(|p| !p.is_absolute())
        {
            return Err("expected absolute paths from Cargo".into());
        }
        Ok(())
    }

    pub(crate) fn compare(&self, old: &Layout) -> Result<Vec<&'static str>, String> {
        old.validate()?;
        if self.build_directory.is_none() || old.build_directory.is_none() {
            return Err(
                "cannot compare intermediates because Cargo omitted build_directory".into(),
            );
        }
        let mut fields = vec![];
        if self.workspace_root != old.workspace_root {
            fields.push("workspace_root");
        }
        if self.target_directory != old.target_directory {
            fields.push("target_directory");
        }
        if self.build_directory != old.build_directory {
            fields.push("build_directory");
        }
        Ok(fields)
    }
}

#[derive(Deserialize)]
struct Snapshot {
    schema: u32,
    #[serde(flatten)]
    layout: Layout,
}

fn previous(path: &Path) -> Result<Layout, String> {
    let body = std::fs::read(path).map_err(|e| format!("{} ({e})", path.display()))?;
    let old: Snapshot = serde_json::from_slice(&body)
        .map_err(|e| format!("expected an earlier paths --json snapshot ({e})"))?;
    if old.schema != 1 {
        return Err("unknown paths snapshot schema".into());
    }
    Ok(old.layout)
}

pub fn run(args: &[OsString]) -> Result<ExitCode, String> {
    const USAGE: &str = "usage: cargo blink paths [--json] [--compare SNAPSHOT]";
    let mut json = false;
    let mut compare = None;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--json") if !json => json = true,
            Some("--compare") if compare.is_none() => {
                compare = Some(previous(Path::new(it.next().ok_or(USAGE)?))?);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let out = metadata()?;
    let layout: Layout =
        serde_json::from_slice(&out).map_err(|e| format!("invalid Cargo metadata ({e})"))?;
    show(layout, compare, json)
}

pub(crate) fn metadata() -> Result<Vec<u8>, String> {
    let out = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "metadata",
            "--format-version=1",
            "--no-deps",
            "--offline",
            "--locked",
        ])
        .output()
        .map_err(|e| format!("could not start Cargo metadata ({e})"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed\n{}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(out.stdout)
}

fn show(layout: Layout, compare: Option<Layout>, json: bool) -> Result<ExitCode, String> {
    layout.validate()?;
    let changed = compare
        .as_ref()
        .map(|old| layout.compare(old))
        .transpose()?;
    let split = layout
        .build_directory
        .as_ref()
        .map(|p| p != &layout.target_directory);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "schema":1, "workspace_root":layout.workspace_root,
                "target_directory":layout.target_directory, "build_directory":layout.build_directory,
                "split":split, "changed":changed,
            })
        );
    } else {
        println!("Workspace        {}", layout.workspace_root.display());
        println!("Final artifacts  {}", layout.target_directory.display());
        if let Some(path) = &layout.build_directory {
            println!("Intermediates    {}", path.display());
            if split == Some(true) {
                println!("Keep both directories on persistent storage for this build slot.");
            }
        } else {
            println!("Intermediates    unknown (Cargo omitted build_directory)");
        }
        if let Some(fields) = &changed {
            if fields.is_empty() {
                println!("Paths match. Only Cargo can confirm artifact reuse.");
            } else {
                println!("Changed   {}", fields.join(", "));
            }
        }
    }
    Ok(if changed.is_some_and(|c| !c.is_empty()) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_build_directory_does_not_assume_default_layout() {
        let here = std::env::current_dir().unwrap();
        let v = serde_json::json!({"workspace_root":here, "target_directory":here});
        let layout: Layout = serde_json::from_value(v).unwrap();
        assert!(layout.validate().is_ok());
        assert!(layout.build_directory.is_none());
        assert!(layout.compare(&layout).is_err());
    }
}
