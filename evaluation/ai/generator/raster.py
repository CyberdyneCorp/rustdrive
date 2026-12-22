"""Turns lines of text into pictures of paper. The only fonts are DejaVu, whose licence allows any
use, as matplotlib ships them."""

import random
from pathlib import Path

import matplotlib
from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

FONTS = Path(matplotlib.get_data_path()) / "fonts" / "ttf"
MARGIN = 70


def font(name: str, size: int) -> ImageFont.FreeTypeFont:
    return ImageFont.truetype(FONTS / f"DejaVu{name}.ttf", size)


def page(text: str, face: str = "Serif", size: int = 26) -> Image.Image:
    """`text`, line by line as it stands, in black on white paper just large enough."""
    letters = font(face, size)
    lines = text.split("\n")
    step = round(size * 1.55)
    width = round(max(letters.getlength(line) for line in lines)) + 2 * MARGIN
    image = Image.new("L", (width, step * len(lines) + 2 * MARGIN), 255)
    draw = ImageDraw.Draw(image)
    for row, line in enumerate(lines):
        draw.text((MARGIN, MARGIN + row * step), line, font=letters, fill=20)
    return image


def grain(image: Image.Image, strength: int, seed: int) -> Image.Image:
    """The uneven paper and sensor noise of a scanner; the same for the same seed."""
    noise = Image.frombytes("L", image.size, random.Random(seed).randbytes(image.width * image.height))
    noise = noise.point([value * strength // 255 for value in range(256)])
    return ImageChops.subtract(image, noise)


def clean(image: Image.Image, seed: int) -> Image.Image:
    return grain(image, 14, seed)


def tilted(image: Image.Image, seed: int) -> Image.Image:
    angle = random.Random(seed).choice([-4, -3, 3, 4])
    return grain(image.rotate(angle, Image.Resampling.BICUBIC, expand=True, fillcolor=235), 25, seed)


def faded(image: Image.Image, seed: int) -> Image.Image:
    """A photocopy of a photocopy: grey letters on grey paper."""
    return grain(image.point([170 + value * 60 // 255 for value in range(256)]), 30, seed)


def blurred(image: Image.Image, seed: int) -> Image.Image:
    return grain(image.filter(ImageFilter.GaussianBlur(1.6)), 25, seed)


def photographed(image: Image.Image, seed: int) -> Image.Image:
    """A page photographed at an angle in the light of one lamp."""
    width, height = image.size
    lean = width // 12
    corners = (-lean, 0, 0, height, width, height, width + lean, 0)
    bent = image.transform(image.size, Image.Transform.QUAD, corners, Image.Resampling.BICUBIC, fillcolor=90)
    shade = Image.linear_gradient("L").resize(image.size).point([110 + value * 145 // 255 for value in range(256)])
    return grain(ImageChops.multiply(bent, shade), 20, seed)


STYLES = {
    "clean": clean,
    "tilted": tilted,
    "faded": faded,
    "blurred": blurred,
    "photographed": photographed,
}
