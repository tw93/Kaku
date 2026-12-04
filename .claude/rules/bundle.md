---
paths:
  - "scripts/build.sh"
  - "kaku-gui/src/main.rs"
  - "crates/procinfo/src/macos.rs"
  - "scripts/test_main_menu.py"
  - "scripts/update_helper.sh"
---

# App bundle layout

Moved from the root `AGENTS.md` Working Rules.

- Bundle layout (2026-10-29): the bundle ships one binary. `Contents/MacOS/kaku` and `Contents/MacOS/k` are relative symlinks to `kaku-gui`, which picks by the name it was started under (`multicall_entry` in `kaku-gui/src/main.rs`): `kaku-gui` is the GUI, `k` the chat CLI (`kaku_gui_lib::cli_chat::k_main`), and any other name the CLI (`kaku::cli_main`, the `kaku` crate is a lib), as the standalone CLI ran under whatever name a user linked it to. The separate binaries were 93% and 87% the same code. `proc_pidpath` resolves the symlink, so `LocalProcessInfo::executable_path` (`crates/procinfo/src/macos.rs`) maps a `kaku-gui` process back to `kaku` or `k` by its argv0 with the same rule; change both together. Scripts that exec the CLI must not resolve the symlink (`test_main_menu.py` uses `absolute()`). `build.sh` builds only `--bin kaku-gui`; the `kaku` and `k` bin targets remain for `cargo run` and tests. No ANGLE dylibs ship: the WezTerm-era copy was x86_64-only, so Apple Silicon always fell back to CGL, and only Intel users who set `prefer_egl = true` with the OpenGL front end lost it (they get CGL, the Intel default). The Unicode name table is a compressed data file. Do not reintroduce a separate CLI binary or bundle `Frameworks/` without measuring the package size.
