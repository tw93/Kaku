use config::{configuration, Config, ConfigHandle};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use wezterm_term::color::{ColorPalette, SrgbaTuple};

#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub primary: SrgbaTuple,
    pub secondary: SrgbaTuple,
    pub accent: SrgbaTuple,
    pub error: SrgbaTuple,
    pub text: SrgbaTuple,
    pub muted: SrgbaTuple,
    pub bg: SrgbaTuple,
    pub is_light: bool,
}

#[derive(Clone, Copy)]
struct CachedTheme {
    palette: ThemePalette,
    appearance_sensitive: bool,
    appearance_is_dark: Option<bool>,
}

static THEME_CACHE: Mutex<Option<(usize, CachedTheme)>> = Mutex::new(None);
#[cfg(target_os = "macos")]
static APPEARANCE_CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
#[cfg(target_os = "macos")]
const APPEARANCE_CACHE_TTL: Duration = Duration::from_secs(1);

fn rgb(hex: &str) -> SrgbaTuple {
    let hex = hex.trim_start_matches('#');
    let parse = |range| {
        hex.get(range)
            .and_then(|s| u8::from_str_radix(s, 16).ok())
            .unwrap_or(0) as f32
            / 255.0
    };

    SrgbaTuple(parse(0..2), parse(2..4), parse(4..6), 1.0)
}

fn opaque(color: SrgbaTuple) -> SrgbaTuple {
    SrgbaTuple(color.0, color.1, color.2, 1.0)
}

fn blend(base: SrgbaTuple, overlay: SrgbaTuple, amount: f32) -> SrgbaTuple {
    let amount = amount.clamp(0.0, 1.0);
    SrgbaTuple(
        base.0 + (overlay.0 - base.0) * amount,
        base.1 + (overlay.1 - base.1) * amount,
        base.2 + (overlay.2 - base.2) * amount,
        1.0,
    )
}

fn luminance(color: SrgbaTuple) -> f32 {
    0.299 * color.0 + 0.587 * color.1 + 0.114 * color.2
}

fn is_light_color(color: SrgbaTuple) -> bool {
    luminance(color) > 0.5
}

fn color_distance(a: SrgbaTuple, b: SrgbaTuple) -> f32 {
    let dr = a.0 - b.0;
    let dg = a.1 - b.1;
    let db = a.2 - b.2;
    (dr * dr + dg * dg + db * db).sqrt()
}

fn has_enough_separation(bg: SrgbaTuple, color: SrgbaTuple) -> bool {
    // Stricter thresholds ensure readable contrast in both light and dark modes.
    // Requires both sufficient color distance AND luminance difference.
    color_distance(bg, color) >= 0.22 && (luminance(bg) - luminance(color)).abs() >= 0.15
}

fn visible_fallback_anchor(bg: SrgbaTuple, text: SrgbaTuple) -> SrgbaTuple {
    let text = opaque(text);
    if has_enough_separation(bg, text) {
        return text;
    }

    if is_light_color(bg) {
        rgb("#000000")
    } else {
        rgb("#FFFFFF")
    }
}

fn nudge_toward_separation(
    bg: SrgbaTuple,
    candidate: SrgbaTuple,
    anchor: SrgbaTuple,
) -> SrgbaTuple {
    for amount in [0.25, 0.4, 0.55, 0.7, 0.85, 1.0] {
        let adjusted = blend(candidate, anchor, amount);
        if has_enough_separation(bg, adjusted) {
            return adjusted;
        }
    }

    anchor
}

fn pick_visible(bg: SrgbaTuple, text: SrgbaTuple, candidates: &[SrgbaTuple]) -> SrgbaTuple {
    for candidate in candidates {
        let candidate = opaque(*candidate);
        if has_enough_separation(bg, candidate) {
            return candidate;
        }
    }

    let fallback = opaque(candidates[0]);
    // Push the fallback toward a known readable anchor instead of blending it
    // back into the background, which only reduces separation further.
    let anchor = visible_fallback_anchor(bg, text);
    nudge_toward_separation(bg, fallback, anchor)
}

fn pick_muted(bg: SrgbaTuple, text: SrgbaTuple, candidate: SrgbaTuple) -> SrgbaTuple {
    let candidate = opaque(candidate);
    if has_enough_separation(bg, candidate) {
        candidate
    } else {
        blend(bg, text, if is_light_color(bg) { 0.42 } else { 0.5 })
    }
}

fn approx_eq(a: SrgbaTuple, b: SrgbaTuple) -> bool {
    (a.0 - b.0).abs() <= 0.01 && (a.1 - b.1).abs() <= 0.01 && (a.2 - b.2).abs() <= 0.01
}

fn palette_matches_builtin(
    palette: &ColorPalette,
    bg: SrgbaTuple,
    text: SrgbaTuple,
    cursor_bg: SrgbaTuple,
) -> bool {
    approx_eq(opaque(palette.background), bg)
        && approx_eq(opaque(palette.foreground), text)
        && approx_eq(opaque(palette.cursor_bg), cursor_bg)
}

fn dark_palette() -> ThemePalette {
    ThemePalette {
        primary: rgb("#8E6AD9"),
        secondary: rgb("#58D8AD"),
        accent: rgb("#DAAE76"),
        error: rgb("#D85D5D"),
        text: rgb("#D5D4D6"),
        muted: rgb("#7E7E7E"),
        bg: rgb("#15141B"),
        is_light: false,
    }
}

/// Kaku Dark's accents on the Pure Black theme's black ground.
fn black_palette() -> ThemePalette {
    ThemePalette {
        bg: rgb("#000000"),
        ..dark_palette()
    }
}

fn light_palette() -> ThemePalette {
    ThemePalette {
        primary: rgb("#5E3DB3"),
        secondary: rgb("#24837B"),
        accent: rgb("#9A7400"),
        error: rgb("#AF3029"),
        text: rgb("#403E3C"),
        muted: rgb("#76746F"),
        bg: rgb("#FFFCF0"),
        is_light: true,
    }
}

/// Kaku Light's accents on the Pure White theme's pure white ground.
fn white_palette() -> ThemePalette {
    ThemePalette {
        bg: rgb("#FFFFFF"),
        ..light_palette()
    }
}

fn cached_theme(palette: ThemePalette) -> CachedTheme {
    CachedTheme {
        palette,
        appearance_sensitive: false,
        appearance_is_dark: None,
    }
}

fn appearance_sensitive_theme(palette: ThemePalette, is_dark: bool) -> CachedTheme {
    CachedTheme {
        palette,
        appearance_sensitive: true,
        appearance_is_dark: Some(is_dark),
    }
}

fn builtin_kaku_theme(config: &Config) -> Option<CachedTheme> {
    let dark = dark_palette();
    let light = light_palette();
    let dark_terminal_text = rgb("#D5D4D6");
    let light_terminal_text = rgb("#100F0F");
    let light_cursor = rgb("#343331");

    // `config.colors` is overlaid on top of the resolved scheme (see
    // Config::compute_extra_defaults), so when the user file declares one it,
    // not `color_scheme`, decides what the window actually shows. Trusting the
    // scheme name here made Settings repaint itself light while the window
    // stayed dark, which reads as "the setting did not apply" (#545). Fall
    // through to the palette comparison below so this screen reports the same
    // colors the terminal is really using.
    let scheme_name_is_authoritative = config.colors.is_none();

    match config
        .color_scheme
        .as_deref()
        .filter(|_| scheme_name_is_authoritative)
    {
        Some("Kaku Dark") | Some("Kaku Theme") | Some("Auto") => {
            // The color_scheme field might hold "Kaku Dark" either because:
            //   (a) the user explicitly chose Kaku Dark, OR
            //   (b) the user chose Auto, but the TUI process evaluated the Lua
            //       expression with wezterm.gui=nil, which always falls back to
            //       'Kaku Dark'.
            // Disambiguate by checking the raw config file.
            if config_file_has_auto_color_scheme(config) {
                let is_dark = is_macos_dark_mode();
                if is_dark {
                    return Some(appearance_sensitive_theme(dark, true));
                } else {
                    return Some(appearance_sensitive_theme(light, false));
                }
            }
            return Some(cached_theme(dark));
        }
        Some("Kaku Light") => return Some(cached_theme(light)),
        Some("Pure White") => return Some(cached_theme(white_palette())),
        Some("Pure Black") => return Some(cached_theme(black_palette())),
        _ => {}
    }

    let palette: ColorPalette = config.resolved_palette.clone().into();
    if palette_matches_builtin(&palette, dark.bg, dark_terminal_text, dark.primary) {
        Some(cached_theme(dark))
    } else if palette_matches_builtin(&palette, light.bg, light_terminal_text, light_cursor) {
        Some(cached_theme(light))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ColorSchemeSelection {
    Light,
    Dark,
    Auto,
    Other,
}

fn color_scheme_assignment_rhs(trimmed_line: &str) -> Option<&str> {
    let rest = trimmed_line.strip_prefix("config.color_scheme")?;
    let rest = rest.trim_start();
    let rhs = rest.strip_prefix('=')?;
    Some(rhs.trim_start())
}

fn rhs_starts_with_quoted_literal(rhs: &str, value: &str) -> bool {
    let single = format!("'{value}'");
    let double = format!("\"{value}\"");
    rhs.starts_with(&single) || rhs.starts_with(&double)
}

fn parse_color_scheme_selection_line(line: &str) -> Option<ColorSchemeSelection> {
    let trimmed = line.trim();
    if trimmed.starts_with("--") {
        return None;
    }

    let rhs = color_scheme_assignment_rhs(trimmed)?;
    if rhs_starts_with_quoted_literal(rhs, "Kaku Light")
        || rhs_starts_with_quoted_literal(rhs, "Pure White")
    {
        return Some(ColorSchemeSelection::Light);
    }
    if rhs_starts_with_quoted_literal(rhs, "Kaku Dark")
        || rhs_starts_with_quoted_literal(rhs, "Pure Black")
        || rhs_starts_with_quoted_literal(rhs, "Kaku Theme")
    {
        return Some(ColorSchemeSelection::Dark);
    }
    if rhs_starts_with_quoted_literal(rhs, "Auto")
        || rhs.contains("get_appearance")
        || rhs.contains("resolve_kaku_color_scheme")
    {
        return Some(ColorSchemeSelection::Auto);
    }
    Some(ColorSchemeSelection::Other)
}

fn color_scheme_selection_from_content(content: &str) -> Option<ColorSchemeSelection> {
    content
        .lines()
        .filter_map(parse_color_scheme_selection_line)
        .last()
}

/// Returns true when the user's color scheme intent is Auto.
/// This covers two cases:
///   1. User config explicitly assigns an appearance-based expression (get_appearance).
///   2. User config has no color_scheme assignment at all, meaning the bundled
///      default (Auto) is in effect.
fn config_file_has_auto_color_scheme(_config: &Config) -> bool {
    let path = config::effective_config_file_path();
    let content = match std::fs::read_to_string(&path) {
        Ok(c) => c,
        Err(_) => return false,
    };
    matches!(
        color_scheme_selection_from_content(&content),
        Some(ColorSchemeSelection::Auto) | None
    )
}

/// Detects whether macOS is currently running in Dark Mode by reading the
/// `AppleInterfaceStyle` value from the global user defaults.
/// Returns true for Dark, false for Light (or when detection is unavailable).
#[cfg(target_os = "macos")]
fn is_macos_dark_mode() -> bool {
    let now = Instant::now();
    let mut cache = APPEARANCE_CACHE.lock().unwrap();
    if let Some((checked_at, is_dark)) = *cache {
        if now.duration_since(checked_at) < APPEARANCE_CACHE_TTL {
            return is_dark;
        }
    }

    use std::process::Command;
    // `defaults read -g AppleInterfaceStyle` prints "Dark" in dark mode and
    // exits with a non-zero code (key not found) in light mode.
    let is_dark = match Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
    {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            stdout.trim().eq_ignore_ascii_case("dark")
        }
        Err(_) => false, // if the command fails, fall back to light/false
    };
    *cache = Some((now, is_dark));
    is_dark
}

fn theme_from_config(config: &ConfigHandle) -> CachedTheme {
    if let Some(theme) = builtin_kaku_theme(config) {
        return theme;
    }

    let palette: ColorPalette = config.resolved_palette.clone().into();
    let bg = opaque(palette.background);
    let text = opaque(palette.foreground);
    let is_light = is_light_color(bg);

    let primary = pick_visible(
        bg,
        text,
        &[palette.colors.0[13], palette.colors.0[5], palette.cursor_bg],
    );
    let secondary = pick_visible(
        bg,
        text,
        &[
            palette.colors.0[10],
            palette.colors.0[6],
            palette.colors.0[2],
        ],
    );
    let accent = pick_visible(
        bg,
        text,
        &[
            palette.colors.0[11],
            palette.colors.0[3],
            palette.cursor_border,
        ],
    );
    let error = pick_visible(
        bg,
        text,
        &[
            palette.colors.0[9],
            palette.colors.0[1],
            palette.cursor_border,
        ],
    );
    let muted = pick_muted(bg, text, palette.colors.0[8]);
    cached_theme(ThemePalette {
        primary,
        secondary,
        accent,
        error,
        text,
        muted,
        bg,
        is_light,
    })
}

fn is_current_theme_cache_hit(
    cached_generation: usize,
    generation: usize,
    theme: CachedTheme,
    current_appearance_is_dark: Option<bool>,
) -> bool {
    if cached_generation != generation {
        return false;
    }
    if !theme.appearance_sensitive {
        return true;
    }
    theme.appearance_is_dark == current_appearance_is_dark
}

fn current_theme() -> CachedTheme {
    let config = configuration();
    let generation = config.generation();

    let mut cached = THEME_CACHE.lock().unwrap();
    if let Some((cached_generation, theme)) = *cached {
        let current_appearance_is_dark = if theme.appearance_sensitive {
            Some(is_macos_dark_mode())
        } else {
            None
        };
        if is_current_theme_cache_hit(
            cached_generation,
            generation,
            theme,
            current_appearance_is_dark,
        ) {
            return theme;
        }
    }

    let theme = theme_from_config(&config);
    *cached = Some((generation, theme));
    theme
}

pub fn current_theme_palette() -> ThemePalette {
    current_theme().palette
}

/// Every line first-run setup used to append to the user's kaku.lua, in the two
/// forms it had (`63633b87^` and `63633b87`), without blank lines.
const GENERATED_THEME_LINES: &str = r"
-- ===== Kaku Theme =====
config.colors = {
  foreground = '#d4d4d4',
  background = '#1e1e1e',
  cursor_bg = '#569cd6',
  cursor_fg = '#1e1e1e',
  cursor_border = '#569cd6',
  selection_bg = '#264f78',
  selection_fg = '#d4d4d4',
  ansi = {'#000000', '#cd3131', '#0dbc79', '#e5e510', '#2472c8', '#bc3fbc', '#11a8cd', '#e5e5e5'},
  brights = {'#666666', '#f14c4c', '#23d18b', '#f5f543', '#3b8eea', '#d670d6', '#29b8db', '#e5e5e5'},
  tab_bar = {
    background = '#1e1e1e',
    active_tab = {
      bg_color = '#1e1e1e',
      fg_color = '#569cd6',
      intensity = 'Bold',
    },
    inactive_tab = {
      bg_color = '#2d2d2d',
      fg_color = '#858585',
    },
    inactive_tab_hover = {
      bg_color = '#2d2d2d',
      fg_color = '#d4d4d4',
    },
    new_tab = {
      bg_color = '#1e1e1e',
      fg_color = '#858585',
    },
    new_tab_hover = {
      bg_color = '#2d2d2d',
      fg_color = '#d4d4d4',
    },
  },
}
config.window_frame = {
  active_titlebar_bg = '#1e1e1e',
  inactive_titlebar_bg = '#1e1e1e',
  button_bg = '#1e1e1e',
  button_fg = '#cccccc',
}
-- ===== Kaku Theme Defaults (managed) =====
config.colors = config.colors or {}
config.colors.foreground = config.colors.foreground or '#d4d4d4'
config.colors.background = config.colors.background or '#1e1e1e'
config.colors.cursor_bg = config.colors.cursor_bg or '#569cd6'
config.colors.cursor_fg = config.colors.cursor_fg or '#1e1e1e'
config.colors.cursor_border = config.colors.cursor_border or '#569cd6'
config.colors.selection_bg = config.colors.selection_bg or '#264f78'
config.colors.selection_fg = config.colors.selection_fg or '#d4d4d4'
if not config.colors.ansi then
  config.colors.ansi = {'#000000', '#cd3131', '#0dbc79', '#e5e510', '#2472c8', '#bc3fbc', '#11a8cd', '#e5e5e5'}
end
if not config.colors.brights then
  config.colors.brights = {'#666666', '#f14c4c', '#23d18b', '#f5f543', '#3b8eea', '#d670d6', '#29b8db', '#e5e5e5'}
end
config.colors.tab_bar = config.colors.tab_bar or {}
config.colors.tab_bar.background = config.colors.tab_bar.background or '#1e1e1e'
config.colors.tab_bar.active_tab = config.colors.tab_bar.active_tab or {}
config.colors.tab_bar.active_tab.bg_color = config.colors.tab_bar.active_tab.bg_color or '#1e1e1e'
config.colors.tab_bar.active_tab.fg_color = config.colors.tab_bar.active_tab.fg_color or '#569cd6'
config.colors.tab_bar.active_tab.intensity = config.colors.tab_bar.active_tab.intensity or 'Bold'
config.colors.tab_bar.inactive_tab = config.colors.tab_bar.inactive_tab or {}
config.colors.tab_bar.inactive_tab.bg_color = config.colors.tab_bar.inactive_tab.bg_color or '#2d2d2d'
config.colors.tab_bar.inactive_tab.fg_color = config.colors.tab_bar.inactive_tab.fg_color or '#858585'
config.colors.tab_bar.inactive_tab_hover = config.colors.tab_bar.inactive_tab_hover or {}
config.colors.tab_bar.inactive_tab_hover.bg_color = config.colors.tab_bar.inactive_tab_hover.bg_color or '#2d2d2d'
config.colors.tab_bar.inactive_tab_hover.fg_color = config.colors.tab_bar.inactive_tab_hover.fg_color or '#d4d4d4'
config.colors.tab_bar.new_tab = config.colors.tab_bar.new_tab or {}
config.colors.tab_bar.new_tab.bg_color = config.colors.tab_bar.new_tab.bg_color or '#1e1e1e'
config.colors.tab_bar.new_tab.fg_color = config.colors.tab_bar.new_tab.fg_color or '#858585'
config.colors.tab_bar.new_tab_hover = config.colors.tab_bar.new_tab_hover or {}
config.colors.tab_bar.new_tab_hover.bg_color = config.colors.tab_bar.new_tab_hover.bg_color or '#2d2d2d'
config.colors.tab_bar.new_tab_hover.fg_color = config.colors.tab_bar.new_tab_hover.fg_color or '#d4d4d4'
config.window_frame = config.window_frame or {}
config.window_frame.active_titlebar_bg = config.window_frame.active_titlebar_bg or '#1e1e1e'
config.window_frame.inactive_titlebar_bg = config.window_frame.inactive_titlebar_bg or '#1e1e1e'
config.window_frame.button_bg = config.window_frame.button_bg or '#1e1e1e'
config.window_frame.button_fg = config.window_frame.button_fg or '#cccccc'
";

/// Removes the theme block early versions appended before `return config`,
/// keeping every statement in it that Kaku did not write. Returns the content
/// and whether anything was removed.
pub fn strip_managed_theme_blocks(content: &str) -> (String, bool) {
    let generated = |line: &str| {
        GENERATED_THEME_LINES
            .lines()
            .any(|known| !known.is_empty() && known.trim() == line.trim())
    };
    let is_marker = |line: &str| line.trim().starts_with("-- ===== Kaku Theme") && generated(line);
    let lines: Vec<&str> = content.lines().collect();
    let Some(start) = lines.iter().position(|line| is_marker(line)) else {
        return (content.to_string(), false);
    };
    let Some(end) = lines[start..]
        .iter()
        .position(|line| line.trim() == "return config")
        .map(|offset| start + offset)
    else {
        return (content.to_string(), false);
    };

    // Whole statements, so an edited table or `if` is never cut in half.
    let mut statements: Vec<(std::ops::Range<usize>, bool)> = Vec::new();
    let mut at = start;
    while at < end {
        let first = at;
        let mut depth = 0i32;
        loop {
            let line = lines[at].trim();
            if line.starts_with("if not config.colors.") {
                depth += 1;
            } else if line == "end" && depth > 0 {
                depth -= 1;
            }
            depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
            at += 1;
            if depth <= 0 || at >= end {
                break;
            }
        }
        // An `end` or a brace that opens nothing here closes the user's code.
        let opens = ["-- ", "config.", "if not config.colors."]
            .iter()
            .any(|start| lines[first].trim().starts_with(start));
        let ours = opens && lines[first..at].iter().all(|line| generated(line));
        statements.push((first..at, ours));
    }

    // A kept line may build on a table the block creates, so that whole table
    // stays with it.
    let mut remove: Vec<bool> = statements.iter().map(|(_, ours)| *ours).collect();
    for table in ["config.colors", "config.window_frame"] {
        let uses = |line: &str| line.contains(table) && !line.trim().starts_with("--");
        let needed = lines[end..].iter().any(|line| uses(line))
            || statements
                .iter()
                .any(|(range, ours)| !ours && lines[range.clone()].iter().any(|line| uses(line)));
        if needed {
            for (index, (range, _)) in statements.iter().enumerate() {
                if uses(lines[range.start]) {
                    remove[index] = false;
                }
            }
        }
    }
    let keeps_theme = statements
        .iter()
        .zip(&remove)
        .any(|((range, ours), remove)| *ours && !remove && !is_marker(lines[range.start]));

    let mut out: Vec<&str> = lines[..start].to_vec();
    let mut changed = false;
    for ((range, _), remove) in statements.iter().zip(remove) {
        let marker = is_marker(lines[range.start]);
        if remove && !(marker && keeps_theme) {
            changed = true;
            continue;
        }
        for line in &lines[range.clone()] {
            let double_blank = changed
                && line.trim().is_empty()
                && out.last().is_none_or(|last| last.trim().is_empty());
            if !double_blank {
                out.push(line);
            }
        }
    }
    if !changed {
        return (content.to_string(), false);
    }
    out.extend_from_slice(&lines[end..]);
    (out.join("\n") + "\n", true)
}

#[cfg(test)]
mod tests {
    use super::{
        appearance_sensitive_theme, builtin_kaku_theme, cached_theme, color_distance,
        color_scheme_selection_from_content, dark_palette, has_enough_separation,
        is_current_theme_cache_hit, light_palette, luminance, parse_color_scheme_selection_line,
        pick_visible, rgb, strip_managed_theme_blocks, ColorSchemeSelection, GENERATED_THEME_LINES,
    };

    /// A user palette wins over `color_scheme` in the terminal, so Settings must
    /// not paint itself from the scheme name alone; doing so showed a light
    /// Settings screen in front of a window that stayed dark (#545).
    #[test]
    fn kaku_pure_black_settings_sit_on_pure_black_with_dark_accents() {
        let mut config = config::Config::default_config();
        config.color_scheme = Some("Pure Black".to_string());
        let palette = builtin_kaku_theme(&config).expect("Pure Black").palette;
        assert_eq!(palette.bg, rgb("#000000"));
        assert!(!palette.is_light);
        assert_eq!(palette.primary, dark_palette().primary);
        assert_eq!(palette.text, dark_palette().text);
    }

    #[test]
    fn kaku_pure_white_settings_sit_on_pure_white_with_light_accents() {
        let mut config = config::Config::default_config();
        config.color_scheme = Some("Pure White".to_string());
        let palette = builtin_kaku_theme(&config).expect("Pure White").palette;
        assert_eq!(palette.bg, rgb("#FFFFFF"));
        assert!(palette.is_light);
        assert_eq!(palette.primary, light_palette().primary);
        assert_eq!(palette.text, light_palette().text);
    }

    #[test]
    fn user_colors_override_the_scheme_name() {
        let mut config = config::Config::default_config();
        config.color_scheme = Some("Kaku Light".to_string());
        assert_eq!(
            builtin_kaku_theme(&config).map(|theme| theme.palette.is_light),
            Some(true),
            "a plain Kaku Light config still resolves by name"
        );

        config.colors = Some(config::Palette {
            background: Some((0x15, 0x14, 0x1b).into()),
            ..Default::default()
        });
        assert_ne!(
            builtin_kaku_theme(&config).map(|theme| theme.palette.is_light),
            Some(true),
            "config.colors must stop the scheme name from deciding the theme"
        );
    }

    #[test]
    fn ignores_non_assignment_lines() {
        assert_eq!(
            parse_color_scheme_selection_line("local x = 'get_appearance'"),
            None
        );
    }

    #[test]
    fn ignores_comment_lines() {
        assert_eq!(
            parse_color_scheme_selection_line(
                "-- config.color_scheme = (wezterm.gui and wezterm.gui.get_appearance())"
            ),
            None
        );
    }

    #[test]
    fn detects_light_dark_and_auto_assignments() {
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = 'Kaku Light'"),
            Some(ColorSchemeSelection::Light)
        );
        // The template `kaku.lua` tells users to write this literal.
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = 'Auto'"),
            Some(ColorSchemeSelection::Auto)
        );
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = 'Pure White'"),
            Some(ColorSchemeSelection::Light)
        );
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = \"Kaku Dark\""),
            Some(ColorSchemeSelection::Dark)
        );
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = 'Pure Black'"),
            Some(ColorSchemeSelection::Dark)
        );
        assert_eq!(
            parse_color_scheme_selection_line(
                "config.color_scheme = (wezterm.gui and wezterm.gui.get_appearance() or 'Dark'):find('Dark') and 'Kaku Dark' or 'Kaku Light'"
            ),
            Some(ColorSchemeSelection::Auto)
        );
        // The bundled kaku.lua uses resolve_kaku_color_scheme which
        // internally delegates to get_appearance. The Rust-side detection
        // must recognize this wrapper as Auto too.
        assert_eq!(
            parse_color_scheme_selection_line(
                "config.color_scheme = resolve_kaku_color_scheme(config.color_scheme)"
            ),
            Some(ColorSchemeSelection::Auto)
        );
    }

    #[test]
    fn marks_unknown_assignment_as_other() {
        assert_eq!(
            parse_color_scheme_selection_line("config.color_scheme = some_runtime_value"),
            Some(ColorSchemeSelection::Other)
        );
    }

    #[test]
    fn last_color_scheme_assignment_wins() {
        let content = "\
config.color_scheme = (wezterm.gui and wezterm.gui.get_appearance() or 'Dark'):find('Dark') and 'Kaku Dark' or 'Kaku Light'
config.color_scheme = 'Kaku Light'
";

        assert_eq!(
            color_scheme_selection_from_content(content),
            Some(ColorSchemeSelection::Light)
        );
    }

    #[test]
    fn last_unknown_assignment_overrides_earlier_auto() {
        let content = "\
config.color_scheme = (wezterm.gui and wezterm.gui.get_appearance() or 'Dark'):find('Dark') and 'Kaku Dark' or 'Kaku Light'
config.color_scheme = some_runtime_value
";

        assert_eq!(
            color_scheme_selection_from_content(content),
            Some(ColorSchemeSelection::Other)
        );
    }

    #[test]
    fn stable_cache_hit_requires_matching_generation() {
        let theme = cached_theme(dark_palette());
        assert!(is_current_theme_cache_hit(4, 4, theme, None));
        assert!(!is_current_theme_cache_hit(4, 5, theme, None));
    }

    #[test]
    fn appearance_sensitive_cache_hit_requires_matching_appearance() {
        let theme = appearance_sensitive_theme(dark_palette(), true);
        assert!(is_current_theme_cache_hit(7, 7, theme, Some(true)));
        assert!(!is_current_theme_cache_hit(7, 7, theme, Some(false)));
    }

    #[test]
    fn pick_visible_keeps_accessible_candidate() {
        let bg = rgb("#15141B");
        let text = rgb("#D5D4D6");
        let candidate = rgb("#8E6AD9");

        assert_eq!(pick_visible(bg, text, &[candidate]), candidate);
    }

    #[test]
    fn pick_visible_pushes_dark_theme_fallback_toward_readable_text() {
        let bg = rgb("#15141B");
        let text = rgb("#D5D4D6");
        let fallback = rgb("#23212E");

        assert!(!has_enough_separation(bg, fallback));

        let adjusted = pick_visible(bg, text, &[fallback]);

        assert!(has_enough_separation(bg, adjusted));
        assert!(color_distance(bg, adjusted) > color_distance(bg, fallback));
        assert!(
            (luminance(bg) - luminance(adjusted)).abs()
                > (luminance(bg) - luminance(fallback)).abs()
        );
    }

    #[test]
    fn pick_visible_pushes_light_theme_fallback_toward_readable_text() {
        let bg = rgb("#FFFCF0");
        let text = rgb("#403E3C");
        let fallback = rgb("#E7E0CB");

        assert!(!has_enough_separation(bg, fallback));

        let adjusted = pick_visible(bg, text, &[fallback]);

        assert!(has_enough_separation(bg, adjusted));
        assert!(color_distance(bg, adjusted) > color_distance(bg, fallback));
        assert!(
            (luminance(bg) - luminance(adjusted)).abs()
                > (luminance(bg) - luminance(fallback)).abs()
        );
    }

    #[test]
    fn pick_visible_uses_extreme_anchor_when_text_is_not_readable() {
        let bg = rgb("#333333");
        let text = rgb("#3D3D3D");
        let fallback = rgb("#404060");

        assert!(!has_enough_separation(bg, fallback));
        assert!(!has_enough_separation(bg, text));

        let adjusted = pick_visible(bg, text, &[fallback]);

        assert!(has_enough_separation(bg, adjusted));
        assert!(luminance(adjusted) > luminance(fallback));
    }

    /// The block exactly as first-run setup wrote it, for each marker.
    fn generated_blocks() -> (String, String) {
        let at = GENERATED_THEME_LINES
            .find("-- ===== Kaku Theme Defaults")
            .unwrap();
        let (legacy, managed) = GENERATED_THEME_LINES.split_at(at);
        (legacy.trim().to_string(), managed.trim().to_string())
    }

    #[test]
    fn theme_block_removal_keeps_user_lines_inside_it() {
        let (legacy, managed) = generated_blocks();
        for block in [legacy, managed] {
            let content = format!(
                "local config = {{}}\n\n{block}\n\nconfig.font_size = 15\nconfig.keys = {{\n  {{ key = 'k' }},\n}}\n\nreturn config\n"
            );
            assert_eq!(
                strip_managed_theme_blocks(&content),
                (
                    "local config = {}\n\nconfig.font_size = 15\nconfig.keys = {\n  { key = 'k' },\n}\n\nreturn config\n"
                        .to_string(),
                    true
                )
            );
        }
    }

    #[test]
    fn theme_block_removal_keeps_the_end_of_user_code() {
        let (legacy, managed) = generated_blocks();
        for user in [
            "if wezterm.hostname() == 'laptop' then\n  config.font_size = 16\nend",
            "local function pick()\n  return 1\nend",
            "for _, key in ipairs(keys) do\n  add(key)\nend",
        ] {
            for block in [&legacy, &managed] {
                let content = format!("{block}\n{user}\nreturn config\n");
                let (updated, changed) = strip_managed_theme_blocks(&content);
                assert!(changed);
                assert_eq!(updated, format!("{user}\nreturn config\n"));
            }
        }
    }

    #[test]
    fn theme_block_keeps_the_table_a_user_line_builds_on() {
        let (legacy, managed) = generated_blocks();
        for block in [legacy, managed] {
            let content = format!("{block}\nconfig.colors.background = '#000000'\nreturn config\n");
            let (updated, changed) = strip_managed_theme_blocks(&content);
            assert!(changed);
            assert!(updated.starts_with("-- ===== Kaku Theme"), "{}", updated);
            assert!(updated.contains("config.colors = "), "{}", updated);
            assert!(updated.contains("config.colors.background = '#000000'"));
            assert!(!updated.contains("window_frame"), "{}", updated);
        }
        let edited = "-- ===== Kaku Theme =====\nconfig.colors = {\n  background = '#abcdef',\n}\nreturn config\n";
        let (updated, _) = strip_managed_theme_blocks(edited);
        assert!(updated.contains("config.colors = {\n  background = '#abcdef',\n}\nreturn config"));
    }
}
