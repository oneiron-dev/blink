//! An explicit Linux-only experiment for new private slots. Cargo always runs.
use super::{prime, settings};
use serde_json::{Value, json};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

const RECORD: &str = "--record-lint";
const COPY: &str = "--prime-from-lint";
const BASE: &str = "--prime-from-base";

// Cargo can inherit an effective count from config or the environment with no
// --jobs in its argv. Also respect CPU affinity when handed a larger grant.
pub(super) fn worker_limit(effective: Option<usize>, cpu: usize) -> usize {
    effective.unwrap_or(1).min(cpu).clamp(1, 4)
}

pub(super) enum Intent {
    Regular,
    Record,
    Copy(PathBuf),
    Delta(PathBuf),
}

pub(super) enum Visit {
    Ordinary,
    Capture(String),
    Restored,
}

impl Intent {
    pub fn take(args: &mut Vec<OsString>) -> Result<Self, String> {
        let mut intent = Self::Regular;
        let mut i = 0;
        while i < args.len() && args[i] != "--" {
            let raw = args[i].to_str().unwrap_or_default();
            let flag = raw.split_once('=').map_or(raw, |(name, _)| name);
            if raw != RECORD && !matches!(flag, COPY | BASE) {
                i += 1;
                continue;
            }
            if !matches!(intent, Self::Regular) {
                return Err(format!("use only one of {RECORD}, {COPY} or {BASE}, once"));
            }
            if raw == RECORD {
                intent = Self::Record;
            } else {
                let file = PathBuf::from(
                    settings::option(&args[i..], flag)
                        .ok_or_else(|| format!("{flag} needs a trusted absolute receipt path"))?,
                );
                super::literal(&file)?;
                let pin = file.file_stem().and_then(OsStr::to_str).unwrap_or_default();
                if !file.is_absolute()
                    || file
                        .components()
                        .any(|c| c == std::path::Component::ParentDir)
                    || file.extension() != Some(OsStr::new("blink"))
                    || file.parent().and_then(Path::file_name) != Some(OsStr::new("blink-clippy"))
                    || pin.len() != 64
                    || !pin
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                {
                    return Err(
                        "use the exact absolute <base>/blink-clippy/<digest>.blink receipt path"
                            .into(),
                    );
                }
                intent = if flag == BASE {
                    Self::Delta(file)
                } else {
                    Self::Copy(file)
                };
                if raw == flag {
                    args.remove(i);
                }
            }
            args.remove(i);
        }
        if !matches!(intent, Self::Regular) {
            let head = settings::before_separator(args);
            let has = |name: &str| head.iter().any(|s| s == name);
            if !cfg!(target_os = "linux")
                || !has("--no-deps")
                || !(has("--frozen") || has("--offline") && has("--locked"))
                || settings::option(args, "--target").is_some()
                || settings::option(args, "--manifest-path").is_some()
            {
                return Err("record or restore a lint only at a Linux workspace root with --no-deps --locked --offline and no --target or --manifest-path".into());
            }
        }
        Ok(intent)
    }

    pub fn validate(
        &self,
        s: &settings::Settings,
        cwd: &Path,
        root: &Path,
        dir: &Path,
        print: bool,
    ) -> Result<(), String> {
        if matches!(self, Self::Regular) {
            return Ok(());
        }
        if print || root != cwd || !root.join("Cargo.lock").is_file() {
            return Err("use --plan from the locked workspace root for a snapshot".into());
        }
        // Keep *all* target writes out of the input inventory. This also
        // rejects symlink ancestors, nested bind aliases and cross targets.
        prime::check(s, root, dir)?;
        if let Self::Copy(file) | Self::Delta(file) = self {
            let origin = file.parent().ok_or("missing receipt parent")?;
            prime::check(s, origin, dir)?;
            if origin.starts_with(root) || root.starts_with(origin) {
                return Err("keep the lint donor separate from the source tree".into());
            }
        }
        if dir.try_exists().map_err(|e| e.to_string())? {
            return Err("recording and priming from lint need a new selection. Omit the snapshot option to reuse an existing private target".into());
        }
        Ok(())
    }

    pub fn plan(&self, workers: usize) -> Value {
        let mut value = match self {
            Self::Regular => return Value::Null,
            Self::Record => {
                json!({"action":"record", "new_selection":true,"requires_success":true})
            }
            Self::Copy(f) => json!({"action":"restore","receipt":f,"new_selection":true}),
            Self::Delta(f) => json!({"action":"delta","receipt":f,"new_selection":true}),
        };
        value["checked_at_runtime"] = json!(true);
        value["scan_workers"] = json!(workers);
        let mut requires = vec![
            "trusted-quiet-inputs",
            "git-root-no-extra-files",
            "default-features",
            "no-wrappers",
            "no-cargo-config-except-external-jobs",
            "locked-offline-metadata",
            "same-absolute-target-and-checkout",
        ];
        if matches!(self, Self::Delta(_)) {
            requires.extend([
                "same-git-commit",
                "1-32-unstaged-edits-to-existing-rs-files-under-src-or-tests",
                "no-other-changes",
                "edits-newer-than-all-verified-outputs",
                "trusted-deterministic-inputs",
                "complete-cargo-input-tracking",
            ]);
        }
        value["requires"] = json!(requires);
        value
    }

    pub fn enter(
        &self,
        cargo: &OsStr,
        dir: &Path,
        args: &[OsString],
        workers: usize,
    ) -> Result<Visit, String> {
        match self {
            Self::Regular => Ok(Visit::Ordinary),
            Self::Record => {
                let digest = call("start", OsStr::new(""), cargo, dir, args, workers)?;
                if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("invalid lint input digest".into());
                }
                Ok(Visit::Capture(digest))
            }
            Self::Copy(file) | Self::Delta(file) => {
                let mode = if matches!(self, Self::Delta(_)) {
                    "delta"
                } else {
                    "restore"
                };
                match call(mode, file.as_os_str(), cargo, dir, args, workers)?.as_str() {
                    "hit" => Ok(Visit::Restored),
                    "miss" => Ok(Visit::Ordinary),
                    _ => Err("unexpected lint restoration status".into()),
                }
            }
        }
    }
}

pub(super) fn finish(
    digest: &str,
    cargo: &OsStr,
    dir: &Path,
    args: &[OsString],
    workers: usize,
) -> Result<(), String> {
    if call("finish", OsStr::new(digest), cargo, dir, args, workers)? != "saved" {
        return Err("missing lint receipt".into());
    }
    Ok(())
}

fn call(
    mode: &str,
    value: &OsStr,
    cargo: &OsStr,
    dir: &Path,
    args: &[OsString],
    workers: usize,
) -> Result<String, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new("python3")
        .args(["-I", "-B", "-c", include_str!("snapshot.py")])
        .arg(workers.to_string())
        .arg(mode)
        .arg(value)
        .arg(me)
        .arg(cargo)
        .arg(dir)
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("could not start the lint snapshot helper ({e})"))?;
    if !out.status.success() {
        return Err(
            "lint snapshot could not be verified. Use a new empty base without snapshot options"
                .into(),
        );
    }
    Ok(String::from_utf8(out.stdout)
        .map_err(|_| "invalid snapshot output")?
        .trim()
        .to_owned())
}

#[cfg(test)]
mod tests {
    use super::worker_limit;

    #[test]
    fn scanner_caps_include_the_calling_thread() {
        for (grant, cpus, expected) in [
            (None, 24, 1),
            (Some(1), 24, 1),
            (Some(3), 24, 3),
            (Some(4), 24, 4),
            (Some(12), 24, 4),
            (Some(8), 2, 2),
            (Some(8), 1, 1),
        ] {
            assert_eq!(worker_limit(grant, cpus), expected);
        }
    }
}
