# V0.35.0 Focus

<div align="center">
  <img src="https://raw.githubusercontent.com/tw93/Kaku/main/assets/logo.png" alt="Kaku Logo" width="120" height="120" />
  <h1 style="margin: 12px 0 6px;">Kaku V0.35.0</h1>
  <p><em>A fast, out-of-the-box terminal built for AI coding.</em></p>
</div>

### Changelog
1. **Open File Links at the Line**: `Cmd + Click` on a path such as `src/main.rs:42:10` opens at that line and column in Cursor, VS Code, Windsurf, Zed, Sublime Text, Xcode, and JetBrains IDEs, opens Vim, Neovim, and Helix in a new tab, and falls back to the file's default Finder editor when VS Code is not installed.
2. **Kaku Assistant**: File writes and patches show a unified diff before you approve them, `@file` and `@git` attach project files or current git changes, conversations stay scoped to each working directory, and multi-line drafts support Up and Down movement, undo, and Chinese input methods without losing text.
3. **Safer `Cmd + Shift + E` Fixes**: `Cmd + Shift + E` runs read-only commands right away and pastes anything that edits files, builds, installs, or keeps running for you to review first, while automatic error fixes send only the failed command's own output with keys and tokens masked.
4. **Coding Agents in Tabs**: Tabs recognize Aider, Goose, OpenCode, Crush, and Amp alongside existing agents, show an attention dot when a long-running agent stops printing and waits for you, pass `Shift + Enter` through the agent's keyboard protocol, and let `Cmd + V` paste screenshots into an agent prompt.
5. **Faster Rendering, Input, and Shells**: Keystrokes appear right away while output streams, WebGPU draws sharper text with display-matched frame pacing and font-scaled trackpad scrolling, Zsh and Fish prompts avoid extra subprocesses while bringing Smart Tab and working-directory tracking to Fish, and lower-resolution external displays start at the right font size.
6. **Reliable Updates on macOS 27.3**: Restart to Update finishes replacing Kaku and refreshing shell integration before quitting the running app, so macOS Background Task Management can no longer interrupt the update and reopen the old version.
7. **Remote Web Terminal and CLI**: `kaku remote` connects over IPv6 direct WebRTC paths as well as IPv4 and aligns wide CJK characters in the browser, while `kaku config`, `kaku ai`, and `kaku doctor` validate configuration files and custom install locations cleanly.

### 更新日志
1. **文件链接直达行号**：`Cmd + Click` 点击 `src/main.rs:42:10` 这类路径时，会在 Cursor、VS Code、Windsurf、Zed、Sublime Text、Xcode 和 JetBrains 系列编辑器中直接跳到对应行列，Vim、Neovim、Helix 会在新标签页中打开，未安装 VS Code 时则调用 Finder 里该类文件的默认编辑器定位到行。
2. **Kaku Assistant**：写入或修改文件前会先展示统一对比差异，`@file` 和 `@git` 可直接附带项目文件或当前 git 变更，对话按工作目录独立保存，多行草稿支持上下方向键移动、撤销以及中文输入法组词而不丢字。
3. **更稳妥的 `Cmd + Shift + E` 修复**：`Cmd + Shift + E` 对只读命令直接执行，凡是会改文件、构建、安装或持续运行的命令都只粘贴到命令行等你确认，自动报错修复也只发送当前失败命令自己的输出并自动遮蔽常见密钥。
4. **标签页深度支持编码助手**：标签栏新增识别 Aider、Goose、OpenCode、Crush 与 Amp，长时间工作的助手停下等待你处理时会亮起提醒圆点，`Shift + Enter` 会按助手支持的键盘协议换行，`Cmd + V` 可直接把剪贴板截图贴进助手输入框。
5. **渲染、输入与 Shell 提速**：大量输出滚动时敲击键盘也能即时回显，WebGPU 渲染文字更清晰并匹配屏幕刷新率与字号缩放触控板滚动，Zsh 与 Fish 提示符减少子进程开销并为 Fish 补齐智能 Tab 与目录同步，低分辨率外接主屏冷启动也会直接使用合适字号。
6. **macOS 27.3 自动更新修复**：重启更新会在退出当前应用前先完成新包替换与 shell 集成刷新，不再被 macOS 后台任务管理中途打断并反复回到旧版本。
7. **远程网页终端与命令行**：`kaku remote` 支持通过 IPv6 建立点对点直连并在浏览器中对齐中日韩宽字符，`kaku config`、`kaku ai` 与 `kaku doctor` 也补齐了配置文件校验与自定义安装路径识别。

Special thanks to @naivetoby for their contribution to this release.

> https://github.com/tw93/Kaku
