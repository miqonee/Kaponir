"""Keep the embedded console's palette and CSS token contract in one place."""
from pathlib import Path
import re
import unittest


ASSETS = Path(__file__).resolve().parents[1] / "crates/kaponir-proxy/assets"
CSS = (ASSETS / "app.css").read_text(encoding="utf-8")
COLOR = re.compile(r"#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?|hwb|oklch|oklab|lab|lch|color)\(", re.I)


def declarations(rule):
    return dict(re.findall(r"(--[\w-]+)\s*:\s*([^;]+);", rule))


def luminance(hex_color):
    rgb = hex_color.lstrip("#")
    if len(rgb) == 3:
        rgb = "".join(digit * 2 for digit in rgb)
    channels = (value / 255 for value in bytes.fromhex(rgb))
    return sum(weight * (x / 12.92 if x <= .04045 else ((x + .055) / 1.055) ** 2.4)
               for weight, x in zip((.2126, .7152, .0722), channels))


class ConsoleTokens(unittest.TestCase):
    def test_color_literals_are_confined_to_tokens(self):
        before, tokens = CSS.split("@layer tokens {")
        _, after = tokens.split("@layer base {")
        self.assertNotRegex(before + after, COLOR)
        for asset in [*ASSETS.glob("*.js"), ASSETS / "index.html"]:
            with self.subTest(asset=asset.name):
                self.assertNotRegex(asset.read_text(encoding="utf-8"), COLOR)

    def test_custom_properties_exist(self):
        # Geometry is set per element by charts.js, panel.js and the queue.
        geometry = {"--share", "--height", "--tick", "--columns", "--steps", "--session-depth"}
        defined = set(re.findall(r"(--[\w-]+)\s*:", CSS))
        referenced = set(re.findall(r"var\((--[\w-]+)", CSS))
        self.assertEqual(referenced - defined, geometry)

    def test_theme_coverage_and_contrast(self):
        light, dark = map(declarations, re.findall(r':root(?:\[data-theme="dark"\])?\s*\{([^}]+)\}',
                                                     CSS.split("@layer base {")[0]))
        # OCR marks stay the same over an image in either theme. Aliases inherit
        # their resolved color from the palette on the same root element.
        expected = {key for key, value in light.items()
                    if COLOR.search(value) and not key.startswith("--marker-")}
        self.assertEqual(set(dark), expected)
        for name, palette in (("light", light), ("dark", dark)):
            def check(fg, bg, minimum=4.5):
                a, b = sorted(luminance(palette["--" + token]) for token in (fg, bg))
                self.assertGreaterEqual((b + .05) / (a + .05), minimum, (name, fg, bg))

            for surface in ("surface-panel", "surface-page", "surface-subtle"):
                for role in ("text-primary", "text-secondary", "action-primary", "status-danger"):
                    check(role, surface)
                for role in ("control-border", "focus"):
                    check(role, surface, 3)
            for state in ("success", "warning", "danger"):
                check("status-" + state, "status-" + state + "-bg")
            for series in ("green", "blue", "purple", "gold", "rose", "slate"):
                check("chart-" + series, "chart-track", 3)
            check("action-text", "action-primary")
            check("action-text", "action-hover")
            check("action-primary", "surface-selected")
