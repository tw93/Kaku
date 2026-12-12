#!/usr/bin/env python3
"""Agent guidance stays inside the context Claude Code actually delivers.

    python3 scripts/check_guidance_budget.py

A path-scoped rule in .claude/rules is injected whole every time a matching file is touched, and the
injection is cut at about 150,000 characters with no warning. AGENTS.md loads at the start of every
session, and a nested AGENTS.md loads with its directory. So:

- every rule stays under HARD_CAP, well below the truncation point;
- a rule over TARGET may not grow past the ceiling recorded below, and neither may a guide that has one;
- a ceiling only ever moves down: lower it in the same commit that shrinks its file, and raise it only
  with the maintainer's approval in that change; a ceiling whose file is gone fails;
- every `paths:` glob in .claude/rules matches at least one tracked file, so no rule silently stops loading;
- every .claude/rules and .claude/references file is named in the root AGENTS.md, since Codex reads them
  only through that routing;
- every .agents/skills entry resolves to a SKILL.md.

Sizes are Python string lengths, the unit the injection limit was measured in.
"""
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HARD_CAP = 140_000
TARGET = 60_000
CEILINGS = {
    ".claude/rules/remote.md": 42_381,
    "AGENTS.md": 24_530,
    "kaku-gui/AGENTS.md": 19_529,
}


def glob_regex(pattern: str) -> re.Pattern:
    out, i = "", 0
    while i < len(pattern):
        if pattern.startswith("**/", i):
            out, i = out + "(?:.*/)?", i + 3
        elif pattern.startswith("**", i):
            out, i = out + ".*", i + 2
        elif pattern[i] == "*":
            out, i = out + "[^/]*", i + 1
        elif pattern[i] == "?":
            out, i = out + "[^/]", i + 1
        else:
            out, i = out + re.escape(pattern[i]), i + 1
    return re.compile(out + r"\Z")


def rule_globs(text: str) -> list[str]:
    match = re.match(r"---\n(.*?)\n---", text, re.S)
    if not match:
        return []
    return re.findall(r"^\s*-\s*[\"']?([^\"'\n]+?)[\"']?\s*$", match.group(1), re.M)


def main() -> int:
    failures = []
    rules = sorted((ROOT / ".claude" / "rules").glob("*.md"))
    for path in rules + [ROOT / rel for rel in CEILINGS if not rel.startswith(".claude/rules/")]:
        if not path.exists():
            continue
        rel = path.relative_to(ROOT).as_posix()
        size = len(path.read_text(encoding="utf-8"))
        ceiling = CEILINGS.get(rel)
        is_rule = rel.startswith(".claude/rules/")
        if is_rule and size > HARD_CAP:
            failures.append(f"{rel}: {size} chars, over the {HARD_CAP} hard cap (injection is cut near 150,000)")
        elif ceiling is not None and size > ceiling:
            failures.append(f"{rel}: {size} chars, grew past its ceiling {ceiling}")
        elif ceiling is None and is_rule and size > TARGET:
            failures.append(f"{rel}: {size} chars, over the {TARGET} target with no recorded ceiling")
    for rel in CEILINGS:
        if not (ROOT / rel).exists():
            failures.append(f"{rel}: has a ceiling but no file; drop the entry")

    tracked = subprocess.run(["git", "ls-files"], cwd=ROOT, capture_output=True, text=True, check=True).stdout.split()
    for path in rules:
        rel = path.relative_to(ROOT).as_posix()
        globs = rule_globs(path.read_text(encoding="utf-8"))
        if not globs:
            failures.append(f"{rel}: no paths: frontmatter, so Claude Code never injects it")
        for pattern in globs:
            regex = glob_regex(pattern)
            if not any(regex.match(f) for f in tracked):
                failures.append(f"{rel}: paths glob {pattern!r} matches no tracked file")

    agents = (ROOT / "AGENTS.md").read_text(encoding="utf-8")
    routed = rules + sorted((ROOT / ".claude" / "references").glob("*.md"))
    for path in routed:
        rel = path.relative_to(ROOT).as_posix()
        if f"`{rel}`" not in agents:
            failures.append(f"{rel}: not named in AGENTS.md; add a one-line trigger so Codex can reach it")

    skills = ROOT / ".agents" / "skills"
    if skills.is_dir():
        for entry in sorted(skills.iterdir()):
            if not (entry / "SKILL.md").is_file():
                failures.append(f"{entry.relative_to(ROOT).as_posix()}: does not resolve to a SKILL.md")

    if failures:
        print("guidance budget check failed; move history and per-incident detail to .claude/references or turn the rule into a test:")
        for line in failures:
            print(f"  {line}")
        return 1
    print("guidance-budget-ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
