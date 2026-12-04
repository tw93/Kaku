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

`make build`, `make check`, `make test` and `scripts/build.sh` first run `scripts/prune_target.sh`, which measures `target/` at most once a day and runs `cargo clean` once it reaches `KAKU_TARGET_CAP_GB` (default 40). cargo never drops old artifacts, and the profiles, architectures and remote on/off feature sets here grew it to 92G; a partial, age-based delete was rejected because it can leave fingerprints pointing at missing files. No scheduled job does this, by the maintainer's choice. The dev profile also builds third-party crates without debug info and workspace crates with line tables only (`CARGO_PROFILE_DEV_DEBUG=true` brings back lldb variables for one session).

`make fmt` and `make fmt-check` both shell out to `cargo +nightly fmt`, so they require the nightly toolchain. Use `make app` for GUI, rendering, windowing, and AI overlay verification because it builds the app bundle that users run.

## Working Rules

- Keep changes inside one crate or subsystem when the problem allows it.
- Upstream: Kaku forked WezTerm at `05343b38`; read `.claude/references/upstream-sync.md` before porting WezTerm upstream: it records each reviewed upstream range, what was ported, and where the next sync starts.
- Kaku is macOS-only. Windows code (cfg(windows) branches, ConPTY/GDI/WSL paths, winapi and the other Windows-only dependencies) was removed on 2026-10-13; do not bring it back when porting upstream WezTerm fixes, port only the macOS-relevant half. `wsl_domains`, `win32_system_backdrop` and `win32_acrylic_accent_color` stay as deprecated config keys so shared configs still load (`windows_only_keys_still_load`). Vendored crates under `deps/` keep their upstream Windows code untouched. `scripts/check_source_bans.py` fails on `cfg(windows)` or `target_os = "windows"` outside `deps/`.
- Inspect public APIs and cross-crate boundaries before changing shared behavior.
- Kaku must not automatically inject agent hooks, instructions, or settings. Explicit edits through `kaku ai` may update the selected provider's configuration (including Claude and Codex settings), preserving user-owned fields. Agent-facing help belongs in documentation. The `kaku init` source line in `.zshrc` is managed by `assets/shell-integration/setup_zsh.sh` and checked by `doctor.rs`; `reset.rs` must keep every user-owned line around it.
- Narrowing a default that existing users already depend on must ship the other camp's explicit path in the same change. The worked case is the shell integration's Starship prompt scope, in `.claude/rules/shell-integration.md`.
- Tab indicator decision (2026-08-24): the tab bar draws a dot only for `Progress::Paused | Progress::Error` (attention, `kaku-gui/src/tabbar.rs`); a running pane deliberately shows nothing, the running-state dot was dropped in `4f297556`. Do not bring it back.
- Line height decision (2026-07): the bundled default stays `line_height = 1.28`. Character-cell graphics (QR codes, `neofetch` logos, TUI bar charts) scale with the row height, so they render about 28% taller than at `line_height = 1.0`, and that trade-off is accepted. Rendering block glyphs at their natural cell height was tried in `d810b13` and reverted in `3f131ea`: block characters must fill the whole cell or box borders and QR codes open horizontal seams. Do not propose lowering the default or re-attempting natural-height block rendering; point users at the `line_height` entries in `docs/faq.md` and `docs/configuration.md`. The block cursor is a separate case and correctly keeps using `natural_cell_height` (see `kaku-gui/AGENTS.md`).
- The marketing and docs site lives on the `vercel` branch (a linked worktree kept beside this checkout as `kaku-site`), not on `main`. It follows the design guide in that branch's `DESIGN.md`; verify changes with screenshots at 1280px desktop and 375px mobile (`DESIGN.md` Verification) and deploy by pushing the `vercel` branch (Vercel serves kaku.fun).
- **Do not propose UI i18n / multi-language menus / a `config.language` setting.** The `rust-i18n` based Chinese UI localization (PR #362, commit `f6cfb4b`) was reverted in `b4d779a` on 2026-05-18; `language` remains in the config schema as a deprecated field for backward compat only. UI strings (menus, confirm dialogs, config TUI copy) stay as English literal strings. New UI surfaces should not introduce translation keys, locale-aware formatting, or "what if a user wants Chinese" abstractions. If a user requests a non-English UI, route to the assistant config / AI chat surface; those already accept non-English content. `scripts/check_source_bans.py` fails when any `Cargo.toml` names `rust-i18n`.
- **Kaku stays free, including Kaku Assistant and remote access (maintainer 2026-10-18).** Kaku Assistant runs on the user's own API key or Codex login, so it has no cost to meter. The relay (`crates/kaku-relay`, one Fly machine) is paid for by the maintainer as a thank-you to the community, and `docs/faq.md` says so. Do not propose paid tiers, usage-based billing, accounts or usage metering for the relay; when it nears the concurrency limit in `fly.toml`, load test and move to a larger machine instead.
- **Do not pre-bake provider abstractions in `kaku/src/ai_config/`.** Kaku Assistant parsing, field presentation, and persistence live in `kaku/src/ai_config/tui/providers/assistant.rs`; the TUI retains its event loop and shared data types. Future extraction should move one concrete provider at a time into that existing directory. Do not add an unused trait, a `ProviderKind` enum, or stub modules. Save Copilot for last because its OAuth flow is the abstraction stress test. `scripts/check_source_bans.py` fails on an `enum ProviderKind` under `kaku/src/ai_config/`.
- CLI Codex readiness and GUI connection parsing both consume `tests/fixtures/codex-connection.json`. Add boundary cases there when either policy changes, and run both crates' tests.
- Official Homebrew token is `kaku` (`brew install --cask kaku`). `tw93/tap/kakuku` remains the personal tap for people who installed before the official cask. Do not tell users the Homebrew `kaku` token is a different app.
- Incidents and risk (2026-10-26): a fix for a defect that reached a tagged release adds its `docs/incidents.md` row in the same commit, naming the fix and introducing commits, the earliest layer that should have caught it and the test, smoke script or workflow step that catches it now; `scripts/check_incidents.py` (in `make check` and the Scripts and Release Checks job, with `scripts/test_review_gates.py`) fails a row whose commit, layer or catcher does not hold. A defect nothing catches yet gets a test that fails on the old code before its row lands. The verification a change needs follows its paths, not its author: `scripts/risk_tier.py` (printed by `make check`; pass your own files in a shared worktree) names the extra gates for release scripts and version files, the in-app updater, workflows, config versioning and the installers that edit user dotfiles.

- Do not modify files outside this repository without showing the intended change and getting explicit confirmation.
- Do not hide user-visible behavior changes inside maintainability or cleanup patches. New UI, config fields, defaults, or workflow permissions should be split into their own change unless the maintainer explicitly approved that scope.

## Maintainer Follow-up

- Do not close issues or PRs on local green alone. For fixes pushed to `main`, wait for the new GitHub Actions run on `main` to pass before posting fixed/closed replies.
- If an accepted PR's equivalent fix lands outside the contributor branch, acknowledge the contribution and explain which user-visible fix was delivered before closing it; keep commit hashes and internal attribution bookkeeping out of the public reply.
- The latest stable tag is `git tag --list 'V*' --sort=-version:refname | head -1`; without the `V*` filter the rolling `nightly` tag sorts first. Map each report to `git log <tag>..HEAD`, and treat a closed issue as a claim until the fix commit or remaining gap is named.
- Shell integration fixes run the affected `assets/shell-integration/tests/*_smoke.sh`, then the list `.github/workflows/checks.yml` runs under `Shell integration smoke tests`. Watch the pushed `main` run with `gh run watch <id> --exit-status`.
- The rolling `nightly` release is not rebuilt by push. Before sending users to Nightly, run or verify `./scripts/nightly.sh` and confirm `gh release view nightly --json tagName,targetCommitish,publishedAt,assets,url` points at the fix commit and includes `Kaku-nightly.dmg`.
- Default issue-closure pipeline once a fix is verified: commit the fix, refresh the `nightly` release assets per the rule above, reply in the reporter's language with the Nightly download or in-app update path, then close if the current request already authorizes closure; otherwise propose it and wait for authorization. Do not promise a specific packaged-release date in replies.
- For several unrelated bugs, prefer one commit per issue or behavior, and put the issue number in the subject: `fix(scope): #123 short summary`.
- Merge contributor PRs with `gh pr merge --merge`, never squash, so the contributor's own commits and authorship stay in history; add no trailer. When `maintainerCanModify` is true, push fix commits to the contributor's branch rather than rewriting their existing commits, and approve a first-time contributor's workflow run with `gh api -X POST repos/tw93/Kaku/actions/runs/<id>/approve` before expecting CI.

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
- `.claude/rules/remote.md`: web terminal, relay and the desktop view package. Read it before proposing any remote access design; registration tokens and pairing QR codes were rejected.
- `.claude/rules/ci.md` (`.github/workflows/**`): CI jobs, the docs-only path filter, runner limits, Build Validation and the `release.sh` preflight that reads them.
- `.claude/rules/shell-integration.md` (`assets/shell-integration/**`): Starship prompt scope and its duplicated predicate, generated-zsh escaping and the compinit cache. Read it before editing any installer.
- `.claude/rules/bundle.md` (`scripts/build.sh`, `kaku-gui/src/main.rs`, `crates/procinfo/src/macos.rs`, and the scripts that exec the CLI): the one-binary bundle layout. Read it before proposing a separate CLI binary or bundling `Frameworks/`.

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

The maintainer's installed `/Applications/Kaku.app` is the private package with the remote desktop view (2026-10-26). A request to replace their local app means building that package from current main: build the helper in Release first, then build the private package with `PROFILE=release-opt CARGO_FEATURES=kaku-gui/desktop KAKU_DESKTOP_HELPER=<helper-executable> OUT_DIR=dist/private ./scripts/build.sh --app-only --native-arch`. The build checks helper architecture and signs it before the main executable. Check that `Contents/MacOS/kaku-desktop` is in the bundle before the swap; never swap in a Release, Nightly or plain `build.sh` package, since that removes the desktop view. The feature itself is described in `.claude/rules/remote.md`.

Restarting Kaku (2026-10-14, narrowed 2026-10-21): run `scripts/restart_kaku.sh` only when the maintainer asks for a restart in the current message (重启 Kaku). Swapping a new build into `/Applications`, or an earlier request in the session, is not a request to restart: finish the swap, then ask and wait, since the restart ends the maintainer's own windows and any agent session inside Kaku. An agent session running inside Kaku ends with it, so write the reply first, tell the maintainer to reopen the session with `claude -c` (or the equivalent), and make the script the last action. Its log is `~/Library/Logs/kaku-restart.log`.

Standing authorization (2026-10-19): after a verified change to `crates/kaku-remote/assets/web` is pushed, publish the relay page with `scripts/publish_web_page.sh` without asking. Confirm the deploy reached `t.kaku.fun` by fetching `https://t.kaku.fun/index.html` and finding a string the change added, and check the response's CSP when the change touches the script or the publish script.

When a check needs clicks on the built app, hand the maintainer an isolated launch command and numbered taps instead of driving synthetic mouse events; the command, and what a shell inside Kaku can and cannot test, are in `docs/testing-built-app.md`.

## Current Risk Areas

- In-app update replace/restart must confirm on every entry path (menu Check for Updates, menu Restart to Update, toast, CLI direct ZIP, brew cask). The entry matrix, its functions in `kaku-gui/src/frontend.rs` and `kaku/src/update.rs`, and its guards are in `kaku-gui/AGENTS.md` (Practical Rules), the sweep probe in `.agents/skills/bugs/SKILL.md`; read them before changing either file. `scripts/check_source_bans.py` keeps `KAKU_UPDATE_AUTO_CONFIRM=1` inside `kaku-gui/src/frontend.rs`.
- AI chat and shell flows are active product surfaces. Preserve `fast_model`, proxy config, inline `#` query status, syntax highlighting, approval flow, and conversation state behavior.
- `config_version` bumps every release; the source of truth is `assets/shell-integration/config_version.txt` and the gate is `scripts/check_release_config.sh`. Config schema changes must update bundled defaults, docs, release checks, and migration behavior together. Per-version history and the migration rule (only keys that existed in the previous released version need migration code) live in `docs/config-versions.md`. Any version bump must update bundled config, release checks, docs, and migration expectations together, and add a row to `docs/config-versions.md`. Do not hardcode the current version number in agent guides; it goes stale between releases (`scripts/check_source_bans.py` fails when a guidance file states it). A config_version bump is also the only thing that regenerates an existing install's `~/.config/kaku/zsh/kaku.zsh`, so a shell-integration fix reaches stable users through the bump; a Nightly built without one needs `kaku init --update-only`, and replies pointing at that Nightly must say so.
- GUI regressions can come from overlay resize, pane split/removal, macOS worker thread lifetime, WebGPU surface reconfigure, tab bar spacing, and alternate-screen wheel scroll behavior.
- Startup performance depends on caching shell user vars, Lua bytecode, early appearance queries, GLSL version, and built-in fonts. Do not invalidate those caches without measurement.
- `kaku doctor` ends every run by writing `Kaku-Diagnose.zip` (`kaku/src/diagnostics.rs`), including the `kaku-hang-*.txt` samples from `kaku-gui/src/stall_watchdog.rs`. Read `.claude/references/doctor-hang.md` before changing either file or triaging a freeze report: it holds the redaction contract and the main-thread freeze triage.
- Window `show()` must preserve both native and simple fullscreen styles. Its synchronous fast path is allowed only when `WindowInner` is not already borrowed; Lua and launcher assignments arrive through `Window::notify` while that borrow is held, so they must use the deferred path. Keep startup's synchronous show and the dedicated hotkey panel route intact.
- Notification actions that call back into Kaku should resolve bundled executables relative to the running app, not an assumed system path.
- Known high-regression zones: theme/config TUI initialization (`kaku/src/ai_config/tui/`), macOS window geometry (`window/src/os/macos/window.rs`, `kaku-gui/src/termwindow/resize.rs`), and menubar initialization timing (`window/src/os/macos/menu.rs`). Changes touching these must ship with a regression test or assertion.
- User-owned configuration symlinks must survive updates, and failed writes must leave their targets unchanged. Resolve the final target and finish a sibling temporary file before replacing it; preserve target permissions. The shell `write_through` helper has four copies across the zsh/fish installers and their generated Yazi wrappers. Test all four under a real write failure, not only successful linked-file updates (#581, #582).

## Release Notes

Tag format is `V0.x.x`. `scripts/release.sh` is the source of truth for tagged releases. The GitHub Release title comes from the first heading in `.github/RELEASE_NOTES.md`.

Fix everything before tagging (maintainer 2026-11-27): every problem found before a release, whether from a review, the smoke checklist, a red CI or Security Audit run, or a report against Nightly, is fixed and verified on `main` before the tag. Do not ship with a known-issues list and fix it in the next release, even with release authorization in hand. An item left unfixed needs a stated reason it is not a defect (by design, undetectable, upstream), written into the review report.

Before drafting release notes, read the previous formal release (`gh release view <latest-tag>`) and treat it as the format template: title `V{version} {Codename}` with a one-word codename, a centered logo header with the product tagline, `### Changelog` as numbered `**Label**: one sentence` items, a `### 更新日志` section whose Chinese items map one-to-one by number, and a `> https://github.com/tw93/Kaku` footer. After publishing, add all six positive reactions (`+1`, `laugh`, `heart`, `hooray`, `rocket`, `eyes`) to the release via `gh api` and read them back to confirm; never add `-1` or `confused`.

## Pre-release Runtime Smoke

CI gates fmt/check/clippy/tests but cannot see visual layout, native AppKit, render timing, or shell-in-user-env behavior, which is where most post-release reports come from. The checklist lives in one place: `.agents/skills/release/SKILL.md` «Pre-release smoke checklist», covering macOS window, tab bar, shell setup, AI chat, and render timing, with the issue numbers each item guards and a note on which slices now have automated coverage. Run it by hand in the built `dist/Kaku.app` before tagging, and add the reproduction there when a release fixes a bug outside the list.

Releases that touch windowing, titlebar coloring, tab bar layout, or transparency also need the config matrix in `docs/release-checklist.md`, which enumerates the tab position / tab style / opacity / window state combinations to check by hand and names the `update_titlebar_background()` regression guard.

## Documentation Maintenance

- Build, CI, release, and maintainer workflow changes belong in this root file, or in the `.claude/rules/` or `.claude/references/` file it routes them to.
- `scripts/check_guidance_budget.py` (in `make check` and CI's Clippy job) caps every rule and holds this file, `kaku-gui/AGENTS.md` and `.claude/rules/remote.md` to ceilings that only move down; move history and per-incident detail to `.claude/references/` behind a one-line trigger rather than raising one.
