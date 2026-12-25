# V0.34.0 Daylight

<div align="center">
  <img src="https://raw.githubusercontent.com/tw93/Kaku/main/assets/logo.png" alt="Kaku Logo" width="120" height="120" />
  <h1 style="margin: 12px 0 6px;">Kaku V0.34.0</h1>
  <p><em>A fast, out-of-the-box terminal built for AI coding.</em></p>
</div>

### Changelog
1. **Pure White Theme**: `Pure White` joins the built-in themes in `kaku config`, a plain white background with the light palette.
2. **Antigravity CLI in Tabs**: Tabs running `agy` show its icon and the title of the current conversation.
3. **Closing and Quitting**: Quitting asks before it ends programs in windows you had closed, and Restore Previous Window brings back the window that is still running.
4. **Kaku Assistant**: It asks before a command can write a file, run another program, read a credential or send your data, and two chats open at once each keep their own messages, and closing one mid-answer keeps the answer and your draft.
5. **`k` in the Terminal**: A command runs only after you type a whole answer and press Enter, and long or Chinese text wraps instead of being cut.
6. **Your Config Stays Yours**: Saving a setting in `kaku config` or `kaku ai` changes only that value and leaves your other lines and comments alone.
7. **Safer Updates**: Kaku verifies the app signature before it offers a downloaded update, and tells you before quitting if the install folder is not writable.
8. **Terminal and Shell Fixes**: The `#` spinner no longer covers what you type, New Kaku Tab Here opens only the folder you picked, `Cmd + Shift + A` opens AI settings in its own window, a git branch name can no longer run as a command in the prompt, and `Cmd + 9` goes to the last tab.

### 更新日志
1. **Pure White 主题**：`kaku config` 的内置主题里新增 `Pure White`，纯白背景配浅色色板。
2. **标签页支持 Antigravity CLI**：运行 `agy` 的标签页会显示它的图标和当前对话的标题。
3. **关闭与退出**：退出时如果已关闭的窗口里还有程序在运行会先问你，Restore Previous Window 会直接找回那个还在运行的窗口。
4. **Kaku Assistant**：命令要写文件、启动其他程序、读取凭据或往外发数据之前都会先问你，同时打开的两个对话各自保留自己的消息，回答到一半关掉对话，已有的内容和草稿也会留着。
5. **终端里的 `k`**：输入完整的回答并按回车后命令才会执行，长文本和中文会自动换行而不是被截断。
6. **配置只改你动过的地方**：在 `kaku config` 和 `kaku ai` 里保存设置只会改动对应的值，其他行和注释都原样保留。
7. **更新更稳妥**：下载好的更新会先验证应用签名再提示安装，安装目录没有写入权限时会在退出前告诉你。
8. **终端与 shell 修复**：`#` 的等待动画不再盖住正在输入的内容，New Kaku Tab Here 只会打开你选的文件夹，`Cmd + Shift + A` 会在单独的窗口里打开 AI 设置，提示符里的 git 分支名不会再被当成命令执行，`Cmd + 9` 会跳到最后一个标签页。

Special thanks to @qyangcv for their contribution to this release.

> https://github.com/tw93/Kaku
