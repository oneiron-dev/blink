"""Linux only. Copy a quiet, trusted check target into a NEW private selection.

Run only when explicitly requested. The supplied source is never a Cargo
target here. Publish only after Cargo cleans workspace and other local packages.
"""
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
from queue import Empty, SimpleQueue
import re
import shutil
import stat
import subprocess
import sys
import tempfile

# Linux FICLONE: share the extents of a whole file on Btrfs and XFS.
FICLONE = 0x40049409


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


def facts(s):
    return (s.st_mode, s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)


def tree(root):
    """Describe a tree through O_DIRECTORY | O_NOFOLLOW descriptors.

    Returns the folders and files by relative name, each with its lstat result,
    and the file identities. Each descriptor is closed before going deeper.
    """
    folders, files, ids = {}, {}, set()
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW

    def visit(path, rel, info):
        require(stat.S_ISDIR(info.st_mode), "expected a real directory")
        fd = os.open(path, flags)
        try:
            require(facts(os.fstat(fd)) == facts(info), "directory changed during the scan")
            folders[rel] = info
            with os.scandir(fd) as it:
                entries = [entry.name for entry in it]
            below = []
            for name in entries:
                item = os.lstat(name, dir_fd=fd)
                if stat.S_ISDIR(item.st_mode):
                    below.append((name, item))
                    continue
                require(stat.S_ISREG(item.st_mode),
                        "the check target must contain only ordinary files and directories")
                files[rel + name] = item
                ids.add((item.st_dev, item.st_ino))
        finally:
            os.close(fd)
        for name, item in below:
            visit(os.path.join(path, name), rel + name + "/", item)
    visit(str(root), "", os.lstat(root))
    return folders, files, ids


def unchanged(before, after):
    """Compare two scans of the source, including every directory and ctime."""
    return all(a.keys() == b.keys() and all(facts(s) == facts(b[name]) for name, s in a.items())
               for a, b in zip(before[:2], after[:2]))


def same_copy(source, clone):
    """Compare names, sizes, times and modes. The inodes must be new ones."""
    (folders, files, ids), (copied_folders, copied, private) = source, clone
    return (folders.keys() == copied_folders.keys() and files.keys() == copied.keys()
            and all((s.st_size, s.st_mtime_ns, s.st_mode) ==
                    (copied[name].st_size, copied[name].st_mtime_ns, copied[name].st_mode)
                    for name, s in files.items())
            and private.isdisjoint(ids))


def copy_file(src, dst, s):
    """Copy one scanned regular source file into a new private file."""
    import fcntl
    fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        require(facts(os.fstat(fd)) == facts(s), "check target changed during copy")
        out = os.open(dst, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        try:
            try:
                fcntl.ioctl(out, FICLONE, fd)
            except OSError:
                done = 0
                try:
                    while done < s.st_size:
                        n = os.copy_file_range(fd, out, s.st_size - done, done, done)
                        if not n:
                            break
                        done += n
                except OSError:
                    while done < s.st_size:
                        part = os.pread(fd, min(1 << 20, s.st_size - done), done)
                        if not part:
                            break
                        written = 0
                        while written < len(part):
                            n = os.pwrite(out, part[written:], done + written)
                            if n <= 0:
                                raise OSError("zero-byte write")
                            written += n
                        done += written
                require(done == s.st_size, "check target changed during copy")
            os.fchmod(out, stat.S_IMODE(s.st_mode))
            os.utime(out, ns=(s.st_atime_ns, s.st_mtime_ns))
        finally:
            os.close(out)
    finally:
        os.close(fd)


def replicate(source, clone, folders, files, workers):
    """Like cp --reflink=auto -a of a scanned tree, on several threads.

    The result is verified afterwards exactly as a cp copy would be.
    """
    for rel in folders:
        path = os.path.join(clone, rel) if rel else clone
        os.mkdir(path, 0o700)
        os.chmod(path, 0o700)
    first, links, jobs = {}, [], []
    for rel, s in files.items():
        key = (s.st_dev, s.st_ino)
        if s.st_nlink > 1 and key in first:
            # cp -a keeps hard links within the copied tree.
            links.append((first[key], rel))
            continue
        first[key] = rel
        jobs.append((rel, s))
    pending = SimpleQueue()
    for job in sorted(jobs, key=lambda j: -j[1].st_size):
        pending.put(job)
    failures = []

    def drain():
        while not failures:
            try:
                rel, s = pending.get_nowait()
            except Empty:
                return
            try:
                copy_file(os.path.join(source, rel), os.path.join(clone, rel), s)
            except Exception as error:
                failures.append(error)

    # The caller copies too, so the total stays within the worker grant.
    n = min(workers - 1, len(jobs))
    with ThreadPoolExecutor(max_workers=max(n, 1)) as pool:
        tasks = [pool.submit(drain) for _ in range(n)]
        drain()
        for task in tasks:
            task.result()
    if failures:
        raise failures[0]
    for origin, rel in links:
        os.link(os.path.join(clone, origin), os.path.join(clone, rel), follow_symlinks=False)
    # Modes and times last, deepest first, so read-only directories copy too.
    for rel, s in reversed(folders.items()):
        path = os.path.join(clone, rel) if rel else clone
        os.chmod(path, stat.S_IMODE(s.st_mode))
        os.utime(path, ns=(s.st_atime_ns, s.st_mtime_ns))


def duplicate(source, clone, folders, files, workers):
    if workers > 1 and len(files) >= 16:
        replicate(str(source), str(clone), folders, files, workers)
    else:
        subprocess.run(["cp", "--reflink=auto", "-a", "--", source, clone],
                       check=True, timeout=1200)


def is_rmeta(rel):
    return rel.endswith(".rmeta") and Path(rel.rsplit("/", 1)[-1]).suffix == ".rmeta"


def closed_workspace(listing):
    """Whether a --no-deps listing already names every local package in Cargo.lock.

    Cargo does not read the lockfile for --no-deps, so nothing here relies on
    Cargo having checked it. Any doubt is False, and the caller then asks Cargo
    for the complete graph. Version requirements are not compared: a later
    Cargo command with --locked has to accept the same lockfile.
    """
    try:
        import tomllib
        root = Path(listing["workspace_root"])
        lock = root / "Cargo.lock"
        if not (listing["version"] == 1 and root.is_absolute()
                and lock.resolve(strict=True) == lock and lock.is_file()):
            return False
        with lock.open("rb") as f:
            locked = tomllib.load(f)
        packages, members = listing["packages"], set(listing["workspace_members"])
        ids = {p["id"] for p in packages}
        if not (locked["version"] in (3, 4) and "root" not in locked
                and not os.environ.get("CARGO_RESOLVER_LOCKFILE_PATH")
                and members and ids == members
                and len(packages) == len(ids) and all(p["source"] is None for p in packages)):
            return False
        # A local package outside the workspace, an active [patch] or [replace]
        # with a path, an explicit path+ source, and equal local names all differ here.
        all_rows = locked["package"]
        if any("source" in p and not (isinstance(p["source"], str)
                                      and p["source"].startswith(("registry+", "sparse+", "git+")))
               for p in all_rows):
            return False
        rows = [p for p in all_rows if "source" not in p]
        needs = {(p["name"], p["version"]): {d.split(" ", 1)[0] for d in p.get("dependencies", ())}
                 for p in rows}
        declared = {(p["name"], p["version"]): {d["name"] for d in p["dependencies"]} for p in packages}
        if not (len(needs) == len(rows) and len(declared) == len(packages) and needs == declared):
            return False
        homes = {Path(p["manifest_path"]).parent.resolve(strict=True) for p in packages}
        return all(Path(d["path"]).resolve(strict=True) in homes
                   for p in packages for d in p["dependencies"] if d.get("path") is not None)
    except (ImportError, OSError, RuntimeError, ValueError, KeyError, TypeError, AttributeError):
        return False


def overridden():
    """Whether Cargo configuration may replace packages without a lockfile entry.

    Blink refuses such a configuration before it starts this helper. A plain
    text search is enough, because a false alarm only costs the full query.
    """
    here = Path.cwd()
    home = Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")
    for folder in (home, *(p / ".cargo" for p in (here, *here.parents))):
        for name in ("config", "config.toml"):
            try:
                raw = (folder / name).read_bytes()
            except (FileNotFoundError, NotADirectoryError):
                continue
            except OSError:
                return True
            # A quoted key may spell either word with escapes.
            if b"paths" in raw or b"include" in raw or b"lockfile-path" in raw or b"\\" in raw:
                return True
    return bool(os.environ.get("CARGO_RESOLVER_LOCKFILE_PATH"))


def local_packages(cargo, probe, env, manifest_args):
    """Return member names and extra local selectors, including patches and optional edges."""
    import tomllib
    # Cargo and configured wrappers may write compiler facts or logs under
    # CARGO_TARGET_DIR. Point this query at a separate staging directory so it
    # never touches the clone being copied and verified.
    env = dict(env, CARGO_CACHE_RUSTC_INFO="0")

    def query(*args):
        return subprocess.run([cargo, *args], env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, check=True, timeout=120).stdout

    # Without a local package outside the workspace there are no extras, and a
    # listing of the manifests is enough. Cargo clean checks the lockfile with
    # --locked before anything is published.
    try:
        listing = json.loads(query("metadata", "--format-version=1", "--no-deps", "--offline",
                                   "--locked", *manifest_args))
    except (subprocess.CalledProcessError, ValueError):
        # The full query below decides, and reports any failure.
        listing = None
    if listing is not None and closed_workspace(listing) and not overridden():
        require(listing["target_directory"] == listing["build_directory"] == str(probe),
                "Cargo must resolve the dependency graph in the private copy")
        return {p["name"] for p in listing["packages"]}, []

    # Avoid requiring downloads for unrelated platforms. Unselected local
    # packages are still in the lockfile, even if absent from this host graph.
    version = query("--version", "--verbose")
    hosts = re.findall(rb"^host: ([a-zA-Z0-9._-]+)$", version, re.MULTILINE)
    require(len(hosts) == 1, "cannot identify the Cargo host for offline metadata")
    metadata = json.loads(query("metadata", "--format-version=1", "--offline", "--locked",
                                "--filter-platform", hosts[0].decode(), *manifest_args))
    require(metadata["version"] == 1 and isinstance(metadata["resolve"], dict)
            and metadata["target_directory"] == metadata["build_directory"] == str(probe),
            "Cargo must resolve the dependency graph in the private copy")
    workspace = Path(metadata["workspace_root"])
    lock = workspace / "Cargo.lock"
    require(workspace.is_absolute() and lock.resolve(strict=True) == lock and lock.is_file(),
            "expected a regular workspace Cargo.lock")
    with lock.open("rb") as f:
        locked = tomllib.load(f)
    require(locked["version"] in (3, 4), "expected a version 3 or 4 Cargo.lock")
    rows = list(locked.get("package", ()))
    if "root" in locked:
        require(isinstance(locked["root"], dict), "expected a table for Cargo.lock root")
        rows.append(locked["root"])
    local = {
        (p["name"], p["version"])
        for p in rows
        if "source" not in p
        or not (isinstance(p["source"], str)
                and p["source"].startswith(("registry+", "sparse+", "git+")))
    }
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
        parts = path.split("/")
        if len(parts) < 2 or parts[0] != profile or parts[1] not in kinds:
            continue
        require(len(parts) >= 4, "unexpected Cargo package directory")
        # These are package names, not crate or target names. Split only at
        # the last dash so that e.g. foo, foo-bar and foo_bar stay distinct.
        name, _, unit = parts[2].rpartition("-")
        require(name and re.fullmatch("[0-9a-f]+", unit), "unexpected Cargo package directory")
        names.add(name)
    return names


def clean_copy(cargo, env, names, options):
    """Let one Cargo process clean the workspace and the other local packages."""
    selectors = [arg for name in names for arg in ("--package", name)]
    subprocess.run([cargo, "clean", "--offline", "--locked", "--workspace", *selectors, *options],
                   env=env, stdout=sys.stderr, check=True, timeout=300)


def work(cargo, source, out, *manifest, workers=1):
    require(type(workers) is int and 1 <= workers <= 4, "unexpected worker count")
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
    initial = tree(source)
    folders, files, original = initial
    deps = profile + "/deps/"
    require((source / profile / ".fingerprint").is_dir() and (source / profile / "deps").is_dir()
            and any(name.startswith(deps) and "/" not in name[len(deps):] and is_rmeta(name)
                    and name.removesuffix(".rmeta") + ".rlib" not in files for name in files),
            f"expected a completed {profile} check with metadata-only artifacts")
    base.mkdir(mode=0o700, parents=True, exist_ok=True)
    require(base.resolve() == base, "unexpected destination alias")
    needed = sum(s.st_size for s in files.values())
    require(shutil.disk_usage(base).free > needed + (1 << 30),
            "leave room for a full private copy and at least 1 GiB for new work")
    with tempfile.TemporaryDirectory(prefix=".check-", dir=base) as tmp:
        clone = Path(tmp) / "copy"
        probe = Path(tmp) / "meta"
        options = ["--target-dir", str(clone)]
        if fast:
            options.extend(["--config", 'profile.blink.inherits="dev"', "--profile", "blink"])
        manifest_args = ["--manifest-path", manifest[0]] if manifest else []
        options.extend(manifest_args)
        env = dict(os.environ, CARGO_TARGET_DIR=str(clone), CARGO_BUILD_TARGET_DIR=str(clone),
                   CARGO_BUILD_BUILD_DIR=str(clone))
        meta_env = dict(os.environ, CARGO_TARGET_DIR=str(probe), CARGO_BUILD_TARGET_DIR=str(probe),
                        CARGO_BUILD_BUILD_DIR=str(probe))
        # With more than one worker a single side thread reads the package
        # graph during the copy, then repeats the source scan during cleanup.
        # The copy leaves that thread its share of the grant. Leaving the pool
        # waits for it, so nothing outlives the temporary directory. A single
        # worker runs the same steps one by one.
        with ThreadPoolExecutor(max_workers=1) as side:
            def start(task, *args):
                if workers > 1:
                    return side.submit(task, *args).result
                value = task(*args)
                return lambda: value

            graph = start(local_packages, cargo, probe, meta_env, manifest_args)
            duplicate(source, clone, folders, files, max(1, workers - 1))
            require(clone.resolve() == clone and clone.is_dir() and not clone.samefile(source)
                    and same_copy(initial, tree(clone)), "incomplete or linked copy")
            again = start(tree, source)
            members, extras = graph()
            require(members & package_dirs(files, profile, ".fingerprint"),
                    "expected at least one workspace fingerprint in the check target")
            clean_copy(cargo, env, extras, options)
            require(unchanged(initial, again()), "check target changed during copy")
        _, remains, private = tree(clone)
        # This last source scan starts only after Cargo has finished.
        require(clone.resolve() == clone and private.isdisjoint(original) and
                unchanged(initial, tree(source)), "clone cleanup or source integrity failed")
        require(members.union(extras).isdisjoint(package_dirs(remains, profile, ".fingerprint", "build")),
                "Cargo left a local package fingerprint or build product in the copy")
        require(any(name.startswith(profile + "/") and is_rmeta(name)
                    for name in remains), "Cargo left no reusable metadata")
        # A second job may have started real Clippy or finished another copy.
        # Refuse to replace anything it created, even an empty directory.
        ident = clone.stat()
        subprocess.run(["mv", "-T", "--no-clobber", "--", clone, out], check=True, timeout=60)
        require(not clone.exists() and os.path.samestat(ident, out.lstat()),
                "another job won the selection, retry without --prime-from-check")


def cli(argv):
    # This private count comes from Blink's limits. It is never part of the
    # Cargo arguments or of the environment passed to build scripts.
    require(argv and argv[0] in ("1", "2", "3", "4"), "unexpected worker count")
    work(*argv[1:], workers=int(argv[0]))


if __name__ == "__main__":
    try:
        cli(sys.argv[1:])
    except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        print(f"Blink could not prepare a private check copy ({error}). "
              "For a cold start choose a separate base and omit --prime-from-check.", file=sys.stderr)
        sys.exit(2)
