"""Render the measured LLVM line coverage for the README and CI summary."""

import json
import math
import os
import sys
from pathlib import Path


def render(report):
    lines = report["data"][0]["totals"]["lines"]
    total, covered = lines["count"], lines["covered"]
    if total <= 0 or not 0 <= covered <= total:
        raise ValueError("Coverage must contain a valid, nonempty line count")
    percent = 100 * covered / total
    if not math.isfinite(percent):
        raise ValueError("Coverage percentage must be finite")
    label = f"{percent:.1f}%"
    color = "#4c1" if percent >= 80 else "#dfb317" if percent >= 60 else "#e05d44"
    svg = f'''<svg xmlns="http://www.w3.org/2000/svg" width="126" height="20" role="img" aria-label="line coverage: {label}">
<title>line coverage: {label}</title>
<rect width="81" height="20" fill="#555"/>
<rect x="81" width="45" height="20" fill="{color}"/>
<g fill="#fff" text-anchor="middle" font-family="Verdana,DejaVu Sans,sans-serif" font-size="11">
<text x="40.5" y="14">line coverage</text><text x="103.5" y="14">{label}</text>
</g></svg>
'''
    return svg, f"Line coverage: **{label}** ({covered:,}/{total:,} lines)."


if __name__ == "__main__":
    svg, summary = render(json.loads(Path(sys.argv[1]).read_text()))
    Path(sys.argv[2]).write_text(svg)
    print(summary)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(path, "a") as output:
            output.write(summary + "\n\nDownload the coverage-report artifact for the HTML report.\n")
