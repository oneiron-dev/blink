#!/usr/bin/env python3
"""Run library unit tests at the root of a reviewed Oneiron workspace.

Experimental Unix helper for Python 3.11+, Rust 1.96.1 and cargo-blink.
Use a trusted checkout and toolchain. Integration tests and CI need the
ordinary workspace. Cargo's downloads must already be available offline.
On native x86-64 GNU/Linux, --group light runs 19 libraries without Tagging.
Only the a222ad0 and f048650 graphs support --group main (20 libraries)
and -p pack-tagging. For 55dffe2, 169c7f4, e1203f6, 61e7705 and 9ad5eb6 run
cargo blink test --edit --locked --lib -p pack-tagging separately.
On 61e7705, 9ad5eb6 and reviewed 012a0f1 layouts, --group lean selects
16 libraries. Only this exact batch is enabled on 012a0f1. On the three
reviewed 30fa4f0 graphs use --group lean or -p with one lean library.
This preview compares manifest inventories, not Git commit IDs. Notes, Room
Participation and Typed Judgments use host fixtures. Use cargo blink test
--edit --locked -p PACK --lib for those or for an unrecognized graph.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import stat
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path
from typing import NamedTuple

try:
    import fcntl
    import tomllib
except ImportError:
    sys.exit("Pack unit tests require Python 3.11+ on Unix.")

LAB = "blink-pack-unit"
DEFAULT = ("pack-notes",)
PINS = {
    "Cargo.toml": "cee42fd54b560e41c43e91c178d711229652046e46e78e634340857be867d7b6",
    "rust-toolchain.toml": "6791dcb04edcb490caaf08590dbe1dd9d9954b46dab2095df12dc984f704f1a8",
}
GROUPS = ("core", "leaves", "proofs", "hosts", "import", "packs", "workspace-hack")
COMMON = (
    "core/core-base",
    "core/core-base-derive",
    "core/core-decls",
    "core/core-pack-api",
    "core/core-rows",
    "leaves/leaf-temporal",
    "workspace-hack",
)


class Pack(NamedTuple):
    manifest: str
    unit_manifest: str
    unit_lock: str  # Change just this pack in the original workspace lock.
    forms: tuple[str, ...] = ()


PACKAGES = {
    "pack-notes": Pack(
        "8157c7ed1d4e778b6915a10a8d328363af55861eae44f1ba2828e4ad1a07c11a",
        "ea8ae55d831b92e54a4d4c7712ca4f5c97c53087b517aabb7ef462aaabd8b877",
        "f4138dd36fc5389cac201af5b4d6442ad2ecebd2258563184952fc1777dc33a2",
        ("forms-artifacts", "forms-board", "forms-hubs", "forms-talk"),
    ),
    "pack-model-routing": Pack(
        "a8fc858e4bcf7af76d689b7cd64859b52c1fd47fe6eed296f99f3846fd45b24f",
        "c79d9f6d55227f732666bece6c4c589b4a6f939caaab3519eaeb5fd7527adad1",
        "336b22de09701f60a3ab2dc5ee40bee538bf1c8b4f1a196cc63d024de0d12e6f",
        ("forms-model-call", "forms-model-slot"),
    ),
    "pack-experiment-loop": Pack(
        "62b07b9da752f4eeb08e1a46e62b560196fdb57b3f364c58ac40be1a3a03e5e5",
        "6967482f15a0eb6a862f11b2039150b21c678dd969f56439f6ef8c594590d54d",
        "48207010322a0f91dddf84fb73ef8e1c8186662f5223c58c23a46e0d75edf392",
        ("forms-experiment-loop", "forms-tasks"),
    ),
    "pack-sandbox-runner": Pack(
        "44dc6d51311c1d91096c3a56fa24283e432408e2dc88e35321d9fbc61d9ecd55",
        "eb5335bcbb39115420ab030cfcc28a28710d219acba7bd29bc27a0747fb51ad3",
        "091a76e0bbf39780ce405862adacd9c8e68d652d3efe3a6f5ac64891e68f4167",
    ),
    "pack-vault-federation": Pack(
        "ce4604ad6d686511434c2bc31628dddbe86161cdf11a6d9fdfbd1015bf8d9de7",
        "55ccf35ecd663ae3aa4c200f2734674daabbbe287ee597ce9307274f4ed5eb79",
        "c5eb9b34faef5e79d9e09bdbe5285ac081926c3bd2d2c65a2ab9299f22b6a2e7",
    ),
}


class Graph(NamedTuple):
    example: str
    members: str
    edited_locks: dict[str, str]
    member_count: int = 112
    manifests: dict[str, tuple[str, str]] | None = None

    def manifest_pair(self, name):
        """Both input and derived manifests belong to the approved graph."""
        pack = SUPPORTED[name]
        return (self.manifests or {}).get(name, (pack.manifest, pack.unit_manifest))


# Match the entire lockfile AND the inventory of member manifests as a pair.
# "example" labels a reviewed graph. It does not assert a clean source tree.
ORIGINAL = "30329a418df57886357da8c56d9bb89cbd1f5fb76c02e1914fd6d5a1a87bcc21"


# Preserve the older five-pack cache. Linux also supports additional
# single libraries and reviewed groups. No workspace-hack edits.
ADDITIONAL = {
    "pack-agent-definitions": Pack(
        "f4b9a31f7389ac497530ebdb8be4405249c03a68ae2ce00c964bca3c637d8c4d",
        "6ef6146eb18d9b806910eb29b409dd769ce8cb0aaa74402f80f37f360cd0c6ad",
        "4e3d738fbf76d23efc6b36d7113bfca0ffeb20753a00e903373047bdbaa0f920",
    ),
    "pack-claim-extraction": Pack(
        "1d44bb1c2f9f31a7be222181294d84edce14693f1764bfdf9bfe42134add4b82",
        "a84b4ac36f597045570a5059b6486671944b0f7a8b0a8258933ebf4feb24bd5b",
        "9efb6d3d1827d97589712c39864943ec4a0846765ca6e46fd78c9b9596675ac1",
    ),
    "pack-context-board": Pack(
        "0ebc8e93d9194da11f78f8bcbca3a01568884afe6ee03b5842127c327e54b826",
        "e970ab8092a1abda869c21ed84ba9a0d9381c358915aad9ff743f2f47368d1d9",
        "bd567fe241834852f62349f918aed8f625df09b2f10d3d96b43c84f35a1ee93a",
    ),
    "pack-context-folding": Pack(
        "5fca33e93e346638a4afbcee63327078ae4d11fd4d9c199dba80c2463e288acc",
        "f7ec3a3a031b91a136454c1810b88fa7bf7d30043c7040c55e75f6a470c39bbb",
        "9a23827b9cf6c250d4aab6919debd44c6039956a1532ff2b3b1188901e6c5d9e",
    ),
    "pack-grant-slate": Pack(
        "7114bcf6bb9426efd9b8aef73e981e9276241af0bc3fe666f6c4c83f33056231",
        "92016f80ff154ce5856b47a7db7a5c1ade5c2e867774f2d505437bb5987a9e99",
        "4c575083f7167ba1e08086fb27095bf96783a036fb40e12dbd50a5162d7b49e8",
    ),
    "pack-lane-economy": Pack(
        "14a1601a316f398f3f42353816794663ca4a535c8fc4016ac6244d1e1c8dd2f8",
        "46c55e944e15a88ac2790442818ae1d378f944a07b082fbc7a7ee03663f7a7ea",
        "fa022e10beca6c6a6f667d5a669479d0d5b2c235a76937e5d51fd0056d24840f",
    ),
    "pack-linux-scope": Pack(
        "bd307938232f5a6f54d13b513e7041fbd4e32e59c583defc99bdf61333b0e175",
        "7443ef2ee07521fe616677cc16bb959ce5a4852c2cef2bd26ed2efb912c3f493",
        "c5df17717e1ec4d46fe229ca47b4cfa70a1e0d7b46456f532d53b3d9a7d01d16",
    ),
    "pack-memory-consolidation": Pack(
        "f0c5b5074baf8d6c1a6aafd0a517a3ec40af089ff9a6ff7c277ed57e4f9a6c57",
        "bfbdae819248267e2dae61a307f05615e866ac2bc1cb22d1836ddd596e527c96",
        "e8fba2cf95cf926db553e6102425dbb0499920ead003ebfe17ba20e80363e222",
    ),
    "pack-personal-asr": Pack(
        "12a749c11f37e59ae3815e91bacf0b59526ed04f6d784be5c45c17e4ce1726dd",
        "8fb222a72c84e55fccd0acc73b016c676310ffa0e89a967d8388b6d2f5130499",
        "1a6c2924e86169966dac9988760420deac012d627452f21f6e0e4b06268c88c5",
    ),
    "pack-room-participation": Pack(
        "9e42a983771997c4f11b3e57beb6cecbeade4b6f18df2cd915dd2420f3d55585",
        "9512983072b6d11988d352a297938ec15ca9eb1cea36c1576970f8fc54e50b8f",
        "2aff64ea5544e08b12024c40c01664d621f88114ace05678f323e3fe94c8f12e",
    ),
    "pack-seat-attach": Pack(
        "ba08e4a95c3d4d95bcd828c4ddf552a10873e070816cae2f74a7c416c36f82b5",
        "15f1a34b29e2f611d3259341db948bf3088969c9b02bcd17c983511bbad5ccd3",
        "843670e318b417ee4367131b9ee61f79a4535316932d7b5f6e284d3b4365bea5",
    ),
    "pack-seat-endpoint": Pack(
        "1b07d7d6f0e71ed4194d9b9ef32566618729e45a69014cc9fa1eec3da101815d",
        "22e283aff8d4fcaba5bb4b3659cc060993030e9fcf0e6c0c3c653c37e54fdb98",
        "f403488b211958ceff3189d368bab8031a8e541f7c6c0de735933455e1df6b57",
    ),
    "pack-tagging": Pack(
        "3884fdabacbf5882631c863adb369bfc5f6a708b211e73a2bc7be0f015aaa944",
        "db5c214206ab0c170238fdc62922fd64184bb2b56357b66e544e6efe402291f2",
        "f1e811408b2a14fa81381e5084391e0a32c671ec4fda27eba5fe5046c786226f",
    ),
    "pack-talk": Pack(
        "16252076f698f74612b7a06dee9ea4ecbb36e487185d52dde75058d62f191140",
        "727555dd5792747e1a674a814d8a69e663dab56b09d74fa62829e5fa4cd218f1",
        "e47010a2064c65cddfd2473d9b506f645c5a6e1f49e61a1ce61e86151440d45b",
    ),
    "pack-typed-judgments": Pack(
        "1fa95f0ae1179db26955263347f3b26a5122c1683d5666efcbf72eb7922a1c5c",
        "121675f2f6da050326258ebc1a54668047741de7e1029dcd5ccc788110afe5ec",
        "ae27d116a2c7667642e38920f560c5bf95f0371b9eb38d3e0a86f67c256575e7",
    ),
}
SUPPORTED = {**PACKAGES, **ADDITIONAL}
MAIN = tuple(sorted(SUPPORTED))
LIGHT = tuple(name for name in MAIN if name != "pack-tagging")
HOST_TESTS = frozenset(("pack-notes", "pack-room-participation", "pack-typed-judgments"))
LEAN = tuple(name for name in LIGHT if name not in HOST_TESTS)
LEAN_LOCK = "4dab13c2a3bf0fe8297c6b34fa9ca34151eebe185ffcbf01e8addef5145c4bdd"

KEEP_DEV = {
    "pack-agent-definitions": ("proptest", "serde_json"),
    "pack-lane-economy": ("pack-gpu-jobs", "proptest"),
    "pack-linux-scope": ("pack-gpu-jobs",),
    "pack-memory-consolidation": ("core-pack", "proptest"),
    "pack-notes": ("proptest", "serde_json"),
    "pack-personal-asr": ("core-pack", "proptest"),
    "pack-room-participation": ("pack-tasks", "proptest"),
    "pack-seat-endpoint": ("pack-model-routing",),
    "pack-tagging": ("core-pack", "proptest"),
}
ASSETS = {
    "pack-claim-extraction": ("EXTRACTOR.md",),
    "pack-context-board": ("presets",),
    "pack-context-folding": ("WRITER.md",),
    "pack-lane-economy": ("skills/lane-lead/SKILL.md", "presets/fortnight-of-96-hours.json"),
    "pack-tagging": ("TAG-SLOT.md",),
}
# The public 61e7705 tree and the rack revision 9ad5eb6 share these manifests.
TRANSPORT_LOCK = "8292e7fe0d85d57fc3f65192d24f6af17630e0018f357e4c7ba6fe8026da6906"
LIGHT_LOCKS = {
    TRANSPORT_LOCK: "050768c5e72e49dcbd65f952d656e7a0fd6939c1f3d654b436292e512625aff0",
    "30329a418df57886357da8c56d9bb89cbd1f5fb76c02e1914fd6d5a1a87bcc21": "6534908bb3176f94a55bd5d7ff2ae9f8b897c58ea05db863b7d2b4fcd406aa0e",
    "b2ada95dd206d95719ce39acc10b5cb1653409e2a622c95f5bf4fa483d7dc87f": "d023cb8802bde84b25585e3f3c7dca7524dbcdd2c0fb523640a425bae6116ef1",
    "f1b45111c68efd5b50a60290bf23790312802eb78aa7ce1887e6dfe5eccceffa": "7c7638fd58ced43996d8b0dd933162353e3a44aaf7a49c299f3b24c58bd0bdd4",
}
MAIN_LOCKS = {
    ORIGINAL: "a0d41fb4438af32322e12fb13ec65c618842d2f4430af8d0141fdcd09f5a7325",
    "b2ada95dd206d95719ce39acc10b5cb1653409e2a622c95f5bf4fa483d7dc87f": "bcf009956e551ec2db2b658d52822f036ff7d78a6f9441c060971cbfec6caf99",
}


def expanded(packages, *, members=None):
    # Every new single uses native Linux checks, copied test sources and
    # a complete active-member snapshot, including the original small packs.
    return members in FOCUSED_MEMBERS or any(name in ADDITIONAL for name in packages)


def valid_selection(packages):
    selected = set(packages)
    if not selected or len(selected) != len(packages):
        return False
    return (
        selected <= PACKAGES.keys()
        or (len(selected) == 1 and selected <= ADDITIONAL.keys())
        or selected == SUPPORTED.keys()
        or selected == set(LIGHT)
        or selected == set(LEAN)
    )


REVIEWED = {
    TRANSPORT_LOCK: Graph(
        "9ad5eb6",
        "bfa5cae5786b31eaff45280ae41800df18a59f6962df2c105f98a958e6cfe140",
        {
            "pack-agent-definitions": "c15cdeeebce9c1719333e6f3a0d66f8f3d7a8093e8f38b8936a936a9d801ea58",
            "pack-claim-extraction": "ad92600b3764191b0751f59a1b766967ab808e4cd4d807b8c4f8dc00e00fe2d9",
            "pack-context-board": "beac7481fe488bb09b6a715bcafcffc46db9bf145fb5617b19e442c8024ad2fb",
            "pack-context-folding": "d1767dd094583ee6e3e7ad44038f08a8e273e5edeaa18c2c828bcaa0b99279bc",
            "pack-experiment-loop": "f90f42bc7bc514235f62ccdf48125c4b52bc3a266e81bac5e12944b0582e189f",
            "pack-grant-slate": "e41d0be6f563792b706b38b1f6b84a5b9885d55ac40c0b7c3262c8ada3f9c746",
            "pack-lane-economy": "fbf2a8ed6ad2a33a95e8e8f329cf67e3241281b60013be53a7f6f2cd5cdac10d",
            "pack-linux-scope": "2ec86002048e2f6342c357bb484fec1798a04449aa577856076823deaa28ebc1",
            "pack-memory-consolidation": "15063d10aeb53d9f3161771209aa45fd428004b428e144bf1cf4ffb80c9e4fbb",
            "pack-model-routing": "bf5fda9225d07c7f337478b9fd09e74b94df5318c06e8c9ea61fbd2256e82735",
            "pack-notes": "449182cead7bb4e43030746ac8b4a24a1fcd3c09ab01508556961c8817b37abb",
            "pack-personal-asr": "8a2c863a87a943d5ec38f57d95bb2799d3b98d078eb2cc276c6674f3e71df9a6",
            "pack-room-participation": "3fcf09578086e849fb20eb816d2952211ab9f9a98296986e2788c2dc2d7571c9",
            "pack-sandbox-runner": "5c1abb72863a1e917cfe22a16663dd993e51af3a1d6040b156c48400983b4d89",
            "pack-seat-attach": "a9ec078be6332a891ed2aac7ca880053794a4337bc5927a7a1dfc31cb4d5a2d9",
            "pack-seat-endpoint": "3d487a98f72d02c4dcaa164f02a3e29da5ce601c0bf88ab3d4e97fa16f06242d",
            "pack-talk": "2797159aa2777471f655e4abdcbf17093d6a7c4335d014054c194469d370191f",
            "pack-typed-judgments": "ade51c8de40962c93c2922092049b98b5b8f628bf250875d55dcf3b89c39b849",
            "pack-vault-federation": "c3769d2fe6af8c89f4d3af117bc7bb39cca57532f353a986dee566e9c486e4f7",
        },
        member_count=118,
        # Context Board now uses forms-recall-ranking. Keep the prior pins on earlier graphs.
        manifests={
            "pack-context-board": (
                "07592870c919c9e9a557184ebb6c9b3e78e2bdb7b36fcea374a7cd6527598ef2",
                "71e9655854b750a2004c8eb772621e38b098e1e697e9bd5b247a7ad9aeeebb23",
            ),
        },
    ),
    ORIGINAL: Graph(
        "a222ad0",
        "4b09b33efb03c3edf608f59096100a2c10e9415f07db1b9ebb38b4c87fd34389",
        {name: pack.unit_lock for name, pack in SUPPORTED.items()},
    ),
    "b2ada95dd206d95719ce39acc10b5cb1653409e2a622c95f5bf4fa483d7dc87f": Graph(
        "f048650",
        "7662be623c1538e193d5bc23784d1f7e82762de367a0f1bd7ffea0c40cc17ea1",
        {
            "pack-agent-definitions": "ee6b77550a6fa9d9f667d60713bacf6d91b93916bde54eaeaafe9ebdaef6c963",
            "pack-claim-extraction": "7153d1634704018a9ebe018e44c40780f1a236f483a1664bd7d50ef9e4bfa947",
            "pack-context-board": "f86f384a790916af7e16757f659f4d2b56951f0705dd4a233de09b279149cbdc",
            "pack-context-folding": "971ed019ded42c96488bca4d223e61b56b414917dc8ac31a8db8fec433dfb943",
            "pack-grant-slate": "1728958b7fa2232bd044f61ddbc9a304ff2e88f6ea90f2fd5b4cd497bd6916bd",
            "pack-lane-economy": "2f25a316d083e8dbd65bc408950bebe63ba3e01d358069221d73055c3388c97f",
            "pack-linux-scope": "d729178e219a9e6b50b86621744398a268b2a9e4ac6ffb48e79a83ad6da6d105",
            "pack-memory-consolidation": "2f168d1b1c14c201209196de4f810765c9c6a65b8c0494cc69308f78b99730af",
            "pack-personal-asr": "2149656709da87a45119b8fa5a8bb09eae214dd3abcc7ad51acc43ccefc4f48d",
            "pack-room-participation": "0b0467daac6a5b67d643553045da088f50a68fdd75be9147213d35bbf326c448",
            "pack-seat-attach": "97b12e37d49dcbb5eb740653a9832dada9f411956253f2bf78bf42d21b828b7e",
            "pack-seat-endpoint": "346f45b0f003068a12c5ba59035731e8b47c1cbe8547317cb5eae6728d77ea47",
            "pack-tagging": "8fcb99eaf6cf28105e445122815cd85f82716d656ff9a1b8a6918755c1e219fc",
            "pack-talk": "09f4cc535a8cde4dad37637131c2296e65db87e7007ddbd8a86808b7a2fe0240",
            "pack-typed-judgments": "394fe9d4318950c74fac54d2e0533c7d9b3079379c55320e0a9d997a5e070e52",
            "pack-notes": "1f97d42e7a9566f26cefa87a5330164dab5f23314a78f2f63952679efad9d051",
            "pack-model-routing": "5f8780700a9ab2ac916921c9d018d25e47cfddbd3b9768dfb283f5bf5a7d73c8",
            "pack-experiment-loop": "bffbbb0bc36ee176db5165377cbdb662cec4cdd47105e93bf2937029165a4fa3",
            "pack-sandbox-runner": "ebbf8a113954527d55106b170bce108549f9119ed39f9a46c71311943fb3342f",
            "pack-vault-federation": "33013a364451b4e31b1d32abed94c1f5fe7b3b13eb1d81993637a02c9547f073",
        },
    ),
    "f1b45111c68efd5b50a60290bf23790312802eb78aa7ce1887e6dfe5eccceffa": Graph(
        "55dffe2",
        "22a836b8d64c7d4bd948e8cbc23b925279d88ffac8e183f085206fc53e614862",
        {
            "pack-agent-definitions": "421b266fff4c00ba77fd1b8f4bdf28ec5f1bf26e5c82eccd98da0b124f0c1546",
            "pack-claim-extraction": "5c4da1fcde1f43a003cb350931f6003bd5fbf257b8735926e5ee04e27ea2636f",
            "pack-context-board": "f787520b87605b2476b348262af7efe8564eb931ff6b4c44e75ffcb4b88fe0dc",
            "pack-context-folding": "ca3b046f0854025c1d76821583dab3f9fda8b358deeaa64cbf1294333685b998",
            "pack-experiment-loop": "5ddbe240a710850d9cc842e0084830f6db9ab0280cbba2e5dd1112a6f381850c",
            "pack-grant-slate": "222d17504684e7b2381b3c082f05943cf5a11404b24692f049af2b6fac71eeb0",
            "pack-lane-economy": "2cb7352a055da66a7cbec0ee2ba3b8cdff6c08b551d9ac274729ce942cbb8861",
            "pack-linux-scope": "801ccb01398c8ffabe0964708850dfa120fc3bdc24ffa9226e1aa5751153bcbd",
            "pack-memory-consolidation": "eb6f4b94b0a211b88a94244d0f1060d2c559ea4c062eb6e70d754559130e7710",
            "pack-model-routing": "702894f6f4a2fcaeb5db9838af461e8dbc2cc608bae53f4a2f636a43587dd3da",
            "pack-notes": "9b41bc7bf1c1bb5dd902cd3a1e4a77b127674dc6c3ff26da21a47f955c14f744",
            "pack-personal-asr": "a5189a103050bddf5b8f92f81d58486ae7bec1fee6c900032739228cde8470b6",
            "pack-room-participation": "8da4f6e29b81ab9d0a3bd1dc989fa8a6256e69b840ece8fbb0f8666ea5992c6d",
            "pack-sandbox-runner": "63b5779625df5feeb922b09fb09f246e0c5140dcc529236140cbba9ddf87473f",
            "pack-seat-attach": "95f76068b5e48a6de59ae0adfeb3a6e12ada874dc37466bb4a7cfa6f9ed653aa",
            "pack-seat-endpoint": "e8325f2d03dc6443462a167a3b03269568f240b4a34c46a2057b5ceda04490ca",
            "pack-talk": "5237e696e10153d3c188d5bc01b8c40ccd7f543b9c3500563f8c90f721785098",
            "pack-typed-judgments": "37eb90157462f3c27e7539c8cda1f45ed46dc70df346167d035e8425d6870ee5",
            "pack-vault-federation": "180995c02c75bb3562ecf107c5b33482f4979b13eecc803ffe8b7e56173e0f6f",
        },
        member_count=113,
    ),
}


# The explicit core-gate tests at e1203f6 change one workspace manifest.
# The lockfile and all 19 allowed edits are identical to those at 55dffe2.
# Keep REVIEWED as the original mapping for old target paths and state.
GATE_LOCK = "f1b45111c68efd5b50a60290bf23790312802eb78aa7ce1887e6dfe5eccceffa"
GATE_GRAPH = REVIEWED[GATE_LOCK]._replace(
    example="e1203f6",
    members="29087f1f1635a56d4a4816381789c92c45e096221be9cd2a10f195c25dab1401",
)
# Each entry is an offline review of an exact workspace. Accept the whole
# 16-package batch only. The root, full lock, member manifests, original
# and derived selected manifests, all individual edits and final lock
# must agree. No marker in an input checkout can approve a new graph.
class LeanGraph(NamedTuple):
    root: str
    reduced: str
    graph: Graph


LEAN_ONLY = {
    "d1e5e5b997432c531f33b731d0c69a4d8cf15128fab02cd0856c2bff5e7b302e": LeanGraph(
        "753761c08ff35af140e98bdaffcf8bd0a99642e6f94bce2d17e565b9ecc4870c",
        "bdcbb1c0bfb8d547c9ab8c7842b85a047338777a9443ceeecb570bbbd8f3c451",
        Graph(
            "012a0f1",
            "fb8c86bd9e8854d233823c1041f92a488251740ca64c9facfb46f16ddb18496f",
            {
                "pack-agent-definitions": "3108b1d810b2ec5b1cbb11165c94c19d05c2ee3ae0be307e1073d29649d04851",
                "pack-claim-extraction": "afbbb5a2988d953ab016b1ef1b4e8e8b42103bbd3fe5f99580f545c9dace0b54",
                "pack-context-board": "40bf4760319af38aa21c7ccd465e9a88c112f39252a581e307dd646c4caa3b71",
                "pack-context-folding": "d4d7dd3d6ac02d6409fae45661a70084c8e5e73ba0bed80f3af05931e4f8a867",
                "pack-experiment-loop": "8bd5b4d18846047a0ce7c292413478b32f5ff9191098061fdd694577a74440cf",
                "pack-grant-slate": "3b8fd69d75c519333d45fecc11b0f0c67e1b693454dd1487a1c928844efb6eff",
                "pack-lane-economy": "038368b38b673d7f32ff587579da2a4c59b3cb82647f87f12796b7994bf013b5",
                "pack-linux-scope": "7faf67d09e88aafc0ab18407e49cbf96ebfd3a0764797189e36290f203f8fda2",
                "pack-memory-consolidation": "9e1d1480e140786740bc1f32eb880ac1e2551b5adde1f0a95c04068bfbb2632f",
                "pack-model-routing": "84fa911789d23195a6e2f2b01fcccbd77300559f03964496889ffa3d9babc3be",
                "pack-personal-asr": "1c62e49574b4103d267e91bfdaaf81780c407dafe2e0ba3378a403fa5019da02",
                "pack-sandbox-runner": "ff03ac2a28193152cf2ce1957f435b8eeec4f97ed0833a17e54047f5be483a2d",
                "pack-seat-attach": "4a3c8b6a1ba6c6496276162726b43b32e5a4b9753dc18c2b13647be27acf19b0",
                "pack-seat-endpoint": "72c69869f61c3a6a8e3ed679cce0cd155fdb4ebbc2aa657bdf1e6adece64ad9e",
                "pack-talk": "ce258d5ecbe4de78a2610366ccd347759814066f71db59aa2aae5fe2f9b9bede",
                "pack-vault-federation": "6cd673b4c8230df20d201f06fd1fa4e65c5b7fc3766f0df051c99566ee16dc1f",
            },
            member_count=119,
            manifests=REVIEWED[TRANSPORT_LOCK].manifests,
        ),
    ),
    "c8b05768821b2e5bafb4db26b29b01a1ff905e9f1d74f56002fe49dbb651e68c": LeanGraph(
        "4fb3a419fd6d505f5d857ac6ebf99377f2943b6015c0094a7b574c977e7c07aa",
        "e50f07cca2a4cb65e60e314a4ee8e18506c548566b5e9dbe1d8236a4860a336a",
        Graph(
            "012a0f1-four",
            "af2aacdded0c89497749cfc2e681760962e34f2baac98ae255afce76e0e92921",
            {
                "pack-agent-definitions": "7782a97848cba144fd6b5187e434d05996e8dfb049cbc05270696acd05ebdafd",
                "pack-claim-extraction": "d5ef08f014f8fe4035f6b1490c6bedcb347292a72389e2fb0ccc2959592ca552",
                "pack-context-board": "03bdd7b6bf30ea8ba7360af3626481cb497b647d20376c0ba09a96bc1d38a92f",
                "pack-context-folding": "c2436d57a7969e177e93aabff63cd6d47db456835ec6a7eb5f612ea9e92e9484",
                "pack-experiment-loop": "234a016925b6605cbfaf594c7d1ce347775d32c12955918ad98ab9ce7c6450d8",
                "pack-grant-slate": "2e548939893b065088dea1b567af4f1d2418356a7e648f92f6a862ed853dfc71",
                "pack-lane-economy": "969fb828bad060be515a79930f7a4506f45523ff978ea345ad13d5d5f33ebef9",
                "pack-linux-scope": "bf3973288b376a267923cb69291f4e8d81c995f8d7b9c39869b31ecd0a9e2c70",
                "pack-memory-consolidation": "20f1bf8f4da26ea4c6c62dd5ee2d13d4a2e30b016cddce879d8258dccae6f870",
                "pack-model-routing": "2cba611c48cc74bbf5d8713f75cb71b46d402f670af2e9e89b3c226a9f694656",
                "pack-personal-asr": "d2083959f31ec32857b2ee6d0860366ce411a81b4a504e261f0c88a85e013e8c",
                "pack-sandbox-runner": "09e61c49ed78fc24d86c092553260d31b607c17261958e68c5abeedca869a40f",
                "pack-seat-attach": "da5adbd57e58d7fb751f985ec90a251b540a32777e98aba5d158536ffdaa3835",
                "pack-seat-endpoint": "49e3201e48cfb303d0f42dedffa7d4290fd28d9dbb13ff124365f317e5fa2e5d",
                "pack-talk": "db936c9f62441e15bbcbecdc3c5534088ebb4148720f78684b91a22b19432719",
                "pack-vault-federation": "3408401ccf232e1c36e72d22335956302beee265c22623fbd04f111c5e200e5d",
            },
            member_count=123,
            manifests=REVIEWED[TRANSPORT_LOCK].manifests,
        ),
    ),
    "2e22cf0a8ce7b9eb8eb73d50cbf26737285f16d80233da019c9359d94b93e6a3": LeanGraph(
        "562c7f115d9ed8680a11c7b2c18312932f72227ea438b7d3df60742f1c1329e1",
        "c4dcaf1166089c931396cf0e66d4b49b0d8fdab28a36cf295d425d55e1776ba7",
        Graph(
            "012a0f1-nine",
            "c794a37c2ba6e8e23b5ccbffd29faa756be012f898795827e11305558fe22957",
            {
                "pack-agent-definitions": "95df7da6f9af27940b83bfc1eecfa8778fe78925085ecb8a5cc230919d16ec3a",
                "pack-claim-extraction": "73d0b9286b58cb6214da14b2620300a1643f4d9572cfc8906f51ac817cba8fe1",
                "pack-context-board": "013968b77d4e506a4a6274e8b7f27de6e0373320d784efc86e5d100d054af971",
                "pack-context-folding": "9522ecfbb103409ac45d7cfb2368852f44ef84c2ec9d904e093fee8e6777256a",
                "pack-experiment-loop": "8b2ee6a11064faddff8848c59f996e467c5ee01175b35984e9da341d57941631",
                "pack-grant-slate": "dd6a6f929946bd78717cb05c1b6cb3795acc65789b5eadac663047cf8cf2a21b",
                "pack-lane-economy": "84b5cd16a9d1ba8f3d74fc59a91bc181934c1f1f5fea101130ec00120da7294a",
                "pack-linux-scope": "9061ac10a1dda84d23c71a172746d5e60ab8dc9ce080f6f267fe17409e4209ad",
                "pack-memory-consolidation": "e3741193a100694ca4cec902d6a2b0e29be4af39c85ce3e35e4deca88829c3bc",
                "pack-model-routing": "75070f0a0913cb981804bd90f97bc1c9d72b5f3d92a94459cbaf9dd5eb4f979f",
                "pack-personal-asr": "8f382d1e6005ff911f990d6cfaf47c8a2482d7c2681b7da0d3e52f48eb6e7c7a",
                "pack-sandbox-runner": "860bf0af0d2ee7300fd10b1de78bc10c6de08d72622a0416c145a9da4db41362",
                "pack-seat-attach": "bf6b070db057a4cfaa5d64998ad1c924a2385d24fafeaec422c92f6327adbfc8",
                "pack-seat-endpoint": "5933b3bac062f7d95813d356bad41dfd4971bc1c530dfcec831530d14f5eac29",
                "pack-talk": "fa12a0e1d1b28427529a9870888d07214549ebfa9c0a85b54d3b3830f9f579b7",
                "pack-vault-federation": "a868902ff35fee726b7966d4a9b71f5b6a84ba5409871d986fed02d107ca8912",
            },
            member_count=128,
            manifests=REVIEWED[TRANSPORT_LOCK].manifests,
        ),
    ),
}
REVIEWED.update({lock: row.graph for lock, row in LEAN_ONLY.items()})


REVIEWED_PAIRS = {(lock, graph.members): graph for lock, graph in REVIEWED.items()}
REVIEWED_PAIRS[GATE_LOCK, GATE_GRAPH.members] = GATE_GRAPH


# Node's new core-checkin dependency changed the complete inventory while
# leaving each approved local dependency and lock edit intact. Add a second
# exact inventory for each reviewed root and lock. Do not change the
# original pairs, their selection policy, or their private cache paths.
FOCUSED_GRAPHS = {}
for _lock, _label, _members in (
    ("d1e5e5b997432c531f33b731d0c69a4d8cf15128fab02cd0856c2bff5e7b302e", "30fa4f0",
     "56c93e799ccce3acd9b0ff18eaaccd02ece5db697c27795dde0c5955499663de"),
    ("c8b05768821b2e5bafb4db26b29b01a1ff905e9f1d74f56002fe49dbb651e68c", "30fa4f0-four",
     "a64486e704e1b9e87f1371fa0eb8f7283e97b01fe89f1ba127f99cee10adf305"),
    ("2e22cf0a8ce7b9eb8eb73d50cbf26737285f16d80233da019c9359d94b93e6a3", "30fa4f0-nine",
     "4d64f113a871917b299712aee10928f1b694f85d721be8d12a59bfd8f028f60f"),
):
    FOCUSED_GRAPHS[_lock, _members] = LEAN_ONLY[_lock].graph._replace(example=_label, members=_members)
if FOCUSED_GRAPHS.keys() & REVIEWED_PAIRS.keys():
    raise ValueError("duplicate pack test inventory")
REVIEWED_PAIRS.update(FOCUSED_GRAPHS)
FOCUSED_MEMBERS = frozenset(members for _, members in FOCUSED_GRAPHS)


def focused_single(packages, lock_digest, graph):
    return (
        len(packages) == 1 and packages[0] in LEAN
        and FOCUSED_GRAPHS.get((lock_digest, graph.members)) == graph
    )


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(data):
    return hashlib.sha256(data).hexdigest()


# A closed five-input table for the rack graph. Each bit denotes a library.
# Index zero rejects an empty selection. Each occupied row bounds the final
# combined manifest transformation, including combinations of valid singles.
FIVE = (
    "pack-experiment-loop",
    "pack-model-routing",
    "pack-notes",
    "pack-sandbox-runner",
    "pack-vault-federation",
)
FIVE_LOCKS = (
    None,
    "f90f42bc7bc514235f62ccdf48125c4b52bc3a266e81bac5e12944b0582e189f",  # 00001
    "bf5fda9225d07c7f337478b9fd09e74b94df5318c06e8c9ea61fbd2256e82735",  # 00010
    "c3bc5b890c0be686aab7321e04b6f6e759162becdcabd9a22ad43df0329d9d68",  # 00011
    "449182cead7bb4e43030746ac8b4a24a1fcd3c09ab01508556961c8817b37abb",  # 00100
    "a9538682f377cb493153bae302d13c53151453645a5ce04daae4841bbdf8c509",  # 00101
    "b168fd94e1f1cce71db95214952d8a1af790000650aea87ab71a741d1b308b98",  # 00110
    "e26d846688bd63bb13d3bdde327aa1218ba4cb84fb99b600ed5c7bf5f2141d0a",  # 00111
    "5c1abb72863a1e917cfe22a16663dd993e51af3a1d6040b156c48400983b4d89",  # 01000
    "4e1a8b81b4fb73d6bc1c0be4ddc81fa785c68cc026649d1a092e9a99c5d3f1e7",  # 01001
    "3be0c2cb918df26a348ca880b775ddbdc26938963d46c3c9cd3b11e04feb06e6",  # 01010
    "66a4b938d556a461eba65255e848aaa1e729b4f3ee6f3cb957ca179b2aca8e43",  # 01011
    "0314edcad0c1ecb9fc88194075168bbede956244ed3138f68dc6a3c63c4161fa",  # 01100
    "cdf6532d79f12d4ed0c660661cb55ede249838cb26eb321118e56dbef5b3a612",  # 01101
    "26dbaa07966189d2d433117ca055187e6b5e9adc9ec799d54ce515d5a2e0878e",  # 01110
    "21b4d161c81b6dbdd134f60ed95bf3efda2ea5854d69106618c6c540dad534c4",  # 01111
    "c3769d2fe6af8c89f4d3af117bc7bb39cca57532f353a986dee566e9c486e4f7",  # 10000
    "577a25e7b8da38b24815aec25736a03277d472802d81a2178f04763ef78725af",  # 10001
    "dccbe75b1e6181c35d0c77804be175d28ea26dedfa984e081bd5f0fd2febaa7f",  # 10010
    "6522828d939d492f6a034ab7a832d88a4cfe63e676e857d65819889ecbeba82f",  # 10011
    "c343b0b1ab34dcdae9f5e9e028dba7a57e511a1b1e7507fb66f526f1d0606b06",  # 10100
    "d45a981ae75b8ca8bbb60ea4a98af4b99b38561564c5c9e3d9cbfea1e1bb22e3",  # 10101
    "e1f7fc7816e391d0ad0edfdf5369d51a1418e088c7bb7287c19cb37d076a0ff7",  # 10110
    "13d85786693203ebebbf3dce6f9540beb98e1ed6a17c5c5e212571f1b8d243b0",  # 10111
    "271ea521acbaa083785b887bf0e46df6a694ed538932bb581aacc6f93eeb03af",  # 11000
    "2533c6afb68e1ab0ffaecc709b985022cf7a69e6c6e1793e10a6ee7742711b1c",  # 11001
    "3617c8409e9236a086a6acc767a8f7b12adca56c9e6ffbdd57def33a4e080607",  # 11010
    "bda2bdaf061cb6465826cbfb57315ac044e9c59eab01418aac52e201fd05cc8d",  # 11011
    "479348607d39b5b60897bac8ede7ada737f414e57d339a1c49ce9d4ff32c2f86",  # 11100
    "0a30fdbed07da30b4ff68f4fc152a3b40658fbe5dfb76ca60eced081e804ff4c",  # 11101
    "e14f1f5339747fd903016ffcfb119478c3e54328a0bdcdcc3f08cd6438877bc2",  # 11110
    "06bc676265e8f3b53630268b5cde4154c2dcaa3a14a31cc8076b711dad55ac59",  # 11111
)


def five_mask(packages):
    if not packages or len(set(packages)) != len(packages) or not set(packages) <= set(FIVE):
        return None
    return sum(1 << FIVE.index(name) for name in packages)


def selection_check(packages, lock_digest, approved, edited):
    """Validate the final selection independently of individual manifest checks."""
    actual = digest(edited)
    if lock_digest in LEAN_ONLY:
        ref = LEAN_ONLY[lock_digest]
        focused = FOCUSED_GRAPHS.get((lock_digest, approved.members))
        if focused_single(packages, lock_digest, approved):
            require(actual == ref.graph.edited_locks[packages[0]], "unexpected focused package lock")
            return "single"
        require(approved in (ref.graph, focused) and set(packages) == set(LEAN)
                and len(packages) == len(LEAN), "only the exact lean group is reviewed")
        require(actual == ref.reduced, "unexpected lean group lock")
        return "lean"
    if set(packages) == set(LEAN):
        require(lock_digest == TRANSPORT_LOCK, "lean requires the reviewed 61e7705 / 9ad5eb6 graph")
        require(actual == LEAN_LOCK, "unexpected lean group lock")
        return "lean"
    if set(packages) == set(MAIN):
        require(actual == MAIN_LOCKS[lock_digest], "unexpected group lock")
        return "main"
    if set(packages) == set(LIGHT):
        require(actual == LIGHT_LOCKS[lock_digest], "unexpected light group lock")
        return "light"
    if lock_digest == TRANSPORT_LOCK and (mask := five_mask(packages)) is not None:
        require(actual == FIVE_LOCKS[mask], f"unexpected combined lock for selection {mask:#07b}")
        return "five"
    if len(packages) == 1:
        require(actual == approved.edited_locks[packages[0]], "unexpected selected lock")
        return "single"
    # Earlier reviewed five-pack graphs keep their individual checks.
    require(five_mask(packages) is not None, "unsupported combination")
    return "disjoint"


def unit_receipt(root, packages, lock_digest, graph, files):
    """Report what the private unit view removed. This is not a test result."""
    mode = selection_check(packages, lock_digest, graph, files["Cargo.lock"])
    removed = {}
    for name in sorted(packages):
        key = f"packs/{name}/Cargo.toml"
        raw = (root / key).read_bytes()
        require(digest(raw) == graph.manifest_pair(name)[0], f"changed input {key}")
        source = tomllib.loads(raw.decode())
        unit = tomllib.loads(files[key].decode())
        omitted = source["dev-dependencies"].keys() - unit["dev-dependencies"].keys()
        removed[name] = sorted(omitted)
    result = {
        "checked_by": mode,
        "omitted_dev_dependencies": removed,
        "active_local_members": sorted(active_members(root, packages)),
        "integration_tests": False,
        "test_results": False,
    }
    if mode == "five":
        result.update(selection_mask=five_mask(packages), bit_order=list(FIVE))
    return result


def unit_edits(package, manifest, lock, graph):
    """Verify each edit against its two output pins before combining disjoint lock blocks."""
    original = tomllib.loads(manifest.decode())
    require(original["package"]["name"] == package, "wrong manifest")
    keep = KEEP_DEV.get(package, ("proptest",))
    dev = original["dev-dependencies"]
    require(set(keep) <= dev.keys() and "proofs-host" in dev, f"unexpected dev entries for {package}")
    header, rest = manifest.split(b"[dev-dependencies]", 1)
    switches = {"autotests": False, "autoexamples": False, "autobenches": False, "autobins": False}
    header = header.replace(b"[package]", b"[package]" + b"".join(f"\n{k} = false".encode() for k in switches))
    if package in PACKAGES:
        header, rest = manifest.split(b"[dev-dependencies]", 1)
        header = header.split(b"# The pack's tests:", 1)[0].replace(
            b"[package]",
            b"[package]\nautotests = false\nautoexamples = false\nautobenches = false\nautobins = false",
        )
        _, kept = rest.split(b"[[test]]", 1)[0].split(b"proptest = ", 1)
        unit = (
            header
            + f"# Disposable experiment for cargo test -p {package} --lib only.\n".encode()
            + b"[dev-dependencies]\nproptest = "
            + kept
            + b"\n[lib]\ndoctest = false\n"
        )
    else:
        kept = b"".join(
            line
            for line in rest.split(b"[[test]]", 1)[0].splitlines(True)
            if line.split(b"=", 1)[0].strip().decode() in keep
        )
        unit = header + b"[dev-dependencies]\n" + kept + b"\n[lib]\ndoctest = false\n"
    expected = dict(original)
    expected.pop("test", None)
    expected["package"] = {**original["package"], **switches}
    expected["dev-dependencies"] = {k: dev[k] for k in keep}
    expected["lib"] = {"doctest": False}
    require(tomllib.loads(unit.decode()) == expected, f"incorrect generated manifest for {package}")
    remove = dev.keys() - set(keep)
    marker = f'\nname = "{package}"\n'.encode()
    before, block = lock.split(marker)
    block, after = block.split(b"[[package]]", 1)
    drop = {f' "{name}",\n'.encode() for name in remove}
    lines = block.splitlines(True)
    require(all(lines.count(item) == 1 for item in drop), f"unexpected lock entry for {package}")
    edited = b"".join(line for line in lines if line not in drop)
    single = before + marker + edited + b"[[package]]" + after
    input_hash, output_hash = graph.manifest_pair(package)
    require(
        digest(manifest) == input_hash
        and digest(unit) == output_hash
        and digest(single) == graph.edited_locks[package],
        f"unexpected dependency changes for {package}",
    )
    return unit, marker + block, marker + edited


def inputs(root, packages=DEFAULT):
    return checked_inputs(root, packages)[:2]


def checked_inputs(root, packages):
    """Keep the three-value interface used by earlier lab checks."""
    return checked_graph_inputs(root, packages)[:3]


def checked_graph_inputs(root, packages):
    """Pin all workspace manifests and reproduce the selected edits in memory."""
    require(valid_selection(packages), "unsupported unit package selection")
    # The root manifest pin depends on the full lock. Match them together below.
    pins = {**PINS, "Cargo.toml": None, "Cargo.lock": None}
    for name in packages:
        # Verify the pair in unit_edits after matching the full lock + graph.
        pins[f"packs/{name}/Cargo.toml"] = None
    files = {}
    for name, pin in pins.items():
        path = root / name
        require(path.resolve(strict=True) == path and path.is_file(), f"unsafe input {name}")
        files[name] = path.read_bytes()
        if name == "Cargo.toml":
            known_roots = {PINS[name], *(entry.root for entry in LEAN_ONLY.values())}
            require(digest(files[name]) in known_roots, "wrong Oneiron revision or modified Cargo.toml")
        elif pin is not None:
            require(digest(files[name]) == pin, f"wrong Oneiron revision or modified {name}")
    lock_digest = digest(files["Cargo.lock"])
    extra = LEAN_ONLY.get(lock_digest)
    root_pin = extra.root if extra is not None else PINS["Cargo.toml"]
    require(digest(files["Cargo.toml"]) == root_pin, "wrong Oneiron revision or modified Cargo.toml")
    require(
        lock_digest in REVIEWED,
        "wrong Oneiron revision or modified Cargo.lock. For another graph use "
        "cargo blink test --edit --locked -p PACK --lib.",
    )
    links = []
    manifests = []
    for group in GROUPS:
        folder = root / group
        require(folder.is_dir() and not folder.is_symlink(), f"unsafe member directory {folder}")
        if group != "packs":
            links.append(folder)
        members = [folder] if group == "workspace-hack" else sorted(folder.iterdir())
        for package in members:
            require(not package.is_symlink(), f"symlink in workspace members {package}")
            path = package / "Cargo.toml"
            if path.is_file():
                require(not path.is_symlink(), f"symlinked manifest {path}")
                manifests.append(path)
                if group == "packs" and package.name not in packages:
                    links.append(package)
    graph = hashlib.sha256()
    for path in sorted(manifests):
        graph.update(path.relative_to(root).as_posix().encode() + b"\0" + path.read_bytes() + b"\0")
    approved = REVIEWED_PAIRS.get((lock_digest, graph.hexdigest()))
    # Name a changed selected manifest before the more general inventory error.
    # A diagnostic fallback never authorizes an unknown pair.
    for name in packages:
        key = f"packs/{name}/Cargo.toml"
        expected, _ = (approved or REVIEWED[lock_digest]).manifest_pair(name)
        require(digest(files[key]) == expected, f"wrong Oneiron revision or modified {key}")
    require(
        approved is not None,
        "workspace package graph differs from the reviewed Cargo.lock. Use cargo blink test --edit --locked -p PACK --lib.",
    )
    if extra is not None and set(packages) != set(LEAN) and not focused_single(packages, lock_digest, approved):
        flags = " ".join(f"-p {name}" for name in packages)
        policy = (
            "Use one lean package or the complete group on this graph."
            if approved.members in FOCUSED_MEMBERS
            else "Only the full 16-package lean selection is reviewed on this graph."
        )
        raise ValueError(
            f"{policy} Keep your selection with cargo blink test --edit --locked --offline --lib {flags}"
        )
    require(
        set(packages) <= approved.edited_locks.keys(),
        "This graph requires proofs-host and core-vault for pack-tagging. "
        "Use --group lean on the 61e7705 or 9ad5eb6 graph, --group light on earlier graphs. "
        "For Tagging run cargo blink test --edit --locked --lib -p pack-tagging.",
    )
    shared = root / "packs/declaration_pin.rs"
    require(shared.is_file() and not shared.is_symlink(), f"unsafe input {shared}")
    links.append(shared)
    original = files["Cargo.lock"]
    for name in packages:
        pack = root / "packs" / name
        if not expanded(packages, members=approved.members):
            require(
                not os.path.lexists(pack / "proptest-regressions"),
                f"{name} has saved proptest cases. Use the ordinary workspace to replay them.",
            )
        if name == "pack-linux-scope" and (lock_digest == TRANSPORT_LOCK or extra is not None):
            require((pack / "PACK.md").is_file(), "pack-linux-scope needs PACK.md on this graph")
        for path in pack_inputs(pack):
            require(path.exists() and not path.is_symlink(), f"unsafe input {path}")
            links.append(path)
        manifest = f"packs/{name}/Cargo.toml"
        files[manifest], old, new = unit_edits(name, files[manifest], original, approved)
        require(files["Cargo.lock"].count(old) == 1, f"overlapping lock changes for {name}")
        files["Cargo.lock"] = files["Cargo.lock"].replace(old, new)
    selection_check(packages, lock_digest, approved, files["Cargo.lock"])
    return files, links, lock_digest, approved


def pack_inputs(folder):
    """Reviewed non-Rust files plus prior property cases, preserving their original relative paths."""
    result = [folder / "src"]
    # Older Linux Scope and Talk have no guide. A newer Linux Scope embeds
    # PACK.md through include_bytes!, so carry it whenever present, even
    # when a source-only edit leaves the workspace lock unchanged.
    guide = folder / "PACK.md"
    if folder.name not in ("pack-linux-scope", "pack-talk") or os.path.lexists(guide):
        require(guide.is_file() and not guide.is_symlink(), f"unsafe guide {guide}")
        result.append(guide)
    for item in ASSETS.get(folder.name, ()):
        path = folder / item
        require(path.resolve() == path, f"symlinked package asset {path}")
        result.append(path)
    saved = folder / "proptest-regressions"
    if os.path.lexists(saved):
        require(saved.is_dir() and not saved.is_symlink(), f"unsafe case directory {saved}")
        result.append(saved)
    return result


def active_members(root, packages):
    """Normal and build edges transitively, dev edges only at selected roots."""
    paths = {p.parent.name: p for group in GROUPS[:-1] for p in (root / group).glob("*/Cargo.toml")}
    paths["workspace-hack"] = root / "workspace-hack/Cargo.toml"
    active = {"workspace-hack"}
    pending = list(packages)
    while pending:
        name = pending.pop()
        if name in active:
            continue
        active.add(name)
        spec = tomllib.loads(paths[name].read_text())
        require(spec["package"]["name"] == name, f"unexpected package directory for {name}")
        edges = set(KEEP_DEV.get(name, ("proptest",))) if name in packages else set()
        for d in (spec, *spec.get("target", {}).values()):
            for k in ("dependencies", "build-dependencies"):
                edges.update(d.get(k, {}))
        pending.extend((edges & paths.keys()) - active)
    require(
        not any(k.startswith(("proofs-", "host-")) or k == "core-gate" for k in active), "host graph reached"
    )
    return {paths[key].parent.relative_to(root).as_posix() for key in active}


def descendants(paths):
    pending = list(paths)
    while pending:
        path = pending.pop()
        require(not path.is_symlink(), f"symlinked source {path}")
        if path.is_dir():
            pending.extend(path.iterdir())
        else:
            require(path.is_file(), f"missing input or special file {path}")
            yield path


def check_source_references(root, packages, lock_digest, files):
    """Conservative diagnostic for a changed import, not a Rust parser.

    A pinned Cargo graph alone cannot certify that a source edit still works
    without integration dev-dependencies. Never rewrite Rust or omit a test.
    A reported reference may be inactive. Use regular Cargo in that case.
    """
    if lock_digest != TRANSPORT_LOCK and lock_digest not in LEAN_ONLY:
        return
    missing = []
    for name in sorted(packages):
        key = f"packs/{name}/Cargo.toml"
        raw = (root / key).read_bytes()
        approved = REVIEWED[lock_digest].manifest_pair(name)
        require((digest(raw), digest(files[key])) == approved, f"changed input {key}")
        original = tomllib.loads(raw.decode())["dev-dependencies"]
        trimmed = tomllib.loads(files[key].decode())["dev-dependencies"]
        omitted = sorted(k.replace("-", "_") for k in original.keys() - trimmed.keys())
        removed = "|".join(re.escape(k) for k in omitted)
        pattern = re.compile(r"\b(?:" + removed + r")\b")
        found = None
        for src in sorted(descendants([root / "packs" / name / "src"])):
            if src.suffix != ".rs":
                continue
            text = src.read_text(encoding="utf-8")
            hit = pattern.search(text)
            if hit:
                line = text.count("\n", 0, hit.start()) + 1
                found = f"{src.relative_to(root)}:{line} mentions {hit.group()}"
                break
        if found:
            missing.append(found)
        elif name in HOST_TESTS:
            missing.append(f"{name} requires the ordinary host test graph")
    if missing:
        flags = " ".join(f"-p {name}" for name in packages)
        raise ValueError(
            "unit cannot omit a required dev-dependency. " + ", ".join(missing)
            + f". Keep the selection with cargo blink test --edit --locked --offline --lib {flags}"
        )


def cases(folder):
    base = folder / "proptest-regressions"
    if not os.path.lexists(base):
        return {}
    require(base.is_dir() and not base.is_symlink(), f"unsafe saved cases {base}")
    return {p.relative_to(base).as_posix(): digest(p.read_bytes()) for p in descendants([base])}


def snapshot(root, previous, packages=DEFAULT, *, members=None):
    """Keep each tree's most recent attempted build across changes in package selection."""
    strict = expanded(packages, members=members)
    if strict:
        members = active_members(root, packages)
    else:
        members = set(COMMON)
        for package in packages:
            members.update(f"packs/{name}" for name in (package, *PACKAGES[package].forms))
    trees = {"packs": [root / "packs/declaration_pin.rs"]}
    for member in sorted(members):
        folder = root / member
        src = folder / "src"
        require(
            src.is_dir() and not src.is_symlink() and (src / "lib.rs").is_file(),
            f"missing or symlinked source tree {src}",
        )
        require(not os.path.lexists(folder / "build.rs"), f"unexpected build script in {member}")
        paths = pack_inputs(folder) if folder.name.startswith("pack-") else [src]
        trees[member] = descendants(paths)
    current = {}
    for member, paths in trees.items():
        old = previous.get("trees", {}).get(member)
        current[member] = {}
        for path in paths:
            require(path.is_file() and not path.is_symlink(), f"unsafe input {path}")
            name = str(path.relative_to(root))
            fingerprint = digest(path.read_bytes())
            modified = path.stat().st_mtime_ns
            current[member][name] = [fingerprint, modified]
            if old:
                prior = old["sources"].get(name)
                # A failed build may have read only some changed inputs. Even
                # backdating those exact bytes later can hide an earlier error.
                same = prior and prior[0] == fingerprint
                require(
                    modified >= prior[1] if same else modified > old["completed_ns"],
                    f"stale timestamp on {name}. Update its timestamp or use a fresh target.",
                )
        if old:
            if strict:
                known = set(old["sources"])
                found = set(current[member])
            else:
                known = {name for name in old["sources"] if name.lower().endswith(".rs")}
                found = {name for name in current[member] if name.lower().endswith(".rs")}
            # A new module can conflict with an old one without changing any prior dep-info input.
            require(known == found, f"input file names changed under {member}. Use a fresh target.")
    return current


def capture(env, *cmd):
    return subprocess.check_output(cmd, env=env, text=True).strip()


def metadata(env, manifest):
    return json.loads(
        capture(
            env,
            env.get("CARGO", "cargo"),
            "metadata",
            "--format-version=1",
            "--locked",
            "--offline",
            "--no-deps",
            "--manifest-path",
            str(manifest),
        )
    )


def check_selection(env, root, view, selected=DEFAULT, *, members=None):
    """--tests must enable one harness per pack. workspace-hack contributes features only."""
    meta = metadata(env, view / "Cargo.toml")
    lock = digest((root / "Cargo.lock").read_bytes())
    graph = REVIEWED[lock] if members is None else REVIEWED_PAIRS[lock, members]
    require(
        Path(meta["workspace_root"]) == view
        and len(meta["workspace_members"]) == graph.member_count
        and Path(meta["target_directory"]) == Path(env["CARGO_TARGET_DIR"]),
        "wrong workspace or Cargo target",
    )
    packages = {p["name"]: p for p in meta["packages"]}
    for name in (*selected, "workspace-hack"):
        test = name != "workspace-hack"
        folder = f"packs/{name}" if test else name
        targets = packages[name]["targets"]
        require(len(targets) == 1, f"unexpected target count for {name}")
        entry = targets[0]
        require(
            entry["kind"] == ["lib"]
            and entry["name"] == name.replace("-", "_")
            and entry["test"] is test
            and entry["doctest"] is False
            and Path(entry["src_path"]).resolve(strict=True)
            == (view if test and expanded(selected, members=members) else root) / folder / "src/lib.rs",
            f"unexpected library or test selection for {name}",
        )


def target_root(root, env):
    path = env.get("CARGO_TARGET_DIR") or env.get("CARGO_BUILD_TARGET_DIR")
    if not path:
        meta = metadata(env, root / "Cargo.toml")
        require(Path(meta["workspace_root"]) == root, "run from the real Oneiron workspace root")
        path = meta["target_directory"]
    target = Path(os.path.abspath(root / path))
    require(target.resolve() == target, "use a physical Cargo target path without symlinks")
    require(
        target != root
        and target not in root.parents
        and LAB not in target.parts
        and "blink-notes-unit" not in target.parts
        and not any(target.is_relative_to(root / part) for part in (*GROUPS, ".git", ".cargo")),
        "recursive or unsafe Cargo target directory",
    )
    return target


def private(path):
    path.mkdir(mode=0o700, exist_ok=True)
    info = path.lstat()
    require(
        stat.S_ISDIR(info.st_mode) and info.st_uid == os.getuid() and not info.st_mode & 0o077,
        f"expected a private directory owned by this user at {path}",
    )


def checkout_key(root):
    info = root.stat()
    return digest(os.fsencode(root) + f"\0{info.st_dev}\0{info.st_ino}".encode())


@contextmanager
def reserve(lab, root, lock_digest=ORIGINAL, *, members=None):
    """The directory itself is the advisory lock. Never reuse another checkout's cache."""
    original_members = REVIEWED[lock_digest].members
    if members is None:
        members = original_members
    require((lock_digest, members) in REVIEWED_PAIRS, "unreviewed dependency graph")
    private(lab)
    fd = os.open(lab, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        require(not os.path.lexists(lab / "view"), f"existing view at {lab / 'view'} left untouched")
        require(not os.path.lexists(lab / "state.new"), "unfinished build. Use a fresh Cargo target.")
        state = lab / "state.json"
        owner = checkout_key(root)
        if os.path.lexists(state):
            data = state.lstat()
            require(stat.S_ISREG(data.st_mode) and data.st_nlink == 1, "unsafe lab state")
            previous = json.loads(state.read_bytes())
            require(
                isinstance(previous, dict) and previous.get("checkout") == owner,
                "this target belongs to another checkout. Use a fresh Cargo target.",
            )
            # Only the pre-0.2.5 graph had state without a recorded lock.
            require(
                previous.get("lock_sha256", ORIGINAL) == lock_digest
                and previous.get("members_sha256", original_members) == members,
                "this target belongs to another dependency graph. Use a fresh Cargo target.",
            )
        else:
            require(not any(lab.iterdir()), "unrecognized files in pack lab")
            previous = {"checkout": owner, "lock_sha256": lock_digest}
            if members != original_members:
                previous["members_sha256"] = members
            with state.open("x") as out:
                json.dump(previous, out)
        for subdir in ("target", "build"):
            private(lab / subdir)
        yield previous
    finally:
        os.close(fd)


def compare_copies(original, copy):
    """A selected package has no source symlinks, including its saved cases."""

    def inventory(directory):
        return {
            p.relative_to(directory): (digest(p.read_bytes()), p.stat().st_mtime_ns)
            for p in descendants(pack_inputs(directory))
        }

    require(inventory(original) == inventory(copy), f"source copy differs for {original.name}")


@contextmanager
def workspace(view, root, files, links, packages=DEFAULT, *, members=None):
    strict = expanded(packages, members=members)
    baseline = {name: cases(root / "packs" / name) for name in packages}
    backups = {name: view.parent / f"{name}-proptest-regressions" for name in packages}
    for path in backups.values():
        require(not os.path.lexists(path), f"review saved proptest failures at {path} before rerunning")
    view.mkdir(mode=0o700)
    created = view.lstat()
    try:
        for name in packages:
            (view / "packs" / name).mkdir(parents=True)
        for name, data in files.items():
            with (view / name).open("xb") as out:
                out.write(data)
        for path in links:
            relative = path.relative_to(root)
            destination = view / relative
            if (
                strict
                and len(relative.parts) >= 3
                and relative.parts[0] == "packs"
                and relative.parts[1] in packages
            ):
                destination.parent.mkdir(parents=True, exist_ok=True)
                # Keep regression writes in the temporary tree even for tests deriving paths from file!().
                if path.is_dir():
                    shutil.copytree(path, destination)
                else:
                    shutil.copy2(path, destination)
            else:
                destination.symlink_to(path)
        if strict:
            for name in packages:
                compare_copies(root / "packs" / name, view / "packs" / name)
        yield
        if strict:
            for name in packages:
                compare_copies(root / "packs" / name, view / "packs" / name)
    finally:
        require(os.path.samestat(created, view.lstat()), f"view replaced at {view}, refusing cleanup")
        retained = False
        for name, backup in backups.items():
            saved = view / "packs" / name / "proptest-regressions"
            if cases(saved.parent) == baseline[name]:
                continue
            retained = True
            if os.path.lexists(saved):
                require(
                    saved.resolve(strict=True) == saved and saved.is_dir() and not os.path.lexists(backup),
                    f"unsafe proptest path at {saved}. Refusing cleanup.",
                )
                saved.rename(backup)
                print(f"Preserved new proptest cases at {backup}", file=sys.stderr)
        shutil.rmtree(view)
        if retained and sys.exc_info()[0] is None:
            raise ValueError("new proptest cases were saved or changed. Review them in the ordinary workspace.")


def command(args, view, entry):
    cmd = [
        *entry,
        "test",
        "--edit",
        "--locked",
        "--offline",
        "--manifest-path",
        str(view / "Cargo.toml"),
        *(arg for name in args.package for arg in ("-p", name)),
        "-p",
        "workspace-hack",
        "--tests",
    ]
    if args.j:
        cmd.extend(["-j", str(args.j)])
    if args.plan:
        cmd.append("--plan")
    if args.no_run:
        cmd.append("--no-run")
    if args.json:
        cmd.append("--message-format=json-render-diagnostics")
    harness = []
    if args.list:
        harness.append("--list")
    if args.test_threads:
        harness.append(f"--test-threads={args.test_threads}")
    if args.filter:
        harness.append(args.filter)
    if harness:
        cmd.extend(["--", *harness])
    return cmd


def invoke(args, cmd, env):
    """Forward the original output and count successful libtest summaries."""
    if args.no_run or args.list:
        return subprocess.run(cmd, env=env, check=False), None
    passed = []
    with subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE) as child:
        for line in child.stdout:
            sys.stdout.buffer.write(line)
            match = re.match(rb"^test result: ok\. (\d+) passed;", line)
            if match:
                passed.append(int(match[1]))
        sys.stdout.buffer.flush()
    return subprocess.CompletedProcess(cmd, child.returncode), passed


def lab_key(root, packages, lock_digest, graph):
    # Keep a warm 0.2.4 target on the original graph. Other graphs get private
    # directories even when a checkout switches revisions in place.
    key = checkout_key(root)[:20]
    if lock_digest != ORIGINAL:
        key += "-" + lock_digest
    if graph.members != REVIEWED[lock_digest].members:
        key += "-" + graph.members
    if expanded(packages, members=graph.members):
        # A group can build a library both as a dependency and as a test root.
        # Keep its changes to the manifest separate from standalone selections.
        if set(packages) == set(LEAN):
            key += "-lean-v2"
        elif set(packages) == set(LIGHT):
            key += "-light-v1"
        else:
            key += "-main-v1" if len(packages) > 1 else "-single-v1"
    return key


def run(args, blink):
    root = Path.cwd()
    require((root / "Cargo.toml").is_file(), "missing Cargo.toml. Run from the Oneiron workspace root.")
    files, links, lock_digest, graph = checked_graph_inputs(root, args.package)
    check_source_references(root, args.package, lock_digest, files)
    env = dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0")
    cargo = env.get("CARGO", "cargo")
    compiler = env.get("RUSTC") or env.get("CARGO_BUILD_RUSTC") or "rustc"
    rustc = shutil.which(compiler)
    require(rustc is not None, f"could not locate {compiler}")
    # Keep the rustup proxy name intact. Resolving its symlink can invoke rustup itself.
    env["RUSTC"] = os.path.abspath(rustc)
    require(
        capture(env, cargo, "--version") == "cargo 1.96.1 (356927216 2026-06-26)",
        "expected pinned Cargo 1.96.1",
    )
    require(
        capture(env, env["RUSTC"], "--version") == "rustc 1.96.1 (31fca3adb 2026-06-26)",
        "expected pinned rustc 1.96.1",
    )
    strict = expanded(args.package, members=graph.members)
    if strict:
        require(
            platform.system() == "Linux"
            and platform.machine() == "x86_64"
            and "host: x86_64-unknown-linux-gnu" in capture(env, env["RUSTC"], "-vV").splitlines(),
            "expanded pack selections require native x86-64 GNU/Linux",
        )
    base = target_root(root, env)
    base.mkdir(parents=True, exist_ok=True)
    private(base / LAB)
    key = lab_key(root, args.package, lock_digest, graph)
    lab = base / LAB / key
    target, build, view = lab / "target", lab / "build", lab / "view"
    env.update(
        CARGO_TARGET_DIR=str(target), CARGO_BUILD_TARGET_DIR=str(target), CARGO_BUILD_BUILD_DIR=str(build)
    )
    print(
        "Experimental pack unit tests use a smaller dependency graph with workspace-hack "
        "for feature alignment. Uses verified rustc 1.96.1. Run ordinary integration tests separately.",
        file=sys.stderr,
    )
    with reserve(lab, root, lock_digest, members=graph.members) as previous:
        previous["lock_sha256"] = lock_digest
        sources = snapshot(root, previous, args.package, members=graph.members)
        with workspace(view, root, files, links, args.package, members=graph.members):
            check_selection(env, root, view, args.package, members=graph.members)
            cmd = command(args, view, [blink] if blink else [cargo, "blink"])
            if args.plan or strict:
                preview = list(cmd)
                if not args.plan:
                    preview.insert(preview.index("--") if "--" in preview else len(preview), "--plan")
                plan = json.loads(capture(env, *preview))
                require(
                    plan.get("mode") == "test"
                    and plan.get("profile") == "blink"
                    and plan.get("production") is False,
                    "unexpected Blink plan",
                )
                if strict:
                    require(
                        plan.get("output_dir") == str(target / "blink"),
                        "cannot verify native test target. Use the ordinary workspace",
                    )
            if args.plan:
                plan["unit_lab"] = {
                    "graph_example": graph.example,
                    "members_sha256": graph.members,
                    "root_manifest_sha256": digest(files["Cargo.toml"]),
                    "member_count": graph.member_count,
                    "unit_lock_sha256": digest(files["Cargo.lock"]),
                    "selection": unit_receipt(root, args.package, lock_digest, graph, files),
                    "lock_sha256": lock_digest,
                    "root": str(root),
                    "target": str(target),
                    "build": str(build),
                    "view": str(view),
                }
                if blink:
                    plan.update(
                        mode="unit",
                        command="unit",
                        coverage="library-unit-tests-only",
                        packages=args.package,
                        experimental=True,
                    )
                print(json.dumps(plan, sort_keys=True))
                return
            # Even a failing build can leave compiled dependencies behind. Commit its
            # input hashes too. An interrupted or inconsistent attempt blocks reuse.
            pending = lab / "state.new"
            with pending.open("x") as out:
                result, passed = invoke(args, cmd, env)
                completed = time.time_ns()
                require(
                    checked_graph_inputs(root, args.package) == (files, links, lock_digest, graph)
                    and snapshot(root, {}, args.package, members=graph.members) == sources,
                    "source changed during the run. Discard these results and use a fresh target.",
                )
                trees = previous.setdefault("trees", {})
                for member, hashes in sources.items():
                    trees[member] = {"sources": hashes, "completed_ns": completed}
                json.dump(previous, out)
        # Publish the next state only after the private view passed cleanup.
        pending.replace(lab / "state.json")
        result.check_returncode()
        if passed is not None:
            require(
                len(passed) == len(args.package) and sum(passed) and (args.filter or all(passed)),
                "expected one result per selected library and at least one passing test",
            )


def positive(value):
    if not value.isascii() or not value.isdecimal() or not 0 < int(value) <= 2147483647:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return int(value)


class Once(argparse.Action):
    def __call__(self, parser, namespace, values, option_string=None):
        if getattr(namespace, self.dest) is not None:
            parser.error(f"pass {option_string} once")
        setattr(namespace, self.dest, values)


def main(blink=None):
    parser = argparse.ArgumentParser(
        prog="cargo blink unit" if blink else None,
        description=__doc__,
        allow_abbrev=False,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="Original five (any subset, also included in light and main)\n"
        + "\n".join("  " + name for name in PACKAGES)
        + "\nLean group (30fa4f0 also allows one of these at a time)\n"
        + "\n".join("  " + name for name in LEAN)
        + "\nLinux additions (one at a time, also included in light and main)\n"
        + "\n".join("  " + name for name in ADDITIONAL if name != "pack-tagging")
        + "\nLinux on a222ad0 and f048650 only (alone or in main)\n  pack-tagging",
    )
    help_pack = "select one pack or repeat for a subset of the original five"
    selection = parser.add_mutually_exclusive_group(required=bool(blink))
    selection.add_argument(
        "--group", choices=["lean", "light", "main"], action=Once,
        help="lean runs 16 libraries on reviewed 61e7705, 9ad5eb6, 012a0f1 and 30fa4f0 graphs. light and main need earlier graphs",
    )
    selection.add_argument(
        "-p",
        "--package",
        action="append",
        choices=SUPPORTED,
        metavar="PACK",
        help=help_pack if blink else help_pack + " (default pack-notes)",
    )
    parser.add_argument("-j", "--jobs", dest="j", type=positive, action=Once, metavar="N", help="build jobs")
    parser.add_argument("--test-threads", type=positive, action=Once, metavar="N", help="test threads")
    parser.add_argument("--no-run", action="store_true", help="build test harnesses only")
    parser.add_argument("--list", action="store_true", help="list matching tests")
    parser.add_argument("--plan", action="store_true", help="show JSON plan and temporary paths, no build")
    parser.add_argument("--json", action="store_true", help="request Cargo JSON build events with --no-run")
    parser.add_argument("--filter", action=Once, metavar="VALUE", help="test name substring")
    args = parser.parse_args()
    args.package = {"main": MAIN, "light": LIGHT, "lean": LEAN}.get(args.group, args.package or DEFAULT)
    if len(set(args.package)) != len(args.package):
        parser.error("select each package once")
    if not valid_selection(args.package):
        parser.error(
            "select one pack, a compatible subset of the original five, --group lean, --group light, or --group main. For another combination use cargo blink test --edit --lib --locked with -p"
        )
    if args.filter is not None and (not args.filter.strip() or args.filter.lstrip().startswith("-")):
        parser.error("--filter requires a nonempty test name substring")
    if args.no_run and (args.filter or args.test_threads or args.list):
        parser.error("--no-run cannot take test harness options")
    if args.list and args.test_threads:
        parser.error("--list cannot take --test-threads")
    if blink and args.json and not args.no_run:
        parser.error("--json requires --no-run. Use --plan alone for a JSON plan.")
    try:
        run(args, blink)
    except subprocess.CalledProcessError as error:
        return error.returncode if error.returncode > 0 else 128 - error.returncode
    except (OSError, ValueError, KeyError, RuntimeError) as error:
        parser.exit(1, f"{parser.prog}: {error}\n")
    except KeyboardInterrupt:
        return 130
    return 0


if __name__ == "__main__":
    # Blink embeds this file with python3 -I -B -c and supplies its absolute
    # executable path before the user's options. The standalone script uses Cargo.
    sys.exit(main(sys.argv.pop(1) if sys.argv[0] == "-c" else None))
