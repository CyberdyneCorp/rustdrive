#!/usr/bin/env python3
"""Fails when plaintext can reach IPFS or Arweave outside the confirmed publish path (phase 6,
decision C27).

Pins and full archives carry stored ciphertext only: the IPFS and Arweave ports take a
`CiphertextStream`/`CiphertextSource`, built from `BlobStore::get`. Plaintext leaves Rustdrive
only through a site publish, after a redeemed `site.publish` confirmation. This script keeps
the decrypting reader and the plaintext carriers out of every other publishing file:

- Under `crates/application/src/usecases/{ipfs,arweave,sites,anchoring,credits}/` and the
  `ipfs-kubo` and `arweave` adapters, no file may reference the decrypting reader
  (`content::read`, `read_range`, `read_plan`, `PlainStream`, `staged_blob`, the download use
  cases, a `Dek`), except:
  - `usecases/sites/build.rs`, the `site.build` job, which publishes a redeemed snapshot;
  - `usecases/sites/serve.rs`, which streams a published snapshot for the `sites` role;
  - `usecases/arweave/anchor_file.rs`, which hashes the plaintext for an anchor-only proof.
- Only `usecases/sites/build.rs` may implement `PlaintextSource` or build the plaintext
  carriers `ItemData::Plaintext` and `DirectoryEntry` in those use cases.

Comments are ignored. Usage: scripts/check_plaintext_boundary.py [--root <repo>]
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

USECASES = "crates/application/src/usecases"
SCOPES = [
    f"{USECASES}/ipfs",
    f"{USECASES}/arweave",
    f"{USECASES}/sites",
    f"{USECASES}/anchoring",
    f"{USECASES}/credits",
    "crates/adapters/ipfs-kubo",
    "crates/adapters/arweave",
]
READER_ALLOWED = {
    f"{USECASES}/sites/build.rs",
    f"{USECASES}/sites/serve.rs",
    f"{USECASES}/arweave/anchor_file.rs",
}
CARRIER_ALLOWED = {f"{USECASES}/sites/build.rs"}
# The adapters receive the carriers and must match on them; only use cases may not build them.
CARRIER_SCOPES = [s for s in SCOPES if s.startswith(USECASES)]

READER = re.compile(
    r"content::read\b|\bread_range\b|\bread_plan\b|\bPlainStream\b|\bstaged_blob\b"
    r"|usecases::download\b|super::download\b|\bDek\b"
)
CARRIER = re.compile(r"\bimpl\b[^{;]*\bPlaintextSource\b|ItemData::Plaintext\b|\bDirectoryEntry\b")


# Literals come first so a `//` inside one (a URL) is not taken for a comment.
TOKEN = re.compile(
    r'\bb?r(#*)"[\s\S]*?"\1'  # raw string
    r'|b?"(?:\\.|[^"\\])*"'  # string
    r"|b?'(?:\\.|[^\\'\n])'"  # char, so '"' does not open a string
    r"|//[^\n]*|/\*[\s\S]*?\*/"  # comments
)


def code_only(text: str) -> str:
    """The source without comments (doc comments included); literals are kept."""
    return TOKEN.sub(lambda m: "" if m.group(0).startswith("/") else m.group(0), text)


def rust_files(root: Path, scopes: list[str]):
    for scope in scopes:
        base = root / scope
        if base.exists():
            yield from sorted(base.rglob("*.rs"))


def violations(root: Path) -> list[str]:
    found = []
    for path in rust_files(root, SCOPES):
        rel = path.relative_to(root).as_posix()
        code = code_only(path.read_text(encoding="utf-8"))
        match = READER.search(code)
        if match and rel not in READER_ALLOWED:
            found.append(f"{rel}: references the decrypting reader (`{match.group(0)}`)")
    for path in rust_files(root, CARRIER_SCOPES):
        rel = path.relative_to(root).as_posix()
        code = code_only(path.read_text(encoding="utf-8"))
        match = CARRIER.search(code)
        if match and rel not in CARRIER_ALLOWED:
            found.append(f"{rel}: builds a plaintext carrier (`{match.group(0)}`)")
    return found


def main(argv: list[str]) -> int:
    root = Path(argv[argv.index("--root") + 1]) if "--root" in argv else Path.cwd()
    found = violations(root)
    for line in found:
        print(f"plaintext boundary violated: {line}", file=sys.stderr)
    if not found:
        print("plaintext boundary OK")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
