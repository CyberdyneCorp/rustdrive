#!/usr/bin/env python3
"""Fails when the hexagonal dependency direction is broken (decision D1).

Rules, read from `cargo metadata`:
- rustdrive-domain depends on no other workspace crate.
- rustdrive-application depends only on rustdrive-domain and rustdrive-crypto (decision A1:
  crypto is a pure crate without I/O).
- rustdrive-api-types (wire DTOs, decision A9) depends on no other workspace crate, so the
  client can use it without pulling in the server.
- Only the binary may depend on adapter (crates/adapters/*) or interface (crates/interfaces/*)
  crates; dev-dependencies (tests) are exempt. Crates are classified by directory, so new
  adapters and interfaces are covered without editing this script.
- Termite stays out of the server crates and the client (visual-refresh V5, which reversed
  decision D10: rustdrive-cli renders its output with Termite now): rustdrive-domain,
  rustdrive-application, rustdrive-api-types, rustdrive-crypto, rustdrive-client and every
  adapter and interface crate depend neither on a termite* package nor on rustdrive-tui. Only
  direct dependencies are visible here; `cli.yml` job `termite-free` checks the whole tree.
- rustdrive-tui depends on no workspace crate but rustdrive-client: the TUI is a client of the
  REST API like the CLI (phase 4c, D-4c.1).
- rustdrive-s3 and rustdrive-webdav depend only on rustdrive-domain and rustdrive-application:
  the protocols reach storage through the use cases, never an adapter (phase 4a).
- rustdrive-cli depends on no workspace crate but rustdrive-client, and rustdrive-mcp (an
  interface) only on rustdrive-application, rustdrive-domain and rustdrive-api-types (phase 4b).
- Phase 5 (decisions C5, C14, C16): rustdrive-hooks-protocol (the hooks wire format) depends on
  no workspace crate and is the one adapter other adapters may use. rustdrive-hooks-wasmtime
  (the hooks role) uses only the protocol and rustdrive-domain: it never reaches the use cases,
  storage or keys. rustdrive-hooks-client and rustdrive-egress use only rustdrive-application,
  rustdrive-domain and (the client) the protocol. Only rustdrive-hooks-wasmtime depends on
  wasmtime, so API nodes never parse untrusted WebAssembly.
- Thumbnails (design TH4): rustdrive-thumbnails-wasmtime runs the product's own decoder module
  and links wasmtime too; it uses only rustdrive-application (the `ThumbnailRenderer` port) and
  rustdrive-domain (its reason and size types).
- Phase 6 (streams.md section 2.1): rustdrive-ipfs-kubo and rustdrive-arweave use only
  rustdrive-application and rustdrive-domain. rustdrive-sites (the sites role) uses only
  rustdrive-application and rustdrive-domain and never rustdrive-http: published sites share
  no routes, middleware or cookies with the app.
- AI metadata pipeline (design AI4): rustdrive-ai-gateway, the one crate that sends file content
  to a model, uses only rustdrive-application (the `ModelGateway` port) and rustdrive-domain.

Usage: scripts/check_dependency_direction.py [--manifest-path Cargo.toml]
"""

import json
import subprocess
import sys
from pathlib import Path

MAY_USE_ADAPTERS = {"rustdrive"}
# Adapters every crate may use: a wire format shared by both ends of a connection.
SHARED_ADAPTERS = {"rustdrive-hooks-protocol"}
# The only crates that may link wasmtime (besides the binary, through them).
MAY_USE_WASMTIME = {"rustdrive-hooks-wasmtime", "rustdrive-thumbnails-wasmtime"}
# Crates that never depend on Termite, besides every adapter and interface (visual-refresh V5).
TERMITE_FREE = {
    "rustdrive-domain",
    "rustdrive-application",
    "rustdrive-api-types",
    "rustdrive-crypto",
    "rustdrive-client",
}
ALLOWED_CORE = {
    "rustdrive-domain": set(),
    "rustdrive-application": {"rustdrive-domain", "rustdrive-crypto"},
    "rustdrive-api-types": set(),
    "rustdrive-tui": {"rustdrive-client"},
    "rustdrive-s3": {"rustdrive-domain", "rustdrive-application"},
    "rustdrive-webdav": {"rustdrive-domain", "rustdrive-application"},
    "rustdrive-cli": {"rustdrive-client"},
    "rustdrive-mcp": {"rustdrive-application", "rustdrive-domain", "rustdrive-api-types"},
    "rustdrive-hooks-protocol": set(),
    "rustdrive-hooks-wasmtime": {"rustdrive-hooks-protocol", "rustdrive-domain"},
    "rustdrive-hooks-client": {
        "rustdrive-application",
        "rustdrive-domain",
        "rustdrive-hooks-protocol",
    },
    "rustdrive-thumbnails-wasmtime": {"rustdrive-application", "rustdrive-domain"},
    "rustdrive-egress": {"rustdrive-application", "rustdrive-domain"},
    "rustdrive-ipfs-kubo": {"rustdrive-application", "rustdrive-domain"},
    "rustdrive-arweave": {"rustdrive-application", "rustdrive-domain"},
    "rustdrive-sites": {"rustdrive-application", "rustdrive-domain"},
    "rustdrive-ai-gateway": {"rustdrive-application", "rustdrive-domain"},
}


def workspace_deps(argv):
    cmd = ["cargo", "metadata", "--format-version", "1", "--no-deps", *argv]
    meta = json.loads(subprocess.check_output(cmd))
    names = {p["name"] for p in meta["packages"]}
    kinds = {p["name"]: crate_kind(p["manifest_path"]) for p in meta["packages"]}
    graph = {}
    for pkg in meta["packages"]:
        normal = {
            d["name"]
            for d in pkg["dependencies"]
            if d["name"] in names and d.get("kind") in (None, "normal", "build")
        }
        every = {d["name"] for d in pkg["dependencies"]}
        graph[pkg["name"]] = (normal, every)
    return graph, kinds


def crate_kind(manifest_path):
    """'adapter', 'interface' or None, from the crate's directory under crates/."""
    parts = Path(manifest_path).parts
    if "crates" not in parts:
        return None
    group = parts[parts.index("crates") + 1]
    return {"adapters": "adapter", "interfaces": "interface"}.get(group)


def violations(graph, kinds):
    adapters = {n for n, k in kinds.items() if k == "adapter"}
    interfaces = {n for n, k in kinds.items() if k == "interface"}
    found = []
    for crate, (normal, every) in sorted(graph.items()):
        if crate in ALLOWED_CORE:
            extra = normal - ALLOWED_CORE[crate]
            if extra:
                found.append(f"{crate} must not depend on {sorted(extra)}")
        uses_adapters = (normal & adapters) - SHARED_ADAPTERS
        if uses_adapters and crate not in MAY_USE_ADAPTERS:
            found.append(f"{crate} must not depend on adapters {sorted(uses_adapters)}")
        uses_interfaces = normal & interfaces
        if uses_interfaces and crate not in MAY_USE_ADAPTERS:
            found.append(f"{crate} must not depend on interfaces {sorted(uses_interfaces)}")
        termite_free = crate in TERMITE_FREE or kinds.get(crate) in ("adapter", "interface")
        if termite_free and pulls_in_termite(every):
            found.append(f"{crate} must not depend on Termite")
        if crate not in MAY_USE_WASMTIME and any(n.startswith("wasmtime") for n in every):
            found.append(f"{crate} must not depend on wasmtime")
    return found


def pulls_in_termite(deps):
    """True for a direct Termite dependency or one on rustdrive-tui, which wraps Termite."""
    return "rustdrive-tui" in deps or any(n.startswith("termite") for n in deps)


def main():
    found = violations(*workspace_deps(sys.argv[1:]))
    for line in found:
        print(f"dependency direction violated: {line}", file=sys.stderr)
    if not found:
        print("dependency direction OK")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
