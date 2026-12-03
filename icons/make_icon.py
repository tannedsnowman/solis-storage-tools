"""Draws the app icon (Solis orange, square-cornered battery and bolt) and writes icon.png + icon.ico.

Run from the repo root:  python icons/make_icon.py
"""
from PIL import Image, ImageDraw

SOLIS_ORANGE = (232, 97, 45, 255)
WHITE = (255, 255, 255, 255)
SUPERSAMPLE = 4
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]


def draw_icon(size_px: int) -> Image.Image:
    """The icon at `size_px`, drawn 4x and shrunk so the straight edges stay clean."""
    scale = size_px * SUPERSAMPLE / 256
    image = Image.new("RGBA", (size_px * SUPERSAMPLE, size_px * SUPERSAMPLE), (0, 0, 0, 0))
    pen = ImageDraw.Draw(image)

    def at(*points):
        return [(x * scale, y * scale) for x, y in points]

    # Battery body and terminal: sharp corners, no radius.
    pen.rectangle(at((16, 52), (202, 204)), fill=SOLIS_ORANGE)
    pen.rectangle(at((202, 104), (240, 152)), fill=SOLIS_ORANGE)
    # Lightning bolt, straight edges only.
    pen.polygon(at((142, 68), (74, 142), (110, 142), (96, 190), (160, 118), (124, 118)), fill=WHITE)

    return image.resize((size_px, size_px), Image.LANCZOS)


def main() -> None:
    draw_icon(256).save("icons/icon.png")
    draw_icon(256).save("icons/icon.ico", sizes=[(s, s) for s in ICO_SIZES])
    print("icons/icon.png and icons/icon.ico written")


if __name__ == "__main__":
    main()
