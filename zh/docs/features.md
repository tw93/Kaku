# 功能特性

Kaku 比普通终端多做了哪些事，从右键菜单、链接识别到 AI 助手和 Shell 工具。

## 鼠标操作

在分屏内右键，可以复制选中的文字、粘贴、搜索、打开 AI 对话或命令面板、往任意方向拆分，或者关掉点中的分屏；关闭前按设置弹出确认，接管鼠标的 TUI 程序右键仍归该程序处理。右键标签则可以新建标签、打开标签导航或关闭标签，标签栏末尾的 + 按钮也能快速新建标签。

`Cmd + 点击`打开网址和文件路径，网址在终端边缘自动折行也能拿到完整地址，硬换行之后的无关输出不会被拼进链接。

## Kaku Assistant

Kaku Assistant 能在命令报错时提供修复建议，将自然语言转换为可执行命令，也能结合当前终端输出和项目文件展开对话。

**配置**

运行 `kaku ai` 打开 AI 设置，开启 Kaku Assistant 后填好下面几项：

| 字段 | 说明 |
| --- | --- |
| Auth Type | API key 或 Codex CLI 登录 |
| Simple Model | `#` 生成命令、修复命令和轻量对话 |
| Deep Model | `Cmd + L` / `k` 的主力对话和工具调用 |
| Base URL | OpenAI 兼容的 API 根地址，比如 `https://api.openai.com/v1` |
| API Key | Auth Type 选 API key 时，填服务商给的 key |

接自定义的 OpenAI 兼容服务时，Auth Type 保持 API key，填上它的 Base URL，模型名自己手动写。

用 API key 连接时还要选 **API Mode**，`chat_completions` 或 `responses`，Responses 模式下服务商支持的话还能开 **Native Web Search**。

用 Codex 鉴权时，Kaku 直接读现有的 Codex 连接设置，**Follow Codex** 跟着这个连接用同一个模型，也可以在 Kaku 里单独指定 Simple Model 和 Deep Model。

## AI Chat 面板

按 `Cmd + L` 可呼出 AI Chat 面板。回答以 Markdown 流式呈现，代码块支持语法高亮，并可附带终端上下文；经确认后还可调用项目文件、shell 命令、网页搜索及记忆工具。面板还会自动检测当前目录的 `Cargo.toml` 或 `package.json` 等特征文件，向模型提供项目类型背景。

Simple Model 和 Deep Model 不同时，按 `Shift + Tab` 在两者之间切换，两者相同时，`/model` 会列出当前服务商返回的全部模型，你配置的模型始终留在列表里。输入 `/suggest` 可以让 Kaku 猜你下一句想发什么。

输入框上方有 History、Context 和 Model，分别用来翻看保存的对话、附带终端上下文和切换模型。输入框为空时按 Tab 会在这些按钮和代码块操作之间移动焦点，按 Enter 执行当前选中的那个。回答过程中按 Esc 或 Stop 会停下并保留已经收到的内容，输入框里有草稿时按 Enter 会打断并直接发出。往上翻时阅读位置不会被新内容顶走，点 Latest 回到最新的回答。

代码块都有 Copy，生成完成的单行 shell 代码块还有 Insert，会把命令粘贴回原来的 shell 但不执行。输入 `@file` 或 `@git` 可以直接附带项目文件或当前 git 变更，对话也会按工作目录独立保存。工具权限请求会打开一个可以滚动的确认页，列出完整的目标和参数（修改文件时直接展示统一对比差异），Enter 允许，Esc 拒绝，输入框里已经写了下一条消息时 Enter 不会放行，要按 Ctrl + Y 才允许。

在 shell 里用 `k` 或 `kaku chat`，接着用的是同一份对话记录：

```bash
k "summarize the current project"
kaku chat
```

shell 里的版本比面板简单，只输出纯文本，支持 `/new`、`/resume`、`/clear`、`/status`、`/memory` 和 `/exit`。

**命令失败修复**

命令以非零状态退出时，Kaku Assistant 会将失败命令、退出码、工作目录、当前 git 分支以及这条命令自己的输出（自动遮蔽常见密钥和 token）发送给模型，并在终端行内给出修复建议。按 `Cmd + Shift + E` 应用建议：只读命令会直接运行，凡是会改文件、构建、安装或持续运行的命令都只填进命令行，等你确认后再回车。

只有在能给出具体且安全的修复命令时它才会提示：`Ctrl+C` 或信号退出、help 参数、单独输入命令看用法、本地脚本、正常返回 1 的查询对比命令（`grep`、`rg`、`diff`、`test`、`which`）、构建测试检查（`cargo test`、`pytest`、`npm test`、`tsc`）、常规 git 流程（`pull`、`merge`、`rebase`、`commit`）、交互式或远程会话（`ssh`、`vim`、`man`、`fzf`），以及前台不是 shell 的进程，都不会触发。

**自然语言生成命令**

在提示符后输入 `# <描述>` 并回车，Kaku 会在 shell 执行前拦截该指令，连同当前目录与 git 分支一并提交给模型，并将生成的命令回填至提示符，供你核对后执行。

```
# list all files modified in the last 7 days
# find and kill the process on port 3000
# compress the src folder excluding node_modules
```

`#` 生成和自动修复跟 `Cmd + L` 走同一个服务商和同一份凭据，所以 Codex 或 Copilot 登录在这里也能用，不只是 API key。

`#` 前缀在 zsh 和 fish 中均受支持。在请求返回前，输入的原始描述会保持显示；若模型无法生成安全的命令，将给出解释说明；危险指令仅回填至提示符供确认，绝不会自动执行。

**assistant.toml 字段**

配置文件在 `~/.config/kaku/assistant.toml`：

| 字段 | 说明 |
| --- | --- |
| `enabled` | `true` 开启，`false` 关闭 |
| `api_key` | AI 服务的 API key |
| `model` | Simple Model，用于 `#` 生成命令、修复命令和轻量对话 |
| `chat_model` | Deep Model，用于 `Cmd + L` / `k` 的主力对话和工具调用 |
| `chat_model_choices` | 可选，面板模型选择器里的对话模型清单，设置后代替服务商返回的列表 |
| `auto_fix_ignored_exit_codes` | 可选，这些退出码不触发自动修复建议，比如 `[2]` |
| `base_url` | OpenAI 兼容的 API 根地址 |
| `custom_headers` | 给企业代理加的额外 HTTP 头，比如 `["X-Customer-ID: your-id"]` |
| `web_search_provider` | 可选的搜索后端：`brave`、`pipellm` 或 `tavily` |
| `web_search_api_key` | 所选搜索后端的 API key |
| `web_fetch_script` | 可选，自定义把网址抓成 Markdown 的脚本 |
| `chat_tools_enabled` | 对话服务不支持工具调用时设为 `false` |
| `auth_type` | 鉴权模式：`api_key`、`codex` 或 `copilot`，设置面板里只有前两个，`copilot` 需要手动填 |
| `memory_curator_model` | 可选，后台整理记忆时用的便宜模型 |

旧配置里可能还留着 `fast_model`，Kaku 会把它当成 Simple Model，下次保存 Assistant 设置时并回 `model`。

## 窗口快照

关闭或隐藏窗口时，Kaku 会自动保存多标签、多分屏的窗口布局，用 **Shell > Restore Previous Window** 或 `Cmd + Option + Shift + T` 就能打开上次保存的布局，快照文件丢了或坏了也不会出错，只会提示没有可用的快照。

## AppleScript

Kaku 带了一份极简的 AppleScript 字典，所以能在 Script Editor 和其他自动化工具里看到它，接口刻意做得很小，除了 `quit` 都是只读的。

```applescript
tell application "Kaku"
  get name        -- "Kaku"
  get version     -- e.g. "0.35.0"
  get frontmost   -- true / false
  quit            -- optional `saving ask|yes|no`
end tell
```

想看完整字典，在 Script Editor 里选 File > Open Dictionary，再选 `/Applications/Kaku.app`。Kaku 没有 `do script` 动词，AppleScript 没法通过 Kaku 执行 shell 命令。

## Lazygit 集成

按 `Cmd + Shift + G` 在当前分屏打开 lazygit，Kaku 会从 PATH 或 Homebrew 的常见安装位置找到它。

git 仓库里有未提交的改动、而你还没在这个目录用过 lazygit 时，Kaku 会提示一次。

用 `brew install lazygit` 或 `kaku init` 安装 lazygit。

## Yazi 文件管理器

按 `Cmd + Shift + Y` 在当前分屏打开 yazi，shell 里的 `y` 包装同样能打开，退出时还会同步 shell 的工作目录。

**主题同步**：Kaku 会自动更新 `~/.config/yazi/theme.toml`，跟着当前主题用深色或浅色，yazi 这边不用自己配主题。

用 `brew install yazi` 或 `kaku init` 安装 yazi。

## 远程会话

分屏连到别的机器时，标签上显示 ssh 图标和主机名，不再是本地路径，远程标签一眼就能认出来，分屏标签里只有远程那一侧会显示主机名，哪边是本地也很清楚。`ssh`、`mosh`、`autossh`、`et` 会话都能识别。

在远程分屏中，AI 聊天会自动停用本地文件与 shell 工具。由于当前工作目录位于远端主机，在本地执行可能会误触同名本地路径。此时面板仅依据终端屏幕内容作答，并给出可在远端主机运行的命令建议；该场景下 `@cwd` 不可用，系统会明确提示，避免附带错误的本地上下文。

内置的 zsh、fish、bash 集成都会包装 `ssh`，远程主机没有 `kaku` terminfo 时回退到 `xterm-256color`，`mosh` 也一样，你自己定义了 `ssh` 函数的话，Kaku 不会动它。

## 远端文件

按 `Cmd + Shift + R` 用 `sshfs` 把当前 SSH 会话的远端文件系统挂到本地，并在 yazi 里打开。

Kaku 从当前分屏自动识别 SSH 目标，挂载在 `~/Library/Caches/dev.kaku/sshfs/<host>`。

先运行 `brew install --cask sshfs-mac` 安装 macOS 版 [SSHFS](https://formulae.brew.sh/cask/sshfs-mac)，按 [macFUSE 说明](https://github.com/macfuse/macfuse/wiki/Getting-Started)完成设置，并给远端主机配好密钥登录。

## 远程访问

运行 `kaku remote`，可以在另一台电脑或手机的浏览器里使用这台 Mac 的终端。开启前会先确认，之后给出一个配对链接，每个链接配对一个浏览器，配对后把页面加入书签即可随时回来。手机上标签收在侧边抽屉里，列着每个 Agent 的话题和状态，键盘只从快捷键栏的键盘按钮弹出，滑动终端时不会弹。

页面里有你的标签和分屏，支持复制粘贴，拖进页面的文件会上传到 Mac，Cmd+点击路径即可下载。输入和显示的内容在浏览器与 Kaku 之间加密。远程访问默认关闭。命令见 [CLI 参考](https://kaku.fun/zh/docs/cli#cli-kaku-remote)。

## Shell 套件

Kaku 自带一组 shell 插件，在 Kaku 会话里自动加载。

**Zsh 插件（内置）**

- **zsh-z**：更聪明的 `cd`，会记住你最常去的目录，也沿用已有的 `~/.z` 历史，`z <dir>` 跳转，`z -l <dir>` 列出匹配，`z -t` 看最近去过的目录，文件系统补全没有结果时，`cd` + Tab 也会从这份历史里补。
- **zsh-completions**：常用 CLI 工具的扩展补全。
- **fast-syntax-highlighting**：输入时实时着色、标出错误，颜色比 zsh-syntax-highlighting 更丰富，启动也更快。
- **zsh-autosuggestions**：像 fish 一样，边打字边根据历史给出建议。

**Fish 支持**

fish 用户运行 `kaku init` 会生成 `~/.config/kaku/fish/kaku.fish`，`kaku doctor` 会同时检查 zsh 和 fish 的集成。

**可选工具（通过 `kaku init` 安装）**

- **Starship**：快、可定制的提示符，带 git 和环境信息，只在 Kaku 里生效，其他终端还是原来的提示符，想在所有终端都用，就在 shell rc 里 Kaku 那一行之前设 `KAKU_PROMPT_EVERYWHERE=1`。
- **Delta**：给 git diff 和 grep 用的语法高亮分页器。
- **Lazygit**：终端里的 git 界面。
- **Yazi**：终端文件管理器。

**Smart Tab**

Smart Tab 接管 zsh 里的 Tab 键，让补全更顺手，有三种模式：

| 模式 | 行为 | 环境变量 |
| --- | --- | --- |
| Suggestion First（默认） | 有灰色自动建议时 Tab 先接受建议，没有就弹出补全列表 | 无 |
| Completion First | Tab 先弹出补全列表，用 `->` 接受自动建议 | `KAKU_TAB_ACCEPT_SUGGEST_FIRST=0` |
| Off | 完全关掉 Smart Tab，恢复 zsh 原生的 Tab 行为 | `KAKU_SMART_TAB_DISABLE=1` |

也可以在 `kaku config` 里改（Behavior 下的 **Smart Tab**），或者写进 `kaku.lua`：

```lua
config.smart_tab_mode = "suggestion_first"   -- 默认：Tab 先接受自动建议
config.smart_tab_mode = "completion_first"   -- Tab 先显示补全列表
config.smart_tab_mode = "off"                -- 关闭 Smart Tab
```

如果更习惯用环境变量，比如几个终端共用一份 zshrc，就在 source Kaku shell 集成之前加上其中一行：

```zsh
export KAKU_TAB_ACCEPT_SUGGEST_FIRST=0  # 改回 completion-first（suggestion-first 是默认）
# or
export KAKU_SMART_TAB_DISABLE=1         # disable Smart Tab
```

shell rc 里设的环境变量优先于 `kaku.lua`。Smart Tab 只在 Kaku 会话里生效（`TERM_PROGRAM=Kaku`，或者从 Kaku 里启动的 tmux）。

---

Source: https://kaku.fun/zh/docs/features
Site index for LLMs: https://kaku.fun/llms.txt
