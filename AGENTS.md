# Kaku Agent Guide

Kaku is a macOS-native terminal emulator derived from WezTerm and shaped around AI-assisted terminal workflows. This guide is the shared operating context for agents working in this repository.

## Repository Map

- `kaku/` - CLI entry points, command flows, and user-facing configuration commands.
- `kaku-gui/` - GUI, rendering, window lifecycle, input, mouse handling, AI chat, and the `k` helper binary.
- `mux/` - tabs, panes, domains, and client/server state.
- `term/` - terminal emulation and screen buffer behavior.
- `termwiz/` - terminal UI primitives.
- `config/` - Lua config loading, schema behavior, proxy settings, and versioned defaults.
- `window/` - platform windowing layer.
- `lua-api-crates/` - Rust-to-Lua API bindings.
- `crates/` - shared utility crates, including Kaku-specific AI helpers.
- `assets/` - app resources, bundled config, shell integration, and vendor assets.
- `scripts/` - build, release, and validation helpers.
- `docs/` - user and developer documentation.
- `.agents/skills/` - the canonical and tracked home for project skills: `release` and `bugs`. The website skill `product-docs` lives with the site on the `vercel` branch, in `.agents/skills/product-docs` of that branch's checkout (kept beside this one as `kaku-site`). `.claude/` is gitignored except for the force-added files in `.claude/rules/` and `.claude/references/`; its skill entries may be relative symlinks or ignored private overrides. Do not cite, copy, or edit an ignored `.claude/skills/` directory as project truth. Put durable skill changes in `.agents/skills/` first, then update a symlink when that entry is actually a link.
- `.github/workflows/` - `checks.yml` holds the fast gates on pushes to `main` and on pull requests (a docs-only change gets no CI, except guidance files and the files a check reads), `build-validation.yml` the release-shaped builds; jobs, the path filter, runner limits and the release preflight that reads them are in `.claude/rules/ci.md`.
- `.github/RELEASE_NOTES.md` - source for the GitHub Release title and body.

## Commands

```bash
make fmt
make fmt-check
make check
make test
make dev
make app
./scripts/build.sh
./scripts/check_config_release_readiness.sh
./scripts/check_release_config.sh
./scripts/check_release_notes.sh
```

`make build`, `make check`, `make test` and `scripts/build.sh` run `scripts/prune_target.sh` (daily 40 GB `target/` cap; dev debug profile details in `.claude/references/maintainer-workflows.md`).

`make fmt` and `make fmt-check` both shell out to `cargo +nightly fmt`, so they require the nightly toolchain. Use `make app` for GUI, rendering, windowing, and AI overlay verification because it builds the app bundle that users run.

## Working Rules

- Keep changes inside one crate or subsystem when the problem allows it.
- Upstream: Kaku forked WezTerm at `05343b38`; read `.claude/references/upstream-sync.md` before porting WezTerm upstream: it records each reviewed upstream range, what was ported, and where the next sync starts.
- Kaku is macOS-only. Windows code (cfg(windows) branches, ConPTY/GDI/WSL paths, winapi and the other Windows-only dependencies) was removed on 2026-10-13; do not bring it back when porting upstream WezTerm fixes, port only the macOS-relevant half. `wsl_domains`, `win32_system_backdrop` and `win32_acrylic_accent_color` stay as deprecated config keys so shared configs still load (`windows_only_keys_still_load`). Vendored crates under `deps/` keep their upstream Windows code untouched. `scripts/check_source_bans.py` fails on `cfg(windows)` or `target_os = "windows"` outside `deps/`.
- Inspect public APIs and cross-crate boundaries before changing shared behavior.
- Kaku must not automatically inject agent hooks, instructions, or settings. Explicit edits through `kaku ai` may update the selected provider's configuration (including Claude and Codex settings), preserving user-owned fields. Agent-facing help belongs in documentation. The `kaku init` source line in `.zshrc` is managed by `assets/shell-integration/setup_zsh.sh` and checked by `doctor.rs`; `reset.rs` must keep every user-owned line around it.
- Narrowing a default that existing users already depend on must ship the other camp's explicit path in the same change. The worked case is the shell integration's Starship prompt scope, in `.claude/rules/shell-integration.md`.
- Settled product and architecture hard stops (full rationale and revert history in `.claude/references/maintainer-workflows.md`): no running-state tab dot (only `Progress::Paused | Progress::Error`); keep `line_height = 1.28` and do not re-attempt natural-height block glyphs (block cursor still uses `natural_cell_height`); **no UI i18n / `rust-i18n`** (English UI literals only); **Kaku, Assistant, and relay stay free** (no paid tiers, accounts, or metering); **no pre-baked `ProviderKind` / unused traits** in `kaku/src/ai_config/` (move one concrete provider at a time; save Copilot for last).
- The marketing and docs site lives on the `vercel` branch (a linked worktree kept beside this checkout as `kaku-site`), not on `main`. It follows the design guide in that branch's `DESIGN.md`; verify changes with screenshots at 1280px desktop and 375px mobile (`DESIGN.md` Verification) and deploy by pushing the `vercel` branch (Vercel serves kaku.fun).
- CLI Codex readiness and GUI connection parsing both consume `tests/fixtures/codex-connection.json`. Add boundary cases there when either policy changes, and run both crates' tests.
- Official Homebrew token is `kaku` (`brew install --cask kaku`). `tw93/tap/kakuku` remains the personal tap for people who installed before the official cask. Do not tell users the Homebrew `kaku` token is a different app.
- Incidents and risk: when fixing a defect that reached a tagged release, add its `docs/incidents.md` row in the same commit (`scripts/check_incidents.py`, `scripts/risk_tier.py`; full rules in `.claude/references/maintainer-workflows.md`).

- Do not modify files outside this repository without showing the intended change and getting explicit confirmation.
- Do not hide user-visible behavior changes inside maintainability or cleanup patches. New UI, config fields, defaults, or workflow permissions should be split into their own change unless the maintainer explicitly approved that scope.

## Maintainer Follow-up

Issue/PR follow-up (wait for `main` CI before closing, `V*` tag filter, `nightly.sh` verification, default issue-closure pipeline, `gh pr merge --merge`, first-time contributor CI approval), local `/Applications/Kaku.app` swap, `publish_web_page.sh` standing authorization, release notes / 6 reactions, and pre-release runtime smoke live in `.claude/references/maintainer-workflows.md`. Read it before closing issues/PRs, merging contributor PRs, publishing web/nightly, or cutting a release.

## Investigation Order

For AI-facing behavior, inspect in this order:

1. CLI and assistant configuration under `kaku/src/ai_config/`, `kaku/src/assistant_config.rs`, and `config/src/proxy.rs`.
2. GUI AI state and transport under `kaku-gui/src/ai_*`, `kaku-gui/src/ai_chat_engine/`, and `kaku-gui/src/cli_chat/`.
3. Overlay UI under `kaku-gui/src/overlay/ai_chat/`.
4. Shared helpers in `crates/kaku-ai-utils/`.

For AI transport bugs around custom `base_url`, the two proxy paths (system proxy for external hosts, direct for loopback, private and `NO_PROXY` endpoints), the smoke that proves them and the SOCKS caveat are in `kaku-gui/AGENTS.md` (Practical Rules); read it even when the change is in `config/src/proxy.rs` or `kaku/`.

For `Ctrl+letter` not working in a raw-mode TUI (`Ctrl+C` / `Ctrl+R` works in plain shell but not inside a TUI overlay), first rule out AppKit menu `keyEquivalent` interception with the `debug_key_events` log check in `.claude/rules/macos.md` (keyDown triage); a cooked-mode `cat -v` showing `^C` does not rule it out. Only then inspect termwiz encoding (`termwiz/src/input.rs`), then PTY / termios state.

For TUI display corruption after interactive CLIs re-render prompts or selection lists, first capture a minimal ANSI transcript. Add a terminal-core regression around cursor-up (`CSI n A`), full-line erase (`CSI 2K`), cursor-down (`CSI 1B`), wrapped rows, and styled prompt symbols. If the core transcript passes but the built app differs from Terminal.app, inspect GUI width, cell metrics, resize, and wrapping inputs rather than changing terminal semantics blindly.

## Subsystem Guides

| Subsystem | Guide | Scope |
|---|---|---|
| GUI | `kaku-gui/AGENTS.md` | Rendering, window lifecycle, input, mouse |
| Mux | `mux/AGENTS.md` | Tabs, panes, domains, client/server |
| Terminal | `term/AGENTS.md` | VT emulation, screen buffer |
| Config | `config/AGENTS.md` | Lua loading, schema, config reload |
| Termwiz | `termwiz/AGENTS.md` | TUI primitives and widgets |
| Lua API | `lua-api-crates/AGENTS.md` | Rust-to-Lua bindings |
| Crates | `crates/AGENTS.md` | Shared utility crates |
| macOS platform | `.claude/rules/macos.md` | AppKit menu / keyEquivalent traps, menubar init timing |

## Where the detail lives

Claude Code loads each `.claude/rules/*.md` when a file matching its `paths:` is read. On another runtime, read the matching file before working there.

- `.claude/rules/tab-bar.md`: read before proposing any control in the tab bar; it records what was tried and rejected.
- `.claude/rules/remote.md`: web terminal and relay. Read it before proposing any remote access design; registration tokens and pairing QR codes were rejected.
- `.claude/rules/ci.md` (`.github/workflows/**`): CI jobs, the docs-only path filter, runner limits, Build Validation and the `release.sh` preflight that reads them.
- `.claude/rules/shell-integration.md` (`assets/shell-integration/**`): Starship prompt scope and its duplicated predicate, generated-zsh escaping and the compinit cache. Read it before editing any installer.
- `.claude/rules/bundle.md` (`scripts/build.sh`, `kaku-gui/src/main.rs`, `crates/procinfo/src/macos.rs`, and the scripts that exec the CLI): the one-binary bundle layout. Read it before proposing a separate CLI binary or bundling `Frameworks/`.
- `.claude/references/maintainer-workflows.md`: `prune_target.sh`, `docs/incidents.md` / `risk_tier.py`, issue/PR follow-up and contributor merges, `/Applications/Kaku.app` swap, `publish_web_page.sh` standing auth, built-app handoff, release notes / 6 reactions, and pre-release smoke.
- `.claude/references/gui-subsystems.md`: GUI session snapshots/sidecars/SIGTERM, managed window padding and split geometry, Touch Mode / long press / bottom tab bar touch band, and Agent Title / `agent_marks.rs`.
- `.claude/references/remote-protocol-and-p2p.md`: remote `KCH3`/`KCB3` pairing handshake, close codes, 6-digit confirm, relay abuse/queue/rate limits, and WebRTC/str0m/STUN direct path (`IP_BOUND_IF`, TUN proxy traps).
- `.claude/references/remote-relay-ops.md`: `t.kaku.fun` origin & `publish_web_page.sh` CSP, 2026-11-16 session drop triage, `fly deploy` & `relay_smoke.py`, relay usage / Prometheus, and Playwright (`web.test.cjs`, `feel.cjs`, `static_page.cjs`, `live.cjs`) WebGL/Helium harness rules.

Files under `.claude/` are gitignored; add a new rule or reference with `git add -f`.

## Verification

| Change type | Command |
|---|---|
| Rust compile check | `make check` |
| Rust logic change | `make test` |
| Formatting | `make fmt-check` |
| Lints | `cargo clippy --locked --all-targets -p kaku -p kaku-gui -p mux -p config -- -D warnings` (`make check` does not run clippy, so a change that passes locally can still turn CI's Clippy job red) |
| GUI or rendering change | `make app` |
| Window Show or update-confirmation routing | `make app`, then `python3 scripts/test_fullscreen_show.py dist/Kaku.app` on a logged-in macOS desktop (isolated HOME/TMPDIR; updates disabled) |
| CLI main menu input | `make app`, then `python3 scripts/test_main_menu.py` (real PTY, q/Q/Esc exit) |
| Config release change | `./scripts/check_config_release_readiness.sh` and `./scripts/check_release_config.sh` |
| Release note change | `./scripts/check_release_notes.sh` |
| Release-adjacent change | `make fmt && make check && make test`, then `make app` |
| `crates/kaku-relay` change | `cargo check --locked --manifest-path crates/kaku-relay/Cargo.toml` (it is in `workspace.exclude`, so `make check` and `make test` never see it; CI's `relay-check` job is the only gate) |

For GUI or rendering issues, read `kaku-gui/AGENTS.md` first and verify with `make app`, not only `make dev`.

Restarting Kaku (2026-10-14, narrowed 2026-10-21): run `scripts/restart_kaku.sh` only when the maintainer asks for a restart in the current message (重启 Kaku). Swapping a new build into `/Applications`, or an earlier request in the session, is not a request to restart: finish the swap, then ask and wait, since the restart ends the maintainer's own windows and any agent session inside Kaku. An agent session running inside Kaku ends with it, so write the reply first, tell the maintainer to reopen the session with `claude -c` (or the equivalent), and make the script the last action. Its log is `~/Library/Logs/kaku-restart.log`.

For replacing `/Applications/Kaku.app`, `publish_web_page.sh` standing authorization, and isolated built-app click handoffs, see `.claude/references/maintainer-workflows.md`.

## Current Risk Areas

- In-app update replace/restart must confirm on every entry path (menu Check for Updates, menu Restart to Update, toast, CLI direct ZIP, brew cask). The entry matrix, its functions in `kaku-gui/src/frontend.rs` and `kaku/src/update.rs`, and its guards are in `kaku-gui/AGENTS.md` (Practical Rules), the sweep probe in `.agents/skills/bugs/SKILL.md`; read them before changing either file. `scripts/check_source_bans.py` keeps `KAKU_UPDATE_AUTO_CONFIRM=1` inside `kaku-gui/src/frontend.rs`.
- AI chat and shell flows are active product surfaces. Preserve `fast_model`, proxy config, inline `#` query status, syntax highlighting, approval flow, and conversation state behavior.
- `config_version` (`assets/shell-integration/config_version.txt`) bumps every release and is what regenerates `~/.config/kaku/zsh/kaku.zsh`; never hardcode the current number in agent guides (`scripts/check_source_bans.py`). Full migration and Nightly rules in `.claude/references/maintainer-workflows.md`.
- GUI regressions can come from overlay resize, pane split/removal, macOS worker thread lifetime, WebGPU surface reconfigure, tab bar spacing, and alternate-screen wheel scroll behavior.
- Startup performance depends on caching shell user vars, Lua bytecode, early appearance queries, GLSL version, and built-in fonts. Do not invalidate those caches without measurement.
- `kaku doctor` ends every run by writing `Kaku-Diagnose.zip` (`kaku/src/diagnostics.rs`), including the `kaku-hang-*.txt` samples from `kaku-gui/src/stall_watchdog.rs`. Read `.claude/references/doctor-hang.md` before changing either file or triaging a freeze report: it holds the redaction contract and the main-thread freeze triage.
- Window `show()` must preserve both native and simple fullscreen styles. Its synchronous fast path is allowed only when `WindowInner` is not already borrowed; Lua and launcher assignments arrive through `Window::notify` while that borrow is held, so they must use the deferred path. Keep startup's synchronous show and the dedicated hotkey panel route intact.
- Notification actions that call back into Kaku should resolve bundled executables relative to the running app, not an assumed system path.
- Known high-regression zones: theme/config TUI initialization (`kaku/src/ai_config/tui/`), macOS window geometry (`window/src/os/macos/window.rs`, `kaku-gui/src/termwindow/resize.rs`), and menubar initialization timing (`window/src/os/macos/menu.rs`). Changes touching these must ship with a regression test or assertion.
- User-owned configuration symlinks must survive updates, and failed writes must leave their targets unchanged. Resolve the final target and finish a sibling temporary file before replacing it; preserve target permissions. The shell `write_through` helper has four copies across the zsh/fish installers and their generated Yazi wrappers. Test all four under a real write failure, not only successful linked-file updates (#581, #582).

## Release Notes And Pre-release Smoke

Tag format is `V0.x.x` (`scripts/release.sh`); fix everything before tagging (no known-issues list), match the previous formal release template + 6 reactions, and run `.agents/skills/release/SKILL.md` + `docs/release-checklist.md`. Full rules live in `.claude/references/maintainer-workflows.md`.

## Documentation Maintenance

- Build, CI, release, and maintainer workflow changes belong in this root file, or in the `.claude/rules/` or `.claude/references/` file it routes them to.
- `scripts/check_guidance_budget.py` (in `make check` and CI's Clippy job) caps every rule and holds this file, `kaku-gui/AGENTS.md` and `.claude/rules/remote.md` to ceilings that only move down; move history and per-incident detail to `.claude/references/` behind a one-line trigger rather than raising one.
