//! Various tests of the terminal model and escape sequence
//! processing routines.

use super::*;
mod c0;
use bitflags::bitflags;
mod c1;
mod core_emulation;
mod csi;
mod image;
// mod selection; FIXME: port to render layer
use crate::color::ColorPalette;
use k9::assert_equal as assert_eq;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wezterm_escape_parser::csi::{Edit, EraseInDisplay, EraseInLine};
use wezterm_escape_parser::{OneBased, OperatingSystemCommand, CSI};
use wezterm_surface::{CursorShape, CursorVisibility, SequenceNo, SEQ_ZERO};

#[derive(Debug)]
struct LocalClip {
    clip: Mutex<Option<String>>,
}

impl LocalClip {
    fn new() -> Self {
        Self {
            clip: Mutex::new(None),
        }
    }
}

impl Clipboard for LocalClip {
    fn set_contents(
        &self,
        _selection: ClipboardSelection,
        clip: Option<String>,
    ) -> anyhow::Result<()> {
        *self.clip.lock().unwrap() = clip;
        Ok(())
    }
}

struct TestTerm {
    term: Terminal,
}

#[derive(Debug)]
struct TestTermConfig {
    scrollback: usize,
}
impl TerminalConfiguration for TestTermConfig {
    fn scrollback_size(&self) -> usize {
        self.scrollback
    }

    fn color_palette(&self) -> ColorPalette {
        ColorPalette::default()
    }

    fn enable_kitty_graphics(&self) -> bool {
        true
    }
}

impl TestTerm {
    fn new(height: usize, width: usize, scrollback: usize) -> Self {
        Self::new_with_writer(height, width, scrollback, Box::new(Vec::new()))
    }

    fn new_with_writer(
        height: usize,
        width: usize,
        scrollback: usize,
        writer: Box<dyn Write + Send>,
    ) -> Self {
        let _ = env_logger::Builder::new()
            .is_test(true)
            .filter_level(log::LevelFilter::Trace)
            .try_init();

        let mut term = Terminal::new(
            TerminalSize {
                rows: height,
                cols: width,
                pixel_width: width * 8,
                pixel_height: height * 16,
                dpi: 0,
            },
            Arc::new(TestTermConfig { scrollback }),
            "WezTerm",
            "O_o",
            writer,
        );
        let clip: Arc<dyn Clipboard> = Arc::new(LocalClip::new());
        term.set_clipboard(&clip);

        let mut term = Self { term };

        term.set_auto_wrap(true);

        term
    }

    fn print<B: AsRef<[u8]>>(&mut self, bytes: B) {
        self.term.advance_bytes(bytes);
    }

    fn set_mode(&mut self, mode: &str, enable: bool) {
        self.print(CSI);
        self.print(mode);
        self.print(if enable { b"h" } else { b"l" });
    }

    fn set_auto_wrap(&mut self, enable: bool) {
        self.set_mode("?7", enable);
    }

    fn set_left_and_right_margins(&mut self, left: usize, right: usize) {
        self.print(CSI);
        self.print(format!("{};{}s", left + 1, right + 1));
    }

    fn set_scroll_region(&mut self, top: usize, bottom: usize) {
        self.print(CSI);
        self.print(format!("{};{}r", top + 1, bottom + 1));
    }

    fn delete_lines(&mut self, n: isize) {
        self.print(CSI);
        self.print(format!("{}M", n));
    }

    fn cup(&mut self, col: isize, row: isize) {
        self.print(CSI);
        self.print(format!("{};{}H", row + 1, col + 1));
    }

    fn hvp(&mut self, col: isize, row: isize) {
        self.print(CSI);
        self.print(format!("{};{}f", row + 1, col + 1));
    }

    fn erase_in_display(&mut self, erase: EraseInDisplay) {
        let csi = CSI::Edit(Edit::EraseInDisplay(erase));
        self.print(format!("{}", csi));
    }

    fn erase_in_line(&mut self, erase: EraseInLine) {
        let csi = CSI::Edit(Edit::EraseInLine(erase));
        self.print(format!("{}", csi));
    }

    fn hyperlink(&mut self, link: &Arc<Hyperlink>) {
        let osc = OperatingSystemCommand::SetHyperlink(Some(link.as_ref().clone()));
        self.print(format!("{}", osc));
    }

    fn hyperlink_off(&mut self) {
        self.print("\x1b]8;;\x1b\\");
    }

    fn soft_reset(&mut self) {
        self.print(CSI);
        self.print("!p");
    }

    fn assert_cursor_pos(&self, x: usize, y: i64, reason: Option<&str>, seqno: Option<SequenceNo>) {
        let cursor = self.cursor_pos();
        let expect = CursorPosition {
            x,
            y,
            shape: CursorShape::Default,
            visibility: CursorVisibility::Visible,
            seqno: seqno.unwrap_or_else(|| self.current_seqno()),
        };
        assert_eq!(
            cursor, expect,
            "actual cursor (left) didn't match expected cursor (right) reason={:?}",
            reason
        );
    }

    fn assert_dirty_lines(&self, seqno: SequenceNo, expected: &[usize], reason: Option<&str>) {
        let mut seqs = vec![];
        let mut dirty_indices = vec![];

        self.screen().for_each_phys_line(|i, line| {
            seqs.push(line.current_seqno());
            if line.changed_since(seqno) {
                dirty_indices.push(i);
            }
        });
        assert_eq!(
            &dirty_indices, &expected,
            "actual dirty lines (left) didn't match expected dirty \
             lines (right) reason={:?}. threshold seq: {} seqs: {:?}",
            reason, seqno, seqs
        );
    }
}

#[derive(Clone, Debug, Default)]
struct SharedWriter {
    output: Arc<Mutex<Vec<u8>>>,
}

impl SharedWriter {
    fn snapshot(&self) -> Vec<u8> {
        self.output.lock().unwrap().clone()
    }

    fn clear(&self) {
        self.output.lock().unwrap().clear();
    }
}

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.output.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn wait_for_writer_output(writer: &SharedWriter, expected: &[u8]) {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let actual = writer.snapshot();
        if actual == expected {
            return;
        }
        if Instant::now() >= deadline {
            assert_eq!(actual.as_slice(), expected);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn raw_text_keeps_bytes_and_key_order_with_a_stalled_writer() {
    use crate::input::{KeyCode, KeyModifiers};
    use std::sync::mpsc;

    struct StalledWriter {
        output: SharedWriter,
        entered: mpsc::Sender<()>,
        release: Option<mpsc::Receiver<()>>,
    }
    impl Write for StalledWriter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            if let Some(release) = self.release.take() {
                self.entered.send(()).unwrap();
                release.recv().unwrap();
            }
            self.output.write(data)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let output = SharedWriter::default();
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let writer = StalledWriter {
        output: output.clone(),
        entered: entered_tx,
        release: Some(release_rx),
    };
    let handle = std::thread::spawn(move || {
        let mut term = TestTerm::new_with_writer(5, 20, 0, Box::new(writer));
        term.advance_bytes(b"\x1b[?2004h");
        term.send_text("raw\r\n\x1b[200~\x1b[201~").unwrap();
        term.key_down(KeyCode::Char('K'), KeyModifiers::NONE)
            .unwrap();
        term.send_text("last").unwrap();
        done_tx.send(()).unwrap();
    });
    entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    let returned_while_stalled = done_rx.recv_timeout(Duration::from_millis(200)).is_ok();
    // Release before asserting, so a regression never leaves a blocked thread.
    release_tx.send(()).unwrap();
    handle.join().unwrap();
    assert!(returned_while_stalled);
    wait_for_writer_output(&output, b"raw\r\n\x1b[200~\x1b[201~Klast");
}

impl Deref for TestTerm {
    type Target = Terminal;

    fn deref(&self) -> &Terminal {
        &self.term
    }
}

impl DerefMut for TestTerm {
    fn deref_mut(&mut self) -> &mut Terminal {
        &mut self.term
    }
}

/// Asserts that both line slices match according to the
/// selected flags.
fn assert_lines_equal(
    file: &str,
    line_no: u32,
    lines: &[Line],
    expect_lines: &[Line],
    compare: Compare,
) {
    let mut expect_iter = expect_lines.iter();

    println!("actual_lines:");
    for line in lines {
        println!("[{}]", line.as_str());
    }
    println!("expect_lines");
    for line in expect_lines {
        println!("[{}]", line.as_str());
    }

    for (idx, line) in lines.iter().enumerate() {
        let expect = match expect_iter.next() {
            Some(e) => e,
            None => break,
        };

        if compare.contains(Compare::ATTRS) {
            let line_attrs: Vec<_> = line.visible_cells().map(|c| c.attrs().clone()).collect();
            let expect_attrs: Vec<_> = expect.visible_cells().map(|c| c.attrs().clone()).collect();
            assert_eq!(
                expect_attrs,
                line_attrs,
                "{}:{}: line {} `{}` attrs didn't match (left=expected, right=actual)",
                file,
                line_no,
                idx,
                line.as_str()
            );
        }
        if compare.contains(Compare::TEXT) {
            let line_str = line.as_str();
            let expect_str = expect.as_str();
            assert_eq!(
                line_str,
                expect_str,
                "{}:{}: line {} text didn't match '{}' vs '{}'",
                file,
                line_no,
                idx,
                line_str.escape_default(),
                expect_str.escape_default()
            );
        }
    }

    assert_eq!(
        lines.len(),
        expect_lines.len(),
        "{}:{}: expectation has wrong number of lines",
        file,
        line_no
    );
}

bitflags! {
    struct Compare : u8{
        const TEXT = 1;
        const ATTRS = 2;
        const DIRTY = 4;
    }
}

fn print_all_lines(term: &Terminal) {
    let screen = term.screen();

    println!("whole screen contents are:");
    screen.for_each_phys_line(|_, line| {
        println!("[{}]", line.as_str());
    });
}

fn print_visible_lines(term: &Terminal) {
    let screen = term.screen();

    println!("screen contents are:");
    for line in screen.visible_lines().iter() {
        println!("[{}]", line.as_str());
    }
}

/// Asserts that the visible lines of the terminal have the
/// same character contents as the expected lines.
/// The other cell attributes are not compared; this is
/// a convenience for writing visually understandable tests.
fn assert_visible_contents(term: &Terminal, file: &str, line: u32, expect_lines: &[&str]) {
    print_visible_lines(term);
    let screen = term.screen();

    let expect: Vec<Line> = expect_lines.iter().map(|s| (*s).into()).collect();

    assert_lines_equal(file, line, &screen.visible_lines(), &expect, Compare::TEXT);
}

fn assert_all_contents(term: &Terminal, file: &str, line: u32, expect_lines: &[&str]) {
    print_all_lines(term);
    let screen = term.screen();

    let expect: Vec<Line> = expect_lines.iter().map(|s| (*s).into()).collect();

    assert_lines_equal(file, line, &screen.all_lines(), &expect, Compare::TEXT);
}

#[test]
fn test_semantic_1539() {
    use wezterm_escape_parser::osc::FinalTermSemanticPrompt;
    let mut term = TestTerm::new(5, 10, 0);
    term.print(format!(
        "{}prompt\r\nwoot",
        OperatingSystemCommand::FinalTermSemanticPrompt(
            FinalTermSemanticPrompt::MarkEndOfPromptAndStartOfInputUntilEndOfLine
        )
    ));

    assert_visible_contents(&term, file!(), line!(), &["prompt", "woot", "", "", ""]);

    k9::snapshot!(
        term.get_semantic_zones().unwrap(),
        "
[
    SemanticZone {
        start_y: 0,
        start_x: 0,
        end_y: 0,
        end_x: 5,
        semantic_type: Input,
    },
    SemanticZone {
        start_y: 1,
        start_x: 0,
        end_y: 1,
        end_x: 3,
        semantic_type: Output,
    },
]
"
    );
}

#[test]
fn test_semantic() {
    use wezterm_escape_parser::osc::FinalTermSemanticPrompt;
    let mut term = TestTerm::new(5, 10, 0);
    term.print("hello");
    term.print(format!(
        "{}",
        OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::FreshLine)
    ));
    term.print("there");

    assert_visible_contents(&term, file!(), line!(), &["hello", "there", "", "", ""]);

    term.cup(0, 2);
    term.print(format!(
        "{}",
        OperatingSystemCommand::FinalTermSemanticPrompt(FinalTermSemanticPrompt::FreshLine)
    ));
    term.print("three");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["hello", "there", "three", "", ""],
    );

    k9::snapshot!(
        term.get_semantic_zones().unwrap(),
        "
[
    SemanticZone {
        start_y: 0,
        start_x: 0,
        end_y: 2,
        end_x: 4,
        semantic_type: Output,
    },
]
"
    );

    term.print(format!(
        "{}",
        OperatingSystemCommand::FinalTermSemanticPrompt(
            FinalTermSemanticPrompt::FreshLineAndStartPrompt {
                aid: None,
                cl: None,
                redraw: true,
            }
        )
    ));
    term.print("> ");
    term.print(format!(
        "{}",
        OperatingSystemCommand::FinalTermSemanticPrompt(
            FinalTermSemanticPrompt::MarkEndOfPromptAndStartOfInputUntilNextMarker
        )
    ));
    term.print("ls -l\r\n");
    term.print(format!(
        "{}",
        OperatingSystemCommand::FinalTermSemanticPrompt(
            FinalTermSemanticPrompt::MarkEndOfInputAndStartOfOutput { aid: None }
        )
    ));
    term.print("some file");

    let output = CellAttributes::default();
    let mut input = CellAttributes::default();
    input.set_semantic_type(SemanticType::Input);

    let mut prompt_line = Line::from_text("> ls -l", &output, SEQ_ZERO, None);
    for i in 0..2 {
        prompt_line.cells_mut()[i]
            .attrs_mut()
            .set_semantic_type(SemanticType::Prompt);
    }
    for i in 2..7 {
        prompt_line.cells_mut()[i]
            .attrs_mut()
            .set_semantic_type(SemanticType::Input);
    }

    k9::snapshot!(
        term.get_semantic_zones().unwrap(),
        "
[
    SemanticZone {
        start_y: 0,
        start_x: 0,
        end_y: 2,
        end_x: 4,
        semantic_type: Output,
    },
    SemanticZone {
        start_y: 3,
        start_x: 0,
        end_y: 3,
        end_x: 1,
        semantic_type: Prompt,
    },
    SemanticZone {
        start_y: 3,
        start_x: 2,
        end_y: 3,
        end_x: 6,
        semantic_type: Input,
    },
    SemanticZone {
        start_y: 4,
        start_x: 0,
        end_y: 4,
        end_x: 8,
        semantic_type: Output,
    },
]
"
    );

    assert_lines_equal(
        file!(),
        line!(),
        &term.screen().visible_lines(),
        &[
            Line::from_text("hello", &output, SEQ_ZERO, None),
            Line::from_text("there", &output, SEQ_ZERO, None),
            Line::from_text("three", &output, SEQ_ZERO, None),
            prompt_line,
            Line::from_text("some file", &output, SEQ_ZERO, None),
        ],
        Compare::TEXT | Compare::ATTRS,
    );
}

#[test]
fn issue_1161() {
    let mut term = TestTerm::new(1, 5, 0);
    term.print("x\u{3000}x");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &[
            // U+3000 is ideographic space, a double-width space
            "x\u{3000}x",
        ],
    );
}

#[test]
fn basic_output() {
    let mut term = TestTerm::new(5, 10, 0);

    term.cup(1, 1);

    term.set_auto_wrap(false);
    term.print("hello, world!");
    assert_visible_contents(&term, file!(), line!(), &["", " hello, w!", "", "", ""]);

    term.set_auto_wrap(true);
    term.erase_in_display(EraseInDisplay::EraseToStartOfDisplay);
    term.cup(1, 1);
    term.print("hello, world!");
    assert_visible_contents(&term, file!(), line!(), &["", " hello, wo", "rld!", "", ""]);

    term.erase_in_display(EraseInDisplay::EraseToStartOfDisplay);
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["", "          ", "     ", "", ""],
    );

    term.cup(0, 2);
    term.print("woot");
    term.cup(2, 2);
    term.erase_in_line(EraseInLine::EraseToEndOfLine);
    assert_visible_contents(&term, file!(), line!(), &["", "          ", "wo", "", ""]);

    term.erase_in_line(EraseInLine::EraseToStartOfLine);
    assert_visible_contents(&term, file!(), line!(), &["", "          ", "   ", "", ""]);
}

/// Ensure that we dirty lines as the cursor is moved around, otherwise
/// the renderer won't draw the cursor in the right place
#[test]
fn cursor_movement_damage() {
    let mut term = TestTerm::new(2, 3, 0);

    let seqno = term.current_seqno();
    term.print("fooo.");
    assert_visible_contents(&term, file!(), line!(), &["foo", "o."]);
    term.assert_cursor_pos(2, 1, None, None);
    term.assert_dirty_lines(seqno, &[0, 1], None);

    term.cup(0, 1);

    let seqno = term.current_seqno();
    term.print("\x08");
    term.assert_cursor_pos(0, 1, Some("BS doesn't change the line"), Some(seqno));
    // Since we didn't move, the line isn't dirty
    term.assert_dirty_lines(seqno, &[], None);

    let seqno = term.current_seqno();
    term.cup(0, 0);
    term.assert_dirty_lines(
        seqno,
        &[],
        Some("cursor movement no longer dirties old and new lines"),
    );
    term.assert_cursor_pos(0, 0, None, None);
}
const NUM_COLS: usize = 3;

#[test]
fn scroll_up_within_left_and_right_margins() {
    let ones = "1".repeat(NUM_COLS);
    let twos = "2".repeat(NUM_COLS);
    let threes = "3".repeat(NUM_COLS);
    let fours = "4".repeat(NUM_COLS + 2);
    let fives = "5".repeat(NUM_COLS);

    let mut term = TestTerm::new(5, NUM_COLS + 2, 0);

    term.print(&ones);
    term.print("\r\n");
    term.print(&twos);
    term.print("\r\n");
    term.print(&threes);
    term.print("\r\n");
    term.print(&fours);
    term.print("\r\n");
    term.print(&fives);

    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "222", "333", "44444", "555"],
    );

    term.set_mode("?69", true); // allow left/right margins to be set
    term.set_left_and_right_margins(1, NUM_COLS + 1);
    term.set_scroll_region(2, 4);
    term.cup(1, 4);
    term.print("\n");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &[
            "111",
            "222",
            &format!("3{}", "4".repeat(NUM_COLS + 1)),
            &format!("4{}", "5".repeat(NUM_COLS - 1)),
            &format!("5{}", " ".repeat(NUM_COLS - 1)),
        ],
    );
}

#[test]
fn scroll_down_within_left_and_right_margins() {
    let ones = "1".repeat(NUM_COLS);
    let twos = "2".repeat(NUM_COLS);
    let threes = "3".repeat(NUM_COLS);
    let fours = "4".repeat(NUM_COLS + 2);
    let fives = "5".repeat(NUM_COLS);

    let mut term = TestTerm::new(5, NUM_COLS + 2, 0);

    term.print(&ones);
    term.print("\r\n");
    term.print(&twos);
    term.print("\r\n");
    term.print(&threes);
    term.print("\r\n");
    term.print(&fours);
    term.print("\r\n");
    term.print(&fives);

    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "222", "333", "44444", "555"],
    );

    term.set_mode("?69", true); // allow left/right margins to be set
    term.set_left_and_right_margins(1, NUM_COLS + 1);
    term.set_scroll_region(2, 5);
    term.cup(1, 2);

    // IL: Insert Line
    term.print(CSI);
    term.print("L");

    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &[
            "111",
            "222",
            &format!("3{}", " ".repeat(NUM_COLS - 1)),
            &format!("4{}", "3".repeat(NUM_COLS - 1)),
            &format!("5{}", "4".repeat(NUM_COLS + 1)),
        ],
    );
}

/// Replicates a bug I initially found via:
/// $ vim
/// :help
/// PageDown
#[test]
fn test_delete_lines() {
    let mut term = TestTerm::new(5, 3, 0);

    let seqno = term.current_seqno();
    term.print("111\r\n222\r\n333\r\n444\r\n555");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "222", "333", "444", "555"],
    );
    term.assert_dirty_lines(seqno, &[0, 1, 2, 3, 4], None);
    term.cup(0, 1);

    let seqno = term.current_seqno();
    term.assert_dirty_lines(seqno, &[], None);
    term.delete_lines(2);
    assert_visible_contents(&term, file!(), line!(), &["111", "444", "555", "", ""]);
    term.assert_dirty_lines(seqno, &[1, 2, 3, 4], None);

    term.cup(0, 3);
    term.print("aaa\r\nbbb");
    term.cup(0, 1);

    let seqno = term.current_seqno();
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "444", "555", "aaa", "bbb"],
    );

    // test with a scroll region smaller than the screen
    term.set_scroll_region(1, 3);
    term.cup(0, 1);
    print_all_lines(&term);
    term.delete_lines(2);

    assert_visible_contents(&term, file!(), line!(), &["111", "aaa", "", "", "bbb"]);
    term.assert_dirty_lines(seqno, &[1, 2, 3], None);

    // expand the scroll region to fill the screen
    term.set_scroll_region(0, 4);

    let seqno = term.current_seqno();
    print_all_lines(&term);
    term.delete_lines(1);

    assert_visible_contents(&term, file!(), line!(), &["aaa", "", "", "bbb", ""]);
    term.assert_dirty_lines(seqno, &[4], None);
}

/// Test DEC Special Graphics character set.
#[test]
fn test_dec_special_graphics() {
    let mut term = TestTerm::new(2, 50, 0);

    term.print("\u{1b}(0ABCabcdefghijklmnopqrstuvwxyzDEF\r\n\u{1b}(Bhello");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["ABC▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥DEF", "hello"],
    );

    term = TestTerm::new(2, 50, 0);
    term.print("\u{1b})0\u{0e}SO-ABCabcdefghijklmnopqrstuvwxyzDEF\r\n\u{0f}SI-hello");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["SO-ABC▒␉␌␍␊°±␤␋┘┐┌└┼⎺⎻─⎼⎽├┤┴┬│≤≥DEF", "SI-hello"],
    );
}

/// Test double-width / double-height sequences.
#[test]
fn test_dec_double_width() {
    let mut term = TestTerm::new(4, 50, 0);

    term.print("\u{1b}#3line1\r\nline2\u{1b}#4\r\nli\u{1b}#6ne3\r\n\u{1b}#5line4");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["line1", "line2", "line3", "line4"],
    );

    let lines = term.screen().visible_lines();
    assert!(lines[0].is_double_height_top());
    assert!(lines[1].is_double_height_bottom());
    assert!(lines[2].is_double_width());
    assert!(lines[3].is_single_width());
}

/// This test skips over an edge case with cursor positioning,
/// while sizing down, but tries to trip over the same edge
/// case while sizing back up again
#[test]
fn test_resize_2162_by_2_then_up_1() {
    let num_lines = 4;
    let num_cols = 20;

    let mut term = TestTerm::new(num_lines, num_cols, 0);
    term.print("some long long text");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    term.assert_cursor_pos(19, 0, None, Some(0));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols - 2,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long tex", "t", "", ""],
    );
    eprintln!("check cursor pos 2");
    term.assert_cursor_pos(1, 1, None, Some(6));
    term.resize(TerminalSize {
        rows: num_lines - 1,
        cols: num_cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(&term, file!(), line!(), &["some long long text", "", ""]);
    eprintln!("check cursor pos 3");
    term.assert_cursor_pos(19, 0, None, Some(7));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    eprintln!("check cursor pos 3");
    term.assert_cursor_pos(19, 0, None, Some(8));
}

/// This test skips over an edge case with cursor positioning,
/// so it passes even ahead of a fix for issue 2162.
#[test]
fn test_resize_2162_by_2() {
    let num_lines = 4;
    let num_cols = 20;

    let mut term = TestTerm::new(num_lines, num_cols, 0);
    term.print("some long long text");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    term.assert_cursor_pos(19, 0, None, Some(0));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols - 2,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long tex", "t", "", ""],
    );
    eprintln!("check cursor pos 2");
    term.assert_cursor_pos(1, 1, None, Some(6));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    eprintln!("check cursor pos 3");
    term.assert_cursor_pos(19, 0, None, Some(7));
}

/// This case tickles an edge case where the cursor ends
/// up drifting away from where the line wraps and ends up
/// in the wrong place
#[test]
fn test_resize_2162() {
    let num_lines = 4;
    let num_cols = 20;

    let mut term = TestTerm::new(num_lines, num_cols, 0);
    term.print("some long long text");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    term.assert_cursor_pos(19, 0, None, Some(0));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols - 1,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    eprintln!("check cursor pos 2");
    term.assert_cursor_pos(19, 0, None, Some(6));
    term.resize(TerminalSize {
        rows: num_lines,
        cols: num_cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["some long long text", "", "", ""],
    );
    eprintln!("check cursor pos 3");
    term.assert_cursor_pos(19, 0, None, Some(7));
}

/// Issue 482: shrinking the window must not push the blank rows that pad
/// out the viewport into scrollback. Before the fix, shrinking pushed the
/// prompt into scrollback, the cursor row went negative and was clamped,
/// the shell redrew the prompt lower on SIGWINCH, and growing the window
/// again revealed the stale copy above the live prompt.
#[test]
fn test_resize_482_shrink_keeps_blanks_out_of_scrollback() {
    let mut term = TestTerm::new(8, 20, 100);
    term.print("prompt line\r\n> ");
    term.assert_cursor_pos(2, 1, None, None);

    term.resize(TerminalSize {
        rows: 4,
        cols: 20,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });

    assert_all_contents(&term, file!(), line!(), &["prompt line", "> ", "", ""]);
    term.assert_cursor_pos(2, 1, None, None);

    term.resize(TerminalSize {
        rows: 8,
        cols: 20,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });

    assert_all_contents(
        &term,
        file!(),
        line!(),
        &["prompt line", "> ", "", "", "", "", "", ""],
    );
    term.assert_cursor_pos(2, 1, None, None);
}

/// Issue 482: repeated maximize/restore cycles must not accumulate
/// scrollback rows or move the cursor away from the prompt.
#[test]
fn test_resize_482_zoom_cycles_do_not_accumulate_scrollback() {
    let mut term = TestTerm::new(8, 20, 100);
    term.print("one\r\ntwo\r\nthree\r\n> ");
    term.assert_cursor_pos(2, 3, None, None);

    for _ in 0..3 {
        term.resize(TerminalSize {
            rows: 4,
            cols: 20,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        });
        term.resize(TerminalSize {
            rows: 8,
            cols: 20,
            pixel_width: 0,
            pixel_height: 0,
            dpi: 0,
        });
    }

    assert_all_contents(
        &term,
        file!(),
        line!(),
        &["one", "two", "three", "> ", "", "", "", ""],
    );
    term.assert_cursor_pos(2, 3, None, None);
}

/// Issue 482 guard: the shrink-time pruning of trailing blank rows must
/// never eat real scrollback history; growing back reveals it unchanged.
#[test]
fn test_resize_482_shrink_with_history_preserves_content() {
    let mut term = TestTerm::new(4, 20, 100);
    term.print("a\r\nb\r\nc\r\nd\r\ne\r\nf");
    assert_all_contents(&term, file!(), line!(), &["a", "b", "c", "d", "e", "f"]);
    term.assert_cursor_pos(1, 3, None, None);

    term.resize(TerminalSize {
        rows: 2,
        cols: 20,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(&term, file!(), line!(), &["e", "f"]);
    term.assert_cursor_pos(1, 1, None, None);

    term.resize(TerminalSize {
        rows: 4,
        cols: 20,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_all_contents(&term, file!(), line!(), &["a", "b", "c", "d", "e", "f"]);
    term.assert_cursor_pos(1, 3, None, None);
}

/// Test the behavior of wrapped lines when we resize the terminal
/// wider and then narrower.
#[test]
fn test_resize_wrap() {
    const LINES: usize = 8;
    let mut term = TestTerm::new(LINES, 4, 0);
    term.print("111\r\n2222aa\r\n333\r\n");
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222", "aa", "333", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 5,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222a", "a", "333", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222aa", "333", "", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 7,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222aa", "333", "", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 8,
        ..Default::default()
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222aa", "333", "", "", "", "", ""],
    );

    // Resize smaller again
    term.resize(TerminalSize {
        rows: LINES,
        cols: 7,
        ..Default::default()
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222aa", "333", "", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222aa", "333", "", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 5,
        ..Default::default()
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222a", "a", "333", "", "", "", ""],
    );
    term.resize(TerminalSize {
        rows: LINES,
        cols: 4,
        ..Default::default()
    });
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["111", "2222", "aa", "333", "", "", "", ""],
    );
}

/// Regression for cursor reflow corruption fix (#301 / #309): when a wrapped
/// line is resized **wider** by exactly the right amount, the cursor would
/// otherwise land in column 0 of a continuation row that no longer exists.
/// The fix in `Screen::rewrap_lines` pulls the cursor back to the end of the
/// prior physical row in that case (and to the original cursor_x when
/// resizing narrower). Asserts cursor position, not just visible text.
#[test]
fn test_resize_wrap_cursor_lands_at_column_zero() {
    const LINES: usize = 6;
    let mut term = TestTerm::new(LINES, 4, 0);

    // Fill row 0 exactly with 4 chars, then wrap "ab" onto row 1 — the
    // logical cursor x is now 6, sitting at row 1 col 2.
    term.print("1234ab");
    term.assert_cursor_pos(
        2,
        1,
        Some("baseline before resize: cursor on continuation row"),
        None,
    );

    // Widen to 6 cols: 6 fits exactly on a single row.
    // Without the fix the cursor would round-trip to (0, 1) — i.e. below the
    // now-single-row content. The fix snaps it to the end of the merged row.
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["1234ab", "", "", "", "", ""]);
    term.assert_cursor_pos(
        6,
        0,
        Some("after widen to exact fit, cursor sticks to end of merged line"),
        None,
    );

    // Narrow back to 4 cols: line wraps to "1234" + "ab" and the cursor must
    // end up after "ab" again, not stranded at column 0 of an empty row.
    term.resize(TerminalSize {
        rows: LINES,
        cols: 4,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["1234", "ab", "", "", "", ""]);
    term.assert_cursor_pos(
        2,
        1,
        Some("after narrow back, cursor returns to end of continuation row"),
        None,
    );
}

#[test]
fn test_resize_wrap_issue_971() {
    const LINES: usize = 4;
    let mut term = TestTerm::new(LINES, 4, 0);
    term.print("====\r\nSS\r\n");
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
}

#[test]
fn test_resize_wrap_sgc_issue_978() {
    const LINES: usize = 4;
    let mut term = TestTerm::new(LINES, 4, 0);
    term.print("\u{1b}(0qqqq\u{1b}(B\r\nSS\r\n");
    assert_visible_contents(&term, file!(), line!(), &["────", "SS", "", ""]);
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["────", "SS", "", ""]);
}

#[test]
fn test_resize_wrap_dectcm_issue_978() {
    const LINES: usize = 4;
    let mut term = TestTerm::new(LINES, 4, 0);
    term.print("\u{1b}[?25l====\u{1b}[?25h\r\nSS\r\n");
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
}

#[test]
fn test_resize_wrap_escape_code_issue_978() {
    const LINES: usize = 4;
    let mut term = TestTerm::new(LINES, 4, 0);
    term.print("====\u{1b}[0m\r\nSS\r\n");
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
    term.resize(TerminalSize {
        rows: LINES,
        cols: 6,
        ..Default::default()
    });
    assert_visible_contents(&term, file!(), line!(), &["====", "SS", "", ""]);
}

#[test]
fn test_scrollup() {
    let mut term = TestTerm::new(2, 1, 4);
    term.print("1\n");
    assert_all_contents(&term, file!(), line!(), &["1", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 0);

    term.print("2\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 1);

    term.print("3\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "3", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 2);

    term.print("4\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "3", "4", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 3);

    term.print("5\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "3", "4", "5", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 4);

    term.print("6\n");
    assert_all_contents(&term, file!(), line!(), &["2", "3", "4", "5", "6", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 5);

    term.print("7\n");
    assert_all_contents(&term, file!(), line!(), &["3", "4", "5", "6", "7", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 6);

    term.print("8\n");
    assert_all_contents(&term, file!(), line!(), &["4", "5", "6", "7", "8", ""]);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 7);
}

#[test]
fn test_ri() {
    let mut term = TestTerm::new(3, 1, 10);
    term.print("1\n\u{8d}\n");
    assert_all_contents(&term, file!(), line!(), &["1", "", ""]);
}

#[test]
fn test_scroll_margins() {
    let mut term = TestTerm::new(3, 1, 10);
    term.print("1\n2\n3\n4\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "3", "4", ""]);

    let margins = CSI::Cursor(wezterm_escape_parser::csi::Cursor::SetTopAndBottomMargins {
        top: OneBased::new(1),
        bottom: OneBased::new(2),
    });
    term.print(format!("{}", margins));

    term.print("z\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "z", "4", ""]);

    term.print("a\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "z", "a", "", ""]);

    term.cup(0, 1);
    term.print("W\n");
    assert_all_contents(&term, file!(), line!(), &["1", "2", "z", "a", "W", "", ""]);
}

#[test]
fn test_emoji_with_modifier() {
    let waving_hand = "\u{1f44b}";
    let waving_hand_dark_tone = "\u{1f44b}\u{1f3ff}";

    let mut term = TestTerm::new(3, 5, 0);
    term.print(waving_hand);
    term.print("\r\n");
    term.print(waving_hand_dark_tone);

    assert_all_contents(
        &term,
        file!(),
        line!(),
        &[waving_hand, waving_hand_dark_tone, ""],
    );
}

#[test]
fn test_1573() {
    let sequence = "\u{1112}\u{1161}\u{11ab}";

    let mut term = TestTerm::new(2, 5, 0);
    term.print(sequence);
    term.print("\r\n");

    assert_all_contents(&term, file!(), line!(), &[sequence, ""]);

    use unicode_normalization::UnicodeNormalization;
    let recomposed: String = sequence.nfc().collect();
    assert_eq!(recomposed, "\u{d55c}");

    use finl_unicode::grapheme_clusters::Graphemes;
    let graphemes: Vec<_> = Graphemes::new(sequence).collect();
    assert_eq!(graphemes, vec![sequence]);
}

#[test]
fn test_region_scroll() {
    let mut term = TestTerm::new(5, 1, 10);
    term.print("1\n2\n3\n4\n5");

    // Test scroll region that doesn't start on first row, scrollback not used
    term.set_scroll_region(1, 2);
    term.cup(0, 2);
    let seqno = term.current_seqno();
    term.print("\na");
    assert_all_contents(&term, file!(), line!(), &["1", "3", "a", "4", "5"]);
    term.assert_dirty_lines(seqno, &[1, 2], None);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 0);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 4);

    // Scroll region starting on first row, but is smaller than screen (see #6099)
    //  Scrollback will be used, which means lines below the scroll region
    //  have their stable index invalidated, and so need to be marked dirty
    term.set_scroll_region(0, 1);
    term.cup(0, 1);
    let seqno = term.current_seqno();
    term.print("\nb");
    assert_all_contents(&term, file!(), line!(), &["1", "3", "b", "a", "4", "5"]);
    term.assert_dirty_lines(seqno, &[2, 3, 4, 5], None);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 1);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 5);

    // Test deletion of more lines than exist in scroll region
    term.cup(0, 1);
    let seqno = term.current_seqno();
    term.delete_lines(3);
    assert_all_contents(&term, file!(), line!(), &["1", "3", "", "a", "4", "5"]);
    term.assert_dirty_lines(seqno, &[2], None);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 1);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 5);

    // Return to normal, entire-screen scrolling, optimal number of lines marked dirty
    term.set_scroll_region(0, 4);
    term.cup(0, 4);
    let seqno = term.current_seqno();
    term.print("\nX");
    assert_all_contents(&term, file!(), line!(), &["1", "3", "", "a", "4", "5", "X"]);
    term.assert_dirty_lines(seqno, &[6], None);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 6);
}

#[test]
fn test_alt_screen_region_scroll() {
    // Test that scrollback is never used, and lines below the scroll region
    //  aren't made dirty or invalid. Only the scroll region is marked dirty.
    let mut term = TestTerm::new(5, 1, 10);
    term.print("M\no\nn\nk\ne\ny");

    // Enter alternate-screen mode, saving current state
    term.set_mode("?1049", true);
    term.print("1\n2\n3\n4\n5");

    // Test scroll region that doesn't start on first row
    term.set_scroll_region(1, 2);
    term.cup(0, 2);
    let seqno = term.current_seqno();
    term.print("\na");
    assert_all_contents(&term, file!(), line!(), &["1", "3", "a", "4", "5"]);
    term.assert_dirty_lines(seqno, &[1, 2], None);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 4);

    // Test scroll region that starts on first row, still no scrollback
    term.set_scroll_region(0, 1);
    term.cup(0, 1);
    let seqno = term.current_seqno();
    term.print("\nb");
    assert_all_contents(&term, file!(), line!(), &["3", "b", "a", "4", "5"]);
    term.assert_dirty_lines(seqno, &[0, 1], None);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 4);

    // Return to normal, entire-screen scrolling
    //  Not optimal, the entire screen is marked dirty for every line scrolled
    term.set_scroll_region(0, 4);
    term.cup(0, 4);
    let seqno = term.current_seqno();
    term.print("\nX");
    assert_all_contents(&term, file!(), line!(), &["b", "a", "4", "5", "X"]);
    term.assert_dirty_lines(seqno, &[0, 1, 2, 3, 4], None);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 4);

    // Leave alternate-mode and ensure screen is restored, with all lines marked dirty
    let seqno = term.current_seqno();
    term.set_mode("?1049", false);
    assert_all_contents(&term, file!(), line!(), &["M", "o", "n", "k", "e", "y"]);
    term.assert_dirty_lines(seqno, &[0, 1, 2, 3, 4], None);
    assert_eq!(term.screen().visible_row_to_stable_row(0), 1);
}

#[test]
fn test_region_scrollback_limit() {
    // Ensure scrollback is truncated properly, when it reaches the line limit
    let mut term = TestTerm::new(4, 1, 2);
    term.print("1\n2\n3\n4");
    term.set_scroll_region(0, 1);
    term.cup(0, 1);

    let seqno = term.current_seqno();
    term.print("A\nB\nC\nD");
    assert_all_contents(&term, file!(), line!(), &["A", "B", "C", "D", "3", "4"]);
    term.assert_dirty_lines(seqno, &[0, 1, 2, 3, 4, 5], None);
    assert_eq!(term.screen().visible_row_to_stable_row(4), 7);
}

#[test]
fn test_hyperlinks() {
    let mut term = TestTerm::new(3, 5, 0);
    let link = Arc::new(Hyperlink::new("http://example.com"));
    term.hyperlink(&link);
    term.print("hello");
    term.hyperlink_off();

    let mut linked = CellAttributes::default();
    linked.set_hyperlink(Some(Arc::clone(&link)));

    assert_lines_equal(
        file!(),
        line!(),
        &term.screen().visible_lines(),
        &[
            Line::from_text("hello", &linked, SEQ_ZERO, None),
            "".into(),
            "".into(),
        ],
        Compare::TEXT | Compare::ATTRS,
    );

    term.hyperlink(&link);
    term.print("he");
    // Resetting pen should not reset the link
    term.print("\x1b[m");
    term.print("y!!");

    assert_lines_equal(
        file!(),
        line!(),
        &term.screen().visible_lines(),
        &[
            Line::from_text_with_wrapped_last_col("hello", &linked, SEQ_ZERO),
            Line::from_text("hey!!", &linked, SEQ_ZERO, None),
            "".into(),
        ],
        Compare::TEXT | Compare::ATTRS,
    );

    let otherlink = Arc::new(Hyperlink::new_with_id("http://example.com/other", "w00t"));

    // Switching link and turning it off
    term.hyperlink(&otherlink);
    term.print("wo");
    // soft reset also disables hyperlink attribute
    term.soft_reset();
    term.print("00t");

    let mut partial_line = Line::from_text("wo00t", &CellAttributes::default(), SEQ_ZERO, None);
    partial_line.set_cell(
        0,
        Cell::new(
            'w',
            CellAttributes::default()
                .set_hyperlink(Some(Arc::clone(&otherlink)))
                .clone(),
        ),
        SEQ_ZERO,
    );
    partial_line.set_cell(
        1,
        Cell::new(
            'o',
            CellAttributes::default()
                .set_hyperlink(Some(Arc::clone(&otherlink)))
                .clone(),
        ),
        SEQ_ZERO,
    );

    assert_lines_equal(
        file!(),
        line!(),
        &term.screen().visible_lines(),
        &[
            Line::from_text_with_wrapped_last_col("hello", &linked, SEQ_ZERO),
            Line::from_text_with_wrapped_last_col("hey!!", &linked, SEQ_ZERO),
            partial_line,
        ],
        Compare::TEXT | Compare::ATTRS,
    );
}

// ========== Primary Screen Peek Tests ==========

#[test]
fn test_primary_peek_basic() {
    // Basic: set peek in alt screen, peek should be invalid after exiting alt screen
    let mut term = TestTerm::new(5, 10, 100);
    term.print("line1\nline2\nline3\nline4\nline5");

    // Enter alt screen
    term.set_mode("?1049", true);
    assert!(term.is_alt_screen_active());
    assert!(!term.is_primary_peek());

    // Set peek
    term.set_primary_peek(true);
    assert!(term.is_primary_peek());

    // Exit alt screen → peek should automatically become invalid (is_primary_peek checks alt screen state)
    term.set_mode("?1049", false);
    assert!(!term.is_alt_screen_active());
    assert!(!term.is_primary_peek());
}

#[test]
fn test_primary_peek_cleared_on_decset_exit() {
    // Clear primary_peek flag when DECSET 1049 exits alt screen
    let mut term = TestTerm::new(5, 10, 100);
    term.print("hello");
    term.set_mode("?1049", true);
    term.set_primary_peek(true);
    assert!(term.is_primary_peek());

    // DECSET 1049 reset
    term.set_mode("?1049", false);
    // The flag itself should be cleared, not just is_primary_peek() returning false
    // Re-entering alt screen should not have residual peek
    term.set_mode("?1049", true);
    assert!(
        !term.is_primary_peek(),
        "peek flag should not leak to new alt screen session"
    );
}

#[test]
fn test_primary_peek_cleared_on_soft_reset() {
    // Soft Reset (DECSTR) should clear primary_peek flag
    let mut term = TestTerm::new(5, 10, 100);
    term.print("hello");
    term.set_mode("?1049", true);
    term.set_primary_peek(true);
    assert!(term.is_primary_peek());

    // Soft Reset
    term.soft_reset();
    // Soft Reset exits alt screen, peek flag should be cleared
    assert!(
        !term.is_primary_peek(),
        "peek should not remain after soft reset"
    );

    // Re-entering alt screen should not have residual peek
    term.set_mode("?1049", true);
    assert!(
        !term.is_primary_peek(),
        "re-entering alt screen after soft reset should not trigger peek"
    );
}

#[test]
fn test_primary_peek_not_active_outside_alt_screen() {
    // is_primary_peek should always return false outside alt screen
    let mut term = TestTerm::new(5, 10, 100);
    term.print("hello");
    assert!(!term.is_alt_screen_active());

    // Even if manually setting flag, is_primary_peek returns false
    term.set_primary_peek(true);
    assert!(
        !term.is_primary_peek(),
        "peek should not activate outside alt screen"
    );
}

#[test]
fn test_primary_peek_renders_primary_screen() {
    // Peek mode should display primary screen content
    // Note: \n is pure LF, no CR, need to use \r\n to return cursor to line start
    let mut term = TestTerm::new(3, 10, 100);
    term.print("primary1\r\nprimary2\r\nprimary3");

    // Enter alt screen, content becomes empty
    term.set_mode("?1049", true);
    term.print("alt1\r\nalt2\r\nalt3");

    // Enable peek → should see primary screen
    term.set_primary_peek(true);
    assert!(term.is_primary_peek());

    // Verify primary_screen() still has original content
    let primary_lines = term.primary_screen().visible_lines();
    let first_line = primary_lines[0].as_str();
    assert!(
        first_line.contains("primary1"),
        "peek should be able to access primary screen content"
    );
}

#[test]
fn test_primary_peek_no_leak_across_sessions() {
    // Multiple in/out of alt screen, peek should not leak
    let mut term = TestTerm::new(5, 10, 100);
    term.print("data");

    for _ in 0..3 {
        term.set_mode("?1049", true);
        assert!(
            !term.is_primary_peek(),
            "peek should be false when entering alt screen"
        );
        term.set_primary_peek(true);
        assert!(term.is_primary_peek());
        term.set_mode("?1049", false);
        assert!(!term.is_primary_peek());
    }

    // Finally confirm no residual
    term.set_mode("?1049", true);
    assert!(
        !term.is_primary_peek(),
        "peek should not remain after multiple rounds"
    );
}

#[test]
fn test_cursor_visible_restored_after_alt_screen() {
    let mut term = TestTerm::new(5, 10, 100);

    // Cursor starts visible
    assert_eq!(term.cursor_pos().visibility, CursorVisibility::Visible);

    // Enter alt screen, hide cursor in it
    term.set_mode("?1049", true);
    assert!(term.is_alt_screen_active());
    term.set_mode("?25", false);
    assert_eq!(term.cursor_pos().visibility, CursorVisibility::Hidden);

    // Exit alt screen -- cursor must be restored to visible
    term.set_mode("?1049", false);
    assert!(!term.is_alt_screen_active());
    assert_eq!(term.cursor_pos().visibility, CursorVisibility::Visible);
}

#[test]
fn cursor_shown_before_leaving_alt_screen_stays_visible() {
    // sshs (crossterm) hides the cursor, enters the alt screen, then shows
    // it and leaves: ?25l ?1049h .. ?25h ?1049l. xterm keeps it visible, so
    // the ssh session it then starts has a cursor (#631).
    let mut term = TestTerm::new(5, 10, 100);

    term.set_mode("?25", false);
    term.set_mode("?1049", true);
    term.set_mode("?25", true);
    term.set_mode("?1049", false);
    assert_eq!(term.cursor_pos().visibility, CursorVisibility::Visible);
}

#[test]
fn cursor_hidden_on_primary_and_untouched_in_alt_screen_stays_hidden() {
    let mut term = TestTerm::new(5, 10, 100);

    term.set_mode("?25", false);
    term.set_mode("?1049", true);
    term.set_mode("?1049", false);
    assert_eq!(term.cursor_pos().visibility, CursorVisibility::Hidden);
}

#[test]
fn full_reset_turns_off_modify_other_keys() {
    use crate::input::{KeyCode, KeyModifiers};

    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));
    // A TUI turns on modifyOtherKeys and exits without turning it off.
    term.print("\x1b[>4;2m");
    term.key_down(KeyCode::Char('i'), KeyModifiers::CTRL)
        .unwrap();
    wait_for_writer_output(&writer, b"\x1b[27;5;105~");
    writer.clear();
    // `reset` sends RIS; Ctrl+I is a plain Tab again.
    term.print("\x1bc");
    term.key_down(KeyCode::Char('i'), KeyModifiers::CTRL)
        .unwrap();
    wait_for_writer_output(&writer, b"\t");
}

#[test]
fn rectangle_checksum_requests_get_no_reply() {
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));
    term.print("secret");
    // DECRQCRA over the whole screen, then a DA1 query that is always
    // answered: only the DA1 reply may come back.
    term.print("\x1b[1;1;1;5;10*y\x1b[c");
    wait_for_writer_output(&writer, b"\x1b[?65;4;6;18;22;52c");
}

#[test]
fn shell_prompt_reset_stops_abandoned_mouse_reports() {
    use crate::input::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));
    let movement = MouseEvent {
        kind: MouseEventKind::Move,
        x: 2,
        y: 1,
        x_pixel_offset: 0,
        y_pixel_offset: 0,
        button: MouseButton::None,
        modifiers: KeyModifiers::NONE,
    };
    // A TUI that exits without DECRST leaves motion reporting active.
    term.print("\x1b[?1003;1006h");
    term.mouse_event(movement).unwrap();
    wait_for_writer_output(&writer, b"\x1b[<35;3;2M");
    assert!(term.is_mouse_grabbed());

    // This is the recovery sequence emitted by both managed prompt hooks.
    term.print("\x1b[?1000;1002;1003;1004;1005;1006;1007;1016l");
    writer.clear();
    term.mouse_event(MouseEvent { x: 3, ..movement }).unwrap();
    assert!(!term.is_mouse_grabbed());
    assert!(writer.snapshot().is_empty());

    // Starting another TUI can immediately request mouse input again.
    term.print("\x1b[?1003;1006h");
    term.mouse_event(movement).unwrap();
    wait_for_writer_output(&writer, b"\x1b[<35;3;2M");
}

#[test]
fn test_alternate_scroll_mode_marks_mouse_grabbed() {
    let mut term = TestTerm::new(5, 10, 100);
    assert!(!term.is_mouse_grabbed());

    term.set_mode("?1007", true);
    assert!(term.is_mouse_grabbed());

    term.set_mode("?1007", false);
    assert!(!term.is_mouse_grabbed());
}

#[test]
fn conemu_progress_preserves_paused_state() {
    let mut term = TestTerm::new(2, 10, 0);

    term.print("\x1b]9;4;3\x07");
    assert_eq!(term.get_progress(), Progress::Indeterminate);

    term.print("\x1b]9;4;4\x07");
    assert_eq!(term.get_progress(), Progress::Paused);

    term.print("\x1b]9;4;0\x07");
    assert_eq!(term.get_progress(), Progress::None);
}

#[test]
fn test_alternate_scroll_mode_cleared_on_soft_reset() {
    let mut term = TestTerm::new(5, 10, 100);
    term.set_mode("?1007", true);
    assert!(term.is_mouse_grabbed());

    term.soft_reset();
    assert!(!term.is_mouse_grabbed());
}

#[test]
fn refresh_focus_pulses_focus_in_and_restores_unfocused_state() {
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));

    term.set_mode("?1004", true);
    term.focus_changed(false);
    wait_for_writer_output(&writer, b"\x1b[I\x1b[O");

    writer.clear();
    term.refresh_focus(false);

    wait_for_writer_output(&writer, b"\x1b[I\x1b[O");
}

#[test]
fn refresh_focus_sends_only_focus_in_when_already_focused() {
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));

    term.set_mode("?1004", true);
    wait_for_writer_output(&writer, b"\x1b[I");

    writer.clear();
    term.refresh_focus(true);

    wait_for_writer_output(&writer, b"\x1b[I");
}

#[test]
fn enabling_focus_tracking_reports_current_focus() {
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));

    term.focus_changed(false);
    term.set_mode("?1004", true);
    wait_for_writer_output(&writer, b"\x1b[O");

    term.set_mode("?1004", false);
    term.focus_changed(true);
    writer.clear();
    term.set_mode("?1004", true);
    wait_for_writer_output(&writer, b"\x1b[I");
}

#[test]
fn osc_zero_and_two_set_window_title_with_both_terminators() {
    for osc in [0, 2] {
        for terminator in ["\x07", "\x1b\\"] {
            let mut term = TestTerm::new(5, 20, 0);
            let bytes = format!("\x1b]{osc};test-title{terminator}");
            term.advance_bytes(bytes.as_bytes());
            assert_eq!(term.get_title(), "test-title");
        }
    }
}

#[derive(Clone, Default)]
struct RecordingAlerts(Arc<Mutex<Vec<Alert>>>, Arc<Mutex<usize>>);

impl AlertHandler for RecordingAlerts {
    fn alert(&mut self, alert: Alert) {
        self.0.lock().unwrap().push(alert);
    }

    fn program_title_changed(&mut self) {
        *self.1.lock().unwrap() += 1;
    }
}

#[test]
fn notification_bodies_keep_semicolons() {
    // Agents put `;` in messages; OSC 9 used to drop the whole notification
    // and OSC 777 cut the body at the first one.
    let mut term = TestTerm::new(3, 20, 0);
    let alerts = RecordingAlerts::default();
    term.set_notification_handler(Box::new(alerts.clone()));

    term.print("\x1b]9;Build done; 3 warnings\x07");
    term.print("\x1b]777;notify;Claude Code;Done; 2 files changed\x07");

    let toasts: Vec<Alert> = alerts
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|alert| matches!(alert, Alert::ToastNotification { .. }))
        .cloned()
        .collect();
    assert_eq!(
        toasts,
        vec![
            Alert::ToastNotification {
                title: None,
                body: "Build done; 3 warnings".to_string(),
                focus: true,
            },
            Alert::ToastNotification {
                title: Some("Claude Code".to_string()),
                body: "Done; 2 files changed".to_string(),
                focus: true,
            },
        ]
    );
}

#[test]
fn program_status_query_is_answered_before_da1() {
    // Claude Code sends `OSC 7501 ; ?` and then DA1; it only reports its
    // state when the 7501 reply arrives first.
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));
    term.print("\x1b]7501;?\x07\x1b[c");
    wait_for_writer_output(&writer, b"\x1b]7501;?\x1b\\\x1b[?65;4;6;18;22;52c");
}

#[test]
fn program_resume_query_is_ignored_without_reply() {
    // OSC 7577 has no capability query/reply (`OSC7577_TOKEN` is the feature
    // detector) and reserves `?` as a silent no-op.
    let writer = SharedWriter::default();
    let mut term = TestTerm::new_with_writer(5, 10, 100, Box::new(writer.clone()));
    term.print("\x1b]7577;?\x07\x1b[c");
    wait_for_writer_output(&writer, b"\x1b[?65;4;6;18;22;52c");
}

#[test]
fn last_command_output_zone_and_status_follow_osc_133() {
    let mut term = TestTerm::new(10, 40, 100);

    // Plain output without OSC 133 markers -> None.
    term.print("plain text\r\n");
    let zones = term.get_semantic_zones().unwrap();
    assert_eq!(crate::last_command_output_zone(&zones), None);

    // Command 1 produces two lines and exits 0; next prompt follows.
    term.print("\x1b]133;A\x07$ \x1b]133;B\x07echo hi\r\n\x1b]133;C;\x07line1\r\nline2\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(term.get_last_command_status(), Some(0));
    let zones = term.get_semantic_zones().unwrap();
    let zone = crate::last_command_output_zone(&zones)
        .expect("osc 133 present")
        .expect("output zone present");
    let lines: Vec<String> = (zone.start_y..=zone.end_y)
        .map(|row| {
            let phys = term.screen().stable_row_to_phys(row).unwrap();
            term.screen().lines_in_phys_range(phys..phys + 1)[0]
                .as_str()
                .into_owned()
        })
        .collect();
    assert_eq!(lines, vec!["line1", "line2"]);

    // Command 2 produces NO output and exits 7: must NOT return Command 1's output!
    term.print("false\r\n\x1b]133;C;\x07\x1b]133;D;7\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    assert_eq!(term.get_last_command_status(), Some(7));
    let zones = term.get_semantic_zones().unwrap();
    assert_eq!(crate::last_command_output_zone(&zones), Some(None));

    // Command 3 starts running (OSC 133;C clears previous exit status) and writes output.
    term.print("build\r\n\x1b]133;C;\x07compiling...\r\n");
    assert_eq!(term.get_last_command_status(), None);
    let zones = term.get_semantic_zones().unwrap();
    let zone = crate::last_command_output_zone(&zones)
        .expect("osc 133 present")
        .expect("live output present");
    let phys = term.screen().stable_row_to_phys(zone.start_y).unwrap();
    assert_eq!(
        term.screen().lines_in_phys_range(phys..phys + 1)[0].as_str(),
        "compiling..."
    );
}

#[test]
fn program_title_follows_root_renames_without_changing_the_pane_title() {
    let mut term = TestTerm::new(3, 20, 0);
    let alerts = RecordingAlerts::default();
    term.set_notification_handler(Box::new(alerts.clone()));
    term.print("\x1b]2;shell\x07");
    alerts.0.lock().unwrap().clear();
    // agy reports a title after work starts and can rename while idle.
    term.print("\x1b]7501;state=working:app=antigravity\x07");
    term.print("\x1b]7501;state=working:app=antigravity:title=T25l\x07");
    assert_eq!(term.program_title("antigravity"), Some("One"));
    assert_eq!(term.program_title("other"), None);
    term.print("\x1b]7501;state=idle:app=antigravity:title=T25l\x07");
    term.print("\x1b]7501;state=idle:app=antigravity:title=VHdv\x07");
    term.print("\x1b]7501;state=idle:id=child:app=antigravity:title=T25l\x07");
    assert_eq!(term.program_title("antigravity"), Some("Two"));
    assert_eq!(term.get_title(), "shell");
    assert_eq!(*alerts.1.lock().unwrap(), 2);
    assert!(alerts.0.lock().unwrap().is_empty());

    term.print("\x1b]7501;state=done:app=antigravity:title=VHdv\x07");
    let fired = alerts.0.lock().unwrap();
    assert_eq!(
        fired.as_slice(),
        &[Alert::ToastNotification {
            title: Some("Antigravity".to_string()),
            body: "Done".to_string(),
            focus: true,
        }]
    );
}

#[test]
fn program_title_does_not_survive_omission_clear_prompt_or_reset() {
    let mut term = TestTerm::new(3, 20, 0);
    for end in [
        "\x1b]7501;state=idle:app=antigravity:msg=T25l\x07",
        "\x1b]7501;state=clear:app=antigravity\x07",
        "\x1b]133;A\x07",
        "\x1bc",
    ] {
        term.print("\x1b]7501;state=idle:app=antigravity:title=T25l\x07");
        assert_eq!(term.program_title("antigravity"), Some("One"));
        term.print(end);
        assert_eq!(term.program_title("antigravity"), None);
    }
}

#[test]
fn program_status_reports_notify_once_per_state() {
    let mut term = TestTerm::new(3, 20, 0);
    let alerts = RecordingAlerts::default();
    term.set_notification_handler(Box::new(alerts.clone()));

    term.print("\x1b]7501;state=working:app=claude-code\x07");
    // "Fix the build" in base64, without padding.
    term.print(
        "\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=Rml4IHRoZSBidWlsZA\x07",
    );
    // Repeating a state does not notify again.
    term.print("\x1b]7501;state=blocked:app=claude-code:kind=permission\x07");
    // Child records (sub-agents) are not surfaced.
    term.print("\x1b]7501;state=done:id=agent-1:app=claude-code\x07");
    term.print("\x1b]7501;state=working:app=claude-code\x07");
    term.print("\x1b]7501;state=done:app=claude-code\x07");
    term.print("\x1b]7501;state=clear\x07");
    term.print("\x1b]7501;state=error:app=codex\x07");
    // A new shell prompt does not forget done or error, so a stray repeat
    // is still deduplicated.
    term.print("\x1b]133;A\x07");
    term.print("\x1b]7501;state=error:app=codex\x07");

    let toasts: Vec<Alert> = alerts
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|alert| matches!(alert, Alert::ToastNotification { .. }))
        .cloned()
        .collect();
    let toast = |title: &str, body: &str| Alert::ToastNotification {
        title: Some(title.to_string()),
        body: body.to_string(),
        focus: true,
    };
    assert_eq!(
        toasts,
        vec![
            toast("Claude Code", "Fix the build"),
            toast("Claude Code", "Done"),
            toast("Codex", "Stopped with an error"),
        ]
    );
}

#[test]
fn program_status_blocked_notifies_again_after_a_new_prompt() {
    // A program that died while blocked leaves no clear behind; the next
    // run asking again must still reach the user.
    let mut term = TestTerm::new(3, 20, 0);
    let alerts = RecordingAlerts::default();
    term.set_notification_handler(Box::new(alerts.clone()));

    term.print("\x1b]7501;state=blocked:app=claude-code:kind=question\x07");
    term.print("\x1b]133;A\x07");
    term.print("\x1b]7501;state=blocked:app=claude-code:kind=question\x07");

    let count = alerts
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|alert| matches!(alert, Alert::ToastNotification { .. }))
        .count();
    assert_eq!(count, 2);
}

/// Titles, user vars, the working directory and progress draw nothing in
/// the pane, so they must leave the visible seqno alone; anything that can
/// change what is drawn, cursor movement and palette changes included,
/// must move it (#585).
#[test]
fn visible_seqno_ignores_metadata_only_output() {
    let mut term = TestTerm::new(3, 10, 0);
    term.print("hello");

    let metadata_only = [
        "\x1b]0;both\x07",
        "\x1b]1;icon\x07",
        "\x1b]2;1 working\x07",
        "\x1b]2;1 working\x07",
        "\x1b]1337;SetUserVar=foo=YmFy\x07",
        "\x1b]7;file://host/tmp\x07",
        "\x1b]9;4;1;50\x07",
        "\x1b]2;a\x07\x1b]2;b\x07",
    ];
    for seq in metadata_only {
        let before = term.visible_seqno();
        term.print(seq);
        assert!(
            term.current_seqno() > before,
            "{:?} still advances seqno",
            seq
        );
        assert_eq!(
            term.visible_seqno(),
            before,
            "{:?} must not count as visible",
            seq
        );
    }

    let visible = [
        "x",
        "\x1b[1;1H",
        "\x1b[?25l",
        "\x1b]4;1;rgb:ff/00/00\x07",
        "\x1b]11;rgb:00/00/00\x07",
        "\x1b]8;;https://example.com\x07",
        "\x07",
        "\x1b]2;title\x07y",
        "y\x1b]2;title\x07",
    ];
    for seq in visible {
        let before = term.visible_seqno();
        term.print(seq);
        assert!(
            term.visible_seqno() > before,
            "{:?} must count as visible",
            seq
        );
        assert_eq!(term.visible_seqno(), term.current_seqno(), "{:?}", seq);
    }
}

fn restored(texts: &[&str]) -> Vec<wezterm_surface::Line> {
    texts.iter().map(|s| (*s).into()).collect()
}

#[test]
fn prompt_marks_record_where_the_prompt_starts() {
    // Kaku's zsh integration sends OSC 133;P before the prompt and 133;C
    // before a command's output. Session restore cuts the history at the
    // recorded prompt start, so both rows of a two-line prompt go.
    let mut term = TestTerm::new(5, 20, 100);
    term.print("out\r\n\x1b]133;P;k=i\x07~/proj main\r\n> ");
    assert_eq!(term.get_last_prompt_start(), Some((1, 0)));
    assert_eq!(term.cursor_pos().x, 2, "P adds no fresh line");
    assert_eq!(term.get_last_command_output_start(), None);

    // A command without output, then the next prompt: the mark moves to
    // it, so the earlier command line stays in the history.
    term.print("cd src\r\n\x1b]133;C\x07\x1b]133;P;k=i\x07~/proj/src\r\n> ");
    assert_eq!(term.get_last_prompt_start(), Some((3, 0)));
    assert_eq!(term.get_last_command_output_start(), None);

    // Running a command records where its output starts.
    term.print("ls\r\n\x1b]133;C\x07a.txt");
    assert_eq!(term.get_last_command_output_start(), Some(5));

    // P sent right after output without a final newline lands mid-row.
    let mut sp = TestTerm::new(5, 20, 100);
    sp.print("abc\x1b]133;P;k=i\x07> ");
    assert_eq!(sp.get_last_prompt_start(), Some((0, 3)));

    // OSC 133;A starts on a fresh line itself.
    let mut fish = TestTerm::new(5, 20, 100);
    fish.print("abc\x1b]133;A\x07> ");
    assert_eq!(fish.get_last_prompt_start(), Some((1, 0)));
}

#[test]
fn prompt_marks_follow_their_text_when_lines_rewrap() {
    // Widening, narrowing, Cmd+= and closing a split rewrap the history
    // above the prompt; the recorded marks must still name the prompt's
    // first row and the output start, or session restore cuts in the
    // wrong place.
    let size = |cols| TerminalSize {
        rows: 6,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    let mut term = TestTerm::new(6, 10, 100);
    term.print("$ ls\r\n\x1b]133;C\x07aaaaaaaaaaaaaaa\r\nbbbbbbbbbbbbbbb\r\n");
    term.print("\x1b]133;P;k=i\x07~/p\r\n> ");
    let prompt_row = |term: &TestTerm| {
        let (row, x) = term.get_last_prompt_start().unwrap();
        assert_eq!(x, 0);
        let screen = term.screen();
        let phys = screen.stable_row_to_phys(row).unwrap();
        screen.lines_in_phys_range(phys..phys + 1)[0]
            .as_str()
            .into_owned()
    };
    assert_eq!(prompt_row(&term).trim_end(), "~/p");

    term.resize(size(5));
    assert_eq!(prompt_row(&term).trim_end(), "~/p");
    term.resize(size(30));
    assert_eq!(prompt_row(&term).trim_end(), "~/p");

    // The output start moves with its text too.
    term.print("cat x\r\n\x1b]133;C\x07cccccccccccccccccccc\r\nddd");
    let output_row = |term: &TestTerm| {
        let row = term.get_last_command_output_start().unwrap();
        let screen = term.screen();
        let phys = screen.stable_row_to_phys(row).unwrap();
        screen.lines_in_phys_range(phys..phys + 1)[0]
            .as_str()
            .into_owned()
    };
    assert!(output_row(&term).starts_with("cccc"));
    term.resize(size(7));
    assert!(output_row(&term).starts_with("cccc"));
    term.resize(size(40));
    assert!(output_row(&term).starts_with("cccc"));

    // zsh's PROMPT_SP after `printf abc`: `%` and padding soft-wrap the
    // output row, then precmd marks the prompt at column 0 of the next one.
    // A later rewrap must not join the prompt onto the output row.
    let mut sp = TestTerm::new(6, 10, 100);
    sp.print("abc%         \r \r\x1b]133;P;k=i\x07~/p\r\n> ");
    sp.resize(size(30));
    assert_eq!(sp.get_last_prompt_start().map(|(_, x)| x), Some(0));
    assert_eq!(prompt_row(&sp).trim_end(), "~/p");
}

#[test]
fn a_two_line_prompt_redraws_once_after_a_resize() {
    // Powerlevel10k's two-line prompt fills its first row with a dotted
    // gap and a right-aligned clock. On SIGWINCH zsh returns to the first
    // prompt row, counting the rows it drew at the old width, clears to the
    // end of the screen and draws the prompt again. Reflowing the prompt
    // first changes that count and leaves a stale copy above the new one.
    let size = |cols| TerminalSize {
        rows: 6,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    let redraw = |term: &mut TestTerm, cols: usize| {
        let gap = ".".repeat(cols - 7);
        term.print(format!("\r\x1b[1A\x1b[J~/p{gap} at\r\n> "));
    };
    // Erasing to the end of the screen leaves blank cells, so compare
    // the text without trailing blanks.
    let rows = |term: &TestTerm| -> Vec<String> {
        term.screen()
            .visible_lines()
            .iter()
            .map(|line| line.as_str().trim_end().to_string())
            .collect()
    };
    let mut term = TestTerm::new(6, 20, 100);
    term.print("out\r\n\x1b]133;P;k=i\x07~/p............. at\r\n> ");
    assert_eq!(rows(&term), ["out", "~/p............. at", ">", "", "", ""]);

    term.resize(size(10));
    redraw(&mut term, 10);
    assert_eq!(rows(&term), ["out", "~/p... at", ">", "", "", ""]);
    assert_eq!(term.cursor_pos().x, 2);

    term.resize(size(30));
    redraw(&mut term, 30);
    assert_eq!(
        rows(&term),
        ["out", "~/p....................... at", ">", "", "", ""]
    );

    // Typed input that wraps stays where zsh left it, so the redraw still
    // lands on the first prompt row.
    term.print("echo aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    term.resize(size(20));
    term.print("\r\x1b[2A\x1b[J~/p............. at\r\n> echo");
    assert_eq!(
        rows(&term),
        ["out", "~/p............. at", "> echo", "", "", ""]
    );
}

#[test]
fn zsh_redraws_again_after_a_bash_session_in_the_same_pane() {
    // bash says redraw=0 and its PS1 repeats a bare P; back in zsh, the
    // hook's P says redraw=1, so the two-line prompt is kept for zsh.
    let size = |cols| TerminalSize {
        rows: 6,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    let mut term = TestTerm::new(6, 20, 100);
    term.print("\x1b]133;A;redraw=0\x07\x1b]133;P;k=i\x07$ exit\r\n\x1b]133;C\x07");
    term.print("\x1b]133;P;k=i;redraw=1\x07~/p............. at\r\n> ");
    term.resize(size(10));
    term.print("\r\x1b[1A\x1b[J~/p... at\r\n> ");
    let rows: Vec<String> = term
        .screen()
        .visible_lines()
        .iter()
        .map(|line| line.as_str().trim_end().to_string())
        .collect();
    assert_eq!(rows, ["$ exit", "~/p... at", ">", "", "", ""]);
}

#[test]
fn command_output_still_rewraps_after_the_prompt() {
    // Once a command runs (OSC 133;C) the rows below the prompt are its
    // output, and a resize reflows them as before.
    let size = |cols| TerminalSize {
        rows: 6,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    let mut term = TestTerm::new(6, 10, 100);
    term.print("\x1b]133;P;k=i\x07> cat\r\n\x1b]133;C\x07aaaaaaaaaabbbbb");
    term.resize(size(20));
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["> cat", "aaaaaaaaaabbbbb", "", "", "", ""],
    );
}

#[test]
fn restored_history_shows_above_the_new_prompt() {
    // A restored pane looks like it did at quit: the history fills the
    // screen above the shell's prompt instead of sitting off-screen in
    // scrollback with the prompt alone on row 1 (#632).
    let mut term = TestTerm::new(5, 10, 100);
    term.print("$ ");
    term.prepend_primary_scrollback(restored(&["a", "b", "c"]));
    assert_visible_contents(&term, file!(), line!(), &["a", "b", "c", "$ ", ""]);
    assert_eq!(term.cursor_pos().y, 3);
    assert_eq!(term.cursor_pos().x, 2);
}

#[test]
fn restored_history_keeps_the_prompt_mark_on_the_prompt() {
    // The shell can mark its first prompt before the previous session's
    // history is put back above it; the mark must still name the prompt
    // row, or a resize would freeze restored history as prompt rows and
    // the next save would cut the history in the wrong place.
    let mut term = TestTerm::new(5, 10, 100);
    term.print("\x1b]133;P;k=i\x07~/p\r\n> ");
    term.prepend_primary_scrollback(restored(&["a", "b", "c"]));
    let row_text = |term: &TestTerm, row| {
        let screen = term.screen();
        let phys = screen.stable_row_to_phys(row).unwrap();
        screen.lines_in_phys_range(phys..phys + 1)[0]
            .as_str()
            .trim_end()
            .to_string()
    };
    let (row, x) = term.get_last_prompt_start().unwrap();
    assert_eq!((row_text(&term, row).as_str(), x), ("~/p", 0));

    // More history than the screen holds pushes the prompt off nothing:
    // the mark still follows it.
    let lines: Vec<String> = (0..10).map(|i| format!("l{i}")).collect();
    let texts: Vec<&str> = lines.iter().map(String::as_str).collect();
    term.prepend_primary_scrollback(restored(&texts));
    let (row, _) = term.get_last_prompt_start().unwrap();
    assert_eq!(row_text(&term, row), "~/p");
}

#[test]
fn a_prompt_that_says_it_is_not_redrawn_still_rewraps() {
    // bash redraws only the last line of its prompt, so its integration
    // sends redraw=0 and the prompt reflows as before instead of losing
    // the text a narrower window cut off.
    let size = |cols| TerminalSize {
        rows: 6,
        cols,
        pixel_width: 0,
        pixel_height: 0,
        dpi: 0,
    };
    let mut term = TestTerm::new(6, 20, 100);
    term.print("\x1b]133;A;redraw=0\x07~/p............. at\r\n> ");
    term.resize(size(10));
    term.resize(size(20));
    assert_visible_contents(
        &term,
        file!(),
        line!(),
        &["~/p............. at", "> ", "", "", "", ""],
    );
}

#[test]
fn restored_history_longer_than_the_screen_keeps_its_tail_in_view() {
    let mut term = TestTerm::new(5, 10, 100);
    term.print("$ ");
    let lines: Vec<String> = (0..10).map(|i| format!("l{i}")).collect();
    let texts: Vec<&str> = lines.iter().map(String::as_str).collect();
    term.prepend_primary_scrollback(restored(&texts));
    assert_visible_contents(&term, file!(), line!(), &["l6", "l7", "l8", "l9", "$ "]);
    assert_eq!(term.cursor_pos().y, 4);
}

#[test]
fn restored_history_moves_down_only_into_blank_rows() {
    // The shell may already have drawn output; it moves down with the
    // cursor and is never overwritten.
    let mut term = TestTerm::new(5, 10, 100);
    term.print("x1\r\nx2\r\n$ ");
    term.prepend_primary_scrollback(restored(&["a", "b", "c"]));
    assert_visible_contents(&term, file!(), line!(), &["b", "c", "x1", "x2", "$ "]);
    assert_eq!(term.cursor_pos().y, 4);
}

#[test]
fn restored_history_stays_in_scrollback_while_the_alt_screen_is_active() {
    let mut term = TestTerm::new(5, 10, 100);
    term.set_mode("?1049", true);
    term.print("tui");
    term.prepend_primary_scrollback(restored(&["a", "b"]));
    assert_eq!(term.cursor_pos().y, 0);
    assert_visible_contents(&term, file!(), line!(), &["tui", "", "", "", ""]);
}

/// Stateful randomized property test hammering `TerminalState` with mixed VT
/// sequences, wide CJK/emoji, alt-screen switches, OSC 133 prompt/output marks,
/// scrollback prepends, and extreme resizes (down to 1x1), verifying structural
/// invariants after every step.
#[test]
fn prop_terminal_state_invariants_under_random_vt_and_resize() {
    let mut seed: u64 = 0x1337_5017_5770_0004;
    let mut next = || {
        seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };

    let payloads = [
        "hello world\r\n",
        "中文宽字符测试🚀\r\n",
        "a\u{0301}b\u{0308}c\t\txyz",
        "\x1b[2K\x1b[1A\x1b[1B",
        "\x1b[2J\x1b[H",
        "\x1b[3J",
        "\x1b[1;3r\x1b[2S\x1b[2T\x1b[r",
        "\x1b[3L\x1b[2M\x1b[4@\x1b[3P",
        "\x1b[?1049hTUI screen\r\n",
        "\x1b[?1049l",
        "\x1b]133;A\x07$ \x1b]133;B\x07cmd\r\n\x1b]133;C;\x07out1\r\nout2\r\n\x1b]133;D;0\x07",
        "\x1b]133;A\x07$ \x1b]133;B\x07false\r\n\x1b]133;C;\x07\x1b]133;D;1\x07",
        "\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=SGk=\x07",
        "\x1b]7577;?\x07",
        "\x1bc",
    ];

    for episode in 0..40 {
        let init_rows = 2 + (next() as usize % 12);
        let init_cols = 2 + (next() as usize % 30);
        let mut term = TestTerm::new(init_rows, init_cols, 50);

        for step in 0..50 {
            match next() % 10 {
                0..=6 => {
                    let p = payloads[next() as usize % payloads.len()];
                    term.print(p);
                }
                7 | 8 => {
                    let rows = 1 + (next() as usize % 20);
                    let cols = 1 + (next() as usize % 40);
                    term.resize(TerminalSize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                        dpi: 0,
                    });
                }
                _ => {
                    term.prepend_primary_scrollback(restored(&["hist-a", "hist-b"]));
                }
            }

            // Verify core TerminalState + Screen invariants after every step.
            let screen = term.screen();
            let phys_rows = screen.physical_rows;
            let phys_cols = screen.physical_cols;
            let cursor = term.cursor_pos();

            assert!(
                cursor.y >= 0 && (cursor.y as usize) < phys_rows,
                "ep {episode} step {step}: cursor.y={} out of 0..{phys_rows}",
                cursor.y
            );
            assert!(
                cursor.x <= phys_cols,
                "ep {episode} step {step}: cursor.x={} > phys_cols={phys_cols}",
                cursor.x
            );
            assert!(
                screen.scrollback_rows() >= phys_rows,
                "ep {episode} step {step}: scrollback_rows={} < phys_rows={phys_rows}",
                screen.scrollback_rows()
            );

            let top_stable = screen.phys_to_stable_row_index(0);
            let bottom_stable = top_stable + screen.scrollback_rows() as StableRowIndex;
            for visible_y in 0..phys_rows {
                let phys = screen.phys_row(visible_y as VisibleRowIndex);
                let stable = screen.phys_to_stable_row_index(phys);
                assert_eq!(
                    screen.stable_row_to_phys(stable),
                    Some(phys),
                    "ep {episode} step {step}: phys<->stable bijection broken at visible_y={visible_y}"
                );
            }

            let zones = term.get_semantic_zones().unwrap();
            for pair in zones.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                assert!(
                    (a.start_y, a.start_x) <= (a.end_y, a.end_x),
                    "ep {} step {}: inverted zone {:?}",
                    episode,
                    step,
                    a
                );
                assert!(
                    (a.end_y, a.end_x) <= (b.start_y, b.start_x),
                    "ep {} step {}: overlapping/unordered zones {:?} vs {:?}",
                    episode,
                    step,
                    a,
                    b
                );
                assert_ne!(
                    a.semantic_type, b.semantic_type,
                    "ep {} step {}: unmerged adjacent zones {:?} vs {:?}",
                    episode, step, a, b
                );
            }
            for z in &zones {
                assert!(
                    z.start_y >= top_stable && z.end_y < bottom_stable,
                    "ep {} step {}: zone {:?} outside [{}, {})",
                    episode,
                    step,
                    z,
                    top_stable,
                    bottom_stable
                );
            }
        }
    }
}

/// Bytes recorded from zsh 5.9 in a 40-column pty with Kaku's hooks: `D`
/// and `P` in precmd, `C` in preexec, and no `B`. zsh prints its PROMPT_SP
/// line (a reverse-video `%`, 39 spaces, `\r \r`) between the command's
/// output and the marks.
fn zsh_prompt() -> &'static str {
    "\x1b]133;P;k=i;redraw=1\x07\r\x1b[0m\x1b[27m\x1b[24m\x1b[J% \x1b[K\x1b[?2004h"
}

fn zsh_command(typed: &str, output: &str, status: i32) -> String {
    let prompt_sp = format!(
        "\x1b[1m\x1b[7m%\x1b[27m\x1b[1m\x1b[0m{}\r \r",
        " ".repeat(39)
    );
    format!(
        "{typed}\x1b[?2004l\r\r\n\x1b]133;C\x07{output}{prompt_sp}\x1b]133;D;{status}\x07{}",
        zsh_prompt()
    )
}

fn last_command_text(term: &mut TestTerm) -> Option<Option<Vec<String>>> {
    let zone = term.last_command_output_zone().unwrap()?;
    Some(zone.map(|zone| {
        (zone.start_y..=zone.end_y)
            .map(|row| {
                let phys = term.screen().stable_row_to_phys(row).unwrap();
                let line = &term.screen().lines_in_phys_range(phys..phys + 1)[0];
                let end = if row == zone.end_y {
                    zone.end_x + 1
                } else {
                    line.len()
                };
                line.columns_as_str(0..end).trim_end().to_string()
            })
            .collect()
    }))
}

#[test]
fn last_command_output_follows_the_marks_kaku_zsh_really_sends() {
    let mut term = TestTerm::new(10, 40, 100);

    // A login banner above the first prompt is not a command's output.
    term.print("Last login: today\r\n");
    term.print(zsh_prompt());
    assert_eq!(last_command_text(&mut term), Some(None));

    term.print(&zsh_command("echo hi", "hi\r\n", 0));
    assert_eq!(
        last_command_text(&mut term),
        Some(Some(vec!["hi".to_string()]))
    );
    assert_eq!(term.get_last_command_status(), Some(0));

    // Without OSC 133 B the two prompts around a silent command share one
    // zone, and the zone before it is still `echo hi`.
    term.print(&zsh_command("false", "", 1));
    assert_eq!(last_command_text(&mut term), Some(None));
    assert_eq!(term.get_last_command_status(), Some(1));

    term.print(&zsh_command("echo again", "again\r\n", 0));
    assert_eq!(
        last_command_text(&mut term),
        Some(Some(vec!["again".to_string()]))
    );

    // A command that is running and has printed nothing yet.
    term.print("sleep 9\x1b[?2004l\r\r\n\x1b]133;C\x07");
    assert_eq!(last_command_text(&mut term), Some(None));
    assert_eq!(term.get_last_command_status(), None);
    term.print("tick\r\n");
    assert_eq!(
        last_command_text(&mut term),
        Some(Some(vec!["tick".to_string()]))
    );
}

#[test]
fn decrqm_synchronized_output_tracks_live_state() {
    use std::sync::mpsc;

    struct ChanWriter(mpsc::Sender<Vec<u8>>);
    impl Write for ChanWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let _ = self.0.send(buf.to_vec());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let (tx, rx) = mpsc::channel();
    let mut term = TestTerm::new_with_writer(4, 20, 0, Box::new(ChanWriter(tx)));
    let read_reply = |rx: &mpsc::Receiver<Vec<u8>>| -> String {
        let mut out = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if let Ok(chunk) = rx.recv_timeout(std::time::Duration::from_millis(50)) {
                out.extend_from_slice(&chunk);
                if out.ends_with(b"$y") {
                    break;
                }
            }
        }
        String::from_utf8(out).unwrap()
    };

    // Initially reset -> status 2.
    term.print("\x1b[?2026$p");
    assert_eq!(read_reply(&rx), "\x1b[?2026;2$y");

    // Set ?2026h -> status 1.
    term.print("\x1b[?2026h\x1b[?2026$p");
    assert_eq!(read_reply(&rx), "\x1b[?2026;1$y");

    // Reset ?2026l -> status 2.
    term.print("\x1b[?2026l\x1b[?2026$p");
    assert_eq!(read_reply(&rx), "\x1b[?2026;2$y");

    // Soft reset (DECSTR) clears synchronized output mode -> status 2.
    term.print("\x1b[?2026h\x1b[!p\x1b[?2026$p");
    assert_eq!(read_reply(&rx), "\x1b[?2026;2$y");
}
