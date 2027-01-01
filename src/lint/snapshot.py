"""Operator experiment on trusted immutable Linux inputs in private, quiescent trees.

The caller passes a receipt by exact name through a trusted channel. Knowledge
of a digest is not an authorization. This does not sandbox build scripts.
"""
import hashlib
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

FORMAT = "blink-lint-linux-1"
KEY = re.compile(r"v2-[0-9a-f]{64}")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def note(message):
    print("Blink lint snapshot: " + message, file=sys.stderr, flush=True)


def encode(value):
    return json.dumps(value, ensure_ascii=True, separators=(",", ":"), sort_keys=True).encode()


def digest(value):
    return hashlib.sha256(value).hexdigest()


def feed(h, value):
    h.update(len(value).to_bytes(8, "little"))
    h.update(value)


def stamp(path):
    s = path.lstat()
    return read_checked(path, s), s


def check_dir(path):
    require(path.is_dir() and path.resolve(strict=True) == path, "expected a real directory")


def check_age(info, edited_at):
    eligible(edited_at is None or info.st_mtime_ns < edited_at,
             "edited Rust sources must be newer than every copied output")


def file_list(path, edited_at=None):
    def fail(e):
        raise e
    for root, dirs, names in os.walk(path, onerror=fail):
        if edited_at is not None:
            check_age(Path(root).lstat(), edited_at)
        for name in dirs:
            require(stat.S_ISDIR((Path(root)/name).lstat().st_mode), "linked directory")
        for name in names:
            yield Path(root)/name


def facts(s):
    return (s.st_mode, s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns, s.st_ctime_ns)


def read_checked(path, s, parent=None):
    """Retain both lstat checks and verify the open descriptor before and after."""
    require(stat.S_ISREG(s.st_mode), "non-regular file")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    try:
        expected = facts(s)
        require(facts(os.fstat(fd)) == expected, "different input on open")
        if s.st_size <= 1024 * 1024:
            first = os.read(fd, s.st_size + 1)
            require(len(first) == s.st_size, "short read")
            raw = hashlib.sha256(first).digest()
        else:
            with os.fdopen(fd, "rb", closefd=False) as f:
                h = hashlib.sha256()
                total = 0
                for part in iter(lambda: f.read(1024 * 1024), b""):
                    h.update(part)
                    total += len(part)
                require(total == s.st_size, "short read")
                raw = h.digest()
        require(facts(os.fstat(fd)) == expected == facts(os.lstat(path, dir_fd=parent)), "file changed")
    finally:
        os.close(fd)
    return raw


def catalog(root, edited_at=None):
    """Visit in the same order as sorted(Path) on Linux, including odd names."""
    check_dir(root)
    dirs, records = {}, []

    def visit(folder, parent):
        s = os.lstat(folder)
        require(stat.S_ISDIR(s.st_mode), "non-directory or linked directory")
        check_age(s, edited_at)
        dirs[folder] = facts(s)
        with os.scandir(folder) as it:
            entries = sorted(it, key=lambda e: e.name)
        for entry in entries:
            relative = parent + entry.name
            info = os.lstat(entry.path)
            if stat.S_ISDIR(info.st_mode):
                visit(entry.path, relative + "/")
            else:
                require(stat.S_ISREG(info.st_mode), "linked or special file")
                check_age(info, edited_at)
                records.append((entry.path, os.fsencode(relative), info))
    visit(str(root), "")
    return dirs, records


def verify_dirs(root, dirs):
    # Extra consistency check, never a cross-visit directory cache.
    for path, saved in dirs.items():
        require(facts(os.lstat(path)) == saved, "directory changed")
    check_dir(root)


def inventory(root, profile, edited_at=None, workers=1):
    """Hash every byte. The serial receipt and inode checks stay unchanged."""
    require(type(workers) is int and 1 <= workers <= 4, "unexpected worker count")
    dirs, records = catalog(root, edited_at)
    h = hashlib.sha256()
    ids = set()
    size = 0

    def record(item, raw):
        nonlocal size
        path, rel, s = item
        require(facts(os.lstat(path)) == facts(s), "change during aggregate")
        ids.add((s.st_dev, s.st_ino))
        feed(h, rel)
        feed(h, encode([s.st_mode, s.st_size, s.st_mtime_ns]))
        feed(h, raw)
        size += s.st_size

    threshold = 256 * 1024
    large = sorted((r for r in records if r[2].st_size >= threshold),
                   key=lambda r: -r[2].st_size) if workers > 1 else []
    if large:
        # Dispatch the largest outputs first. The caller processes small files
        # and then helps drain the same queue within the total worker grant.
        pending = SimpleQueue()
        for path, _, info in large:
            pending.put((path, info))

        def drain():
            found = {}
            while True:
                try:
                    path, info = pending.get_nowait()
                except Empty:
                    return found
                found[path] = read_checked(path, info)

        n = min(workers - 1, len(large))
        with ThreadPoolExecutor(max_workers=n) as pool:
            tasks = [pool.submit(drain) for _ in range(n)]
            content = {path: read_checked(path, s) for path, _, s in records if s.st_size < threshold}
            content.update(drain())
            for task in tasks:
                content.update(task.result())
        for item in records:
            record(item, content.pop(item[0]))
    else:
        for item in records:
            record(item, read_checked(item[0], item[2]))
    require(len(records) and size and (root/profile/"deps").is_dir()
            and (root/profile/".fingerprint").is_dir(), "not a native dev target")
    verify_dirs(root, dirs)
    return dict(files=len(records), bytes=size, digest=h.hexdigest()), ids


def run(*argv):
    with tempfile.TemporaryDirectory(prefix="blink-probe-") as folder:
        env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", CARGO_TARGET_DIR=folder,
                   CARGO_BUILD_TARGET_DIR=folder, CARGO_BUILD_BUILD_DIR=folder)
        try:
            return subprocess.run(argv, check=True, stdin=subprocess.DEVNULL, capture_output=True,
                                  env=env, timeout=120).stdout
        except (FileNotFoundError, subprocess.SubprocessError) as e:
            raise Unsupported("cannot confirm the complete offline workspace and tools") from e


class Unsupported(Exception):
    pass


def eligible(ok, message):
    if not ok:
        raise Unsupported(message)


def checkout(root, edits=None):
    # No ignored or untracked files and no linked trees. Never read untracked
    # files, .git contents or a configuration outside the declared scope.
    top = run("git", "rev-parse", "--show-toplevel").removesuffix(b"\n")
    eligible(top == os.fsencode(root), "invoke from the Git repository root")
    eligible(not run("git", "ls-files", "--others", "-z"), "untracked or ignored input")
    changed = set()
    if edits is not None:
        # Git supplies hints only. Every live file is still opened and hashed.
        changed = set(run("git", "diff", "--no-ext-diff", "--no-textconv",
                          "--name-only", "-z", "--").split(b"\0")) - {b""}
        eligible(0 < len(changed) <= 32, "delta requires 1 to 32 unstaged Rust source edits")
    entries = run("git", "ls-files", "--stage", "-z").split(b"\0")
    h = hashlib.sha256()
    feed(h, run("git", "rev-parse", "--verify", "HEAD"))
    # Hold only the ancestors of the current file. Resolve each path relative
    # to the verified directory descriptor and never follow parent aliases.
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    check_dir(root)
    base = os.fsencode(root)
    dirs = {base: facts(os.lstat(root))}
    stack = [(None, base, os.open(base, flags))]
    try:
        require(facts(os.fstat(stack[0][2])) == dirs[base], "changed root")
        for row in entries:
            if not row:
                continue
            head, name = row.split(b"\t", 1)
            mode, oid, stage = head.split()
            eligible(mode in (b"100644", b"100755") and stage == b"0",
                     "linked, nested or unmerged source")
            parts = name.split(b"/")
            eligible(not any(c in (b"", b".", b"..") for c in parts), "missing or aliased tracked file")
            n = 1
            while n < len(stack) and n < len(parts) and stack[n][0] == parts[n-1]:
                n += 1
            while len(stack) > n:
                os.close(stack.pop()[2])
            try:
                for component in parts[n-1:-1]:
                    _, parent, parent_fd = stack[-1]
                    address = parent + b"/" + component
                    info = os.lstat(component, dir_fd=parent_fd)
                    eligible(stat.S_ISDIR(info.st_mode), "missing or aliased tracked file")
                    fd = os.open(component, flags, dir_fd=parent_fd)
                    stack.append((component, address, fd))
                    saved = dirs.setdefault(address, facts(info))
                    require(facts(os.fstat(fd)) == saved == facts(info), "changed ancestor")
                parent_fd = stack[-1][2]
                s = os.lstat(parts[-1], dir_fd=parent_fd)
            except (FileNotFoundError, NotADirectoryError) as exc:
                raise Unsupported("missing or aliased tracked file") from exc
            eligible(stat.S_ISREG(s.st_mode), "missing or aliased tracked file")
            raw = read_checked(parts[-1], s, parent_fd)
            size = s.st_size
            if name in changed:
                path = root/os.fsdecode(name)
                eligible(path.suffix == ".rs" and path.name != "build.rs", "non-source edit")
                blob = run("git", "--no-replace-objects", "cat-file", "blob", oid.decode("ascii"))
                original = hashlib.sha256(blob).digest()
                eligible(raw != original, "expected an unstaged content edit")
                # The receipt authenticates the reconstructed baseline, including
                # HEAD, the exact index row, the live mode and the original bytes.
                # Retain the substituted live inputs for the second pass.
                edits[path] = (s.st_mtime_ns, s.st_ctime_ns, s.st_dev, s.st_ino, size, raw)
                size, raw = len(blob), original
                changed.remove(name)
            feed(h, row)
            feed(h, encode([s.st_mode, size]))
            feed(h, raw)
        eligible(not changed, "edit outside the tracked source tree")
        verify_dirs(root, dirs)
        return h.hexdigest()
    finally:
        while stack:
            os.close(stack.pop()[2])


def identity(tool, cargo, target, args, edits=None):
    root = Path.cwd()
    check_dir(root)
    require(args[:3] == ["clippy", "--target-dir", str(target)], "unexpected invocation")
    eligible((root/"Cargo.lock").is_file() and (root/"Cargo.toml").is_file(),
             "requires a committed workspace lockfile")
    # Operators guarantee that registry entries, the compiler installation and
    # external system tools do not change underneath a job.
    eligible(not any(os.environ.get(k) for k in (
        "RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", "RUSTC", "RUSTDOC",
        "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
        "CARGO_BUILD_RUSTC", "CARGO_BUILD_RUSTDOC", "CARGO_BUILD_TARGET",
        "CLIPPY_CONF_DIR", "GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")),
        "custom wrapper, compiler or external configuration")
    home = Path(os.environ.get("CARGO_HOME") or Path.home()/".cargo")
    locations = [home, *(p/".cargo" for p in root.parents)]
    configs = []
    for folder in locations:
        for name in ("config", "config.toml"):
            f = folder/name
            if f.exists():
                eligible(f.resolve() == f and f.is_file() and sys.version_info >= (3, 11),
                         "external configuration requires review")
                import tomllib
                raw = f.read_bytes()
                table = tomllib.loads(raw.decode())
                eligible(set(table) == {"build"} and set(table["build"]) == {"jobs"},
                         "only jobs-only external configuration is supported")
                configs.append([str(f), digest(raw)])
    eligible(not any((p/name).exists() for p in root.parents for name in (".clippy.toml", "clippy.toml")),
             "external Clippy config")
    eligible(not any((root/".cargo"/name).exists() for name in ("config", "config.toml")),
             "local Cargo configuration requires operator review")
    tree = checkout(root, edits)
    # The metadata query neither builds nor targets a shared workspace. Only
    # dependency locations are examined. No paths appear in the receipt.
    version = run("rustc", "-vV")
    host = next(s[6:].decode() for s in version.splitlines() if s.startswith(b"host: "))
    query = args[:args.index("--")] if "--" in args else args
    eligible(not any(x in ("--no-default-features", "--all-features") or
                     x.startswith(("--features", "-F")) for x in query),
             "custom feature selections require operator review")
    data = json.loads(run(cargo, "metadata", "--format-version=1", "--filter-platform", host,
                          "--locked", "--offline"))
    eligible(Path(data["workspace_root"]) == root, "unexpected workspace")
    packages, scripts = set(), set()
    for p in data["packages"]:
        if p.get("source") is not None:
            continue
        paths = [p["manifest_path"], *[v["path"] for v in p["dependencies"] if v.get("path")],
                 *[t["src_path"] for t in p["targets"]]]
        eligible(all(Path(v).resolve().is_relative_to(root) for v in paths), "external source tree")
        if edits is not None:
            packages.add(Path(p["manifest_path"]).parent)
            scripts.update(Path(t["src_path"]).resolve() for t in p["targets"]
                           if "custom-build" in t["kind"])
    for path in edits or ():
        owner = next((d for d in path.parents if (d/"Cargo.toml").is_file()), None)
        eligible(owner in packages and path.relative_to(owner).parts[0] in ("src", "tests")
                 and path not in scripts, "edit outside ordinary package sources and tests")
    versions = [digest(run(cargo, "--version", "--verbose")), digest(version),
                digest(run(cargo, "clippy", "--version"))]
    # Only the two values Blink overrides in the child are excluded.
    env = {k: v for k, v in os.environ.items()
           if k not in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")}
    return digest(encode([FORMAT, str(root), tool, stamp(Path(tool))[0].hex(), cargo,
                          args[3:], str(target), tree, versions, configs, digest(encode(env))]))


def write_record(out, source, profile, workers=1):
    info, _ = inventory(out, profile, workers=workers)
    raw = encode({"format": FORMAT, "selection": out.name, "inputs": source, "target": info}) + b"\n"
    f = out.parent/(digest(raw)+".blink")
    with tempfile.TemporaryDirectory(dir=out.parent, prefix=".record-") as temp:
        partial = Path(temp)/"record"
        partial.write_bytes(raw)
        partial.chmod(0o400)
        os.link(partial, f)
    note("private receipt " + str(f))
    return "saved"


def read_record(path):
    require(path.is_absolute() and path.resolve(strict=True) == path and path.parent.name == "blink-clippy"
            and re.fullmatch(r"[0-9a-f]{64}\.blink", path.name), "invalid receipt path")
    s = path.lstat()
    require(stat.S_ISREG(s.st_mode) and 0 < s.st_size <= 4096, "invalid receipt size or type")
    raw = path.read_bytes()
    require(digest(raw) == path.stem, "receipt pin mismatch")
    r = json.loads(raw)
    require(r["format"] == FORMAT and KEY.fullmatch(r["selection"]) and
            re.fullmatch("[0-9a-f]{64}", r["inputs"]) and
            re.fullmatch("[0-9a-f]{64}", r["target"]["digest"]) and
            r["target"]["files"] > 0 and r["target"]["bytes"] > 0, "unexpected receipt content")
    return r


def restore(pin, tool, cargo, target, args, profile, delta=False, workers=1):
    eligible(os.path.lexists(pin), "no receipt at the requested location")
    r = read_record(pin)
    eligible(r["selection"] == target.name, "different package set or policy")
    edits = {} if delta else None
    eligible(r["inputs"] == identity(tool, cargo, target, args, edits), "inputs changed")
    edited_at = min(v[0] for v in edits.values()) if delta else None
    origin = pin.parent/r["selection"]
    eligible(os.path.lexists(origin), "the donor is no longer present")
    check_dir(origin)
    if not delta:
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    # On a delta miss, leave even a previously absent parent untouched.
    staging = next(p for p in target.parents if os.path.lexists(p))
    check_dir(staging)
    require(shutil.disk_usage(staging).free > r["target"]["bytes"] + (1 << 30),
            "requires room for the entire copy and 1 GiB free")
    original = set()
    size = 0
    for p in file_list(origin, edited_at):
        info = p.lstat()
        require(stat.S_ISREG(info.st_mode), "unsupported donor file")
        check_age(info, edited_at)
        size += info.st_size
        original.add((info.st_dev, info.st_ino))
    eligible(size == r["target"]["bytes"], "donor changed")
    with tempfile.TemporaryDirectory(dir=staging, prefix=".restore-") as temp:
        clone = Path(temp)/"copy"
        subprocess.run(["cp", "--reflink=auto", "-a", "--", origin, clone], check=True, timeout=1200)
        stamp_copy, private = inventory(clone, profile, edited_at, workers)
        eligible(stamp_copy == r["target"], "copy content changed")
        require(private.isdisjoint(original), "linked files in copy")
        after = {} if delta else None
        eligible(r["inputs"] == identity(tool, cargo, target, args, after) and edits == after,
                 "inputs changed during copy")
        require(not os.path.lexists(target) and read_record(pin) == r, "destination or pin changed")
        if delta:
            target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            check_dir(target.parent)
        s = clone.stat()
        subprocess.run(["mv", "-T", "--no-clobber", "--", clone, target], check=True, timeout=60)
        require(not clone.exists() and os.path.samestat(s, target.lstat()), "selection already claimed")
    if delta:
        note(f"delta verified {len(edits)} edited Rust source file(s)")
    note("verified private copy, running Clippy")
    return "hit"


def main(mode, value, tool, cargo, out, *args, workers=1):
    target = Path(out)
    require(sys.platform == "linux" and target.is_absolute() and target.resolve() == target and
            target.parent.name == "blink-clippy" and KEY.fullmatch(target.name),
            "expected a new private Linux selection")
    require(mode == "finish" or not os.path.lexists(target), "expected empty selection")
    args = list(args)
    profile = "blink" if args[3:4] == ["--config"] else "debug"
    if mode in ("restore", "delta"):
        try:
            return restore(Path(value), tool, cargo, target, args, profile, mode == "delta", workers)
        except Unsupported as error:
            require(not os.path.lexists(target), "destination appeared on a miss")
            note(str(error) + ", running without a lint snapshot")
            return "miss"
    key = identity(tool, cargo, target, args)
    if mode == "start":
        return key
    require(mode == "finish" and key == value, "inputs changed during linting")
    return write_record(target, key, profile, workers)


def cli(argv):
    # This private count comes from Blink's limits. It is never part of the
    # Cargo arguments, input key, or environment passed to build scripts.
    require(argv and argv[0] in ("1", "2", "3", "4"), "unexpected worker count")
    return main(*argv[1:], workers=int(argv[0]))


if __name__ == "__main__":
    try:
        print(cli(sys.argv[1:]))
    except (ValueError, OSError, KeyError, Unsupported, RuntimeError, TypeError, subprocess.SubprocessError) as error:
        detail = str(error) if type(error) in (ValueError, Unsupported) else type(error).__name__
        note("stopped (" + detail + ")")
        sys.exit(2)
