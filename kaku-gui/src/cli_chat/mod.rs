//! Standalone CLI renderer for the `k` command.
//!
//! Interactive mode uses an alternate-screen TUI via termwiz UnixTerminal.
//! One-shot mode streams tokens directly to stdout (pipe-friendly).

use crate::ai_chat_engine::{Engine, StreamMsg};
use crate::ai_conversations;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::caps::Capabilities;
use termwiz::cell::{unicode_column_width, CellAttributes};
use termwiz::color::{AnsiColor, ColorAttribute};
use termwiz::input::{InputEvent, KeyCode, KeyEvent, Modifiers};
use termwiz::surface::{Change, CursorVisibility, Position};
use termwiz::terminal::Terminal;
use unicode_segmentation::UnicodeSegmentation;

mod entry;
pub use entry::k_main;

// ── Entry point ───────────────────────────────────────────────────────────────

pub struct CliArgs {
    /// If Some, run a single one-shot query then exit.
    pub prompt: Option<String>,
    /// Force a new conversation even when a cwd mapping exists.
    pub new: bool,
    /// List recent conversations and optionally resume by ID.
    pub resume: Option<Option<String>>,
}

/// Main entry point for the `k` binary.
pub fn run(args: CliArgs) -> anyhow::Result<()> {
    // When running inside a Kaku pane with no extra args, trigger the Cmd+L
    // overlay directly via OSC 1337 SetUserVar and exit. This gives the exact
    // same experience as pressing Cmd+L from the keyboard.
    let inside_kaku = std::env::var_os("KAKU_UNIX_SOCKET").is_some();
    if inside_kaku && args.prompt.is_none() && !args.new && args.resume.is_none() {
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine as _;
        // The receiving terminal suppresses SetUserVar alerts when the decoded
        // value matches the previous one, so each invocation needs a unique
        // payload to re-trigger the overlay after the user closed it.
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let control_value = crate::inline_ai_control::encode_control_value(
            "kaku_open_ai_chat",
            &nonce.to_string(),
        )?;
        let encoded = STANDARD.encode(control_value);
        print!("\x1b]1337;SetUserVar=kaku_open_ai_chat={}\x07", encoded);
        let _ = std::io::stdout().flush();
        return Ok(());
    }

    // Load assistant config.
    let cfg = crate::ai_client::AssistantConfig::load()?;
    // Listing conversations sends nothing. Everything else stops here, before
    // a question that cannot be answered is saved to the conversation.
    if !matches!(args.resume, Some(None)) {
        if let Some(problem) = cfg.setup_problem() {
            anyhow::bail!("{}. Run `kaku ai` to set it up.", problem);
        }
    }
    let model = cfg.chat_model.clone();
    let client = crate::ai_client::AiClient::new(cfg);

    // Handle --resume: list or switch.
    if let Some(resume_arg) = args.resume {
        let convs = ai_conversations::load_index();
        if convs.is_empty() {
            eprintln!("No conversations found.");
            return Ok(());
        }
        if let Some(id) = resume_arg {
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let open = ai_conversations::OpenConversation::claim(&id)
                .ok_or_else(|| anyhow::anyhow!("that conversation is open in another chat"))?;
            let messages = ai_conversations::switch_active(&id)?;
            let mut engine = Engine::new(cwd.clone(), client, model, (open, messages));
            let _ = ai_conversations::write_cwd_index(&cwd, &id);
            let result = run_repl(&mut engine);
            crate::ai_tools::cleanup_spill_files();
            return result;
        } else {
            print_recent_conversations();
            return Ok(());
        }
    }

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Resolve or create a conversation for this cwd.
    let conversation = if args.new {
        let open = ai_conversations::open_new()?;
        let _ = ai_conversations::write_cwd_index(&cwd, &open);
        (open, vec![])
    } else {
        ai_conversations::open_for_cwd(&cwd)?
    };

    let mut engine = Engine::new(cwd, client, model, conversation);

    let result = if let Some(prompt) = args.prompt {
        // One-shot mode: stream tokens to stdout (pipe-friendly).
        run_one_shot(&mut engine, prompt)
    } else {
        // Interactive TUI.
        run_repl(&mut engine)
    };

    crate::ai_tools::cleanup_spill_files();
    result
}

// ── One-shot (pipe-friendly) ──────────────────────────────────────────────────

/// How long `k "..."` may stay after its answer to save the title and memory.
const POST_ROUND_WAIT: Duration = Duration::from_secs(10);

fn run_one_shot(engine: &mut Engine, prompt: String) -> anyhow::Result<()> {
    let interrupted = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&interrupted))?;
    let rx = engine.submit(prompt);
    let turn = stream_one_shot(rx, libc::STDIN_FILENO, &interrupted);
    if turn.outcome.is_err() {
        engine.cancel_and_wait();
    }

    if !turn.assistant.is_empty() || !turn.responses_items.is_empty() {
        engine.record_assistant_with_state(turn.assistant, turn.reasoning, turn.responses_items);
        if turn.outcome.is_ok() {
            // Not `Engine::spawn_post_round_tasks`: its thread would die with
            // this process, which exits as soon as this function returns.
            let client = engine.client.clone();
            let messages = engine.messages.clone();
            let active_id = engine.active_id.to_string();
            run_bounded(POST_ROUND_WAIT, &interrupted, move || {
                if let Ok(summary) = crate::ai_chat_engine::generate_summary(&client, &messages) {
                    let _ = ai_conversations::update_summary(&active_id, &summary);
                }
                crate::ai_chat_engine::maybe_extract_memories(&client, &messages);
            });
        }
    }

    turn.outcome
}

/// Run `task` on a worker thread and wait for it, but no longer than `limit` or
/// Ctrl+C.
fn run_bounded(limit: Duration, interrupted: &AtomicBool, task: impl FnOnce() + Send + 'static) {
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    crate::thread_util::spawn_with_pool(move || {
        task();
        drop(done_tx);
    });
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && !interrupted.load(Ordering::Relaxed) {
        let step = Duration::from_millis(100).min(deadline - Instant::now());
        if done_rx.recv_timeout(step) != Err(RecvTimeoutError::Timeout) {
            return;
        }
    }
}

struct OneShotTurn {
    assistant: String,
    reasoning: String,
    responses_items: Vec<serde_json::Value>,
    /// `k_main` prints the error and exits non-zero.
    outcome: anyhow::Result<()>,
}

/// Read one line from `fd` for an approval, a byte at a time so a later prompt
/// finds the rest. `Err` hands back what the agent sent instead of waiting, or
/// `None` when the turn is over.
fn read_answer(
    fd: libc::c_int,
    rx: &Receiver<StreamMsg>,
    interrupted: &AtomicBool,
) -> Result<ApprovalAnswer, Option<StreamMsg>> {
    let mut line = Vec::new();
    loop {
        if interrupted.load(Ordering::Relaxed) {
            return Err(None);
        }
        match rx.try_recv() {
            Ok(msg) => return Err(Some(msg)),
            Err(TryRecvError::Disconnected) => return Err(None),
            Err(TryRecvError::Empty) => {}
        }
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut poll, 1, 100) } <= 0 {
            continue;
        }
        let mut byte = 0u8;
        match unsafe { libc::read(fd, (&mut byte as *mut u8).cast(), 1) } {
            1 if byte != b'\n' => line.push(byte),
            read if read < 0
                && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return Ok(approval_answer(&String::from_utf8_lossy(&line))),
        }
    }
}

fn stream_one_shot(
    rx: Receiver<StreamMsg>,
    answers: libc::c_int,
    interrupted: &AtomicBool,
) -> OneShotTurn {
    let mut assistant_buf = String::new();
    let mut reasoning_buf = String::new();
    let mut responses_items = Vec::new();
    let mut outcome = Err(anyhow::anyhow!("the answer ended before it was complete"));
    let mut allow_all = false;
    // Written without `println!`, which panics once `| head` has closed.
    let mut stdout = std::io::stdout();
    let mut next = None;

    loop {
        if interrupted.load(Ordering::Relaxed) {
            outcome = Err(anyhow::anyhow!("interrupted"));
            break;
        }
        let msg = match next.take() {
            Some(msg) => msg,
            None => match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        };
        match msg {
            StreamMsg::AssistantStart => {}
            StreamMsg::Token(t) => {
                assistant_buf.push_str(&t);
                let _ = stdout.write_all(t.as_bytes());
                let _ = stdout.flush();
            }
            StreamMsg::Reasoning(t) => {
                reasoning_buf.push_str(&t);
            }
            StreamMsg::ResponsesState(items) => responses_items = items,
            StreamMsg::ToolStart { name, args_preview } => {
                eprintln!("  -> {} {}", name, args_preview);
            }
            StreamMsg::ToolDone { result_preview } => {
                eprintln!("     <- {}", result_preview);
            }
            StreamMsg::ToolFailed { error } => {
                eprintln!("     [error] {}", error);
            }
            StreamMsg::ApprovalRequired { summary, reply_tx } => {
                if allow_all {
                    eprintln!("Allowed: {}", summary);
                    let _ = reply_tx.send(true);
                    continue;
                }
                eprint!("Allow: {}? [y/N, a = allow all] ", summary);
                let _ = std::io::stderr().flush();
                match read_answer(answers, &rx, interrupted) {
                    Ok(answer) => {
                        let sent = reply_tx.send(answer != ApprovalAnswer::Deny).is_ok();
                        allow_all = sent && answer == ApprovalAnswer::AllowAll;
                    }
                    Err(msg) => {
                        eprintln!();
                        next = msg;
                    }
                }
            }
            StreamMsg::Done => {
                outcome = Ok(());
                let _ = writeln!(stdout);
                break;
            }
            StreamMsg::Err(e) => {
                outcome = Err(anyhow::anyhow!(e));
                break;
            }
        }
    }
    if outcome.is_err() && !assistant_buf.is_empty() {
        let _ = writeln!(stdout);
    }

    OneShotTurn {
        assistant: assistant_buf,
        reasoning: reasoning_buf,
        responses_items,
        outcome,
    }
}

// ── TUI REPL (alternate screen) ───────────────────────────────────────────────

#[derive(Clone, Copy)]
struct ThemeColors {
    header_bg: ColorAttribute,
    header_fg: ColorAttribute,
    user_label: ColorAttribute,
    ai_label: ColorAttribute,
    system_text: ColorAttribute,
    separator: ColorAttribute,
}

fn detect_theme() -> ThemeColors {
    let is_dark = detect_dark_mode();
    if is_dark {
        ThemeColors {
            header_bg: ColorAttribute::PaletteIndex(8), // bright black / dark gray
            header_fg: ColorAttribute::PaletteIndex(AnsiColor::White as u8),
            user_label: ColorAttribute::PaletteIndex(AnsiColor::Lime as u8),
            ai_label: ColorAttribute::PaletteIndex(AnsiColor::Aqua as u8),
            system_text: ColorAttribute::PaletteIndex(AnsiColor::Grey as u8),
            separator: ColorAttribute::PaletteIndex(8),
        }
    } else {
        ThemeColors {
            header_bg: ColorAttribute::PaletteIndex(AnsiColor::White as u8),
            header_fg: ColorAttribute::PaletteIndex(AnsiColor::Black as u8),
            user_label: ColorAttribute::PaletteIndex(AnsiColor::Green as u8),
            ai_label: ColorAttribute::PaletteIndex(AnsiColor::Teal as u8),
            system_text: ColorAttribute::PaletteIndex(AnsiColor::Grey as u8),
            separator: ColorAttribute::PaletteIndex(AnsiColor::Grey as u8),
        }
    }
}

fn detect_dark_mode() -> bool {
    // COLORFGBG is "fg;bg" where bg < 7 typically means dark background.
    if let Ok(val) = std::env::var("COLORFGBG") {
        if let Some(bg) = val.rsplit(';').next().and_then(|s| s.parse::<u8>().ok()) {
            return bg < 7;
        }
    }
    // Most modern terminals default to dark; assume dark when unknown.
    true
}

#[derive(Clone)]
enum KMsg {
    User(String),
    Ai(String),
    System(String),
}

const APPROVAL_KEYS: &str = "Type y (allow), a (allow all) or n (deny), then Enter. \
     With a draft in the input: Ctrl+Y allows, Esc denies.";
const ENTER_HELD_HINT: &str =
    "Still answering. Your text is kept: press Enter when the answer ends, or Esc to stop it.";

const DRAFT_KEPT_HINT: &str = "Your text is kept. Press Ctrl+C to exit.";

struct Tui {
    messages: Vec<KMsg>,
    input: String,
    input_cursor: usize,
    /// Streaming AI response buffer (appended as tokens arrive).
    streaming_buf: String,
    is_streaming: bool,
    stream_rx: Option<Receiver<StreamMsg>>,
    /// Pending assistant buffer for record_assistant after Done.
    pending_assistant: String,
    pending_reasoning: String,
    pending_responses_items: Vec<serde_json::Value>,
    stream_completed_successfully: bool,
    /// Pending approval request waiting for an answer.
    pending_approval: Option<(String, SyncSender<bool>)>,
    /// Set by answering `a`: the rest of this k session runs without asking.
    allow_all: bool,
    /// Enter was pressed while an answer was streaming; the draft stays put.
    enter_held: bool,
    scroll_offset: usize,
    cols: usize,
    rows: usize,
    theme: ThemeColors,
}

impl Tui {
    fn new(cols: usize, rows: usize) -> Self {
        Self {
            messages: vec![KMsg::System(
                "k -- /new  /resume [id]  /clear  /status  /memory  /exit".into(),
            )],
            input: String::new(),
            input_cursor: 0,
            streaming_buf: String::new(),
            is_streaming: false,
            stream_rx: None,
            pending_assistant: String::new(),
            pending_reasoning: String::new(),
            pending_responses_items: Vec::new(),
            stream_completed_successfully: false,
            pending_approval: None,
            allow_all: false,
            enter_held: false,
            scroll_offset: 0,
            cols,
            rows,
            theme: detect_theme(),
        }
    }

    /// Wrap text at `width` columns, returning a list of display lines. Words
    /// wider than a line are split between graphemes.
    fn wrap(text: &str, width: usize) -> Vec<String> {
        if width == 0 {
            return vec![text.to_string()];
        }
        let mut lines = Vec::new();
        for raw_line in text.split('\n') {
            if raw_line.is_empty() {
                lines.push(String::new());
                continue;
            }
            // A raw tab would move the cursor past the counted columns.
            let raw_line = raw_line.replace('\t', "    ");
            let first_row = lines.len();
            let mut cur = String::new();
            let mut cur_width = 0usize;
            for word in raw_line.split_inclusive(' ') {
                let word_width = unicode_column_width(word.trim_end(), None);
                if word_width <= width && cur_width + word_width > width && !cur.trim().is_empty() {
                    lines.push(std::mem::take(&mut cur).trim_end().to_string());
                    cur_width = 0;
                }
                for g in word.graphemes(true) {
                    let g_width = unicode_column_width(g, None);
                    if cur_width + g_width > width && !cur.is_empty() {
                        let row = std::mem::take(&mut cur);
                        if !row.trim().is_empty() {
                            lines.push(row.trim_end().to_string());
                        }
                        cur_width = 0;
                        if g == " " {
                            continue;
                        }
                    }
                    cur.push_str(g);
                    cur_width += g_width;
                }
            }
            if !cur.is_empty() || lines.len() == first_row {
                lines.push(cur.trim_end().to_string());
            }
        }
        lines
    }

    /// All display lines (message renders + streaming partial).
    fn all_display_lines(&self) -> Vec<(ColorAttribute, String)> {
        let inner_w = self.cols.saturating_sub(2);
        let mut out: Vec<(ColorAttribute, String)> = Vec::new();
        let theme = &self.theme;

        for msg in &self.messages {
            match msg {
                KMsg::System(s) => {
                    for line in Self::wrap(s, inner_w.saturating_sub(2)) {
                        out.push((theme.system_text, format!("  {}", line)));
                    }
                }
                KMsg::User(s) => {
                    out.push((theme.user_label, "  You".to_string()));
                    for line in Self::wrap(s, inner_w.saturating_sub(2)) {
                        out.push((ColorAttribute::Default, format!("  {}", line)));
                    }
                    out.push((ColorAttribute::Default, String::new()));
                }
                KMsg::Ai(s) => {
                    out.push((theme.ai_label, "  AI".to_string()));
                    for line in Self::wrap(s, inner_w.saturating_sub(2)) {
                        out.push((ColorAttribute::Default, format!("  {}", line)));
                    }
                    out.push((ColorAttribute::Default, String::new()));
                }
            }
        }

        // Streaming partial.
        if self.is_streaming || !self.streaming_buf.is_empty() {
            out.push((theme.ai_label, "  AI".to_string()));
            if self.streaming_buf.is_empty() && !self.pending_reasoning.is_empty() {
                out.push((theme.system_text, "  Thinking...".to_string()));
            } else {
                for line in Self::wrap(&self.streaming_buf, inner_w.saturating_sub(2)) {
                    out.push((ColorAttribute::Default, format!("  {}", line)));
                }
            }
        }
        if self.is_streaming && self.enter_held && self.pending_approval.is_none() {
            for line in Self::wrap(ENTER_HELD_HINT, inner_w.saturating_sub(2)) {
                out.push((theme.system_text, format!("  {}", line)));
            }
        }

        out
    }

    /// Enter was pressed. Returns the line to run, if there is one. A line typed
    /// while an answer streams stays in the input row: only one turn runs at a
    /// time, and a typed draft must never count as consent.
    fn take_submission(&mut self) -> Option<String> {
        let line = self.input.trim().to_string();
        if !matches!(line.as_str(), "/exit" | "/quit") {
            if self.pending_approval.is_some() {
                if matches!(line.to_lowercase().as_str(), "y" | "a" | "n") {
                    self.input.clear();
                    self.input_cursor = 0;
                    self.answer_approval(approval_answer(&line));
                }
                return None;
            }
            if self.is_streaming {
                self.enter_held = !line.is_empty();
                return None;
            }
        }
        self.input.clear();
        self.input_cursor = 0;
        (!line.is_empty()).then_some(line)
    }

    /// Insert pasted text at the cursor, line breaks and tabs included.
    fn paste(&mut self, text: &str) {
        let text: String = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
            .collect();
        let at = char_to_byte(&self.input, self.input_cursor);
        self.input.insert_str(at, &text);
        self.input_cursor += text.chars().count();
    }

    /// The input on one row: `⏎` marks a line break, a tab shows as a space.
    fn input_row(text: &str) -> String {
        text.replace('\n', "⏎").replace('\t', " ")
    }

    fn answer_approval(&mut self, answer: ApprovalAnswer) {
        let Some((summary, reply_tx)) = self.pending_approval.take() else {
            return;
        };
        if reply_tx.send(answer != ApprovalAnswer::Deny).is_err() {
            // The agent already gave up on this request and reports that itself.
            return;
        }
        self.allow_all = answer == ApprovalAnswer::AllowAll;
        let label = match answer {
            ApprovalAnswer::Allow => "approved",
            ApprovalAnswer::AllowAll => "approved, not asking again this session",
            ApprovalAnswer::Deny => "denied",
        };
        self.streaming_buf
            .push_str(&format!("[{}: {}]\n", label, summary));
    }

    /// Stop showing the current stream, keeping what already arrived.
    fn stop_stream(&mut self) {
        self.stream_rx = None;
        self.is_streaming = false;
        self.pending_approval = None;
        self.stream_completed_successfully = false;
        if !self.streaming_buf.is_empty() {
            let ai_text = std::mem::take(&mut self.streaming_buf);
            self.messages.push(KMsg::Ai(ai_text));
        }
    }

    /// Answer text, reasoning and Responses items of a turn that ended and has
    /// not been recorded yet.
    fn take_finished_turn(&mut self) -> Option<(String, String, Vec<serde_json::Value>)> {
        if self.is_streaming
            || (self.pending_assistant.is_empty() && self.pending_responses_items.is_empty())
        {
            return None;
        }
        Some((
            std::mem::take(&mut self.pending_assistant),
            std::mem::take(&mut self.pending_reasoning),
            std::mem::take(&mut self.pending_responses_items),
        ))
    }

    /// Drain one batch of stream messages; returns true if anything changed.
    fn drain_stream(&mut self) -> bool {
        let rx = match self.stream_rx.take() {
            Some(r) => r,
            None => return false,
        };

        let mut changed = false;

        loop {
            let received = rx.try_recv();
            // The agent waits while a request is unanswered, so anything it
            // sends means it gave up on that request (timeout) or is gone.
            if !matches!(received, Err(std::sync::mpsc::TryRecvError::Empty)) {
                self.pending_approval = None;
            }
            match received {
                Ok(StreamMsg::Token(t)) => {
                    self.streaming_buf.push_str(&t);
                    self.pending_assistant.push_str(&t);
                    changed = true;
                }
                Ok(StreamMsg::Reasoning(t)) => {
                    let should_show_status =
                        self.streaming_buf.is_empty() && self.pending_reasoning.is_empty();
                    self.pending_reasoning.push_str(&t);
                    if should_show_status {
                        changed = true;
                    }
                }
                Ok(StreamMsg::ResponsesState(items)) => {
                    self.pending_responses_items = items;
                }
                Ok(StreamMsg::AssistantStart) => {}
                Ok(StreamMsg::ToolStart { name, args_preview }) => {
                    self.streaming_buf
                        .push_str(&format!("\n[tool: {} {}]\n", name, args_preview));
                    changed = true;
                }
                Ok(StreamMsg::ToolDone { result_preview }) => {
                    self.streaming_buf
                        .push_str(&format!("[done: {}]\n", result_preview));
                    changed = true;
                }
                Ok(StreamMsg::ToolFailed { error }) => {
                    self.streaming_buf
                        .push_str(&format!("[error: {}]\n", error));
                    changed = true;
                }
                Ok(StreamMsg::ApprovalRequired { summary, reply_tx }) => {
                    if self.allow_all {
                        let _ = reply_tx.send(true);
                        self.streaming_buf
                            .push_str(&format!("[approved: {}]\n", summary));
                        changed = true;
                        continue;
                    }
                    self.streaming_buf
                        .push_str(&format!("[approve: {}?]\n{}\n", summary, APPROVAL_KEYS));
                    self.pending_approval = Some((summary, reply_tx));
                    changed = true;
                    self.stream_rx = Some(rx);
                    return changed;
                }
                Ok(StreamMsg::Done) => {
                    let ai_text = std::mem::take(&mut self.streaming_buf);
                    if !ai_text.is_empty() {
                        self.messages.push(KMsg::Ai(ai_text));
                    }
                    self.is_streaming = false;
                    self.stream_completed_successfully = true;
                    changed = true;
                    // Don't put rx back; stream is finished.
                    return changed;
                }
                Ok(StreamMsg::Err(e)) => {
                    let ai_text = std::mem::take(&mut self.streaming_buf);
                    if !ai_text.is_empty() {
                        self.messages.push(KMsg::Ai(ai_text));
                    }
                    self.messages.push(KMsg::System(format!("[error] {}", e)));
                    self.is_streaming = false;
                    self.stream_completed_successfully = false;
                    changed = true;
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.stream_rx = Some(rx);
                    return changed;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.is_streaming = false;
                    if !self.streaming_buf.is_empty() {
                        let ai_text = std::mem::take(&mut self.streaming_buf);
                        self.messages.push(KMsg::Ai(ai_text));
                    }
                    changed = true;
                    return changed;
                }
            }
        }
    }

    fn scroll_to_bottom(&mut self) {
        let display_rows = self.rows.saturating_sub(3); // header + input
        let total = self.all_display_lines().len();
        if total > display_rows {
            self.scroll_offset = total - display_rows;
        } else {
            self.scroll_offset = 0;
        }
    }
}

#[allow(clippy::result_large_err)]
fn render_tui(term: &mut dyn Terminal, tui: &Tui) -> termwiz::Result<()> {
    let cols = tui.cols;
    let rows = tui.rows;

    // Synchronize output: hide cursor, clear screen.
    let mut changes: Vec<Change> = vec![
        Change::Text("\x1b[?2026h".to_string()),
        Change::CursorVisibility(CursorVisibility::Hidden),
        Change::AllAttributes(CellAttributes::default()),
        Change::ClearScreen(ColorAttribute::Default),
    ];

    // Header row.
    let theme = &tui.theme;
    changes.push(Change::CursorPosition {
        x: Position::Absolute(0),
        y: Position::Absolute(0),
    });
    changes.push(Change::AllAttributes({
        let mut a = CellAttributes::default();
        a.set_background(theme.header_bg);
        a.set_foreground(theme.header_fg);
        a
    }));
    changes.push(Change::Text(fit_to_cols(" k  AI Chat", cols)));

    // Message area: rows 1 .. rows-2.
    let display_rows = rows.saturating_sub(3);
    let all_lines = tui.all_display_lines();
    let start = tui.scroll_offset.min(all_lines.len().saturating_sub(1));
    let visible = &all_lines[start..];

    for (i, (color, text)) in visible.iter().take(display_rows).enumerate() {
        changes.push(Change::CursorPosition {
            x: Position::Absolute(0),
            y: Position::Absolute(i + 1),
        });
        let mut attr = CellAttributes::default();
        attr.set_foreground(*color);
        changes.push(Change::AllAttributes(attr));
        changes.push(Change::Text(fit_to_cols(text, cols)));
    }

    // Separator row.
    let sep_row = rows.saturating_sub(2);
    changes.push(Change::CursorPosition {
        x: Position::Absolute(0),
        y: Position::Absolute(sep_row),
    });
    changes.push(Change::AllAttributes({
        let mut a = CellAttributes::default();
        a.set_foreground(theme.separator);
        a
    }));
    changes.push(Change::Text("─".repeat(cols)));

    // Input row.
    let input_row = rows.saturating_sub(1);
    changes.push(Change::CursorPosition {
        x: Position::Absolute(0),
        y: Position::Absolute(input_row),
    });
    changes.push(Change::AllAttributes(CellAttributes::default()));
    let prompt_prefix = "> ";
    let display_input = format!("{}{}", prompt_prefix, Tui::input_row(&tui.input));
    changes.push(Change::Text(fit_to_cols(&display_input, cols)));

    // Place cursor in input row.
    let before_cursor = Tui::input_row(&tui.input[..char_to_byte(&tui.input, tui.input_cursor)]);
    let cursor_x = (prompt_prefix.len() + unicode_column_width(&before_cursor, None))
        .min(cols.saturating_sub(1));
    changes.push(Change::CursorPosition {
        x: Position::Absolute(cursor_x),
        y: Position::Absolute(input_row),
    });
    changes.push(Change::CursorVisibility(CursorVisibility::Visible));
    changes.push(Change::Text("\x1b[?2026l".to_string()));

    term.render(&changes)?;
    Ok(())
}

fn run_repl(engine: &mut Engine) -> anyhow::Result<()> {
    use termwiz::terminal::UnixTerminal;

    let caps = Capabilities::new_from_env()?;
    let mut term = UnixTerminal::new(caps)?;
    term.enter_alternate_screen()?;
    term.set_raw_mode()?;

    let size = term.get_screen_size()?;
    let mut tui = Tui::new(size.cols, size.rows);

    // Show existing conversation history.
    for m in &engine.messages {
        if m.role == "user" {
            tui.messages.push(KMsg::User(m.content.clone()));
        } else if m.role == "assistant" {
            tui.messages.push(KMsg::Ai(m.content.clone()));
        }
    }
    tui.scroll_to_bottom();

    let mut needs_redraw = true;

    loop {
        if tui.drain_stream() {
            tui.scroll_to_bottom();
            needs_redraw = true;

            // After streaming done, record assistant response.
            record_finished_turn(engine, &mut tui);
        }

        if needs_redraw {
            let _ = render_tui(&mut term, &tui);
            needs_redraw = false;
        }

        let timeout = if tui.is_streaming {
            Some(Duration::from_millis(30))
        } else {
            Some(Duration::from_millis(200))
        };

        match term.poll_input(timeout)? {
            Some(InputEvent::Key(KeyEvent {
                key: key @ KeyCode::Char('c'),
                modifiers: Modifiers::CTRL,
            }))
            | Some(InputEvent::Key(KeyEvent {
                key: key @ KeyCode::Escape,
                modifiers: Modifiers::NONE,
            })) => {
                if tui.pending_approval.is_some() {
                    tui.answer_approval(ApprovalAnswer::Deny);
                    tui.scroll_to_bottom();
                    needs_redraw = true;
                } else if tui.is_streaming {
                    stop_turn(engine, &mut tui);
                    tui.scroll_to_bottom();
                    needs_redraw = true;
                } else if key == KeyCode::Escape && !tui.input.trim().is_empty() {
                    // Esc was meant for an answer that just ended.
                    if !matches!(tui.messages.last(), Some(KMsg::System(s)) if s == DRAFT_KEPT_HINT)
                    {
                        tui.messages.push(KMsg::System(DRAFT_KEPT_HINT.into()));
                    }
                    tui.scroll_to_bottom();
                    needs_redraw = true;
                } else {
                    engine.cancel_and_wait();
                    break;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::Char('y'),
                modifiers: Modifiers::CTRL,
            })) => {
                tui.answer_approval(ApprovalAnswer::Allow);
                tui.scroll_to_bottom();
                needs_redraw = true;
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::Enter,
                modifiers: Modifiers::NONE,
            })) => {
                let Some(trimmed) = tui.take_submission() else {
                    if tui.is_streaming {
                        tui.scroll_to_bottom();
                        needs_redraw = true;
                    }
                    continue;
                };

                // Slash command handling.
                if trimmed.starts_with('/') {
                    let mut parts = trimmed.splitn(2, ' ');
                    let cmd = parts.next().unwrap_or("");
                    let rest = parts.next().unwrap_or("").trim();
                    match cmd {
                        "/exit" | "/quit" => {
                            if tui.is_streaming {
                                stop_turn(engine, &mut tui);
                            }
                            engine.cancel_and_wait();
                            break;
                        }
                        "/new" | "/clear" => match engine.start_new() {
                            Ok(_) => {
                                let _ = ai_conversations::write_cwd_index(
                                    &engine.cwd,
                                    &engine.active_id,
                                );
                                let label = if cmd == "/new" {
                                    "new conversation started"
                                } else {
                                    "conversation cleared"
                                };
                                tui.messages.push(KMsg::System(label.into()));
                            }
                            Err(e) => {
                                tui.messages.push(KMsg::System(format!("[error] {}", e)));
                            }
                        },
                        "/resume" => {
                            if rest.is_empty() {
                                let convs = ai_conversations::load_index();
                                if convs.is_empty() {
                                    tui.messages.push(KMsg::System("No conversations.".into()));
                                } else {
                                    for (i, c) in convs.iter().take(10).enumerate() {
                                        let summary = if c.summary.trim().is_empty() {
                                            "(no summary)"
                                        } else {
                                            c.summary.as_str()
                                        };
                                        tui.messages.push(KMsg::System(format!(
                                            "  {}  {}  {}",
                                            i + 1,
                                            c.id,
                                            summary
                                        )));
                                    }
                                    tui.messages
                                        .push(KMsg::System("Use /resume <id> to switch.".into()));
                                }
                            } else {
                                match engine.switch_to(rest) {
                                    Ok(_) => {
                                        tui.messages
                                            .push(KMsg::System(format!("switched to {}", rest)));
                                    }
                                    Err(e) => {
                                        tui.messages.push(KMsg::System(format!("[error] {}", e)));
                                    }
                                }
                            }
                        }
                        "/status" => {
                            let turns = engine.messages.iter().filter(|m| m.role == "user").count();
                            tui.messages.push(KMsg::System(format!(
                                "conv: {}  turns: {}  cwd: {}",
                                &*engine.active_id, turns, engine.cwd
                            )));
                        }
                        "/memory" => {
                            let path = crate::soul::memory_path();
                            match std::fs::read_to_string(&path) {
                                Ok(contents) if !contents.trim().is_empty() => {
                                    tui.messages.push(KMsg::System(contents));
                                }
                                Ok(_) => {
                                    tui.messages.push(KMsg::System("[no memories yet]".into()));
                                }
                                Err(_) => {
                                    tui.messages.push(KMsg::System(format!(
                                        "[no memory file at {}]",
                                        path.display()
                                    )));
                                }
                            }
                        }
                        other => {
                            tui.messages
                                .push(KMsg::System(format!("[unknown command: {}]", other)));
                        }
                    }
                    tui.scroll_to_bottom();
                    needs_redraw = true;
                    continue;
                }

                // Regular prompt: push user message and start streaming.
                tui.messages.push(KMsg::User(trimmed.clone()));
                tui.is_streaming = true;
                tui.enter_held = false;
                tui.streaming_buf.clear();
                tui.pending_assistant.clear();
                tui.pending_reasoning.clear();
                tui.pending_responses_items.clear();
                tui.stream_completed_successfully = false;
                tui.stream_rx = Some(engine.submit(trimmed));
                tui.scroll_to_bottom();
                needs_redraw = true;
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::Backspace,
                ..
            })) => {
                if tui.input_cursor > 0 {
                    tui.input_cursor -= 1;
                    let byte_pos = char_to_byte(&tui.input, tui.input_cursor);
                    tui.input.remove(byte_pos);
                    needs_redraw = true;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::LeftArrow,
                ..
            })) => {
                if tui.input_cursor > 0 {
                    tui.input_cursor -= 1;
                    needs_redraw = true;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::RightArrow,
                ..
            })) => {
                if tui.input_cursor < tui.input.chars().count() {
                    tui.input_cursor += 1;
                    needs_redraw = true;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::UpArrow,
                ..
            })) => {
                if tui.scroll_offset > 0 {
                    tui.scroll_offset -= 1;
                    needs_redraw = true;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::DownArrow,
                ..
            })) => {
                let total = tui.all_display_lines().len();
                let display_rows = tui.rows.saturating_sub(3);
                if tui.scroll_offset + display_rows < total {
                    tui.scroll_offset += 1;
                    needs_redraw = true;
                }
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::Home, ..
            })) => {
                tui.scroll_offset = 0;
                needs_redraw = true;
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::End, ..
            })) => {
                tui.scroll_to_bottom();
                needs_redraw = true;
            }
            Some(InputEvent::Key(KeyEvent {
                key: KeyCode::Char(c),
                modifiers,
            })) if modifiers == Modifiers::NONE || modifiers == Modifiers::SHIFT => {
                let byte_pos = char_to_byte(&tui.input, tui.input_cursor);
                tui.input.insert(byte_pos, c);
                tui.input_cursor += 1;
                needs_redraw = true;
            }
            Some(InputEvent::Paste(text)) => {
                tui.paste(&text);
                needs_redraw = true;
            }
            Some(InputEvent::Resized { cols, rows }) => {
                tui.cols = cols;
                tui.rows = rows;
                tui.scroll_to_bottom();
                needs_redraw = true;
            }
            Some(_) | None => {
                if tui.is_streaming {
                    needs_redraw = true;
                }
            }
        }
    }

    let _ = term.set_cooked_mode();
    let _ = term.exit_alternate_screen();

    Ok(())
}

/// Save an ended turn's answer to the conversation it was asked in.
fn record_finished_turn(engine: &mut Engine, tui: &mut Tui) {
    if let Some((text, reasoning, responses_items)) = tui.take_finished_turn() {
        engine.record_assistant_with_state(text, reasoning, responses_items);
        if tui.stream_completed_successfully {
            engine.spawn_post_round_tasks();
        }
        tui.stream_completed_successfully = false;
    }
}

/// Cancel the running turn and keep the part of the answer that arrived.
fn stop_turn(engine: &mut Engine, tui: &mut Tui) {
    engine.cancel();
    tui.stop_stream();
    record_finished_turn(engine, tui);
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

/// Cut or pad `s` to exactly `cols` columns without splitting a wide character.
fn fit_to_cols(s: &str, cols: usize) -> String {
    let mut out = String::with_capacity(cols);
    let mut width = 0;
    for g in s.graphemes(true) {
        let g_width = unicode_column_width(g, None);
        if width + g_width > cols {
            break;
        }
        out.push_str(g);
        width += g_width;
    }
    out.push_str(&" ".repeat(cols - width));
    out
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn print_recent_conversations() {
    let convs = ai_conversations::load_index();
    if convs.is_empty() {
        eprintln!("No conversations.");
        return;
    }
    eprintln!("Recent conversations:");
    for (i, c) in convs.iter().take(10).enumerate() {
        let summary = if c.summary.trim().is_empty() {
            "(no summary)"
        } else {
            c.summary.as_str()
        };
        eprintln!("  {}  {}  {}", i + 1, c.id, summary);
    }
    eprintln!("Use /resume <id> to switch.");
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ApprovalAnswer {
    Allow,
    AllowAll,
    Deny,
}

/// `y` allows one request, `a` allows it and every later one in this k
/// session, anything else denies.
fn approval_answer(input: &str) -> ApprovalAnswer {
    match input.trim().to_lowercase().as_str() {
        "y" => ApprovalAnswer::Allow,
        "a" => ApprovalAnswer::AllowAll,
        _ => ApprovalAnswer::Deny,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        approval_answer, fit_to_cols, read_answer, run_bounded, stream_one_shot, ApprovalAnswer,
        KMsg, Tui, APPROVAL_KEYS,
    };
    use crate::ai_chat_engine::StreamMsg;
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::{channel, sync_channel, Receiver, Sender};
    use std::time::Duration;
    use termwiz::cell::unicode_column_width;

    /// A streaming session with one approval request on screen.
    fn tui_with_approval(draft: &str) -> (Tui, Sender<StreamMsg>, Receiver<bool>) {
        let (tx, rx) = channel();
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);
        tui.input = draft.into();
        tui.input_cursor = draft.chars().count();
        let (reply_tx, reply_rx) = sync_channel(1);
        tx.send(StreamMsg::ApprovalRequired {
            summary: "shell: rm build.log".into(),
            reply_tx,
        })
        .unwrap();
        assert!(tui.drain_stream());
        assert!(tui.pending_approval.is_some());
        (tui, tx, reply_rx)
    }

    #[test]
    fn a_draft_is_kept_and_never_answers_an_approval() {
        for draft in ["appl", "apply", "yes please", "/new"] {
            let (mut tui, _tx, reply_rx) = tui_with_approval(draft);
            assert!(tui.streaming_buf.contains(APPROVAL_KEYS));
            assert!(tui.take_submission().is_none());
            assert!(reply_rx.try_recv().is_err());
            assert!(tui.pending_approval.is_some());
            assert_eq!(tui.input, draft);

            tui.answer_approval(ApprovalAnswer::Allow);
            assert_eq!(reply_rx.try_recv(), Ok(true));
            assert_eq!(tui.input, draft);
        }
    }

    #[test]
    fn a_typed_answer_and_enter_decides_an_approval() {
        for (line, allowed, allow_all) in
            [("y", true, false), ("a", true, true), ("n", false, false)]
        {
            let (mut tui, _tx, reply_rx) = tui_with_approval(line);
            assert!(tui.take_submission().is_none());
            assert_eq!(reply_rx.try_recv(), Ok(allowed));
            assert_eq!(tui.allow_all, allow_all);
            assert!(tui.input.is_empty());
        }
    }

    #[test]
    fn an_approval_the_agent_gave_up_on_closes() {
        let (mut tui, tx, _reply_rx) = tui_with_approval("");
        tx.send(StreamMsg::ToolFailed {
            error: "Approval timed out; operation cancelled.".into(),
        })
        .unwrap();
        assert!(tui.drain_stream());
        assert!(tui.pending_approval.is_none());

        // An answer that races the timeout must not turn on allow all.
        let (mut tui, _tx, reply_rx) = tui_with_approval("");
        drop(reply_rx);
        tui.answer_approval(ApprovalAnswer::AllowAll);
        assert!(!tui.allow_all);
    }

    #[test]
    fn piped_answers_are_read_one_line_each_and_never_block_the_turn() {
        use std::io::Write;
        use std::os::unix::io::AsRawFd;
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        let running = AtomicBool::new(false);
        let (tx, rx) = channel();
        writer.write_all(b"y\nn\n").unwrap();
        assert!(matches!(
            read_answer(fd, &rx, &running),
            Ok(ApprovalAnswer::Allow)
        ));
        assert!(matches!(
            read_answer(fd, &rx, &running),
            Ok(ApprovalAnswer::Deny)
        ));

        // Nobody answers: the agent giving up, or Ctrl+C, ends the wait.
        tx.send(StreamMsg::ToolFailed {
            error: "timed out".into(),
        })
        .unwrap();
        assert!(matches!(
            read_answer(fd, &rx, &running),
            Err(Some(StreamMsg::ToolFailed { .. }))
        ));
        assert!(matches!(
            read_answer(fd, &rx, &AtomicBool::new(true)),
            Err(None)
        ));
    }

    #[test]
    fn a_pasted_text_stays_one_message() {
        let mut tui = Tui::new(80, 24);
        tui.paste("if x:\r\n\ty()\u{1b}\r");
        assert_eq!(tui.input, "if x:\n\ty()\n");
        assert_eq!(tui.input_cursor, tui.input.chars().count());
        assert_eq!(Tui::input_row(&tui.input), "if x:⏎ y()⏎");
    }

    #[test]
    fn enter_while_streaming_keeps_the_draft_and_the_turn() {
        let (_tx, rx) = channel();
        let mut tui = Tui::new(120, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);
        for draft in ["next question", "/new", "/resume abc"] {
            tui.input = draft.into();
            assert!(tui.take_submission().is_none());
            assert_eq!(tui.input, draft);
            assert!(tui.is_streaming && tui.stream_rx.is_some());
        }
        assert!(tui
            .all_display_lines()
            .iter()
            .any(|(_, text)| text.contains("Your text is kept")));
        tui.input = "/exit".into();
        assert_eq!(tui.take_submission().as_deref(), Some("/exit"));

        tui.is_streaming = false;
        tui.input = " next question ".into();
        assert_eq!(tui.take_submission().as_deref(), Some("next question"));
        assert!(tui.input.is_empty());
    }

    #[test]
    fn stopping_hands_over_the_partial_answer_once() {
        let (tx, rx) = channel();
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);
        tx.send(StreamMsg::Token("partial".into())).unwrap();
        tui.drain_stream();
        assert!(tui.take_finished_turn().is_none());
        tui.stop_stream();
        assert_eq!(tui.take_finished_turn().unwrap().0, "partial");
        assert!(tui.take_finished_turn().is_none());
        assert!(!tui.stream_completed_successfully);
    }

    #[test]
    fn wrap_splits_long_text_by_display_columns() {
        let chinese = "这是一段没有空格的中文内容用来检查换行";
        let path = "/very/long/path/without/any/space/file.rs";
        for text in [chinese, path] {
            let lines = Tui::wrap(text, 11);
            assert!(lines.len() > 1);
            assert!(lines.iter().all(|l| unicode_column_width(l, None) <= 11));
            assert_eq!(lines.concat(), text);
        }
        assert_eq!(Tui::wrap("alpha beta gamma", 10), ["alpha beta", "gamma"]);
        assert_eq!(Tui::wrap("rm /a/very/long", 8), ["rm /a/ve", "ry/long"]);
        assert_eq!(Tui::wrap("\tx", 10), ["    x"]);
        // No row holds only the indentation.
        for text in ["        a/b/c/d", "    longword"] {
            let rows = Tui::wrap(text, 8);
            assert!(rows.iter().all(|row| !row.trim().is_empty()), "{:?}", rows);
        }
    }

    #[test]
    fn one_shot_error_is_returned_with_the_partial_answer() {
        let (tx, rx) = channel();
        tx.send(StreamMsg::Token("partial".into())).unwrap();
        tx.send(StreamMsg::Err("no network".into())).unwrap();
        let turn = stream_one_shot(rx, libc::STDIN_FILENO, &AtomicBool::new(false));
        assert_eq!(turn.assistant, "partial");
        assert_eq!(turn.outcome.unwrap_err().to_string(), "no network");

        let (tx, rx) = channel();
        tx.send(StreamMsg::Done).unwrap();
        assert!(
            stream_one_shot(rx, libc::STDIN_FILENO, &AtomicBool::new(false))
                .outcome
                .is_ok()
        );

        let (tx, rx) = channel::<StreamMsg>();
        drop(tx);
        assert!(
            stream_one_shot(rx, libc::STDIN_FILENO, &AtomicBool::new(false))
                .outcome
                .is_err()
        );
    }

    #[test]
    fn bounded_work_finishes_first_but_cannot_hang_the_exit() {
        let (tx, rx) = channel();
        run_bounded(
            Duration::from_secs(30),
            &AtomicBool::new(false),
            move || {
                std::thread::sleep(Duration::from_millis(50));
                tx.send(()).unwrap();
            },
        );
        assert!(rx.try_recv().is_ok());

        let started = std::time::Instant::now();
        run_bounded(Duration::from_millis(20), &AtomicBool::new(false), || {
            std::thread::sleep(Duration::from_secs(20))
        });
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn approval_answer_reads_yes_all_and_defaults_to_deny() {
        assert_eq!(approval_answer("y\n"), ApprovalAnswer::Allow);
        assert_eq!(approval_answer("Y"), ApprovalAnswer::Allow);
        assert_eq!(approval_answer("a\n"), ApprovalAnswer::AllowAll);
        assert_eq!(approval_answer("A"), ApprovalAnswer::AllowAll);
        assert_eq!(approval_answer(""), ApprovalAnswer::Deny);
        assert_eq!(approval_answer("yes please"), ApprovalAnswer::Deny);
    }

    #[test]
    fn allow_all_answers_later_approvals_without_asking() {
        let (tx, rx) = sync_channel(4);
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);

        let (reply_tx, reply_rx) = sync_channel(1);
        tx.send(StreamMsg::ApprovalRequired {
            summary: "shell: rm build.log".into(),
            reply_tx,
        })
        .unwrap();
        assert!(tui.drain_stream());
        assert!(tui.pending_approval.is_some());
        assert!(reply_rx.try_recv().is_err());

        tui.pending_approval = None;
        tui.allow_all = true;
        let (reply_tx, reply_rx) = sync_channel(1);
        tx.send(StreamMsg::ApprovalRequired {
            summary: "shell: rm build.log".into(),
            reply_tx,
        })
        .unwrap();
        assert!(tui.drain_stream());
        assert!(tui.pending_approval.is_none());
        assert_eq!(reply_rx.try_recv(), Ok(true));
        assert!(tui
            .streaming_buf
            .contains("[approved: shell: rm build.log]"));
    }

    #[test]
    fn fit_to_cols_never_splits_a_wide_character() {
        let s = "k 你好 world";
        assert_eq!(fit_to_cols(s, 0), "");
        assert_eq!(fit_to_cols(s, 3), "k  ");
        assert_eq!(fit_to_cols(s, 4), "k 你");
        assert_eq!(fit_to_cols("你", 4), "你  ");
    }

    #[test]
    fn reasoning_stream_shows_compact_status_without_visible_text() {
        let (tx, rx) = sync_channel(4);
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);

        tx.send(StreamMsg::Reasoning("hidden thought".to_string()))
            .unwrap();

        assert!(tui.drain_stream());
        assert!(tui.streaming_buf.is_empty());
        assert!(tui.pending_assistant.is_empty());
        assert_eq!(tui.pending_reasoning, "hidden thought");

        let lines = tui.all_display_lines();
        assert!(lines.iter().any(|(_, text)| text == "  Thinking..."));
        assert!(!lines
            .iter()
            .any(|(_, text)| text.contains("hidden thought")));
    }

    #[test]
    fn reasoning_only_completion_does_not_record_empty_ai_message() {
        let (tx, rx) = sync_channel(4);
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);

        tx.send(StreamMsg::Reasoning("hidden thought".to_string()))
            .unwrap();
        tx.send(StreamMsg::Done).unwrap();

        assert!(tui.drain_stream());
        assert!(!tui.is_streaming);
        assert!(tui.stream_completed_successfully);
        assert!(tui.pending_assistant.is_empty());
        assert!(tui.messages.iter().all(|msg| match msg {
            KMsg::Ai(text) => !text.is_empty(),
            _ => true,
        }));
    }

    #[test]
    fn stream_error_preserves_partial_text_without_success_state() {
        let (tx, rx) = sync_channel(4);
        let mut tui = Tui::new(80, 24);
        tui.is_streaming = true;
        tui.stream_rx = Some(rx);

        tx.send(StreamMsg::Token("partial".to_string())).unwrap();
        tx.send(StreamMsg::Err("truncated".to_string())).unwrap();

        assert!(tui.drain_stream());
        assert!(!tui.is_streaming);
        assert!(!tui.stream_completed_successfully);
        assert_eq!(tui.pending_assistant, "partial");
        assert!(tui.messages.iter().any(|msg| match msg {
            KMsg::Ai(text) => text == "partial",
            _ => false,
        }));
    }
}
