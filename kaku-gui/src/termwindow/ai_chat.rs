use super::TermWindow;
use crate::overlay::start_overlay_pane;
use kaku::redact::redact_terminal_text;
use mux::pane::{CachePolicy, LogicalLine, Pane};
use std::ops::Range;
use std::sync::Arc;
use termwiz::surface::Line;
use wezterm_term::color::ColorPalette;
use wezterm_term::StableRowIndex;

const VISIBLE_CONTEXT_ROWS: StableRowIndex = 20;
const TAB_SNAPSHOT_ROWS: StableRowIndex = 120;
const TAB_SNAPSHOT_BYTE_LIMIT: usize = 12 * 1024;
const FAILED_COMMAND_HEAD_ROWS: StableRowIndex = 20;
const FAILED_COMMAND_TAIL_ROWS: StableRowIndex = 40;
const FAILED_COMMAND_OUTPUT_ROWS: StableRowIndex =
    FAILED_COMMAND_HEAD_ROWS + FAILED_COMMAND_TAIL_ROWS;

pub(super) fn toggle_overlay(term: &mut TermWindow, pane: &Arc<dyn Pane>) {
    let pane_id = pane.pane_id();
    if term.ai_chat_overlay_panes.contains_key(&pane_id) {
        term.cancel_overlay_for_pane(pane_id);
        return;
    }

    let context = build_terminal_context(term, pane);
    let (palette_tx, palette_rx) = std::sync::mpsc::channel();
    let (overlay, future) = start_overlay_pane(term, pane, move |pane_id, term| {
        crate::overlay::ai_chat::ai_chat_overlay(pane_id, term, context, palette_rx)
    });
    term.assign_overlay_for_pane(pane_id, overlay);
    term.ai_chat_overlay_panes.insert(pane_id, palette_tx);
    #[cfg(feature = "remote")]
    kaku_remote::set_ai_chat_open(pane_id.into(), true);

    // The AI chat overlay uses tighter bottom padding. Re-run layout so the
    // overlay pane gets the extra row(s) immediately.
    if let Some(window) = term.window.clone() {
        let dims = term.dimensions;
        term.apply_dimensions(&dims, None, &window, false);
    }

    promise::spawn::spawn(async move {
        if let Err(e) = future.await {
            log::error!("AI chat overlay error for pane {pane_id}: {e:#}");
        }
    })
    .detach();
}

fn build_terminal_context(
    term: &mut TermWindow,
    pane: &Arc<dyn Pane>,
) -> crate::overlay::ai_chat::TerminalContext {
    let colors = chat_palette(term.palette());
    let selected_text = redact_terminal_text(&term.selection_text(pane));
    snapshot_pane_context(pane, colors, selected_text)
}

pub(crate) fn snapshot_pane_context_by_id(
    pane_id: mux::pane::PaneId,
    colors: crate::overlay::ai_chat::ChatPalette,
    fallback_selected_text: String,
) -> Option<crate::overlay::ai_chat::TerminalContext> {
    let pane = mux::Mux::get().get_pane(pane_id)?;
    Some(snapshot_pane_context(&pane, colors, fallback_selected_text))
}

fn snapshot_pane_context(
    pane: &Arc<dyn Pane>,
    colors: crate::overlay::ai_chat::ChatPalette,
    selected_text: String,
) -> crate::overlay::ai_chat::TerminalContext {
    let dims = pane.get_dimensions();
    let viewport_bottom = dims.physical_top + dims.viewport_rows as StableRowIndex;
    let cursor_y = pane.get_cursor_position().y;

    let (vp_first, viewport_lines) = pane.get_lines(dims.physical_top..viewport_bottom);
    let visible_bottom = effective_visible_bottom(
        dims.physical_top,
        viewport_bottom,
        cursor_y,
        vp_first,
        &viewport_lines,
    );

    let visible_top = visible_bottom
        .saturating_sub(VISIBLE_CONTEXT_ROWS)
        .max(dims.scrollback_top);
    let visible_lines = if visible_bottom > visible_top {
        screen_texts(&pane.get_logical_lines(visible_top..visible_bottom))
    } else {
        Vec::new()
    };

    let command_bottom = visible_bottom.max(cursor_y + 1).max(dims.scrollback_top);
    let tab_top = command_bottom
        .saturating_sub(TAB_SNAPSHOT_ROWS)
        .max(dims.scrollback_top);
    let tab_snapshot = if command_bottom > tab_top {
        tab_snapshot_text(&screen_texts(
            &pane.get_logical_lines(tab_top..command_bottom),
        ))
    } else {
        String::new()
    };

    let local_hostname = crate::local_hostname::current();
    let (cwd, remote_host) = pane
        .get_current_working_dir(CachePolicy::AllowStale)
        .map(|u| split_cwd_url(&u, local_hostname.as_deref()))
        .unwrap_or_default();

    let last_exit_code = pane.get_last_command_status();
    let last_command_output = collect_failed_command_output(
        last_exit_code,
        pane.get_last_command_output_start(),
        command_bottom,
        |range| screen_texts(&pane.get_logical_lines(range)),
    );

    crate::overlay::ai_chat::TerminalContext {
        cwd,
        remote_host,
        visible_lines,
        tab_snapshot,
        selected_text,
        colors,
        panel_cols: dims.cols,
        panel_rows: dims.viewport_rows,
        last_exit_code,
        last_command_output,
    }
}

/// Anchor the bottom of the visible snapshot to actual content or the active
/// cursor rather than `physical_top + viewport_rows`, so tall or freshly cleared
/// windows do not feed 20 trailing blank rows into `Cmd+L` while alt-screen TUIs
/// whose cursor sits near row 0 still capture their bottom status rows.
fn effective_visible_bottom(
    physical_top: StableRowIndex,
    viewport_bottom: StableRowIndex,
    cursor_y: StableRowIndex,
    first_row: StableRowIndex,
    viewport_lines: &[Line],
) -> StableRowIndex {
    let last_nonblank_end = viewport_lines
        .iter()
        .rposition(|line| !line.as_str().trim().is_empty())
        .map(|idx| first_row + idx as StableRowIndex + 1);
    let cursor_in_viewport = (cursor_y >= physical_top && cursor_y < viewport_bottom)
        .then_some((cursor_y + 1).min(viewport_bottom));
    match (last_nonblank_end, cursor_in_viewport) {
        (Some(nb), Some(ce)) => nb.max(ce),
        (Some(nb), None) => nb,
        (None, Some(ce)) => ce,
        (None, None) => physical_top,
    }
}

/// Split an OSC 7 cwd URL into a path plus the remote host, if any.
///
/// OSC 7 emits `file://<hostname>/path`; a host that is neither empty,
/// `localhost`, nor this machine means the pane is inside an ssh (or other
/// remote) session and the path must not be treated as local. Hostnames must
/// match exactly after case and trailing-dot normalization; their first labels
/// are not unique identities.
fn split_cwd_url(url: &url::Url, local_host: Option<&str>) -> (String, Option<String>) {
    let path = url.path().to_string();
    let host = url.host_str().unwrap_or("");
    if url.scheme() != "file" {
        return (path, Some(host.to_string()));
    }
    if crate::local_hostname::is_local_file_host(url.host_str(), local_host) {
        return (path, None);
    }
    (path, Some(host.to_string()))
}

/// The text of each line with its secrets hidden, before any of it can reach a
/// model. Takes logical lines: a key wrapped over two rows is no key in either.
fn screen_texts(lines: &[LogicalLine]) -> Vec<String> {
    let text = lines
        .iter()
        .map(|line| line.logical.as_str().into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    redact_terminal_text(&text)
        .split('\n')
        .map(str::to_string)
        .collect()
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn tab_snapshot_text(lines: &[String]) -> String {
    let end = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |idx| idx + 1);
    let lines = &lines[..end];
    if lines.is_empty() {
        return String::new();
    }

    let mut collected: Vec<String> = Vec::new();
    let mut used_bytes = 0usize;

    for text in lines.iter().rev() {
        let sep = usize::from(!collected.is_empty());
        if used_bytes + sep + text.len() > TAB_SNAPSHOT_BYTE_LIMIT {
            if collected.is_empty() {
                let sliced = truncate_utf8_prefix(text, TAB_SNAPSHOT_BYTE_LIMIT);
                if !sliced.is_empty() {
                    collected.push(sliced.to_string());
                }
            }
            break;
        }
        used_bytes += sep + text.len();
        collected.push(text.clone());
    }

    collected.reverse();
    collected.join("\n")
}

fn failed_command_output_ranges(
    last_exit_code: Option<i32>,
    output_start: Option<StableRowIndex>,
    bottom: StableRowIndex,
) -> Option<(Range<StableRowIndex>, Option<Range<StableRowIndex>>)> {
    let code = last_exit_code?;
    if code == 0 {
        return None;
    }
    let output_start = output_start?;
    if bottom <= output_start {
        return None;
    }
    let total = bottom - output_start;
    if total <= FAILED_COMMAND_OUTPUT_ROWS {
        Some((output_start..bottom, None))
    } else {
        let head = output_start..(output_start + FAILED_COMMAND_HEAD_ROWS);
        let tail = (bottom - FAILED_COMMAND_TAIL_ROWS)..bottom;
        Some((head, Some(tail)))
    }
}

fn collect_failed_command_output(
    last_exit_code: Option<i32>,
    output_start: Option<StableRowIndex>,
    bottom: StableRowIndex,
    mut fetch: impl FnMut(Range<StableRowIndex>) -> Vec<String>,
) -> Option<Vec<String>> {
    let (head_range, tail_range) =
        failed_command_output_ranges(last_exit_code, output_start, bottom)?;
    let mut out = fetch(head_range.clone());
    if let Some(tail) = tail_range {
        let omitted = tail.start - head_range.end;
        out.push(format!("... ({omitted} lines omitted) ..."));
        out.extend(fetch(tail));
    }
    Some(out)
}

pub(super) fn chat_palette(pal: &ColorPalette) -> crate::overlay::ai_chat::ChatPalette {
    // colors.0 layout: 0-7 = ANSI, 8-15 = bright ANSI.
    // bright cyan (14) for accent, bright black (8) for border,
    // bright yellow (11) for user header.
    crate::overlay::ai_chat::ChatPalette {
        bg: pal.background,
        fg: pal.foreground,
        accent: pal.colors.0[14],
        border: pal.colors.0[8],
        user_header: pal.colors.0[11],
        user_text: pal.foreground,
        ai_text: pal.foreground,
        selection_fg: pal.selection_fg,
        selection_bg: pal.selection_bg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::cell::CellAttributes;
    use termwiz::surface::SEQ_ZERO;

    fn line(text: &str) -> Line {
        Line::from_text(text, &CellAttributes::default(), SEQ_ZERO, None)
    }

    #[test]
    fn tab_snapshot_keeps_newest_lines_and_slices_oversized_single_line() {
        let huge = format!("{}中文", "a".repeat(TAB_SNAPSHOT_BYTE_LIMIT));
        let lines = vec!["older".to_string(), huge.to_string()];
        let snap = tab_snapshot_text(&lines);
        assert!(snap.len() <= TAB_SNAPSHOT_BYTE_LIMIT);
        assert!(!snap.is_empty());

        let many = vec![
            "old".repeat(5000).to_string(),
            "recent command".to_string(),
            "error: latest failure".to_string(),
            "   ".to_string(),
        ];
        assert_eq!(
            tab_snapshot_text(&many),
            "recent command\nerror: latest failure"
        );
    }

    #[test]
    fn tab_snapshot_joins_lines_until_limit() {
        let lines = vec!["one".to_string(), "two".to_string()];

        assert_eq!(tab_snapshot_text(&lines), "one\ntwo");
    }

    /// The chat sent the screen as it was, so a key printed by `cat .env`
    /// reached the model, and masking row by row would miss a wrapped one.
    #[test]
    fn screen_text_hides_secrets_across_wrapped_rows() {
        let mut key = line("OPENAI_API_KEY=sk-proj-abcdefghijkl");
        key.set_last_cell_was_wrapped(true, SEQ_ZERO);
        let rest = line("mnopqrstuvwx");
        let mut logical = key.clone();
        logical.append_line(rest.clone(), SEQ_ZERO);
        let texts = screen_texts(&[
            LogicalLine {
                physical_lines: vec![key, rest],
                logical,
                first_row: 0,
            },
            LogicalLine {
                physical_lines: vec![line("error: boom")],
                logical: line("error: boom"),
                first_row: 2,
            },
        ]);
        assert_eq!(texts, ["OPENAI_API_KEY=<redacted>", "error: boom"]);
    }

    #[test]
    fn effective_visible_bottom_anchors_above_trailing_blank_viewport_rows() {
        let viewport = vec![
            line("$ cargo check"),
            line("error: boom"),
            line("$ "),
            line(""),
            line(""),
        ];
        assert_eq!(effective_visible_bottom(0, 40, 2, 0, &viewport), 3);
        // Full-screen TUI with cursor parked at row 0 still captures bottom status bar.
        let tui = vec![line("top"), line(""), line("status bar")];
        assert_eq!(effective_visible_bottom(0, 3, 0, 0, &tui), 3);
    }

    #[test]
    fn failed_command_output_requires_nonzero_status() {
        assert_eq!(failed_command_output_ranges(Some(0), Some(10), 40), None);
        assert_eq!(failed_command_output_ranges(None, Some(10), 40), None);
        assert_eq!(failed_command_output_ranges(Some(1), None, 40), None);
    }

    #[test]
    fn failed_command_output_keeps_head_and_tail_for_long_failures() {
        assert_eq!(
            failed_command_output_ranges(Some(1), Some(10), 200),
            Some((10..30, Some(160..200)))
        );
        assert_eq!(
            failed_command_output_ranges(Some(1), Some(10), 40),
            Some((10..40, None))
        );
        let collected = collect_failed_command_output(Some(1), Some(0), 100, |range| {
            range.map(|i| format!("L{i}")).collect()
        })
        .unwrap();
        assert_eq!(collected.first().map(String::as_str), Some("L0"));
        assert!(collected.iter().any(|l| l.contains("40 lines omitted")));
        assert_eq!(collected.last().map(String::as_str), Some("L99"));
    }

    #[test]
    fn failed_command_output_keeps_empty_ranges_out() {
        assert_eq!(failed_command_output_ranges(Some(1), Some(20), 20), None);
    }

    fn cwd(url: &str, local: &str) -> (String, Option<String>) {
        split_cwd_url(&url::Url::parse(url).unwrap(), Some(local))
    }

    #[test]
    fn local_cwd_urls_have_no_remote_host() {
        assert_eq!(cwd("file:///Users/a", "mac"), ("/Users/a".into(), None));
        assert_eq!(
            cwd("file://localhost/Users/a", "mac"),
            ("/Users/a".into(), None)
        );
        assert_eq!(
            cwd("file://MAC.LOCAL./Users/a", "mac.local"),
            ("/Users/a".into(), None)
        );
    }

    #[test]
    fn remote_cwd_urls_report_the_host() {
        assert_eq!(
            cwd("file://server/home/u", "mac.local"),
            ("/home/u".into(), Some("server".into()))
        );
        assert_eq!(
            cwd("file://build.corp.example/srv", "mac"),
            ("/srv".into(), Some("build.corp.example".into()))
        );
        assert_eq!(
            cwd("file://mac/home/u", "mac.local"),
            ("/home/u".into(), Some("mac".into()))
        );
        assert_eq!(
            cwd("file://mac.corp.example/srv", "mac.local"),
            ("/srv".into(), Some("mac.corp.example".into()))
        );
    }

    #[test]
    fn non_file_scheme_is_treated_as_remote() {
        let (_, host) = cwd("ftp://server/pub", "server");
        assert_eq!(host, Some("server".into()));
    }
}
