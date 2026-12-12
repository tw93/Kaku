---
name: kaku
description: Drive Kaku panes from a coding agent running inside Kaku - split a pane for a dev server or tests, type into another pane, read its screen, wait for another agent or command to finish, and hand the user a command that needs their password or login. Use when TERM_PROGRAM is Kaku and WEZTERM_PANE is set. Not for other terminals.
---

# Kaku for coding agents

You are running inside Kaku when `TERM_PROGRAM` is `Kaku`; `WEZTERM_PANE` holds your own pane id. Every command below goes through `kaku cli` and works on panes of the Kaku window you are in. Never close or type into a pane you did not start unless the user asks.

## Run something beside yourself

```sh
pane=$(kaku cli split-pane --bottom --percent 30 -- npm run dev)   # prints the new pane id
kaku cli split-pane --right -- claude                              # a second agent
```

A pane closes when its command ends, so send output you need later to a file:

```sh
pane=$(kaku cli split-pane --bottom -- sh -c 'go test ./... > /tmp/kaku-test.log 2>&1')
kaku cli wait --pane-id "$pane" --for exit --timeout 10m
tail -n 80 /tmp/kaku-test.log
```

## Type into a pane and read it

```sh
kaku cli send-text --pane-id 3 --no-paste $'npm run migrate\r'   # \r presses Enter
kaku cli get-text --pane-id 3 --last-command                      # output of the last command (OSC 133)
kaku cli get-text --pane-id 3 --last-command --json               # {"output":"...","exit_code":0}
kaku cli get-text --pane-id 3                                     # what is on screen now
kaku cli get-text --pane-id 3 --start-line -200                   # with 200 rows of scrollback
kaku cli list --format json                                       # every pane, its title, cwd and state
```

## Hand the user a command that needs them

When a command needs the user's password, a browser login or a confirmation, do not ask them to copy it or run it through your own shell: open it in a new tab, which Kaku focuses, and say in your own pane what to do there.

Run it now; the user only types what it asks for, the tab closes when it ends, focus returns to your pane, and `handoff` exits with the command's own exit code (124 on `--timeout`, 130 if the tab is closed early or the command is interrupted with Ctrl+C):

```sh
kaku cli handoff --timeout 15m -- gh auth login
kaku cli handoff --lines 20 -- make deploy          # also print the last 20 lines of output
```

Or type it without running it, when the user should read it first (prints the new pane id):

```sh
pane=$(kaku cli handoff --type-only -- 'sudo make install')
kaku cli get-text --pane-id "$pane" --last-command --json         # after they say it is done
```

On older Kaku releases without `handoff`, fall back to `pane=$(kaku cli spawn --cwd "$PWD" -- sh -c 'cmd; echo $? > /tmp/rc') && kaku cli wait --pane-id "$pane" --for exit && kaku cli activate-pane --pane-id "$WEZTERM_PANE"`.

Never send the user's secret yourself, and never pass `--lines` or read the screen back when the command prints or prompts for a secret.

## Wait for another agent

Claude Code (2.1.295 and later) and Codex (0.163 and later) report their state to Kaku (OSC 7501): `working`, `blocked` (waiting for the user), `done`, `error` or `idle`. `kaku cli list --format json` shows it as `program_status`.

```sh
kaku cli send-text --pane-id 5 --no-paste $'review the changes in src/auth\r'
kaku cli wait --pane-id 5 --for done,blocked,error --next --timeout 20m
kaku cli get-text --pane-id 5 --start-line -100
```

- `wait` prints the state that ended it and exits 0, exits 2 on `--timeout`, and exits 1 when it cannot reach Kaku or the pane does not exist.
- `--next` only counts a state once the pane has left the one it was in, so a `done` left from the agent's previous turn does not end the wait before the agent starts working again.
- `exit` in `--for` means the pane closed, including before `wait` started.
- A program that never reports a state (a plain shell, a build) only ends a wait with `exit`.

## Watch every pane

```sh
kaku cli events                      # "pane 5 claude: working -> blocked", until interrupted
kaku cli events --for blocked --once # stop at the first pane that needs the user
kaku cli events --json               # {"pane_id":5,"title":"claude","from":"working","to":"blocked"}
kaku cli events --pane-id 5          # one pane; ends when it closes
```

When you are blocked and need the user, say so in your own pane: Kaku already marks the tab and notifies them.
