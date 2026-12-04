#!/usr/bin/env python3
"""Source patterns the guides forbid, held by a gate instead of prose alone.

    python3 scripts/check_source_bans.py [--self-test]

Each rule below is written in AGENTS.md or a nested guide and is mechanical enough that a pattern decides it:

- `cfg(windows)` / `target_os = "windows"` outside `deps/`: Kaku is macOS-only and the Windows code was
  removed on 2026-10-13 (AGENTS.md Working Rules). Vendored crates under `deps/` keep theirs.
- `rust-i18n` in any Cargo.toml: the UI localization was reverted on 2026-05-18 (AGENTS.md Working Rules).
- `enum ProviderKind` under `kaku/src/ai_config/`: no pre-baked provider abstraction (AGENTS.md Working Rules).
- `KAKU_UPDATE_AUTO_CONFIRM=1` is set only in `kaku-gui/src/frontend.rs`, the overlay-confirmed update path
  (kaku-gui/AGENTS.md Practical Rules). Reading the variable, and a message telling the user how to set it,
  are not setting it. Rust, shell, Python and Lua sources are scanned.
- The hang-sample prefix written by `kaku-gui/src/stall_watchdog.rs` and collected by `kaku/src/diagnostics.rs`
  must be the same string (AGENTS.md Current Risk Areas, `.claude/references/doctor-hang.md`).
- No guidance file states the current `config_version`; it goes stale between releases (AGENTS.md Current Risk
  Areas). `assets/shell-integration/config_version.txt` is the only place the number lives.

Comments are stripped before matching (Rust `//` and nested `/* */`, TOML, shell and Python `#`, Lua `--`),
so a comment that names a pattern does not trip it. Known limits: a Rust `cfg` predicate is followed for at most
300 characters across lines; the shell and Python forms cover assignment, `export`, `env`, `os.environ`,
`putenv`, `setdefault` and dict keys, not a name built at run time.
An allowlist only shrinks: a listed file that no longer matches fails until its entry is dropped.
"""
import functools
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

WINDOWS_CFG = re.compile(
    r"\bcfg(?:_attr)?!?\((?:[^\];{}]){0,300}?(?<![\w\"])windows(?![\w\"])"
    r"|\btarget_(?:os|family)\s*=\s*\"windows\""
)
RUST_I18N = re.compile(r"^\s*\[?[\w.\-]*\brust-i18n\b|\bpackage\s*=\s*\"rust-i18n\"", re.M)
PROVIDER_KIND = re.compile(r"\benum\s+ProviderKind\b")
VAR = "KAKU_UPDATE_AUTO_CONFIRM"
# Setting forms only: a command string that starts with the assignment, set_var, Command::env(s).
AUTO_CONFIRM_RUST = re.compile(
    rf"\"{VAR}=1"
    rf"|\bset_var\(\s*\"{VAR}\""
    rf"|\.envs?\(\s*\[?\s*\(?\s*\"{VAR}\""
)
AUTO_CONFIRM_SHELL = re.compile(
    rf"^\s*(?:export\s+)?{VAR}="
    rf"|[;&|(]\s*{VAR}="
    rf"|\benv\s+(?:-\S+\s+)*(?:\w+=\S*\s+)*{VAR}=",
    re.M,
)
AUTO_CONFIRM_PYTHON = re.compile(
    rf"[\"']{VAR}[\"']\s*(?:\]\s*=(?!=)|:)"
    rf"|[\"']{VAR}=1"
    rf"|\b(?:putenv|setdefault)\(\s*[\"']{VAR}[\"']"
)
AUTO_CONFIRM_LUA = re.compile(rf"{VAR}\s*=(?!=)")
AUTO_CONFIRM_FILES = {"kaku-gui/src/frontend.rs"}
HANG_PREFIXES = {
    "kaku-gui/src/stall_watchdog.rs": re.compile(r"\bCAPTURE_PREFIX\s*:\s*&str\s*=\s*\"([^\"]*)\""),
    "kaku/src/diagnostics.rs": re.compile(r"\bHANG_CAPTURE_PREFIX\s*:\s*&str\s*=\s*\"([^\"]*)\""),
}
CONFIG_VERSION_FILE = "assets/shell-integration/config_version.txt"
CONFIG_VERSION_LINE = re.compile(r"config[_ ]version", re.I)


@functools.lru_cache(maxsize=None)
def strip_rust_comments(text: str) -> str:
    """Drop `//` and nested `/* */` comments, keeping strings, raw strings and char literals intact."""
    out, i, n = [], 0, len(text)
    while i < n:
        ch = text[i]
        if text.startswith("//", i):
            while i < n and text[i] != "\n":
                i += 1
        elif text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    if text[i] == "\n":
                        out.append("\n")
                    i += 1
        elif ch == "r" and re.match(r'r#*"', text[i:]) and not (i and (text[i - 1].isalnum() or text[i - 1] == "_")):
            hashes = re.match(r"r(#*)\"", text[i:]).group(1)
            close = text.find('"' + hashes, i + 2 + len(hashes))
            close = n if close == -1 else close + 1 + len(hashes)
            out.append(text[i:close])
            i = close
        elif ch == '"':
            j = i + 1
            while j < n and text[j] != '"':
                j += 2 if text[j] == "\\" else 1
            out.append(text[i : j + 1])
            i = j + 1
        elif ch == "'":
            lit = re.match(r"'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'", text[i:])
            if lit:
                out.append(lit.group(0))
                i += len(lit.group(0))
            else:
                out.append(ch)
                i += 1
        else:
            out.append(ch)
            i += 1
    return "".join(out)


@functools.lru_cache(maxsize=None)
def strip_hash_comments(text: str) -> str:
    return "\n".join(re.sub(r"(^|\s)#.*$", r"\1", line) for line in text.split("\n"))


@functools.lru_cache(maxsize=None)
def strip_lua_comments(text: str) -> str:
    text = re.sub(r"--\[(=*)\[.*?\]\1\]", "", text, flags=re.S)
    return "\n".join(re.sub(r"--.*$", "", line) for line in text.split("\n"))


def is_guidance(rel: str) -> bool:
    if rel.startswith("deps/"):
        return False
    return (
        rel == "AGENTS.md"
        or rel.endswith("/AGENTS.md")
        or rel.startswith((".claude/rules/", ".claude/references/", ".agents/skills/"))
    ) and rel.endswith(".md")


@functools.lru_cache(maxsize=None)
def scan_file(rel: str, text: str) -> tuple[tuple[str, ...], bool]:
    """Per-file findings and whether the file sets the auto-confirm variable (cached for the self-test)."""
    found = []
    sets_auto_confirm = False
    vendored = rel.startswith("deps/")
    if rel.endswith(".rs"):
        code = strip_rust_comments(text)
        if not vendored and WINDOWS_CFG.search(code):
            found.append(f"{rel}: Windows cfg outside deps/; Kaku is macOS-only")
        if rel.startswith("kaku/src/ai_config/") and PROVIDER_KIND.search(code):
            found.append(f"{rel}: enum ProviderKind; move one concrete provider at a time instead")
        sets_auto_confirm = not vendored and bool(AUTO_CONFIRM_RUST.search(code))
    elif rel.endswith((".sh", ".bash", ".zsh")) and not vendored:
        sets_auto_confirm = bool(AUTO_CONFIRM_SHELL.search(strip_hash_comments(text)))
    elif rel.endswith(".py") and not vendored:
        sets_auto_confirm = bool(AUTO_CONFIRM_PYTHON.search(strip_hash_comments(text)))
    elif rel.endswith(".lua") and not vendored:
        sets_auto_confirm = bool(AUTO_CONFIRM_LUA.search(strip_lua_comments(text)))
    if Path(rel).name == "Cargo.toml":
        code = strip_hash_comments(text)
        if RUST_I18N.search(code):
            found.append(f"{rel}: depends on rust-i18n; UI strings stay English literals")
        if not vendored and WINDOWS_CFG.search(code):
            found.append(f"{rel}: Windows target table outside deps/; Kaku is macOS-only")
    return tuple(found), sets_auto_confirm


def problems(files: dict[str, str]) -> list[str]:
    found = []
    auto_confirm_hits = set()
    for rel, text in sorted(files.items()):
        file_found, sets_auto_confirm = scan_file(rel, text)
        found.extend(file_found)
        if sets_auto_confirm:
            auto_confirm_hits.add(rel)
    for rel in sorted(auto_confirm_hits - AUTO_CONFIRM_FILES):
        found.append(f"{rel}: sets KAKU_UPDATE_AUTO_CONFIRM=1; only the overlay-confirmed path in kaku-gui/src/frontend.rs may")
    for rel in sorted(AUTO_CONFIRM_FILES - auto_confirm_hits):
        found.append(f"{rel}: listed for KAKU_UPDATE_AUTO_CONFIRM=1 but no longer sets it; drop the entry")

    prefixes = {}
    for rel, regex in HANG_PREFIXES.items():
        match = regex.search(files.get(rel, ""))
        if not match:
            found.append(f"{rel}: hang-sample prefix constant not found; update this gate with the rename")
        else:
            prefixes[rel] = match.group(1)
    if len(prefixes) == 2 and len(set(prefixes.values())) != 1:
        found.append(f"hang-sample prefixes differ: {prefixes}; rename both together")

    version = files.get(CONFIG_VERSION_FILE, "").strip()
    if not re.fullmatch(r"\d+", version):
        found.append(f"{CONFIG_VERSION_FILE}: expected a bare integer, got {version!r}")
    else:
        number = re.compile(rf"(?<![\w#\-])(?<!\d\.){version}(?![\w%])(?!\.\d)")
        for rel, text in sorted(files.items()):
            if not is_guidance(rel):
                continue
            for lineno, line in enumerate(text.split("\n"), 1):
                if CONFIG_VERSION_LINE.search(line) and number.search(line):
                    found.append(f"{rel}:{lineno}: states the current config_version {version}; point at {CONFIG_VERSION_FILE}")
    return found


def load() -> dict[str, str]:
    listed = subprocess.run(["git", "ls-files"], cwd=ROOT, capture_output=True, text=True, check=True).stdout.split()
    extra = [p.relative_to(ROOT).as_posix() for d in (".claude/rules", ".claude/references") for p in (ROOT / d).glob("*.md")]
    files = {}
    for rel in sorted(set(listed) | set(extra)):
        keep = rel.endswith((".rs", ".sh", ".bash", ".zsh", ".py", ".lua")) or Path(rel).name == "Cargo.toml"
        keep = keep or rel == CONFIG_VERSION_FILE or is_guidance(rel)
        path = ROOT / rel
        # This gate's own self-test samples name every pattern.
        if rel == "scripts/check_source_bans.py":
            continue
        if keep and path.is_file():
            files[rel] = path.read_text(encoding="utf-8", errors="replace")
    return files


def self_test() -> int:
    base = load()
    if problems(base):
        print("self-test: the current tree is not clean")
        return 1
    version = base[CONFIG_VERSION_FILE].strip()
    cases = {
        "cfg(windows) attribute": ("kaku/src/new.rs", "#[cfg(windows)]\nfn f() {}\n"),
        "cfg(any(windows))": ("kaku-gui/src/new.rs", "#[cfg(any(unix, windows))]\nfn f() {}\n"),
        "cfg!(windows)": ("mux/src/new.rs", "fn f() -> bool { cfg!(windows) }\n"),
        "target_os windows": ("term/src/new.rs", '#[cfg(target_os = "windows")]\nfn f() {}\n'),
        "windows target table": ("window/Cargo.toml", "[target.'cfg(windows)'.dependencies]\nwinapi = \"0.3\"\n"),
        "rust-i18n dependency": ("kaku-gui/Cargo.toml", '[dependencies]\nrust-i18n = "3"\n'),
        "rust-i18n in deps": ("deps/new/Cargo.toml", '[dependencies.rust-i18n]\nversion = "3"\n'),
        "enum ProviderKind": ("kaku/src/ai_config/kind.rs", "pub enum ProviderKind { Assistant }\n"),
        "auto-confirm command": ("kaku/src/new.rs", 'let cmd = format!("{}{}", "KAKU_UPDATE_AUTO_CONFIRM=1 ", bin);\n'),
        "auto-confirm set_var": ("kaku-gui/src/new.rs", 'std::env::set_var("KAKU_UPDATE_AUTO_CONFIRM", "1");\n'),
        "auto-confirm Command::env": ("kaku-gui/src/new.rs", 'cmd.env("KAKU_UPDATE_AUTO_CONFIRM", "1");\n'),
        "auto-confirm shell": ("scripts/new.sh", "#!/bin/bash\nexport KAKU_UPDATE_AUTO_CONFIRM=1\n"),
        "auto-confirm entry stale": ("kaku-gui/src/frontend.rs", "fn f() {}\n"),
        "hang prefix differs": ("kaku/src/diagnostics.rs", 'const HANG_CAPTURE_PREFIX: &str = "kaku-stall-";\n'),
        "config_version in a guide": ("AGENTS.md", f"- The current config_version is {version}.\n"),
        "config_version in a rule": (".claude/rules/new.md", f"`config_version` {version} added a key.\n"),
        "target_family windows": ("term/src/new.rs", '#[cfg(target_family = "windows")]\nfn f() {}\n'),
        "cfg_attr(windows)": ("term/src/new.rs", '#[cfg_attr(windows, path = "win.rs")]\nmod imp;\n'),
        "multi-line cfg(any)": ("mux/src/new.rs", "#[cfg(any(\n    unix,\n    windows\n))]\nfn f() {}\n"),
        "long cfg predicate": ("mux/src/new.rs", '#[cfg(all(\n    feature = "remote",\n    any(target_os = "linux", target_arch = "x86_64", target_env = "gnu", windows)\n))]\nfn f() {}\n'),
        "cfg after a glob string": ("mux/src/new.rs", 'const G: &str = "src/*.rs";\n#[cfg(windows)]\nfn f() {}\n'),
        "cfg after a quote char": ("mux/src/new.rs", "const Q: char = '\"';\n#[cfg(windows)]\nfn f() {}\n"),
        "rust-i18n package rename": ("kaku/Cargo.toml", '[dependencies]\ni18n = { package = "rust-i18n", version = "3" }\n'),
        "auto-confirm Command::envs": ("kaku/src/new.rs", 'cmd.envs([("KAKU_UPDATE_AUTO_CONFIRM", "1")]);\n'),
        "auto-confirm shell after ;": ("scripts/new.sh", "cd dist; KAKU_UPDATE_AUTO_CONFIRM=1 kaku update\n"),
        "auto-confirm shell env": ("scripts/new.sh", "env -i KAKU_UPDATE_AUTO_CONFIRM=1 kaku update\n"),
        "auto-confirm shell prefix": ("scripts/new.sh", "KAKU_UPDATE_AUTO_CONFIRM=1 kaku update\n"),
        "auto-confirm python environ": ("scripts/new.py", 'os.environ["KAKU_UPDATE_AUTO_CONFIRM"] = "1"\n'),
        "auto-confirm python env dict": ("scripts/new.py", 'subprocess.run(cmd, env={"KAKU_UPDATE_AUTO_CONFIRM": "1"})\n'),
        "auto-confirm python putenv": ("scripts/new.py", 'os.putenv("KAKU_UPDATE_AUTO_CONFIRM", "1")\n'),
        "auto-confirm python command": ("scripts/new.py", 'cmd = "KAKU_UPDATE_AUTO_CONFIRM=1 kaku update"\n'),
        "auto-confirm lua": ("scripts/new.lua", 'os.execute("KAKU_UPDATE_AUTO_CONFIRM=1 kaku update")\n'),
    }
    negatives = {
        "comment naming cfg(windows)": ("kaku/src/new.rs", "// no #[cfg(windows)] here, Kaku is macOS-only\nfn f() {}\n"),
        "runtime triple check": ("window/build.rs", 'fn main() { if target.contains("windows") {} }\n'),
        "message telling the user": ("kaku/src/new.rs", 'println!("Re-run with KAKU_UPDATE_AUTO_CONFIRM=1 set");\n'),
        "reading the variable": ("kaku/src/new.rs", 'if std::env::var_os("KAKU_UPDATE_AUTO_CONFIRM").is_some() {}\n'),
        "version number elsewhere": ("AGENTS.md", f"- Issue #{version} and V0.{version}.0 are not config versions.\n"),
        "vendored windows cfg": ("deps/new/src/lib.rs", "#[cfg(windows)]\nfn f() {}\n"),
        "block comment": ("kaku/src/new.rs", "/* #[cfg(windows)] was removed\n   on 2026-10-13 */\nfn f() {}\n"),
        "nested block comment": ("kaku/src/new.rs", "/* outer /* inner */ #[cfg(windows)] */\nfn f() {}\n"),
        "line comment after a quote char": ("kaku/src/new.rs", "const Q: char = '\"'; // #[cfg(windows)]\n"),
        "python reads the variable": ("scripts/new.py", 'if os.environ.get("KAKU_UPDATE_AUTO_CONFIRM") == "1":\n    pass\n'),
        "python compares it": ("scripts/new.py", 'ok = os.environ["KAKU_UPDATE_AUTO_CONFIRM"] == "1"\n'),
        "python comment": ("scripts/new.py", "# never set KAKU_UPDATE_AUTO_CONFIRM=1 here\n"),
        "shell comment": ("scripts/new.sh", "# KAKU_UPDATE_AUTO_CONFIRM=1 is set only by the overlay\n"),
        "lua comment": ("scripts/new.lua", "-- KAKU_UPDATE_AUTO_CONFIRM=1 is not set here\n"),
    }
    failed = 0
    for name, (rel, text) in cases.items():
        trial = dict(base)
        trial[rel] = text
        if not problems(trial):
            print(f"self-test: {name} was not caught")
            failed = 1
    for name, (rel, text) in negatives.items():
        trial = dict(base)
        trial[rel] = trial.get(rel, "") + "\n" + text
        if problems(trial):
            print(f"self-test: {name} was flagged but is allowed: {problems(trial)}")
            failed = 1
    print("source-bans-self-test-ok" if not failed else "source-bans-self-test-failed")
    return failed


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    found = problems(load())
    if found:
        print("source bans:")
        for line in found:
            print(f"  {line}")
        return 1
    print("source-bans-ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
