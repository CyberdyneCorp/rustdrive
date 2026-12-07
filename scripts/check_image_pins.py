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


# Phase 7 (S17): the project's own image, built in CI and loaded into kind, is never pulled.
LOCAL_IMAGE = re.compile(r"^rustdrive(-[a-z0-9-]+)?$")


def manifest_images(node: object) -> list[str]:
    """Return every `image:` value in a Kubernetes or kind document, depth first."""
    if isinstance(node, dict):
        found = [str(v) for k, v in node.items() if k == "image" and isinstance(v, str)]
        return found + [i for v in node.values() for i in manifest_images(v)]
    if isinstance(node, list):
        return [i for v in node for i in manifest_images(v)]
    return []


def check_manifests(path: Path, docs: list[object]) -> list[str]:
    """Kubernetes and kind manifests: every pulled image needs a tag and a digest."""
    images = [i for doc in docs for i in manifest_images(doc)]
    if not images:
        return [f"{path}: no images found"]
    errors = []
    for image in images:
        name, _, digest = split_image(image)
        if LOCAL_IMAGE.match(name):
            continue
        reason = problem(image)
        if reason is None and digest is None:
            reason = "has no @sha256 digest"
        if reason:
            errors.append(f"{path}: image '{image}' {reason}")
    return errors


def check(path: Path) -> list[str]:
    """Return one error line per unpinned or missing image in the compose file."""
    docs = [d for d in yaml.safe_load_all(path.read_text()) if d]
    if not any(isinstance(d, dict) and "services" in d for d in docs):
        return check_manifests(path, docs)
    doc = docs[0]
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
            reason = problem(image)
            if reason is None and split_image(image)[2] is None:
                reason = "has no @sha256 digest"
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
