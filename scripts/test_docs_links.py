"""The relative links of the documentation lead somewhere: every linked file exists, and every
`#fragment` into a Markdown file names one of its headings (as GitHub spells anchors).

    python3 -m unittest discover -s scripts -p 'test_docs_links.py'
"""

import pathlib
import re
import unittest
from functools import cache

ROOT = pathlib.Path(__file__).resolve().parents[1]
DOCS = [ROOT / "README.md", ROOT / "ROADMAP.md", ROOT / "loadtest" / "README.md",
        *sorted((ROOT / "docs").rglob("*.md"))]
CODE_BLOCK = re.compile(r"^ *(```|~~~).*?^ *\1", re.MULTILINE | re.DOTALL)
CODE_SPAN = re.compile(r"`[^`\n]*`")
LINK = re.compile(r"\]\(<?([^)\s>]+)>?(?: \"[^\"]*\")?\)")
HEADING = re.compile(r"^#{1,6} +(.+?) *#*$", re.MULTILINE)
LINKED_TEXT = re.compile(r"\[([^\]]*)\]\([^)]*\)")
EXTERNAL = re.compile(r"^[a-z][a-z0-9+.-]*:", re.IGNORECASE)


@cache
def anchors(path: pathlib.Path) -> set[str]:
    """The anchors of a Markdown file's headings; a repeated heading gets `-1`, `-2`, ..."""
    found: set[str] = set()
    for title in HEADING.findall(CODE_BLOCK.sub("", path.read_text())):
        text = LINKED_TEXT.sub(r"\1", title).replace("`", "").lower()
        slug = re.sub(r"[^\w\- ]", "", text).replace(" ", "-")
        name, repeat = slug, 0
        while name in found:
            repeat += 1
            name = f"{slug}-{repeat}"
        found.add(name)
    return found


def broken(source: pathlib.Path) -> list[str]:
    """The links of `source` that lead nowhere."""
    text = CODE_SPAN.sub("", CODE_BLOCK.sub("", source.read_text()))
    bad = []
    for link in LINK.findall(text):
        if EXTERNAL.match(link):
            continue
        name, _, fragment = link.partition("#")
        target = (source.parent / name).resolve() if name else source
        if not target.exists():
            bad.append(f"{link}: no such file")
        elif fragment and target.suffix == ".md" and fragment not in anchors(target):
            bad.append(f"{link}: no such heading")
    return bad


class DocsLinks(unittest.TestCase):
    def test_every_relative_link_leads_somewhere(self) -> None:
        for source in DOCS:
            with self.subTest(source=str(source.relative_to(ROOT))):
                self.assertEqual(broken(source), [])


if __name__ == "__main__":
    unittest.main()
