---
paths:
  - "assets/shell-integration/**"
---

# Shell integration

These scripts run in the user's shell. Moved from the root `AGENTS.md` (Working Rules and Current Risk Areas); symlink-safe writes, including the four shell `write_through` copies, stay in the root `AGENTS.md` Current Risk Areas because the Rust writers need them too.

- Narrowing a default that existing users already depend on must ship the other camp's explicit path in the same change. Shell integration scopes the Starship prompt to `TERM_PROGRAM=Kaku` OR (`$TMUX` and `KAKU_SESSION`), with `KAKU_PROMPT_EVERYWHERE=1` as the opt-in for every terminal; Smart Tab stays Kaku-only (#503). The predicate is duplicated inside each installer, five times in `setup_zsh.sh` and four in `setup_fish.sh`, so grep both files and change every copy. `assets/shell-integration/tests/prompt_scope_smoke.sh` gates the placements in CI via `.github/workflows/checks.yml`, and `docs/faq.md` is the user-facing half; a change that re-narrows the scope must update both installers, the smoke and the doc together.
- `assets/shell-integration` scripts run in the user's shell, not just at build time. Bash heredocs that generate zsh (e.g. `setup_zsh.sh` writing `kaku.zsh`) expand backticks and `$(...)` at generation time, so escape any that must reach the output literally (#450), and never put `local` outside a function (#432/#441). An expired `.zcompdump` needs `compinit && touch` after a successful full check: `compinit` can leave an unchanged dump's timestamp untouched. Keep the failure path stale and run `assets/shell-integration/tests/compinit_cache_smoke.sh`, which checks the next shell returns to `-C`. CI gates this: shellcheck (`--severity=error`, catches SC2168) over the bash scripts plus a `zsh -n` parse check of the generated `kaku.zsh` in the setup smoke.
