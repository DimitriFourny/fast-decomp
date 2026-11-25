#!/usr/bin/env python3
"""Draws the speed chart of the README from docs/benchmark-results.json.

    python3 scripts/bench/chart.py            # writes docs/assets/benchmark-speed-{light,dark}.svg
    python3 scripts/bench/chart.py --check    # fails if the committed files differ

One row per input, a logarithmic time axis, one dot per tool: the wall time from the binary to
the text of every function (Ghidra: import, auto-analysis and decompile-all; fast-decomp:
`export`), the minimum of the runs in the results file. A Ghidra run that produced no text is
drawn as a hollow dot at the time it ran, without a ratio.
"""
import argparse
import json
import math
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
RESULTS = os.path.join(ROOT, "docs", "benchmark-results.json")
OUT = os.path.join(ROOT, "docs", "assets")

# (key in the results file, label, note under the label)
ROWS = [
    ("lua", "Lua 5.4", "gcc -O2, ELF"),
    ("sqlite", "SQLite 3.54", "gcc -O2, ELF"),
    ("sqlite-pe", "SQLite 3.54", "mingw -O2, PE"),
    ("openttd", "OpenTTD 14.1", "MSVC, PE"),
    ("godot", "Godot 4.3 editor", "mingw, PE"),
]

THEMES = {
    "light": {
        "surface": "#fcfcfb", "border": "#e1e0d9", "ink": "#0b0b0b", "ink2": "#52514e",
        "muted": "#898781", "grid": "#e1e0d9", "axis": "#c3c2b7", "fd": "#2a78d6",
        "ghidra": "#eb6834",
    },
    "dark": {
        "surface": "#1a1a19", "border": "#2c2c2a", "ink": "#f0efec", "ink2": "#c3c2b7",
        "muted": "#898781", "grid": "#2c2c2a", "axis": "#383835", "fd": "#3987e5",
        "ghidra": "#d95926",
    },
}

W = 860
LEFT, RIGHT = 250, 832          # the plot's x range
TOP = 122                       # y of the first row's centre
ROW = 50
T_MIN, T_MAX = 0.05, 36000.0    # seconds
TICKS = [(0.1, "0.1 s"), (1, "1 s"), (10, "10 s"), (60, "1 min"), (600, "10 min"),
         (3600, "1 h"), (36000, "10 h")]
FONT = 'system-ui, -apple-system, "Segoe UI", Helvetica, Arial, sans-serif'


def x_of(seconds):
    f = (math.log10(seconds) - math.log10(T_MIN)) / (math.log10(T_MAX) - math.log10(T_MIN))
    return LEFT + f * (RIGHT - LEFT)


def duration(seconds):
    if seconds < 1:
        return f"{seconds:.2f} s"
    if seconds < 10:
        return f"{seconds:.1f} s"
    if seconds < 120:
        return f"{seconds:.0f} s"
    if seconds < 600:
        return f"{seconds / 60:.1f} min"
    if seconds < 7200:
        return f"{seconds / 60:.0f} min"
    hours = int(seconds // 3600)
    return f"{hours} h {round((seconds - hours * 3600) / 60)} min"


def load():
    with open(RESULTS) as f:
        results = json.load(f)
    rows = []
    for key, label, note in ROWS:
        entry = results[key]
        fd = min(run["wall_s"] for run in entry["fd_runs"])
        finished = [run for run in entry["ghidra_runs"] if "total_s" in run]
        if finished:
            best = min(finished, key=lambda run: run["total_s"])
            ghidra = {"seconds": best["total_s"], "text": True}
        else:
            longest = max(entry["ghidra_runs"], key=lambda run: run["wall_s"])
            ghidra = {"seconds": longest["wall_s"], "text": False}
        rows.append({"label": label, "note": note, "fd": fd, "ghidra": ghidra,
                     "functions": entry["fd_bench"]["functions"]})
    return rows


def draw(rows, theme):
    c = THEMES[theme]
    height = TOP + ROW * len(rows) + 88
    axis_y = TOP + ROW * (len(rows) - 1) + 30
    o = []
    add = o.append
    add(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {height}" width="{W}" '
        f'height="{height}" role="img" aria-labelledby="t d" font-family=\'{FONT}\'>')
    add('<title id="t">Whole-program decompile time, fast-decomp and Ghidra 12.2</title>')
    parts = []
    for r in rows:
        g = r["ghidra"]
        if g["text"]:
            parts.append(f'{r["label"]} ({r["note"]}): fast-decomp {duration(r["fd"])}, '
                         f'Ghidra {duration(g["seconds"])}')
        else:
            parts.append(f'{r["label"]} ({r["note"]}): fast-decomp {duration(r["fd"])}, '
                         f'Ghidra no text after {duration(g["seconds"])}')
    add(f'<desc id="d">Logarithmic time axis. {"; ".join(parts)}.</desc>')
    add(f'<rect x="0.5" y="0.5" width="{W - 1}" height="{height - 1}" rx="8" '
        f'fill="{c["surface"]}" stroke="{c["border"]}"/>')

    # Title, subtitle, legend.
    add(f'<text x="24" y="34" font-size="16" font-weight="600" fill="{c["ink"]}">'
        'Time to decompile the whole program</text>')
    add(f'<text x="24" y="54" font-size="12.5" fill="{c["ink2"]}">Wall time from the stripped '
        'binary to the text of every function, on 6 cores.</text>')
    add(f'<text x="24" y="71" font-size="12.5" fill="{c["ink2"]}">The axis is logarithmic: '
        'each step to the right is 10 times longer.</text>')
    lx = LEFT
    ly = 96
    add(f'<circle cx="{lx + 6}" cy="{ly - 4}" r="6" fill="{c["fd"]}"/>')
    add(f'<text x="{lx + 18}" y="{ly}" font-size="12.5" fill="{c["ink2"]}">fast-decomp</text>')
    add(f'<circle cx="{lx + 116}" cy="{ly - 4}" r="6" fill="{c["ghidra"]}"/>')
    add(f'<text x="{lx + 128}" y="{ly}" font-size="12.5" fill="{c["ink2"]}">Ghidra 12.2</text>')
    add(f'<circle cx="{lx + 228}" cy="{ly - 4}" r="5" fill="{c["surface"]}" '
        f'stroke="{c["ghidra"]}" stroke-width="2"/>')
    add(f'<text x="{lx + 240}" y="{ly}" font-size="12.5" fill="{c["ink2"]}">'
        'Ghidra, stopped without output</text>')

    # Grid and axis.
    for seconds, label in TICKS:
        x = x_of(seconds)
        add(f'<line x1="{x:.1f}" y1="{TOP - 24}" x2="{x:.1f}" y2="{axis_y}" '
            f'stroke="{c["grid"]}" stroke-width="1"/>')
        add(f'<text x="{x:.1f}" y="{axis_y + 18}" font-size="12" text-anchor="middle" '
            f'fill="{c["muted"]}" style="font-variant-numeric: tabular-nums">{label}</text>')
    add(f'<line x1="{LEFT}" y1="{axis_y}" x2="{RIGHT}" y2="{axis_y}" stroke="{c["axis"]}" '
        'stroke-width="1"/>')

    # Rows.
    for i, r in enumerate(rows):
        y = TOP + ROW * i
        g = r["ghidra"]
        xf, xg = x_of(r["fd"]), x_of(g["seconds"])
        add(f'<text x="24" y="{y - 1}" font-size="13.5" font-weight="600" fill="{c["ink"]}">'
            f'{r["label"]}</text>')
        add(f'<text x="24" y="{y + 15}" font-size="11.5" fill="{c["muted"]}">{r["note"]}, '
            f'{r["functions"]:,} functions</text>')
        if g["text"]:
            add(f'<line x1="{xf:.1f}" y1="{y}" x2="{xg:.1f}" y2="{y}" stroke="{c["axis"]}" '
                'stroke-width="2"/>')
            # The ratio of the two numbers docs/BENCHMARK.md prints (Ghidra's time to three
            # digits, or to the second above 1,000 s).
            shown = round(g["seconds"]) if g["seconds"] >= 1000 else float(f'{g["seconds"]:.3g}')
            ratio = shown / r["fd"]
            add(f'<text x="{(xf + xg) / 2:.1f}" y="{y - 9}" font-size="13" font-weight="600" '
                f'text-anchor="middle" fill="{c["ink"]}">{ratio:.0f}× faster</text>')
            add(f'<circle cx="{xg:.1f}" cy="{y}" r="7" fill="{c["ghidra"]}" '
                f'stroke="{c["surface"]}" stroke-width="2"/>')
            add(f'<text x="{xg + 12:.1f}" y="{y + 4.5}" font-size="12.5" fill="{c["ink2"]}">'
                f'{duration(g["seconds"])}</text>')
        else:
            add(f'<circle cx="{xg:.1f}" cy="{y}" r="6" fill="{c["surface"]}" '
                f'stroke="{c["ghidra"]}" stroke-width="2"/>')
            add(f'<text x="{xg - 12:.1f}" y="{y + 4.5}" font-size="12.5" text-anchor="end" '
                f'fill="{c["ink2"]}">no text after {duration(g["seconds"])}</text>')
        add(f'<circle cx="{xf:.1f}" cy="{y}" r="7" fill="{c["fd"]}" stroke="{c["surface"]}" '
            'stroke-width="2"/>')
        add(f'<text x="{xf - 12:.1f}" y="{y + 4.5}" font-size="12.5" text-anchor="end" '
            f'fill="{c["ink2"]}">{duration(r["fd"])}</text>')

    # Footnotes.
    notes = [
        "Ghidra 12.2 headless at its defaults (import, auto-analysis, decompile-all); "
        "fast-decomp export.",
        "The same files on a 6-core VM with 11 GB of memory, Ghidra under an 8 GB cap.",
        "OpenTTD: Ghidra on one decompiler thread (six exceeded the cap). Godot: one Ghidra "
        "run hit the cap,",
        "the other stopped on an internal error during analysis. Details: docs/BENCHMARK.md",
    ]
    for k, note in enumerate(notes):
        add(f'<text x="24" y="{axis_y + 44 + 16 * k}" font-size="11.5" fill="{c["muted"]}">'
            f'{note}</text>')
    add('</svg>')
    return "\n".join(o) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--check", action="store_true",
                        help="compare with the committed files instead of writing them")
    args = parser.parse_args()
    rows = load()
    stale = []
    os.makedirs(OUT, exist_ok=True)
    for theme in THEMES:
        path = os.path.join(OUT, f"benchmark-speed-{theme}.svg")
        text = draw(rows, theme)
        if args.check:
            if not os.path.exists(path) or open(path).read() != text:
                stale.append(os.path.relpath(path, ROOT))
        else:
            with open(path, "w") as f:
                f.write(text)
            print(os.path.relpath(path, ROOT))
    if stale:
        print("stale (run scripts/bench/chart.py): " + ", ".join(stale))
        sys.exit(1)


if __name__ == "__main__":
    main()
