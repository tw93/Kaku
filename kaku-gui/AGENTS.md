# Kaku GUI Agent Guide

`kaku-gui` owns rendering, window lifecycle, user interaction, AI chat, and the `k` helper binary.

## Scope

`kaku-gui` is responsible for:
- terminal window rendering
- input and mouse handling
- tab/pane UI behavior
- startup lifecycle and app event flow
- AI chat overlays, approval UI, inline status, syntax highlighting, and assistant transport
- the `k` chat CLI (`cli_chat::k_main`; `src/bin/k.rs` is the dev bin target)

## Where to Look

- `src/termwindow/mod.rs`: core window state and action dispatch
- `src/termwindow/render/`: rendering pipeline
- `src/termwindow/mouseevent.rs`: mouse and drag behavior
- `src/termwindow/webgpu.rs`: surface resize and present mode handling
- `src/frontend.rs`: app lifecycle and macOS integration events
- `src/overlay/`: launcher and overlays
- `src/overlay/ai_chat/`: AI chat overlay, markdown rendering, syntax highlighting, and Waza integration
- `src/ai_chat_engine/`: AI chat engine, approval, and compaction flow
- `src/ai_client.rs`, `src/ai_remote.rs`, `src/ai_tools/`: provider and tool integration. Keep tool-name strings stable so persisted conversations replay correctly.
- `src/ai_tools/paths.rs`: sandbox and sensitive-path guards.
- `src/ai_tools/fs.rs`: read, list, write, patch, mkdir, and delete tools.
- `src/ai_tools/shell.rs`: exec, background execution, and polling.
- `src/ai_tools/web.rs`: search, fetch, and URL reading.
- `src/ai_tools/search.rs`: grep and symbol search.
- `src/ai_tools/project.rs`: project summaries and file tree helpers.
- `src/ai_tools/soul.rs`: memory and soul reads.
- `src/ai_tools/registry.rs`: `ToolDef`, `all_tools`, and `to_api_schema`.
- `src/cli_chat/`: command-line chat flow
- `src/thread_util.rs`: macOS worker thread lifetime helpers
- `src/tabbar.rs`: tab bar behavior

## Practical Rules

- Keep rendering decisions in rendering modules, not scattered across event code.
- Minimum-contrast correction must preserve Half intensity when it replaces a dim foreground. Reapply dim only to the replacement color; do not dim an unchanged foreground twice or apply it to selection and block-cursor foreground overrides.
- Paint-time Kaku TUI detection must reject non-Kaku foreground executables using the cached leader name before requesting the full process tree. Keep the executable and argument confirmation for `kaku ai` and `kaku config`; cover pane, window and tab-bar consumers together (#583).
- Keep initial window dimension math in `TermWindow::new_window()` consistent with `get_os_border()` behavior.
- In-app update must confirm before replacing the running app. User-facing paths (menu Check for Updates, menu Restart to Update, toast click) go through `check_for_updates_from_menu()` / `confirm_and_apply_update()` in `src/frontend.rs`, not straight to `restart_to_update()`. Exploratory menu check opens a tab without `KAKU_UPDATE_AUTO_CONFIRM`; only the overlay-confirmed path may auto-confirm. CLI direct and brew paths confirm in `kaku/src/update.rs`. Guards: `frontend::tests::user_facing_update_events_route_through_confirm` and `update::imp::tests::brew_and_direct_paths_confirm_before_replace`. Sibling entry points tend to regress independently; after changing one path, sweep the matrix and keep both guards green. `scripts/check_source_bans.py` fails when `KAKU_UPDATE_AUTO_CONFIRM=1` is set anywhere but `src/frontend.rs`.
- Keep `KAKU_CONFIG_CHANGED` fast path in `emit_user_var_event()` before pane ownership checks.
- Pass fullscreen state into `TabBarState::new()` and preserve fullscreen-specific title button spacing behavior.
- Keep AI overlay state changes cheap enough for live terminal interaction; avoid blocking render/input loops on provider calls.
- Preserve approval prompts and inline AI status placement when touching AI chat or shell flows.
- Chat permission summaries retain the complete target and command, with terminal controls escaped. The native review pane scrolls through all details and refuses approval when the pane is too small to read. Notifications may shorten their preview; the approval payload must not. Chat rendering, picking and mouse hit-testing share `msg_area_height`, `picker_height` and `visible_start`. Preserve a scrolled reader's position as output grows. Code Copy uses the original block, never wrapped display rows; Insert only pastes a completed, control-free single shell line into the original shell pane and never sends Enter.
- AI HTTP transport must preserve both sides of proxy behavior: external API hosts should honor detected system proxy settings, while loopback, private LAN, link-local, CGNAT/Tailscale-style, `.local`, `NO_PROXY`, and macOS ExceptionsList model endpoints should bypass the proxy and connect directly. For bugs around a custom `base_url`, verify with the macOS system proxy enabled and a loopback or internal OpenAI-compatible smoke before saying it is fixed. Do not describe this as full SOCKS support unless reqwest SOCKS support is actually enabled and smoke-tested. Exception: the `http_request` tool always connects directly to the public IP addresses resolved and validated before approval, for both HTTP and HTTPS. It must never pass that hostname to a proxy for independent resolution; users on proxy-only networks receive a connection error instead of weakening the SSRF boundary.
- Link detection (the `hyperlink_rules` in `config/src/config.rs`, hover in `termwindow/wrapped_link.rs`, click resolution in `resolve_file_uri`) is gated by `termwindow/link_corpus.rs`, which runs every link shape through the same hover and click path against a temp tree and asserts what opens. A link report or rule change adds its shape there first and sees it fail. Known limits: a bare name from `ls docs` resolves against the cwd, and a file named like a domain (`logo.ai`) links as a URL.
- Wrap macOS worker thread spawns in the existing autorelease-pool helper so shutdown does not reintroduce use-after-free crashes.

- Remote pane operations in `src/remote_tabs.rs` retain a stable `PaneId`. Do not send a remote split through `spawn_command_impl`, which resolves the active pane again after queuing. Browser-confirmed closes must bypass `AlwaysPrompt` without switching to another pane, and preserve the last-pane tab restore bookkeeping. The isolated remote live smoke covers both paths.

## Known Pitfalls

- During window drag, terminal move/wheel events may need suppression.
- A tab drag belongs to one press/release gesture. A new press or motion without the left button exclusively held cancels stale state, including when AppKit swallowed the previous release. Preserve the ordinary release handler for settle animation. For unexplained tab reordering, `debug_key_events` records tab press geometry, motion and reorder decisions without terminal text (#584). During a drag, positions come from the drag's own slot model (`TabDragSlots`), not `ui_items`, which keep the old order until the next paint; the retro bar draws lifted tabs through `TabBarState::lift_tabs` on z 10 and 12. Tabs swap once the dragged tab's leading edge covers 2/5 of the neighbor (`TAB_SWAP_OVERLAP`, maintainer 2026-11-29), only in the direction it is heading: below one half a swap at once qualifies to swap back, so dropping the heading makes a still pointer trade the pair forever. A tab slide must use ColorEase's out phase (`tab_slide_ease`): the in phase rises from 0 and plays it backwards (K-47).
- WebGPU surface reconfigure should happen only on meaningful state changes.
- Finder "open with" behavior is handled in `frontend.rs` event flow.
- Option+Click cursor movement fires only when: no mouse grab, no alt screen, click is on the same row as the cursor. It sends Left/Right arrow sequences proportional to the column delta; see `mouseevent.rs`.
- Block cursor height uses `natural_cell_height` (ignoring `line_height`) so Nvim visual selections match WezTerm proportions.
- Top border clearance for macOS integrated buttons is state-sensitive:
  - top tab bar visible -> add small gap
  - top tab bar hidden or bottom tab bar -> add larger clearance for traffic lights
- Overlay geometry must update when panes are split, resized, closed, or moved.
- Alternate-screen wheel behavior is config-controlled; do not hard-code one terminal behavior across normal and alternate screens.
- Inline `#` AI query status belongs below the buffer, not as a toast, so terminal content remains stable.
- `fast_model` and proxy config are part of the AI UX contract; verify both when changing provider selection or transport.
- Per-pane overlays (AI chat) render in place of their underlying pane and live in `pane_state`, not the tab's pane tree. They have no window handle, so their output only repaints the window through `PaneOutput` -> `mux_pane_output_event` -> `is_pane_visible` -> `window.invalidate()`. `is_pane_visible` (`termwindow/mod.rs`) MUST treat an active per-pane overlay pane as visible, and the overlay's `render()` MUST `term.flush()`, or streamed output and the loading spinner freeze until an input event forces a repaint. Symptom-to-cause: if `top` refreshes on its own but the AI chat needs a click, the break is one of these two.
- Scrollback viewport pruning has two policies in `termwindow/mod.rs`: passive pruning during output uses `normalize_viewport` and snaps to the bottom (`None`), while explicit user-driven scroll requests use `normalize_interactive_viewport` and clamp to `scrollback_top`. During a selection drag, only the pane named by `MouseCapture::TerminalPane` may pin a pruned viewport; sibling panes must retain the passive #448 behavior.
- Tab bar rendering and the tab rename editor must read `resolved_palette.tab_bar`, which includes the selected color scheme and user overrides. Reading `config.colors.tab_bar` alone ignores scheme colors and makes Fancy tabs unreadable in light themes.
- Tab bar sizing and hit-testing have pure seams in `src/tabbar.rs`: `tab_width_budget` (per-tab column budget that drives truncation) and `is_tab_hover` (clickable span). The truncation and position regressions (#439/#443/#445) came from layout logic with no test seam, so when you change tab sizing, truncation, or click regions, extend their unit tests instead of only eyeballing the running app. `tab_width_budget` locks the invariant that a tab is never squeezed below 1 column. Retro hover columns come from window pixel coordinates via `MouseInputState::tab_bar_mouse_column`, matching the bar's zero x origin; never reuse terminal `last_mouse_coords`, which includes content padding and selection rounding (#626).
- Launcher entries that target a pane must retain its stable `PaneId`, not a tab or topological pane index. The launcher snapshot can outlive pane exits and split-tree reindexing; resolve the `PaneId` against the live mux only after the overlay closes.
- Subsystem deep-dives moved verbatim to `.claude/references/gui-subsystems.md` (read before touching these areas): session snapshots/sidecars/SIGTERM (#579, alternate-screen skip except agent CLIs, signed OSC 7577 resume, unconsumed partial restore), managed window padding (`effective_vertical_padding_with_policy`, `split_row_slack`, hotkey exclusion) and split geometry (`split_row_center_offset`, `inactive_pane_hsb`), Touch Mode (`termwindow/touch.rs`, 450ms/24pt long press, 30pt menu rows) and bottom tab bar touch band (#606), and Agent Title (`agent_title.rs`, `rule_carries_topic`, `agent_marks.rs` + `AGENT_MARKS` sync).
- The terminal grid's top origin has one source: `TermWindow::terminal_first_row_offset()` (OS top inset plus a shown top tab bar). Pane backgrounds, split lines and mouse row mapping take it from there so they match where text is drawn; a background that skipped the 6px inset under a top tab bar sat above its split line (#562). A source guard in `render/split.rs` fails if `pane.rs`, `split.rs` or `mouseevent.rs` computes its own. `update_text_cursor` (IME candidate rect) still uses a separate origin and sits `border.top` high; that is a known, unfixed gap.
- Tests that call `config::set_config_file_override` and `config::reload()` can race the config file watcher: `reload()` returns early when another reload starts, leaving the previous config. Write the config as few times as possible inside one test (loop the cheap cases inside one write), and do not split such a test into siblings that run in parallel. Any test that sets, clears or replaces the global config (`set_config_file_override`, `use_test_configuration`, `use_this_configuration`) holds `tabbar::test::CONFIG_TEST_LOCK`; without it a sibling's reload landed mid-test and dropped the tab index from the SSH title test. Keep the lock out of `main.rs`, whose source guard cuts at the first `#[cfg(test)]`.

## Cross-References

- [`mux/AGENTS.md`](../mux/AGENTS.md) - Tab and pane abstractions consumed by GUI.
- [`termwiz/AGENTS.md`](../termwiz/AGENTS.md) - TUI primitives used in overlays.
- [`config/AGENTS.md`](../config/AGENTS.md) - Config loading and reload signals.
