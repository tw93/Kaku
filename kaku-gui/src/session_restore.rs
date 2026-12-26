use crate::termwindow::TermWindowNotif;
use crate::{frontend, TermWindow};
use anyhow::{anyhow, Context};
use config::GuiPosition;
use mux::localpane::LocalPane;
use mux::pane::{Pane, PaneId};
use mux::tab::{PaneEntry, PaneNode, SerdeUrl, SplitDirectionAndSize, Tab, TabId};
use mux::window::WindowId as MuxWindowId;
use mux::Mux;
use parking_lot::Mutex;
use promise::spawn::spawn;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wezterm_term::TerminalSize;
use wezterm_toast_notification::persistent_toast_notification;
use window::WindowOps;

const SNAPSHOT_VERSION: u32 = 4;

/// Bincode-format version for per-pane scrollback sidecars. Bumped
/// independently of `SNAPSHOT_VERSION` so content changes do not force the
/// envelope to invalidate older snapshots.
///
/// 2: the capture ends before the prompt the cursor sits in (#632).
const CONTENT_SCHEMA_VERSION: u32 = 2;

/// Sidecars from V0.30.0 and before, which end with the prompt row the
/// cursor sat in. Still read, minus that row, so the first restore after
/// upgrading does not show the old prompt above the new one.
const LEGACY_CONTENT_SCHEMA: u32 = 1;

/// Sentinel constant for the `Line`/`Cell` serde layout from wezterm-surface.
/// Bump manually when pulling an upstream wezterm change that touches the
/// serialized `Line` shape; old sidecars are then silently skipped instead
/// of producing garbage cells.
const WEZTERM_SURFACE_FINGERPRINT: &str = "wezterm-surface-2026-05";

/// Per-pane scrollback cap. 1500 lines is enough to cover a normal `git
/// log -n 500`, a `cargo build` log, or a verbose CI dump while keeping the
/// bincode sidecars under a few MB each.
const PANE_CONTENT_CAP_LINES: usize = 1500;

/// Hard byte ceiling for a single pane's serialized scrollback sidecar.
/// Image attachments are stripped before encoding (see `write_pane_sidecar`),
/// so this only guards unusually wide or attribute-heavy text. When the
/// encoded sidecar exceeds this ceiling we skip persisting that pane's
/// content (structural snapshot is unaffected) rather than write a giant
/// file. 4 MiB leaves generous headroom for the text cap above.
const PANE_CONTENT_MAX_BYTES: usize = 4 * 1024 * 1024;

// Envelope written on app quit: continue-where-you-left-off.
#[derive(Debug, Serialize, Deserialize)]
struct SavedSession {
    version: u32,
    /// Relative directory name under `session_content/` that holds this
    /// snapshot's per-pane scrollback sidecars. Empty string when the
    /// snapshot has no content sidecars (e.g. every pane was trivial).
    #[serde(default)]
    content_dir: String,
    windows: Vec<SavedWindowSnapshot>,
}

// Envelope written when the user closes a single window: undo-close-window.
#[derive(Debug, Serialize, Deserialize)]
struct SavedClosedWindow {
    version: u32,
    /// See `SavedSession::content_dir`.
    #[serde(default)]
    content_dir: String,
    window: SavedWindowSnapshot,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedWindowSnapshot {
    active_tab_idx: usize,
    window_title: String,
    #[serde(default)]
    is_focused: bool,
    tabs: Vec<SavedTabSnapshot>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedTabSnapshot {
    title: String,
    pane_tree: SavedPaneNode,
}

#[derive(Debug, Serialize, Deserialize)]
enum SavedPaneNode {
    Empty,
    Split {
        left: Box<SavedPaneNode>,
        right: Box<SavedPaneNode>,
        node: SplitDirectionAndSize,
    },
    Leaf(SavedPaneEntry),
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
struct SavedProgramResume {
    argv: Vec<String>,
    /// Explicit `cwd=` from the OSC 7577 report. If present and missing on
    /// disk when restoring, the command is skipped per spec.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    report_cwd: Option<String>,
    /// Working directory observed from the OS when the report was accepted,
    /// used as fallback when `report_cwd` is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_cwd: Option<String>,
    /// Effective UID of the terminal when the report was accepted.
    uid: u32,
    /// Whether the owning process was the first process on the PTY.
    #[serde(default)]
    is_first_process: bool,
}

impl From<mux::program_resume::ProgramResumeSnapshot> for SavedProgramResume {
    fn from(snap: mux::program_resume::ProgramResumeSnapshot) -> Self {
        Self {
            argv: snap.argv,
            report_cwd: snap.report_cwd,
            process_cwd: snap.process_cwd,
            uid: snap.uid,
            is_first_process: snap.is_first_process,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct SavedPaneEntry {
    window_id: MuxWindowId,
    tab_id: TabId,
    pane_id: PaneId,
    title: String,
    size: TerminalSize,
    working_dir: Option<SerdeUrl>,
    domain_name: String,
    is_active_pane: bool,
    is_zoomed_pane: bool,
    workspace: String,
    /// When present, points at a bincode sidecar in this snapshot's
    /// content directory holding the pane's scrollback at save time.
    /// Absent for trivial panes or when scrollback capture failed.
    #[serde(default)]
    content_ref: Option<PaneContentRef>,
    /// Verified OSC 7577 program resume record captured for this pane.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_program_resume"
    )]
    program_resume: Option<SavedProgramResume>,
}

/// A resume record this build cannot read (hand-edited, or written by a
/// build with another shape for it) costs that pane its program, not the
/// whole session: a parse error here would discard every window, and the
/// next save would then overwrite the file.
fn lenient_program_resume<'de, D>(deserializer: D) -> Result<Option<SavedProgramResume>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct PaneContentRef {
    /// Filename under the snapshot's content directory; conventionally
    /// `pane_<pane_id>.bin`.
    filename: String,
    /// Mirrors `CONTENT_SCHEMA_VERSION` at save time.
    schema: u32,
    /// Terminal size at save time. Used to decide whether reflow is
    /// needed when restoring into a different geometry.
    saved_cols: usize,
    saved_rows: usize,
    /// Convenience: how many lines the sidecar contains. Lets the GC and
    /// telemetry skip opening the file.
    line_count: usize,
}

/// Bincode payload written to each pane sidecar.
#[derive(Serialize, Deserialize)]
struct PaneContentPayload {
    schema: u32,
    fingerprint: String,
    cols: usize,
    rows: usize,
    lines: Vec<wezterm_term::Line>,
}

/// Captured scrollback lines waiting to be serialized and written to disk.
struct PendingSidecar {
    pane_id: PaneId,
    lines: Vec<wezterm_term::Line>,
    cols: usize,
    rows: usize,
}

/// In-memory snapshot captured on the main thread before background I/O.
struct CapturedSession {
    content_dir_name: String,
    windows: Vec<SavedWindowSnapshot>,
    pending_sidecars: Vec<PendingSidecar>,
    snapshot_errors: bool,
    snapshot_consumed: bool,
}

fn attach_sidecar_refs(
    node: &mut SavedPaneNode,
    refs: &std::collections::HashMap<PaneId, PaneContentRef>,
) {
    match node {
        SavedPaneNode::Empty => {}
        SavedPaneNode::Split { left, right, .. } => {
            attach_sidecar_refs(left, refs);
            attach_sidecar_refs(right, refs);
        }
        SavedPaneNode::Leaf(entry) => {
            if let Some(content_ref) = refs.get(&entry.pane_id) {
                entry.content_ref = Some(content_ref.clone());
            }
        }
    }
}

impl SavedPaneNode {
    fn from_live(
        node: PaneNode,
        mux: &Mux,
        content_dir: Option<&std::path::Path>,
        pending_sidecars: Option<&mut Vec<PendingSidecar>>,
        capture_resume: Option<bool>,
    ) -> anyhow::Result<Self> {
        match node {
            PaneNode::Empty => Ok(Self::Empty),
            PaneNode::Split { left, right, node } => {
                let mut pending = pending_sidecars;
                let left = Self::from_live(
                    *left,
                    mux,
                    content_dir,
                    pending.as_deref_mut(),
                    capture_resume,
                )?;
                let right = Self::from_live(*right, mux, content_dir, pending, capture_resume)?;
                Ok(Self::collapse_split(left, right, node))
            }
            PaneNode::Leaf(entry) => {
                let pane_id = entry.pane_id;
                // A pane can sit in the tab tree while already gone from the
                // mux (just closed and not pruned yet, or a detached domain).
                // Failing the whole tree there would silently drop every other
                // tab in this window from the snapshot, so drop just this leaf.
                match SavedPaneEntry::from_live(
                    entry,
                    mux,
                    content_dir,
                    pending_sidecars,
                    capture_resume,
                ) {
                    Ok(entry) => Ok(Self::Leaf(entry)),
                    Err(err) => {
                        log::warn!("session snapshot skips pane {pane_id}: {err:#}");
                        Ok(Self::Empty)
                    }
                }
            }
        }
    }

    /// Rebuild a split from its saved halves, collapsing onto whichever half
    /// survived when the other could not be captured.
    fn collapse_split(left: Self, right: Self, node: SplitDirectionAndSize) -> Self {
        match (left, right) {
            (Self::Empty, right) => right,
            (left, Self::Empty) => left,
            (left, right) => Self::Split {
                left: Box::new(left),
                right: Box::new(right),
                node,
            },
        }
    }

    fn is_empty(&self) -> bool {
        matches!(self, Self::Empty)
    }

    fn root_size(&self) -> Option<TerminalSize> {
        match self {
            Self::Empty => None,
            Self::Split { node, .. } => Some(node.size()),
            Self::Leaf(entry) => Some(entry.size),
        }
    }

    fn into_pane_node(self) -> PaneNode {
        match self {
            Self::Empty => PaneNode::Empty,
            Self::Split { left, right, node } => PaneNode::Split {
                left: Box::new(left.into_pane_node()),
                right: Box::new(right.into_pane_node()),
                node,
            },
            Self::Leaf(entry) => PaneNode::Leaf(entry.into_pane_entry()),
        }
    }
}

impl SavedPaneEntry {
    fn from_live(
        entry: PaneEntry,
        mux: &Mux,
        content_dir: Option<&std::path::Path>,
        pending_sidecars: Option<&mut Vec<PendingSidecar>>,
        capture_resume: Option<bool>,
    ) -> anyhow::Result<Self> {
        let pane = mux
            .get_pane(entry.pane_id)
            .ok_or_else(|| anyhow!("pane {} not found while building snapshot", entry.pane_id))?;
        let domain = mux.get_domain(pane.domain_id()).ok_or_else(|| {
            anyhow!(
                "domain {} not found while building snapshot for pane {}",
                pane.domain_id(),
                entry.pane_id
            )
        })?;

        // Best-effort: capture scrollback lines either for immediate sidecar
        // write or deferred background serialization.
        let content_ref = if let Some(pending) = pending_sidecars {
            if let Some((lines, cols, rows)) = capture_pane_content(&pane, PANE_CONTENT_CAP_LINES) {
                pending.push(PendingSidecar {
                    pane_id: entry.pane_id,
                    lines,
                    cols,
                    rows,
                });
            }
            None
        } else {
            content_dir.and_then(|dir| {
                let (lines, cols, rows) = capture_pane_content(&pane, PANE_CONTENT_CAP_LINES)?;
                write_pane_sidecar(dir, entry.pane_id, lines, cols, rows)
            })
        };

        let program_resume = capture_resume
            .and_then(|for_shutdown| pane.get_program_resume(for_shutdown))
            .map(SavedProgramResume::from);

        Ok(Self {
            window_id: entry.window_id,
            tab_id: entry.tab_id,
            pane_id: entry.pane_id,
            title: entry.title,
            size: entry.size,
            working_dir: entry.working_dir,
            domain_name: domain.domain_name().to_string(),
            is_active_pane: entry.is_active_pane,
            is_zoomed_pane: entry.is_zoomed_pane,
            workspace: entry.workspace,
            content_ref,
            program_resume,
        })
    }

    fn into_pane_entry(self) -> PaneEntry {
        PaneEntry {
            window_id: self.window_id,
            tab_id: self.tab_id,
            pane_id: self.pane_id,
            title: self.title,
            size: self.size,
            working_dir: self.working_dir,
            is_active_pane: self.is_active_pane,
            is_zoomed_pane: self.is_zoomed_pane,
            workspace: self.workspace,
            cursor_pos: Default::default(),
            physical_top: 0,
            top_row: 0,
            left_col: 0,
            tty_name: None,
            program_status: None,
        }
    }
}

fn config_dir_file(name: &str) -> PathBuf {
    config::CONFIG_DIRS
        .first()
        .cloned()
        .unwrap_or_else(|| config::HOME_DIR.join(".config").join("kaku"))
        .join(name)
}

fn session_file() -> PathBuf {
    config_dir_file("last_session.json")
}

fn closed_window_file() -> PathBuf {
    config_dir_file("last_closed_window.json")
}

fn content_root_dir() -> PathBuf {
    config_dir_file("session_content")
}

fn resume_in_progress_file() -> PathBuf {
    config_dir_file("resume_in_progress")
}

/// Build a per-snapshot content directory name. We avoid pulling in `uuid`
/// here because the existing atomic-write helper already uses a
/// pid-plus-nanos pattern for the same uniqueness purpose.
fn new_content_dir_name(prefix: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}-{pid}-{nanos}", pid = std::process::id())
}

/// Capture up to `cap` of the pane's most recent lines (scrollback +
/// viewport, ordered oldest first). Returns the lines plus the saved
/// `(cols, rows)` geometry. Returns `None` for trivial empty captures so
/// the caller can skip the sidecar write entirely.
fn capture_pane_content(
    pane: &Arc<dyn Pane>,
    cap: usize,
) -> Option<(Vec<wezterm_term::Line>, usize, usize)> {
    if cap == 0 {
        return None;
    }
    // Full-screen programs are skipped so a vim or htop screen never lands
    // in the restored history. Claude Code and Codex are the exception: their
    // last screen is the conversation, and the alternate screen has no
    // scrollback, so what is kept is exactly that last screen.
    if pane.is_alt_screen_active() && !crate::tabbar::foreground_is_agent_cli(pane.as_ref()) {
        return None;
    }
    let dims = pane.get_dimensions();
    let mut end: wezterm_term::StableRowIndex = dims.physical_top + dims.viewport_rows as isize;
    if !pane.is_alt_screen_active() {
        if let Some(prompt) = current_prompt_start(
            pane.get_cursor_position().y,
            pane.get_last_prompt_start(),
            pane.get_last_command_output_start(),
        ) {
            end = end.min(prompt);
        }
    }
    let start = (end - cap as isize).max(dims.scrollback_top);
    if start >= end {
        return None;
    }
    let (_top, lines) = pane.get_lines(start..end);
    if lines.is_empty() {
        return None;
    }
    Some((lines, dims.cols, dims.viewport_rows))
}

/// First row of the prompt the cursor sits in, where a capture of the
/// primary screen ends. The new shell draws its own prompt, so a saved copy
/// would show again above the live one (#632). The zsh and fish
/// integrations mark where each prompt starts with OSC 133, so a
/// multi-line prompt goes as a whole; a mark past column 0 has output
/// before it on that row, and that row stays. Without
/// a mark (bash, Powerlevel10k's first prompt) it is the cursor row, the
/// whole bundled one-line Starship prompt. None while a command runs
/// (output marked after the prompt): then everything is kept, its last
/// line included.
fn current_prompt_start(
    cursor_y: wezterm_term::StableRowIndex,
    prompt_mark: Option<(wezterm_term::StableRowIndex, usize)>,
    output_start: Option<wezterm_term::StableRowIndex>,
) -> Option<wezterm_term::StableRowIndex> {
    if let Some(output) = output_start {
        if prompt_mark.map_or(true, |(row, _)| output >= row) {
            return None;
        }
    }
    let Some((row, col)) = prompt_mark else {
        return Some(cursor_y);
    };
    let start = if col > 0 { row + 1 } else { row };
    Some(start.min(cursor_y))
}

/// Atomic write for bincode payloads, mirroring `write_json_atomic`.
///
/// `max_bytes` is an optional ceiling on the encoded size. When the
/// serialized payload exceeds it the write is refused with an error before
/// touching disk, so the caller can degrade gracefully instead of
/// persisting an oversized file.
fn write_bincode_atomic<T: Serialize>(
    file_name: &std::path::Path,
    value: &T,
    max_bytes: Option<usize>,
) -> anyhow::Result<()> {
    if let Some(parent) = file_name.parent() {
        config::create_user_owned_dirs(parent)
            .with_context(|| format!("create content dir {}", parent.display()))?;
    }
    let encoded = bincode::serialize(value).context("encode pane content")?;
    if let Some(max) = max_bytes {
        if encoded.len() > max {
            return Err(anyhow!(
                "encoded payload is {} bytes, exceeding the {} byte ceiling",
                encoded.len(),
                max
            ));
        }
    }
    let tmp = file_name.with_file_name(format!(
        "{}.{}.{}.tmp",
        file_name.file_stem().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&tmp, &encoded).with_context(|| format!("write {}", tmp.display()))?;
    if let Err(e) = std::fs::rename(&tmp, &file_name) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e)
            .with_context(|| format!("rename {} -> {}", tmp.display(), file_name.display()));
    }
    Ok(())
}

/// Write a captured pane's content to its sidecar. On success returns the
/// `PaneContentRef` that should be embedded in the `SavedPaneEntry`. On
/// failure logs and returns `None`; the structural snapshot is unaffected.
fn write_pane_sidecar(
    content_dir: &std::path::Path,
    pane_id: PaneId,
    mut lines: Vec<wezterm_term::Line>,
    cols: usize,
    rows: usize,
) -> Option<PaneContentRef> {
    // Every cell an image covers holds its own Arc to the same ImageData, and
    // serde writes the whole blob once per cell, so one inline image can encode
    // to gigabytes on the GUI thread (#559). Keep the text, drop the images.
    // Normalize vector-backed lines first: wide-character continuation cells
    // can retain hidden Kitty placements. Compression discards those cells and
    // lets plain scrollback stay compact without decompressing every line.
    for line in &mut lines {
        line.compress_for_scrollback();
        if !line.visible_cells().any(|c| c.attrs().images().is_some()) {
            continue;
        }
        for cell in line.cells_mut_for_attr_changes_only() {
            if cell.attrs().images().is_some() {
                cell.attrs_mut().clear_images();
            }
        }
        line.compress_for_scrollback();
    }
    let filename = format!("pane_{pane_id}.bin");
    let path = content_dir.join(&filename);
    let line_count = lines.len();
    let payload = PaneContentPayload {
        schema: CONTENT_SCHEMA_VERSION,
        fingerprint: WEZTERM_SURFACE_FINGERPRINT.to_string(),
        cols,
        rows,
        lines,
    };
    match write_bincode_atomic(&path, &payload, Some(PANE_CONTENT_MAX_BYTES)) {
        Ok(()) => Some(PaneContentRef {
            filename,
            schema: CONTENT_SCHEMA_VERSION,
            saved_cols: cols,
            saved_rows: rows,
            line_count,
        }),
        Err(e) => {
            log::warn!(
                "skip scrollback sidecar for pane {pane_id}: {e:#} ({})",
                path.display()
            );
            None
        }
    }
}

/// Load a pane sidecar referenced by `content_ref`. Returns `None` (with a
/// warning) on any failure so the restore path can degrade to an empty
/// scrollback.
fn load_pane_payload(
    content_dir: &std::path::Path,
    content_ref: &PaneContentRef,
) -> Option<PaneContentPayload> {
    let path = content_dir.join(&content_ref.filename);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            log::debug!("scrollback sidecar missing at {}: {e:#}", path.display());
            return None;
        }
    };
    let payload: PaneContentPayload = match bincode::deserialize(&bytes) {
        Ok(p) => p,
        Err(e) => {
            log::warn!(
                "scrollback sidecar at {} failed to parse: {e:#}",
                path.display()
            );
            return None;
        }
    };
    if payload.schema != CONTENT_SCHEMA_VERSION && payload.schema != LEGACY_CONTENT_SCHEMA {
        log::warn!(
            "scrollback sidecar at {} has schema {} (expected {}); skipping",
            path.display(),
            payload.schema,
            CONTENT_SCHEMA_VERSION,
        );
        return None;
    }
    if payload.fingerprint != WEZTERM_SURFACE_FINGERPRINT {
        log::warn!(
            "scrollback sidecar at {} has fingerprint {:?} (expected {:?}); \
             upstream wezterm-surface layout changed, skipping",
            path.display(),
            payload.fingerprint,
            WEZTERM_SURFACE_FINGERPRINT,
        );
        return None;
    }
    Some(payload)
}

/// Reflow saved lines to fit a new column width via `Line::wrap`. Trims
/// from the oldest end so the resulting block does not exceed
/// `PANE_CONTENT_CAP_LINES`.
fn reflow_lines(lines: Vec<wezterm_term::Line>, target_cols: usize) -> Vec<wezterm_term::Line> {
    if target_cols == 0 {
        return Vec::new();
    }
    let mut out: Vec<wezterm_term::Line> = Vec::with_capacity(lines.len());
    for line in lines {
        for sub in line.wrap(target_cols, 0) {
            out.push(sub);
        }
    }
    if out.len() > PANE_CONTENT_CAP_LINES {
        let drop = out.len() - PANE_CONTENT_CAP_LINES;
        out.drain(0..drop);
    }
    out
}

/// The saved lines as they go back into scrollback. The capture ends with
/// the whole viewport, so a cleared screen saves its prompt followed by a
/// screenful of blank rows. Those are padding, not content: once in
/// scrollback, a window that grows after spawning (a maximized window on an
/// Intel Mac) pulls them into view and pushes the new prompt to the bottom
/// row (#632). Drop them before reflowing. A `legacy` capture also ends
/// with the prompt row the cursor sat in, which the new shell draws again.
fn lines_for_restore(
    mut lines: Vec<wezterm_term::Line>,
    saved_cols: usize,
    target_cols: usize,
    legacy: bool,
) -> Vec<wezterm_term::Line> {
    let trim = |lines: &mut Vec<wezterm_term::Line>| {
        while lines.last().is_some_and(|line| line.is_whitespace()) {
            lines.pop();
        }
    };
    trim(&mut lines);
    if legacy {
        lines.pop();
        trim(&mut lines);
    }
    let mut out = if saved_cols != target_cols {
        reflow_lines(lines, target_cols)
    } else {
        if lines.len() > PANE_CONTENT_CAP_LINES {
            let drop = lines.len() - PANE_CONTENT_CAP_LINES;
            lines.drain(0..drop);
        }
        lines
    };
    // Narrower reflow can wrap trailing spaces on the final line onto a new
    // blank row; trim again so restored scrollback never ends with blanks.
    trim(&mut out);
    out
}

/// Remove any orphaned content directories under `session_content/` that
/// are not referenced by either the current session or last-closed-window
/// envelope. Best-effort; failures are logged at debug level so a flaky
/// filesystem does not derail the save path.
fn gc_content_dirs(keep: &[&str]) {
    let root = content_root_dir();
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(e) => {
            log::debug!("content GC skipped, cannot list {}: {e:#}", root.display());
            return;
        }
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if keep.iter().any(|k| k == &name.as_str()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if let Err(e) = std::fs::remove_dir_all(&path) {
                log::debug!("content GC could not remove {}: {e:#}", path.display());
            }
        }
    }
}

fn collect_leaf_entries(node: &SavedPaneNode, out: &mut Vec<SavedPaneEntry>) {
    match node {
        SavedPaneNode::Empty => {}
        SavedPaneNode::Split { left, right, .. } => {
            collect_leaf_entries(left, out);
            collect_leaf_entries(right, out);
        }
        SavedPaneNode::Leaf(entry) => out.push(entry.clone()),
    }
}

/// Convert a saved `file://` working-directory URL into a spawnable path.
///
/// Returns `None` for non-file schemes and for hosts that do not identify
/// this machine, so a foreign (e.g. ssh) cwd never leaks into a local spawn.
fn cwd_from_working_dir(working_dir: Option<&SerdeUrl>) -> Option<String> {
    let local_hostname = crate::local_hostname::current();
    cwd_from_working_dir_with_hostname(working_dir, local_hostname.as_deref())
}

fn cwd_from_working_dir_with_hostname(
    working_dir: Option<&SerdeUrl>,
    local_hostname: Option<&str>,
) -> Option<String> {
    let url = working_dir?;
    if url.url.scheme() != "file" {
        return None;
    }
    let mut url = url.url.clone();
    if let Some(host) = url.host_str() {
        // `to_file_path` refuses any host other than empty or `localhost`,
        // but OSC 7 reporters conventionally use the real local hostname.
        // Treat this machine's exact hostname as local; any other host keeps the
        // strict behavior so a remote cwd cannot leak into a local spawn.
        if crate::local_hostname::is_local_file_host(Some(host), local_hostname) {
            // `Url::set_host(None)` updates the serialized file URL but leaves
            // its internal host value intact in url 2.5.7, so `to_file_path`
            // still rejects it. Rewrite a proven-local host to the one value
            // that `to_file_path` explicitly accepts.
            url.set_host(Some("localhost")).ok()?;
        }
    }
    url.to_file_path()
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

fn is_ssh_domain_name(name: &str) -> bool {
    name.starts_with("SSH:") || name.starts_with("SSHMUX:")
}

/// Working directory to hand to `spawn_pane` on restore.
///
/// An ssh-domain pane's OSC 7 cwd is `file://<remote-host>/path`;
/// `to_file_path` refuses remote-host URLs, so those panes used to restore
/// into the remote home directory. The path component is meaningful on the
/// remote side, so pass it through for ssh domains. Local domains accept
/// empty/`localhost` hosts plus this machine's exact hostname (see
/// `cwd_from_working_dir`); any other host still fails conversion, so a
/// leftover remote path cannot leak into a local spawn.
fn cwd_for_restore(domain_name: &str, working_dir: Option<&SerdeUrl>) -> Option<String> {
    if is_ssh_domain_name(domain_name) {
        let url = working_dir?;
        if url.url.scheme() != "file" {
            return None;
        }
        let path = url.url.path();
        return (!path.is_empty() && path != "/").then(|| path.to_string());
    }
    cwd_from_working_dir(working_dir)
}

fn focused_window_id() -> Option<MuxWindowId> {
    match frontend::try_front_end() {
        Some(fe) => fe.focused_ordinary_mux_window_id(),
        None => Mux::get()
            .iter_windows()
            .into_iter()
            .filter(|id| !is_window_logically_closed(*id))
            .max(),
    }
}

// ---------- Pristine state + logically-closed window tracking ----------

// Counts active RestoringGuards so concurrent / nested restores compose
// correctly. mark_dirty is a no-op when depth > 0; the last guard applies
// any pending menu changes, or leaves a startup-only restore pristine.
static RESTORING_DEPTH: AtomicUsize = AtomicUsize::new(0);
static MUX_DIRTY: AtomicBool = AtomicBool::new(false);
static RESTORE_KEEP_DIRTY: AtomicBool = AtomicBool::new(false);
/// Set once the on-disk session snapshot has been restored into this
/// process. From that point the live mux is strictly more authoritative
/// than the file, so exit-time saves must not preserve the old file in
/// favor of a "trivial" live session: trivial then means the user closed
/// the restored tabs on purpose.
static SNAPSHOT_CONSUMED: AtomicBool = AtomicBool::new(false);
/// Set when startup looked for a snapshot and found none. Together with
/// SNAPSHOT_CONSUMED it marks the process that owns the session file, the
/// only one allowed to refresh it while running.
static STARTUP_FOUND_NO_SNAPSHOT: AtomicBool = AtomicBool::new(false);
/// Bumped on every window, tab or pane change so the periodic save only
/// rewrites the snapshot after something actually changed.
static SESSION_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Release builds abort on panic and a force quit skips the exit path, so the
/// snapshot is refreshed while running instead of only at a clean exit.
const PERIODIC_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(60);
/// Set when startup restored only part of the saved session. The original
/// snapshot and its scrollback sidecars remain the only complete copy, so
/// this process must not replace or delete them on exit.
static SNAPSHOT_RESTORE_INCOMPLETE: AtomicBool = AtomicBool::new(false);
static PERIODIC_SAVE_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn session_write_lock() -> &'static Mutex<()> {
    static LOCK: std::sync::OnceLock<Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn logically_closed() -> &'static Mutex<HashSet<MuxWindowId>> {
    static SET: std::sync::OnceLock<Mutex<HashSet<MuxWindowId>>> = std::sync::OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

/// The live window behind the closed-window snapshot, with the snapshot's
/// content dir so a file written by another instance is not mistaken for it.
fn last_closed_window() -> &'static Mutex<Option<(MuxWindowId, String)>> {
    static LAST: std::sync::OnceLock<Mutex<Option<(MuxWindowId, String)>>> =
        std::sync::OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

/// A window holding one default shell nobody typed into. A gui-startup handler
/// that runs a program or sends a command never opens one of these.
fn is_unused_shell_window(window_id: MuxWindowId) -> bool {
    let mux = Mux::get();
    let Some(window) = mux.get_window(window_id) else {
        return false;
    };
    let panes: Vec<_> = window
        .iter()
        .flat_map(|tab| tab.iter_panes_ignoring_zoom())
        .collect();
    panes.len() == 1
        && panes[0]
            .pane
            .downcast_ref::<LocalPane>()
            .is_some_and(|pane| pane.is_unused_shell())
}

pub fn mark_dirty() {
    if RESTORING_DEPTH.load(Ordering::Acquire) > 0 {
        return;
    }
    SESSION_GENERATION.fetch_add(1, Ordering::AcqRel);
    MUX_DIRTY.store(true, Ordering::Release);
}

fn is_dirty() -> bool {
    MUX_DIRTY.load(Ordering::Acquire)
}

pub fn mark_window_logically_closed(window_id: MuxWindowId) {
    logically_closed().lock().insert(window_id);
    SESSION_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn forget_logically_closed(window_id: MuxWindowId) {
    if logically_closed().lock().remove(&window_id) {
        SESSION_GENERATION.fetch_add(1, Ordering::AcqRel);
    }
}

pub(crate) fn is_window_logically_closed(window_id: MuxWindowId) -> bool {
    logically_closed().lock().contains(&window_id)
}

fn should_remove_empty_session_file(snapshot_consumed: bool, snapshot_errors: bool) -> bool {
    snapshot_consumed && !snapshot_errors
}

fn record_startup_restore_outcome(outcome: SessionRestoreOutcome) {
    let complete = outcome.is_complete();
    SNAPSHOT_CONSUMED.store(complete, Ordering::Release);
    SNAPSHOT_RESTORE_INCOMPLETE.store(!complete, Ordering::Release);
    if !complete {
        // Windows that fail to restore (ssh host down, missing domain) were
        // previously dropped with only a log line; the user just saw fewer
        // windows come back. Surface it, and say the snapshot survives.
        let missing = outcome
            .expected_windows
            .saturating_sub(outcome.restored_windows);
        persistent_toast_notification(
            "Session Restore",
            &format!(
                "{missing} of {} window{} could not be restored. The saved session is kept and will be retried on the next launch.",
                outcome.expected_windows,
                if outcome.expected_windows == 1 { "" } else { "s" },
            ),
        );
    }
}

fn should_preserve_existing_session_snapshot() -> bool {
    SNAPSHOT_RESTORE_INCOMPLETE.load(Ordering::Acquire)
}

/// A secondary instance (one command, `--always-new-process`) never ran the
/// startup restore, so it must not race the owner by rewriting the file.
fn owns_session_file(snapshot_consumed: bool, startup_found_no_snapshot: bool) -> bool {
    snapshot_consumed || startup_found_no_snapshot
}

fn periodic_save_due(owner: bool, current_generation: u64, saved_generation: u64) -> bool {
    owner && current_generation != saved_generation
}

/// Refresh the session snapshot while running, at most once per interval and
/// only after a window, tab or pane change. Captures pane lines on the main
/// thread, then offloads bincode encoding, sidecar writes, fsync, and GC to a
/// background worker thread so the UI never stutters. The exit save stays the
/// final synchronous word and serializes behind `session_write_lock()`.
pub fn start_periodic_session_snapshot() {
    spawn(async move {
        let mut saved_generation = SESSION_GENERATION.load(Ordering::Acquire);
        loop {
            smol::Timer::after(PERIODIC_SNAPSHOT_INTERVAL).await;
            if !config::configuration().restore_previous_session {
                continue;
            }
            let owner = owns_session_file(
                SNAPSHOT_CONSUMED.load(Ordering::Acquire),
                STARTUP_FOUND_NO_SNAPSHOT.load(Ordering::Acquire),
            );
            let generation = SESSION_GENERATION.load(Ordering::Acquire);
            if RESTORING_DEPTH.load(Ordering::Acquire) > 0
                || !periodic_save_due(owner, generation, saved_generation)
            {
                continue;
            }
            if PERIODIC_SAVE_IN_FLIGHT
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                continue;
            }
            let started = std::time::Instant::now();
            let captured = capture_session_snapshot(false);
            let result = match captured {
                Some(captured) => smol::unblock(move || persist_captured_session(captured)).await,
                None => Ok(()),
            };
            PERIODIC_SAVE_IN_FLIGHT.store(false, Ordering::Release);
            match result {
                Ok(()) => {
                    saved_generation = generation;
                    log::debug!("periodic session snapshot saved in {:?}", started.elapsed());
                }
                Err(err) => log::warn!("periodic session snapshot failed: {err:#}"),
            }
        }
    })
    .detach();
}

struct RestoringGuard {
    keep_dirty: bool,
}

impl RestoringGuard {
    fn new() -> Self {
        RESTORING_DEPTH.fetch_add(1, Ordering::AcqRel);
        Self { keep_dirty: false }
    }

    fn for_menu() -> Self {
        let mut guard = Self::new();
        // A failed menu restore must not erase changes made before it began.
        guard.keep_dirty = is_dirty();
        guard
    }

    fn restored(mut self) {
        self.keep_dirty = true;
    }
}

impl Drop for RestoringGuard {
    fn drop(&mut self) {
        // Carry successful menu restores across overlapping guards, including
        // a later failing restore. Startup-only restores still end pristine.
        if self.keep_dirty {
            RESTORE_KEEP_DIRTY.store(true, Ordering::Release);
        }
        let prev = RESTORING_DEPTH.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            let keep_dirty = RESTORE_KEEP_DIRTY.swap(false, Ordering::AcqRel);
            MUX_DIRTY.store(keep_dirty, Ordering::Release);
            if keep_dirty {
                SESSION_GENERATION.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
}

// ---------- Triviality / emptiness ----------

/// Decide triviality from tab count alone. `Some(true)` means trivial,
/// `Some(false)` means definitely not, `None` means inspect the single tab's
/// pane count and scrollback to decide.
fn tab_count_triviality(tab_count: usize) -> Option<bool> {
    match tab_count {
        // Zero tabs: a pristine startup window from
        // applicationOpenUntitledFile whose first tab is still being spawned
        // asynchronously. Treat as trivial so the auto-restore lookup reuses
        // it instead of leaving a phantom window beside the restored ones.
        0 => Some(true),
        1 => None,
        _ => Some(false),
    }
}

fn is_window_trivial(window_id: MuxWindowId) -> bool {
    let mux = Mux::get();
    let Some(window) = mux.get_window(window_id) else {
        return true;
    };
    if let Some(verdict) = tab_count_triviality(window.len()) {
        return verdict;
    }
    let Some(tab) = window.get_by_idx(0) else {
        return true;
    };
    let panes = tab.iter_panes_ignoring_zoom();
    if panes.len() != 1 {
        return false;
    }
    if panes[0].pane.get_program_resume(false).is_some() {
        return false;
    }
    let dims = panes[0].pane.get_dimensions();
    // RenderableDimensions::scrollback_rows is the total line count *including*
    // the viewport, so `<= viewport_rows` means no history has scrolled off —
    // i.e. the shell has emitted only its prompt.
    dims.scrollback_rows <= dims.viewport_rows
}

fn is_window_empty(window_id: MuxWindowId) -> bool {
    // For the menu-restore "replace current empty window" check we use the
    // same definition as triviality: 1 tab + 1 pane + no scrollback.
    is_window_trivial(window_id)
}

// ---------- Snapshot building ----------

/// Map the live active-tab index onto the subset of tabs that made it into the
/// snapshot. `retained` holds the original indices, ascending. When the active
/// tab itself was dropped, fall back to the nearest retained tab before it.
fn retained_active_idx(original_active: usize, retained: &[usize]) -> usize {
    retained
        .iter()
        .take_while(|&&idx| idx <= original_active)
        .count()
        .saturating_sub(1)
}

fn build_snapshot_for_window(
    window_id: MuxWindowId,
    content_dir: Option<&std::path::Path>,
    mut pending_sidecars: Option<&mut Vec<PendingSidecar>>,
    capture_resume: Option<bool>,
) -> anyhow::Result<SavedWindowSnapshot> {
    let mux = Mux::get();
    let window = mux
        .get_window(window_id)
        .ok_or_else(|| anyhow!("window {window_id} not found"))?;

    let mut tabs = Vec::new();
    let mut retained = Vec::new();
    for (idx, tab) in window.iter().enumerate() {
        let pane_tree = SavedPaneNode::from_live(
            tab.codec_pane_tree(),
            &mux,
            content_dir,
            pending_sidecars.as_deref_mut(),
            capture_resume,
        )?;
        if pane_tree.is_empty() {
            // Every pane in this tab was unresolvable; restoring it would
            // produce a tab with nothing in it.
            log::warn!(
                "session snapshot skips tab {} of window {window_id}: no restorable panes",
                tab.tab_id()
            );
            continue;
        }
        tabs.push(SavedTabSnapshot {
            title: tab.get_title(),
            pane_tree,
        });
        retained.push(idx);
    }

    if tabs.is_empty() {
        return Err(anyhow!("window {window_id} has no restorable tabs"));
    }

    Ok(SavedWindowSnapshot {
        active_tab_idx: retained_active_idx(window.get_active_idx(), &retained),
        window_title: window.get_title().to_string(),
        is_focused: focused_window_id() == Some(window_id),
        tabs,
    })
}

// ---------- Atomic write helpers ----------

fn write_json_atomic<T: Serialize>(file_name: &std::path::Path, value: &T) -> anyhow::Result<()> {
    if let Some(parent) = file_name.parent() {
        config::create_user_owned_dirs(parent)
            .with_context(|| format!("create snapshot dir {}", parent.display()))?;
    }

    let encoded = serde_json::to_string_pretty(value).context("encode snapshot")?;
    // Atomic write with strict 0o600 permissions: saved OSC 7577 resume
    // commands are as sensitive as a shell startup file and must not be
    // readable or writable by other users.
    let tmp = file_name.with_file_name(format!(
        "{}.{}.{}.tmp",
        file_name.file_stem().unwrap_or_default().to_string_lossy(),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    if let Err(e) = write_private_file(&tmp, format!("{encoded}\n").as_bytes()) {
        // A full disk fails here every minute, each time under a new name.
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("write {}", tmp.display()));
    }
    if let Err(e) = std::fs::rename(&tmp, &file_name) {
        // Don't leave the sibling temp file behind to accumulate in the
        // long-lived config dir when the rename half of the swap fails.
        let _ = std::fs::remove_file(&tmp);
        return Err(e)
            .with_context(|| format!("rename {} -> {}", tmp.display(), file_name.display()));
    }
    Ok(())
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_data().ok();
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, bytes)
    }
}

// ---------- Save entry points ----------

fn is_hotkey_window(window_id: MuxWindowId) -> bool {
    frontend::try_front_end().is_some_and(|fe| fe.is_hotkey_window(window_id))
}

pub fn save_closed_window_snapshot(window_id: MuxWindowId) -> anyhow::Result<()> {
    if is_hotkey_window(window_id) {
        return Ok(());
    }
    if is_window_trivial(window_id) {
        return Ok(());
    }
    let content_dir_name = new_content_dir_name("closed");
    let content_dir = content_root_dir().join(&content_dir_name);
    if let Err(e) = config::create_user_owned_dirs(&content_dir) {
        log::debug!(
            "scrollback dir {} could not be created: {e:#}",
            content_dir.display()
        );
    }
    // Intentionally closing a window discards OSC 7577 resume records per spec.
    let snapshot = match build_snapshot_for_window(window_id, Some(&content_dir), None, None) {
        Ok(s) => s,
        Err(e) => {
            // The envelope will never reference this dir; drop its sidecars.
            let _ = std::fs::remove_dir_all(&content_dir);
            return Err(e);
        }
    };
    let envelope = SavedClosedWindow {
        version: SNAPSHOT_VERSION,
        content_dir: content_dir_name.clone(),
        window: snapshot,
    };
    let result = write_json_atomic(&closed_window_file(), &envelope);
    match &result {
        Ok(()) => {
            *last_closed_window().lock() = Some((window_id, content_dir_name));
            gc_kept_content_dirs()
        }
        // Envelope was never persisted, so gc (which keeps only referenced
        // dirs) would not have caught this one until some later successful
        // save. Remove the now-unreferenced sidecars now.
        Err(_) => {
            let _ = std::fs::remove_dir_all(&content_dir);
        }
    }
    result
}

fn snapshot_save_due_from(
    restoring_depth: usize,
    owner: bool,
    dirty: bool,
    checkpoint: bool,
) -> bool {
    if restoring_depth > 0 || !owner {
        return false;
    }
    // Output and cwd changes do not set MUX_DIRTY. Before replacing the
    // app (`checkpoint == true`), refresh even a pristine session, but only
    // in the process that owns the session file.
    checkpoint || dirty
}

fn snapshot_save_due(checkpoint: bool) -> bool {
    let owner = owns_session_file(
        SNAPSHOT_CONSUMED.load(Ordering::Acquire),
        STARTUP_FOUND_NO_SNAPSHOT.load(Ordering::Acquire),
    );
    snapshot_save_due_from(
        RESTORING_DEPTH.load(Ordering::Acquire),
        owner,
        is_dirty(),
        checkpoint,
    )
}

pub fn save_session_checkpoint() -> anyhow::Result<()> {
    save_session_snapshot_impl(true)
}

fn capture_session_snapshot(checkpoint: bool) -> Option<CapturedSession> {
    if !snapshot_save_due(checkpoint) {
        return None;
    }
    if should_preserve_existing_session_snapshot() {
        log::warn!("preserving session snapshot after an incomplete startup restore");
        return None;
    }

    let mux = Mux::get();
    let mut window_ids = mux.iter_windows();
    window_ids.sort();

    let content_dir_name = new_content_dir_name("session");
    let mut windows = Vec::new();
    let mut pending_sidecars = Vec::new();
    let mut snapshot_errors = false;
    for id in window_ids {
        if is_window_logically_closed(id) || is_hotkey_window(id) {
            continue;
        }
        match build_snapshot_for_window(id, None, Some(&mut pending_sidecars), Some(checkpoint)) {
            Ok(snap) => windows.push(snap),
            Err(err) => {
                snapshot_errors = true;
                log::debug!("skip window {id} for session snapshot: {err:#}");
            }
        }
    }

    Some(CapturedSession {
        content_dir_name,
        windows,
        pending_sidecars,
        snapshot_errors,
        snapshot_consumed: SNAPSHOT_CONSUMED.load(Ordering::Acquire),
    })
}

fn persist_captured_session(mut captured: CapturedSession) -> anyhow::Result<()> {
    let _write_guard = session_write_lock().lock();

    // Don't overwrite a useful saved session with a session that is entirely
    // trivial (e.g. a single fresh shell prompt the user opened and closed).
    if captured.windows.is_empty() {
        if should_remove_empty_session_file(captured.snapshot_consumed, captured.snapshot_errors) {
            let _ = std::fs::remove_file(session_file());
            gc_kept_content_dirs();
        }
        return Ok(());
    }

    let content_dir = content_root_dir().join(&captured.content_dir_name);
    if !captured.pending_sidecars.is_empty() {
        if let Err(e) = config::create_user_owned_dirs(&content_dir) {
            log::debug!(
                "scrollback dir {} could not be created: {e:#}",
                content_dir.display()
            );
        }
        let mut refs = std::collections::HashMap::new();
        for sidecar in captured.pending_sidecars {
            if let Some(content_ref) = write_pane_sidecar(
                &content_dir,
                sidecar.pane_id,
                sidecar.lines,
                sidecar.cols,
                sidecar.rows,
            ) {
                refs.insert(sidecar.pane_id, content_ref);
            }
        }
        if !refs.is_empty() {
            for window in &mut captured.windows {
                for tab in &mut window.tabs {
                    attach_sidecar_refs(&mut tab.pane_tree, &refs);
                }
            }
        }
    }

    // Only guard the old file while it has not been consumed: once this
    // process restored it, a trivial live session reflects tabs the user
    // closed after the restore and must replace the snapshot, not lose to it.
    if captured.windows.len() == 1 && !captured.snapshot_consumed {
        let w = &captured.windows[0];
        let mut leaves = Vec::new();
        if let Some(t) = w.tabs.first() {
            collect_leaf_entries(&t.pane_tree, &mut leaves);
        }
        let has_content = leaves
            .iter()
            .any(|l| l.content_ref.is_some() || l.program_resume.is_some());
        if w.tabs.len() <= 1 && leaves.len() <= 1 && !has_content {
            let _ = std::fs::remove_dir_all(&content_dir);
            return Ok(());
        }
    }

    let session = SavedSession {
        version: SNAPSHOT_VERSION,
        content_dir: captured.content_dir_name,
        windows: captured.windows,
    };
    let result = write_json_atomic(&session_file(), &session);
    match &result {
        Ok(()) => gc_kept_content_dirs(),
        // Envelope was never persisted; drop the orphaned sidecar dir instead
        // of waiting for a later successful save to gc it.
        Err(_) => {
            let _ = std::fs::remove_dir_all(&content_dir);
        }
    }
    result
}

fn save_session_snapshot_impl(checkpoint: bool) -> anyhow::Result<()> {
    let Some(captured) = capture_session_snapshot(checkpoint) else {
        return Ok(());
    };
    persist_captured_session(captured)
}

/// Sweep `session_content/` so only the directories referenced by the
/// current `last_session.json` and `last_closed_window.json` envelopes
/// survive. Called after each successful envelope write.
fn gc_kept_content_dirs() {
    let mut keep_strings = Vec::new();
    if let Ok(Some(session)) = load_session_from_path(&session_file()) {
        if !session.content_dir.is_empty() {
            keep_strings.push(session.content_dir);
        }
    }
    if let Ok(Some(closed)) = load_closed_window_from_path(&closed_window_file()) {
        if !closed.content_dir.is_empty() {
            keep_strings.push(closed.content_dir);
        }
    }
    let keep_refs: Vec<&str> = keep_strings.iter().map(|s| s.as_str()).collect();
    gc_content_dirs(&keep_refs);
}

// ---------- Load entry points ----------

fn session_file_is_private_to_current_user(file_name: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::metadata(file_name) else {
            return false;
        };
        let euid = unsafe { libc::geteuid() };
        // Must be owned by the current user and not writable by group/other.
        meta.uid() == euid && (meta.mode() & 0o022) == 0
    }
    #[cfg(not(unix))]
    {
        let _ = file_name;
        true
    }
}

fn strip_program_resumes_in_node(node: &mut SavedPaneNode) {
    match node {
        SavedPaneNode::Empty => {}
        SavedPaneNode::Split { left, right, .. } => {
            strip_program_resumes_in_node(left);
            strip_program_resumes_in_node(right);
        }
        SavedPaneNode::Leaf(entry) => {
            entry.program_resume = None;
        }
    }
}

fn session_has_program_resume(windows: &[SavedWindowSnapshot]) -> bool {
    let mut leaves = Vec::new();
    for window in windows {
        for tab in &window.tabs {
            collect_leaf_entries(&tab.pane_tree, &mut leaves);
        }
    }
    leaves.iter().any(|leaf| leaf.program_resume.is_some())
}

fn load_session_from_path(file_name: &std::path::Path) -> anyhow::Result<Option<SavedSession>> {
    let contents = match std::fs::read_to_string(file_name) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(anyhow::Error::new(err).context(format!("read {}", file_name.display())));
        }
    };

    let mut session: SavedSession = match serde_json::from_str(&contents) {
        Ok(s) => s,
        Err(err) => {
            log::warn!(
                "ignoring corrupt session snapshot at {}: {err}",
                file_name.display()
            );
            return Ok(None);
        }
    };

    if session.version != SNAPSHOT_VERSION {
        log::warn!(
            "ignoring session snapshot at {} with unsupported version {} (expected {})",
            file_name.display(),
            session.version,
            SNAPSHOT_VERSION
        );
        return Ok(None);
    }

    if session.windows.is_empty() {
        return Ok(None);
    }

    if session_has_program_resume(&session.windows)
        && !session_file_is_private_to_current_user(file_name)
    {
        log::warn!(
            "discarding OSC 7577 program resume entries from {}: file ownership or permissions are not private to the current user",
            file_name.display()
        );
        for window in &mut session.windows {
            for tab in &mut window.tabs {
                strip_program_resumes_in_node(&mut tab.pane_tree);
            }
        }
    }

    Ok(Some(session))
}

fn load_session() -> anyhow::Result<Option<SavedSession>> {
    load_session_from_path(&session_file())
}

fn load_closed_window_from_path(
    file_name: &std::path::Path,
) -> anyhow::Result<Option<SavedClosedWindow>> {
    let contents = match std::fs::read_to_string(file_name) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(anyhow::Error::new(err).context(format!("read {}", file_name.display())));
        }
    };

    let closed: SavedClosedWindow = match serde_json::from_str(&contents) {
        Ok(c) => c,
        Err(err) => {
            log::warn!(
                "ignoring corrupt closed-window snapshot at {}: {err}",
                file_name.display()
            );
            return Ok(None);
        }
    };

    if closed.version != SNAPSHOT_VERSION {
        log::warn!(
            "ignoring closed-window snapshot at {} with unsupported version {} (expected {})",
            file_name.display(),
            closed.version,
            SNAPSHOT_VERSION
        );
        return Ok(None);
    }

    Ok(Some(closed))
}

fn load_closed_window() -> anyhow::Result<Option<SavedClosedWindow>> {
    load_closed_window_from_path(&closed_window_file())
}

fn delete_closed_window_file() {
    let path = closed_window_file();
    if let Err(err) = std::fs::remove_file(&path) {
        if err.kind() != std::io::ErrorKind::NotFound {
            log::debug!("could not remove {}: {err:#}", path.display());
        }
    }
}

// ---------- OSC 7577 Program Resume Execution ----------

// Constant wrapper scripts: argv elements are passed purely as OS positional
// parameters (`"$@"`), never interpolated into shell source text. Resolving
// bare names via `whence -p` / `type -P` ensures only external binaries on the
// user's PATH run (never aliases, functions, or builtins such as `eval`).
// zsh runs a function named like the resolved path in place of the file,
// `exec` included, so the zsh scripts drop one first; an interactive shell
// has read the user's .zshrc by then.
//
// Both end in a login shell when the program cannot be found, so the pane and
// its restored history stay. They first turn off `err_exit` / `set -e`, which
// a user's rc file may have set: the lookups and `unfunction` return non-zero
// in the normal case, and the shell would exit there and close the pane.
//
// The job scripts keep the wrapper alive to become that shell once the
// program exits. With job control on, Ctrl+Z in the program made zsh drop the
// rest of the script and exit, closing the pane with the program in it, and
// left bash at a prompt with the program gone. With it off the program stays
// in the session leader's process group, which is orphaned, so the kernel
// discards SIGTSTP as it does for a pane's first process. Ctrl+C and Ctrl+\
// then reach the wrapper too; the handlers keep it alive and are reset in
// the subshell, so the program still gets the default action.
const ZSH_RESUME_FIRST_SCRIPT: &str = concat!(
    r#"builtin setopt no_err_exit no_err_return; __kaku_a0="$1"; shift; "#,
    r#"case "$__kaku_a0" in /*) __kaku_p="$__kaku_a0" ;; *) __kaku_p=$(builtin whence -p -- "$__kaku_a0" 2>/dev/null) ;; esac; "#,
    r#"if [ -n "$__kaku_p" ] && [ -x "$__kaku_p" ] && [ ! -d "$__kaku_p" ]; then "#,
    r#"builtin unfunction -- "$__kaku_p" 2>/dev/null; exec -a "$__kaku_a0" -- "$__kaku_p" "$@"; "#,
    r#"fi; exec "$0" -l"#,
);

const ZSH_RESUME_JOB_SCRIPT: &str = concat!(
    r#"builtin setopt no_err_exit no_err_return; __kaku_a0="$1"; shift; "#,
    r#"case "$__kaku_a0" in /*) __kaku_p="$__kaku_a0" ;; *) __kaku_p=$(builtin whence -p -- "$__kaku_a0" 2>/dev/null) ;; esac; "#,
    r#"if [ -n "$__kaku_p" ] && [ -x "$__kaku_p" ] && [ ! -d "$__kaku_p" ]; then "#,
    r#"builtin unsetopt monitor; builtin trap : INT QUIT; "#,
    r#"(builtin unfunction -- "$__kaku_p" 2>/dev/null; exec -a "$__kaku_a0" -- "$__kaku_p" "$@"); "#,
    r#"fi; exec "$0" -l"#,
);

const BASH_RESUME_FIRST_SCRIPT: &str = concat!(
    r#"builtin set +e; __kaku_a0="$1"; shift; "#,
    r#"case "$__kaku_a0" in /*) __kaku_p="$__kaku_a0" ;; *) __kaku_p=$(builtin type -P -- "$__kaku_a0" 2>/dev/null) ;; esac; "#,
    r#"if [ -n "$__kaku_p" ] && [ -x "$__kaku_p" ] && [ ! -d "$__kaku_p" ]; then "#,
    r#"builtin exec -a "$__kaku_a0" "$__kaku_p" "$@"; "#,
    r#"fi; builtin exec "$0" -l"#,
);

const BASH_RESUME_JOB_SCRIPT: &str = concat!(
    r#"builtin set +e; __kaku_a0="$1"; shift; "#,
    r#"case "$__kaku_a0" in /*) __kaku_p="$__kaku_a0" ;; *) __kaku_p=$(builtin type -P -- "$__kaku_a0" 2>/dev/null) ;; esac; "#,
    r#"if [ -n "$__kaku_p" ] && [ -x "$__kaku_p" ] && [ ! -d "$__kaku_p" ]; then "#,
    r#"builtin set +m; builtin trap : INT QUIT; "#,
    r#"(builtin exec -a "$__kaku_a0" "$__kaku_p" "$@"); "#,
    r#"fi; builtin exec "$0" -l"#,
);

const FISH_RESUME_FIRST_SCRIPT: &str = concat!(
    r#"set -l __kaku_sh $argv[1]; set -l __kaku_a0 $argv[2]; set -l __kaku_args $argv[3..]; "#,
    r#"if string match -q '/*' -- $__kaku_a0; set -l __kaku_p $__kaku_a0; else; set -l __kaku_p (command -v -- $__kaku_a0 2>/dev/null); end; "#,
    r#"if test -n "$__kaku_p" -a -x "$__kaku_p" -a ! -d "$__kaku_p"; exec $__kaku_p $__kaku_args; end; "#,
    r#"exec $__kaku_sh -l"#,
);

const FISH_RESUME_JOB_SCRIPT: &str = concat!(
    r#"set -l __kaku_sh $argv[1]; set -l __kaku_a0 $argv[2]; set -l __kaku_args $argv[3..]; "#,
    r#"if string match -q '/*' -- $__kaku_a0; set -l __kaku_p $__kaku_a0; else; set -l __kaku_p (command -v -- $__kaku_a0 2>/dev/null); end; "#,
    r#"if test -n "$__kaku_p" -a -x "$__kaku_p" -a ! -d "$__kaku_p"; $__kaku_p $__kaku_args; end; "#,
    r#"exec $__kaku_sh -l"#,
);

fn resolve_default_shell_for_resume() -> String {
    let cfg = config::configuration();
    if let Some(prog) = cfg.default_prog.as_ref() {
        if let Some(first) = prog.first() {
            let extra_only_login = prog[1..].iter().all(|a| a == "-l" || a == "--login");
            if extra_only_login {
                return first.clone();
            }
            // Custom default_prog with non-standard arguments: fall back to
            // launching the resumed argv directly rather than guessing flags.
            return String::new();
        }
    }
    portable_pty::CommandBuilder::new_default_prog().get_shell()
}

fn build_program_resume_command(
    argv: &[String],
    is_first_process: bool,
    default_shell: &str,
) -> portable_pty::CommandBuilder {
    let shell_name = std::path::Path::new(default_shell)
        .file_name()
        .and_then(|s| s.to_str());
    // Interactive, so the program gets the PATH that version managers and
    // tool installers add in .zshrc / .bashrc. The exception is a pane's
    // first process under bash: an interactive bash ignores SIGTSTP, SIGTTIN
    // and SIGTTOU and `exec` hands that to the program and its children.
    match shell_name {
        Some("zsh") => {
            let mut cmd = portable_pty::CommandBuilder::new(default_shell);
            if is_first_process {
                cmd.args(["-l", "-i", "-c", ZSH_RESUME_FIRST_SCRIPT, default_shell]);
            } else {
                cmd.args(["-l", "-i", "-c", ZSH_RESUME_JOB_SCRIPT, default_shell]);
            }
            cmd.args(argv);
            cmd
        }
        Some("bash") => {
            let mut cmd = portable_pty::CommandBuilder::new(default_shell);
            if is_first_process {
                cmd.args(["-l", "-c", BASH_RESUME_FIRST_SCRIPT, default_shell]);
            } else {
                cmd.args(["-l", "-i", "-c", BASH_RESUME_JOB_SCRIPT, default_shell]);
            }
            cmd.args(argv);
            cmd
        }
        Some("fish") => {
            let mut cmd = portable_pty::CommandBuilder::new(default_shell);
            if is_first_process {
                cmd.args(["-l", "-i", "-c", FISH_RESUME_FIRST_SCRIPT, default_shell]);
            } else {
                cmd.args(["-l", "-i", "-c", FISH_RESUME_JOB_SCRIPT, default_shell]);
            }
            cmd.args(argv);
            cmd
        }
        _ => portable_pty::CommandBuilder::from_argv(argv.iter().map(Into::into).collect()),
    }
}

/// Re-validate a persisted OSC 7577 record before spawning. Returns the
/// sanitized `CommandBuilder` and working directory, or `None` if the record
/// must be discarded/skipped per spec.
fn prepare_program_resume(
    domain_name: &str,
    resume: &SavedProgramResume,
    current_euid: u32,
    is_elevated: bool,
    default_shell: &str,
) -> Option<(portable_pty::CommandBuilder, Option<String>)> {
    use termwiz::escape::osc::{
        is_valid_program_resume_argv0, is_valid_program_resume_cwd, is_valid_program_resume_text,
        PROGRAM_RESUME_MAX_ARGV,
    };

    if is_elevated || domain_name != "local" || resume.uid != current_euid {
        return None;
    }
    if resume.argv.is_empty() || resume.argv.len() > PROGRAM_RESUME_MAX_ARGV {
        return None;
    }
    if !is_valid_program_resume_argv0(&resume.argv[0])
        || !resume
            .argv
            .iter()
            .all(|arg| is_valid_program_resume_text(arg))
    {
        return None;
    }

    // Spec working-directory priority:
    // 1. Report `cwd=` key (if present and missing on disk, DO NOT resume).
    // 2. OS process cwd captured at accept time (if still a directory).
    // 3. Default new-shell directory (never untrusted OSC 7).
    let cwd = if let Some(report_cwd) = resume.report_cwd.as_ref() {
        if !is_valid_program_resume_cwd(report_cwd) || !std::path::Path::new(report_cwd).is_dir() {
            return None;
        }
        Some(report_cwd.clone())
    } else if let Some(process_cwd) = resume.process_cwd.as_ref() {
        if is_valid_program_resume_cwd(process_cwd) && std::path::Path::new(process_cwd).is_dir() {
            Some(process_cwd.clone())
        } else {
            None
        }
    } else {
        None
    };

    let cmd = build_program_resume_command(&resume.argv, resume.is_first_process, default_shell);
    Some((cmd, cwd))
}

/// How long resumed programs have to run before the restore counts as
/// survived. A program whose first screens crash the GUI does so after the
/// spawn calls returned, well inside this.
const RESUME_SETTLE_TIME: std::time::Duration = std::time::Duration::from_secs(20);

/// Crash-loop guard for OSC 7577 restores: if the previous launch resumed
/// programs and then died before they had settled, skip executing resume
/// commands once so the terminal does not crash-loop. The marker outlives
/// the spawn calls (`settle`) and is cleared by a clean exit.
struct ResumeAttemptGuard {
    marker_path: Option<PathBuf>,
}

impl ResumeAttemptGuard {
    fn begin(marker_path: PathBuf, has_resumes: bool) -> (Self, bool) {
        if !has_resumes {
            return (Self { marker_path: None }, false);
        }
        if marker_path.exists() {
            let _ = std::fs::remove_file(&marker_path);
            log::warn!(
                "skipping OSC 7577 program resume after a previous restore did not finish cleanly"
            );
            return (Self { marker_path: None }, false);
        }
        if let Some(parent) = marker_path.parent() {
            let _ = config::create_user_owned_dirs(parent);
        }
        let _ = write_private_file(&marker_path, b"in-progress\n");
        RESUME_MARKER_IS_OURS.store(true, std::sync::atomic::Ordering::Relaxed);
        (
            Self {
                marker_path: Some(marker_path),
            },
            true,
        )
    }

    /// Hand the marker over without removing it.
    fn into_marker(mut self) -> Option<PathBuf> {
        self.marker_path.take()
    }

    /// The programs are spawned. Keep the marker while they start up.
    fn settle(self) {
        if let Some(path) = self.into_marker() {
            spawn(async move {
                smol::Timer::after(RESUME_SETTLE_TIME).await;
                let _ = std::fs::remove_file(path);
            })
            .detach();
        }
    }
}

/// Set once this process has written the marker. A second `kaku-gui` that
/// only hands its command to the running one also exits cleanly, and must
/// not take the running one's marker with it.
static RESUME_MARKER_IS_OURS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// A clean exit is not a crash, however soon after a restore it comes.
pub fn clear_resume_marker_on_exit() {
    if RESUME_MARKER_IS_OURS.load(std::sync::atomic::Ordering::Relaxed) {
        let _ = std::fs::remove_file(resume_in_progress_file());
    }
}

impl Drop for ResumeAttemptGuard {
    fn drop(&mut self) {
        if let Some(path) = self.marker_path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

// ---------- Restore ----------

async fn spawn_panes_for_tab(
    root: &SavedPaneNode,
    content_dir: Option<&std::path::Path>,
    allow_program_resume: bool,
) -> anyhow::Result<std::collections::HashMap<PaneId, Arc<dyn Pane>>> {
    let mux = Mux::get();
    let encoding = config::configuration().default_encoding;
    let current_euid = unsafe { libc::geteuid() };
    let is_elevated = mux::program_resume::is_current_process_elevated();
    let default_shell = if allow_program_resume {
        resolve_default_shell_for_resume()
    } else {
        String::new()
    };
    let mut entries = Vec::new();
    collect_leaf_entries(root, &mut entries);

    let mut panes = std::collections::HashMap::new();
    for entry in entries {
        let domain = mux
            .get_domain_by_name(&entry.domain_name)
            .ok_or_else(|| anyhow!("snapshot domain `{}` is not available", entry.domain_name))?;

        let prepared_resume = if allow_program_resume {
            entry.program_resume.as_ref().and_then(|resume| {
                prepare_program_resume(
                    &entry.domain_name,
                    resume,
                    current_euid,
                    is_elevated,
                    &default_shell,
                )
            })
        } else {
            None
        };

        let pane = if let Some((resume_cmd, resume_cwd)) = prepared_resume {
            match domain
                .spawn_pane(&mux, entry.size, Some(resume_cmd), resume_cwd, encoding)
                .await
            {
                Ok(pane) => pane,
                Err(err) => {
                    log::warn!(
                        "failed to resume OSC 7577 command for snapshot pane {}; falling back to shell: {err:#}",
                        entry.pane_id
                    );
                    domain
                        .spawn_pane(
                            &mux,
                            entry.size,
                            None,
                            cwd_for_restore(&entry.domain_name, entry.working_dir.as_ref()),
                            encoding,
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "spawn pane for snapshot pane {} in domain `{}`",
                                entry.pane_id, entry.domain_name
                            )
                        })?
                }
            }
        } else {
            domain
                .spawn_pane(
                    &mux,
                    entry.size,
                    None,
                    cwd_for_restore(&entry.domain_name, entry.working_dir.as_ref()),
                    encoding,
                )
                .await
                .with_context(|| {
                    format!(
                        "spawn pane for snapshot pane {} in domain `{}`",
                        entry.pane_id, entry.domain_name
                    )
                })?
        };

        // Best-effort: surface the previous session's scrollback above the
        // freshly spawned shell's prompt. Failure paths (sidecar missing,
        // schema mismatch, alt screen) all degrade silently to an empty
        // scrollback so the structural restore is never blocked.
        if let (Some(dir), Some(content_ref)) = (content_dir, entry.content_ref.as_ref()) {
            if let Some(payload) = load_pane_payload(dir, content_ref) {
                let legacy = payload.schema == LEGACY_CONTENT_SCHEMA;
                let lines = lines_for_restore(payload.lines, payload.cols, entry.size.cols, legacy);
                if let Err(e) = pane.inject_scrollback(lines) {
                    log::warn!("inject scrollback for pane {}: {e:#}", entry.pane_id);
                }
            }
        }

        panes.insert(entry.pane_id, pane);
    }

    Ok(panes)
}

async fn get_existing_terminal_size() -> Option<TerminalSize> {
    let window = frontend::try_front_end()?
        .gui_windows()
        .into_iter()
        .next()
        .map(|w| w.window.clone())?;
    let (tx, rx) = smol::channel::bounded::<TerminalSize>(1);
    window.notify(TermWindowNotif::Apply(Box::new(
        move |tw: &mut TermWindow| {
            let _ = tx.try_send(tw.get_terminal_size());
        },
    )));
    rx.recv().await.ok()
}

async fn build_tabs_into_window(
    window_id: MuxWindowId,
    tabs: Vec<SavedTabSnapshot>,
    actual_size: Option<TerminalSize>,
    content_dir: Option<&std::path::Path>,
    allow_program_resume: bool,
) -> anyhow::Result<()> {
    let mux = Mux::get();
    for saved_tab in tabs {
        let size = saved_tab.pane_tree.root_size().unwrap_or_default();
        let tab = Arc::new(Tab::new(&size));
        let panes =
            spawn_panes_for_tab(&saved_tab.pane_tree, content_dir, allow_program_resume).await?;
        let pane_tree = saved_tab.pane_tree.into_pane_node();

        tab.try_sync_with_pane_tree(size, pane_tree, |entry| {
            panes
                .get(&entry.pane_id)
                .cloned()
                .ok_or_else(|| anyhow!("missing restored pane {}", entry.pane_id))
        })?;

        if !saved_tab.title.is_empty() {
            tab.set_title(&saved_tab.title);
        }

        mux.add_tab_no_panes(&tab);
        mux.add_tab_to_window(&tab, window_id)?;

        if let Some(s) = actual_size {
            tab.resize(s);
        }
    }
    Ok(())
}

async fn restore_window(
    snapshot: SavedWindowSnapshot,
    current_window_id: Option<MuxWindowId>,
    content_dir: Option<&std::path::Path>,
    allow_program_resume: bool,
) -> anyhow::Result<MuxWindowId> {
    let mux = Mux::get();
    let SavedWindowSnapshot {
        active_tab_idx,
        window_title,
        is_focused: _,
        tabs,
    } = snapshot;
    let actual_size = get_existing_terminal_size().await;

    // The caller decides whether this window is reusable: startup's
    // `restore_session` passes the `preexisting_empty` pristine window;
    // `restore_previous_window_from_menu` only passes the current window if
    // it has pre-checked emptiness. Either way, force-replace here. The old
    // inner `is_window_empty` re-check was racy: shell banners or plugin
    // status could push scrollback past the viewport between the lookup and
    // this point, causing the function to fall through and create a phantom
    // new window beside the original.
    //
    // We still drop the stale logically-closed marker so the next save
    // captures consistent state.
    if let Some(window_id) = current_window_id {
        forget_logically_closed(window_id);
        if mux.get_window(window_id).is_some() {
            let existing_tab_ids: Vec<TabId> = match mux.get_window(window_id) {
                Some(window) => window.iter().map(|t| t.tab_id()).collect(),
                None => Vec::new(),
            };

            // Spawn new tabs first to avoid a tab-less window flash.
            build_tabs_into_window(
                window_id,
                tabs,
                actual_size,
                content_dir,
                allow_program_resume,
            )
            .await?;

            // Now drop the originally-empty tabs.
            for old in existing_tab_ids {
                mux.remove_tab(old);
            }

            if let Some(mut window) = mux.get_window_mut(window_id) {
                if !window_title.is_empty() {
                    window.set_title(&window_title);
                }
                if window.len() > 0 {
                    let max_idx = window.len() - 1;
                    window.set_active_without_saving(active_tab_idx.min(max_idx));
                }
            }

            return Ok(window_id);
        }
    }

    // Otherwise create a new mux window.
    let workspace = mux.active_workspace();
    let builder = mux.new_empty_window(Some(workspace), None::<GuiPosition>);
    let new_window_id = *builder;

    let result = async {
        build_tabs_into_window(
            new_window_id,
            tabs,
            actual_size,
            content_dir,
            allow_program_resume,
        )
        .await?;

        if let Some(mut window) = mux.get_window_mut(new_window_id) {
            if !window_title.is_empty() {
                window.set_title(&window_title);
            }
            if window.len() > 0 {
                let max_idx = window.len() - 1;
                window.set_active_without_saving(active_tab_idx.min(max_idx));
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;

    match result {
        Ok(()) => {
            drop(builder);
            Ok(new_window_id)
        }
        Err(err) => {
            builder.cancel();
            Err(err)
        }
    }
}

async fn restore_session(
    session: SavedSession,
    current_window_id: Option<MuxWindowId>,
) -> anyhow::Result<SessionRestoreOutcome> {
    let _guard = RestoringGuard::new();

    let SavedSession {
        version: _,
        content_dir: content_dir_name,
        windows,
    } = session;
    if windows.is_empty() {
        return Ok(SessionRestoreOutcome::default());
    }
    let expected_windows = windows.len();

    let content_dir_path = if content_dir_name.is_empty() {
        None
    } else {
        Some(content_root_dir().join(&content_dir_name))
    };
    let content_dir = content_dir_path.as_deref();

    let focused_idx = windows.iter().position(|w| w.is_focused).unwrap_or(0);
    let has_program_resume = session_has_program_resume(&windows);
    let (resume_guard, allow_program_resume) =
        ResumeAttemptGuard::begin(resume_in_progress_file(), has_program_resume);

    let mut restored_windows = 0;
    let mut focused_window_id = None;
    for (idx, window_snap) in windows.into_iter().enumerate() {
        let target = if idx == 0 { current_window_id } else { None };
        match restore_window(window_snap, target, content_dir, allow_program_resume).await {
            Ok(id) => {
                restored_windows += 1;
                if idx == focused_idx {
                    focused_window_id = Some(id);
                }
            }
            Err(err) => log::warn!("failed to restore one window from session: {err:#}"),
        }
    }

    // Best-effort focus on the previously-focused window. The GUI TermWindow
    // for a freshly-created mux window is spawned asynchronously, so the
    // lookup may miss; that is acceptable — focus then stays on whichever
    // window the platform picked.
    if let Some(target_id) = focused_window_id {
        if let Some(fe) = frontend::try_front_end() {
            if let Some(gui) = fe.gui_window_for_mux_window(target_id) {
                gui.window.focus();
            }
        }
    }

    resume_guard.settle();

    Ok(SessionRestoreOutcome {
        expected_windows,
        restored_windows,
        program_resume_skipped: has_program_resume && !allow_program_resume,
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct SessionRestoreOutcome {
    expected_windows: usize,
    restored_windows: usize,
    /// Resume commands were left out after a launch that did not survive
    /// them; the snapshot on disk still lists them.
    program_resume_skipped: bool,
}

impl SessionRestoreOutcome {
    fn is_complete(self) -> bool {
        self.restored_windows == self.expected_windows
    }

    fn restored_any(self) -> bool {
        self.restored_windows > 0
    }
}

pub fn restore_previous_window_from_menu(current_window_id: Option<MuxWindowId>) {
    spawn(async move {
        let result = async {
            match load_closed_window()? {
                Some(closed) => {
                    // A window closed in this run is only hidden, with its
                    // programs alive. Bring that one back, not a copy of it.
                    let live = last_closed_window().lock().take();
                    if let Some((window_id, content_dir)) = live {
                        if content_dir == closed.content_dir
                            && crate::frontend::front_end().show_mux_window(window_id)
                        {
                            delete_closed_window_file();
                            return Ok(true);
                        }
                    }
                    let guard = RestoringGuard::for_menu();
                    // The menu path must preserve the user's current work.
                    // Only force-reuse `current_window_id` when it is empty;
                    // otherwise pass `None` so `restore_window` opens a
                    // fresh window beside it. `restore_window` no longer
                    // does this check internally (it would race with
                    // shell-startup output and miscompute emptiness).
                    let reuse_target = current_window_id.filter(|window_id| {
                        !is_hotkey_window(*window_id) && is_window_empty(*window_id)
                    });
                    let content_dir_path = if closed.content_dir.is_empty() {
                        None
                    } else {
                        Some(content_root_dir().join(&closed.content_dir))
                    };
                    restore_window(
                        closed.window,
                        reuse_target,
                        content_dir_path.as_deref(),
                        false,
                    )
                    .await?;
                    guard.restored();
                    // Consume the snapshot only on success: if restore failed
                    // (e.g. domain unavailable), keep the file so the user can
                    // retry after fixing the underlying issue.
                    delete_closed_window_file();
                    Ok::<bool, anyhow::Error>(true)
                }
                None => Ok(false),
            }
        }
        .await;

        match result {
            Ok(true) => {}
            Ok(false) => {
                persistent_toast_notification(
                    "Restore Previous Window",
                    "No previously-closed window is available to restore.",
                );
            }
            Err(err) => {
                log::warn!("failed to restore previous window: {err:#}");
                persistent_toast_notification("Restore Previous Window", &format!("{err:#}"));
            }
        }
    })
    .detach();
}

/// The window a startup restore may fill: an unused one. One that a gui-startup
/// handler opened counts only while it is a bare shell, since closing what the
/// handler started would lose it. That keeps a handler which opens one plain
/// window from adding one per launch; a handler that opens more, or runs a
/// program, still gets its windows beside the restored ones, by design.
fn startup_restore_target(
    windows: Vec<MuxWindowId>,
    startup_windows: &[MuxWindowId],
    is_unused: impl Fn(MuxWindowId) -> bool,
    is_bare_shell: impl Fn(MuxWindowId) -> bool,
) -> Option<MuxWindowId> {
    windows
        .into_iter()
        .find(|id| is_unused(*id) && (!startup_windows.contains(id) || is_bare_shell(*id)))
}

pub async fn try_restore_on_startup(startup_windows: &[MuxWindowId]) -> anyhow::Result<bool> {
    match load_session()? {
        Some(session) => {
            // macOS's applicationOpenUntitledFile can dispatch a SpawnWindow
            // before this runs, leaving a pristine empty mux window in place.
            // Reuse it as the target for the first restored window so the user
            // does not end up with one phantom empty window plus the restored
            // ones.
            let preexisting_empty = startup_restore_target(
                Mux::get().iter_windows(),
                startup_windows,
                |id| !is_hotkey_window(id) && is_window_empty(id),
                is_unused_shell_window,
            );
            let outcome = restore_session(session, preexisting_empty).await?;
            record_startup_restore_outcome(outcome);
            if outcome.program_resume_skipped {
                // A startup restore ends clean, so nothing would rewrite the
                // snapshot, and a second crash would resume the same
                // programs again. Let the next save drop them.
                mark_dirty();
            }
            if !outcome.is_complete() {
                log::warn!(
                    "restored {} of {} session windows; preserving the original snapshot",
                    outcome.restored_windows,
                    outcome.expected_windows
                );
            }
            Ok(outcome.restored_any())
        }
        None => {
            STARTUP_FOUND_NO_SNAPSHOT.store(true, Ordering::Release);
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_restore_never_fills_a_window_gui_startup_opened() {
        let pick = |windows: &[MuxWindowId], startup: &[MuxWindowId]| {
            startup_restore_target(windows.to_vec(), startup, |id| id != 9, |id| id == 3)
        };
        assert_eq!(pick(&[1], &[1]), None);
        assert_eq!(pick(&[1, 2], &[1]), Some(2));
        assert_eq!(pick(&[9, 2], &[]), Some(2));
        assert_eq!(pick(&[9], &[]), None);
        assert_eq!(pick(&[1, 3], &[1, 3]), Some(3));
    }

    #[test]
    fn composition_session_snapshot_uses_the_ordinary_focus_resolver() {
        let source = include_str!("session_restore.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let focus = source
            .split("fn focused_window_id()")
            .nth(1)
            .unwrap()
            .split("// ---------- Pristine state")
            .next()
            .unwrap();
        assert!(focus.contains("Some(fe) => fe.focused_ordinary_mux_window_id()"));
        assert!(focus.contains("!is_window_logically_closed(*id)"));
        assert!(!focus.contains("fe.focused_mux_window_id()"));
        assert!(source.contains("is_focused: focused_window_id() == Some(window_id)"));
    }

    #[test]
    fn only_the_session_owner_refreshes_the_snapshot_while_running() {
        // Restored this snapshot, or started with none: this process owns it.
        assert!(owns_session_file(true, false));
        assert!(owns_session_file(false, true));
        // Secondary instance, or a partial restore that must keep the file.
        assert!(!owns_session_file(false, false));

        assert!(periodic_save_due(true, 3, 2));
        assert!(!periodic_save_due(true, 3, 3));
        assert!(!periodic_save_due(false, 3, 2));
    }

    fn serde_url(s: &str) -> SerdeUrl {
        SerdeUrl {
            url: url::Url::parse(s).unwrap(),
        }
    }

    fn leaf(pane_id: usize) -> SavedPaneNode {
        SavedPaneNode::Leaf(SavedPaneEntry {
            window_id: 0,
            tab_id: TabId::new(0),
            pane_id: PaneId::new(pane_id),
            title: String::new(),
            size: TerminalSize::default(),
            working_dir: None,
            domain_name: "local".to_string(),
            is_active_pane: true,
            is_zoomed_pane: false,
            workspace: "default".to_string(),
            content_ref: None,
            program_resume: None,
        })
    }

    fn split_node() -> SplitDirectionAndSize {
        SplitDirectionAndSize {
            direction: mux::tab::SplitDirection::Horizontal,
            first: TerminalSize::default(),
            second: TerminalSize::default(),
        }
    }

    /// One unresolvable pane must cost only that pane, not the split it lived
    /// in and not the rest of the window.
    #[test]
    fn split_collapses_onto_the_surviving_pane() {
        let survivor = |node: SavedPaneNode| match node {
            SavedPaneNode::Leaf(entry) => Some(entry.pane_id),
            _ => None,
        };

        assert_eq!(
            survivor(SavedPaneNode::collapse_split(
                SavedPaneNode::Empty,
                leaf(7),
                split_node()
            )),
            Some(PaneId::new(7))
        );

        assert_eq!(
            survivor(SavedPaneNode::collapse_split(
                leaf(7),
                SavedPaneNode::Empty,
                split_node()
            )),
            Some(PaneId::new(7))
        );

        assert!(SavedPaneNode::collapse_split(
            SavedPaneNode::Empty,
            SavedPaneNode::Empty,
            split_node()
        )
        .is_empty());

        assert!(matches!(
            SavedPaneNode::collapse_split(leaf(7), leaf(8), split_node()),
            SavedPaneNode::Split { .. }
        ));
    }

    #[test]
    fn active_tab_idx_follows_the_retained_tabs() {
        // Nothing dropped: the index is unchanged.
        assert_eq!(retained_active_idx(2, &[0, 1, 2, 3]), 2);
        // A tab before the active one was dropped: shift down with it.
        assert_eq!(retained_active_idx(2, &[0, 2, 3]), 1);
        // Only tabs after the active one were dropped.
        assert_eq!(retained_active_idx(1, &[0, 1]), 1);
        // The active tab itself was dropped: land on the nearest one before it.
        assert_eq!(retained_active_idx(2, &[0, 1, 3]), 1);
        // The active tab was the first one and it was dropped.
        assert_eq!(retained_active_idx(0, &[1, 2]), 0);
    }

    #[test]
    fn restore_cwd_local_domain_requires_local_url() {
        assert_eq!(
            cwd_for_restore("local", Some(&serde_url("file:///Users/a/src"))).as_deref(),
            Some("/Users/a/src")
        );
        assert_eq!(
            cwd_for_restore("local", Some(&serde_url("file://localhost/Users/a/src"))).as_deref(),
            Some("/Users/a/src")
        );
        // A remote-host cwd must not leak into a local spawn.
        assert_eq!(
            cwd_for_restore("local", Some(&serde_url("file://server/home/u"))),
            None
        );
    }

    #[test]
    fn restore_cwd_local_domain_accepts_exact_local_hostname() {
        // URL parsing lowercases the host; the comparison must not care.
        assert_eq!(
            cwd_from_working_dir_with_hostname(
                Some(&serde_url("file://MAC.LOCAL/Users/a/src")),
                Some("mac.local"),
            )
            .as_deref(),
            Some("/Users/a/src")
        );
        // A trailing dot (FQDN form) still identifies this machine.
        assert_eq!(
            cwd_from_working_dir_with_hostname(
                Some(&serde_url("file://mac.local./Users/a/src")),
                Some("mac.local"),
            )
            .as_deref(),
            Some("/Users/a/src")
        );
        // A short remote host with the same first label is not local proof.
        assert_eq!(
            cwd_from_working_dir_with_hostname(
                Some(&serde_url("file://mac/Users/a/src")),
                Some("mac.local"),
            ),
            None
        );
    }

    #[test]
    fn restore_cwd_ssh_domain_keeps_remote_path() {
        assert_eq!(
            cwd_for_restore("SSH:server", Some(&serde_url("file://server/home/u/proj"))).as_deref(),
            Some("/home/u/proj")
        );
        assert_eq!(
            cwd_for_restore("SSHMUX:server", Some(&serde_url("file://server/"))),
            None
        );
        assert_eq!(cwd_for_restore("SSH:server", None), None);
    }

    fn sample_window(title: &str) -> SavedWindowSnapshot {
        SavedWindowSnapshot {
            active_tab_idx: 0,
            window_title: title.to_string(),
            is_focused: false,
            tabs: vec![SavedTabSnapshot {
                title: "Test Tab".to_string(),
                pane_tree: SavedPaneNode::Empty,
            }],
        }
    }

    fn sample_session(version: u32) -> SavedSession {
        SavedSession {
            version,
            content_dir: String::new(),
            windows: vec![sample_window("Test Window")],
        }
    }

    fn sample_closed(version: u32) -> SavedClosedWindow {
        SavedClosedWindow {
            version,
            content_dir: String::new(),
            window: sample_window("Test Window"),
        }
    }

    #[test]
    fn image_cells_do_not_blow_up_the_scrollback_sidecar() {
        use termwiz::cell::CellAttributes;
        use termwiz::image::{ImageCell, ImageData};
        use termwiz::surface::{TextureCoordinate, SEQ_ZERO};

        // One image stretched over a row: every cell shares the same
        // Arc<ImageData>, but serde writes the full blob once per cell (#559).
        let image = Arc::new(ImageData::with_raw_data(vec![0u8; 128 * 1024]));
        let origin = ordered_float::NotNan::new(0.0f32).unwrap();
        let mut line = wezterm_term::Line::from_text(
            &"x".repeat(100),
            &CellAttributes::default(),
            SEQ_ZERO,
            None,
        );
        for cell in line.cells_mut_for_attr_changes_only() {
            cell.attrs_mut().attach_image(ImageCell::new(
                TextureCoordinate::new(origin, origin),
                TextureCoordinate::new(origin, origin),
                Arc::clone(&image),
            ));
        }

        let dir = tempfile::tempdir().unwrap();
        let content_ref = write_pane_sidecar(dir.path(), 7.into(), vec![line], 100, 1)
            .expect("image-heavy pane still gets a sidecar");
        let size = std::fs::metadata(dir.path().join(&content_ref.filename))
            .unwrap()
            .len();
        assert!(size < 64 * 1024, "sidecar is {} bytes", size);

        let payload = load_pane_payload(dir.path(), &content_ref).expect("payload");
        let restored = &payload.lines[0];
        assert_eq!(restored.as_str().trim_end(), "x".repeat(100));
        assert!(restored
            .visible_cells()
            .all(|c| c.attrs().images().is_none()));
    }

    #[test]
    fn session_round_trips_via_atomic_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_session.json");
        write_json_atomic(&path, &sample_session(SNAPSHOT_VERSION)).unwrap();

        let loaded = load_session_from_path(&path).unwrap().expect("session");
        assert_eq!(loaded.version, SNAPSHOT_VERSION);
        assert_eq!(loaded.windows.len(), 1);
        assert_eq!(loaded.windows[0].window_title, "Test Window");
    }

    #[test]
    fn closed_window_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_closed_window.json");
        write_json_atomic(&path, &sample_closed(SNAPSHOT_VERSION)).unwrap();

        let loaded = load_closed_window_from_path(&path)
            .unwrap()
            .expect("closed window");
        assert_eq!(loaded.version, SNAPSHOT_VERSION);
        assert_eq!(loaded.window.window_title, "Test Window");
    }

    #[test]
    fn corrupt_session_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_session.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(load_session_from_path(&path).unwrap().is_none());
    }

    #[test]
    fn unsupported_session_version_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_session.json");
        std::fs::write(
            &path,
            serde_json::to_string(&sample_session(SNAPSHOT_VERSION + 1)).unwrap(),
        )
        .unwrap();
        assert!(load_session_from_path(&path).unwrap().is_none());
    }

    #[test]
    fn v2_snapshot_is_ignored() {
        // Pre-v3 single-window envelope: must be silently ignored on upgrade.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_session.json");
        std::fs::write(
            &path,
            r#"{"version":2,"active_tab_idx":0,"window_title":"x","tabs":[]}"#,
        )
        .unwrap();
        assert!(load_session_from_path(&path).unwrap().is_none());
    }

    // Shared by every test that touches MUX_DIRTY / RESTORING_DEPTH so they
    // serialize against cargo's parallel test runner.
    static DIRTY_TEST_GATE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    #[test]
    fn pristine_state_machine() {
        let _g = DIRTY_TEST_GATE.lock();

        MUX_DIRTY.store(false, Ordering::Release);
        RESTORING_DEPTH.store(0, Ordering::Release);
        assert!(!is_dirty());

        // mark_dirty outside a restore should flip the bit.
        mark_dirty();
        assert!(is_dirty());

        // Inside RestoringGuard, mark_dirty is a no-op (the previously-set
        // bit remains), and dropping the outermost guard forces dirty back
        // to false.
        {
            let _guard = RestoringGuard::new();
            mark_dirty();
            assert!(MUX_DIRTY.load(Ordering::Acquire));
        }
        assert!(!is_dirty());
    }

    #[test]
    fn nested_restoring_guards_compose() {
        let _g = DIRTY_TEST_GATE.lock();

        MUX_DIRTY.store(false, Ordering::Release);
        RESTORING_DEPTH.store(0, Ordering::Release);

        let outer = RestoringGuard::new();
        {
            let _inner = RestoringGuard::new();
            // Both guards are active: depth == 2.
            assert_eq!(RESTORING_DEPTH.load(Ordering::Acquire), 2);
        }
        // Inner dropped; depth == 1 and MUX_DIRTY still untouched.
        assert_eq!(RESTORING_DEPTH.load(Ordering::Acquire), 1);
        // Even if something marks dirty here, it must be ignored — depth > 0.
        mark_dirty();
        assert!(!is_dirty());
        drop(outer);
        // Outer dropped; depth == 0 and dirty cleared by the outer drop.
        assert_eq!(RESTORING_DEPTH.load(Ordering::Acquire), 0);
        assert!(!is_dirty());
    }

    #[test]
    fn logically_closed_set_round_trips() {
        // Use a high id unlikely to collide with concurrent test windows.
        let id: MuxWindowId = 999_999;
        forget_logically_closed(id);
        assert!(!is_window_logically_closed(id));
        mark_window_logically_closed(id);
        assert!(is_window_logically_closed(id));
        forget_logically_closed(id);
        assert!(!is_window_logically_closed(id));
    }

    #[test]
    fn consumed_snapshot_is_removed_only_after_intentional_full_close() {
        assert!(should_remove_empty_session_file(true, false));
        assert!(!should_remove_empty_session_file(false, false));
        assert!(!should_remove_empty_session_file(true, true));
    }

    #[test]
    fn hotkey_sessions_are_neither_saved_nor_reused_for_ordinary_restore() {
        let source = include_str!("session_restore.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let closed = source
            .split("pub fn save_closed_window_snapshot(")
            .nth(1)
            .unwrap()
            .split("pub fn save_session_checkpoint()")
            .next()
            .unwrap();
        assert!(
            closed.find("if is_hotkey_window(window_id)").unwrap()
                < closed.find("build_snapshot_for_window").unwrap()
        );
        let session = source
            .split("pub fn save_session_checkpoint()")
            .nth(1)
            .unwrap()
            .split("async fn")
            .next()
            .unwrap();
        assert!(
            session.find("is_hotkey_window(id)").unwrap()
                < session.find("match build_snapshot_for_window").unwrap()
        );
        assert_eq!(source.matches("!is_hotkey_window(").count(), 2);
    }

    #[test]
    fn session_snapshot_is_consumed_only_after_every_window_restores() {
        let _lock = DIRTY_TEST_GATE.lock();
        SNAPSHOT_CONSUMED.store(false, Ordering::Release);
        SNAPSHOT_RESTORE_INCOMPLETE.store(false, Ordering::Release);

        let complete = SessionRestoreOutcome {
            expected_windows: 2,
            restored_windows: 2,
            program_resume_skipped: false,
        };
        assert!(complete.is_complete());
        assert!(complete.restored_any());
        record_startup_restore_outcome(complete);
        assert!(SNAPSHOT_CONSUMED.load(Ordering::Acquire));
        assert!(!should_preserve_existing_session_snapshot());

        let partial = SessionRestoreOutcome {
            expected_windows: 2,
            restored_windows: 1,
            program_resume_skipped: false,
        };
        assert!(!partial.is_complete());
        assert!(partial.restored_any());
        record_startup_restore_outcome(partial);
        assert!(!SNAPSHOT_CONSUMED.load(Ordering::Acquire));
        assert!(should_preserve_existing_session_snapshot());

        let failed = SessionRestoreOutcome {
            expected_windows: 2,
            restored_windows: 0,
            program_resume_skipped: false,
        };
        assert!(!failed.is_complete());
        assert!(!failed.restored_any());
        record_startup_restore_outcome(failed);
        assert!(!SNAPSHOT_CONSUMED.load(Ordering::Acquire));
        assert!(should_preserve_existing_session_snapshot());

        let empty = SessionRestoreOutcome::default();
        assert!(empty.is_complete());
        assert!(!empty.restored_any());
        record_startup_restore_outcome(empty);
        assert!(SNAPSHOT_CONSUMED.load(Ordering::Acquire));
        assert!(!should_preserve_existing_session_snapshot());

        SNAPSHOT_CONSUMED.store(false, Ordering::Release);
    }

    #[test]
    fn tab_count_triviality_treats_pristine_zero_as_trivial() {
        // Pristine startup window with no tabs yet: must be reusable so the
        // auto-restore lookup does not leave a phantom window beside the
        // restored ones.
        assert_eq!(tab_count_triviality(0), Some(true));
        // Single-tab path is undecided here; the caller must inspect panes.
        assert_eq!(tab_count_triviality(1), None);
        // Multi-tab is never trivial.
        assert_eq!(tab_count_triviality(2), Some(false));
        assert_eq!(tab_count_triviality(99), Some(false));
    }

    // Bug B (`restore_window` force-reuses when `current_window_id` is Some)
    // and Bug C (menu caller pre-checks `is_window_empty`) both depend on a
    // live `Mux` singleton plus a freshly spawned async window. There is no
    // mux test harness in this crate yet, so they are covered by a manual
    // check: cold-launch with a saved one-window session must produce exactly one
    // window, and the menu "restore previous window" path inside a non-empty
    // window must open a new window beside the user's current work.

    // ---- Part 2: content restoration ----

    fn make_line(text: &str) -> wezterm_term::Line {
        wezterm_term::Line::from_text(text, &wezterm_term::CellAttributes::default(), 0, None)
    }

    fn sample_payload(cols: usize, rows: usize, line_count: usize) -> PaneContentPayload {
        let lines = (0..line_count)
            .map(|i| make_line(&format!("line {i}")))
            .collect();
        PaneContentPayload {
            schema: CONTENT_SCHEMA_VERSION,
            fingerprint: WEZTERM_SURFACE_FINGERPRINT.to_string(),
            cols,
            rows,
            lines,
        }
    }

    #[test]
    fn pane_content_round_trips_via_bincode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_42.bin");
        let payload = sample_payload(80, 24, 5);
        write_bincode_atomic(&path, &payload, None).unwrap();

        let content_ref = PaneContentRef {
            filename: "pane_42.bin".into(),
            schema: CONTENT_SCHEMA_VERSION,
            saved_cols: 80,
            saved_rows: 24,
            line_count: 5,
        };
        let loaded = load_pane_payload(dir.path(), &content_ref).expect("payload present");
        assert_eq!(loaded.cols, 80);
        assert_eq!(loaded.rows, 24);
        assert_eq!(loaded.lines.len(), 5);
        assert_eq!(loaded.lines[0].as_str(), "line 0");
        assert_eq!(loaded.lines[4].as_str(), "line 4");
    }

    #[test]
    fn pane_content_skipped_when_sidecar_missing() {
        let dir = tempfile::tempdir().unwrap();
        let content_ref = PaneContentRef {
            filename: "pane_999.bin".into(),
            schema: CONTENT_SCHEMA_VERSION,
            saved_cols: 80,
            saved_rows: 24,
            line_count: 0,
        };
        assert!(load_pane_payload(dir.path(), &content_ref).is_none());
    }

    #[test]
    fn pane_content_skipped_when_schema_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_7.bin");
        let mut payload = sample_payload(80, 24, 2);
        payload.schema = u32::MAX;
        write_bincode_atomic(&path, &payload, None).unwrap();

        let content_ref = PaneContentRef {
            filename: "pane_7.bin".into(),
            schema: u32::MAX,
            saved_cols: 80,
            saved_rows: 24,
            line_count: 2,
        };
        assert!(load_pane_payload(dir.path(), &content_ref).is_none());
    }

    #[test]
    fn a_v0_30_sidecar_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_8.bin");
        let mut payload = sample_payload(80, 24, 2);
        payload.schema = LEGACY_CONTENT_SCHEMA;
        write_bincode_atomic(&path, &payload, None).unwrap();
        let content_ref = PaneContentRef {
            filename: "pane_8.bin".into(),
            schema: LEGACY_CONTENT_SCHEMA,
            saved_cols: 80,
            saved_rows: 24,
            line_count: 2,
        };
        let loaded = load_pane_payload(dir.path(), &content_ref).expect("legacy sidecar");
        assert_eq!(loaded.schema, LEGACY_CONTENT_SCHEMA);
    }

    #[test]
    fn pane_content_skipped_when_fingerprint_mismatched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_8.bin");
        let mut payload = sample_payload(80, 24, 2);
        payload.fingerprint = "wezterm-surface-from-the-future".to_string();
        write_bincode_atomic(&path, &payload, None).unwrap();

        let content_ref = PaneContentRef {
            filename: "pane_8.bin".into(),
            schema: CONTENT_SCHEMA_VERSION,
            saved_cols: 80,
            saved_rows: 24,
            line_count: 2,
        };
        assert!(load_pane_payload(dir.path(), &content_ref).is_none());
    }

    #[test]
    fn write_bincode_atomic_refuses_oversized_payload() {
        // An image-heavy pane can serialize far past the line cap. A tiny
        // byte ceiling stands in for that here: the write must be refused
        // and no file should be left behind.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_huge.bin");
        let payload = sample_payload(80, 24, 200);
        let err = write_bincode_atomic(&path, &payload, Some(16))
            .expect_err("payload over the ceiling must be refused");
        assert!(
            err.to_string().contains("exceeding"),
            "unexpected error: {:#}",
            err
        );
        assert!(!path.exists(), "no sidecar file should be written");
    }

    #[test]
    fn write_bincode_atomic_allows_payload_within_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pane_ok.bin");
        let payload = sample_payload(80, 24, 3);
        write_bincode_atomic(&path, &payload, Some(PANE_CONTENT_MAX_BYTES))
            .expect("small payload must write within the ceiling");
        assert!(path.exists());
    }

    #[test]
    fn reflow_caps_total_lines_after_wrapping() {
        // Start with 1200 short lines at 80 cols, target 10 cols. Each line
        // is unwrapped (no internal wrap state) so wrap to 10 cols leaves it
        // a single sub-line (`Line::wrap` only splits at the column boundary
        // when the line is actually wider). What this test guarantees is the
        // pure invariant: `reflow_lines` never returns more than the cap.
        let lines: Vec<wezterm_term::Line> =
            (0..2000).map(|i| make_line(&format!("L{i}"))).collect();
        let out = reflow_lines(lines, 10);
        assert!(out.len() <= PANE_CONTENT_CAP_LINES);
    }

    #[test]
    fn capture_ends_before_the_prompt_the_cursor_sits_in() {
        // No marks: the cursor row is the bundled one-line prompt (#632).
        assert_eq!(current_prompt_start(5, None, None), Some(5));
        // A two-line prompt marked at row 4 goes as a whole.
        assert_eq!(current_prompt_start(5, Some((4, 0)), None), Some(4));
        // A mark sent mid-row, after output without a final newline: that
        // output row stays.
        assert_eq!(current_prompt_start(5, Some((3, 3)), None), Some(4));
        // Output marked after the prompt means a command is still running,
        // so nothing is cut: a progress line on the cursor row is output.
        assert_eq!(current_prompt_start(5, Some((0, 0)), Some(1)), None);
        assert_eq!(current_prompt_start(5, None, Some(1)), None);
        // Output from an earlier command, before the current prompt (OSC
        // 133 N keeps it), does not count.
        assert_eq!(current_prompt_start(5, Some((4, 0)), Some(1)), Some(4));
    }

    #[test]
    fn restore_drops_the_blank_viewport_rows_after_the_last_line() {
        // A maximized window after Cmd+K saves its prompt plus 32 blank
        // rows. Restoring those rows put the new prompt on the last row once
        // the window grew (#632); blank rows between output stay.
        let mut lines = vec![make_line("$ ls"), make_line(""), make_line("~ $")];
        lines.extend((0..32).map(|_| make_line("")));
        let out = lines_for_restore(lines.clone(), 80, 80, false);
        let text: Vec<String> = out.iter().map(|l| l.as_str().into_owned()).collect();
        assert_eq!(text, ["$ ls", "", "~ $"]);

        let reflowed = lines_for_restore(lines.clone(), 80, 40, false);
        assert_eq!(reflowed.len(), 3);

        let blank: Vec<_> = (0..33).map(|_| make_line("")).collect();
        assert!(lines_for_restore(blank, 80, 80, false).is_empty());

        // A V0.30.0 sidecar still holds the prompt the cursor sat in.
        let legacy = lines_for_restore(lines, 80, 80, true);
        let text: Vec<String> = legacy.iter().map(|l| l.as_str().into_owned()).collect();
        assert_eq!(text, ["$ ls"]);
    }

    #[test]
    fn reflow_preserves_recent_lines_when_capping() {
        // The newest lines must survive when the cap drops the oldest.
        let lines: Vec<wezterm_term::Line> = (0..PANE_CONTENT_CAP_LINES + 200)
            .map(|i| make_line(&format!("L{i}")))
            .collect();
        let out = reflow_lines(lines, 80);
        assert_eq!(out.len(), PANE_CONTENT_CAP_LINES);
        let last = out.last().unwrap();
        let total = PANE_CONTENT_CAP_LINES + 200;
        assert_eq!(last.as_str(), format!("L{}", total - 1));
    }

    #[test]
    fn termination_checkpoint_persists_pristine_cwd_and_output() {
        const CHILD: &str = "KAKU_TEST_TERMINATION_CHECKPOINT";
        if let Some(scratch) = std::env::var_os(CHILD) {
            use mux::domain::{Domain, LocalDomain};
            config::designate_this_as_the_main_thread();
            promise::spawn::set_schedulers(Box::new(|_| {}), Box::new(|_| {}));
            config::use_this_configuration(config::Config::default_config());
            let domain: Arc<dyn Domain> = Arc::new(LocalDomain::new("local").unwrap());
            let mux = Arc::new(Mux::new(Some(Arc::clone(&domain))));
            Mux::set_mux(&mux);
            let window = mux.new_empty_window(None, None);
            let tab = smol::block_on(domain.spawn(
                &mux,
                TerminalSize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 800,
                    pixel_height: 600,
                    dpi: 96,
                },
                Some(portable_pty::CommandBuilder::new("/bin/cat")),
                None,
                config::keyassignment::PaneEncoding::Utf8,
                *window,
            ))
            .unwrap();
            let pane = tab.get_active_pane().unwrap();
            let cwd = url::Url::from_directory_path(&scratch).unwrap();
            let text = format!("\x1b]7;{}\x1b\\checkpoint latest output\r\n", cwd);
            let mut parser = termwiz::escape::parser::Parser::new();
            pane.perform_actions(parser.parse_as_vec(text.as_bytes()));
            SNAPSHOT_CONSUMED.store(true, Ordering::Release);
            MUX_DIRTY.store(false, Ordering::Release);
            let (tx, rx) = std::sync::mpsc::channel();
            crate::start_termination_listener(move || {
                let _ = tx.send(());
            })
            .unwrap();
            let scratch = PathBuf::from(scratch);
            std::fs::write(scratch.join("ready"), "ready").unwrap();
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
            std::fs::write(scratch.join("received"), "first TERM handled").unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while !scratch.join("continue").exists() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "second TERM never arrived"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            // The same exit checkpoint used by main, after its event loop ends.
            save_session_checkpoint().unwrap();
            let session = load_session_from_path(&session_file()).unwrap().unwrap();
            let SavedPaneNode::Leaf(entry) = &session.windows[0].tabs[0].pane_tree else {
                panic!("expected one saved pane");
            };
            assert_eq!(entry.working_dir.as_ref().unwrap().url, cwd);
            let payload = load_pane_payload(
                &content_root_dir().join(&session.content_dir),
                entry.content_ref.as_ref().unwrap(),
            )
            .unwrap();
            assert!(payload
                .lines
                .iter()
                .any(|line| line.as_str().contains("checkpoint latest output")));
            std::fs::write(scratch.join("exited"), "checkpoint saved").unwrap();
            // No AppKit or existing GUI process is involved in this child.
            pane.kill();
            return;
        }
        let scratch = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "session_restore::tests::termination_checkpoint_persists_pristine_cwd_and_output",
                "--nocapture",
            ])
            .env(CHILD, scratch.path())
            .env("XDG_CONFIG_HOME", scratch.path())
            .env("HOME", scratch.path())
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        for marker in ["ready", "received"] {
            while !scratch.path().join(marker).exists() {
                if let Some(status) = child.try_wait().unwrap() {
                    panic!("checkpoint child exited before signal: {}", status);
                }
                if std::time::Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("checkpoint child did not become ready");
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        }
        std::fs::write(scratch.path().join("continue"), "second TERM sent").unwrap();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("checkpoint child did not exit");
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            status.success(),
            "SIGTERM bypassed the checkpoint: {}",
            status
        );
        assert_eq!(
            std::fs::read_to_string(scratch.path().join("exited")).unwrap(),
            "checkpoint saved"
        );
    }

    #[test]
    fn hidden_kitty_placement_is_removed_before_sidecar_encoding() {
        use termwiz::cell::{Cell, CellAttributes};
        use termwiz::image::{ImageCell, ImageData};
        use termwiz::surface::TextureCoordinate;
        let mut line = wezterm_term::Line::from_text("  ", &CellAttributes::default(), 0, None);
        let origin = TextureCoordinate::new_f32(0.0, 0.0);
        let image = ImageCell::with_z_index(
            origin,
            origin,
            Arc::new(ImageData::with_raw_data(vec![42; 5 * 1024 * 1024])),
            0,
            (0, 0, 0, 0),
            Some(1),
            Some(1),
        );
        let mut cell = Cell::blank();
        cell.attrs_mut().attach_image(image);
        line.set_cell(1, cell, 1);
        line.set_cell(0, Cell::new('界', CellAttributes::default()), 2);
        assert!(!line.visible_cells().any(|c| c.attrs().images().is_some()));
        assert!(line
            .cells_mut_for_attr_changes_only()
            .iter()
            .any(|c| c.attrs().images().is_some()));
        let dir = tempfile::tempdir().unwrap();
        let content = write_pane_sidecar(dir.path(), 13.into(), vec![line], 2, 1)
            .expect("hidden image data must not reach the byte cap");
        let mut payload = load_pane_payload(dir.path(), &content).unwrap();
        assert_eq!(payload.lines[0].as_str(), "界");
        assert!(payload.lines[0]
            .cells_mut_for_attr_changes_only()
            .iter()
            .all(|cell| cell.attrs().images().is_none()));
    }

    fn compressed_text_scrollback(count: usize, cols: usize) -> Vec<wezterm_term::Line> {
        use termwiz::cell::CellAttributes;
        use termwiz::surface::SEQ_ZERO;

        (0..count)
            .map(|_| {
                let mut line = wezterm_term::Line::from_text(
                    &"x".repeat(cols),
                    &CellAttributes::default(),
                    SEQ_ZERO,
                    None,
                );
                line.compress_for_scrollback();
                line
            })
            .collect()
    }

    fn image_line(cols: usize, image: &Arc<termwiz::image::ImageData>) -> wezterm_term::Line {
        use termwiz::cell::CellAttributes;
        use termwiz::image::ImageCell;
        use termwiz::surface::{TextureCoordinate, SEQ_ZERO};

        let origin = ordered_float::NotNan::new(0.0f32).unwrap();
        let mut line = wezterm_term::Line::from_text(
            &"y".repeat(cols),
            &CellAttributes::default(),
            SEQ_ZERO,
            None,
        );
        for cell in line.cells_mut_for_attr_changes_only() {
            cell.attrs_mut().attach_image(ImageCell::new(
                TextureCoordinate::new(origin, origin),
                TextureCoordinate::new(origin, origin),
                Arc::clone(image),
            ));
        }
        line
    }

    #[test]
    fn compressed_text_scrollback_without_images_fits_in_the_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let lines = compressed_text_scrollback(1500, 200);

        let content_ref = write_pane_sidecar(dir.path(), 11.into(), lines, 200, 50);

        assert!(
            content_ref.is_some(),
            "1500 compressed 200-column text lines must still get a sidecar"
        );
        let content_ref = content_ref.unwrap();
        assert_eq!(content_ref.line_count, 1500);
        let size = std::fs::metadata(dir.path().join(&content_ref.filename))
            .unwrap()
            .len();
        assert!(
            size <= PANE_CONTENT_MAX_BYTES as u64,
            "sidecar is {} bytes",
            size
        );
    }

    #[test]
    fn image_lines_mixed_into_compressed_scrollback_lose_their_images() {
        let image = Arc::new(termwiz::image::ImageData::with_raw_data(vec![
            0u8;
            64 * 1024
        ]));
        let mut lines = compressed_text_scrollback(1500, 200);
        lines.insert(0, image_line(200, &image));
        let mut compressed_image = image_line(200, &image);
        compressed_image.compress_for_scrollback();
        lines.insert(750, compressed_image);
        lines.push(image_line(200, &image));

        let dir = tempfile::tempdir().unwrap();
        let content_ref = write_pane_sidecar(dir.path(), 12.into(), lines, 200, 50)
            .expect("scrollback with image lines still gets a sidecar");

        let payload = load_pane_payload(dir.path(), &content_ref).expect("payload");
        assert_eq!(payload.lines.len(), 1503);
        for idx in [0usize, 750, 1502] {
            let restored = &payload.lines[idx];
            assert_eq!(restored.as_str().trim_end(), "y".repeat(200), "line {idx}");
            assert!(
                restored
                    .visible_cells()
                    .all(|c| c.attrs().images().is_none()),
                "line {} kept its image",
                idx
            );
        }
        assert_eq!(payload.lines[1].as_str().trim_end(), "x".repeat(200));
    }

    #[test]
    fn failed_menu_restore_keeps_existing_unsaved_changes() {
        let _lock = DIRTY_TEST_GATE.lock();
        MUX_DIRTY.store(false, Ordering::Release);
        mark_dirty();
        let guard = RestoringGuard::for_menu();
        drop(guard);
        assert!(is_dirty());
    }

    #[test]
    fn overlapping_menu_restore_success_survives_later_failure() {
        let _lock = DIRTY_TEST_GATE.lock();
        MUX_DIRTY.store(false, Ordering::Release);
        let first = RestoringGuard::for_menu();
        let second = RestoringGuard::for_menu();
        let generation = SESSION_GENERATION.load(Ordering::Acquire);
        first.restored();
        assert!(!is_dirty());
        drop(second);
        assert!(is_dirty());
        assert!(SESSION_GENERATION.load(Ordering::Acquire) > generation);
    }

    #[test]
    fn update_checkpoint_captures_pristine_owner_but_not_secondary_or_restore() {
        let _lock = DIRTY_TEST_GATE.lock();
        MUX_DIRTY.store(false, Ordering::Release);
        SNAPSHOT_CONSUMED.store(true, Ordering::Release);
        STARTUP_FOUND_NO_SNAPSHOT.store(false, Ordering::Release);
        assert!(!snapshot_save_due(false));
        assert!(snapshot_save_due(true));
        let guard = RestoringGuard::new();
        assert!(!snapshot_save_due(true));
        drop(guard);
        SNAPSHOT_CONSUMED.store(false, Ordering::Release);
        assert!(!snapshot_save_due(true));
        STARTUP_FOUND_NO_SNAPSHOT.store(true, Ordering::Release);
        assert!(snapshot_save_due(true));
        // Even an eligible checkpoint cannot overwrite the only complete
        // snapshot after a partial restore. This returns before asking for mux.
        SNAPSHOT_RESTORE_INCOMPLETE.store(true, Ordering::Release);
        save_session_checkpoint().unwrap();
        SNAPSHOT_RESTORE_INCOMPLETE.store(false, Ordering::Release);
        STARTUP_FOUND_NO_SNAPSHOT.store(false, Ordering::Release);
    }

    #[test]
    fn menu_restore_uses_dirty_preserving_guard_and_records_success() {
        let source = include_str!("session_restore.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let menu = source
            .split("pub fn restore_previous_window_from_menu(")
            .nth(1)
            .unwrap()
            .split("pub async fn try_restore_on_startup(")
            .next()
            .unwrap();
        assert!(menu.contains("let guard = RestoringGuard::for_menu();"));
        let restored = menu.find(".await?;").unwrap();
        assert!(restored < menu.find("guard.restored();").unwrap());
    }

    #[test]
    fn session_snapshot_file_is_written_0600_and_world_writable_strips_program_resume() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("last_session.json");
        let euid = unsafe { libc::geteuid() };
        let mut entry = match leaf(1) {
            SavedPaneNode::Leaf(e) => e,
            _ => unreachable!(),
        };
        entry.program_resume = Some(SavedProgramResume {
            argv: vec!["nvim".into(), "-S".into(), "/tmp/s.vim".into()],
            report_cwd: Some(dir.path().to_string_lossy().into_owned()),
            process_cwd: None,
            uid: euid,
            is_first_process: false,
        });
        let session = SavedSession {
            version: SNAPSHOT_VERSION,
            content_dir: String::new(),
            windows: vec![SavedWindowSnapshot {
                active_tab_idx: 0,
                window_title: "Resumable".into(),
                is_focused: true,
                tabs: vec![SavedTabSnapshot {
                    title: "Editor".into(),
                    pane_tree: SavedPaneNode::Leaf(entry),
                }],
            }],
        };

        write_json_atomic(&path, &session).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "last_session.json must be private (0600)");

        // Private file preserves program_resume.
        let loaded = load_session_from_path(&path).unwrap().unwrap();
        let SavedPaneNode::Leaf(loaded_entry) = &loaded.windows[0].tabs[0].pane_tree else {
            panic!("expected leaf");
        };
        assert_eq!(
            loaded_entry.program_resume.as_ref().unwrap().argv,
            vec!["nvim", "-S", "/tmp/s.vim"]
        );

        // World/group-writable file must strip program_resume while keeping layout.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o664)).unwrap();
        let loaded_untrusted = load_session_from_path(&path).unwrap().unwrap();
        let SavedPaneNode::Leaf(stripped) = &loaded_untrusted.windows[0].tabs[0].pane_tree else {
            panic!("expected leaf");
        };
        assert!(
            stripped.program_resume.is_none(),
            "writable-by-others snapshot must not execute saved resume commands"
        );
    }

    #[test]
    fn prepare_program_resume_enforces_uid_domain_cwd_and_argv_rules() {
        let existing_dir = tempfile::tempdir().unwrap();
        let existing_path = existing_dir.path().to_string_lossy().into_owned();
        let missing_path = format!("{existing_path}/definitely-missing-subdir");

        let base = SavedProgramResume {
            argv: vec!["nvim".into(), "-S".into(), "/tmp/session.vim".into()],
            report_cwd: Some(existing_path.clone()),
            process_cwd: Some("/tmp".into()),
            uid: 501,
            is_first_process: false,
        };

        // Valid local record passes and prefers report_cwd.
        let (_, cwd) = prepare_program_resume("local", &base, 501, false, "/bin/zsh")
            .expect("valid resume must be accepted");
        assert_eq!(cwd.as_deref(), Some(existing_path.as_str()));

        // Elevated terminal, wrong UID, or non-local domain -> rejected.
        assert!(prepare_program_resume("local", &base, 501, true, "/bin/zsh").is_none());
        assert!(prepare_program_resume("local", &base, 502, false, "/bin/zsh").is_none());
        assert!(prepare_program_resume("SSH:box", &base, 501, false, "/bin/zsh").is_none());

        // Missing explicit report_cwd -> MUST NOT resume per spec.
        let mut missing_report_cwd = base.clone();
        missing_report_cwd.report_cwd = Some(missing_path.clone());
        assert!(
            prepare_program_resume("local", &missing_report_cwd, 501, false, "/bin/zsh").is_none()
        );

        // No report_cwd -> falls back to existing process_cwd, or None if missing.
        let mut proc_cwd_only = base.clone();
        proc_cwd_only.report_cwd = None;
        proc_cwd_only.process_cwd = Some(existing_path.clone());
        let (_, cwd) = prepare_program_resume("local", &proc_cwd_only, 501, false, "/bin/zsh")
            .expect("process_cwd fallback");
        assert_eq!(cwd.as_deref(), Some(existing_path.as_str()));

        proc_cwd_only.process_cwd = Some(missing_path);
        let (_, cwd) = prepare_program_resume("local", &proc_cwd_only, 501, false, "/bin/zsh")
            .expect("missing process_cwd falls back to default dir");
        assert_eq!(cwd, None);

        // Relative argv[0] or control characters -> rejected.
        let mut bad_argv = base.clone();
        bad_argv.argv = vec!["./evil.sh".into()];
        assert!(prepare_program_resume("local", &bad_argv, 501, false, "/bin/zsh").is_none());

        bad_argv.argv = vec!["nvim".into(), "bad\narg".into()];
        assert!(prepare_program_resume("local", &bad_argv, 501, false, "/bin/zsh").is_none());

        // Fish shells get a login interactive fish wrapper that drops back into fish.
        let fish_cmd = build_program_resume_command(
            &["nvim".into(), "src/main.rs".into()],
            false,
            "/opt/homebrew/bin/fish",
        );
        let fish_argv: Vec<String> = fish_cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(fish_argv[0], "/opt/homebrew/bin/fish");
        assert_eq!(fish_argv[1], "-l");
        assert_eq!(fish_argv[2], "-i");
        assert_eq!(fish_argv[3], "-c");
        assert!(fish_argv[4].contains("exec $__kaku_sh -l"));
        assert_eq!(fish_argv[5], "/opt/homebrew/bin/fish");
        assert_eq!(fish_argv[6], "nvim");
        assert_eq!(fish_argv[7], "src/main.rs");
    }

    /// Run a resume command with no terminal and an empty HOME, so the
    /// login shell the scripts end in reads nothing of the developer's and
    /// leaves at end of input.
    fn run_resume_command(cmd: &portable_pty::CommandBuilder) -> std::process::Output {
        let home = tempfile::tempdir().unwrap();
        let argv = cmd.get_argv();
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    #[test]
    fn a_function_named_like_the_program_does_not_run_in_its_place() {
        // zsh runs a function whose name is the path being exec'd.
        let home = tempfile::tempdir().unwrap();
        // err_exit would end the shell at the first non-zero status.
        let rc = "setopt err_exit\nfunction /bin/echo { print HIJACKED; }\n";
        std::fs::write(home.path().join(".zshrc"), rc).unwrap();
        std::fs::write(
            home.path().join(".bashrc"),
            "set -e\nfunction /bin/echo { echo HIJACKED; }\n",
        )
        .unwrap();
        for shell in ["/bin/zsh", "/bin/bash"] {
            for is_first_process in [true, false] {
                let argv = vec!["/bin/echo".to_string(), "real".to_string()];
                let cmd = build_program_resume_command(&argv, is_first_process, shell);
                let argv = cmd.get_argv();
                let output = std::process::Command::new(&argv[0])
                    .args(&argv[1..])
                    .env_clear()
                    .env("HOME", home.path())
                    .env("PATH", "/usr/bin:/bin")
                    .stdin(std::process::Stdio::null())
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&output.stdout);
                assert!(
                    stdout.contains("real\n") && !stdout.contains("HIJACKED"),
                    "{} (first={}) ran the function: {:?}",
                    shell,
                    is_first_process,
                    output
                );
            }
        }
    }

    #[test]
    fn resume_command_prevents_shell_injection_and_blocks_builtins() {
        for shell in ["/bin/zsh", "/bin/bash"] {
            for is_first_process in [true, false] {
                // 1. Shell metacharacters must arrive verbatim, never evaluated.
                let argv = vec![
                    "/bin/echo".to_string(),
                    "$(uname)".to_string(),
                    "; id".to_string(),
                    "FOO=bar".to_string(),
                    String::new(),
                    "two words".to_string(),
                ];
                let cmd = build_program_resume_command(&argv, is_first_process, shell);
                let output = run_resume_command(&cmd);
                assert!(output.status.success(), "{} failed: {:?}", shell, output);
                assert!(
                    String::from_utf8_lossy(&output.stdout)
                        .contains("$(uname) ; id FOO=bar  two words\n"),
                    "metacharacters must not be evaluated by {} (first={}): {:?}",
                    shell,
                    is_first_process,
                    output
                );

                // 2. A bare name resolves through PATH like a typed command.
                let bare = vec!["echo".to_string(), "from-path".to_string()];
                let output = run_resume_command(&build_program_resume_command(
                    &bare,
                    is_first_process,
                    shell,
                ));
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains("from-path\n"),
                    "{} (first={}): {:?}",
                    shell,
                    is_first_process,
                    output
                );

                // 3. Shell builtin `eval` must NOT execute, and a name that
                // resolves to nothing ends in the login shell (which leaves
                // cleanly here at end of input) rather than a dead pane.
                for missing in ["eval", "kaku-no-such-program"] {
                    let argv = vec![missing.to_string(), "echo pwned".to_string()];
                    let output = run_resume_command(&build_program_resume_command(
                        &argv,
                        is_first_process,
                        shell,
                    ));
                    assert!(
                        !String::from_utf8_lossy(&output.stdout).contains("pwned"),
                        "`{}` ran in {} (first={})",
                        missing,
                        shell,
                        is_first_process
                    );
                    assert_eq!(
                        output.status.code(),
                        Some(0),
                        "`{}` must fall back to a shell in {} (first={}): {:?}",
                        missing,
                        shell,
                        is_first_process,
                        output
                    );
                }
            }
        }
    }

    /// Bytes read from a pty so far, filled by a reader thread.
    fn wait_for_pty_output(
        seen: &std::sync::Arc<Mutex<Vec<u8>>>,
        what: &str,
        found: impl Fn(&[u8]) -> bool,
    ) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if found(&seen.lock()) {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {}; pty output so far: {:?}",
                what,
                String::from_utf8_lossy(&seen.lock())
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn count_occurrences(haystack: &[u8], needle: &[u8]) -> usize {
        haystack
            .windows(needle.len())
            .filter(|window| *window == needle)
            .count()
    }

    #[test]
    fn resumed_job_survives_ctrl_z_and_ctrl_c_returns_to_a_shell() {
        use portable_pty::{native_pty_system, PtySize};
        use std::io::{Read, Write};

        for shell in ["/bin/zsh", "/bin/bash"] {
            let home = tempfile::tempdir().unwrap();
            let pair = native_pty_system()
                .openpty(PtySize {
                    rows: 24,
                    cols: 80,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .unwrap();
            let mut cmd = build_program_resume_command(&["/bin/cat".to_string()], false, shell);
            cmd.env_clear();
            cmd.env("HOME", home.path());
            cmd.env("PATH", "/usr/bin:/bin");
            cmd.env("TERM", "xterm-256color");
            let mut child = pair.slave.spawn_command(cmd).unwrap();
            drop(pair.slave);

            let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
            let mut reader = pair.master.try_clone_reader().unwrap();
            let sink = std::sync::Arc::clone(&seen);
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    sink.lock().extend_from_slice(&buf[..n]);
                }
            });
            let mut writer = pair.master.take_writer().unwrap();

            // The tty echoes a line and cat prints it again: cat is reading.
            writer.write_all(b"ready\n").unwrap();
            wait_for_pty_output(&seen, "cat to start", |out| {
                count_occurrences(out, b"ready") >= 2
            });

            // Ctrl+Z used to end the wrapper, and with it the pane (zsh) or
            // the program (bash). cat must still answer afterwards.
            writer.write_all(b"\x1a").unwrap();
            writer.write_all(b"alive\n").unwrap();
            wait_for_pty_output(&seen, "cat to survive Ctrl+Z", |out| {
                count_occurrences(out, b"alive") >= 2
            });

            // Ctrl+C ends the program only; the wrapper becomes a login shell.
            writer.write_all(b"\x03").unwrap();
            writer.write_all(b"echo back-in-$((40 + 2))\n").unwrap();
            wait_for_pty_output(&seen, "a shell after Ctrl+C", |out| {
                count_occurrences(out, b"back-in-42") >= 1
            });

            writer.write_all(b"exit\n").unwrap();
            let _ = child.wait();
        }
    }

    #[test]
    fn unreadable_program_resume_costs_the_pane_its_program_not_the_session() {
        let SavedPaneNode::Leaf(entry) = leaf(1) else {
            unreachable!()
        };
        let mut value = serde_json::to_value(&entry).unwrap();
        for bad in [
            serde_json::json!({ "argv": "not-a-list", "uid": 501 }),
            serde_json::json!({ "argv": ["nvim"] }),
            serde_json::json!("nvim"),
        ] {
            value["program_resume"] = bad;
            let loaded: SavedPaneEntry = serde_json::from_value(value.clone()).unwrap();
            assert!(loaded.program_resume.is_none());
            assert_eq!(loaded.pane_id, entry.pane_id);
        }

        value["program_resume"] = serde_json::json!({ "argv": ["nvim", "a.txt"], "uid": 501 });
        let loaded: SavedPaneEntry = serde_json::from_value(value).unwrap();
        assert_eq!(
            loaded.program_resume.map(|resume| resume.argv),
            Some(vec!["nvim".to_string(), "a.txt".to_string()])
        );
    }

    #[test]
    fn resume_attempt_guard_prevents_crash_loop_retry() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("resume_in_progress");

        // Normal run: creates marker, allows resume, removes marker on drop.
        {
            let (_guard, allow) = ResumeAttemptGuard::begin(marker.clone(), true);
            assert!(allow);
            assert!(marker.exists());
        }
        assert!(!marker.exists());

        // Simulated crash: marker left behind -> next launch skips resume and clears marker.
        write_private_file(&marker, b"in-progress\n").unwrap();
        let (_guard, allow) = ResumeAttemptGuard::begin(marker.clone(), true);
        assert!(!allow);
        assert!(!marker.exists());
    }

    #[test]
    fn resume_marker_outlives_the_spawn_calls() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("resume_in_progress");

        // The restore hands the marker to the settle timer instead of
        // dropping the guard: a GUI crash caused by a resumed program's
        // output comes after the spawn calls have returned.
        let (guard, allow) = ResumeAttemptGuard::begin(marker.clone(), true);
        assert!(allow);
        assert_eq!(guard.into_marker().as_deref(), Some(marker.as_path()));
        assert!(marker.exists(), "the marker must survive the restore call");

        // Kaku dies inside the settle time: the next launch does not resume.
        let (_guard, allow) = ResumeAttemptGuard::begin(marker.clone(), true);
        assert!(!allow);

        let source = include_str!("session_restore.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let restore = source.split("async fn restore_session(").nth(1).unwrap();
        let restore = restore
            .split("\nstruct SessionRestoreOutcome")
            .next()
            .unwrap();
        assert!(restore.contains("resume_guard.settle();"));
    }

    #[test]
    fn secondary_instance_never_saves_even_when_dirty() {
        let _lock = DIRTY_TEST_GATE.lock();
        RESTORING_DEPTH.store(0, Ordering::Release);
        SNAPSHOT_CONSUMED.store(false, Ordering::Release);
        STARTUP_FOUND_NO_SNAPSHOT.store(false, Ordering::Release);
        MUX_DIRTY.store(true, Ordering::Release);

        assert!(!snapshot_save_due(false));
        assert!(!snapshot_save_due(true));

        MUX_DIRTY.store(false, Ordering::Release);
    }

    /// Property test over 500 random binary pane split trees with random leaf
    /// drops: proves `collapse_split` never leaves an `Empty` child under any
    /// `Split`, preserves exact left-to-right survivor order, and proves
    /// `retained_active_idx` bounds and monotonicity.
    #[test]
    fn prop_pane_tree_collapse_and_retained_active_idx() {
        let mut seed: u64 = 0x5e55_1040_cafe_0002;
        let mut next = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        fn build_and_collapse(
            next: &mut impl FnMut() -> u64,
            depth: usize,
            next_id: &mut usize,
            expected: &mut Vec<PaneId>,
        ) -> SavedPaneNode {
            if depth == 0 || next() % 3 == 0 {
                let id = *next_id;
                *next_id += 1;
                if next() % 2 == 0 {
                    expected.push(PaneId::new(id));
                    leaf(id)
                } else {
                    SavedPaneNode::Empty
                }
            } else {
                let left = build_and_collapse(next, depth - 1, next_id, expected);
                let right = build_and_collapse(next, depth - 1, next_id, expected);
                SavedPaneNode::collapse_split(left, right, split_node())
            }
        }

        fn assert_no_empty_children(node: &SavedPaneNode) {
            if let SavedPaneNode::Split { left, right, .. } = node {
                assert!(!left.is_empty(), "Split must never contain Empty left");
                assert!(!right.is_empty(), "Split must never contain Empty right");
                assert_no_empty_children(left);
                assert_no_empty_children(right);
            }
        }

        for _ in 0..500 {
            let mut next_id = 0usize;
            let mut expected = Vec::new();
            let collapsed = build_and_collapse(&mut next, 5, &mut next_id, &mut expected);

            assert_no_empty_children(&collapsed);
            assert_eq!(collapsed.is_empty(), expected.is_empty());

            let mut actual = Vec::new();
            collect_leaf_entries(&collapsed, &mut actual);
            let actual_ids: Vec<PaneId> = actual.into_iter().map(|e| e.pane_id).collect();
            assert_eq!(actual_ids, expected);

            // retained_active_idx invariants over random sorted subsets.
            let total_tabs = 1 + (next() as usize % 12);
            let retained: Vec<usize> = (0..total_tabs).filter(|_| next() % 2 == 0).collect();
            if !retained.is_empty() {
                let mut prev = 0usize;
                for active in 0..total_tabs {
                    let mapped = retained_active_idx(active, &retained);
                    assert!(mapped < retained.len());
                    assert!(mapped >= prev, "retained_active_idx must be monotone");
                    if let Some(pos) = retained.iter().position(|&r| r == active) {
                        assert_eq!(mapped, pos);
                    }
                    prev = mapped;
                }
            }
        }
    }

    /// Property test over 200 random scrollback buffers, widths, and legacy
    /// flags: proves `lines_for_restore` never ends with a whitespace-only row
    /// (even after narrower reflow splits trailing spaces) and always obeys
    /// `PANE_CONTENT_CAP_LINES`.
    #[test]
    fn prop_lines_for_restore_invariants() {
        // Explicit regression for narrower reflow splitting trailing spaces onto
        // a new blank row after pre-reflow trim.
        let padded = vec![make_line(&format!("$ ls{}", " ".repeat(60)))];
        let narrowed = lines_for_restore(padded, 80, 20, false);
        assert!(
            narrowed.last().is_none_or(|l| !l.is_whitespace()),
            "narrower reflow must not re-introduce trailing blank rows"
        );

        // Explicit regression for uncapped same-width sidecars.
        let oversized: Vec<_> = (0..PANE_CONTENT_CAP_LINES + 50)
            .map(|i| make_line(&format!("row-{i}")))
            .collect();
        let capped = lines_for_restore(oversized, 80, 80, false);
        assert_eq!(capped.len(), PANE_CONTENT_CAP_LINES);
        assert_eq!(
            capped.last().unwrap().as_str(),
            format!("row-{}", PANE_CONTENT_CAP_LINES + 49)
        );

        let mut seed: u64 = 0x6320_cafe_1234_5678;
        let mut next = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        let samples = [
            "",
            "   ",
            "$ echo ok",
            "hello world                                  ",
            "中文输出   ",
            "a",
        ];

        for case in 0..200 {
            let count = next() as usize % 30;
            let lines: Vec<_> = (0..count)
                .map(|_| make_line(samples[next() as usize % samples.len()]))
                .collect();
            let saved_cols = 4 + (next() as usize % 80);
            let target_cols = 4 + (next() as usize % 80);
            let legacy = next() % 2 == 0;

            let out = lines_for_restore(lines, saved_cols, target_cols, legacy);
            assert!(
                out.len() <= PANE_CONTENT_CAP_LINES,
                "case {}: len {} > cap",
                case,
                out.len()
            );
            if let Some(last) = out.last() {
                assert!(
                    !last.is_whitespace(),
                    "case {}: trailing whitespace line {:?} (saved={}, target={}, legacy={})",
                    case,
                    last.as_str(),
                    saved_cols,
                    target_cols,
                    legacy
                );
            }
        }
    }
}
