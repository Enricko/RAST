#!/usr/bin/env python3
"""Generate GitHub Traffic SVG badges using only GitHub REST API data."""

import argparse
from html import escape
import json
import os
from pathlib import Path
import re
import sys
from urllib.error import URLError
from urllib.request import Request, urlopen


def api(repo, path, token):
    headers = {
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "rast-repo-stats",
    }
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = Request(f"https://api.github.com/repos/{repo}/{path}", headers=headers)
    with urlopen(request, timeout=30) as response:
        return json.load(response)


def traffic_metric(repo, endpoint, token, include_uniques=False):
    if not token:
        print(f"::notice::RAST_TRAFFIC_TOKEN is not set; {endpoint} badge is pending.", file=sys.stderr)
        return "pending"
    try:
        data = api(repo, f"traffic/{endpoint}?per=day", token)
        count = data["count"]
        uniques = data["uniques"]
        if type(count) is not int or count < 0 or type(uniques) is not int or uniques < 0:
            raise ValueError(f"Invalid traffic {endpoint} payload")
        if include_uniques:
            return f"{count:,} ({uniques:,} unique)"
        return f"{count:,}"
    except (URLError, TimeoutError, KeyError, ValueError, TypeError) as error:
        # Do not log request data, token, or response body.
        status = getattr(error, "code", type(error).__name__)
        print(
            f"::warning::Cannot read GitHub Traffic {endpoint} ({status}); check repo access and token expiry.",
            file=sys.stderr,
        )
        return "unavailable"


def text_width(text):
    """Estimate pixel width in 11px Verdana for Shields-compatible flat badges."""
    width = 0.0
    for ch in text:
        if ch in "ilI.,:;!'|() ":
            width += 4.2
        elif ch in "fjrt-":
            width += 5.0
        elif ch in "mwMW":
            width += 9.5
        elif ch.isupper():
            width += 7.6
        else:
            width += 6.6
    return int(round(width)) + 14


def badge(label, value, color):
    left = text_width(label)
    right = text_width(value)
    width = left + right
    label_esc, value_esc = escape(label), escape(value)
    left_center = left * 5
    right_center = (left + right / 2) * 10
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-label="{label_esc}: {value_esc}">
  <title>{label_esc}: {value_esc}</title>
  <linearGradient id="s" x2="0" y2="100%">
    <stop offset="0" stop-color="#bbb" stop-opacity=".1"/>
    <stop offset="1" stop-opacity=".1"/>
  </linearGradient>
  <clipPath id="r">
    <rect width="{width}" height="20" rx="3" fill="#fff"/>
  </clipPath>
  <g clip-path="url(#r)">
    <rect width="{left}" height="20" fill="#555"/>
    <rect x="{left}" width="{right}" height="20" fill="{color}"/>
    <rect width="{width}" height="20" fill="url(#s)"/>
  </g>
  <g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" text-rendering="geometricPrecision" font-size="110">
    <text aria-hidden="true" x="{left_center}" y="150" fill="#010101" fill-opacity=".3" transform="scale(.1)">{label_esc}</text>
    <text x="{left_center}" y="140" fill="#fff" transform="scale(.1)">{label_esc}</text>
    <text aria-hidden="true" x="{int(right_center)}" y="150" fill="#010101" fill-opacity=".3" transform="scale(.1)">{value_esc}</text>
    <text x="{int(right_center)}" y="140" fill="#fff" transform="scale(.1)">{value_esc}</text>
  </g>
</svg>
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+", args.repo):
        parser.error("--repo must be OWNER/NAME")

    token = os.environ.get("GH_TRAFFIC_TOKEN")
    clones = traffic_metric(args.repo, "clones", token, include_uniques=True)
    views = traffic_metric(args.repo, "views", token, include_uniques=False)

    args.out.mkdir(parents=True, exist_ok=True)
    for name, label, value, color in (
        ("clones", "clones (14d)", clones, "#0d9488"),
        ("views", "repo views (14d)", views, "#2759a0"),
    ):
        if value in {"pending", "unavailable"}:
            color = "#5e6269"
        (args.out / f"{name}.svg").write_text(badge(label, value, color))


if __name__ == "__main__":
    main()
