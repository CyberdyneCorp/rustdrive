#!/usr/bin/env python3
"""Fail when a compose file or Dockerfile uses an unpinned container image.

Usage: check_image_pins.py [FILE ...]   (default: deploy/compose.yaml)

Every service image must name an explicit, immutable-looking version tag. Rejected:
no tag, `latest`, and floating tags such as `stable`, `edge`, `main` or `nightly`. A
major-only tag such as `17-alpine` or `v1` moves with every minor release, so it is
accepted only together with an `@sha256:` digest. A digest without a tag is rejected:
the tag is what people read. Services under every profile are checked. Requires PyYAML.

A file named `Dockerfile` (or `*.Dockerfile`) is checked by its `FROM` lines instead: every
external base image needs a tag *and* a digest (phase 7, decision S15). `FROM <stage>` naming an
earlier build stage is not an image.
"""

import re
import sys
from pathlib import Path

try:
    import yaml
except ImportError:
    sys.exit("check_image_pins.py needs PyYAML (pip install pyyaml)")

DEFAULT_FILE = Path(__file__).resolve().parent.parent / "deploy" / "compose.yaml"

FLOATING_TAGS = {
    "latest", "stable", "edge", "main", "master", "nightly", "dev", "develop",
    "beta", "alpha", "rc", "release", "current", "lts", "mainline", "unstable",
}
DIGEST = re.compile(r"^sha256:[0-9a-f]{64}$")
# "17", "v1", "17-alpine": a major version alone floats across minor releases.
MAJOR_ONLY = re.compile(r"^v?\d+(-[a-z][a-z0-9]*)?$")


def split_image(image: str) -> tuple[str, str | None, str | None]:
    """Return (name, tag, digest) for an image reference."""
    name, _, digest = image.partition("@")
    last = name.rsplit("/", 1)[-1]
    tag = None
    if ":" in last:
        name, tag = name.rsplit(":", 1)
    return name, tag, digest or None


def problem(image: str) -> str | None:
    """Return why `image` is not pinned, or None when it is."""
    if "${" in image:
        return "uses variable interpolation; pin the image literally"
    _, tag, digest = split_image(image)
    if digest is not None and not DIGEST.match(digest):
        return f"has a malformed digest '{digest}'"
    if not tag:
        return "has no tag"
    if tag.lower() in FLOATING_TAGS or tag.lower().startswith("latest"):
        return f"uses the floating tag '{tag}'"
    if MAJOR_ONLY.match(tag) and digest is None:
        return f"uses the major-only tag '{tag}' without a @sha256 digest"
    return None


def strict_problem(image: str) -> str | None:
    """Like problem(), but a digest is required whatever the tag (manifests and Dockerfiles)."""
    reason = problem(image)
    if reason is None and split_image(image)[2] is None:
        return "has no @sha256 digest"
    return reason


def is_manifest(docs: list) -> bool:
    """True for Kubernetes manifests and kind cluster configs: every document has a kind."""
    docs = [d for d in docs if d is not None]
    return bool(docs) and all(isinstance(d, dict) and "apiVersion" in d and "kind" in d for d in docs)


def manifest_images(node, found: list[tuple[str, str | None]]) -> list[tuple[str, str | None]]:
    """Collect (image, imagePullPolicy) from every mapping with a string `image` key: pod
    containers and init containers, and the nodes of a kind cluster config."""
    if isinstance(node, dict):
        if isinstance(node.get("image"), str):
            found.append((node["image"], node.get("imagePullPolicy")))
        for value in node.values():
            manifest_images(value, found)
    elif isinstance(node, list):
        for value in node:
            manifest_images(value, found)
    return found


def check_manifest(path: Path, docs: list) -> list[str]:
    """Kubernetes manifests (deploy/kind, decision S20): every image needs a tag *and* a
    digest. A container with `imagePullPolicy: Never` runs an image built locally and loaded
    into the cluster (kind load), which has no registry digest, and is exempt."""
    errors = []
    for image, policy in manifest_images(docs, []):
        if policy == "Never":
            continue
        reason = strict_problem(image)
        if reason:
            errors.append(f"{path}: image '{image}' {reason}")
    return errors


def check(path: Path) -> list[str]:
    """Return one error line per unpinned or missing image in the compose file (or in the
    Kubernetes manifests, see check_manifest)."""
    docs = list(yaml.safe_load_all(path.read_text()))
    if is_manifest(docs):
        return check_manifest(path, docs)
    doc = (docs[0] if docs else None) or {}
    services = doc.get("services") or {}
    if not services:
        return [f"{path}: no services found"]
    errors = []
    for service, spec in services.items():
        image = (spec or {}).get("image")
        if not image:
            errors.append(f"{path}: service '{service}' has no image (builds are not allowed)")
            continue
        reason = problem(str(image))
        if reason:
            errors.append(f"{path}: service '{service}' image '{image}' {reason}")
    return errors


FROM_LINE = re.compile(r"^\s*FROM\s+(?:--\S+\s+)*(\S+)(?:\s+AS\s+(\S+))?\s*$", re.IGNORECASE)


def check_dockerfile(path: Path) -> list[str]:
    """Return one error line per FROM image without a tag and digest."""
    stages: set[str] = set()
    errors = []
    seen_from = False
    for number, line in enumerate(path.read_text().splitlines(), start=1):
        match = FROM_LINE.match(line)
        if not match:
            continue
        seen_from = True
        image, stage = match.group(1), match.group(2)
        if image.lower() not in stages:
            reason = strict_problem(image)
            if reason:
                errors.append(f"{path}:{number}: FROM image '{image}' {reason}")
        if stage:
            stages.add(stage.lower())
    if not seen_from:
        errors.append(f"{path}: no FROM line found")
    return errors


def is_dockerfile(path: Path) -> bool:
    return path.name == "Dockerfile" or path.name.endswith(".Dockerfile")


def main(argv: list[str]) -> int:
    paths = [Path(a) for a in argv] or [DEFAULT_FILE]
    errors = [e for p in paths for e in (check_dockerfile(p) if is_dockerfile(p) else check(p))]
    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        return 1
    print(f"image pins ok: {', '.join(str(p) for p in paths)}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
