"""Offline plan tests on a public Oneiron 9ad5eb6 or 61e7705 checkout. No Cargo."""
import hashlib
import itertools
import json
from pathlib import Path
import sys
from unittest import TestCase
from unittest.mock import patch

import unit

case = TestCase()
EXPECTED = "efff66df607efd47c57237259e04e0077234fe00888ac9015c604bf0da0af420"


def verify(root):
    choices = [(k,) for k in sorted(unit.LIGHT)]
    for width in range(2, 6):
        choices.extend(itertools.combinations(sorted(unit.PACKAGES), width))
    case.assertEqual(len(choices), 45)
    case.assertEqual(tuple(sorted(unit.PACKAGES)), unit.FIVE)
    case.assertEqual(len(set(unit.FIVE_LOCKS)), 32)
    case.assertIsNone(unit.five_mask([]))
    case.assertIsNone(unit.FIVE_LOCKS[0])
    case.assertIsNone(unit.five_mask(["pack-notes", "pack-notes"]))
    seen = set()
    selection_hash = hashlib.sha256()
    for sel in [*choices, unit.LIGHT]:
        files, _, lock, graph = unit.checked_graph_inputs(root, sel)
        case.assertEqual(lock, unit.TRANSPORT_LOCK)
        case.assertEqual(graph.member_count, 118)
        receipt = unit.unit_receipt(root, sel, lock, graph, files)
        case.assertFalse(receipt["integration_tests"])
        case.assertFalse(receipt["test_results"])
        case.assertEqual(set(receipt["omitted_dev_dependencies"]), set(sel))
        for name in sel:
            case.assertIn("proofs-host", receipt["omitted_dev_dependencies"][name])
        sha = unit.digest(files["Cargo.lock"])
        if sel != unit.LIGHT:
            selection_hash.update(f"{','.join(sel)} {sha}\n".encode())
        if set(sel) <= unit.PACKAGES.keys():
            mask = sum(2**i for i, k in enumerate(sorted(unit.PACKAGES)) if k in sel)
            case.assertEqual(receipt["selection_mask"], mask)
            case.assertEqual(unit.FIVE_LOCKS[mask], sha)
            seen.add(mask)
            # Every wrong table cell must refuse, including a valid individual lock
            # substituted for a valid combination.
            table = list(unit.FIVE_LOCKS)
            table[mask] = unit.FIVE_LOCKS[1 if mask != 1 else 2]
            with patch.object(unit, "FIVE_LOCKS", tuple(table)):
                with case.assertRaisesRegex(ValueError, "unexpected combined lock"):
                    unit.checked_inputs(root, sel)
        else:
            case.assertEqual(receipt["checked_by"], "light" if sel == unit.LIGHT else "single")
        alt = unit.checked_inputs(root, sel[::-1])
        case.assertEqual(files, alt[0])
    case.assertEqual(selection_hash.hexdigest(), EXPECTED)
    case.assertEqual(seen, set(range(1, 32)))
    with case.assertRaisesRegex(ValueError, "proofs-host and core-vault"):
        unit.inputs(root, ("pack-tagging",))
    with case.assertRaisesRegex(ValueError, "proofs-host and core-vault"):
        unit.inputs(root, unit.MAIN)
    read = Path.read_bytes
    for name, reason in (
        ("Cargo.lock", "modified Cargo.lock"),
        ("packs/pack-notes/Cargo.toml", "modified packs/pack-notes"),
        ("packs/pack-context-board/Cargo.toml", "graph differs"),
        ("hosts/iroh-transport/Cargo.toml", "graph differs"),
    ):
        def edit(path):
            return read(path) + (b"\n" if path == root / name else b"")

        with patch.object(Path, "read_bytes", edit), case.assertRaisesRegex(ValueError, reason):
            unit.inputs(root)
    with patch.dict(graph.manifests, {"pack-context-board": ("0" * 64, "0" * 64)}):
        with case.assertRaisesRegex(ValueError, "modified packs/pack-context-board"):
            unit.inputs(root, ("pack-context-board",))
    with patch.dict(graph.manifests, {"pack-context-board": (graph.manifest_pair("pack-context-board")[0], "0" * 64)}):
        with case.assertRaisesRegex(ValueError, "unexpected dependency changes"):
            unit.inputs(root, ("pack-context-board",))
    allowed = []
    blocked = []
    for sel in [*choices, unit.LIGHT, unit.LEAN]:
        files, _, lock, graph = unit.checked_graph_inputs(root, sel)
        if unit.HOST_TESTS.intersection(sel):
            with case.assertRaisesRegex(ValueError, "unit cannot omit"):
                unit.check_source_references(root, sel, lock, files)
            blocked.append(sel)
        else:
            unit.check_source_references(root, sel, lock, files)
            allowed.append(sel)
    case.assertEqual((len(allowed), len(blocked)), (28, 19))
    case.assertEqual(len(unit.LEAN), 16)
    case.assertIn("packs/forms-recall-ranking", unit.active_members(root, unit.LEAN))
    guide = root / "packs/pack-linux-scope/PACK.md"
    lean_links = unit.checked_graph_inputs(root, unit.LEAN)[1]
    case.assertIn(guide, lean_links)
    case.assertIn(guide, unit.checked_graph_inputs(root, ("pack-linux-scope",))[1])
    exists = Path.is_file

    def missing(path):
        return False if path == guide else exists(path)

    with patch.object(Path, "is_file", missing), case.assertRaisesRegex(ValueError, "needs PACK.md"):
        unit.checked_inputs(root, unit.LEAN)
    target = root / "packs/pack-talk/src/lib.rs"
    before = Path.read_text

    def changed(path, *args, **kwargs):
        body = before(path, *args, **kwargs)
        return body + ("\nuse proofs_host::Vault;\n" if path == target else "")

    with patch.object(Path, "read_text", changed), case.assertRaisesRegex(ValueError, "lib.rs:.*proofs_host"):
        unit.check_source_references(root, unit.LEAN, lock, files)
    with patch.object(unit, "LEAN_LOCK", "0" * 64), case.assertRaisesRegex(ValueError, "unexpected lean"):
        unit.checked_inputs(root, unit.LEAN)
    print(json.dumps(dict(selections=len(choices)+1, reversed=len(choices)+1,
                          allowed=len(allowed), blocked=len(blocked), lean=len(unit.LEAN),
                          nonempty_masks=len(seen), wrong_rows_refused=len(seen),
                          digest=selection_hash.hexdigest(), members=graph.member_count, lock=lock)))


if __name__ == "__main__":
    verify(Path(sys.argv[1]).resolve(strict=True))
