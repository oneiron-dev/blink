"""Linux only. Copy a quiet, trusted check target into a NEW private selection.

Run only when explicitly requested. The supplied source is never a Cargo
target here. Publish only after Cargo cleans workspace and other local packages.
"""
from collections import Counter
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile


def require(test, detail):
    if not test:
        raise ValueError(detail)


MOUNT_ERROR = "cannot verify primer paths in /proc/self/mountinfo"
ESCAPES = {b"040": b" ", b"011": b"\t", b"012": b"\n", b"134": b"\\"}


def mount_path(raw):
    first, *escaped = raw.split(b"\\")
    data = bytearray(first)
    for part in escaped:
        require(part[:3] in ESCAPES, MOUNT_ERROR)
        data.extend(ESCAPES[part[:3]])
        data.extend(part[3:])
    path = Path(os.fsdecode(bytes(data)))
    require(path.is_absolute() and ".." not in path.parts, MOUNT_ERROR)
    return path


def separate_mounts(table, source, out):
    """Repeat the Rust guard in the copier's own mount namespace before writing."""
    require(all(p.is_absolute() and ".." not in p.parts for p in (source, out)), MOUNT_ERROR)
    read, write = [], []
    covered = [False, False]
    for line in table.split(b"\n"):
        if not line:
            continue
        fields = line.split(b" ", 5)
        require(len(fields) == 6 and fields[2].count(b":") == 1
                and all(part.isdigit() for part in fields[2].split(b":"))
                and b" - " in fields[5], MOUNT_ERROR)
        dev, root, point = fields[2], fields[3], mount_path(fields[4])
        for i, path, tree, regions in ((0, source, source, read), (1, out.parent, out, write)):
            if point == path or point in path.parents:
                covered[i] = True
                regions.append((dev, mount_path(root) / path.relative_to(point)))
            elif point == tree or tree in point.parents:
                regions.append((dev, mount_path(root)))
    require(all(covered), MOUNT_ERROR)
    for dev, a in read:
        for other, b in write:
            if dev == other:
                require(a != b and a not in b.parents and b not in a.parents,
                        "check and Clippy trees overlap through a mount, choose a separate --target-dir")


def tree(root):
    files = {}
    ids = set()
    for folder, dirs, names in os.walk(root, onerror=fail):
        for label in dirs + names:
            p = Path(folder) / label
            item = p.lstat()
            if stat.S_ISDIR(item.st_mode):
                continue
            require(stat.S_ISREG(item.st_mode), "the check target must contain only ordinary files and directories")
            files[p.relative_to(root)] = (item.st_size, item.st_mtime_ns, item.st_mode)
            ids.add((item.st_dev, item.st_ino))
    return files, ids


def fail(error):
    raise error


def local_packages(cargo, clone, env, manifest_args):
    """Return member names and extra local selectors, including patches and optional edges."""
    import tomllib

    def query(*args):
        return subprocess.run([cargo, *args], env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, check=True, timeout=120).stdout

    # Avoid requiring downloads for unrelated platforms. Unselected local
    # packages are still in the lockfile, even if absent from this host graph.
    version = query("--version", "--verbose")
    hosts = re.findall(rb"^host: ([a-zA-Z0-9._-]+)$", version, re.MULTILINE)
    require(len(hosts) == 1, "cannot identify the Cargo host for offline metadata")
    metadata = json.loads(query("metadata", "--format-version=1", "--offline", "--locked",
                                "--filter-platform", hosts[0].decode(), *manifest_args))
    require(metadata["version"] == 1 and isinstance(metadata["resolve"], dict)
            and metadata["target_directory"] == metadata["build_directory"] == str(clone),
            "Cargo must resolve the dependency graph in the private copy")
    workspace = Path(metadata["workspace_root"])
    lock = workspace / "Cargo.lock"
    require(workspace.is_absolute() and lock.resolve(strict=True) == lock and lock.is_file(),
            "expected a regular workspace Cargo.lock")
    with lock.open("rb") as f:
        locked = tomllib.load(f)
    require(locked["version"] in (3, 4), "expected a version 3 or 4 Cargo.lock")
    rows = locked["package"]
    local = {(p["name"], p["version"]) for p in rows if "source" not in p}
    packages = metadata["packages"]
    members = set(metadata["workspace_members"])
    paths = {p["id"]: (p["name"], p["version"]) for p in packages if p["source"] is None}
    require(members and members <= paths.keys() and set(paths.values()) <= local
            and len({p["id"] for p in packages}) == len(packages),
            "cannot reconcile local packages with the locked workspace")
    # Cargo clean may ignore a version qualifier and clean all identically
    # named packages. Never rely on that behavior or on parsing opaque IDs.
    extras = local - {paths[mid] for mid in members}
    counts = Counter(p["name"] for p in rows)
    seen = Counter(p["name"] for p in packages)
    require(all(re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", name) and
                counts[name] == 1 and seen[name] <= 1 for name, _ in extras),
            "cannot unambiguously clean a non-workspace path package")
    return {paths[mid][0] for mid in members}, sorted(name for name, _ in extras)


def package_dirs(files, profile, *kinds):
    """Read only the package directory name. Cargo owns cleanup and fingerprint contents."""
    names = set()
    for path in files:
        parts = path.parts
        if len(parts) < 2 or parts[0] != profile or parts[1] not in kinds:
            continue
        require(len(parts) >= 4, "unexpected Cargo package directory")
        # These are package names, not crate or target names. Split only at
        # the last dash so that e.g. foo, foo-bar and foo_bar stay distinct.
        name, _, unit = parts[2].rpartition("-")
        require(name and re.fullmatch("[0-9a-f]+", unit), "unexpected Cargo package directory")
        names.add(name)
    return names


def work(cargo, source, out, *manifest):
    require(sys.platform.startswith("linux"), "the check primer currently supports Linux")
    require(sys.version_info >= (3, 11), "the check primer needs Python 3.11 or later")
    source, out = Path(source), Path(out)
    base = out.parent
    fast = manifest[:1] == ("--blink-dev",)
    if fast:
        manifest = manifest[1:]
    profile = "blink" if fast else "debug"
    require(len(manifest) <= 1, "expected at most one manifest path")
    require(source.is_absolute() and source.resolve(strict=True) == source and source.is_dir()
            and source.parent != source and "blink-clippy" not in source.parts,
            "use the absolute path to a separate, trusted check target")
    require(out.is_absolute() and out.resolve() == out and base.name == "blink-clippy" and
            out.name.startswith("v2-") and len(out.name) == 67 and
            set(out.name[3:]) <= set("0123456789abcdef"), "invalid Clippy destination")
    require(source != base and source not in base.parents and base not in source.parents,
            "use a separate base outside the check target")
    separate_mounts(Path("/proc/self/mountinfo").read_bytes(), source, out)
    for directory in (base, *base.parents):
        if directory.exists():
            require(not directory.samefile(source), "check target is also a destination ancestor")
    require(not os.path.lexists(out), "the Clippy target appeared before priming")
    initial, original = tree(source)
    require((source / profile / ".fingerprint").is_dir() and (source / profile / "deps").is_dir()
            and any(p.parent == Path(profile, "deps") and p.suffix == ".rmeta" and
                    p.with_suffix(".rlib") not in initial for p in initial),
            f"expected a completed {profile} check with metadata-only artifacts")
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(base.resolve() == base, "unexpected destination alias")
    needed = sum(row[0] for row in initial.values())
    require(shutil.disk_usage(base).free > needed + (1 << 30),
            "leave room for a full private copy and at least 1 GiB for new work")
    with tempfile.TemporaryDirectory(prefix=".check-", dir=base) as tmp:
        clone = Path(tmp) / "copy"
        subprocess.run(["cp", "--reflink=auto", "-a", "--", source, clone],
                       check=True, timeout=1200)
        copied, private = tree(clone)
        require(clone.resolve() == clone and clone.is_dir() and not clone.samefile(source)
                and copied == initial and private.isdisjoint(original), "incomplete or linked copy")
        require(tree(source) == (initial, original), "check target changed during copy")
        clean = [cargo, "clean", "--offline", "--locked"]
        options = ["--target-dir", str(clone)]
        if fast:
            options.extend(["--config", 'profile.blink.inherits="dev"', "--profile", "blink"])
        manifest_args = ["--manifest-path", manifest[0]] if manifest else []
        options.extend(manifest_args)
        env = dict(os.environ, CARGO_TARGET_DIR=str(clone), CARGO_BUILD_TARGET_DIR=str(clone),
                   CARGO_BUILD_BUILD_DIR=str(clone))
        subprocess.run([*clean, "--workspace", *options], env=env, stdout=sys.stderr,
                       check=True, timeout=300)
        members, extras = local_packages(cargo, clone, env, manifest_args)
        require(members & package_dirs(initial, profile, ".fingerprint"),
                "expected at least one workspace fingerprint in the check target")
        if extras:
            selectors = [arg for name in extras for arg in ("--package", name)]
            subprocess.run([*clean, *selectors, *options], env=env, stdout=sys.stderr,
                           check=True, timeout=300)
        remains, private = tree(clone)
        require(clone.resolve() == clone and private.isdisjoint(original) and
                tree(source) == (initial, original), "clone cleanup or source integrity failed")
        require(members.union(extras).isdisjoint(package_dirs(remains, profile, ".fingerprint", "build")),
                "Cargo left a local package fingerprint or build product in the copy")
        require(any(p.parts[0] == profile and p.suffix == ".rmeta" for p in remains),
                "Cargo left no reusable metadata")
        # A second job may have started real Clippy or finished another copy.
        # Refuse to replace anything it created, even an empty directory.
        ident = clone.stat()
        subprocess.run(["mv", "-T", "--no-clobber", "--", clone, out], check=True, timeout=60)
        require(not clone.exists() and os.path.samestat(ident, out.lstat()),
                "another job won the selection, retry without --prime-from-check")


if __name__ == "__main__":
    try:
        work(*sys.argv[1:])
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"Blink could not prepare a private check copy ({error}). "
              "For a cold start choose a separate base and omit --prime-from-check.", file=sys.stderr)
        sys.exit(2)
