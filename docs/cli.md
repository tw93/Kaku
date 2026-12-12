# CLI Reference

Run `kaku` in your terminal to see all available commands.

## kaku ai

Open the AI settings panel inside Kaku. Configure external coding tools (Claude Code, Codex, Gemini CLI, Copilot CLI, Kimi Code, etc.) and Kaku Assistant.

```bash
kaku ai
```

## kaku chat

Start Kaku's standalone AI chat from any shell. This is a discoverable alias for the bundled `k` helper, so it works even when `k` is not on your PATH.

```bash
kaku chat                 # open interactive chat
kaku chat "explain this"  # one-shot prompt
```

The chat uses `~/.config/kaku/assistant.toml`, shares the same conversation and memory files as the `Cmd + L` overlay, and supports `/new`, `/resume`, `/clear`, `/status`, `/memory`, and `/exit` in interactive mode.

## kaku config

Open the Kaku configuration TUI for common settings and Lua overrides. It creates `~/.config/kaku/kaku.lua` if it is missing. Inside Kaku, `Cmd + ,` opens the same screen.

```bash
kaku config
```

## kaku doctor

Check the Kaku app bundle, PATH entries, and zsh or fish shell integration. Use this first if something feels broken.

Every run also writes a diagnostic bundle to `~/.local/share/kaku/diagnostics/Kaku-Diagnose.zip`: the report, logs, recent crash reports, a short sample of a running Kaku, and any GUI stalls Kaku recorded on its own. Home paths, the host name, MAC addresses, serial numbers and credential-looking values are replaced first, `assistant.toml` is never read, and nothing leaves your Mac. Attach the zip when you report an issue. If Kaku itself is frozen, run `kaku doctor` from Terminal.app.

```bash
kaku doctor
kaku doctor --shell fish       # check fish even when $SHELL points to zsh
kaku doctor --shell fish --fix # repair the selected integration
```

## kaku update

Check for and install the latest Kaku release.

```bash
kaku update
```

## kaku reset

Remove Kaku-managed shell and tmux integration, Kaku-managed git delta defaults, selected Kaku state, and managed theme blocks in `~/.config/kaku/kaku.lua`. It also deletes Kaku AI memory (`soul/` and `ai_chat_memory.md`), the AI chat onboarding flag, and the `backups/` folder in `~/.config/kaku`. User-authored Lua outside managed blocks is preserved. Use with caution and run `kaku init` again if you want shell integration back.

```bash
kaku reset
kaku reset --shell fish # use fish for restart and restore guidance
```

## kaku remote

Use this Mac's terminals from a browser on another device, through Kaku's relay. Remote access is off until you turn it on.

```bash
kaku remote               # turn remote access on (asks first) and print a pairing link
kaku remote devices       # list paired browsers
kaku remote revoke <id>   # unpair a browser; its open sessions end within seconds
kaku remote off           # turn remote access off
kaku remote --reset       # new identity, every browser unpaired
```

It works in a browser on another computer or a phone, where tabs sit in a side drawer that shows each agent's topic and status. Open the link in the browser you want to pair, check that the browser and `kaku remote` show the same six-digit code, and press Enter in the terminal to allow it, or Ctrl+C to refuse. Someone who gets hold of the link cannot pair without that Enter. A link works once, for 10 minutes, so run `kaku remote` again for each device. After pairing, bookmark the page: the browser keeps its own key and comes back without a new link. What you type and see is encrypted between the browser and Kaku, and the relay only forwards it. Kaku posts a notification when a paired browser returns after a while. `kaku doctor` shows whether Kaku is connected to the relay.

## kaku init

Set up Kaku's shell integration for zsh or fish. When both shells are installed, an interactive run asks which one to configure. Use `--shell` to make the choice explicit in scripts or when `$SHELL` does not match your daily shell. Also installs optional CLI tools (Starship, Delta, Lazygit, Yazi) via Homebrew.

```bash
kaku init
kaku init --shell fish
kaku init --shell zsh --update-only
```

If the `kaku` command goes missing from your shell, restore it with:

```bash
/Applications/Kaku.app/Contents/MacOS/kaku init --update-only
exec zsh -l
```

## kaku cli

Interact with the Kaku multiplexer from scripts and external tools.

```bash
kaku cli split-pane                          # split current pane
kaku cli split-pane -- bash -c "echo hello"  # split and run a command
kaku cli --help                              # list all subcommands
kaku cli split-pane --help                   # help for a specific subcommand
```

Useful for integrating Kaku with AI tools or shell scripts that need to open panes or tabs programmatically.

`wait` and `events` read the state Claude Code and Codex report over OSC 7501 (`working`, `blocked`, `done`, `error`, `idle`), which `list --format json` shows as `program_status`:

```bash
kaku cli wait --pane-id 5 --for done,blocked --next --timeout 20m   # until that agent finishes or needs you
kaku cli events --for blocked                                       # a line each time a pane starts waiting on you
kaku cli handoff --timeout 15m -- gh auth login                     # open a tab for interactive login, return its exit code and focus back
kaku cli handoff --type-only -- 'sudo make install'                 # type into a new tab without pressing Enter
kaku cli get-text --pane-id 5 --last-command --json                 # last command's output and OSC 133 exit code
```

`handoff` exits with the command's own code, 124 when `--timeout` passes first, and 130 when the tab is closed early or the command is interrupted with Ctrl+C. Run from outside Kaku it opens the tab in a new window. `--type-only` refuses text holding a newline or another control character, since that would press Enter.

The [kaku skill](../skills/kaku/SKILL.md) teaches a coding agent to use these commands, including handing you a command that needs your password or login in a new tab. Install it for Claude Code, Codex and other agents:

```bash
npx skills add tw93/Kaku --skill kaku
```

Or for Claude Code alone:

```bash
mkdir -p ~/.claude/skills/kaku
curl -fsSL https://raw.githubusercontent.com/tw93/Kaku/main/skills/kaku/SKILL.md -o ~/.claude/skills/kaku/SKILL.md
```
