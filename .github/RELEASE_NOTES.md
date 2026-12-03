# V0.32.0 Obsidian

<div align="center">
  <img src="https://raw.githubusercontent.com/tw93/Kaku/main/assets/logo.png" alt="Kaku Logo" width="120" height="120" />
  <h1 style="margin: 12px 0 6px;">Kaku V0.32.0</h1>
  <p><em>A fast, out-of-the-box terminal built for AI coding.</em></p>
</div>

### Changelog
1. **Pure Black Theme**: Pick `Pure Black` in `kaku config` or set `config.color_scheme = 'Pure Black'` for Kaku Dark's palette on a true black background, while `Auto` continues switching between Kaku Dark and Kaku Light.
2. **Smooth Tab Dragging**: Dragging a tab now moves it smoothly with the pointer while the tabs it passes slide out of its way.
3. **Running Processes on Close**: Closing a pane or tab, quitting Kaku, or restarting to update now lists the foreground programs that are still running in the confirmation prompt.
4. **Two-Line Prompts on Resize**: Two-line zsh prompts such as Powerlevel10k stay intact instead of stacking into extra copies when the window width changes.
5. **Quieter Inline Error Fixes**: Kaku Assistant skips expected exit-1 queries (`grep`, `rg`, `diff`), local shell scripts, build or test runs, and routine git workflows, staying silent unless it has a safe command to suggest.
6. **Touch Mode and Window Menu**: Long-press context menus now require `Window > Touch Mode`, and the `Window` menu displays checkmarks for Full Screen, Always on Top, Touch Mode, and Zoom Pane.
7. **Drag and Drop Crash Fix**: Dragging items with an empty filename pasteboard onto a Kaku window no longer causes a crash.
8. **Shell Aliases and Cursor Reset**: Shell setup keeps any existing `g` command, function, or alias instead of overriding it with `git`, and leaving editors such as Neovim or Helix restores your configured cursor style.
9. **Input Methods, Audio, and Remote Polish**: Ending an IME composition with an arrow or function key keeps the committed text, hosted CLI tools can request macOS system audio recording permission, branch-drawing glyphs use lighter lines, and the remote web terminal uses thin scrollbars when a mouse is connected.

### 更新日志
1. **Pure Black 纯黑主题**：在 `kaku config` 中选择 `Pure Black` 或设置 `config.color_scheme = 'Pure Black'` 即可在纯黑背景上使用 Kaku Dark 配色，`Auto` 仍保持在 Kaku Dark 和 Kaku Light 之间自动切换。
2. **顺滑拖拽标签页**：拖动标签页时标签会跟随鼠标平滑移动，经过的相邻标签也会自动让位。
3. **关闭与退出显示运行进程**：关闭分屏、关闭标签页、退出 Kaku 或重启更新时，确认弹窗会直接列出当前仍在运行的前台程序。
4. **双行提示符缩放不重影**：调整窗口宽度时，Powerlevel10k 等双行 zsh 提示符不会再叠出多份副本。
5. **更克制的行内报错建议**：Kaku Assistant 会跳过 `grep`、`rg`、`diff` 等正常返回 1 的查询、本地脚本、构建测试命令以及常规 git 流程，只在有安全可用的修复命令时才提示。
6. **触控模式与窗口菜单状态**：长按呼出右键菜单改为仅在开启 `Window > Touch Mode` 时生效，`Window` 菜单也会同步显示全屏、置顶、触控模式和分屏放大的勾选状态。
7. **拖入窗口崩溃修复**：向 Kaku 窗口拖入文件列表为空的粘贴板内容时不再触发闪退。
8. **保留已有 `g` 命令与恢复光标样式**：系统中已有 `g` 命令、函数或别名时不会被覆盖成 `git`，退出 Neovim、Helix 等全屏编辑器后也会恢复你原本配置的光标样式。
9. **输入法、系统录音权限与远程细节**：输入法组词时按方向键或功能键上屏不再丢字，在 Kaku 中运行的命令行工具可以正常申请 macOS 系统音频录制权限，分支图线条更纤细，远程网页端外接鼠标时也会使用细滚动条。

Special thanks to @qyangcv for their contribution to this release.

> https://github.com/tw93/Kaku
