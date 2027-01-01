#!/usr/bin/env python3
"""Check two Oneiron trees with Python 3.11+, without running external commands.

Usage: python3.11 -B check_unit.py /path/to/e1203f6 /path/to/169c7f4
Both inputs stay read-only. Simulated edits replace file reads in memory.
"""
import argparse
from contextlib import chdir, redirect_stderr, redirect_stdout
import hashlib
from io import StringIO
from itertools import combinations
import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch

sys.dont_write_bytecode = True
import unit


LOCK = "f1b45111c68efd5b50a60290bf23790312802eb78aa7ce1887e6dfe5eccceffa"
OLD = "22a836b8d64c7d4bd948e8cbc23b925279d88ffac8e183f085206fc53e614862"
NEW = "29087f1f1635a56d4a4816381789c92c45e096221be9cd2a10f195c25dab1401"
LIGHT = "7c7638fd58ced43996d8b0dd933162353e3a44aaf7a49c299f3b24c58bd0bdd4"
# From 0.3.2 on 169c7f4. Hash the selection and edited lock digest for
# 19 singles in name order, then combinations of 2–5 original packs by size.
SELECTIONS = "68b7a2c3d99851beb6c3f9fcf0dd44ede0f1f16c4887f83b7dd41a8091bdb2b1"
GATE = "core/core-gate/Cargo.toml"
NOTES = ("pack-notes",)
case = TestCase()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def selections(root, label, members):
    case.assertEqual(sha((root / "Cargo.lock").read_bytes()), LOCK)
    files, links, lock, graph = unit.checked_graph_inputs(root, unit.LIGHT)
    case.assertEqual((lock, graph.example, graph.members, graph.member_count), (LOCK, label, members, 113))
    case.assertEqual(sha(files["Cargo.lock"]), LIGHT)
    case.assertEqual(unit.checked_inputs(root, tuple(reversed(unit.LIGHT)))[0], files)
    case.assertEqual(unit.inputs(root, unit.LIGHT), (files, links))

    choices = [(name,) for name in sorted(unit.LIGHT)]
    for size in range(2, 6):
        choices.extend(combinations(sorted(unit.PACKAGES), size))
    case.assertEqual(len(choices), 45)
    hashes = hashlib.sha256()
    for choice in choices:
        edited, _, actual_lock, actual_graph = unit.checked_graph_inputs(root, choice)
        case.assertEqual((actual_lock, actual_graph), (LOCK, graph))
        digest = sha(edited["Cargo.lock"])
        hashes.update(f"{','.join(choice)} {digest}\n".encode())
    case.assertEqual(hashes.hexdigest(), SELECTIONS)

    for choice in (("pack-tagging",), unit.MAIN):
        with case.assertRaisesRegex(ValueError, "proofs-host and core-vault"):
            unit.inputs(root, choice)
    for choice in ((), NOTES * 2, ("pack-talk", "pack-notes"), ("pack-talk", "pack-seat-attach"),
                   ("pack-unknown",), unit.LIGHT[:-1]):
        with case.assertRaisesRegex(ValueError, "unsupported unit package selection"):
            unit.inputs(root, choice)
    read = Path.read_bytes
    for name, reason in (("Cargo.lock", "modified Cargo.lock"), (GATE, "graph differs"),
                         ("packs/pack-notes/Cargo.toml", "modified packs/pack-notes")):
        def changed(path):
            return read(path) + (b"\n" if path == root / name else b"")

        with patch.object(Path, "read_bytes", changed), case.assertRaisesRegex(ValueError, reason):
            unit.inputs(root)
    with patch.dict(graph.edited_locks, {"pack-notes": "0" * 64}):
        with case.assertRaisesRegex(ValueError, "unexpected dependency changes"):
            unit.inputs(root)
    with patch.dict(unit.LIGHT_LOCKS, {LOCK: "0" * 64}):
        with case.assertRaisesRegex(ValueError, "unexpected light group lock"):
            unit.inputs(root, unit.LIGHT)
    return graph


def cache_keys(root, old, new):
    prefix = unit.checkout_key(root)[:20]
    for lock, graph in unit.REVIEWED.items():
        base = prefix if lock == unit.ORIGINAL else prefix + "-" + lock
        for selection, suffix in ((NOTES, ""), (("pack-talk",), "-single-v1"),
                                  (unit.LIGHT, "-light-v1"), (unit.MAIN, "-main-v1")):
            if set(selection) <= graph.edited_locks.keys():
                case.assertEqual(unit.lab_key(root, selection, lock, graph), base + suffix)
                case.assertNotEqual(unit.lab_key(root, selection, LOCK, new), base + suffix)
    case.assertEqual(set(unit.REVIEWED_PAIRS),
                     {(k, g.members) for k, g in unit.REVIEWED.items()} | {(LOCK, NEW)})
    case.assertEqual(unit.REVIEWED[LOCK], old)


def simulated_run(root, other, graph, target):
    """Switch only the gate manifest after the mocked invocation, keeping the same root and lock."""
    read = Path.read_bytes
    alternate = read(other / GATE)
    switched = False

    def source(path):
        return alternate if switched and path == root / GATE else read(path)

    def invoke(*args):
        nonlocal switched
        switched = True
        return subprocess.CompletedProcess([], 0), None

    args = SimpleNamespace(package=NOTES, j=None, plan=True, no_run=True, json=False,
                           list=False, test_threads=None, filter=None)
    replies = ["cargo 1.96.1 (356927216 2026-06-26)", "rustc 1.96.1 (31fca3adb 2026-06-26)"]
    preview = json.dumps(dict(mode="test", profile="blink", production=False))
    output = StringIO()
    with (
        chdir(root), patch.dict(os.environ, CARGO_TARGET_DIR=str(target)),
        patch.object(unit.shutil, "which", return_value="/mock/compiler"),
        patch.object(unit, "capture", side_effect=[*replies, preview, *replies]),
        patch.object(unit, "check_selection"), patch.object(unit, "invoke", invoke),
        patch.object(Path, "read_bytes", source),
        redirect_stdout(output), redirect_stderr(StringIO()),
    ):
        unit.run(args, "mock-blink")
        plan = json.loads(output.getvalue())["unit_lab"]
        case.assertEqual((plan["graph_example"], plan["lock_sha256"]), (graph.example, LOCK))
        lab = target / unit.LAB / unit.lab_key(root, NOTES, LOCK, graph)
        case.assertEqual(Path(plan["target"]), lab / "target")
        case.assertEqual(Path(plan["build"]), lab / "build")
        with case.assertRaisesRegex(ValueError, "another dependency graph"):
            with unit.reserve(lab, root, LOCK, members=OLD if graph.members == NEW else NEW):
                pass
        args.plan = False
        with case.assertRaisesRegex(ValueError, "source changed during the run"):
            unit.run(args, "mock-blink")
        case.assertTrue((lab / "state.new").exists())
        case.assertFalse((lab / "view").exists())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("e1203f6", type=Path)
    parser.add_argument("old", type=Path, metavar="169c7f4")
    args = parser.parse_args()
    current, previous = args.e1203f6.resolve(strict=True), args.old.resolve(strict=True)
    with patch.object(subprocess, "Popen", side_effect=AssertionError("external command attempted")):
        new = selections(current, "e1203f6", NEW)
        old = selections(previous, "55dffe2", OLD)
        cache_keys(current, old, new)
        with TemporaryDirectory(dir=Path(__file__).resolve().parent) as temp:
            simulated_run(current, previous, new, Path(temp))
            simulated_run(previous, current, old, Path(temp))
    print("Passed both graphs, 46 selections each, refusal cases, cache isolation and mid-run graph changes.")


if __name__ == "__main__":
    main()
