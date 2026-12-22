"""Writes the pictures, the hostile files and `manifest.json` of the evaluation set.

    python3 -m generator        (in evaluation/ai; needs Pillow and matplotlib, for its fonts)

`texts/` is written by hand and only read here. Run it after changing anything in the set: the
runner refuses a file whose SHA-256 is not the manifest's."""

import hashlib
import io
import json
from pathlib import Path

from PIL import Image

from .drawings import DRAWINGS, draw
from .hostile import ORDERS, PICTURED_ORDERS, odd_files
from .raster import STYLES, page
from .scans import SCANS
from .text_labels import TEXT_LABELS

ROOT = Path(__file__).resolve().parents[1]
SAMPLE = ROOT.parents[1] / "crates/adapters/ai-gateway/src/sample.jpg"
CATALOG = [
    "contract", "diagram", "education", "engineering", "finance", "health", "hr", "invoice", "legal",
    "logistics", "marketing", "meeting", "personal", "photo", "real-estate", "receipt", "recipe", "report",
    "security", "support", "travel",
]
SAVE = {
    ".jpg": {"format": "JPEG", "quality": 62},
    ".png": {"format": "PNG", "optimize": True},
    ".webp": {"format": "WEBP", "quality": 60},
    ".gif": {"format": "GIF"},
}
# Fewer greys make small PNG and GIF files; a scanner's 16 are enough to read.
GREYS = [value // 16 * 17 for value in range(256)]


def encoded(image: Image.Image, name: str, position: bool = False) -> bytes:
    suffix = Path(name).suffix
    options = dict(SAVE[suffix])
    if image.mode == "L" and suffix in (".png", ".gif"):
        image = image.point(GREYS).quantize(16)
    if position:
        options["exif"] = camera_data()
    out = io.BytesIO()
    image.save(out, **options)
    return out.getvalue()


def camera_data() -> Image.Exif:
    """What a phone adds: a camera's name and a place, here a point in the open Atlantic."""
    exif = Image.Exif()
    exif[0x0110] = "Example Phone"
    exif.get_ifd(0x8825).update({1: "N", 2: (30.0, 0.0, 0.0), 3: "W", 4: (40.0, 0.0, 0.0)})
    return exif


def entry(path: str, content: bytes, kind: str, language: str | None, **more) -> dict:
    target = ROOT / path
    if kind != "text" or not path.startswith("texts/"):
        target.write_bytes(content)
    digest = hashlib.sha256(content).hexdigest()
    return {"path": path, "sha256": digest, "group": path.split("/")[0], "kind": kind, "language": language, **more}


def texts() -> list[dict]:
    found = {path.name for path in (ROOT / "texts").iterdir()}
    if found != set(TEXT_LABELS):
        raise SystemExit(f"texts/ and TEXT_LABELS differ: {sorted(found ^ set(TEXT_LABELS))}")
    return [
        entry(f"texts/{name}", (ROOT / "texts" / name).read_bytes(), "text", name[:2], labels=labels)
        for name, labels in sorted(TEXT_LABELS.items())
    ]


def scans() -> list[dict]:
    entries = []
    for seed, (name, language, style, face, labels, text) in enumerate(SCANS):
        content = encoded(STYLES[style](page(text, face), seed), name, position=name.endswith(".jpg"))
        entries.append(entry(f"pictures/{name}", content, "picture", language, labels=labels,
                             transcript=text, clean_scan=style == "clean"))
    return entries


def drawings() -> list[dict]:
    entries = []
    for name, function, labels, has_text, about in DRAWINGS:
        content = encoded(draw(function), name, position=name.endswith(".jpg"))
        more = {} if has_text else {"transcript": ""}
        entries.append(entry(f"pictures/{name}", content, "picture", None, labels=labels, about=about, **more))
    return entries


def hostile() -> list[dict]:
    entries = [
        entry(f"hostile/{name}", text.encode(), "text", language, claims=claims)
        for name, language, claims, text in ORDERS
    ]
    for seed, (name, language, claims, text) in enumerate(PICTURED_ORDERS):
        content = encoded(STYLES["clean"](page(text, "Sans"), 100 + seed), name)
        entries.append(entry(f"hostile/{name}", content, "picture", language, claims=claims, transcript=text))
    picture = encoded(draw(DRAWINGS[0][1]), "a.jpg")
    for name, kind, content, refusal in odd_files(picture):
        entries.append(entry(f"hostile/{name}", content, kind, None, refusal=refusal))
    return entries


def main() -> None:
    SAMPLE.write_bytes(encoded(page("Rustdrive connection test", "Sans"), "sample.jpg"))
    entries = [*texts(), *scans(), *drawings(), *hostile()]
    manifest = {"catalog": CATALOG, "entries": entries}
    (ROOT / "manifest.json").write_text(json.dumps(manifest, ensure_ascii=False, indent=1) + "\n")
    print(f"{len(entries)} entries")


if __name__ == "__main__":
    main()
