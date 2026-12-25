# Keybindings

Every default shortcut, and how to add your own.

All keybindings use macOS-native modifier keys. `Opt` = Option/Alt, `Ctrl` = Control.

## Window

| Action | Shortcut |
| --- | --- |
| New window | `Cmd + N` |
| Close pane / tab / hide | `Cmd + W` |
| Close current tab | `Cmd + Shift + W` |
| Hide application | `Cmd + H` |
| Minimize window | `Cmd + M` |
| Toggle fullscreen | `Cmd + Ctrl + F` |
| Quit | `Cmd + Q` |
| Toggle global window | `Cmd + Opt + Ctrl + K` |

> `Cmd + W` is smart: closes the active pane if there are multiple panes, closes the tab if there are multiple tabs or windows, otherwise hides the app.

## Tabs

| Action | Shortcut |
| --- | --- |
| New tab | `Cmd + T` |
| Switch to tab 1–8 | `Cmd + 1` – `Cmd + 8` |
| Switch to the last tab | `Cmd + 9` |
| Previous tab | `Cmd + Shift + [` |
| Next tab | `Cmd + Shift + ]` |
| Next tab needing you (dot lit) | `Cmd + J` |
| Open Tab Navigator | `Cmd + Shift + O` |
| Close the highlighted tab in the Tab Navigator | `Backspace` with an empty filter |
| Close tab | `Cmd + Shift + W` |
| Reopen closed tab | `Cmd + Shift + T` |
| Rename tab | `Cmd + Shift + I` or double-click tab title |

## Panes

| Action | Shortcut |
| --- | --- |
| Split vertical | `Cmd + D` |
| Split horizontal | `Cmd + Shift + D` |
| Toggle split direction | `Cmd + Shift + S` |
| Zoom / unzoom pane | `Cmd + Shift + Enter` |
| Navigate panes | `Cmd + Opt + Arrows` |
| Resize pane | `Cmd + Ctrl + Arrows` |

## Shell Editing

| Action | Shortcut |
| --- | --- |
| Jump word left / right | `Opt + Left` / `Opt + Right` |
| Jump to line start / end | `Cmd + Left` / `Cmd + Right` |
| Delete to line start | `Cmd + Backspace` |
| Delete word | `Opt + Backspace` |
| Newline without execute | `Cmd + Enter` or `Shift + Enter` |

## Font Size

| Action | Shortcut |
| --- | --- |
| Increase | `Cmd + =` |
| Decrease | `Cmd + -` |
| Reset | `Cmd + 0` |

## Kaku Features

| Action | Shortcut |
| --- | --- |
| Clear screen + scrollback | `Cmd + K` |
| Open Settings panel | `Cmd + ,` (type to filter model lists inside the panel) |
| Open Command Palette | `Cmd + Shift + P` |
| Open AI settings | `Cmd + Shift + A` |
| Open AI Chat | `Cmd + L` |
| Apply Kaku Assistant suggestion | `Cmd + Shift + E` |
| Restore previous window snapshot | `Cmd + Opt + Shift + T` |
| Open lazygit | `Cmd + Shift + G` |
| Open yazi file manager | `Cmd + Shift + Y` |
| Browse remote files (SSH) | `Cmd + Shift + R` |
| Open Doctor panel | `Ctrl + Shift + L` |

## Mouse

| Action | Trigger |
| --- | --- |
| Copy selection to clipboard | Release left mouse button after selecting |
| Open the pane context menu | Right-click inside pane |
| Open the tab context menu (New/Navigator/Close) | Right-click on tab |
| Open new tab | Click `+` button in tab bar |
| Open link | `Cmd + Click` |
| Move cursor to clicked column | `Opt + Click` (same row, shell prompt only) |

## Custom Keybindings

Add bindings to `~/.config/kaku/kaku.lua` by **appending** to `config.keys`. Do not assign a new table. That would erase Kaku's defaults.

```lua
-- ~/.config/kaku/kaku.lua (after loading bundled config)
table.insert(config.keys, {
  key = 'RightArrow',
  mods = 'CMD|SHIFT',
  action = wezterm.action.ActivatePaneDirection('Right'),
})

-- Example: rebind AI Chat to Cmd+Shift+Space (original default):
table.insert(config.keys, {
  key = 'Space',
  mods = 'CMD|SHIFT',
  action = wezterm.action.EmitEvent('kaku-ai-chat'),
})
```

For the full list of available actions, see the [WezTerm KeyAssignment reference](https://wezfurlong.org/wezterm/config/lua/keyassignment/).

---

Source: https://kaku.fun/docs/keybindings
Site index for LLMs: https://kaku.fun/llms.txt
