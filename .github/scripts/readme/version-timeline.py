# /// script
# requires-python = ">=3.11"
# ///
"""Draws a subsystem's version timeline for the README from <name>-versions.toml.

Usage: uv run .github/scripts/readme/version-timeline.py {dsl,dsw,dsg}

Each listed version gets a row: a marker at its release and a solid band from there on,
for as long as the subsystem supports it. The picture follows GitHub's light or dark theme through prefers-color-scheme
inside the SVG.
"""

import argparse
import datetime as dt
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]

WIDTH = 860
RIGHT = 24
TOP = 46
ROW = 38
BAR = 18


# Each subsystem's colours come from its logo (.github/assets/<name>-logo.svg).
COLORS = {
    "DSL": {"fg": "#3a2204", "grid": "#efe4c6", "band": "#f5b00a", "band_x": "#fff0a6",
            "line": "#8f5e0f", "ink": "#3a2204", "band_d": "#ffd43a", "band_xd": "#5c3d06",
            "line_d": "#ffe38a"},
    "DSW": {"fg": "#0b2440", "grid": "#d5e0ea", "band": "#2f86f0", "band_x": "#a9cdf8",
            "line": "#1a4f80", "ink": "#061a33", "band_d": "#69b4ff", "band_xd": "#1d3f66",
            "line_d": "#7fa9d6"},
    "DSG": {"fg": "#04363a", "grid": "#cdeeea", "band": "#1fbfae", "band_x": "#b8fff4",
            "line": "#138a80", "ink": "#04363a", "band_d": "#4ee6d2", "band_xd": "#06514d",
            "line_d": "#b8fff4"},
}


def load(name):
    with (HERE / f"{name}-versions.toml").open("rb") as f:
        return sorted(tomllib.load(f)["version"], key=lambda r: r["released"])


def svg(rows, product):
    c = COLORS[product]
    start = dt.date(min(r["released"] for r in rows).year, 1, 1)
    end = dt.date(max(r["released"] for r in rows).year + 3, 1, 1)
    span = (end - start).days
    # Room for the longest name, at the size it is written in.
    left = max(96, 24 + 8 * max(len(r["label"]) for r in rows))
    plot = WIDTH - left - RIGHT

    def x(day):
        return left + plot * (day - start).days / span

    height = TOP + ROW * len(rows) + 40
    out = [
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" '
        f'viewBox="0 0 {WIDTH} {height}" role="img" aria-labelledby="t">',
        f'<title id="t">The versions {product} supports, by date</title>',
        "<style>",
        f":root{{--fg:{c['fg']};--muted:#5b6f80;--grid:{c['grid']};--band:{c['band']};"
        f"--band-x:{c['band_x']};--line:{c['line']};--ink:{c['ink']};--bg:#ffffff}}",
        "@media (prefers-color-scheme: dark){:root{--fg:#e6eef8;--muted:#8fa1b2;"
        f"--grid:#2a3140;--band:{c['band_d']};--band-x:{c['band_xd']};--line:{c['line_d']};"
        "--bg:#0d1117}}",
        "text{font-family:'Segoe UI',system-ui,-apple-system,sans-serif;fill:var(--fg)}",
        ".m{fill:var(--muted);font-size:12px}.v{font-size:14px;font-weight:600}",
        "</style>",
        f'<rect width="{WIDTH}" height="{height}" rx="12" fill="var(--bg)"/>',
    ]
    for year in range(start.year, end.year + 1):
        gx = x(dt.date(year, 1, 1))
        out.append(f'<line x1="{gx:.1f}" y1="{TOP - 14}" x2="{gx:.1f}" '
                   f'y2="{TOP + ROW * len(rows)}" stroke="var(--grid)"/>')
        if year < end.year:
            mid = x(dt.date(year, 7, 1))
            out.append(f'<text x="{mid:.1f}" y="{TOP - 20}" text-anchor="middle" '
                       f'class="m">{year}</text>')
    for i, r in enumerate(rows):
        cy = TOP + ROW * i + ROW / 2
        rx = x(r["released"])
        ex = x(end)
        out.append(f'<text x="16" y="{cy + 5:.1f}" class="v">{r["label"]}</text>')
        out.append(f'<rect x="{rx:.1f}" y="{cy - BAR / 2:.1f}" width="{ex - rx:.1f}" '
                   f'height="{BAR}" rx="{BAR / 2}" fill="var(--band)"/>')
        fade = min(60.0, ex - rx)
        out.append(f'<rect x="{ex - fade:.1f}" y="{cy - BAR / 2:.1f}" width="{fade:.1f}" '
                   f'height="{BAR}" rx="{BAR / 2}" fill="var(--band-x)"/>')
        out.append(f'<circle cx="{rx:.1f}" cy="{cy:.1f}" r="5" fill="var(--bg)" '
                   f'stroke="var(--line)" stroke-width="2"/>')
        out.append(f'<text x="{rx + 12:.1f}" y="{cy + 4:.1f}" font-size="11" '
                   f'fill="var(--ink)" style="fill:var(--ink)">supported, released '
                   f'{r["released"]:%b %Y}</text>')
    ly = height - 12
    out += [
        f'<circle cx="{left + 6}" cy="{ly - 4}" r="5" fill="none" stroke="var(--line)" stroke-width="2"/>',
        f'<text x="{left + 16}" y="{ly}" class="m">release</text>',
        f'<rect x="{left + 80}" y="{ly - 10}" width="28" height="12" rx="6" fill="var(--band)"/>',
        f'<text x="{left + 114}" y="{ly}" class="m">supported by {product}</text>',
        "</svg>",
    ]
    return "\n".join(out) + "\n"


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("name", choices=["dsl", "dsw", "dsg"])
    name = ap.parse_args().name
    out = ROOT / ".github" / "assets" / f"{name}-support.svg"
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(svg(load(name), name.upper()), encoding="utf-8", newline="\n")
    print(f"wrote {out.relative_to(ROOT).as_posix()}")


if __name__ == "__main__":
    main()
