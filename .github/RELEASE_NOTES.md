# V0.33.0 Encore

<div align="center">
  <img src="https://raw.githubusercontent.com/tw93/Kaku/main/assets/logo.png" alt="Kaku Logo" width="120" height="120" />
  <h1 style="margin: 12px 0 6px;">Kaku V0.33.0</h1>
  <p><em>A fast, out-of-the-box terminal built for AI coding.</em></p>
</div>

### Changelog
1. **Program Resume**: Programs that support the Program Resume Protocol come back in their own pane after Kaku restarts, and a resumed program that is interrupted or no longer installed leaves you in a shell in the same pane.
2. **Hand a Command to You**: `kaku cli handoff` lets a coding agent open a new tab for a command that needs your password or login, wait for it, and get its exit code back.
3. **Last Command Output**: `kaku cli get-text --last-command` returns only the output of the last command, and `--json` adds its exit code.
4. **Notifications Jump to Their Pane**: Clicking a notification brings the pane that raised it to the front, together with its tab and window.
5. **Faster Git Typing**: Typing `git checkout <branch>` and other git commands in zsh no longer pauses on every keystroke.
6. **First Shell Starts Right Away**: On a fresh install the first zsh no longer waits on a download from GitHub before it runs commands.
7. **Terminal and Shell Fixes**: Interactive CLIs that reset the scroll region no longer leave duplicate content behind, `Cmd + Shift + Y` in Fish opens Yazi without an unknown command error, a tab drag stops instead of moving another tab when the tabs change under it, and the close confirmation names Claude Code instead of its version number.

### 更新日志
1. **程序恢复**：支持 Program Resume Protocol 的程序会在 Kaku 重启后回到原来的分屏里继续运行，恢复后被中断或已经卸载的程序会把你留在同一个分屏的 shell 里。
2. **把命令交到你手上**：编码助手可以用 `kaku cli handoff` 为需要你输入密码或登录的命令打开一个新标签页，等它结束后拿到退出码。
3. **读取上一条命令的输出**：`kaku cli get-text --last-command` 只返回上一条命令的输出，加上 `--json` 还会带上退出码。
4. **点击通知回到对应分屏**：点击通知会把发出它的分屏连同所在的标签页和窗口一起带到前台。
5. **输入 git 命令不再卡顿**：在 zsh 里输入 `git checkout <branch>` 这类 git 命令时不会再每敲一个键都停顿。
6. **首个 shell 立即可用**：全新安装后第一个 zsh 不会再等一次来自 GitHub 的下载才开始执行命令。
7. **终端与 shell 修复**：重置滚动区域的交互式命令行工具不会再留下重复内容，Fish 里按 `Cmd + Shift + Y` 打开 Yazi 不再提示未知命令，拖动标签页途中标签变化时会停止拖动而不是移错标签，关闭确认里 Claude Code 显示为名称而不是版本号。

Special thanks to @enf-alan and @darion-yaphet for their contributions to this release.

> https://github.com/tw93/Kaku
