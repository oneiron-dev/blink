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
import threading

FORMAT = "blink-lint-linux-1"
KEY = re.compile(r"v2-[0-9a-f]{64}")
# Linux FICLONE: share the extents of a whole file on Btrfs and XFS.
FICLONE = 0x40049409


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
            h = hashlib.sha256()
            total = 0
            while part := os.read(fd, 1024 * 1024):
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
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW

    def visit(folder, parent, s):
        require(stat.S_ISDIR(s.st_mode), "non-directory or linked directory")
        check_age(s, edited_at)
        dirs[folder] = facts(s)
        fd = os.open(folder, flags)
        try:
            require(facts(os.fstat(fd)) == dirs[folder], "directory changed")
            with os.scandir(fd) as it:
                names = sorted(entry.name for entry in it)
            # One lstat per entry, never a cached d_type. The descriptor is
            # closed before going deeper.
            entries = [(name, os.lstat(name, dir_fd=fd)) for name in names]
        finally:
            os.close(fd)
        for name, info in entries:
            path, relative = os.path.join(folder, name), parent + name
            if stat.S_ISDIR(info.st_mode):
                visit(path, relative + "/", info)
            else:
                require(stat.S_ISREG(info.st_mode), "linked or special file")
                check_age(info, edited_at)
                records.append((path, os.fsencode(relative), info))
    visit(str(root), "", os.lstat(root))
    return dirs, records


def verify_dirs(root, dirs):
    # Extra consistency check, never a cross-visit directory cache.
    for path, saved in dirs.items():
        require(facts(os.lstat(path)) == saved, "directory changed")
    check_dir(root)


def inventory(root, profile, edited_at=None, workers=1, other=None):
    """Hash every byte. The serial receipt and inode checks stay unchanged.

    Another task may hold one more thread of the worker grant. Once it is done,
    one more helper starts here. Nothing in this function ever waits for it.
    """
    require(type(workers) is int and 1 <= workers <= 4, "unexpected worker count")
    lent = int(other is not None)
    require(workers + lent <= 4, "unexpected worker count")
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
        # Byte for byte encode([mode, size, mtime_ns]) for these integers.
        feed(h, f"[{s.st_mode},{s.st_size},{s.st_mtime_ns}]".encode())
        feed(h, raw)
        size += s.st_size

    if workers + lent > 1 and len(records) > 1:
        # Every output goes through one queue, the largest first, and the
        # caller drains it too within the total worker grant. The digest is
        # still fed serially in catalog order below.
        pending = SimpleQueue()
        for path, _, info in sorted(records, key=lambda r: -r[2].st_size):
            pending.put((path, info))

        def drain(other=None):
            found = {}
            while True:
                if other is not None and other.done():
                    # Only the caller gets here, so no helper waits on another.
                    tasks.append(pool.submit(drain))
                    other = None
                try:
                    path, info = pending.get_nowait()
                except Empty:
                    return found
                found[path] = read_checked(path, info)

        n = min(workers - 1, len(records) - 1)
        with ThreadPoolExecutor(max_workers=n + lent) as pool:
            tasks = [pool.submit(drain) for _ in range(n)]
            content = drain(other)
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


def native_inventory(tool, root, profile, edited_at=None, workers=1, need_ids=True):
    """Run the same inventory in Blink itself, or return None if it has no engine.

    The child uses this many threads and shares no interpreter lock with a
    second pass here. Every check and the digest are those of inventory().
    """
    require(type(workers) is int and 1 <= workers <= 4, "unexpected worker count")
    if (sys.getfilesystemencoding().lower() not in ("utf-8", "utf8")
            or sys.getfilesystemencodeerrors() != "surrogateescape"):
        # The native engine sorts names by UTF-8 surrogateescape; defer to Python
        # if this process uses a different filesystem codec or error handler.
        return None
    child = subprocess.run([tool, "__blink-internal-inventory", str(workers), str(root), profile,
                            "none" if edited_at is None else str(edited_at),
                            "ids" if need_ids else "no-ids"],
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=600)
    if child.returncode == 4:
        # Blink has no engine for this processor. Nothing was checked yet.
        return None
    eligible(child.returncode != 3, "edited Rust sources must be newer than every copied output")
    require(child.returncode == 0, "native target verification failed")
    found = json.loads(child.stdout)
    return ({k: found[k] for k in ("files", "bytes", "digest")},
            {tuple(pair) for pair in found["ids"]} if need_ids else set())


def verify_target(tool, root, profile, edited_at=None, workers=1, other=None, need_ids=True):
    """Take the inventory natively. A failed native check is never repeated here."""
    if os.access(tool, os.X_OK):
        found = native_inventory(tool, root, profile, edited_at, workers, need_ids)
        if found is not None:
            return found
    return inventory(root, profile, edited_at, workers, other)


def run(*argv, data=None):
    with tempfile.TemporaryDirectory(prefix="blink-probe-") as folder:
        # The folder is new each time, so a compiler cache would never be read.
        env = dict(os.environ, GIT_OPTIONAL_LOCKS="0", CARGO_TARGET_DIR=folder,
                   CARGO_BUILD_TARGET_DIR=folder, CARGO_BUILD_BUILD_DIR=folder,
                   CARGO_CACHE_RUSTC_INFO="0")
        try:
            if data is None:
                return subprocess.run(argv, check=True, stdin=subprocess.DEVNULL, capture_output=True,
                                      env=env, timeout=120).stdout
            return subprocess.run(argv, check=True, input=data, capture_output=True,
                                  env=env, timeout=120).stdout
        except (FileNotFoundError, subprocess.SubprocessError) as e:
            raise Unsupported("cannot confirm the complete offline workspace and tools") from e


class Unsupported(Exception):
    pass


def eligible(ok, message):
    if not ok:
        raise Unsupported(message)


def launch(pool, task, *args):
    """Return a callable for the result of one read-only probe.

    Without a pool the probe runs only when its result is first needed, in the
    order of a serial visit. With a pool it starts at once, and the caller
    takes back a probe that no thread has started yet. Every result is
    consumed in the serial order, so the first failure is the same one.
    """
    if pool is None:
        return lambda: task(*args)
    future = pool.submit(task, *args)

    def result():
        if future.cancel():
            return task(*args)
        return future.result()
    return result


def settle(get):
    """Finish a probe early and raise any failure later, at its serial place."""
    try:
        value = get()
    except Exception as error:
        def again(error=error):
            raise error
        return again
    return lambda: value


def git_probes(pool, delta):
    # Each probe runs in its own temporary Cargo directory with optional Git
    # locks disabled, exactly like the serial calls.
    probes = dict(top=launch(pool, run, "git", "rev-parse", "--show-toplevel"),
                  others=launch(pool, run, "git", "ls-files", "--others", "-z"))
    if delta:
        probes["diff"] = launch(pool, run, "git", "diff", "--no-ext-diff", "--no-textconv",
                                "--name-only", "-z", "--")
    probes["stage"] = launch(pool, run, "git", "ls-files", "--stage", "-z")
    probes["head"] = launch(pool, run, "git", "rev-parse", "--verify", "HEAD")
    return probes


def fetch_blobs(oids):
    """Read the original bytes of edited files with one batch Git call."""
    out = run("git", "--no-replace-objects", "cat-file", "--batch",
              data=b"".join(oid + b"\n" for oid in oids))
    found, at = {}, 0
    for oid in oids:
        end = out.find(b"\n", at)
        eligible(end >= 0, "cannot confirm the complete offline workspace and tools")
        head = out[at:end].split(b" ")
        if head == [oid, b"missing"]:
            found[oid] = None
            at = end + 1
            continue
        eligible(len(head) == 3 and head[0] == oid and head[1] == b"blob" and head[2].isdigit(),
                 "cannot confirm the complete offline workspace and tools")
        size, start = int(head[2]), end + 1
        blob = out[start:start + size]
        eligible(len(blob) == size and out[start + size:start + size + 1] == b"\n",
                 "cannot confirm the complete offline workspace and tools")
        found[oid] = (size, hashlib.sha256(blob).digest())
        at = start + size + 1
    eligible(at == len(out), "cannot confirm the complete offline workspace and tools")
    return found


class Hasher:
    """Hash tracked files with read_checked, optionally on several threads.

    A queued job owns a duplicate of its verified parent descriptor, so every
    open, lstat and fstat check is the one a serial visit performs, and the
    number of such descriptors stays bounded. Results are kept by Git row.
    """

    def __init__(self, workers, pool):
        self.results = {}
        self.failed = False
        self.pool = pool if workers > 1 else None
        if self.pool is not None:
            self.limit = 16 * workers
            self.queue = SimpleQueue()
            self.slots = threading.Semaphore(self.limit)
            self.helpers = [pool.submit(self.drain) for _ in range(workers - 1)]

    def hash(self, index, name, s, fd):
        try:
            self.results[index] = read_checked(name, s, fd)
        except Exception as error:
            self.results[index] = error
            self.failed = True

    def work(self, job):
        index, name, s, fd = job
        try:
            self.hash(index, name, s, fd)
        finally:
            try:
                os.close(fd)
            except Exception as error:
                if not isinstance(self.results.get(index), Exception):
                    self.results[index] = error
                self.failed = True
            finally:
                self.slots.release()

    def drain(self):
        while True:
            job = self.queue.get()
            if job is None:
                return
            self.work(job)

    def add(self, index, name, s, parent_fd):
        if self.pool is None:
            self.hash(index, name, s, parent_fd)
            return
        # Take a slot, running queued jobs here while every slot is taken.
        while not self.slots.acquire(blocking=False):
            try:
                job = self.queue.get_nowait()
            except Empty:
                # Other threads hold all remaining jobs and release slots.
                self.slots.acquire()
                break
            self.work(job)
        try:
            fd = os.dup(parent_fd)
        except BaseException:
            self.slots.release()
            raise
        self.queue.put((index, name, s, fd))

    def finish(self):
        """Complete every queued job and close every duplicate descriptor."""
        if self.pool is None:
            return
        while True:
            try:
                job = self.queue.get_nowait()
            except Empty:
                break
            self.work(job)
        for _ in range(self.limit):
            self.slots.acquire()
        for _ in range(self.limit):
            self.slots.release()
        active = []
        for helper in self.helpers:
            if not helper.cancel():
                self.queue.put(None)
                active.append(helper)
        for helper in active:
            helper.result()

    def result(self, index):
        value = self.results[index]
        if isinstance(value, Exception):
            raise value
        return value


def checkout(root, edits=None, workers=1, pool=None, git=None, blobs=None):
    # No ignored or untracked files and no linked trees. Never read untracked
    # files, .git contents or a configuration outside the declared scope.
    if git is None:
        git = git_probes(None, edits is not None)
    if blobs is None:
        blobs = {}
    top = git["top"]().removesuffix(b"\n")
    eligible(top == os.fsencode(root), "invoke from the Git repository root")
    eligible(not git["others"](), "untracked or ignored input")
    changed = set()
    if edits is not None:
        # Git supplies hints only. Every live file is still opened and hashed.
        changed = set(git["diff"]().split(b"\0")) - {b""}
        eligible(0 < len(changed) <= 32, "delta requires 1 to 32 unstaged Rust source edits")
    entries = git["stage"]().split(b"\0")
    h = hashlib.sha256()
    feed(h, git["head"]())
    # Hold only the ancestors of the current file. Resolve each path relative
    # to the verified directory descriptor and never follow parent aliases.
    # The walk stays on this thread. Files may be hashed on others, and the
    # results are applied below strictly in Git order.
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    check_dir(root)
    base = os.fsencode(root)
    dirs = {base: facts(os.lstat(root))}
    rows = []
    stop = None
    stack = [(None, base, os.open(base, flags))]
    try:
        # Helpers wait on the queue until finish() releases them.
        hasher = Hasher(workers, pool)
        try:
            require(facts(os.fstat(stack[0][2])) == dirs[base], "changed root")
            for row in entries:
                if hasher.failed:
                    # An earlier row already fails below, in Git order.
                    break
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
                hasher.add(len(rows), parts[-1], s, parent_fd)
                rows.append((row, name, oid, s))
        except Exception as error:
            # Raised below after every earlier row, as in a serial visit.
            stop = error
        finally:
            hasher.finish()
    finally:
        while stack:
            os.close(stack.pop()[2])

    def source(name):
        path = root/os.fsdecode(name)
        return path, path.suffix == ".rs" and path.name != "build.rs"

    fetched = False
    for index, (row, name, oid, s) in enumerate(rows):
        raw = hasher.result(index)
        size = s.st_size
        if name in changed:
            path, ok = source(name)
            eligible(ok, "non-source edit")
            if oid not in blobs and not fetched:
                # Git objects are content addressed, so one batch read of
                # the remaining edited sources replaces one process per file.
                fetched = True
                wanted = sorted({o for _, m, o, _ in rows[index:] if m in changed and source(m)[1]}
                                - set(blobs))
                blobs.update((o, v) for o, v in fetch_blobs(wanted).items() if v is not None)
            eligible(oid in blobs, "cannot confirm the complete offline workspace and tools")
            blob_size, original = blobs[oid]
            eligible(raw != original, "expected an unstaged content edit")
            # The receipt authenticates the reconstructed baseline, including
            # HEAD, the exact index row, the live mode and the original bytes.
            # Retain the substituted live inputs for the second pass.
            edits[path] = (s.st_mtime_ns, s.st_ctime_ns, s.st_dev, s.st_ino, size, raw)
            size, raw = blob_size, original
            changed.remove(name)
        feed(h, row)
        # Byte for byte encode([mode, size]) for these integers.
        feed(h, f"[{s.st_mode},{size}]".encode())
        feed(h, raw)
    if stop is not None:
        raise stop
    eligible(not changed, "edit outside the tracked source tree")
    verify_dirs(root, dirs)
    return h.hexdigest()


def compiler_host(version):
    return next(s[6:].decode() for s in version.splitlines() if s.startswith(b"host: "))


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


def local_graph(cargo):
    """List every local package, without the dependency graph when that is enough.

    The queries neither build nor target a shared workspace. The listing needs
    no compiler facts. This runs as one task and never waits for another one,
    so the full query reads the host itself.
    """
    try:
        listing = json.loads(run(cargo, "metadata", "--format-version=1", "--no-deps",
                                 "--locked", "--offline"))
    except (Unsupported, ValueError):
        # The full query below decides, and reports any failure.
        listing = None
    if listing is not None and closed_workspace(listing):
        return listing
    return json.loads(run(cargo, "metadata", "--format-version=1", "--filter-platform",
                          compiler_host(run("rustc", "-vV")), "--locked", "--offline"))


def workspace(data, root, delta):
    # Only dependency locations are examined. No paths appear in the receipt.
    eligible(Path(data["workspace_root"]) == root, "unexpected workspace")
    packages, scripts = set(), set()
    for p in data["packages"]:
        if p.get("source") is not None:
            continue
        paths = [p["manifest_path"], *[v["path"] for v in p["dependencies"] if v.get("path")],
                 *[t["src_path"] for t in p["targets"]]]
        eligible(all(Path(v).resolve().is_relative_to(root) for v in paths), "external source tree")
        if delta:
            packages.add(Path(p["manifest_path"]).parent)
            scripts.update(Path(t["src_path"]).resolve() for t in p["targets"]
                           if "custom-build" in t["kind"])
    return packages, scripts


def identity(tool, cargo, target, args, edits=None, workers=1, prior_meta=None):
    """Return the input key and the facts a second pass in this process may reuse."""
    require(type(workers) is int and 1 <= workers <= 4, "unexpected worker count")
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
    # No process starts before every check above has passed.
    query = args[:args.index("--")] if "--" in args else args
    custom = any(x in ("--no-default-features", "--all-features") or
                 x.startswith(("--features", "-F")) for x in query)
    # Only the two values Blink overrides in the child are excluded.
    env = {k: v for k, v in os.environ.items()
           if k not in ("CARGO_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")}
    delta = edits is not None
    pool = ThreadPoolExecutor(max_workers=workers - 1) if workers > 1 else None
    try:
        # Independent read-only probes, most expensive first. Only the first
        # pass of a restore queries metadata before the tree is known.
        graph = None
        if prior_meta is None and not custom:
            graph = launch(pool, local_graph, cargo)
        compiler = launch(pool, run, "rustc", "-vV")
        git = git_probes(pool, delta)
        cargo_version = launch(pool, run, cargo, "--version", "--verbose")
        clippy_version = launch(pool, run, cargo, "clippy", "--version")
        tool_stamp = launch(pool, stamp, Path(tool))
        blobs = {}
        tree = checkout(root, edits, workers, pool, git, blobs)
        version = compiler()
        host = compiler_host(version)
        data = None if graph is None else graph()
        eligible(not custom, "custom feature selections require operator review")

        def facts_key(versions, tool_hex):
            return [str(root), tool, tool_hex, cargo, args, str(target), tree, host, query,
                    versions, configs, digest(encode(env)), delta]

        reuse = None
        if prior_meta is not None:
            # Everything is recomputed in this pass. Metadata is reused only
            # when every value it could depend on is exactly the same.
            cargo_version, clippy_version, tool_stamp = map(settle, (cargo_version, clippy_version,
                                                                     tool_stamp))
            try:
                key = facts_key([digest(cargo_version()), digest(version), digest(clippy_version())],
                                tool_stamp()[0].hex())
            except Exception:
                key = None
            if key is not None and key == prior_meta["key"]:
                reuse = prior_meta["packages"], prior_meta["scripts"]
        if reuse is not None:
            packages, scripts = reuse
        else:
            if data is None:
                data = local_graph(cargo)
            packages, scripts = workspace(data, root, delta)
        for path in edits or ():
            owner = next((d for d in path.parents if (d/"Cargo.toml").is_file()), None)
            eligible(owner in packages and path.relative_to(owner).parts[0] in ("src", "tests")
                     and path not in scripts, "edit outside ordinary package sources and tests")
        versions = [digest(cargo_version()), digest(version), digest(clippy_version())]
        tool_hex = tool_stamp()[0].hex()
        meta = dict(key=facts_key(versions, tool_hex), packages=packages, scripts=scripts, blobs=blobs)
        return digest(encode([FORMAT, str(root), tool, tool_hex, cargo,
                              args[3:], str(target), tree, versions, configs, digest(encode(env))])), meta
    finally:
        if pool is not None:
            pool.shutdown(wait=True, cancel_futures=True)


def write_record(tool, out, source, profile, workers=1):
    info, _ = verify_target(tool, out, profile, workers=workers, need_ids=False)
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


def donor(origin, edited_at=None):
    """Check a donor using O_DIRECTORY | O_NOFOLLOW descriptors."""
    folders, files = [], []
    ids = set()
    size = 0
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW

    def visit(path, rel, expected=None):
        nonlocal size
        info = os.lstat(path) if expected is None else expected
        require(stat.S_ISDIR(info.st_mode), "linked directory")
        fd = os.open(path, flags)
        try:
            require(facts(os.fstat(fd)) == facts(info), "directory changed")
            if edited_at is not None:
                check_age(info, edited_at)
            folders.append((rel, info))
            with os.scandir(fd) as it:
                entries = list(it)
            below = []
            for entry in entries:
                s = os.lstat(entry.name, dir_fd=fd)
                if stat.S_ISDIR(s.st_mode):
                    below.append((entry.name, s))
                else:
                    require(stat.S_ISREG(s.st_mode), "unsupported donor file")
                    check_age(s, edited_at)
                    size += s.st_size
                    ids.add((s.st_dev, s.st_ino))
                    files.append((rel + entry.name, s))
        finally:
            os.close(fd)
        for name, s in below:
            visit(os.path.join(path, name), rel + name + "/", s)
    visit(str(origin), "")
    return folders, files, size, ids


def copy_file(src, dst, s):
    """Copy one verified regular donor file into a new private file."""
    import fcntl
    try:
        fd = os.open(src, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError as exc:
        raise Unsupported("donor changed") from exc
    try:
        eligible(facts(os.fstat(fd)) == facts(s), "donor changed")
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
                eligible(done == s.st_size, "donor changed")
            os.fchmod(out, stat.S_IMODE(s.st_mode))
            os.utime(out, ns=(s.st_atime_ns, s.st_mtime_ns))
        finally:
            os.close(out)
    finally:
        os.close(fd)


def replicate(origin, clone, folders, files, workers):
    """Like cp --reflink=auto -a of a checked donor, on several threads.

    The copy is verified afterwards exactly as a cp copy would be.
    """
    for rel, _ in folders:
        path = os.path.join(clone, rel) if rel else clone
        os.mkdir(path, 0o700)
        os.chmod(path, 0o700)
    first, links, jobs = {}, [], []
    for rel, s in files:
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
                copy_file(os.path.join(origin, rel), os.path.join(clone, rel), s)
            except Exception as error:
                failures.append(error)

    n = min(workers - 1, len(jobs))
    with ThreadPoolExecutor(max_workers=max(n, 1)) as pool:
        tasks = [pool.submit(drain) for _ in range(n)]
        drain()
        for task in tasks:
            task.result()
    if failures:
        # Any hard failure wins over a changed donor.
        raise next((e for e in failures if not isinstance(e, Unsupported)), failures[0])
    for source, rel in links:
        os.link(os.path.join(clone, source), os.path.join(clone, rel), follow_symlinks=False)
    # Modes and times last, deepest first, so read-only donors copy too.
    for rel, s in reversed(folders):
        path = os.path.join(clone, rel) if rel else clone
        os.chmod(path, stat.S_IMODE(s.st_mode))
        os.utime(path, ns=(s.st_atime_ns, s.st_mtime_ns))


def duplicate(origin, clone, folders, files, workers):
    if workers > 1 and len(files) >= 16:
        replicate(str(origin), str(clone), folders, files, workers)
    else:
        subprocess.run(["cp", "--reflink=auto", "-a", "--", origin, clone], check=True, timeout=1200)


def restore(pin, tool, cargo, target, args, profile, delta=False, workers=1):
    eligible(os.path.lexists(pin), "no receipt at the requested location")
    r = read_record(pin)
    eligible(r["selection"] == target.name, "different package set or policy")
    edits = {} if delta else None
    inputs, meta = identity(tool, cargo, target, args, edits, workers)
    eligible(r["inputs"] == inputs, "inputs changed")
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
    folders, files, size, original = donor(origin, edited_at)
    eligible(size == r["target"]["bytes"], "donor changed")
    with tempfile.TemporaryDirectory(dir=staging, prefix=".restore-") as temp:
        clone = Path(temp)/"copy"
        duplicate(origin, clone, folders, files, workers)
        verify_dirs(origin, {os.path.join(str(origin), rel.rstrip("/")) if rel else str(origin): facts(s)
                             for rel, s in folders})
        after = {} if delta else None
        if workers > 1:
            # The second pass needs one thread and the copy check, a child
            # process, keeps the rest of the grant. Both finish before any
            # gate is evaluated, and the gates run in the serial order.
            with ThreadPoolExecutor(max_workers=1) as side:
                second = side.submit(identity, tool, cargo, target, args, after, 1, meta)
                stamp_copy, private = verify_target(tool, clone, profile, edited_at,
                                                     workers - 1, second)
                eligible(stamp_copy == r["target"], "copy content changed")
                require(private.isdisjoint(original), "linked files in copy")
                now = second.result()[0]
        else:
            stamp_copy, private = verify_target(tool, clone, profile, edited_at, workers)
            eligible(stamp_copy == r["target"], "copy content changed")
            require(private.isdisjoint(original), "linked files in copy")
            now = identity(tool, cargo, target, args, after, 1, meta)[0]
        eligible(r["inputs"] == now and edits == after, "inputs changed during copy")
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
    # Record runs start and finish in separate processes. Nothing is cached.
    key = identity(tool, cargo, target, args, workers=workers)[0]
    if mode == "start":
        return key
    require(mode == "finish" and key == value, "inputs changed during linting")
    return write_record(tool, target, key, profile, workers)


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
