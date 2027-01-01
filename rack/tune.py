#!/usr/bin/env python3
"""Generate a Blink profile that optimizes a library and the dependencies it calls.

Run in a trusted Rust workspace. Uses locked offline Cargo data and Blink's own catalog validator.
Prints a catalog on stdout. No source, Cargo configuration or target is edited.
"""

import argparse
import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path


def graph(text):
    """Reconstruct Cargo tree edges, merging names as Cargo package overrides do."""
    edges = {}
    path = []
    for line in text.splitlines():
        if not line.strip():
            continue
        match = re.fullmatch(r"([0-9]+)\|([^\s|]+) v[0-9]\S*(?: .*)?", line)
        if not match:
            raise ValueError("unrecognized cargo tree output")
        depth, name = match.groups()
        depth = int(depth)
        if depth > len(path):
            raise ValueError("missing parent in cargo tree")
        del path[depth:]
        edges.setdefault(name, set())
        if path:
            edges[path[-1]].add(name)
        path.append(name)
    if not edges:
        raise ValueError("the selection has no normal packages")
    return edges


def choose(edges, roots, extra):
    """Follow edges once per package, including dependencies first seen outside a selected subtree."""
    wanted = set(roots).union(extra)
    missing = wanted.difference(edges)
    if missing:
        raise ValueError("outside this package selection: " + ", ".join(sorted(missing)))
    seen = set()
    todo = list(roots)
    while todo:
        name = todo.pop()
        if name not in seen:
            seen.add(name)
            todo.extend(edges[name] - seen)
    seen.update(extra)
    if not seen or any(not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", k) for k in seen):
        raise ValueError("expected at least one package and ASCII names supported by Blink")
    return sorted(seen)


def query(args):
    kinds = "normal,dev,no-proc-macro" if args.base == "test" else "normal,no-proc-macro"
    cmd = [
        "cargo",
        "tree",
        "--locked",
        "--offline",
        "--color",
        "never",
        "--prefix",
        "depth",
        "--format",
        "|{p}",
        "--edges",
        kinds,
    ]
    if args.workspace:
        cmd += ["--workspace"]
    for package in args.package or []:
        cmd += ["--package=" + package]
    for features in args.features:
        cmd += ["--features=" + features]
    if args.all_features:
        cmd.append("--all-features")
    if args.no_default_features:
        cmd.append("--no-default-features")
    if args.target:
        cmd += ["--target=" + args.target]
    return graph(subprocess.check_output(cmd, text=True, encoding="utf-8"))


def render(args, packages):
    name = args.name
    if not re.fullmatch(r"[a-z][a-z0-9-]{0,63}", name):
        raise ValueError("choose a lowercase preset name starting with a letter")
    levels = dict.fromkeys(packages, args.level)
    lines = [
        "version = 1",
        "",
        f"[profiles.{name}]",
        f'inherits = "{args.base}"',
        "dependencies = 0",
        "",
        f"[profiles.{name}.packages]",
    ]
    lines.extend(f"{key} = {n}" for key, n in levels.items())
    text = "\n".join(lines) + "\n"
    with tempfile.TemporaryDirectory(prefix="blink-tune-") as root:
        filename = Path(root) / "profiles.toml"
        filename.write_text(text, encoding="utf-8")
        catalog = json.loads(
            subprocess.check_output(["cargo", "blink", "profiles", "--profiles", str(filename), "--json"])
        )
        actual = catalog["profiles"][name]
        if (
            actual["base"] != args.base
            or actual["dependencies"] != 0
            or not levels.items() <= actual["packages"].items()
        ):
            raise ValueError("Blink resolved different compiler settings")
    if args.json:
        spec = {"inherits": args.base, "dependencies": 0, "packages": levels}
        return json.dumps({"version": 1, "profiles": {name: spec}}, sort_keys=True) + "\n"
    return text


def main():
    p = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    p.add_argument("name", help="new preset name")
    p.add_argument("--base", choices=["test", "dev", "once"], default="test", help="parent profile")
    selection = p.add_mutually_exclusive_group(required=True)
    selection.add_argument("-p", "--package", action="append", help="one selected Cargo package (repeatable)")
    selection.add_argument("--workspace", action="store_true")
    p.add_argument(
        "--optimize",
        metavar="PACKAGE",
        action="append",
        default=[],
        help="optimize this package and its runtime dependencies (repeatable)",
    )
    p.add_argument(
        "--also",
        metavar="PACKAGE",
        action="append",
        default=[],
        help="optimize this package alone (repeatable)",
    )
    p.add_argument("--level", type=int, choices=[1, 2, 3], default=1, help="optimization level, default 1")
    p.add_argument("-F", "--features", action="append", default=[])
    p.add_argument("--all-features", action="store_true")
    p.add_argument("--no-default-features", action="store_true")
    p.add_argument("--target", help="target triple passed to cargo tree")
    p.add_argument("--json", action="store_true", help="emit the catalog as JSON for tooling")
    args = p.parse_args()
    if not args.optimize and not args.also:
        p.error("name a package with --optimize or --also")
    try:
        packages = choose(query(args), args.optimize, args.also)
        sys.stdout.write(render(args, packages))
    except (OSError, ValueError, KeyError, TypeError, subprocess.CalledProcessError) as error:
        p.exit(1, f"blink tune: {error}\n")


if __name__ == "__main__":
    main()
