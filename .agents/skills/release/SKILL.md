---
name: release
description: "Run the Kaku macOS release flow end-to-end: preflight, build, notarize, tag, upload to GitHub Releases, dispatch the Homebrew tap, or publish the rolling Nightly preview package. Source of truth is scripts/release.sh and scripts/nightly.sh; this skill records release prerequisites and recovery hints without embedding private machine setup."
when_to_use: "发布, 出版本, 打 tag, release Kaku, ship Kaku, V0.x.x, kaku release, prepare release, dry-run release, resume release, notarize, homebrew tap, nightly, Nightly 包, 更新 nightly, 预览包"
---

# Kaku Release Runbook

`scripts/release.sh` is authoritative. This skill captures the release prerequisites and the order Tang and the agent rely on each release. Exact credential locations and one-time recovery commands live in the ignored `.claude/release.local.md`, never in this tracked file.

Before any stable or Nightly release, run the non-secret checks under **Verify**. The release dry-run is the authoritative credential gate: it accepts either the rcodesign path or the notarytool fallback, including environment overrides. If it passes, do not load machine-specific recovery context. If a signing identity or every notarization path is missing or stale, then check for and read `.claude/release.local.md`; on Tang's release machine it is the required recovery layer. If the local runbook is absent, stop and ask for it instead of guessing a path or replacing credentials.

Before a stable release drafts its notes, read `docs/release-pending.md`: each entry is work an earlier session left for this release, such as fixes to name and issue comments to update once it ships. Do it and delete the entry in the release commit, or write in the entry why it waits.

## TL;DR

```bash
./scripts/release.sh --dry-run                              # preflight only
KAKU_ASC_API_KEY_PATH=/dev/null ./scripts/release.sh          # known rcodesign compatibility issue
./scripts/release.sh                                        # full release
./scripts/nightly.sh                                        # rolling Nightly DMG for fixes already on main
```

`release.sh` must run on `main`, with a clean tree, in sync with `origin/main`. `nightly.sh` has no branch gate; it refuses a dirty tree and a commit that is not yet on `tw93/Kaku`. `build.sh` records the commit in `dist/.build-commit`, and both scripts refuse artifacts whose record is not the commit they name. Both auto-detect the signing identity and read notarization creds from the login keychain.

The `KAKU_ASC_API_KEY_PATH=/dev/null` prefix selects notarytool before submission for a known non-network compatibility issue. Do not switch backends or disable S3 acceleration to bypass a network failure. Submission and timestamp failures allow one retry on the same route; if it fails again, stop, diagnose read-only, and wait for the maintainer to resolve the network before resuming. A stored profile name does not prove that its notarytool login exists; verify the profile or use the API-key recovery below.

## Nightly preview package

`scripts/nightly.sh` is authoritative for the rolling `nightly` GitHub prerelease. It builds a release-grade universal app, signs, notarizes, staples, copies `dist/Kaku.dmg` to `dist/Kaku-nightly.dmg`, and recreates the `nightly` release. It does not bump versions, create a `V*` tag, update Homebrew, or refresh any stable release surface.

Rules:

1. Only publish Nightly from the commit users should test. The script checks that HEAD exists on `tw93/Kaku` before deleting the old nightly release.
2. Do not tell reporters to try Nightly until `./scripts/nightly.sh` has completed and `gh release view nightly -R tw93/Kaku --json tagName,targetCommitish,publishedAt,assets,url` points at the intended commit with `Kaku-nightly.dmg`.
3. Do not use `--upload-only` unless the existing `dist/Kaku.dmg` is already known to be a signed, notarized, stapled build from the intended commit.
4. Keep public wording precise: "available in the latest Nightly" only after the check above; otherwise say "fixed on main and will be in the next Nightly or release."

## Credential prerequisites

The ignored `.claude/release.local.md` is the canonical map from Tang's local backup paths to these script inputs. The tracked contract is limited to what the scripts consume: either `KAKU_ASC_API_KEY_PATH` or the `kaku-asc-api-key-path` login-keychain item for rcodesign, and either `KAKU_NOTARYTOOL_PROFILE` or the `kaku-notarytool-profile` login-keychain item for the fallback. Do not delete or rewrite the local recovery map merely because its paths are machine-specific.

### Preferred: rcodesign + ASC API key

`rcodesign` is preferred on macOS 26+ because notarytool can SIGBUS. The scripts also accept the notarytool fallback when its prerequisites are available; use the release dry-run to check eligibility and the actual notarization result to verify success. It is not in homebrew core.

```bash
cargo install apple-codesign         # binary: rcodesign, lands in ~/.cargo/bin
```

The private JSON supplied through the environment or keychain path must use rcodesign's native `issuer_id`, `key_id`, and `private_key` format. Do not record its location in tracked docs.

### Fallback: notarytool profile

Create the notarytool profile with the maintainer's private Apple ID, team ID, and app-specific password outside the repository. Pass its profile name through `KAKU_NOTARYTOOL_PROFILE` or the expected login-keychain item; never paste the source values or the import command into a tracked runbook.

### Verify

```bash
security find-identity -v -p codesigning | grep 'Developer ID Application'
gh auth status
./scripts/release.sh --dry-run
```

When the dry-run reports a notarization failure, use `command -v rcodesign`, `security find-generic-password -s 'kaku-asc-api-key-path'`, and `security find-generic-password -s 'kaku-notarytool-profile'` as separate diagnostics. They are not an AND gate: one complete notarization backend is sufficient.

## Pre-release content checklist

Before invoking `release.sh`, confirm in this order:

1. `kaku/Cargo.toml` and `kaku-gui/Cargo.toml` versions match (e.g. `0.10.0`).
2. `assets/shell-integration/config_version.txt` is the intended schema version, with highlight rows in the matching docs.
3. `.github/RELEASE_NOTES.md` first heading is `# V<version> <suffix>` (uppercase V, used as the GitHub Release title).
4. Both English `Changelog` and Chinese `更新日志` sections in `RELEASE_NOTES.md` cover the same items. Register: one full stop per item, declarative middle register, neither literary nor conversational; the item count follows the number of distinct user-visible outcomes (the previous release's count is history, not a quota), and length is measured against the previous release before publishing.
5. Any pending fixes are committed and pushed to `origin/main`.

Use `./scripts/prep_release.sh <bump>` to draft the version bump and notes when starting from an older tag. Run it with `--no-edit --no-push`: it commits with the checkout's local git identity, which can be the wrong account for the day, so fill in the notes and the `config_update_highlights.tsv` stub rows, then fold them into that unpushed commit with `git -c user.name=… -c user.email=… commit --amend --reset-author` before pushing (V0.25.0). Tang typically edits the resulting `.github/RELEASE_NOTES.md` by hand to apply the announcement-writing style (community first, 2 to 4 highlights, user-experience framing).

## Pre-release smoke checklist (runtime-only hotspots)

These are the areas that produce the most post-release bug reports and that CI cannot see (visual layout, native AppKit, shell-in-user-env).

Hand the maintainer a release-shaped build for this pass, not `make app`: that one is a debug build, and remote-terminal latency and scrolling feel nothing like the shipped app. `PROFILE=release-opt BUILD_ARCH=native ./scripts/build.sh --app-only` (about 20 minutes, signed with the local identity) differs from the release only in notarization and the second architecture; swapping it into `/Applications` and restarting lets the maintainer test in the Kaku they use every day. Run them by hand in the built `dist/Kaku.app` before tagging. Automated coverage already exists for the testable slices: tab width-budget + hover hit-testing have unit tests in `kaku-gui/src/tabbar.rs`, and `local`-outside-function / shell syntax is gated by shellcheck + the setup_zsh smoke. The list below is what still needs a human.

1. **macOS window** (#408, #414): on first launch, a single click on the title bar / top inset must not maximize the window; drag the window while it fills the desktop; flip system light/dark and confirm all windows refresh; enter and exit fullscreen cleanly. Write `config.color_scheme = 'Auto'` by hand in kaku.lua on a light system and confirm the window is Kaku Light, not the plain default palette (K-42).
2. **Tab bar** (#409, #435, #439, #443, #445, #447): check both `tab_bar_at_bottom` true/false; open enough tabs to overflow a narrow window and confirm titles truncate but every tab stays clickable, and with the bar at the top that the last tab and the + button stay inside the window (K-44, eight tabs in a 560pt window); in a window about 240pt wide, trigger a long toast (bind a key to `EmitEvent 'kaku-toast-lazygit-no-cwd'`) and confirm it wraps inside the window (K-45); rename a tab, then click another to switch and confirm no position scramble; confirm a tmux/shell status prompt renders in the bar without clipping. Exercise the status dot through idle, running, pending or attention, and cleared states on active and inactive tabs, with the tab bar at both the top and bottom; idle must not leave a dot behind.
3. **Shell setup** (#420, #432, #441, #450): from a clean `HOME`, run `kaku init` and confirm z / syntax-highlight / autosuggestions are active in a fresh shell; run `kaku init --update-only` and confirm it exits clean; open a new shell and confirm `~/.config/kaku/zsh/kaku.zsh` sources with no error. Do the clean-`HOME` run once on a machine without a proxy, type a command into the first shell and confirm it runs: with `raw.githubusercontent.com` unreachable the syntax highlighter's first-load download hung the shell (K-58).
4. **AI chat** (#418, #431): run `kaku chat`, quit, then run it again in the same window and confirm it reopens. In the `Cmd + L` panel, ask for a command that writes a file, type a word once the request shows and press Enter: nothing may run until Ctrl+Y, and closing and reopening the panel keeps the answer and the draft (K-74).
5. **Render timing / stale drawable** (#452, #458): on the bundled WebGpu backend, sleep the Mac then wake it and confirm the window repaints instead of freezing on the old frame while keystrokes still reach the shell; connect or disconnect an external display and confirm no frozen frame or geometry jump; open a new window straight into fullscreen and resize it, confirming it fills without a stale first frame.
6. **Hyperlinks** (#547): Cmd-hover a URL that the terminal soft-wraps and confirm both rows target the full URL. Then print a URL exactly as wide as the terminal, followed by `\r\n` and unindented unrelated text; the target must exclude that text. Terminal and surface tests cover the grouping; check the built app hover target too. Finally run `mkdir -p /tmp/kaku-wrap && touch /tmp/kaku-wrap/sheet.png && printf '  see /tmp/kaku-wr\n  ap/sheet.png here\n'` and Cmd-hover each half: both rows underline together and a click opens `sheet.png` (a TUI-wrapped path, #547). Run it once with `clear` first, so the pair sits on the first rows of the screen (K-43), and once lower down. In Claude Code, ask for a URL longer than the window and confirm both of its rows open the full URL.

7. **Mouse recovery** (#551): in both zsh and fish, run `printf '\033[?1003;1006h'` and return to the prompt; moving the mouse must not insert escape sequences. Also keep a mouse-enabled TUI running and confirm mouse input still works until it exits.

8. **Settings lifecycle and custom configs** (#545): start the app with a minimal standalone `--config-file`, switch between Kaku Light and Kaku Dark, and confirm Settings edits that file and the main window follows. Save and exit Settings repeatedly; no destroyed-window repaint panic should appear.

9. **Tab bar pointer paths** (V0.22.0): with 2+ tabs and the bar at the bottom, tap just above a tab and confirm it switches; middle-click to paste on the last terminal row and confirm no tab closes; right-click an inactive tab, choose Close Tab several times and confirm the app stays up and closes that tab while you stay on yours.
10. **Split panes with dimming** (#562): set `inactive_pane_hsb = { brightness = 0.7 }`, split top|bottom with the tab bar at top and at bottom, focus each pane, and confirm the dimmed background stops exactly at the line with no undimmed strip on the right or bottom edge; split into three panes and confirm two dimmed neighbours still show a faint line; drag the line and confirm it does not jump a row on grab.

When a release fixes a bug outside this list, add the reproduction here so the next release re-checks it.

## Verification commands

| Scope | Command |
|---|---|
| Format | `make fmt-check` |
| Compile | `make check` |
| Tests | `make test` |
| Release notes version match | `./scripts/check_release_notes.sh` |
| Config schema versioning | `./scripts/check_release_config.sh` |
| Config release readiness | `./scripts/check_config_release_readiness.sh` |
| Full preflight | `./scripts/release.sh --dry-run` |

`release.sh --dry-run` stops after preflight and does not run source checks. The normal release reuses successful CI Checks for the current HEAD; otherwise `stage:checks` runs the local checks below, as described in `AGENTS.md`. A passing dry-run alone is not source-check evidence.

## Stage map

`./scripts/release.sh` runs these stages in order. Each is timed and labeled `[stage:<name>]`.

1. **preflight**: clean git on `main` in sync with `origin/main`, version consistency, gh auth, release notes, config, latest `Build Validation` workflow run on `main` green (an in-progress run only warns), profile, signing identity, notarization creds.
2. **stage:checks**: reuse successful CI Checks on the current HEAD, or run `make fmt-check && make check && make test` locally. `RUN_CLIPPY=1` adds local clippy in either case. `SKIP_TESTS=1` skips local tests (avoid).
3. **stage:build**: `./scripts/build.sh`, `PROFILE=release-opt`, `BUILD_ARCH=universal`. Output: `dist/Kaku.app`, `dist/Kaku.dmg`, `dist/kaku_for_update.zip`, `dist/kaku_for_update.zip.sha256`.
4. **stage:notarize**: `./scripts/notarize.sh`. Tries rcodesign first; falls back to notarytool only for a non-network rcodesign failure when a notarytool profile exists.
5. **stage:tag**: `git tag -a V<version> -m 'Release V<version>'` then `git push origin V<version>`. Idempotent: reuses an existing tag at HEAD instead of dying.
6. **stage:upload**: `gh release create V<version>` (or `gh release edit` if it already exists) with the dmg, zip, and sha256. Title is taken from the first `# ` line of `RELEASE_NOTES.md`.
7. **stage:homebrew-tap**: `repository_dispatch` (`kaku_release_published`) to `tw93/homebrew-tap` triggering `bump.yml`. Polls `Casks/kakuku.rb` through the GitHub contents API for the new version (default 12 attempts, 15s apart). The official `homebrew/cask` token is `kaku` and is bumped by Homebrew livecheck from the GitHub release; this stage only updates the personal tap for existing `tw93/tap/kakuku` installs.

## Resume after failure

`release.sh` accepts these flags to skip already-completed stages:

| Flag | Skips | Use when |
|---|---|---|
| `--notarize-only` | build | Build succeeded; notarization failed or was interrupted. |
| `--upload-only` | build, notarize | Notarized `dist/Kaku.app` and `Kaku.dmg` exist on disk; only need to tag + upload + tap. |
| `--tap-only` | build, notarize, upload | GitHub release exists; only the Homebrew tap dispatch needs to rerun. |

Resume flags require the corresponding artifacts in `dist/` to still be present.

## Common blockers

- **notarytool prints `Submission ID received` and then fails**: the submission was created but the DMG upload to Apple's S3 did not finish (there is no `Successfully uploaded file` line), so that submission stays `In Progress` forever and waiting on it is pointless. Once the network is back, resubmit the same artifacts with `./scripts/release.sh --notarize-only`; a good submission came back Accepted in about four minutes (V0.25.0).
- **Asset upload fails with `HTTP 408: Upload body timed out` or `EOF`**: the proxy cut the long upload; `gh release create` then deletes the new release and keeps the tag. Rerun `env -u HTTPS_PROXY -u HTTP_PROXY -u ALL_PROXY -u https_proxy -u http_proxy -u all_proxy ./scripts/release.sh --upload-only` (gh reads only proxy variables, not the macOS system proxy). Upload failures may be retried up to five times, 30 seconds apart (maintainer 2026-10-20); V0.26.0 went through on the first direct retry even with the route on a TUN interface. Start a full release with the same `env -u` prefix.
- **`Local main is not synchronized with origin/main`**: push the pending commit. `release.sh` requires the tag to point at a commit that exists on origin.
- **`rcodesign` not found**: `cargo install apple-codesign`, then verify with `which rcodesign`. Do not try `brew install rcodesign`; it is not a core formula.
- **`No Developer ID Application certificate found`**: re-import the certificate from the maintainer-approved private backup through Keychain Access, using the password from the private runbook. Never add either location to this file.
- **`Notarization credentials not found`**: follow the ignored private setup runbook to provision one of the environment/keychain inputs described under Credential prerequisites, then rerun `./scripts/release.sh --dry-run`. The script otherwise prompts interactively, which fails in non-interactive shells.
- **rcodesign S3 connect timeout**: `s3 upload error: HTTP connect timeout occurred after 3.1s` identifies the failed upload connection, not a credential fault. `notarize.sh` retries once on rcodesign and stops if the network failure persists. Preserve the signed artifact, report the blocked submission, and resume only after the maintainer resolves the network; do not switch to notarytool to retry the same failure.
- **`No Keychain password item found for profile`**: a profile-name entry alone does not establish a working login. An installed Apple `notarytool` can reuse the existing ASC `.p8` key with `--key`, `--key-id`, and `--issuer`, without creating a Keychain login. Resolve the inputs from the private runbook and keep their values out of displayed commands and logs. For S3 upload failures, apply the same one-retry network budget above and keep the signed artifact fixed. After `Accepted`, retrieve the submission log and verify its SHA-256 against the submitted DMG, then run `./scripts/notarize.sh --staple-only` and `./scripts/nightly.sh --upload-only` from the same source commit. See [Apple's notarization API workflow](https://developer.apple.com/documentation/notaryapi/submitting-software-for-notarization-over-the-web).
- **Homebrew tap verifier timed out at 12/12**: the tap workflow commits `kakuku <version>` to `tw93/homebrew-tap` main on success; verify with `gh api repos/tw93/homebrew-tap/commits/main --jq .commit.message`. The verifier reads the cask through the GitHub contents API (`Accept: application/vnd.github.raw`), not the Fastly-cached `download_url`. Network errors retry once and stop, and other API errors stop immediately; the 12-poll budget only waits for a version change. A version-poll timeout means the expected version was not observed: open the run URL the script printed. If the tap commit is present the release is complete. Widen the window with `HOMEBREW_TAP_VERIFY_ATTEMPTS` / `HOMEBREW_TAP_VERIFY_SLEEP_SECONDS`, or rerun `./scripts/release.sh --tap-only`; `REQUIRE_HOMEBREW_TAP_UPDATE=0` only downgrades the failure to a warning.
- **Tap run fails with `Permission to tw93/homebrew-tap.git denied to github-actions[bot]` (403)**: seen on V0.30.0 (2026-11-16) although the job's token listed `Contents: write`, the tap had no branch protection or rulesets, and a rerun failed the same way; the cause is still unknown. Check that the uploaded `Kaku.dmg` digest (`gh release view V<version> --json assets`) equals `shasum -a 256 dist/Kaku.dmg`, then set `version` and `sha256` in `Casks/kakuku.rb` with `gh api -X PUT repos/tw93/homebrew-tap/contents/Casks/kakuku.rb` as tw93, message `kakuku <version>`, and read the file back.
- **`rcodesign notarization failed` right after the log shows `"status": "Accepted"`**: Apple accepted; the step died stapling. rcodesign cannot staple an unsigned DMG, which is what `build.sh` produces, and the script used to pass `--staple` (removed 2026-09-10). Do not touch credentials. Recover with `./scripts/notarize.sh --staple-only` then `./scripts/nightly.sh --upload-only`.
- **`codesign: A timestamp was expected but was not found`** (or `timestamp service is not available`): the timestamp request failed during signing; this message alone does not establish a certificate fault or identify the network cause. `build.sh` retries timestamp failures once before aborting. If that retry fails, stop the release, perform read-only network diagnosis, and report the blocked signing step. Resume only after the maintainer resolves the network problem; do not rerun the build or change proxy settings to retry the same failure.
- **`codesign: code object is not signed at all, In subcomponent: .../MacOS/k`** while signing `kaku-gui`: `kaku-gui` is the bundle's main executable and codesign validates its siblings as nested code, so every other executable in `Contents/MacOS` must already be signed. `build.sh` signs `kaku` and `k` before `kaku-gui` since 2026-09-10; if a new helper binary is added to the bundle, add it to that loop before `kaku-gui`.
- **`stapler` fails with CloudKit timeout, exit code 68**: the log reads `The staple and validate action failed! Error 68` right after `Notarization accepted`. Notarization already succeeded; only ticket retrieval from `api.apple-cloudkit.com` timed out. Do not re-notarize. One `./scripts/notarize.sh --staple-only` retry is allowed; if the network failure repeats, stop for read-only diagnosis and wait for the maintainer to resolve it. Only after stapling succeeds, resume with `./scripts/release.sh --upload-only`. The staple-only path regenerates `kaku_for_update.zip` and its sha256 on purpose: attaching the ticket changes the app, so the in-app update archive must be rebuilt after stapling, never before.
- **Tag already exists on origin at a different SHA**: do not force-push tags. Pick the next patch number, bump versions, and start over.

## Environment variable overrides

| Variable | Default | Purpose |
|---|---|---|
| `KAKU_SIGNING_IDENTITY` | auto-detect | Override the Developer ID Application identity. |
| `KAKU_ASC_API_KEY_PATH` | keychain item `kaku-asc-api-key-path` | Path to rcodesign ASC API key JSON. |
| `KAKU_NOTARYTOOL_PROFILE` | keychain item `kaku-notarytool-profile` | notarytool keychain profile name. |
| `HOMEBREW_TAP_TOKEN` | `gh auth token` | GitHub token for tap dispatch. |
| `REQUIRE_HOMEBREW_TAP_UPDATE` | `1` | Set to `0` to allow release to succeed when tap dispatch fails. |
| `HOMEBREW_TAP_VERIFY_ATTEMPTS` | `12` | Polls of the tap cask before the verifier gives up. |
| `HOMEBREW_TAP_VERIFY_SLEEP_SECONDS` | `15` | Seconds between tap cask polls. |
| `RUN_CLIPPY` | `0` | Set to `1` to run `cargo clippy` during stage:checks. |
| `SKIP_TESTS` | `0` | Set to `1` to skip `make test` during stage:checks. |
| `OUT_DIR` | `<repo>/dist` | Override artifact output directory. |
| `PROFILE` | `release-opt` | Cargo profile. Only `release` and `release-opt` are accepted. |
| `BUILD_ARCH` | `universal` | Passed through to `build.sh`. |

## After release

An authorized stable release includes closing out the post-release tails below in the same run without asking again (maintainer 2026-12-03):

- GitHub Release URL: `https://github.com/tw93/Kaku/releases/tag/V<version>`.
- Official Homebrew cask users get the new version after Homebrew livecheck/bump; verify with `brew update && brew info --cask kaku`. Personal-tap users get it once the tap workflow finishes; verify with `brew info --cask tw93/tap/kakuku`.
- In-app updates (`kaku-gui/src/update.rs`, Kaku's own updater, not Sparkle) download `kaku_for_update.zip` and its `.sha256` from the latest GitHub Release.
- Refresh the rolling `nightly` prerelease (`./scripts/nightly.sh --upload-only`) when `dist/Kaku.dmg` is the notarized, stapled release DMG and `nightly` points at an older commit, so `nightly` never lags behind the latest stable release.
- Sync, verify, commit, and push the site on the `vercel` branch checkout (kept beside this one as `kaku-site`) in the same run: bump every current-version pointer listed in that branch's `.agents/skills/product-docs/SKILL.md` (Workflow step 5, the one list of files to bump, which `scripts/check_public_facts.py` asserts), run `python3 scripts/build_releases.py`, regenerate markdown/feeds/fonts per that worktree's AGENTS.md, update affected `sitemap.xml` / `schemamap.xml` / `sitemap-index.xml` `lastmod` dates, run all public-facts and sitemap checks, and push `vercel`. Its checks compare against live releases, so skipping this turns Public facts red on every later site push (0.27.1, 10-27 to 11-01).
- Add the six positive reactions to the new release; this is part of shipping. Skip `-1` and `confused`.

  ```bash
  id=$(gh api repos/tw93/Kaku/releases/tags/V<version> --jq .id)
  for c in +1 laugh heart hooray rocket eyes; do
      gh api -X POST "repos/tw93/Kaku/releases/$id/reactions" -f content="$c"
  done
  ```

For the announcement post (X / WeChat): community first, 2-4 highlights, user-experience framing, one opinionated sentence. The release notes file is a different artifact; do not paste it as the announcement.
