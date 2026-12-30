"""Dibuja el icono: `python icono.py`. Genera icono.ico y icono.png."""
from pathlib import Path

from PIL import Image, ImageDraw

BACK, FRONT_TOP, FRONT_BOTTOM = (0, 84, 166), (76, 194, 255), (0, 120, 212)
BOLT = (255, 255, 255)


def draw(size: int) -> Image.Image:
    """En pequeño, menos margen y un rayo mas grueso: lo fino desaparece."""
    scale = 16
    s = size * scale
    small = size <= 24
    margin = 0.02 if small else 0.06
    unit = s * (1 - 2 * margin)
    p = lambda x, y: (s * margin + x * unit, s * margin + y * unit)
    image = Image.new("RGBA", (s, s))
    pen = ImageDraw.Draw(image)
    radius = 0.09 * unit
    # Parte trasera, con su pestaña.
    pen.rounded_rectangle([p(0, 0.10), p(0.46, 0.50)], radius, fill=BACK)
    pen.rounded_rectangle([p(0, 0.20), p(1, 0.80)], radius, fill=BACK)
    # Frente, con un degradado vertical suave.
    shape = Image.new("L", (s, s))
    ImageDraw.Draw(shape).rounded_rectangle([p(0, 0.31), p(1, 0.90)], radius, fill=255)
    top, bottom = p(0, 0.31)[1], p(0, 0.90)[1]
    fill = Image.new("RGBA", (1, s))
    for y in range(s):
        t = min(max((y - top) / (bottom - top), 0), 1)
        fill.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(FRONT_TOP, FRONT_BOTTOM)) + (255,))
    image.paste(fill.resize((s, s)), (0, 0), shape)
    # El rayo: rapidez.
    grow = 1.3 if small else 1.0
    bolt = [(0.10, -0.23), (-0.15, 0.04), (-0.02, 0.04), (-0.10, 0.23), (0.15, -0.05), (0.02, -0.05)]
    ImageDraw.Draw(image).polygon([p(0.5 + x * grow, 0.605 + y * grow) for x, y in bolt], fill=BOLT)
    return image.resize((size, size), Image.LANCZOS)


here = Path(__file__).parent
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
images = [draw(size) for size in sizes]
images[-1].save(here / "icono.ico", append_images=images[:-1], sizes=[(n, n) for n in sizes])
images[sizes.index(64)].save(here / "icono.png")
sheet = Image.new("RGBA", (620, 270), (32, 32, 32, 255))
ImageDraw.Draw(sheet).rectangle([310, 0, 620, 270], fill=(243, 243, 243, 255))
for left in (0, 310):
    x = left + 10
    sheet.alpha_composite(images[7], (x, 10))
    for image in (images[5], images[3], images[2], images[0]):
        sheet.alpha_composite(image, (x, 170))
        x += image.width + 14
sheet.resize((1240, 540), Image.NEAREST).save(here.parents[2] / "target" / "icono-muestra.png")
