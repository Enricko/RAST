#!/usr/bin/env python3
"""Generate repository activity badges using only GitHub REST API data."""

import argparse
from datetime import datetime, timedelta, timezone
from html import escape
import json
import os
from pathlib import Path
import re
import sys
from urllib.error import URLError
from urllib.request import Request, urlopen

CORE_BINARIES = {"rast-linux-x86_64", "rast-linux-aarch64"}
CORE_TAG = re.compile(r"v\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?")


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


def download_snapshot(repo, token):
    counts = {}
    page = 1
    while True:
        releases = api(repo, f"releases?per_page=100&page={page}", token)
        for release in releases:
            if release["draft"] or not CORE_TAG.fullmatch(release["tag_name"]):
                continue
            # Core releases publish a small fixed asset list. The release
            # response includes those assets, including their download counts.
            for asset in release["assets"]:
                if asset["name"] in CORE_BINARIES:
                    counts[str(asset["id"])] = asset["download_count"]
        if len(releases) < 100:
            break
        page += 1
    if not counts:
        raise RuntimeError("No core release binaries found; refusing to publish zero downloads")
    return counts


def weekly_downloads(current, baseline):
    if baseline is None:
        return "pending"
    if any(current.get(asset, -1) < count for asset, count in baseline.items()):
        # A missing or reset asset makes the historic delta unreliable.
        return "unavailable"
    return f"{sum(current.values()) - sum(baseline.values()):,}"


def traffic_views(repo, token):
    if not token:
        print("::notice::RAST_TRAFFIC_TOKEN is not set; repository views badge is pending.", file=sys.stderr)
        return "pending"
    try:
        count = api(repo, "traffic/views?per=day", token)["count"]
        if type(count) is not int or count < 0:
            raise ValueError("Invalid traffic count")
        return f"{count:,}"
    except (URLError, TimeoutError, KeyError, ValueError, TypeError) as error:
        # Do not log request data, token, or response body.
        status = getattr(error, "code", type(error).__name__)
        print(f"::warning::Cannot read GitHub Traffic ({status}); check repo access and token expiry.", file=sys.stderr)
        return "unavailable"


def badge(label, value, color):
    left, right = len(label) * 7 + 14, len(value) * 7 + 14
    width = left + right
    label, value = escape(label), escape(value)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-labelledby="title">
  <title id="title">{label}: {value}</title>
  <rect width="{width}" height="20" rx="3" fill="#414952"/>
  <path d="M{left} 0H{width - 3}q3 0 3 3v14q0 3-3 3H{left}z" fill="{color}"/>
  <g fill="#fff" text-anchor="middle" font-family="Verdana, sans-serif" font-size="11">
    <text x="{left / 2}" y="14">{label}</text>
    <text x="{left + right / 2}" y="14">{value}</text>
  </g>
</svg>
'''


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--history", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    if not re.fullmatch(r"[A-Za-z0-9-]+/[A-Za-z0-9_.-]+", args.repo):
        parser.error("--repo must be OWNER/NAME")
    today = datetime.now(timezone.utc).date()
    history = json.loads(args.history.read_text()) if args.history.exists() else {}
    current = download_snapshot(args.repo, os.environ.get("GH_RELEASE_TOKEN"))
    weekly = weekly_downloads(current, history.get((today - timedelta(days=7)).isoformat()))
    history[today.isoformat()] = current
    cutoff = (today - timedelta(days=30)).isoformat()
    history = {day: data for day, data in history.items() if day >= cutoff}
    views = traffic_views(args.repo, os.environ.get("GH_TRAFFIC_TOKEN"))
    args.out.mkdir(parents=True, exist_ok=True)
    (args.out / "history.json").write_text(json.dumps(history, sort_keys=True, separators=(",", ":")) + "\n")
    for name, label, value, color in (
        ("downloads-weekly", "Downloads (7d)", weekly, "#1b6d43"),
        ("downloads-total", "Downloads (all time)", f"{sum(current.values()):,}", "#1b6d43"),
        ("views", "Repo views (14d)", views, "#2759a0"),
    ):
        if value in {"pending", "unavailable"}:
            color = "#5e6269"
        (args.out / f"{name}.svg").write_text(badge(label, value, color))


if __name__ == "__main__":
    main()
