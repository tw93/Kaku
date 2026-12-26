use std::time::Instant;
use termwiz::input::{KeyCode, KeyEvent, Modifiers, MouseButtons, MouseEvent};

use super::layout::{
    byte_pos_at_visual_col, char_to_byte_pos, cursor_at_visual_pos, layout_input, next_word_pos,
    prev_word_pos,
};
use super::markdown::segments_to_plain;
use super::render::format_tool_suffix;
use super::state::App;
use super::types::*;

pub(super) fn handle_key(key: &KeyEvent, app: &mut App) -> Action {
    // Picker mode: route to dedicated handler.
    if matches!(app.mode, AppMode::ResumePicker { .. }) {
        return handle_key_picker(key, app);
    }

    // Any key that isn't Cmd+C dismisses the current selection.
    let is_copy = matches!(
        (&key.key, key.modifiers),
        (KeyCode::Char('c') | KeyCode::Char('C'), Modifiers::SUPER)
    );
    if !is_copy && app.selection.is_some() {
        app.selection = None;
        app.selecting = false;
    }

    // Permission details own navigation until an explicit decision.
    if app.pending_approval.is_some() {
        match (&key.key, key.modifiers) {
            (KeyCode::Escape, _) => app.activate_control(ChatControl::Deny),
            // With a draft, Enter was meant to send it, not to allow a command.
            (KeyCode::Enter, Modifiers::NONE) if app.input.trim().is_empty() => {
                app.activate_control(ChatControl::Approve)
            }
            (KeyCode::Char('y' | 'Y'), Modifiers::CTRL) => {
                app.activate_control(ChatControl::Approve)
            }
            (KeyCode::UpArrow, _) => app.scroll_approval(true, 1),
            (KeyCode::DownArrow, _) => app.scroll_approval(false, 1),
            (KeyCode::PageUp, _) => app.scroll_approval(true, app.rows.saturating_sub(4).max(1)),
            (KeyCode::PageDown, _) => app.scroll_approval(false, app.rows.saturating_sub(4).max(1)),
            (KeyCode::Home, _) => app.approval_scroll = 0,
            (KeyCode::End, _) => app.scroll_approval(false, usize::MAX),
            // Someone still typing has not read the question: the text goes to
            // the draft, and Enter no longer allows it.
            (KeyCode::Char(c), Modifiers::NONE | Modifiers::SHIFT) if !c.is_control() => {
                let at = char_to_byte_pos(&app.input, app.input_cursor);
                app.input.insert(at, *c);
                app.input_cursor += 1;
            }
            (KeyCode::Backspace, Modifiers::SUPER)
            | (KeyCode::Char('u' | 'U'), Modifiers::CTRL) => {
                app.snapshot_input_for_undo();
                app.input.clear();
                app.input_cursor = 0;
            }
            (KeyCode::Backspace, Modifiers::ALT) | (KeyCode::Char('w' | 'W'), Modifiers::CTRL)
                if app.input_cursor > 0 =>
            {
                app.snapshot_input_for_undo();
                let target = prev_word_pos(&app.input, app.input_cursor);
                let from_byte = char_to_byte_pos(&app.input, target);
                let to_byte = char_to_byte_pos(&app.input, app.input_cursor);
                app.input.drain(from_byte..to_byte);
                app.input_cursor = target;
            }
            (KeyCode::Char('z' | 'Z'), Modifiers::SUPER) => {
                app.undo_input();
            }
            (KeyCode::Backspace, Modifiers::NONE) if app.input_cursor > 0 => {
                app.input_cursor -= 1;
                let at = char_to_byte_pos(&app.input, app.input_cursor);
                app.input.remove(at);
            }
            (KeyCode::LeftArrow, Modifiers::NONE) if app.input_cursor > 0 => {
                app.input_cursor -= 1;
            }
            (KeyCode::RightArrow, Modifiers::NONE)
                if app.input_cursor < app.input.chars().count() =>
            {
                app.input_cursor += 1;
            }
            _ => {}
        }
        return Action::Continue;
    }

    if app.input.is_empty() {
        if matches!((&key.key, key.modifiers), (KeyCode::Tab, Modifiers::NONE)) {
            let mut controls = super::layout::control_spans(&app.controls(), app.cols)
                .into_iter()
                .map(|(control, _, _)| control)
                .collect::<Vec<_>>();
            for (index, line) in app
                .display_lines()
                .iter()
                .enumerate()
                .skip(app.visible_start())
                .take(app.msg_area_height())
            {
                if let DisplayLine::CodeActions { can_insert, .. } = line {
                    controls.extend(
                        super::layout::control_spans(
                            &super::layout::code_controls(index, *can_insert),
                            app.cols,
                        )
                        .into_iter()
                        .map(|(control, _, _)| control),
                    );
                }
            }
            if !controls.is_empty() {
                let next = app
                    .focused_control
                    .and_then(|focused| controls.iter().position(|c| *c == focused))
                    .map(|i| (i + 1) % controls.len())
                    .unwrap_or(0);
                app.focused_control = Some(controls[next]);
            }
            return Action::Continue;
        }
        if matches!((&key.key, key.modifiers), (KeyCode::Enter, Modifiers::NONE)) {
            if let Some(control) = app.focused_control.take() {
                app.activate_control(control);
                return Action::Continue;
            }
        }
    }
    app.focused_control = None;

    let slash_options = if app.is_streaming {
        Vec::new()
    } else {
        app.slash_picker_options()
    };
    let picker_options = if app.is_streaming {
        Vec::new()
    } else {
        app.attachment_picker_options()
    };
    let picker_exact_match = app
        .current_attachment_query()
        .is_some_and(|(_, _, token)| picker_options.iter().any(|option| option.label == token));

    match (&key.key, key.modifiers) {
        // Escape / Ctrl+C: if streaming, first press cancels; second press exits.
        (KeyCode::Escape, _) | (KeyCode::Char('c' | 'C'), Modifiers::CTRL) => {
            if app.is_streaming || !app.grapheme_queue.is_empty() {
                app.cancel_stream();
                Action::Continue
            } else {
                Action::Quit
            }
        }

        // Submit: built-in control commands execute immediately. Waza commands
        // only complete the command and leave the cursor ready for arguments.
        (KeyCode::Enter, Modifiers::NONE) if !slash_options.is_empty() => {
            let submits_immediately = app
                .selected_slash_command()
                .is_some_and(super::state::slash_command_submits_immediately);
            app.accept_slash_picker();
            if submits_immediately {
                app.submit();
            }
            Action::Continue
        }
        (KeyCode::Enter, Modifiers::NONE) if !picker_options.is_empty() && !picker_exact_match => {
            app.accept_attachment_picker();
            Action::Continue
        }
        (KeyCode::Enter, Modifiers::NONE) if !app.is_streaming => {
            app.submit();
            Action::Continue
        }
        // Streaming + non-empty input: interrupt current stream and submit immediately.
        (KeyCode::Enter, Modifiers::NONE) => {
            if !app.input.trim().is_empty() {
                app.cancel_stream();
                if let Some(last) = app
                    .messages
                    .iter_mut()
                    .rev()
                    .find(|m| !m.is_tool() && !m.complete)
                {
                    last.complete = true;
                }
                app.scroll_offset = 0;
                app.submit();
            } else if app.scroll_offset > 0 {
                app.scroll_offset = 0;
            }
            Action::Continue
        }
        // Shift+Enter inserts a literal newline so the user can compose
        // multi-line prompts without submitting.
        (KeyCode::Enter, Modifiers::SHIFT) => {
            app.snapshot_input_for_undo();
            let byte_pos = char_to_byte_pos(&app.input, app.input_cursor);
            app.input.insert(byte_pos, '\n');
            app.input_cursor += 1;
            app.attachment_picker_index = 0;
            Action::Continue
        }
        (KeyCode::Enter, _) => Action::Continue,

        // Cmd+Backspace: clear the entire input line (macOS-native shortcut).
        (KeyCode::Backspace, Modifiers::SUPER) => {
            app.snapshot_input_for_undo();
            app.input.clear();
            app.input_cursor = 0;
            app.attachment_picker_index = 0;
            Action::Continue
        }

        // Option+Backspace / Ctrl+W: delete the previous word.
        (KeyCode::Backspace, Modifiers::ALT) | (KeyCode::Char('w' | 'W'), Modifiers::CTRL) => {
            if app.input_cursor > 0 {
                app.snapshot_input_for_undo();
                let target = prev_word_pos(&app.input, app.input_cursor);
                let from_byte = char_to_byte_pos(&app.input, target);
                let to_byte = char_to_byte_pos(&app.input, app.input_cursor);
                app.input.drain(from_byte..to_byte);
                app.input_cursor = target;
                app.attachment_picker_index = 0;
            }
            Action::Continue
        }

        // Forward Delete
        (KeyCode::Delete, _) => {
            let len = app.input.chars().count();
            if app.input_cursor < len {
                let byte_pos = char_to_byte_pos(&app.input, app.input_cursor);
                let next_pos = char_to_byte_pos(&app.input, app.input_cursor + 1);
                app.input.drain(byte_pos..next_pos);
                app.attachment_picker_index = 0;
            }
            Action::Continue
        }

        // Backspace
        (KeyCode::Backspace, _) => {
            if app.input_cursor > 0 {
                let byte_pos = char_to_byte_pos(&app.input, app.input_cursor - 1);
                let next_pos = char_to_byte_pos(&app.input, app.input_cursor);
                app.input.drain(byte_pos..next_pos);
                app.input_cursor -= 1;
                app.attachment_picker_index = 0;
            }
            Action::Continue
        }

        // Clear line
        (KeyCode::Char('u' | 'U'), Modifiers::CTRL) => {
            app.snapshot_input_for_undo();
            app.input.clear();
            app.input_cursor = 0;
            app.attachment_picker_index = 0;
            Action::Continue
        }

        // Kill from cursor to end of current line (readline Ctrl+K).
        (KeyCode::Char('k' | 'K'), Modifiers::CTRL) => {
            let byte_pos = char_to_byte_pos(&app.input, app.input_cursor);
            if byte_pos < app.input.len() {
                app.snapshot_input_for_undo();
                let line_end = app.input[byte_pos..]
                    .find('\n')
                    .map(|rel| {
                        if rel == 0 {
                            byte_pos + 1
                        } else {
                            byte_pos + rel
                        }
                    })
                    .unwrap_or(app.input.len());
                app.input.drain(byte_pos..line_end);
                app.attachment_picker_index = 0;
            }
            Action::Continue
        }

        // Toggle thinking/reasoning content visibility (Ctrl+O, matching Claude Code).
        (KeyCode::Char('o' | 'O'), Modifiers::CTRL) => {
            app.show_thinking = !app.show_thinking;
            app.display_lines_dirty = true;
            Action::Continue
        }

        // Undo the last destructive input edit (macOS-native Cmd+Z).
        (KeyCode::Char('z'), Modifiers::SUPER) | (KeyCode::Char('Z'), Modifiers::SUPER) => {
            app.undo_input();
            Action::Continue
        }

        // Jump to start/end of line (readline standard)
        (KeyCode::Char('a' | 'A'), Modifiers::CTRL) => {
            app.input_cursor = 0;
            app.attachment_picker_index = 0;
            Action::Continue
        }
        (KeyCode::Char('e' | 'E'), Modifiers::CTRL) => {
            app.input_cursor = app.input.chars().count();
            app.attachment_picker_index = 0;
            Action::Continue
        }

        // Cmd+W: close the AI chat overlay (restores normal window close behavior).
        (KeyCode::Char('w'), Modifiers::SUPER) | (KeyCode::Char('W'), Modifiers::SUPER) => {
            Action::Quit
        }

        // Copy selection to clipboard (Cmd+C on macOS)
        (KeyCode::Char('c'), Modifiers::SUPER) | (KeyCode::Char('C'), Modifiers::SUPER) => {
            if let Some(text) = extract_selection_text(app) {
                if !text.is_empty() {
                    copy_to_clipboard(&text);
                    app.model_status_flash = Some(("copied".to_string(), Instant::now()));
                }
            }
            Action::Continue
        }

        // Scroll up/down in message history
        (KeyCode::UpArrow, _) if !slash_options.is_empty() => {
            app.move_slash_picker(-1);
            Action::Continue
        }
        (KeyCode::DownArrow, _) if !slash_options.is_empty() => {
            app.move_slash_picker(1);
            Action::Continue
        }
        (KeyCode::UpArrow, _) if !picker_options.is_empty() => {
            app.move_attachment_picker(-1);
            Action::Continue
        }
        (KeyCode::DownArrow, _) if !picker_options.is_empty() => {
            app.move_attachment_picker(1);
            Action::Continue
        }
        (KeyCode::UpArrow, Modifiers::NONE) => {
            let prompt = app.current_input_prompt();
            let width = app.input_wrap_width();
            let layout = layout_input(&prompt, &app.input, app.input_cursor, width);
            if layout.rows.len() > 1 && layout.cursor_row > 0 {
                app.input_cursor = cursor_at_visual_pos(
                    &prompt,
                    &app.input,
                    width,
                    layout.cursor_row - 1,
                    layout.cursor_col,
                );
                app.attachment_picker_index = 0;
            } else {
                let total = app.display_lines().len();
                let max_offset = total.saturating_sub(app.msg_area_height());
                app.scroll_offset = app.scroll_offset.saturating_add(3).min(max_offset);
            }
            Action::Continue
        }
        (KeyCode::UpArrow, _) | (KeyCode::PageUp, _) => {
            let total = app.display_lines().len();
            let max_offset = total.saturating_sub(app.msg_area_height());
            let amount = if key.key == KeyCode::PageUp {
                app.msg_area_height().max(1)
            } else {
                3
            };
            app.scroll_offset = app.scroll_offset.saturating_add(amount).min(max_offset);
            Action::Continue
        }
        (KeyCode::DownArrow, Modifiers::NONE) => {
            let prompt = app.current_input_prompt();
            let width = app.input_wrap_width();
            let layout = layout_input(&prompt, &app.input, app.input_cursor, width);
            if layout.rows.len() > 1 && layout.cursor_row + 1 < layout.rows.len() {
                app.input_cursor = cursor_at_visual_pos(
                    &prompt,
                    &app.input,
                    width,
                    layout.cursor_row + 1,
                    layout.cursor_col,
                );
                app.attachment_picker_index = 0;
            } else {
                app.scroll_offset = app.scroll_offset.saturating_sub(3);
            }
            Action::Continue
        }
        (KeyCode::DownArrow, _) | (KeyCode::PageDown, _) => {
            let amount = if key.key == KeyCode::PageDown {
                app.msg_area_height().max(1)
            } else {
                3
            };
            app.scroll_offset = app.scroll_offset.saturating_sub(amount);
            Action::Continue
        }

        // Cmd+Left / Cmd+Right: jump to start / end of input.
        (KeyCode::LeftArrow, Modifiers::SUPER) => {
            app.input_cursor = 0;
            app.attachment_picker_index = 0;
            Action::Continue
        }
        (KeyCode::RightArrow, Modifiers::SUPER) => {
            app.input_cursor = app.input.chars().count();
            app.attachment_picker_index = 0;
            Action::Continue
        }

        // Option+Left / Option+Right: jump by word.
        (KeyCode::LeftArrow, Modifiers::ALT) => {
            app.input_cursor = prev_word_pos(&app.input, app.input_cursor);
            app.attachment_picker_index = 0;
            Action::Continue
        }
        (KeyCode::RightArrow, Modifiers::ALT) => {
            app.input_cursor = next_word_pos(&app.input, app.input_cursor);
            app.attachment_picker_index = 0;
            Action::Continue
        }

        // Left / Right cursor movement
        (KeyCode::LeftArrow, _) => {
            if app.input_cursor > 0 {
                app.input_cursor -= 1;
            }
            app.attachment_picker_index = 0;
            Action::Continue
        }
        (KeyCode::RightArrow, _) => {
            let len = app.input.chars().count();
            if app.input_cursor < len {
                app.input_cursor += 1;
            }
            app.attachment_picker_index = 0;
            Action::Continue
        }

        (KeyCode::Tab, Modifiers::NONE) | (KeyCode::Char('\t'), Modifiers::NONE)
            if !slash_options.is_empty() =>
        {
            app.accept_slash_picker();
            Action::Continue
        }
        (KeyCode::Tab, Modifiers::NONE) | (KeyCode::Char('\t'), Modifiers::NONE)
            if !picker_options.is_empty() =>
        {
            app.accept_attachment_picker();
            Action::Continue
        }

        // Shift+Tab: rotate through available chat models.
        // macOS rewrites Shift+Tab to KeyCode::Tab + Modifiers::SHIFT (window.rs:4168).
        (KeyCode::Tab, Modifiers::SHIFT) | (KeyCode::Char('\t'), Modifiers::SHIFT) => {
            if !app.is_streaming {
                match &app.model_fetch {
                    ModelFetch::Loading => {
                        // Fetch in progress; indicate visually.
                        app.model_status_flash =
                            Some(("loading models…".to_string(), Instant::now()));
                    }
                    ModelFetch::Failed(e) => {
                        let msg = format!("fetch failed: {}", e);
                        app.model_status_flash = Some((msg, Instant::now()));
                    }
                    ModelFetch::Loaded => {
                        let n = app.available_models.len();
                        if n > 1 {
                            // Cycle so the user can keep pressing Shift+Tab past
                            // the last model and wrap back to the first.
                            app.model_index = (app.model_index + 1) % n;
                            // Persist the selection so it survives overlay close/reopen.
                            let model = app.current_model();
                            if let Err(e) = crate::ai_state::save_last_model(&model) {
                                log::warn!("Failed to save model selection: {e}");
                            }
                        }
                    }
                }
            }
            Action::Continue
        }

        // Regular character input (skip control characters like \t handled above).
        // Allowed during streaming so the user can stage the next message.
        (KeyCode::Char(c), Modifiers::NONE) | (KeyCode::Char(c), Modifiers::SHIFT)
            if !c.is_control() =>
        {
            let byte_pos = char_to_byte_pos(&app.input, app.input_cursor);
            app.input.insert(byte_pos, *c);
            app.input_cursor += 1;
            app.input_clicked_this_stream = true;
            app.attachment_picker_index = 0;
            Action::Continue
        }

        _ => Action::Continue,
    }
}

fn handle_key_picker(key: &KeyEvent, app: &mut App) -> Action {
    let (items, cursor) = match &app.mode {
        AppMode::ResumePicker { items, cursor } => (items.clone(), *cursor),
        _ => return Action::Continue,
    };

    match (&key.key, key.modifiers) {
        (KeyCode::Escape, _) => {
            app.mode = AppMode::Chat;
            Action::Continue
        }
        (KeyCode::UpArrow, _) => {
            if cursor > 0 {
                app.mode = AppMode::ResumePicker {
                    items,
                    cursor: cursor - 1,
                };
            }
            Action::Continue
        }
        (KeyCode::DownArrow, _) => {
            if cursor + 1 < items.len() {
                app.mode = AppMode::ResumePicker {
                    items,
                    cursor: cursor + 1,
                };
            }
            Action::Continue
        }
        (KeyCode::Enter, _) => {
            app.load_conversation_from_picker(cursor);
            Action::Continue
        }
        _ => Action::Continue,
    }
}

pub(super) fn handle_mouse(event: &MouseEvent, app: &mut App) {
    if event.mouse_buttons != MouseButtons::NONE {
        app.focused_control = None;
    }
    if event.mouse_buttons.contains(MouseButtons::VERT_WHEEL) {
        let up = event.mouse_buttons.contains(MouseButtons::WHEEL_POSITIVE);
        if app.pending_approval.is_some() {
            app.scroll_approval(up, 2);
            return;
        }
        if let AppMode::ResumePicker { items, cursor } = &mut app.mode {
            *cursor = if up {
                cursor.saturating_sub(1)
            } else {
                (*cursor + 1).min(items.len().saturating_sub(1))
            };
            return;
        }
        if up {
            let max_offset = app
                .display_lines()
                .len()
                .saturating_sub(app.msg_area_height());
            app.scroll_offset = app.scroll_offset.saturating_add(2).min(max_offset);
        } else {
            app.scroll_offset = app.scroll_offset.saturating_sub(2);
        }
        return;
    }

    let pressed = event.mouse_buttons.contains(MouseButtons::LEFT);
    let control = control_at(app, event.x as usize, event.y as usize);
    if pressed && !app.left_was_pressed {
        app.pressed_control = control;
    }
    if !pressed && app.left_was_pressed {
        if let Some(origin) = app.pressed_control.take() {
            app.left_was_pressed = false;
            if control == Some(origin) {
                app.activate_control(origin);
            }
            return;
        }
    }
    if app.pressed_control.is_some()
        || app.pending_approval.is_some()
        || matches!(app.mode, AppMode::ResumePicker { .. })
    {
        app.left_was_pressed = pressed;
        return;
    }

    // Mouse selection: row 0 is the top border, rows 1..msg_row_end are the
    // message area. The input box can span multiple rows now, so msg_row_end
    // tracks the separator row (which floats up as input grows).
    let msg_row_start = 1usize; // first message row (0 is top border)
    let msg_row_end = 1 + app.msg_area_height(); // exclusive

    let mx = event.x as usize;
    let my = event.y as usize;
    let in_msg_area = my >= msg_row_start && my < msg_row_end;

    // Convert absolute mouse row to display-line index accounting for scroll.
    // Pre-compute the values the closure needs so we avoid a long-lived borrow.
    let visible_start = app.visible_start();
    let to_line_idx = |row: usize| visible_start + row.saturating_sub(msg_row_start);

    // termwiz maps both Button1Press and Button1Drag to MouseButtons::LEFT, so
    // we cannot distinguish press from drag by checking the current event alone.
    // Track the previous frame's state and act on the edge transition instead.
    let is_pressed = event.mouse_buttons.contains(MouseButtons::LEFT);
    let was_pressed = app.left_was_pressed;
    app.left_was_pressed = is_pressed;

    // Input box spans rows [input_top .. bot_row); used to detect clicks
    // anywhere in the (possibly multi-row) input area.
    let input_top = app.input_box_top();
    let bot_row = app.rows.saturating_sub(1);

    match (was_pressed, is_pressed) {
        (false, true) => {
            // Press edge: start a new potential selection, clear the old one.
            app.selection = None;
            app.selecting = false;
            app.drag_origin = if in_msg_area {
                Some((to_line_idx(my), mx))
            } else {
                None
            };
            // A click anywhere on the input box places the caret at the clicked
            // visual cell (and during streaming reveals the cursor so the user
            // can stage the next message).
            if my >= input_top && my < bot_row {
                if app.is_streaming {
                    app.input_clicked_this_stream = true;
                }
                let input_text_top = app.input_text_top();
                let input_visible_h = app.input_visible_rows();
                let prompt = app.current_input_prompt();
                let width = app.input_wrap_width();
                let layout = layout_input(&prompt, &app.input, app.input_cursor, width);
                let total_rows = layout.rows.len();
                let scroll = if total_rows > input_visible_h {
                    layout
                        .cursor_row
                        .saturating_sub(input_visible_h.saturating_sub(1))
                        .min(total_rows - input_visible_h)
                } else {
                    0
                };
                let rel_row = if my < input_text_top {
                    0
                } else if my >= input_text_top + input_visible_h {
                    input_visible_h.saturating_sub(1)
                } else {
                    my - input_text_top
                };
                app.input_cursor = cursor_at_visual_pos(
                    &prompt,
                    &app.input,
                    width,
                    scroll + rel_row,
                    mx.saturating_sub(1),
                );
                app.attachment_picker_index = 0;
            }
        }
        (true, true) => {
            // Drag: extend the selection if the cursor has actually moved from the anchor.
            if let Some((orig_row, orig_col)) = app.drag_origin {
                if in_msg_area {
                    let line_idx = to_line_idx(my);
                    if app.selecting {
                        if let Some(ref mut sel) = app.selection {
                            sel.2 = line_idx;
                            sel.3 = mx;
                        }
                    } else if line_idx != orig_row || mx != orig_col {
                        app.selection = Some((orig_row, orig_col, line_idx, mx));
                        app.selecting = true;
                    }
                }
            }
        }
        (true, false) => {
            // Release edge: finalize the selection and auto-copy to clipboard.
            // Require at least 5 chars OR multi-word to avoid clobbering clipboard
            // on accidental single-character selections.
            app.selecting = false;
            if app.selection.is_some() {
                if let Some(text) = extract_selection_text(app) {
                    let chars = text.chars().count();
                    let multi_word = text.split_whitespace().count() >= 2;
                    if chars >= 5 || multi_word {
                        copy_to_clipboard(&text);
                        app.model_status_flash = Some(("copied".to_string(), Instant::now()));
                    }
                }
            }
        }
        (false, false) => {}
    }
}

/// Extract the text covered by the current selection, if any.
fn extract_selection_text(app: &App) -> Option<String> {
    let (mut r0, mut c0, mut r1, mut c1) = app.selection?;

    // Normalize so r0 <= r1
    if r0 > r1 || (r0 == r1 && c0 > c1) {
        std::mem::swap(&mut r0, &mut r1);
        std::mem::swap(&mut c0, &mut c1);
    }

    let lines = app.display_lines();
    if r0 >= lines.len() {
        return None;
    }
    let r1 = r1.min(lines.len().saturating_sub(1));

    let mut result = String::new();
    for (i, line) in lines.iter().enumerate().skip(r0).take(r1 - r0 + 1) {
        // Reconstruct the exact string render() places on this row so that
        // selection column math stays consistent with what the user sees.
        // Returns (rendered_string, render_prefix) so the prefix can be stripped on copy.
        let (rendered, render_prefix): (String, &str) = match line {
            DisplayLine::Header {
                role: Role::User, ..
            } => ("  You".into(), "  "),
            DisplayLine::Header {
                role: Role::Assistant,
                tools,
            } => {
                let mut s = "  AI".to_string();
                s.push_str(&format_tool_suffix(tools, "●"));
                (s, "  ")
            }
            DisplayLine::AttachmentSummary { labels } => {
                (format!("  Attached: {}", labels.join(" ")), "  ")
            }
            DisplayLine::Text {
                segments,
                role,
                block,
            } => {
                let indent = match (role, block) {
                    (Role::Assistant, BlockStyle::Quote) => "  │ ",
                    (Role::Assistant, BlockStyle::ListContinuation) => "    ",
                    _ => "  ",
                };
                (format!("{}{}", indent, segments_to_plain(segments)), indent)
            }
            DisplayLine::CodeActions { .. } => (String::new(), ""),
            DisplayLine::LoadingDot => (String::new(), ""),
            DisplayLine::ThinkingHeader { .. } => (String::new(), ""),
            DisplayLine::Blank => (String::new(), ""),
        };

        let total_w = termwiz::cell::unicode_column_width(&rendered, None);
        // Terminal col → content col (col 0 is the left border │, col 1 is first content col).
        let sc = if i == r0 { c0.saturating_sub(1) } else { 0 };
        let ec = if i == r1 {
            c1.saturating_sub(1)
        } else {
            total_w
        };

        let sc_byte = byte_pos_at_visual_col(&rendered, sc);
        let ec_byte = byte_pos_at_visual_col(&rendered, ec).min(rendered.len());
        let slice = &rendered[sc_byte..ec_byte];
        // Strip only the exact render prefix (not all leading spaces) so that
        // code indentation beyond the prefix is preserved on copy.
        result.push_str(slice.strip_prefix(render_prefix).unwrap_or(slice));
        if i < r1 {
            result.push('\n');
        }
    }
    Some(result)
}

/// Copy text to the system clipboard via pbcopy (macOS).
/// Spawns a detached thread so the chat thread is never blocked by IPC.
pub(super) fn copy_to_clipboard(text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let text = text.to_string();
    crate::thread_util::spawn_with_pool(move || {
        let mut child = match Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
            Ok(c) => c,
            Err(e) => {
                log::warn!("Failed to spawn pbcopy: {e}");
                return;
            }
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        // stdin drop closes the pipe; pbcopy exits naturally.
        let _ = child.wait();
    });
}

fn control_at(app: &App, x: usize, y: usize) -> Option<ChatControl> {
    use super::layout::{code_controls, control_spans};
    if app.pending_approval.is_some() {
        return (app.cols >= 20 && app.rows >= 6 && y == app.rows - 2)
            .then(|| {
                control_spans(&app.controls(), app.cols)
                    .into_iter()
                    .find(|(_, _, range)| range.contains(&x))
                    .map(|(control, _, _)| control)
            })
            .flatten();
    }
    if let AppMode::ResumePicker { items, cursor } = &app.mode {
        let height = app.resume_picker_height();
        let start = cursor.saturating_sub(height.saturating_sub(1));
        let index = start + y.saturating_sub(1);
        return (y >= 1 && y <= height && index < items.len())
            .then_some(ChatControl::Resume(index));
    }
    let sep_row = app.controls_row();
    if y == sep_row {
        return control_spans(&app.controls(), app.cols)
            .into_iter()
            .find(|(_, _, range)| range.contains(&x))
            .map(|(control, _, _)| control);
    }
    let picker_h = app.picker_height();
    if picker_h > 0 && y >= sep_row.saturating_sub(picker_h) && y < sep_row {
        let options = app
            .slash_picker_options()
            .len()
            .max(app.attachment_picker_options().len());
        let first = app
            .attachment_picker_index
            .saturating_sub(picker_h.saturating_sub(1));
        let index = first + y - (sep_row - picker_h);
        return (index < options).then_some(ChatControl::Pick(index));
    }
    if y >= 1 && y <= app.msg_area_height() {
        let index = app.visible_start() + y - 1;
        if let Some(DisplayLine::CodeActions { can_insert, .. }) = app.display_lines().get(index) {
            return control_spans(&code_controls(index, *can_insert), app.cols)
                .into_iter()
                .find(|(_, _, range)| range.contains(&x))
                .map(|(control, _, _)| control);
        }
    }
    None
}
