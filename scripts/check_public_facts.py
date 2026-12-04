#!/usr/bin/env python3
"""Fail when Kaku's public facts drift from its latest GitHub release."""

from __future__ import annotations

import json
import os
import re
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
REPOSITORY = "tw93/Kaku"


def latest_release_version() -> str:
    override = os.environ.get("KAKU_LATEST_RELEASE")
    if override:
        return override.lstrip("Vv")

    request = urllib.request.Request(
        f"https://api.github.com/repos/{REPOSITORY}/releases/latest",
        headers={"Accept": "application/vnd.github+json", "User-Agent": "kaku-site-fact-check"},
    )
    token = os.environ.get("GITHUB_TOKEN")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=15) as response:
        payload = json.load(response)
    return payload["tag_name"].lstrip("Vv")


def public_text() -> str:
    paths = [
        *ROOT.glob("*.html"),
        *ROOT.glob("*.md"),
        *ROOT.glob("*.txt"),
        *ROOT.glob("*.json"),
        *ROOT.glob("docs/**/*"),
        *ROOT.glob("zh/**/*"),
    ]
    return "\n".join(
        path.read_text(encoding="utf-8")
        for path in paths
        if path.is_file() and path.suffix in {".html", ".md", ".txt", ".json"}
    )


# Every "current version" pointer on the site, the list in .agents/skills/product-docs (Workflow step 5).
# Each pattern must match exactly once and capture the version; historical mentions are not listed.
CURRENT_VERSION_POINTERS = {
    "index.html": r'"softwareVersion": "([0-9.]+)"',
    "zh/index.html": r'"softwareVersion": "([0-9.]+)"',
    "compare.html": r'<th scope="row">Stable \([^)]*\)</th>\s*<td>([0-9.]+)</td>',
    "zh/compare.html": r'<th scope="row">稳定版（[^）]*）</th>\s*<td>([0-9.]+)</td>',
    "compare.md": r"^\| Stable \([^)]*\) \| ([0-9.]+) \|",
    "zh/compare.md": r"^\| 稳定版（[^）]*） \| ([0-9.]+) \|",
    "content/blog/best-terminal-for-mac.en.md": r"^\| Kaku \| ([0-9.]+) \|",
    "content/blog/best-terminal-for-mac.zh.md": r"^\| Kaku \| ([0-9.]+) \|",
    "docs/features.html": r'<span class="tok-b">version</span>\s*<span class="tok-c">-- e\.g\. "([0-9.]+)"</span>',
    "zh/docs/features.html": r'<span class="tok-b">version</span>\s*<span class="tok-c">-- e\.g\. "([0-9.]+)"</span>',
    "docs/features.md": r'get version\s+-- e\.g\. "([0-9.]+)"',
    "zh/docs/features.md": r'get version\s+-- e\.g\. "([0-9.]+)"',
}


def check_current_version_pointers(site_version: str) -> None:
    for rel, pattern in CURRENT_VERSION_POINTERS.items():
        found = re.findall(pattern, (ROOT / rel).read_text(encoding="utf-8"), re.MULTILINE)
        if len(found) != 1:
            raise SystemExit(f"{rel}: expected one current-version pointer, found {len(found)}; update CURRENT_VERSION_POINTERS")
        if found[0] != site_version:
            raise SystemExit(f"{rel} publishes {found[0]} as the current version, but agent.json publishes {site_version}")


def main() -> int:
    agent = json.loads((ROOT / "agent.json").read_text(encoding="utf-8"))
    site_version = agent["product"]["version"]
    release_version = latest_release_version()
    if site_version != release_version:
        raise SystemExit(
            f"agent.json publishes {site_version}, but the latest GitHub release is {release_version}"
        )

    llms_full = (ROOT / "llms-full.txt").read_text(encoding="utf-8")
    if f"Latest version: {site_version}" not in llms_full:
        raise SystemExit("llms-full.txt does not publish the agent.json version")
    check_current_version_pointers(site_version)
    if "Pane input broadcast was removed in v0.19.0 for safety" not in llms_full:
        raise SystemExit("llms-full.txt must state that pane input broadcast was removed")

    removed = {item["name"]: item for item in agent.get("removedFeatures", [])}
    if removed.get("pane input broadcast", {}).get("removedIn") != "0.19.0":
        raise SystemExit("agent.json must keep the pane input broadcast removal fact")

    text = public_text()
    active_broadcast_claims = [
        r"broadcast input across panes",
        r"Broadcast input to (?:current|all)",
        r"广播输入到",
        r"输入广播到",
    ]
    for pattern in active_broadcast_claims:
        if re.search(pattern, text, re.IGNORECASE):
            raise SystemExit(f"removed pane input broadcast is still advertised: {pattern}")

    legacy = "https://yobi.tw93.fun/projects/kaku"
    if legacy in text:
        raise SystemExit(f"legacy human product URL remains: {legacy}")

    # Granted consent writes _ga whatever else the config says; denied writes none and reports nothing.
    if "analytics_storage: 'granted'" not in (ROOT / "navigation.js").read_text(encoding="utf-8"):
        raise SystemExit("analytics consent changed: re-measure cookies and update /privacy")
    for page in ("privacy.html", "zh/privacy.html"):
        if "<code>_ga</code>" not in (ROOT / page).read_text(encoding="utf-8"):
            raise SystemExit(f"{page} must name the _ga cookies Google Analytics sets")

    print(f"public facts match Kaku {site_version}; removed features are not advertised")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
