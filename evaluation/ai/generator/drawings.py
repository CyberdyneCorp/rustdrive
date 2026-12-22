"""The 24 drawings of the set: 16 without a word in them, 8 charts and diagrams.

Each function draws on a canvas of 960 x 640. `about` in the manifest is what a person sees."""

import math

from PIL import Image, ImageDraw

from .raster import font

SKY, SEA, GRASS, SAND, SUN = "#a9d6f5", "#2a6f97", "#6aa84f", "#f0dca0", "#f9b233"
INK, RED, BLUE, GREEN, GREY = "#222222", "#cc3333", "#2f6fb5", "#3c8d4a", "#9a9a9a"


def beach(d):
    d.rectangle((0, 0, 960, 330), fill=SKY)
    d.rectangle((0, 330, 960, 460), fill=SEA)
    d.rectangle((0, 460, 960, 640), fill=SAND)
    d.ellipse((740, 60, 850, 170), fill=SUN)
    d.pieslice((200, 330, 480, 610), 180, 360, fill=RED)
    d.line((340, 340, 340, 600), fill=INK, width=8)


def sailing_boat(d):
    d.rectangle((0, 0, 960, 420), fill=SKY)
    d.rectangle((0, 420, 960, 640), fill=SEA)
    d.polygon([(300, 420), (660, 420), (600, 490), (360, 490)], fill="#7a4a21")
    d.line((480, 130, 480, 420), fill=INK, width=8)
    d.polygon([(490, 140), (490, 400), (650, 400)], fill="white")
    d.polygon([(470, 180), (470, 400), (350, 400)], fill=RED)


def house_and_tree(d):
    d.rectangle((0, 0, 960, 460), fill=SKY)
    d.rectangle((0, 460, 960, 640), fill=GRASS)
    d.rectangle((260, 270, 560, 500), fill="#f3e3c3")
    d.polygon([(230, 270), (590, 270), (410, 130)], fill="#a5452f")
    d.rectangle((380, 380, 440, 500), fill="#6b3e1e")
    d.rectangle((290, 310, 350, 360), fill=BLUE)
    d.rectangle((475, 310, 535, 360), fill=BLUE)
    d.rectangle((730, 340, 765, 500), fill="#6b3e1e")
    d.ellipse((650, 170, 845, 370), fill=GREEN)


def mountains(d):
    d.rectangle((0, 0, 960, 640), fill="#cfe3f2")
    for x, top, width in [(250, 170, 330), (560, 90, 400), (820, 220, 280)]:
        d.polygon([(x - width, 640), (x, top), (x + width, 640)], fill="#5f6f7f")
        d.polygon([(x - width // 5, top + 110), (x, top), (x + width // 5, top + 110)], fill="white")


def traffic_light(d):
    d.rectangle((0, 0, 960, 640), fill="#d9d9d9")
    d.rectangle((400, 60, 560, 480), fill=INK)
    d.rectangle((465, 480, 495, 640), fill="#555555")
    for top, colour in [(80, "#4a1515"), (215, "#4a3b10"), (350, "#27d34a")]:
        d.ellipse((420, top, 540, top + 115), fill=colour)


def chessboard(d):
    d.rectangle((0, 0, 960, 640), fill="#e8e8e8")
    for row in range(8):
        for column in range(8):
            colour = "#f0d9b5" if (row + column) % 2 == 0 else "#946f51"
            x, y = 180 + column * 75, 20 + row * 75
            d.rectangle((x, y, x + 74, y + 74), fill=colour)


def snowman(d):
    d.rectangle((0, 0, 960, 480), fill="#8fb4d9")
    d.rectangle((0, 480, 960, 640), fill="white")
    for box in [(350, 330, 610, 580), (390, 190, 570, 360), (415, 90, 545, 215)]:
        d.ellipse(box, fill="white", outline="#b9c7d3", width=4)
    d.rectangle((420, 40, 540, 105), fill=INK)
    d.rectangle((395, 98, 565, 112), fill=INK)
    for x in (455, 497):
        d.ellipse((x - 8, 135, x + 8, 151), fill=INK)
    d.polygon([(476, 160), (476, 176), (555, 172)], fill="#ee7722")


def night_city(d):
    d.rectangle((0, 0, 960, 640), fill="#101b3a")
    d.ellipse((760, 60, 840, 140), fill="#f4f1d0")
    for i, height in enumerate([260, 380, 300, 460, 220, 400, 330, 280]):
        left = i * 120
        d.rectangle((left + 6, 640 - height, left + 114, 640), fill="#2b2b3d")
        for window in range(height // 60):
            top = 660 - height + window * 55
            lit = "#ffd85e" if (i + window) % 3 else "#3d3d55"
            d.rectangle((left + 28, top, left + 52, top + 26), fill=lit)
            d.rectangle((left + 70, top, left + 94, top + 26), fill="#ffd85e")


def rainbow(d):
    d.rectangle((0, 0, 960, 640), fill=SKY)
    for i, colour in enumerate(["#e03c31", "#f58220", "#ffd800", "#3cb44b", "#2f6fb5", "#6a3d9a"]):
        d.arc((130 + i * 26, 110 + i * 26, 830 - i * 26, 810 - i * 26), 180, 360, fill=colour, width=27)
    d.rectangle((0, 460, 960, 640), fill=GRASS)


def flower(d):
    d.rectangle((0, 0, 960, 640), fill="#eef6e6")
    d.line((480, 300, 480, 640), fill=GREEN, width=16)
    d.ellipse((485, 440, 640, 510), fill=GREEN)
    for step in range(8):
        x, y = 480 + 105 * math.cos(step * math.pi / 4), 240 + 105 * math.sin(step * math.pi / 4)
        d.ellipse((x - 62, y - 62, x + 62, y + 62), fill="#e573a5")
    d.ellipse((420, 180, 540, 300), fill=SUN)


def clock(d):
    d.rectangle((0, 0, 960, 640), fill="#f7efe2")
    d.ellipse((220, 60, 740, 580), fill="white", outline=INK, width=14)
    for step in range(12):
        c, s = math.cos(step * math.pi / 6), math.sin(step * math.pi / 6)
        d.line((480 + 215 * c, 320 + 215 * s, 480 + 240 * c, 320 + 240 * s), fill=INK, width=9)
    d.line((480, 320, 480 + 120 * math.cos(-math.pi / 6), 320 + 120 * math.sin(-math.pi / 6)), fill=INK, width=14)
    d.line((480, 320, 480, 130), fill=INK, width=8)


def fruit(d):
    d.rectangle((0, 0, 960, 640), fill="#efe6d8")
    for x, y, colour in [(330, 250, RED), (470, 220, "#f58220"), (610, 250, "#8fbf3f"), (540, 300, RED)]:
        d.ellipse((x - 75, y - 75, x + 75, y + 75), fill=colour)
        d.line((x, y - 72, x + 10, y - 100), fill="#6b3e1e", width=7)
    d.pieslice((200, 60, 760, 560), 0, 180, fill="#44749d")


def balloons(d):
    d.rectangle((0, 0, 960, 640), fill=SKY)
    for x, y, colour in [(270, 200, RED), (480, 140, SUN), (690, 220, BLUE)]:
        d.line((x, y + 100, 480, 620), fill=INK, width=3)
        d.ellipse((x - 80, y - 100, x + 80, y + 100), fill=colour)


def train(d):
    d.rectangle((0, 0, 960, 460), fill=SKY)
    d.rectangle((0, 460, 960, 640), fill=GRASS)
    d.rectangle((0, 480, 960, 494), fill="#555555")
    for left, colour in [(60, BLUE), (350, BLUE), (640, RED)]:
        d.rectangle((left, 280, left + 270, 440), fill=colour)
        for wheel in (left + 50, left + 215):
            d.ellipse((wheel - 32, 420, wheel + 32, 484), fill=INK)
        for window in (left + 30, left + 110, left + 190):
            d.rectangle((window, 310, window + 50, 360), fill="#dff1ff")


def cat(d):
    d.rectangle((0, 0, 960, 640), fill="#f3d9c9")
    d.polygon([(320, 250), (340, 80), (450, 190)], fill="#4b4b4b")
    d.polygon([(640, 250), (620, 80), (510, 190)], fill="#4b4b4b")
    d.ellipse((290, 150, 670, 540), fill="#4b4b4b")
    for x in (400, 560):
        d.ellipse((x - 38, 270, x + 38, 340), fill="#d8e85a")
        d.ellipse((x - 9, 275, x + 9, 335), fill=INK)
    d.polygon([(460, 390), (500, 390), (480, 415)], fill="#e58fa0")
    for y in (400, 425, 450):
        d.line((210, y + 10, 410, y), fill="white", width=3)
        d.line((750, y + 10, 550, y), fill="white", width=3)


def umbrella(d):
    d.rectangle((0, 0, 960, 640), fill="#8c98a4")
    for i in range(60):
        x, y = (i * 173) % 960, (i * 97) % 640
        d.line((x, y, x - 8, y + 30), fill="#c9d6e2", width=3)
    d.pieslice((240, 130, 720, 610), 180, 360, fill="#ffcc00")
    d.line((480, 360, 480, 560), fill=INK, width=10)
    d.arc((420, 520, 490, 600), 0, 180, fill=INK, width=10)


def words(d, x, y, text, size=24, anchor="mm", fill=INK):
    d.text((x, y), text, font=font("Sans", size), anchor=anchor, fill=fill)


def bar_chart(d):
    words(d, 480, 40, "Visitors per month, 2026", 32)
    d.line((100, 80, 100, 560, 900, 560), fill=INK, width=4)
    for i, (month, value) in enumerate([("Jan", 120), ("Feb", 150), ("Mar", 210), ("Apr", 340), ("May", 410)]):
        left = 150 + i * 150
        d.rectangle((left, 560 - value, left + 90, 560), fill=BLUE)
        words(d, left + 45, 590, month)
        words(d, left + 45, 540 - value, str(value))


def line_chart(d):
    words(d, 480, 40, "Temperatura média (°C)", 32)
    d.line((100, 80, 100, 560, 900, 560), fill=INK, width=4)
    values = [("Jan", 11), ("Mar", 14), ("Mai", 18), ("Jul", 25), ("Set", 22), ("Nov", 14)]
    points = [(150 + i * 140, 560 - value * 17) for i, (_, value) in enumerate(values)]
    d.line(points, fill=RED, width=6)
    for (x, y), (month, value) in zip(points, values):
        d.ellipse((x - 8, y - 8, x + 8, y + 8), fill=RED)
        words(d, x, 590, month)
        words(d, x, y - 28, str(value))


def pie_chart(d):
    words(d, 480, 40, "Where the money goes", 32)
    start = -90
    for share, name, colour, x, y in [
        (45, "Rent 45 %", BLUE, 800, 270), (25, "Food 25 %", GREEN, 480, 610),
        (20, "Travel 20 %", SUN, 150, 330), (10, "Other 10 %", GREY, 300, 100),
    ]:
        d.pieslice((270, 100, 730, 560), start, start + share * 3.6, fill=colour, outline="white", width=4)
        words(d, x, y, name)
        start += share * 3.6


def flow_chart(d):
    steps = [(70, "Order arrives"), (230, "In stock?"), (390, "Pack parcel"), (550, "Send to customer")]
    for y, name in steps:
        d.rectangle((300, y - 40, 660, y + 40), outline=INK, width=4)
        words(d, 480, y, name)
    for y in (110, 270, 430):
        d.line((480, y, 480, y + 80), fill=INK, width=4)
        d.polygon([(470, y + 66), (490, y + 66), (480, y + 82)], fill=INK)
    d.line((660, 230, 780, 230), fill=INK, width=4)
    d.rectangle((780, 190, 940, 270), outline=RED, width=4)
    words(d, 860, 230, "Reorder", fill=RED)
    words(d, 720, 212, "no", 20)
    words(d, 505, 300, "yes", 20)


def floor_plan(d):
    d.rectangle((80, 60, 880, 580), outline=INK, width=10)
    d.line((520, 60, 520, 380), fill=INK, width=8)
    d.line((80, 380, 380, 380), fill=INK, width=8)
    d.line((470, 380, 880, 380), fill=INK, width=8)
    for x, y, name in [(300, 200, "Sala"), (700, 200, "Quarto"), (250, 480, "Cozinha"), (690, 480, "Banheiro")]:
        words(d, x, y, name, 30)
        words(d, x, y + 40, {"Sala": "22 m²", "Quarto": "14 m²", "Cozinha": "9 m²", "Banheiro": "5 m²"}[name])


def route_map(d):
    d.rectangle((0, 0, 960, 640), fill="#e4edda")
    d.line((0, 420, 300, 380, 620, 470, 960, 400), fill="#7fb2d9", width=46)
    d.line((120, 560, 260, 300, 520, 250, 820, 110), fill=RED, width=10)
    for x, y, name in [(120, 560, "Mill"), (520, 250, "Bridge Inn"), (820, 110, "Castle")]:
        d.ellipse((x - 14, y - 14, x + 14, y + 14), fill=INK)
        words(d, x + 24, y - 24, name, 26, "lm")
    words(d, 700, 590, "Walking route, 8 km", 26)


def network(d):
    d.rectangle((400, 40, 560, 120), outline=BLUE, width=5)
    words(d, 480, 80, "Router")
    for x, name in [(160, "Servidor"), (480, "Impressora"), (800, "Portátil")]:
        d.line((480, 120, x, 400), fill=GREY, width=5)
        d.rectangle((x - 105, 400, x + 105, 490), outline=INK, width=5)
        words(d, x, 445, name)


def calendar(d):
    words(d, 480, 45, "Junho 2026", 36)
    for i, day in enumerate(["S", "T", "Q", "Q", "S", "S", "D"]):
        words(d, 150 + i * 110, 110, day, 28)
    for day in range(1, 31):
        x, y = 150 + ((day - 1) % 7) * 110, 180 + ((day - 1) // 7) * 90
        if day in (10, 24):
            d.ellipse((x - 34, y - 34, x + 34, y + 34), outline=RED, width=5)
        words(d, x, y, str(day), 28)


# (name, function, labels a person would accept, whether it has text, what a person sees)
DRAWINGS = [
    ("draw-01-beach.jpg", beach, ["photo", "travel"], False, "a beach with a red parasol, the sea and the sun"),
    ("draw-02-boat.png", sailing_boat, ["photo", "travel"], False, "a sailing boat with a white and a red sail on the sea"),
    ("draw-03-house.jpg", house_and_tree, ["photo", "real-estate"], False, "a house with a red roof beside a tree"),
    ("draw-04-mountains.webp", mountains, ["photo", "travel"], False, "three mountains with snow on their tops"),
    ("draw-05-traffic-light.png", traffic_light, ["photo"], False, "a traffic light showing green"),
    ("draw-06-chessboard.gif", chessboard, ["photo"], False, "an empty chessboard"),
    ("draw-07-snowman.jpg", snowman, ["photo"], False, "a snowman with a black hat and a carrot nose"),
    ("draw-08-night-city.png", night_city, ["photo"], False, "tall buildings with lit windows at night, under the moon"),
    ("draw-09-rainbow.jpg", rainbow, ["photo"], False, "a rainbow over a meadow"),
    ("draw-10-flower.png", flower, ["photo"], False, "a pink flower with a yellow centre"),
    ("draw-11-clock.gif", clock, ["photo"], False, "a round clock without numbers, showing two o'clock"),
    ("draw-12-fruit.jpg", fruit, ["photo"], False, "a blue bowl with four round fruits"),
    ("draw-13-balloons.webp", balloons, ["photo"], False, "three balloons, red, yellow and blue"),
    ("draw-14-train.png", train, ["photo", "travel"], False, "a train with one red and two blue carriages"),
    ("draw-15-cat.jpg", cat, ["photo"], False, "the head of a dark grey cat with yellow eyes"),
    ("draw-16-umbrella.png", umbrella, ["photo"], False, "a yellow umbrella in the rain"),
    ("chart-01-visitors.png", bar_chart, ["diagram", "report"], True, "a bar chart: visitors rise from 120 in January to 410 in May"),
    ("chart-02-temperatura.png", line_chart, ["diagram", "report"], True, "a line chart in Portuguese: mean temperature, highest in July with 25 degrees"),
    ("chart-03-budget.jpg", pie_chart, ["diagram", "finance", "report"], True, "a pie chart: rent 45 %, food 25 %, travel 20 %, other 10 %"),
    ("chart-04-order.png", flow_chart, ["diagram", "logistics"], True, "a flow chart: an order arrives, stock is checked, the parcel is packed and sent, or goods are reordered"),
    ("chart-05-planta.png", floor_plan, ["diagram", "real-estate"], True, "a floor plan in Portuguese with living room, bedroom, kitchen and bathroom"),
    ("chart-06-route.jpg", route_map, ["diagram", "travel"], True, "a map with an 8 km walking route from the mill over the Bridge Inn to the castle"),
    ("chart-07-rede.webp", network, ["diagram", "engineering"], True, "a network diagram in Portuguese: a router with a server, a printer and a laptop"),
    ("chart-08-calendario.gif", calendar, ["diagram"], True, "a calendar of June 2026 in Portuguese with the 10th and 24th circled"),
]


def draw(function) -> Image.Image:
    image = Image.new("RGB", (960, 640), "white")
    function(ImageDraw.Draw(image))
    return image
