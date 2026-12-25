"""Write every *-light.svg from its *-dark.svg by swapping the palette.

Run from anywhere: python3 .github/assets/build-light-svgs.py
"""
import re
from pathlib import Path

LIGHT = {
    "#0b1120": "#ffffff",  # logo tile, step numbers
    "#16263d": "#dcebfa",  # banner gradient
    "#0c1a22": "#e3f5ee",
    "#1f8f66": "#8fe0bf",  # aurora
    "#23589f": "#a9cbf7",
    "#1b7f86": "#a5e2e3",
    "#111a2c": "#f6f9fd",  # cards
    "#2c3a55": "#c9d5e6",
    "#63d9a2": "#087e58",  # accent
    "#f3f6fb": "#101726",  # text
    "#b7c2d6": "#41506a",
}
for dark in sorted(Path(__file__).parent.glob("*-dark.svg")):
    # an unknown colour raises KeyError: it needs a light partner above
    svg = re.sub(r"#[0-9a-f]{6}\b", lambda m: LIGHT[m[0]], dark.read_text("utf-8"))
    dark.with_name(dark.name.replace("-dark", "-light")).write_text(svg, "utf-8", newline="\n")
