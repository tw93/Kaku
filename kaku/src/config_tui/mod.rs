mod ui;

use crate::utils::open_path_in_editor;
use anyhow::Context;
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use std::convert::TryFrom;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

const KAKU_AUTO_COLOR_SCHEME_EXPR: &str = "(wezterm.gui and wezterm.gui.get_appearance() or 'Dark'):find('Dark') and 'Kaku Dark' or 'Kaku Light'";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NormalModeAction {
    ExitAndSave,
    ExitDiscard,
    OpenEditor,
    MoveUp,
    MoveDown,
    StartEdit,
    Noop,
}

pub fn run(
    config_path: PathBuf,
    config_file: Option<std::ffi::OsString>,
    config_override: Vec<(String, String)>,
    skip_config: bool,
) -> anyhow::Result<()> {
    // Load config and build app state *before* entering the alternate screen
    // so the user is not greeted by a flash of "Loading..." that the real
    // TUI overwrites <100 ms later. On cold cache they keep seeing their
    // shell until paint is ready, which feels smoother.
    if let Err(e) = config::common_init(config_file.as_ref(), &config_override, skip_config) {
        log::error!("config init failed: {:#}", e);
    }
    let mut app = App::new(config_path);
    app.load_config();

    enable_raw_mode().context("enable raw mode")?;
    let mut stdout = io::stdout();
    stdout
        .execute(EnterAlternateScreen)
        .context("enter alternate screen")?;
    let _ = stdout.execute(EnableBracketedPaste);
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).context("create terminal")?;

    let result = run_app(&mut terminal, &mut app);

    disable_raw_mode().context("disable raw mode")?;
    let _ = terminal.backend_mut().execute(DisableBracketedPaste);
    terminal
        .backend_mut()
        .execute(LeaveAlternateScreen)
        .context("leave alternate screen")?;

    result
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    loop {
        if let Err(e) = terminal.draw(|f| ui::ui(f, app)) {
            return Err(e.into());
        }

        let event = match event::read() {
            Ok(e) => e,
            Err(e) => return Err(e.into()),
        };

        if let Event::Paste(text) = event {
            if app.mode == Mode::Editing && !text.is_empty() {
                for ch in text.chars().filter(|c| *c != '\r' && *c != '\n') {
                    app.edit_insert(ch);
                }
            }
            continue;
        }

        let Event::Key(key) = event else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }

        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            app.finalize_active_input();
            save_with_feedback(terminal, app)?;
            return Ok(());
        }

        match app.mode {
            Mode::Normal => match normal_mode_action(key.code) {
                NormalModeAction::ExitAndSave => {
                    save_with_feedback(terminal, app)?;
                    return Ok(());
                }
                NormalModeAction::ExitDiscard => {
                    return Ok(());
                }
                NormalModeAction::OpenEditor => {
                    save_with_feedback(terminal, app)?;
                    let config_path = app.config_path();
                    if let Err(e) =
                        with_terminal_suspended(terminal, || open_config_in_editor(&config_path))
                    {
                        return Err(e);
                    }
                    return Ok(());
                }
                NormalModeAction::MoveUp => {
                    app.move_up();
                }
                NormalModeAction::MoveDown => {
                    app.move_down();
                }
                NormalModeAction::StartEdit => {
                    app.start_edit();
                }
                NormalModeAction::Noop => {}
            },
            Mode::Editing => match key.code {
                KeyCode::Esc => {
                    app.cancel_edit();
                }
                KeyCode::Enter => {
                    app.confirm_edit();
                }
                KeyCode::Backspace => {
                    app.edit_backspace();
                }
                KeyCode::Left => {
                    app.edit_cursor_left();
                }
                KeyCode::Right => {
                    app.edit_cursor_right();
                }
                // Ignore characters with Ctrl/Cmd modifiers to avoid inserting escape sequences
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::SUPER) =>
                {
                    app.edit_insert(c);
                }
                _ => {}
            },
            Mode::Selecting => match key.code {
                KeyCode::Esc => {
                    // ESC in selector = confirm the highlighted option and exit,
                    // matching the "ESC saves and exits" mental model of Normal mode.
                    app.confirm_select();
                    save_with_feedback(terminal, app)?;
                    return Ok(());
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.select_up();
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    app.select_down();
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    app.confirm_select();
                }
                _ => {}
            },
        }
    }
}

fn save_with_feedback(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    app: &mut App,
) -> anyhow::Result<()> {
    if !app.dirty {
        return Ok(());
    }

    terminal
        .draw(|f| crate::tui_splash::render_splash_with_spinner(f, "Saving...", '◐'))
        .ok();

    app.save_if_dirty()?;

    terminal
        .draw(|f| crate::tui_splash::render_splash_with_spinner(f, "Saved", '*'))
        .ok();
    std::thread::sleep(Duration::from_millis(200));

    Ok(())
}

fn normal_mode_action(key: KeyCode) -> NormalModeAction {
    match key {
        KeyCode::Esc => NormalModeAction::ExitAndSave,
        KeyCode::Char('q') | KeyCode::Char('Q') => NormalModeAction::ExitDiscard,
        KeyCode::Char('e') | KeyCode::Char('E') => NormalModeAction::OpenEditor,
        KeyCode::Up | KeyCode::Char('k') => NormalModeAction::MoveUp,
        KeyCode::Down | KeyCode::Char('j') => NormalModeAction::MoveDown,
        KeyCode::Enter | KeyCode::Char(' ') => NormalModeAction::StartEdit,
        _ => NormalModeAction::Noop,
    }
}

fn with_terminal_suspended<F>(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    func: F,
) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()>,
{
    disable_raw_mode().context("disable raw mode")?;
    let mut stdout = io::stdout();
    stdout
        .execute(LeaveAlternateScreen)
        .context("leave alternate screen")?;

    let action_result = func();

    let restore_result = (|| -> anyhow::Result<()> {
        enable_raw_mode().context("enable raw mode")?;
        let mut stdout = io::stdout();
        stdout
            .execute(EnterAlternateScreen)
            .context("enter alternate screen")?;
        terminal.clear().context("clear terminal")?;
        Ok(())
    })();

    action_result.and(restore_result)
}

/// Turn remote access on or off in the user's config, the way the settings
/// screen writes a value. Returns false, writing nothing, when `config.remote`
/// holds settings besides `enabled`, which a whole-line rewrite would lose.
#[cfg(feature = "remote")]
pub(crate) fn set_remote_enabled(enabled: bool) -> anyhow::Result<bool> {
    let path = ensure_editable_config_exists(Some(&config::effective_config_file_path()))?;
    let content = std::fs::read_to_string(&path)?;
    let Some(updated) = with_remote_enabled(&content, enabled) else {
        return Ok(false);
    };
    crate::utils::write_atomic(&path, updated.as_bytes())?;
    Ok(true)
}

/// `content` with remote access set to `enabled`, or None when its
/// `config.remote` holds other settings.
#[cfg(any(feature = "remote", test))]
fn with_remote_enabled(content: &str, enabled: bool) -> Option<String> {
    let lines: Vec<&str> = content.lines().collect();
    // The line writer replaces every matching assignment, including overrides
    // in conditional blocks. Check all of them before allowing any rewrite.
    for start in lines.iter().enumerate().filter_map(|(i, line)| {
        let after = line.trim().strip_prefix("config.remote")?;
        after
            .starts_with(|c: char| c.is_whitespace() || c == '=')
            .then_some(i)
    }) {
        // `config.remote =` with its table on the next lines: the line writer
        // would replace only this line and leave the table behind.
        let after = lines[start].split_once('=').map(|(_, v)| v).unwrap_or("");
        if after.split("--").next().unwrap_or("").trim().is_empty() {
            return None;
        }
        let mut block = String::new();
        let mut depth = 0;
        for line in &lines[start..] {
            block.push_str(line);
            block.push('\n');
            depth += App::count_brace_depth(line);
            if depth <= 0 {
                break;
            }
        }
        let rest = block
            .replacen("config.remote", "", 1)
            .replace("enabled", "")
            .replace("true", "")
            .replace("false", "");
        if rest
            .chars()
            .any(|c| !matches!(c, '=' | '{' | '}' | ',' | ';') && !c.is_whitespace())
        {
            return None;
        }
    }
    let value = format!("{{ enabled = {enabled} }}");
    Some(App::set_lua_config_line(content, "remote", &value, true))
}

pub(crate) fn ensure_editable_config_exists(config_path: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(path) = config_path {
        return config::ensure_config_exists_at_path(path);
    }

    config::ensure_user_config_exists()
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Normal,
    Editing,
    Selecting,
}

/// Config keys whose presence in the user's file makes the Theme row's
/// `color_scheme` cosmetic: `colors` is overlaid on the resolved scheme, and
/// `window_frame` opts out of the bundled config's frame theming.
const THEME_OVERRIDE_KEYS: [&str; 2] = ["colors", "window_frame"];

/// Escapes a value for a single-quoted Lua string literal.
fn escape_lua_string(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\'', "\\'")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
}

/// Fixed choice labels for a `ConfigField`. Choices that come from the user's
/// environment, such as color schemes, are built at runtime instead.
fn choices(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

/// Theme labels for the Appearance row: Kaku's fixed entries followed by every
/// user-provided scheme discovered on disk or in the user's Lua config.
fn theme_choices() -> Vec<String> {
    merge_theme_choices(config::user_color_schemes())
}

/// Appends discovered scheme names after the fixed labels, dropping duplicates
/// so a scheme that shares a label cannot appear twice.
fn merge_theme_choices(discovered: Vec<String>) -> Vec<String> {
    let mut labels = choices(&[
        "Auto",
        "Kaku Dark",
        "Pure Black",
        "Kaku Light",
        "Pure White",
    ]);
    for name in discovered {
        if !labels.iter().any(|existing| existing == &name) {
            labels.push(name);
        }
    }
    labels
}

#[derive(Clone)]
struct ConfigField {
    section: &'static str,
    key: &'static str,
    lua_key: &'static str,
    value: String,
    default: String,
    options: Vec<String>,
    /// If true, the field's config line exists but could not be fully parsed.
    /// save_config will leave the line untouched to avoid corrupting user config.
    skip_write: bool,
}

impl ConfigField {
    fn has_options(&self) -> bool {
        !self.options.is_empty()
    }
}

struct App {
    config_path: PathBuf,
    fields: Vec<ConfigField>,
    /// Field values as last read from the file, in `fields` order. Only fields
    /// that differ are written.
    loaded_values: Vec<String>,
    selected: usize,
    mode: Mode,
    edit_buffer: String,
    edit_cursor: usize,
    /// Original value before editing, used to revert on invalid input.
    edit_original: String,
    select_index: usize,
    dirty: bool,
    /// Preserve whether the current window_decorations state keeps resize edges.
    window_decorations_resize: bool,
    /// Config keys in the user's file that overlay the chosen `color_scheme`,
    /// so the Theme row can say why picking a scheme changes nothing (#545).
    theme_overridden_by: Vec<&'static str>,
}

impl App {
    fn new(config_path: PathBuf) -> Self {
        Self::with_theme_choices(config_path, theme_choices())
    }

    /// `themes` is injected so tests can exercise the Appearance row without
    /// depending on the user's real config directory.
    fn with_theme_choices(config_path: PathBuf, themes: Vec<String>) -> Self {
        let fields = vec![
            // Appearance
            ConfigField {
                section: "Appearance",
                key: "Theme",
                lua_key: "color_scheme",
                value: String::new(),
                default: "Auto".into(),
                options: themes,
                skip_write: false,
            },
            ConfigField {
                section: "Appearance",
                key: "Font",
                lua_key: "font",
                value: String::new(),
                default: "JetBrains Mono".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Appearance",
                key: "Font Size",
                lua_key: "font_size",
                value: String::new(),
                default: "17".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Appearance",
                key: "Line Height",
                lua_key: "line_height",
                value: String::new(),
                default: "1.28".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Integrations",
                key: "Global Hotkey",
                lua_key: "macos_global_hotkey",
                value: String::new(),
                default: "Ctrl+Alt+Cmd+K".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Tab Bar Position",
                lua_key: "tab_bar_at_bottom",
                value: String::new(),
                default: "Bottom".into(),
                options: choices(&["Bottom", "Top"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Compact Tab Titles",
                lua_key: "tab_title_show_basename_only",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Command Tab Titles",
                lua_key: "tab_title_show_foreground_process",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Tab Numbers",
                lua_key: "show_tab_index_in_tab_bar",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "New Tab Button",
                lua_key: "show_new_tab_button_in_tab_bar",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Agent Title",
                lua_key: "show_agent_title",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Scrollbar",
                lua_key: "enable_scroll_bar",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Traffic Lights",
                lua_key: "__wdeco_traffic_lights__",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Window Shadow",
                lua_key: "__wdeco_shadow__",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Background Opacity",
                lua_key: "window_background_opacity",
                value: String::new(),
                default: "1.0".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Window",
                key: "Background Blur",
                lua_key: "macos_window_background_blur",
                value: String::new(),
                default: "0".into(),
                options: Vec::new(),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Copy on Select",
                lua_key: "copy_on_select",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Confirm Tab Close",
                lua_key: "tab_close_confirmation",
                value: String::new(),
                default: "Smart".into(),
                options: choices(&["Never", "Smart", "Always"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Confirm Pane Close",
                lua_key: "pane_close_confirmation",
                value: String::new(),
                default: "Smart".into(),
                options: choices(&["Never", "Smart", "Always"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Bell Tab Dot",
                lua_key: "bell_tab_indicator",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Bell Dock Badge",
                lua_key: "bell_dock_badge",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Bell Dock Bounce",
                lua_key: "bell_dock_bounce",
                value: String::new(),
                default: "Off".into(),
                options: choices(&["Off", "Once", "Until Focused"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Remember Last Directory",
                lua_key: "remember_last_cwd",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Restore Previous Session",
                lua_key: "restore_previous_session",
                value: String::new(),
                default: "On".into(),
                options: choices(&["On", "Off"]),
                skip_write: false,
            },
            ConfigField {
                section: "Behavior",
                key: "Smart Tab",
                lua_key: "smart_tab_mode",
                value: String::new(),
                default: "Suggestion First".into(),
                options: choices(&["Completion First", "Suggestion First", "Off"]),
                skip_write: false,
            },
        ];

        Self {
            config_path,
            loaded_values: vec![String::new(); fields.len()],
            fields,
            selected: 0,
            mode: Mode::Normal,
            edit_buffer: String::new(),
            edit_cursor: 0,
            edit_original: String::new(),
            select_index: 0,
            dirty: false,
            window_decorations_resize: true,
            theme_overridden_by: Vec::new(),
        }
    }

    fn load_config(&mut self) {
        let config_path = self.config_path();
        if !config_path.exists() {
            return;
        }

        let content = match std::fs::read_to_string(&config_path) {
            Ok(c) => c,
            Err(_) => return,
        };

        for i in 0..self.fields.len() {
            let lua_key = self.fields[i].lua_key;
            match Self::extract_lua_value(&content, lua_key) {
                Some(val) => match Self::normalize_value(lua_key, &val) {
                    Some(normalized) => self.fields[i].value = normalized,
                    // Recognized key, but value format is unsupported.
                    // Mark skip_write so save never corrupts this line.
                    None => self.fields[i].skip_write = true,
                },
                None => {
                    // extract_lua_value returns None when the wezterm.* guard fires
                    // (line exists but value is an unsupported API call).
                    // Only set skip_write when a config line actually exists for this key.
                    if Self::has_config_line(&content, lua_key) {
                        self.fields[i].skip_write = true;
                    }
                }
            }
        }

        // A scheme can be selected without a matching `colors/*.toml` on disk,
        // for example a table the user's config builds inline. Keep it in the
        // list so the row still shows the active value instead of falling back
        // to the first label.
        if let Some(field) = self
            .fields
            .iter_mut()
            .find(|field| field.lua_key == "color_scheme")
        {
            let current = field.value.clone();
            if !current.is_empty() && !field.options.iter().any(|option| option == &current) {
                field.options.push(current);
            }
        }

        // `config.colors` is overlaid on top of the resolved scheme and
        // `config.window_frame` suppresses the bundled config's frame theming,
        // so either one keeps the window on its own colors no matter what
        // Theme is set to here.
        self.theme_overridden_by = THEME_OVERRIDE_KEYS
            .iter()
            .copied()
            .filter(|key| Self::has_config_line(&content, key))
            .collect();

        // Load window_decorations into the Traffic Lights / Shadow pseudo-fields.
        self.load_window_decorations(&content);
        self.loaded_values = self.fields.iter().map(|f| f.value.clone()).collect();
    }

    /// Returns true if a non-commented `config.<key>` assignment exists in content.
    fn has_config_line(content: &str, key: &str) -> bool {
        let pattern = format!("config.{}", key);
        content.lines().any(|line| {
            let trimmed = line.trim();
            if trimmed.starts_with("--") {
                return false;
            }
            if !trimmed.starts_with(&pattern) {
                return false;
            }
            let after = &trimmed[pattern.len()..];
            after.starts_with(|c: char| c.is_whitespace() || c == '=')
        })
    }

    /// Parse the raw `window_decorations` value from the Lua file and populate
    /// the two pseudo-fields (`__wdeco_traffic_lights__` and `__wdeco_shadow__`).
    fn load_window_decorations(&mut self, content: &str) {
        let raw = match Self::extract_lua_value(content, "window_decorations") {
            Some(val) => val,
            None => {
                // Line exists but value is unparseable (e.g. wezterm.* API call).
                if Self::has_config_line(content, "window_decorations") {
                    for f in self.fields.iter_mut() {
                        if f.lua_key == "__wdeco_traffic_lights__"
                            || f.lua_key == "__wdeco_shadow__"
                        {
                            f.skip_write = true;
                        }
                    }
                }
                return;
            }
        };

        let is_supported = Self::parse_window_decorations(&raw).is_some();
        // Always extract the recognizable bits so that toggling one field
        // does not silently flip the other when the value is unsupported.
        let (traffic_lights, shadow, resize) = Self::extract_window_decoration_state(&raw);
        self.window_decorations_resize = resize;

        for f in self.fields.iter_mut() {
            if f.lua_key == "__wdeco_traffic_lights__" {
                f.value = if traffic_lights { "On" } else { "Off" }.into();
                if !is_supported {
                    f.skip_write = true;
                }
            } else if f.lua_key == "__wdeco_shadow__" {
                f.value = if shadow { "On" } else { "Off" }.into();
                if !is_supported {
                    f.skip_write = true;
                }
            }
        }
    }

    /// Decompose a raw `window_decorations` string into
    /// (traffic_lights_on, shadow_on, resize_on).
    /// Returns `None` for unsupported flag combinations.
    fn parse_window_decorations(raw: &str) -> Option<(bool, bool, bool)> {
        let value = raw.trim().trim_matches('\'').trim_matches('"');
        let flags: Vec<&str> = value.split('|').map(|s| s.trim()).collect();

        let has_ib = flags.contains(&"INTEGRATED_BUTTONS");
        let has_resize = flags.contains(&"RESIZE");
        let has_shadow_off = flags.contains(&"MACOS_FORCE_DISABLE_SHADOW");

        if !has_ib && !has_resize {
            return None;
        }

        let expected_count = has_ib as usize + has_resize as usize + has_shadow_off as usize;
        if flags.len() != expected_count {
            return None;
        }

        Some((has_ib, !has_shadow_off, has_resize))
    }

    /// Best-effort extraction of the modeled bits from any `window_decorations`
    /// string, including unsupported combinations. Used so that toggling one field
    /// does not silently flip the other when the original value had extra flags.
    fn extract_window_decoration_state(raw: &str) -> (bool, bool, bool) {
        let value = raw.trim().trim_matches('\'').trim_matches('"');
        let flags: Vec<&str> = value.split('|').map(|s| s.trim()).collect();
        let has_ib = flags.contains(&"INTEGRATED_BUTTONS");
        let has_resize = flags.contains(&"RESIZE");
        let has_shadow_off = flags.contains(&"MACOS_FORCE_DISABLE_SHADOW");
        (has_ib, !has_shadow_off, has_resize)
    }

    /// Build the Lua-ready `window_decorations` value (with quotes) from the two
    /// boolean states.
    fn compose_window_decorations(
        traffic_lights: bool,
        shadow: bool,
        resize: bool,
    ) -> &'static str {
        match (traffic_lights, shadow, resize) {
            (true, true, true) => "'INTEGRATED_BUTTONS|RESIZE'",
            (true, true, false) => "'INTEGRATED_BUTTONS'",
            (true, false, true) => "'INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW'",
            (true, false, false) => "'INTEGRATED_BUTTONS|MACOS_FORCE_DISABLE_SHADOW'",
            (false, true, true) | (false, true, false) => "'RESIZE'",
            (false, false, true) | (false, false, false) => "'RESIZE|MACOS_FORCE_DISABLE_SHADOW'",
        }
    }

    fn config_path(&self) -> PathBuf {
        self.config_path.clone()
    }

    fn extract_lua_value(content: &str, key: &str) -> Option<String> {
        let pattern = format!("config.{}", key);
        // Saving edits the unindented assignment, so that is the one to show.
        let is_indented = |line: &&str| line.starts_with([' ', '\t']);
        let lines = content
            .lines()
            .filter(|line| !is_indented(line))
            .chain(content.lines().filter(is_indented));
        for line in lines {
            let trimmed = line.trim();
            // Skip comments
            if trimmed.starts_with("--") {
                continue;
            }
            if !trimmed.starts_with(&pattern) {
                continue;
            }
            // Ensure exact key match (not prefix like font vs font_size)
            let after_pattern = &trimmed[pattern.len()..];
            if !after_pattern.starts_with(|c: char| c.is_whitespace() || c == '=') {
                continue;
            }
            let eq_pos = trimmed.find('=')?;
            let value_part = trimmed[eq_pos + 1..].trim();

            // Handle different value types
            if let Some(arg) = value_part.strip_prefix("wezterm.font(") {
                // Extract font name from wezterm.font('Name') or wezterm.font("Name")
                return arg
                    .starts_with(['\'', '"'])
                    .then(|| Self::parse_lua_short_string(arg))
                    .flatten();
            }
            // Unknown wezterm API call (e.g. wezterm.font_with_fallback): skip to
            // avoid corrupting the value on write-back via to_lua_value.
            if value_part.starts_with("wezterm.") {
                return None;
            }
            if value_part.starts_with('{') {
                // Table value - return as-is up to end or comment
                return Some(Self::strip_trailing_comment(value_part));
            }
            if value_part.starts_with('\'') || value_part.starts_with('"') {
                return Self::parse_lua_short_string(value_part);
            }
            let value = Self::strip_trailing_comment(value_part);
            if key == "color_scheme" && Self::is_kaku_auto_color_scheme_expr(&value) {
                return Some("Auto".to_string());
            }
            // Number, boolean, or identifier
            if Self::is_scalar_literal(&value) {
                return Some(value);
            }
            return None;
        }
        None
    }

    /// Reads a quoted Lua string literal at the start of `s`, undoing the
    /// escapes `escape_lua_string` writes (`\\`, `\'`, `\"`, `\n`, `\r`) and
    /// `\t`. Any other escape, or a missing closing quote, returns None so the
    /// line is left untouched rather than rewritten with a guessed value.
    fn parse_lua_short_string(s: &str) -> Option<String> {
        let mut chars = s.chars();
        let quote = chars.next()?;
        let mut value = String::new();
        while let Some(c) = chars.next() {
            match c {
                '\\' => value.push(match chars.next()? {
                    '\\' => '\\',
                    '\'' => '\'',
                    '"' => '"',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    _ => return None,
                }),
                c if c == quote => return Some(value),
                c => value.push(c),
            }
        }
        None
    }

    fn is_kaku_auto_color_scheme_expr(raw: &str) -> bool {
        raw.trim() == KAKU_AUTO_COLOR_SCHEME_EXPR
    }

    fn strip_trailing_comment(s: &str) -> String {
        let (code, _) = Self::split_trailing_comment(s);
        code.trim().to_string()
    }

    /// Splits a line at its Lua comment (`--`), skipping string literals.
    fn split_trailing_comment(s: &str) -> (&str, &str) {
        let mut quote = None;
        let mut chars = s.char_indices();
        while let Some((at, c)) = chars.next() {
            match quote {
                Some(_) if c == '\\' => {
                    chars.next();
                }
                Some(open) if c == open => quote = None,
                Some(_) => {}
                None if c == '\'' || c == '"' => quote = Some(c),
                None if s[at..].starts_with("--") => return s.split_at(at),
                None => {}
            }
        }
        (s, "")
    }

    fn extract_table_quoted_value(raw: &str, key: &str) -> Option<String> {
        let needle = format!("{key} = ");
        let start = raw.find(&needle)? + needle.len();
        let rest = raw[start..].trim_start();
        let quote = rest.chars().next()?;
        if quote != '\'' && quote != '"' {
            return None;
        }
        let inner = &rest[1..];
        let end = inner.find(quote)?;
        Some(inner[..end].to_string())
    }

    fn normalize_hotkey_table(raw: &str) -> Option<String> {
        let key = Self::extract_table_quoted_value(raw, "key")?;
        let mods = Self::extract_table_quoted_value(raw, "mods").unwrap_or_default();
        let mut parts: Vec<String> = Vec::new();
        for token in mods.split('|') {
            match token.trim().to_ascii_uppercase().as_str() {
                "CTRL" | "CONTROL" => parts.push("Ctrl".to_string()),
                "ALT" | "OPT" | "OPTION" => parts.push("Alt".to_string()),
                "SUPER" | "CMD" | "COMMAND" => parts.push("Cmd".to_string()),
                "SHIFT" => parts.push("Shift".to_string()),
                _ => {}
            }
        }
        if key == " " {
            parts.push("Space".to_string());
        } else {
            parts.push(key.to_ascii_uppercase());
        }
        Some(parts.join("+"))
    }

    fn hotkey_to_lua(value: &str) -> Option<String> {
        let parts: Vec<&str> = value
            .split('+')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() {
            return None;
        }

        let key_token = parts.last()?;
        let key = if key_token.eq_ignore_ascii_case("space") {
            " ".to_string()
        } else {
            key_token.to_ascii_uppercase()
        };
        if config::DeferredKeyCode::try_from(key.as_str()).is_err() {
            return None;
        }
        let mut mods: Vec<&str> = Vec::new();
        for token in &parts[..parts.len() - 1] {
            match token.to_ascii_uppercase().as_str() {
                "CTRL" | "CONTROL" => mods.push("CTRL"),
                "ALT" | "OPT" | "OPTION" => mods.push("ALT"),
                "CMD" | "SUPER" | "COMMAND" => mods.push("SUPER"),
                "SHIFT" => mods.push("SHIFT"),
                _ => {}
            }
        }
        if mods.is_empty() {
            return None;
        }

        Some(format!(
            "{{ key = '{}', mods = '{}' }}",
            key,
            mods.join("|")
        ))
    }

    /// Converts a raw Lua value string into the TUI's internal display format.
    /// Returns None when the value exists but cannot be parsed into a supported
    /// format; the caller should set skip_write=true to protect the original line.
    fn normalize_value(lua_key: &str, raw: &str) -> Option<String> {
        match lua_key {
            "color_scheme" | "font" => {
                if raw.is_empty()
                    || raw.eq_ignore_ascii_case("nil")
                    || raw.eq_ignore_ascii_case("true")
                    || raw.eq_ignore_ascii_case("false")
                    || Self::is_number_literal(raw)
                {
                    None
                } else {
                    Some(raw.to_string())
                }
            }
            "font_size"
            | "line_height"
            | "window_background_opacity"
            | "macos_window_background_blur" => {
                if Self::is_number_literal(raw) {
                    Some(raw.to_string())
                } else {
                    None
                }
            }
            "copy_on_select"
            | "enable_scroll_bar"
            | "show_new_tab_button_in_tab_bar"
            | "show_agent_title"
            | "bell_tab_indicator"
            | "bell_dock_badge"
            | "remember_last_cwd"
            | "tab_title_show_basename_only"
            | "tab_title_show_foreground_process"
            | "show_tab_index_in_tab_bar"
            | "restore_previous_session" => {
                if raw == "true" {
                    Some("On".into())
                } else if raw == "false" {
                    Some("Off".into())
                } else {
                    None
                }
            }
            "tab_close_confirmation" | "pane_close_confirmation" => {
                let value = raw.trim().trim_matches('\'').trim_matches('"');
                match value {
                    "false" | "NeverPrompt" | "never_prompt" => Some("Never".into()),
                    "SmartPrompt" | "smart_prompt" => Some("Smart".into()),
                    "true" | "AlwaysPrompt" | "always_prompt" => Some("Always".into()),
                    _ => None,
                }
            }
            "tab_bar_at_bottom" => {
                if raw == "true" {
                    Some("Bottom".into())
                } else if raw == "false" {
                    Some("Top".into())
                } else {
                    None
                }
            }
            "bell_dock_bounce" => {
                let value = raw.trim().trim_matches('\'').trim_matches('"');
                match value {
                    "Disabled" => Some("Off".into()),
                    "Once" => Some("Once".into()),
                    "UntilFocused" => Some("Until Focused".into()),
                    _ => None,
                }
            }
            "smart_tab_mode" => {
                let value = raw.trim().trim_matches('\'').trim_matches('"');
                match value {
                    "completion_first" => Some("Completion First".into()),
                    "suggestion_first" => Some("Suggestion First".into()),
                    "off" => Some("Off".into()),
                    _ => None,
                }
            }
            "macos_global_hotkey" => {
                let value = raw.trim();
                if value.eq_ignore_ascii_case("nil") {
                    Some(String::new())
                } else if value.starts_with('{') {
                    Self::normalize_hotkey_table(value)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn is_number_literal(raw: &str) -> bool {
        let value = raw.trim();
        !value.is_empty() && (value.parse::<i64>().is_ok() || value.parse::<f64>().is_ok())
    }

    fn is_scalar_literal(raw: &str) -> bool {
        let value = raw.trim();
        value.eq_ignore_ascii_case("true")
            || value.eq_ignore_ascii_case("false")
            || value.eq_ignore_ascii_case("nil")
            || Self::is_number_literal(value)
    }

    fn display_value<'a>(&'a self, field: &'a ConfigField) -> &'a str {
        if field.value.is_empty() {
            &field.default
        } else {
            &field.value
        }
    }

    fn move_up(&mut self) {
        if self.selected > 0 {
            self.selected -= 1;
        }
    }

    fn move_down(&mut self) {
        if self.selected + 1 < self.item_count() {
            self.selected += 1;
        }
    }

    fn item_count(&self) -> usize {
        self.fields.len()
    }

    /// Save config if there are pending changes. Returns Err on save failure.
    /// Also signals kaku-gui immediately after a successful write so it reloads
    /// without waiting for the file-watcher grace period.
    fn save_if_dirty(&mut self) -> anyhow::Result<()> {
        if self.dirty {
            self.save_config()?;
            self.dirty = false;
            // Signal immediately while the pane's stdout is still being read by
            // kaku-gui. Sending after LeaveAlternateScreen is unreliable because
            // the terminal may have already closed the child's output stream.
            signal_config_changed();
        }
        Ok(())
    }

    fn finalize_active_input(&mut self) {
        match self.mode {
            Mode::Editing => self.confirm_edit(),
            Mode::Selecting => self.confirm_select(),
            Mode::Normal => {}
        }
    }

    fn start_edit(&mut self) {
        let field = &self.fields[self.selected];
        if field.has_options() {
            if field.options.len() == 2 {
                // Binary field: toggle directly without a popup.
                let current = self.display_value(field);
                let current_idx = field
                    .options
                    .iter()
                    .position(|option| option.as_str() == current)
                    .unwrap_or(0);
                let next_idx = (current_idx + 1) % 2;
                let next_value = field.options[next_idx].to_string();
                self.fields[self.selected].value = next_value;
                self.fields[self.selected].skip_write = false;
                self.dirty = true;
            } else {
                self.mode = Mode::Selecting;
                let current = self.display_value(field);
                self.select_index = field
                    .options
                    .iter()
                    .position(|option| option.as_str() == current)
                    .unwrap_or(0);
            }
        } else {
            self.mode = Mode::Editing;
            // Remember original value to revert on invalid input
            self.edit_original = field.value.clone();
            self.edit_buffer = if field.value.is_empty() {
                field.default.clone()
            } else {
                field.value.clone()
            };
            self.edit_cursor = self.edit_buffer.chars().count();
        }
    }

    fn cancel_edit(&mut self) {
        self.mode = Mode::Normal;
        self.edit_buffer.clear();
    }

    fn select_up(&mut self) {
        if self.select_index > 0 {
            self.select_index -= 1;
        }
    }

    fn select_down(&mut self) {
        let field = &self.fields[self.selected];
        if self.select_index < field.options.len() - 1 {
            self.select_index += 1;
        }
    }

    fn confirm_edit(&mut self) {
        let mut new_value = self.edit_buffer.clone();
        let field = &self.fields[self.selected];

        // An empty number would be written as `config.font_size = `.
        if Self::expects_numeric_input(field.lua_key) && !Self::is_number_literal(&new_value) {
            new_value = self.edit_original.clone();
        }

        // Validate hotkey input: if invalid, revert to original value
        // so UI display matches what will be saved to file.
        if field.lua_key == "macos_global_hotkey"
            && !new_value.is_empty()
            && Self::hotkey_to_lua(&new_value).is_none()
        {
            new_value = self.edit_original.clone();
        }

        // Enter on the shown value is not a change. It must not write the
        // default over a line the editor could not read.
        if new_value == self.edit_original
            || (self.edit_original.is_empty() && new_value == field.default)
        {
            self.mode = Mode::Normal;
            self.edit_buffer.clear();
            return;
        }

        self.fields[self.selected].value = new_value;
        // User explicitly set a value: allow it to be written even if the field
        // was previously marked unwritable due to an unrecognized format.
        self.fields[self.selected].skip_write = false;
        self.mode = Mode::Normal;
        self.edit_buffer.clear();
        self.dirty = true;
    }

    fn confirm_select(&mut self) {
        let selected_option = self.fields[self.selected].options[self.select_index].clone();
        let current_value = self.display_value(&self.fields[self.selected]).to_string();
        if current_value == selected_option {
            self.mode = Mode::Normal;
            return;
        }

        self.fields[self.selected].value = selected_option;
        // Same: explicit user choice overrides the skip_write protection.
        self.fields[self.selected].skip_write = false;
        self.mode = Mode::Normal;
        self.dirty = true;
    }

    fn edit_backspace(&mut self) {
        if self.edit_cursor > 0 {
            // Convert char index to byte index
            let byte_idx = self
                .edit_buffer
                .char_indices()
                .nth(self.edit_cursor - 1)
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.edit_buffer.remove(byte_idx);
            self.edit_cursor -= 1;
        }
    }

    fn edit_cursor_left(&mut self) {
        if self.edit_cursor > 0 {
            self.edit_cursor -= 1;
        }
    }

    fn edit_cursor_right(&mut self) {
        if self.edit_cursor < self.edit_buffer.chars().count() {
            self.edit_cursor += 1;
        }
    }

    fn edit_insert(&mut self, c: char) {
        // Convert char index to byte index for insertion
        let byte_idx = self
            .edit_buffer
            .char_indices()
            .nth(self.edit_cursor)
            .map(|(i, _)| i)
            .unwrap_or(self.edit_buffer.len());
        self.edit_buffer.insert(byte_idx, c);
        self.edit_cursor += 1;
    }

    fn save_config(&self) -> anyhow::Result<()> {
        // Ensure config file exists with proper structure first
        ensure_editable_config_exists(Some(&self.config_path))?;

        let config_path = self.config_path();
        let original = match std::fs::read_to_string(&config_path) {
            Ok(content) => content,
            Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err).with_context(|| format!("read {}", config_path.display())),
        };
        let mut content = original.clone();
        let changed: Vec<&ConfigField> = self
            .fields
            .iter()
            .zip(&self.loaded_values)
            .filter(|(field, loaded)| field.value != **loaded)
            .map(|(field, _)| field)
            .collect();

        for field in &changed {
            if field.lua_key.starts_with("__wdeco_") {
                continue;
            }

            // Never touch lines we couldn't fully parse - preserve user's original.
            if field.skip_write {
                continue;
            }
            // Write a changed field even when the value matches the default.
            // kaku.lua is a single-file config (not an overlay on bundled
            // defaults): removing a "default-valued" line deletes it from the
            // only source of truth, which silently breaks line_height,
            // window_decorations, opacity, and close-confirmation settings.
            //
            // Skip fields whose value is still the empty init sentinel AND
            // whose line does not already exist in the file: these were never
            // loaded (the file didn't have the line), and writing them would
            // produce invalid Lua (`config.xxx = `). Fields that DO exist in
            // the file already have a non-empty value from load_config().
            if field.value.is_empty() && !Self::has_config_line(&content, field.lua_key) {
                continue;
            }
            content = self.update_lua_config(&content, field);
        }

        // Compose window_decorations from the two pseudo-fields.
        let tl_field = self
            .fields
            .iter()
            .find(|f| f.lua_key == "__wdeco_traffic_lights__");
        let sh_field = self.fields.iter().find(|f| f.lua_key == "__wdeco_shadow__");
        if let (Some(tl), Some(sh)) = (tl_field, sh_field) {
            let toggled = changed.iter().any(|f| f.lua_key.starts_with("__wdeco_"));
            if toggled && (!tl.skip_write || !sh.skip_write) {
                let tl_on = self.display_value(tl) == "On";
                let sh_on = self.display_value(sh) == "On";
                let resize = if tl_on {
                    self.window_decorations_resize
                } else {
                    true
                };
                // Always write window_decorations explicitly. Removing the
                // line when all bits match the bundled default is unsafe:
                // kaku.lua is the single source of truth and the line may
                // not be re-synthesized on the next load.
                let lua_value = Self::compose_window_decorations(tl_on, sh_on, resize);
                content = self.set_lua_config(&content, "window_decorations", lua_value);
            }
        }

        if content != original {
            crate::utils::write_atomic(&config_path, content.as_bytes())?;
        }
        Ok(())
    }

    /// How many brackets `s` leaves open, so a value over several lines is
    /// replaced as a whole.
    fn count_brace_depth(s: &str) -> i32 {
        let (code, _) = Self::split_trailing_comment(s);
        let mut depth = 0i32;
        let mut quote = None;
        let mut chars = code.chars();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(_), '\\') => {
                    chars.next();
                }
                (Some(open), c) if c == open => quote = None,
                (Some(_), _) => {}
                (None, '\'' | '"') => quote = Some(c),
                (None, '{' | '(') => depth += 1,
                (None, '}' | ')') => depth -= 1,
                _ => {}
            }
        }
        depth
    }

    fn update_lua_config(&self, content: &str, field: &ConfigField) -> String {
        let lua_value = self.to_lua_value(field);
        let content = if field.lua_key == "color_scheme" {
            crate::kaku_theme::strip_managed_theme_blocks(content).0
        } else {
            content.to_string()
        };
        self.set_lua_config(&content, field.lua_key, &lua_value)
    }

    /// Insert or replace a `config.<lua_key> = <lua_value>` line in the config.
    /// Indented assignments sit in a conditional block and are the user's
    /// overrides, so they stay. With no other assignment, the first one, whose
    /// value the editor shows, is edited in place.
    fn set_lua_config(&self, content: &str, lua_key: &str, lua_value: &str) -> String {
        Self::set_lua_config_line(content, lua_key, lua_value, false)
    }

    /// `font_line` with only the family name replaced, keeping the options
    /// after it, or None when it is not a plain `wezterm.font('Name'` call.
    fn replace_font_name(font_line: &str, lua_value: &str) -> Option<String> {
        const CALL: &str = "wezterm.font(";
        let name_at = font_line.find(CALL)? + CALL.len();
        if !font_line[..name_at - CALL.len()].trim_end().ends_with('=') {
            return None;
        }
        let quote = font_line[name_at..].chars().next()?;
        if quote != '\'' && quote != '"' {
            return None;
        }
        let mut chars = font_line[name_at..].char_indices().skip(1);
        while let Some((at, c)) = chars.next() {
            if c == '\\' {
                chars.next();
            } else if c == quote {
                let name = lua_value.strip_prefix(CALL)?.strip_suffix(')')?;
                let rest = &font_line[name_at + at + 1..];
                return Some(format!("{}{name}{rest}", &font_line[..name_at]));
            }
        }
        None
    }

    /// The next line after `at` that is not blank or a comment, `--[[ ]]`
    /// blocks included.
    fn next_code_line(lines: &[&str], at: usize) -> Option<usize> {
        let (_, comment) = Self::split_trailing_comment(lines[at]);
        let mut close = Self::block_comment_end(comment);
        for (index, line) in lines.iter().enumerate().skip(at + 1) {
            if let Some(end) = &close {
                if line.contains(end.as_str()) {
                    close = None;
                }
                continue;
            }
            let (code, comment) = Self::split_trailing_comment(line);
            if !code.trim().is_empty() {
                return Some(index);
            }
            close = Self::block_comment_end(comment);
        }
        None
    }

    /// What closes the block comment that `comment` opens and does not close.
    fn block_comment_end(comment: &str) -> Option<String> {
        let rest = comment.trim_start().strip_prefix("--[")?;
        let level = rest.len() - rest.trim_start_matches('=').len();
        let body = rest[level..].strip_prefix('[')?;
        let end = format!("]{}]", "=".repeat(level));
        (!body.contains(&end)).then_some(end)
    }

    /// Whether the value from `first` to `last` is a plain literal, which a
    /// `(` on the next line cannot call.
    fn is_literal(first: &str, last: &str) -> bool {
        let last = Self::split_trailing_comment(last).0.trim();
        match first.chars().next() {
            Some('{') => last.ends_with('}'),
            Some(quote @ ('\'' | '"')) => {
                first == last && first.ends_with(quote) && first.matches(quote).count() == 2
            }
            _ => {
                first == last && (matches!(first, "true" | "false") || first.parse::<f64>().is_ok())
            }
        }
    }

    /// Whether a Lua value goes on from `line` to `next` without a bracket:
    /// nothing after the `=`, an operator on either side of the break, or a
    /// call or index on the next line.
    fn value_continues(line: &str, next: &str) -> bool {
        const OPERATORS: [&str; 12] = [
            "..", "+", "-", "*", "/", "%", "^", "==", "~=", "<", ">", ",",
        ];
        let line = Self::strip_trailing_comment(line);
        let next = Self::strip_trailing_comment(next);
        if next.is_empty() {
            return false;
        }
        let word = |text: Option<&str>| matches!(text, Some("and" | "or" | "not"));
        line.is_empty()
            || word(line.split_whitespace().last())
            || word(next.split_whitespace().next())
            || (next.starts_with(['.', '{', '(', '[', ':', '\'', '"']) && !next.starts_with("::"))
            || OPERATORS
                .iter()
                .any(|op| line.ends_with(op) || next.starts_with(op))
    }

    fn set_lua_config_line(
        content: &str,
        lua_key: &str,
        lua_value: &str,
        every_assignment: bool,
    ) -> String {
        let config_line = format!("config.{} = {}", lua_key, lua_value);
        let pattern = format!("config.{}", lua_key);

        let lines: Vec<&str> = content.lines().collect();
        let is_indented = |line: &str| line.starts_with([' ', '\t']);
        let only_indented = !lines
            .iter()
            .any(|line| !is_indented(line) && Self::has_config_line(line, lua_key));
        let mut result: Vec<String> = Vec::new();
        let mut found = false;
        let mut i = 0;

        while i < lines.len() {
            let line = lines[i];
            let trimmed = line.trim();

            // Keep comment lines
            if trimmed.starts_with("--") {
                result.push(line.to_string());
                i += 1;
                continue;
            }

            // Check if this line starts our target config
            let indent = &line[..line.len() - line.trim_start().len()];
            if trimmed.starts_with(&pattern)
                && (every_assignment || !is_indented(line) || (only_indented && !found))
            {
                let after_pattern = &trimmed[pattern.len()..];
                if after_pattern.starts_with(|c: char| c.is_whitespace() || c == '=') {
                    // Found the config line to replace
                    found = true;
                    if lua_key == "font" {
                        if let Some(updated) = Self::replace_font_name(line, lua_value) {
                            result.push(updated);
                            i += 1;
                            continue;
                        }
                    }

                    // Skip the lines the old value continues on
                    if let Some(eq_pos) = trimmed.find('=') {
                        let mut value = &trimmed[eq_pos + 1..];
                        let mut brace_depth = Self::count_brace_depth(value);

                        let first = Self::split_trailing_comment(value).0.trim();
                        while let Some(next) = Self::next_code_line(&lines, i) {
                            let is_new_statement = lines[next].trim().starts_with('(')
                                && Self::is_literal(first, value);
                            if brace_depth <= 0
                                && (is_new_statement || !Self::value_continues(value, lines[next]))
                            {
                                break;
                            }
                            i = next;
                            value = lines[i];
                            brace_depth += Self::count_brace_depth(value);
                        }
                    }
                    let (_, comment) = Self::split_trailing_comment(lines[i]);
                    let gap = if comment.is_empty() { "" } else { " " };
                    result.push(format!("{indent}{config_line}{gap}{comment}"));
                    i += 1;
                    continue;
                }
            }

            result.push(line.to_string());
            i += 1;
        }

        if !found {
            // Find "return config" and insert before it
            if let Some(pos) = result.iter().position(|l| l.trim() == "return config") {
                result.insert(pos, config_line);
            } else {
                result.push(config_line);
            }
        }

        // POSIX: text files end with a newline. join() strips the trailing one
        // that lines() removed, so we restore it here.
        if result.is_empty() {
            String::new()
        } else {
            let line_end = if content.contains("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            result.join(line_end) + line_end
        }
    }

    fn to_lua_value(&self, field: &ConfigField) -> String {
        match field.lua_key {
            "color_scheme" => {
                if field.value == "Auto" {
                    KAKU_AUTO_COLOR_SCHEME_EXPR.into()
                } else {
                    // Scheme names come from the user, so quote them like Lua
                    // string literals instead of interpolating raw text.
                    format!("'{}'", escape_lua_string(&field.value))
                }
            }
            "font" => format!("wezterm.font('{}')", escape_lua_string(&field.value)),
            "font_size"
            | "line_height"
            | "window_background_opacity"
            | "macos_window_background_blur" => field.value.clone(),
            "copy_on_select"
            | "enable_scroll_bar"
            | "show_new_tab_button_in_tab_bar"
            | "show_agent_title"
            | "bell_tab_indicator"
            | "bell_dock_badge"
            | "remember_last_cwd"
            | "tab_title_show_basename_only"
            | "tab_title_show_foreground_process"
            | "show_tab_index_in_tab_bar"
            | "restore_previous_session" => {
                if field.value == "On" {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            "tab_close_confirmation" | "pane_close_confirmation" => {
                let effective = if field.value.is_empty() {
                    &field.default
                } else {
                    &field.value
                };
                match effective.as_str() {
                    "Never" => "false".into(),
                    "Always" => "true".into(),
                    _ => "'SmartPrompt'".into(),
                }
            }
            "tab_bar_at_bottom" => {
                let effective = if field.value.is_empty() {
                    &field.default
                } else {
                    &field.value
                };
                if effective == "Bottom" {
                    "true".into()
                } else {
                    "false".into()
                }
            }
            "bell_dock_bounce" => {
                let effective = if field.value.is_empty() {
                    &field.default
                } else {
                    &field.value
                };
                match effective.as_str() {
                    "Once" => "'Once'".into(),
                    "Until Focused" => "'UntilFocused'".into(),
                    _ => "'Disabled'".into(),
                }
            }
            "smart_tab_mode" => {
                let effective = if field.value.is_empty() {
                    &field.default
                } else {
                    &field.value
                };
                match effective.as_str() {
                    "Completion First" => "'completion_first'".into(),
                    "Off" => "'off'".into(),
                    _ => "'suggestion_first'".into(),
                }
            }
            "macos_global_hotkey" => {
                if field.value.is_empty() {
                    "nil".into()
                } else {
                    // confirm_edit() already validated; nil is a defensive fallback.
                    Self::hotkey_to_lua(&field.value).unwrap_or_else(|| "nil".into())
                }
            }
            _ => format!("'{}'", field.value),
        }
    }

    fn expects_numeric_input(lua_key: &str) -> bool {
        matches!(
            lua_key,
            "font_size"
                | "line_height"
                | "window_background_opacity"
                | "macos_window_background_blur"
        )
    }

    fn selecting_view(&self) -> Option<(&ConfigField, usize)> {
        if self.mode == Mode::Selecting {
            Some((&self.fields[self.selected], self.select_index))
        } else {
            None
        }
    }

    fn editing_view(&self) -> Option<(&ConfigField, &str, usize)> {
        if self.mode == Mode::Editing {
            Some((
                &self.fields[self.selected],
                &self.edit_buffer,
                self.edit_cursor,
            ))
        } else {
            None
        }
    }
}

fn open_config_in_editor(config_path: &Path) -> anyhow::Result<()> {
    open_path_in_editor(&config_path)
}

/// Send an OSC 1337 SetUserVar to signal kaku-gui that config has changed.
/// This triggers an immediate config reload instead of waiting for the file watcher.
fn signal_config_changed() {
    use std::io::Write;
    // OSC 1337 ; SetUserVar=name=base64(value) ST
    // name: KAKU_CONFIG_CHANGED, value: "1" -> base64 "MQ=="
    let seq = if std::env::var("TMUX").is_ok() {
        // tmux passthrough: wrap OSC in DCS tmux; ... ST
        b"\x1bPtmux;\x1b\x1b]1337;SetUserVar=KAKU_CONFIG_CHANGED=MQ==\x07\x1b\\" as &[u8]
    } else {
        b"\x1b]1337;SetUserVar=KAKU_CONFIG_CHANGED=MQ==\x07" as &[u8]
    };
    let _ = std::io::stdout().write_all(seq);
    let _ = std::io::stdout().flush();
}

#[cfg(test)]
mod tests {
    use super::{
        choices, ensure_editable_config_exists, normal_mode_action, with_remote_enabled, App,
        ConfigField, Mode, NormalModeAction, KAKU_AUTO_COLOR_SCHEME_EXPR,
    };
    use crossterm::event::KeyCode;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn test_app_at(config_path: PathBuf) -> App {
        // Inject the fixed labels so tests never read the developer's real
        // config directory; theme discovery has its own fixtures.
        App::with_theme_choices(config_path, choices(&["Auto", "Kaku Dark", "Kaku Light"]))
    }

    fn test_app() -> App {
        test_app_at(PathBuf::from("/tmp/kaku-config-tui-test.lua"))
    }

    fn theme_field(app: &App) -> &ConfigField {
        app.fields
            .iter()
            .find(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist")
    }

    #[test]
    fn tab_bar_at_bottom_uses_default_when_value_is_empty() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "tab_bar_at_bottom")
            .expect("tab_bar_at_bottom field to exist");

        assert_eq!(app.to_lua_value(field), "true");
    }

    #[test]
    fn tab_bar_at_bottom_respects_explicit_top_selection() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "tab_bar_at_bottom")
            .expect("tab_bar_at_bottom field to exist");
        app.fields[idx].value = "Top".to_string();

        assert_eq!(app.to_lua_value(&app.fields[idx]), "false");
    }

    #[test]
    fn smart_tab_mode_round_trips_display_and_lua_values() {
        assert_eq!(
            App::normalize_value("smart_tab_mode", "'completion_first'"),
            Some("Completion First".into())
        );
        assert_eq!(
            App::normalize_value("smart_tab_mode", "\"suggestion_first\""),
            Some("Suggestion First".into())
        );
        assert_eq!(
            App::normalize_value("smart_tab_mode", "'off'"),
            Some("Off".into())
        );
        assert_eq!(App::normalize_value("smart_tab_mode", "'unknown'"), None);
    }

    #[test]
    fn smart_tab_mode_serializes_selected_option() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "smart_tab_mode")
            .expect("smart_tab_mode field to exist");

        assert_eq!(app.to_lua_value(&app.fields[idx]), "'suggestion_first'");

        app.fields[idx].value = "Completion First".to_string();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "'completion_first'");

        app.fields[idx].value = "Suggestion First".to_string();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "'suggestion_first'");

        app.fields[idx].value = "Off".to_string();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "'off'");
    }

    #[test]
    fn color_scheme_defaults_to_auto() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");

        assert_eq!(field.default, "Auto");
    }

    #[test]
    fn color_scheme_auto_serializes_to_dynamic_expression() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.fields[idx].value = "Auto".to_string();

        assert_eq!(
            app.to_lua_value(&app.fields[idx]),
            KAKU_AUTO_COLOR_SCHEME_EXPR
        );
    }

    #[test]
    fn discovered_schemes_append_after_the_fixed_theme_labels() {
        let labels = super::merge_theme_choices(vec![
            "Example Dark".to_string(),
            "Kaku Dark".to_string(),
            "Example Dark".to_string(),
        ]);

        assert_eq!(
            labels,
            choices(&[
                "Auto",
                "Kaku Dark",
                "Pure Black",
                "Kaku Light",
                "Pure White",
                "Example Dark"
            ])
        );
    }

    #[test]
    fn selecting_a_user_scheme_writes_its_name() {
        let mut app = App::with_theme_choices(
            PathBuf::from("/tmp/kaku-config-tui-test.lua"),
            choices(&[
                "Auto",
                "Kaku Dark",
                "Pure Black",
                "Kaku Light",
                "Pure White",
                "Example Dark",
            ]),
        );
        app.selected = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.mode = Mode::Selecting;
        app.select_index = 5;
        app.confirm_select();

        assert_eq!(theme_field(&app).value, "Example Dark");
        assert_eq!(app.to_lua_value(theme_field(&app)), "'Example Dark'");
    }

    #[test]
    fn user_scheme_names_are_escaped_in_lua() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.fields[idx].value = "O'Brien Dark".to_string();

        assert_eq!(app.to_lua_value(&app.fields[idx]), "'O\\'Brien Dark'");
    }

    /// A name with a quote or backslash is escaped on write, so the reader
    /// must undo Lua's escapes or the next load truncates it at the `\'`.
    #[test]
    fn user_scheme_names_with_quotes_survive_a_save_and_reload() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        for name in [
            "O'Brien Dark",
            r"Back\slash",
            r"Trailing\",
            "Say \"hi\"",
            "中文 主题",
        ] {
            std::fs::write(&config_path, "config.color_scheme = 'Kaku Dark'\n")
                .expect("write config");
            let mut app = App::with_theme_choices(
                config_path.clone(),
                choices(&[
                    "Auto",
                    "Kaku Dark",
                    "Pure Black",
                    "Kaku Light",
                    "Pure White",
                    name,
                ]),
            );
            app.load_config();
            let idx = app
                .fields
                .iter()
                .position(|f| f.lua_key == "color_scheme")
                .expect("color_scheme field to exist");
            app.fields[idx].value = name.to_string();
            app.save_config().expect("save_config");

            let mut reloaded = test_app_at(config_path.clone());
            reloaded.load_config();
            assert_eq!(theme_field(&reloaded).value, name, "round trip of {name:?}");
            assert!(!theme_field(&reloaded).skip_write);
        }
        assert_eq!(
            App::extract_lua_value(r#"config.color_scheme = "A \"B\" \\ C""#, "color_scheme"),
            Some(r#"A "B" \ C"#.to_string())
        );
        assert_eq!(
            App::extract_lua_value(r"config.color_scheme = 'A\x41'", "color_scheme"),
            None,
            "an escape the reader does not decode is left alone"
        );
    }

    /// A scheme the user config selects without a matching `colors/*.toml`, for
    /// example one built inline, must stay selectable instead of silently
    /// reverting to the first label.
    #[test]
    fn load_config_keeps_a_selected_scheme_that_was_not_discovered() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(&config_path, "config.color_scheme = 'Local Only'\n").expect("write config");

        let mut app = test_app_at(config_path);
        app.load_config();

        assert_eq!(theme_field(&app).value, "Local Only");
        assert_eq!(
            theme_field(&app).options.last().map(String::as_str),
            Some("Local Only")
        );
    }

    #[test]
    fn color_scheme_update_strips_legacy_managed_theme_block() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.fields[idx].value = "Kaku Light".to_string();

        let content = "\
local wezterm = require 'wezterm'
local config = {}

-- ===== Kaku Theme =====
config.colors = {
  foreground = '#d4d4d4',
  background = '#1e1e1e',
}
config.window_frame = {
  active_titlebar_bg = '#1e1e1e',
}
config.color_scheme = 'Kaku Dark'
return config
";

        let updated = app.update_lua_config(content, &app.fields[idx]);

        assert!(!updated.contains("-- ===== Kaku Theme ====="));
        assert!(!updated.contains("config.colors"));
        assert!(!updated.contains("config.window_frame"));
        assert!(updated.contains("config.color_scheme = 'Kaku Light'"));
        assert!(updated.contains("return config"));
    }

    #[test]
    fn color_scheme_update_preserves_user_color_overrides_without_managed_marker() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.fields[idx].value = "Kaku Light".to_string();

        let content = "\
local config = {}
config.colors = {
  background = '#111111',
}
config.color_scheme = 'Kaku Dark'
return config
";

        let updated = app.update_lua_config(content, &app.fields[idx]);

        assert!(updated.contains("config.colors"));
        assert!(updated.contains("background = '#111111'"));
        assert!(updated.contains("config.color_scheme = 'Kaku Light'"));
    }

    /// #545: a user file carrying its own palette makes the Theme row cosmetic,
    /// and saying nothing about that is what left the reporter changing the
    /// setting over and over with no effect.
    #[test]
    fn load_config_flags_a_theme_overridden_by_user_colors() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "config.color_scheme = 'Kaku Light'\nconfig.colors = { background = '#15141b' }\n",
        )
        .expect("write config");

        let mut app = test_app_at(config_path);
        app.load_config();

        assert_eq!(app.theme_overridden_by, vec!["colors"]);
    }

    #[test]
    fn load_config_leaves_theme_unflagged_without_palette_overrides() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(&config_path, "config.color_scheme = 'Kaku Light'\n").expect("write config");

        let mut app = test_app_at(config_path);
        app.load_config();

        assert!(app.theme_overridden_by.is_empty());
    }

    #[test]
    fn load_config_round_trips_serialized_auto_theme_expression() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            format!("config.color_scheme = {KAKU_AUTO_COLOR_SCHEME_EXPR}\n"),
        )
        .expect("write config");

        let mut app = test_app_at(config_path);
        app.load_config();

        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");

        assert_eq!(field.value, "Auto");
        assert!(!field.skip_write);
    }

    #[test]
    fn new_tab_button_field_matches_bundled_default() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "show_new_tab_button_in_tab_bar")
            .expect("show_new_tab_button_in_tab_bar field to exist");
        let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../assets/macos/Kaku.app/Contents/Resources/kaku.lua");
        let content = std::fs::read_to_string(bundled).expect("read bundled kaku.lua");

        assert_eq!(field.default, "On");
        assert!(content.contains("config.show_new_tab_button_in_tab_bar = true\n"));
    }

    #[test]
    fn scrollbar_field_defaults_to_off() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "enable_scroll_bar")
            .expect("enable_scroll_bar field to exist");

        assert_eq!(field.default, "Off");
        assert_eq!(app.to_lua_value(field), "false");
    }

    #[test]
    fn agent_title_field_defaults_on_and_writes_a_bool() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "show_agent_title")
            .expect("show_agent_title field to exist");

        assert_eq!(app.fields[idx].default, "On");
        assert_eq!(
            App::normalize_value("show_agent_title", "false"),
            Some("Off".into())
        );
        app.fields[idx].value = "Off".into();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "false");
    }

    #[test]
    fn normalize_scrollbar_bool_values() {
        assert_eq!(
            App::normalize_value("enable_scroll_bar", "true"),
            Some("On".into())
        );
        assert_eq!(
            App::normalize_value("enable_scroll_bar", "false"),
            Some("Off".into())
        );
    }

    #[test]
    fn basename_only_tab_titles_default_to_off() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "tab_title_show_basename_only")
            .expect("tab_title_show_basename_only field to exist");

        assert_eq!(field.default, "Off");
        assert_eq!(app.to_lua_value(field), "false");
    }

    #[test]
    fn foreground_process_tab_titles_default_to_off() {
        let app = test_app();
        let field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "tab_title_show_foreground_process")
            .expect("tab_title_show_foreground_process field to exist");

        assert_eq!(field.default, "Off");
        assert_eq!(app.to_lua_value(field), "false");
    }

    #[test]
    fn tab_numbers_default_to_off_and_round_trip() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "show_tab_index_in_tab_bar")
            .expect("show_tab_index_in_tab_bar field to exist");

        assert_eq!(app.fields[idx].default, "Off");
        assert_eq!(app.to_lua_value(&app.fields[idx]), "false");
        app.fields[idx].value = "On".into();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "true");

        // A config that already turned it on by hand opens with the toggle On.
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(&config_path, "config.show_tab_index_in_tab_bar = true\n")
            .expect("write config");
        let mut app = test_app_at(config_path);
        app.load_config();
        assert_eq!(app.fields[idx].value, "On");
    }

    #[test]
    fn normalize_basename_only_tab_titles_bool_values() {
        assert_eq!(
            App::normalize_value("tab_title_show_basename_only", "true"),
            Some("On".into())
        );
        assert_eq!(
            App::normalize_value("tab_title_show_basename_only", "false"),
            Some("Off".into())
        );
        assert_eq!(
            App::normalize_value("tab_title_show_foreground_process", "true"),
            Some("On".into())
        );
        assert_eq!(
            App::normalize_value("tab_title_show_foreground_process", "false"),
            Some("Off".into())
        );
    }

    #[test]
    fn bell_dock_bounce_round_trips_between_lua_and_settings() {
        assert_eq!(
            App::normalize_value("bell_dock_bounce", "'Disabled'"),
            Some("Off".into())
        );
        assert_eq!(
            App::normalize_value("bell_dock_bounce", "\"Once\""),
            Some("Once".into())
        );
        assert_eq!(
            App::normalize_value("bell_dock_bounce", "'UntilFocused'"),
            Some("Until Focused".into())
        );
        assert_eq!(App::normalize_value("bell_dock_bounce", "true"), None);

        let mut app = test_app();
        let index = app
            .fields
            .iter()
            .position(|f| f.lua_key == "bell_dock_bounce")
            .expect("bell_dock_bounce field to exist");
        assert_eq!(app.to_lua_value(&app.fields[index]), "'Disabled'");
        for (shown, lua) in [("Once", "'Once'"), ("Until Focused", "'UntilFocused'")] {
            app.fields[index].value = shown.into();
            assert_eq!(app.to_lua_value(&app.fields[index]), lua);
        }
    }

    #[test]
    fn close_confirmation_fields_default_to_smart() {
        let app = test_app();
        let tab_field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "tab_close_confirmation")
            .expect("tab_close_confirmation field to exist");
        let pane_field = app
            .fields
            .iter()
            .find(|f| f.lua_key == "pane_close_confirmation")
            .expect("pane_close_confirmation field to exist");

        assert_eq!(tab_field.default, "Smart");
        assert_eq!(pane_field.default, "Smart");
        assert_eq!(tab_field.options, choices(&["Never", "Smart", "Always"]));
        assert_eq!(pane_field.options, choices(&["Never", "Smart", "Always"]));
        assert_eq!(app.to_lua_value(tab_field), "'SmartPrompt'");
        assert_eq!(app.to_lua_value(pane_field), "'SmartPrompt'");
    }

    #[test]
    fn close_confirmation_round_trips_bool_and_string_values() {
        assert_eq!(
            App::normalize_value("tab_close_confirmation", "true"),
            Some("Always".into())
        );
        assert_eq!(
            App::normalize_value("tab_close_confirmation", "false"),
            Some("Never".into())
        );
        assert_eq!(
            App::normalize_value("tab_close_confirmation", "'SmartPrompt'"),
            Some("Smart".into())
        );
        assert_eq!(
            App::normalize_value("pane_close_confirmation", "\"NeverPrompt\""),
            Some("Never".into())
        );
        assert_eq!(
            App::normalize_value("pane_close_confirmation", "'AlwaysPrompt'"),
            Some("Always".into())
        );
        assert_eq!(
            App::normalize_value("pane_close_confirmation", "'invalid'"),
            None
        );
    }

    #[test]
    fn close_confirmation_serializes_selected_modes() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "tab_close_confirmation")
            .expect("tab_close_confirmation field to exist");

        assert_eq!(app.to_lua_value(&app.fields[idx]), "'SmartPrompt'");

        app.fields[idx].value = "Never".to_string();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "false");

        app.fields[idx].value = "Always".to_string();
        assert_eq!(app.to_lua_value(&app.fields[idx]), "true");
    }

    #[test]
    fn font_names_with_quotes_round_trip_as_valid_lua() {
        let mut app = test_app();
        let idx = app.fields.iter().position(|f| f.lua_key == "font").unwrap();
        app.fields[idx].value = "Bob's \\ Mono".to_string();
        let written = app.to_lua_value(&app.fields[idx]);
        assert_eq!(written, r"wezterm.font('Bob\'s \\ Mono')");
        assert_eq!(
            App::extract_lua_value(&format!("config.font = {written}"), "font").as_deref(),
            Some("Bob's \\ Mono")
        );
    }

    #[test]
    fn finalize_active_input_commits_edit_buffer() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "font")
            .expect("font field to exist");
        app.selected = idx;

        app.start_edit();
        app.edit_insert('X');
        app.finalize_active_input();

        assert_eq!(app.fields[idx].value, "JetBrains MonoX");
        assert!(app.dirty);
    }

    #[test]
    fn start_edit_toggles_binary_option_fields() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "copy_on_select")
            .expect("copy_on_select field to exist");
        app.selected = idx;

        app.start_edit();

        assert_eq!(app.fields[idx].value, "Off");
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.dirty);
    }

    #[test]
    fn start_edit_opens_selector_for_multi_option_fields() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.selected = idx;

        app.start_edit();

        assert!(matches!(app.mode, Mode::Selecting));
        assert_eq!(app.select_index, 0);
        assert!(!app.dirty);
    }

    #[test]
    fn dynamic_color_scheme_expression_is_not_parsed_as_writable_value() {
        let content =
            "config.color_scheme = appearance == 'Dark' and 'Kaku Dark' or 'Kaku Light'\n";

        assert_eq!(App::extract_lua_value(content, "color_scheme"), None);
        assert!(App::has_config_line(content, "color_scheme"));
    }

    #[test]
    fn color_scheme_rejects_nil_literal() {
        assert_eq!(App::normalize_value("color_scheme", "nil"), None);
    }

    #[test]
    fn scientific_notation_numbers_are_supported() {
        assert_eq!(
            App::normalize_value("font_size", "1.0e2"),
            Some("1.0e2".into())
        );
        assert_eq!(
            App::extract_lua_value("config.font_size = 1.0e2\n", "font_size"),
            Some("1.0e2".into())
        );
    }

    #[test]
    fn ensure_editable_config_creates_missing_custom_path() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("nested").join("custom-kaku.lua");

        let ensured = ensure_editable_config_exists(Some(&config_path)).expect("ensure config");

        assert_eq!(ensured, config_path);
        assert!(config_path.is_file());
        let content = std::fs::read_to_string(&config_path).expect("read config");
        assert!(content.contains("local wezterm = require 'wezterm'"));
    }

    #[test]
    fn selecting_esc_confirms_and_marks_dirty() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.selected = idx;

        // Enter Selecting mode and move to a different option
        app.start_edit();
        assert!(matches!(app.mode, Mode::Selecting));
        app.select_down(); // move off default (index 0 → 1)

        // Simulate ESC: confirm_select() is called, which should set dirty
        app.confirm_select();

        assert!(matches!(app.mode, Mode::Normal));
        assert!(
            app.dirty,
            "ESC in Selecting mode should commit the selection"
        );
        assert_eq!(app.fields[idx].value, "Kaku Dark");
    }

    #[test]
    fn selecting_esc_without_value_change_does_not_mark_dirty() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "color_scheme")
            .expect("color_scheme field to exist");
        app.selected = idx;

        app.start_edit();
        assert!(matches!(app.mode, Mode::Selecting));

        app.confirm_select();

        assert!(matches!(app.mode, Mode::Normal));
        assert!(
            !app.dirty,
            "confirming the existing selection should not mark the app dirty"
        );
        assert_eq!(app.fields[idx].value, "");
    }

    #[test]
    fn normal_mode_maps_q_to_discard_and_escape_to_save() {
        assert_eq!(
            normal_mode_action(KeyCode::Char('q')),
            NormalModeAction::ExitDiscard
        );
        assert_eq!(
            normal_mode_action(KeyCode::Char('Q')),
            NormalModeAction::ExitDiscard
        );
        assert_eq!(
            normal_mode_action(KeyCode::Esc),
            NormalModeAction::ExitAndSave
        );
    }

    #[test]
    fn numeric_fields_accept_opacity_and_blur_values() {
        assert_eq!(
            App::normalize_value("window_background_opacity", "0.95"),
            Some("0.95".into())
        );
        assert_eq!(
            App::normalize_value("macos_window_background_blur", "20"),
            Some("20".into())
        );
    }

    #[test]
    fn invalid_numeric_edit_reverts_to_original_value() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "window_background_opacity")
            .expect("window_background_opacity field to exist");
        app.selected = idx;
        app.fields[idx].value = "0.9".into();

        app.start_edit();
        app.edit_buffer = "not-a-number".into();
        app.edit_cursor = app.edit_buffer.chars().count();
        app.confirm_edit();

        assert_eq!(app.fields[idx].value, "0.9");
    }

    #[test]
    fn hotkey_space_serializes_to_literal_space_key() {
        assert_eq!(
            App::hotkey_to_lua("Alt+Space"),
            Some("{ key = ' ', mods = 'ALT' }".into())
        );
        assert_eq!(
            App::hotkey_to_lua("Alt+SPACE"),
            Some("{ key = ' ', mods = 'ALT' }".into())
        );
    }

    #[test]
    fn hotkey_space_round_trips_between_display_and_lua() {
        let raw = App::hotkey_to_lua("Ctrl+Alt+Cmd+Space").expect("serialize hotkey");

        assert_eq!(raw, "{ key = ' ', mods = 'CTRL|ALT|SUPER' }");
        assert_eq!(
            App::normalize_value("macos_global_hotkey", &raw),
            Some("Ctrl+Alt+Cmd+Space".into())
        );
    }

    #[test]
    fn hotkey_table_with_literal_space_displays_space_token() {
        assert_eq!(
            App::normalize_value("macos_global_hotkey", "{ key = ' ', mods = 'ALT|SHIFT' }"),
            Some("Alt+Shift+Space".into())
        );
    }

    #[test]
    fn invalid_hotkey_key_name_is_rejected() {
        assert_eq!(App::hotkey_to_lua("Alt+Foo"), None);
    }

    #[test]
    fn invalid_hotkey_edit_reverts_to_original_value() {
        let mut app = test_app();
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "macos_global_hotkey")
            .expect("macos_global_hotkey field to exist");
        app.selected = idx;
        app.fields[idx].value = "Ctrl+Alt+Cmd+K".into();

        app.start_edit();
        app.edit_buffer = "Alt+Foo".into();
        app.edit_cursor = app.edit_buffer.chars().count();
        app.confirm_edit();

        assert_eq!(app.fields[idx].value, "Ctrl+Alt+Cmd+K");
    }

    #[test]
    fn remote_access_is_switched_in_place_and_never_drops_other_settings() {
        let fresh = "local config = {}\nreturn config\n";
        assert_eq!(
            with_remote_enabled(fresh, true).unwrap(),
            "local config = {}\nconfig.remote = { enabled = true }\nreturn config\n"
        );
        let on = "local config = {}\nconfig.remote = { enabled = true }\nreturn config\n";
        assert_eq!(
            with_remote_enabled(on, false).unwrap(),
            "local config = {}\nconfig.remote = { enabled = false }\nreturn config\n"
        );
        // A relay of their own, possibly over several lines, is theirs to edit.
        let custom =
            "config.remote = {\n  enabled = true,\n  tunnel_url = 'wss://x',\n}\nreturn config\n";
        assert_eq!(with_remote_enabled(custom, false), None);
        let allman = "config.remote =\n{\n  enabled = true,\n}\nreturn config\n";
        assert_eq!(with_remote_enabled(allman, false), None);
        // A commented-out line is not the setting.
        let commented = "-- config.remote = { tunnel_url = 'wss://x' }\nreturn config\n";
        assert_eq!(
            with_remote_enabled(commented, true).unwrap(),
            "-- config.remote = { tunnel_url = 'wss://x' }\nconfig.remote = { enabled = true }\nreturn config\n"
        );
    }

    #[test]
    fn remote_access_checks_every_assignment_before_rewriting() {
        for later in [
            "config.remote = { enabled = true, tunnel_url = 'wss://mine' }",
            "if use_private_relay then\n  config.remote = {\n    enabled = true,\n    tunnel_url = 'wss://mine',\n  }\nend",
            "config.remote = { enabled = true } -- keep my explanation",
            "config.remote =\n{ enabled = true, tunnel = false }",
        ] {
            let content = format!(
                "config.remote = {{ enabled = true }}\n{later}\nreturn config\n"
            );
            assert_eq!(with_remote_enabled(&content, false), None, "{content}");
        }
        let safe = "config.remote = { enabled = true }\nif on_laptop then\n  config.remote = { enabled = false }\nend\n-- config.remote = { tunnel_url = 'wss://mine' }\nreturn config\n";
        let updated = with_remote_enabled(safe, false).unwrap();
        assert_eq!(
            updated
                .matches("config.remote = { enabled = false }")
                .count(),
            2
        );
        assert!(updated.contains("-- config.remote = { tunnel_url = 'wss://mine' }"));
        assert!(updated.contains("if on_laptop then\n"));
    }

    #[test]
    fn save_config_produces_trailing_newline() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        // Write a minimal valid config so save_config has something to update.
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nreturn config\n",
        )
        .expect("write config");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        // Toggle copy_on_select (a binary field) to make the state dirty.
        let idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "copy_on_select")
            .expect("copy_on_select field to exist");
        app.selected = idx;
        app.start_edit(); // toggles On → Off, sets dirty=true

        app.save_config().expect("save_config");

        let written = std::fs::read_to_string(&config_path).expect("read back");
        assert!(
            written.ends_with('\n'),
            "saved config must end with a newline, got: {:?}",
            &written[written.len().saturating_sub(10)..]
        );
    }

    // ── window_decorations: Traffic Lights + Shadow ───────────────────

    #[test]
    fn parse_window_decorations_all_six_supported_values() {
        assert_eq!(
            App::parse_window_decorations("INTEGRATED_BUTTONS"),
            Some((true, true, false))
        );
        assert_eq!(
            App::parse_window_decorations("INTEGRATED_BUTTONS|RESIZE"),
            Some((true, true, true))
        );
        assert_eq!(
            App::parse_window_decorations("RESIZE"),
            Some((false, true, true))
        );
        assert_eq!(
            App::parse_window_decorations("INTEGRATED_BUTTONS|MACOS_FORCE_DISABLE_SHADOW"),
            Some((true, false, false))
        );
        assert_eq!(
            App::parse_window_decorations("INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW"),
            Some((true, false, true))
        );
        assert_eq!(
            App::parse_window_decorations("RESIZE|MACOS_FORCE_DISABLE_SHADOW"),
            Some((false, false, true))
        );
    }

    #[test]
    fn parse_window_decorations_rejects_unsupported_flags() {
        assert_eq!(App::parse_window_decorations("TITLE|RESIZE"), None);
        assert_eq!(App::parse_window_decorations("NONE"), None);
        assert_eq!(
            App::parse_window_decorations("TITLE|INTEGRATED_BUTTONS|RESIZE"),
            None
        );
    }

    #[test]
    fn window_decorations_load_all_six_supported_values() {
        let cases = [
            ("INTEGRATED_BUTTONS", "On", "On", false),
            ("INTEGRATED_BUTTONS|RESIZE", "On", "On", true),
            (
                "INTEGRATED_BUTTONS|MACOS_FORCE_DISABLE_SHADOW",
                "On",
                "Off",
                false,
            ),
            (
                "INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW",
                "On",
                "Off",
                true,
            ),
            ("RESIZE", "Off", "On", true),
            ("RESIZE|MACOS_FORCE_DISABLE_SHADOW", "Off", "Off", true),
        ];
        for (lua_val, expected_tl, expected_shadow, expected_resize) in &cases {
            let dir = tempdir().expect("tempdir");
            let config_path = dir.path().join("kaku.lua");
            std::fs::write(
                &config_path,
                format!("config.window_decorations = \"{}\"\n", lua_val),
            )
            .expect("write config");

            let mut app = test_app_at(config_path);
            app.load_config();

            let tl = app
                .fields
                .iter()
                .find(|f| f.lua_key == "__wdeco_traffic_lights__")
                .unwrap();
            let sh = app
                .fields
                .iter()
                .find(|f| f.lua_key == "__wdeco_shadow__")
                .unwrap();

            assert_eq!(
                tl.value.as_str(),
                *expected_tl,
                "traffic lights for {}",
                lua_val
            );
            assert_eq!(
                sh.value.as_str(),
                *expected_shadow,
                "shadow for {}",
                lua_val
            );
            assert_eq!(
                app.window_decorations_resize, *expected_resize,
                "resize for {}",
                lua_val
            );
            assert!(!tl.skip_write, "tl skip_write for {}", lua_val);
            assert!(!sh.skip_write, "sh skip_write for {}", lua_val);
        }
    }

    #[test]
    fn window_decorations_save_all_four_combinations() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "On",
                "On",
                "config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE'",
            ),
            ("Off", "On", "config.window_decorations = 'RESIZE'"),
            (
                "On",
                "Off",
                "config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW'",
            ),
            (
                "Off",
                "Off",
                "config.window_decorations = 'RESIZE|MACOS_FORCE_DISABLE_SHADOW'",
            ),
        ];
        for (tl_val, sh_val, expected_line) in cases {
            let dir = tempdir().expect("tempdir");
            let config_path = dir.path().join("kaku.lua");
            std::fs::write(
                &config_path,
                "local wezterm = require 'wezterm'\nlocal config = {}\nreturn config\n",
            )
            .expect("write config");

            let mut app = test_app_at(config_path.clone());
            app.load_config();

            for f in app.fields.iter_mut() {
                if f.lua_key == "__wdeco_traffic_lights__" {
                    f.value = tl_val.to_string();
                    f.skip_write = false;
                } else if f.lua_key == "__wdeco_shadow__" {
                    f.value = sh_val.to_string();
                    f.skip_write = false;
                }
            }

            app.save_config().expect("save_config");
            let content = std::fs::read_to_string(&config_path).expect("read config");

            assert!(
                content.contains(expected_line),
                "expected '{}' in:\n{}",
                expected_line,
                content
            );
        }
    }

    #[test]
    fn window_decorations_integrated_buttons_no_resize_preserved_on_save() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"INTEGRATED_BUTTONS\"\nreturn config\n",
        )
        .expect("write config");

        let mut app = test_app_at(config_path.clone());
        app.load_config();
        app.save_config().expect("save_config");

        let content = std::fs::read_to_string(&config_path).expect("read config");
        assert!(
            content.contains("config.window_decorations = \"INTEGRATED_BUTTONS\""),
            "expected INTEGRATED_BUTTONS to be preserved, got:\n{}",
            content
        );
    }

    #[test]
    fn window_decorations_integrated_buttons_no_resize_preserved_on_shadow_toggle() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"INTEGRATED_BUTTONS\"\nreturn config\n",
        )
        .expect("write config");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        let shadow_idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "__wdeco_shadow__")
            .unwrap();
        app.selected = shadow_idx;
        app.start_edit();

        app.save_config().expect("save_config");

        let content = std::fs::read_to_string(&config_path).expect("read config");
        assert!(
            content.contains(
                "config.window_decorations = 'INTEGRATED_BUTTONS|MACOS_FORCE_DISABLE_SHADOW'"
            ),
            "expected shadow toggle to preserve no-resize integrated buttons, got:\n{}",
            content
        );
    }

    #[test]
    fn window_decorations_unsupported_preserved_on_noop_save() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        let original = "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"TITLE|RESIZE\"\nreturn config\n";
        std::fs::write(&config_path, original).expect("write");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        // Verify skip_write is set and bits are extracted correctly
        let tl = app
            .fields
            .iter()
            .find(|f| f.lua_key == "__wdeco_traffic_lights__")
            .unwrap();
        let sh = app
            .fields
            .iter()
            .find(|f| f.lua_key == "__wdeco_shadow__")
            .unwrap();
        assert!(tl.skip_write);
        assert!(sh.skip_write);
        // TITLE|RESIZE has no INTEGRATED_BUTTONS → TL=Off, no SHADOW flag → Shadow=On
        assert_eq!(tl.value, "Off");
        assert_eq!(sh.value, "On");

        // Save without touching either toggle
        app.save_config().expect("save_config");

        let content = std::fs::read_to_string(&config_path).expect("read config");
        assert!(
            content.contains("\"TITLE|RESIZE\""),
            "unsupported value should be preserved, got:\n{}",
            content
        );
    }

    #[test]
    fn window_decorations_unsupported_converted_after_explicit_toggle() {
        // TITLE|RESIZE: bits → traffic_lights=Off, shadow=On.
        // Toggling traffic lights (Off→On) should produce INTEGRATED_BUTTONS|RESIZE
        // while preserving the shadow state.
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"TITLE|RESIZE\"\nreturn config\n",
        )
        .expect("write");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        // Verify extracted bits: TL=Off (no INTEGRATED_BUTTONS), Shadow=On
        let tl_idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "__wdeco_traffic_lights__")
            .unwrap();
        assert_eq!(app.fields[tl_idx].value, "Off");

        // Toggle traffic lights (Off → On), clears skip_write
        app.selected = tl_idx;
        app.start_edit();

        app.save_config().expect("save_config");
        let content = std::fs::read_to_string(&config_path).expect("read config");

        assert!(
            content.contains("config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE'"),
            "TL=On + Shadow=On is the default state; line must be preserved explicitly, got:\n{}",
            content
        );
    }

    #[test]
    fn window_decorations_unsupported_with_shadow_off_preserves_shadow_on_toggle() {
        // TITLE|RESIZE|MACOS_FORCE_DISABLE_SHADOW: bits → TL=Off, Shadow=Off.
        // Toggling only traffic lights should preserve Shadow=Off.
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"TITLE|RESIZE|MACOS_FORCE_DISABLE_SHADOW\"\nreturn config\n",
        )
        .expect("write");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        // Verify extracted bits: TL=Off, Shadow=Off
        let tl = app
            .fields
            .iter()
            .find(|f| f.lua_key == "__wdeco_traffic_lights__")
            .unwrap();
        let sh = app
            .fields
            .iter()
            .find(|f| f.lua_key == "__wdeco_shadow__")
            .unwrap();
        assert_eq!(tl.value, "Off");
        assert_eq!(sh.value, "Off");
        assert!(tl.skip_write);
        assert!(sh.skip_write);

        // Toggle only traffic lights (Off → On)
        let tl_idx = app
            .fields
            .iter()
            .position(|f| f.lua_key == "__wdeco_traffic_lights__")
            .unwrap();
        app.selected = tl_idx;
        app.start_edit();

        app.save_config().expect("save_config");
        let content = std::fs::read_to_string(&config_path).expect("read config");

        // TL=On + Shadow=Off → INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW
        assert!(
            content.contains(
                "config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE|MACOS_FORCE_DISABLE_SHADOW'"
            ),
            "shadow should stay off when only TL was toggled, got:\n{}",
            content
        );
    }

    #[test]
    fn window_decorations_default_state_preserves_explicit_line() {
        let dir = tempdir().expect("tempdir");
        let config_path = dir.path().join("kaku.lua");
        std::fs::write(
            &config_path,
            "local wezterm = require 'wezterm'\nlocal config = {}\nconfig.window_decorations = \"INTEGRATED_BUTTONS|RESIZE\"\nreturn config\n",
        )
        .expect("write");

        let mut app = test_app_at(config_path.clone());
        app.load_config();

        // Both loaded as "On" (default state). Save must keep the line
        // because kaku.lua is the single source of truth; removing it
        // would silently break window_decorations on the next launch.
        app.save_config().expect("save_config");
        let content = std::fs::read_to_string(&config_path).expect("read config");
        assert!(
            content.contains("window_decorations"),
            "default state must preserve the explicit line, got:\n{}",
            content
        );
    }

    fn field_index(app: &App, lua_key: &str) -> usize {
        app.fields
            .iter()
            .position(|f| f.lua_key == lua_key)
            .unwrap()
    }

    /// Loads `content`, applies `edit`, saves, and returns the file.
    fn save_after(content: &str, edit: impl FnOnce(&mut App)) -> String {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("kaku.lua");
        std::fs::write(&path, content).expect("write config");
        let mut app = test_app_at(path.clone());
        app.load_config();
        edit(&mut app);
        app.save_config().expect("save_config");
        std::fs::read_to_string(&path).expect("read back")
    }

    const HAND_WRITTEN: &str = "\
local config = {}
config.font = wezterm.font('Fira Code', { weight = 'Bold' }) -- bold
config.font_size = 14 -- for the big screen
config.window_decorations = \"INTEGRATED_BUTTONS|RESIZE\"
config.copy_on_select = true
if laptop then
  config.font_size = 16
end
return config
";

    #[test]
    fn saving_one_setting_leaves_every_other_line_alone() {
        let saved = save_after(HAND_WRITTEN, |app| {
            app.selected = field_index(app, "copy_on_select");
            app.start_edit();
        });
        assert_eq!(
            saved,
            HAND_WRITTEN.replace("copy_on_select = true", "copy_on_select = false")
        );
    }

    #[test]
    fn a_changed_value_keeps_its_comment_and_conditional_overrides() {
        let saved = save_after(HAND_WRITTEN, |app| {
            let idx = field_index(app, "font_size");
            app.fields[idx].value = "15".into();
        });
        assert_eq!(
            saved,
            HAND_WRITTEN.replace("font_size = 14", "font_size = 15")
        );
    }

    #[test]
    fn a_value_set_only_in_branches_changes_where_it_was_read() {
        let content = "if laptop then\n  config.font_size = 16 -- small\nelse\n  config.font_size = 14\nend\nreturn config\n";
        let saved = save_after(content, |app| {
            let idx = field_index(app, "font_size");
            app.fields[idx].value = "15".into();
        });
        assert_eq!(saved, content.replace("= 16", "= 15"));
    }

    #[test]
    fn what_follows_a_finished_value_is_kept() {
        let app = test_app();
        for after in [
            "--[[\n- bigger on the laptop\n]]",
            "--[==[\n{ family = 'X' }\n]==]",
            "-- note\n(function() setup() end)()",
        ] {
            let content = format!("config.font_size = 14\n{after}\nreturn config\n");
            assert_eq!(
                app.set_lua_config(&content, "font_size", "15"),
                content.replace("= 14", "= 15")
            );
        }
        let content = "config.font_size = 14 --[[ was\n- 13\n]]\nreturn config\n";
        assert_eq!(
            app.set_lua_config(content, "font_size", "15"),
            content.replace("= 14", "= 15")
        );
        let content = "config.font_size =\n--[[ note\n- 13 ]]\n14\nreturn config\n";
        assert_eq!(
            app.set_lua_config(content, "font_size", "15"),
            "config.font_size = 15\nreturn config\n"
        );
    }

    #[test]
    fn a_value_continued_without_brackets_is_replaced_whole() {
        let edit = |app: &mut App| {
            let idx = field_index(app, "font_size");
            app.fields[idx].skip_write = false;
            app.fields[idx].value = "19".into();
        };
        for old in [
            "config.font_size =\n  14",
            "config.font_size = laptop\n  and 16\n  or 14",
            "config.font_size =\n  -- note\n  14",
            "config.font_size =\n\n  14",
            "config.font_size = laptop\n  -- big\n  and 16\n  or 14",
            "config.font_size = sizes\n  .laptop",
            "config.font_size = pick\n  { laptop = 14 }",
            "config.font_size = 10 +\n  4",
        ] {
            assert_eq!(
                save_after(
                    &format!("{old}\nconfig.line_height = 1.2\nreturn config\n"),
                    edit
                ),
                "config.font_size = 19\nconfig.line_height = 1.2\nreturn config\n"
            );
        }
    }

    #[test]
    fn the_editor_shows_the_value_it_would_save() {
        let content = "if laptop then\n  config.font_size = 16\nend\nconfig.font_size = 14\n";
        assert_eq!(
            App::extract_lua_value(content, "font_size").as_deref(),
            Some("14")
        );
    }

    #[test]
    fn changing_the_font_keeps_its_options() {
        let edit = |app: &mut App| {
            let idx = field_index(app, "font");
            app.fields[idx].value = "Menlo".into();
        };
        assert_eq!(
            save_after(HAND_WRITTEN, edit),
            HAND_WRITTEN.replace("Fira Code", "Menlo")
        );
        assert_eq!(
            save_after(
                "config.font = wezterm.font(\"A\",\n  { weight = 'Bold' })\nreturn config\n",
                edit
            ),
            "config.font = wezterm.font('Menlo',\n  { weight = 'Bold' })\nreturn config\n"
        );
    }

    #[test]
    fn confirming_the_font_editor_unchanged_keeps_a_fallback_list() {
        let content = "config.font = wezterm.font_with_fallback({ 'A', 'B' })\nreturn config\n";
        let saved = save_after(content, |app| {
            app.selected = field_index(app, "font");
            app.start_edit();
            app.confirm_edit();
        });
        assert_eq!(saved, content);
    }

    #[test]
    fn clearing_a_number_keeps_the_config_valid() {
        let content = "config.font_size = 15\nreturn config\n";
        let saved = save_after(content, |app| {
            app.selected = field_index(app, "font_size");
            app.start_edit();
            app.edit_buffer.clear();
            app.confirm_edit();
        });
        assert_eq!(saved, content);
    }

    #[test]
    fn a_config_that_cannot_be_read_is_not_overwritten() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("kaku.lua");
        let bytes = b"config.font_size = 14 -- caf\xe9\nreturn config\n";
        std::fs::write(&path, bytes).expect("write config");
        let mut app = test_app_at(path.clone());
        app.load_config();
        app.selected = field_index(&app, "copy_on_select");
        app.start_edit();
        assert!(app.save_config().is_err());
        assert_eq!(std::fs::read(&path).expect("read back"), bytes);
    }

    #[test]
    fn trailing_comments_after_wide_characters_are_split_on_char_boundaries() {
        assert_eq!(
            App::strip_trailing_comment("{ key = '中文', mods = '\\\\' } -- 注释"),
            "{ key = '中文', mods = '\\\\' }"
        );
    }
}
