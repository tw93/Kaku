//! Unified conversation store for Kaku's AI chat overlay.
//!
//! Manages both the active (in-progress) conversation and the archive.
//!
//! Storage layout:
//!   ~/.config/kaku/ai_conversations/
//!     index.json        -- active_id pointer + metadata for all conversations
//!     <id>.json         -- messages for each conversation (active or archived)
//!
//! Cap: at most 100 conversations total (including active). The oldest
//! non-active entry is evicted when adding a new one would exceed the cap.

use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

const MAX_CONVERSATIONS: usize = 100;

// ── Public types ──────────────────────────────────────────────────────────────

/// A single persisted chat message (user or assistant turn).
#[derive(Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct PersistedAttachment {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub payload: String,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct PersistedMessage {
    pub role: String,
    pub content: String,
    /// Provider reasoning returned in a structured hidden field, e.g.
    /// DeepSeek-compatible `reasoning_content`. Kept out of visible content.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning_content: String,
    /// Stateless Responses input items for this assistant turn, including
    /// encrypted reasoning, function calls, and their outputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub responses_items: Vec<serde_json::Value>,
    /// Compact summary of tools executed during this assistant turn so
    /// ChatCompletions providers retain cross-turn tool memory after reload.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tool_summary: String,
    #[serde(default)]
    pub attachments: Vec<PersistedAttachment>,
    /// Sequential index of the user/assistant exchange pair this message belongs to.
    /// 0 for legacy messages (missing field). Used by compaction to avoid splitting pairs.
    #[serde(default)]
    pub round_id: u32,
}

/// Metadata entry in the index for one conversation.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct ConversationMeta {
    pub id: String,
    /// Short summary (≤ 40 chars). May be a placeholder ("…") until async summary arrives.
    pub summary: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: usize,
}

// ── Internal file shapes ──────────────────────────────────────────────────────

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct IndexFile {
    version: u32,
    /// ID of the currently active conversation.
    #[serde(default)]
    active_id: Option<String>,
    #[serde(default)]
    conversations: Vec<ConversationMeta>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ConversationFile {
    version: u32,
    summary: String,
    messages: Vec<PersistedMessage>,
}

// ── Path helpers ──────────────────────────────────────────────────────────────

thread_local! {
    /// Keeps tests out of the user's real conversations.
    #[doc(hidden)]
    pub static TEST_DIR: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn conversations_dir() -> Result<PathBuf> {
    if let Some(dir) = TEST_DIR.with(|dir| dir.borrow().clone()) {
        return Ok(dir);
    }
    let user_config_path = config::user_config_path();
    let config_dir = user_config_path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("invalid user config path"))?;
    Ok(config_dir.join("ai_conversations"))
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("index.json")
}

fn conversation_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{}.json", id))
}

// ── ID generation ─────────────────────────────────────────────────────────────

/// Generate a unique conversation ID: `YYYYMMDD-HHMMSS-xxxx` (local time + 4-hex rand).
pub fn generate_id() -> String {
    use chrono::Local;
    let now = Local::now();
    let rand: u16 = fastrand::u16(..);
    format!("{}-{:04x}", now.format("%Y%m%d-%H%M%S"), rand)
}

// ── Index helpers ─────────────────────────────────────────────────────────────

fn load_index_from(dir: &Path) -> IndexFile {
    let path = index_path(dir);
    if !path.exists() {
        return IndexFile::default();
    }
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) => {
            log::warn!("Could not read AI conversations index: {e}");
            return IndexFile::default();
        }
    };
    match serde_json::from_str::<IndexFile>(&raw) {
        Ok(f) => f,
        Err(e) => {
            log::warn!("Could not parse AI conversations index: {e}");
            IndexFile::default()
        }
    }
}

fn save_index_to(file: &IndexFile, dir: &Path) -> Result<()> {
    let path = index_path(dir);
    let json = serde_json::to_string_pretty(file).context("serialize index")?;
    write_atomic(&path, &json)
}

fn load_conversation_from(dir: &Path, id: &str) -> Result<Vec<PersistedMessage>> {
    let path = conversation_path(dir, id);
    let raw = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let file: ConversationFile =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    Ok(file
        .messages
        .into_iter()
        .map(migrate_visible_reasoning_blocks)
        .collect())
}

fn write_conversation_to(
    dir: &Path,
    id: &str,
    summary: &str,
    messages: &[PersistedMessage],
) -> Result<()> {
    let path = conversation_path(dir, id);
    let file = ConversationFile {
        version: 1,
        summary: summary.to_string(),
        messages: messages.to_vec(),
    };
    let json = serde_json::to_string_pretty(&file).context("serialize conversation")?;
    write_atomic(&path, &json)
}

/// Remove oldest non-active entries if total count exceeds MAX_CONVERSATIONS.
fn evict_excess(idx: &mut IndexFile, dir: &Path) {
    let active_id = idx.active_id.clone();
    while idx.conversations.len() > MAX_CONVERSATIONS {
        // Find the position of the oldest non-active entry.
        let oldest_pos = idx
            .conversations
            .iter()
            .enumerate()
            .filter(|(_, e)| Some(&e.id) != active_id.as_ref() && !is_open(dir, &e.id))
            .min_by_key(|(_, e)| e.updated_at)
            .map(|(i, _)| i);
        match oldest_pos {
            Some(pos) => {
                let removed = idx.conversations.remove(pos);
                let _ = std::fs::remove_file(conversation_path(dir, &removed.id));
                let _ = std::fs::remove_dir_all(dir.join(&removed.id));
                let _ = std::fs::remove_file(conversation_lock_path(dir, &removed.id));
            }
            None => break, // only the active remains, nothing left to evict
        }
    }
}

// ── Open conversations ────────────────────────────────────────────────────────

/// Takes an exclusive lock on `path`, waiting for it when `wait` is set. The
/// system releases it when the file closes, even if the process dies.
fn lock_file(path: &Path, wait: bool) -> std::io::Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    let mode = libc::LOCK_EX | if wait { 0 } else { libc::LOCK_NB };
    loop {
        if unsafe { libc::flock(file.as_raw_fd(), mode) } == 0 {
            return Ok(file);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

/// Held while the index or a conversation is read and written back, so Kaku
/// and `k` never overwrite each other's change. Not reentrant.
fn lock_store(dir: &Path) -> Option<std::fs::File> {
    let lock = std::fs::create_dir_all(dir).and_then(|()| lock_file(&dir.join(".lock"), true));
    lock.map_err(|e| log::warn!("Could not lock AI conversations: {e}"))
        .ok()
}

fn conversation_lock_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!(".{id}.lock"))
}

fn is_open(dir: &Path, id: &str) -> bool {
    let path = conversation_lock_path(dir, id);
    path.exists() && lock_file(&path, false).is_err()
}

/// Holds a conversation for one chat until dropped, against every other Kaku
/// chat and `k`. Each save writes the whole message list, so two chats on one
/// conversation would erase each other's messages. The default value names no
/// conversation.
#[derive(Default)]
pub struct OpenConversation {
    id: String,
    _lock: Option<std::fs::File>,
}

impl OpenConversation {
    /// `None` when another chat already shows `id`.
    pub fn claim(id: &str) -> Option<Self> {
        let dir = conversations_dir().ok()?;
        std::fs::create_dir_all(&dir).ok()?;
        let path = conversation_lock_path(&dir, id);
        // A process being started holds a copy of every open file until it
        // execs, so a lock just released can look taken for a moment.
        let lock = (0..5).find_map(|attempt| {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            lock_file(&path, false).ok()
        })?;
        Some(Self {
            id: id.to_string(),
            _lock: Some(lock),
        })
    }
}

impl std::ops::Deref for OpenConversation {
    type Target = str;
    fn deref(&self) -> &str {
        &self.id
    }
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Open the active conversation for a chat, or one of its own when another chat
/// already shows the active one.
pub fn open_active() -> Result<(OpenConversation, Vec<PersistedMessage>)> {
    let (id, _) = ensure_active()?;
    if let Some(open) = OpenConversation::claim(&id) {
        // Read once it is ours: the chat that held it may have just saved.
        let messages = switch_active(&id)?;
        return Ok((open, messages));
    }
    // Reuse a conversation nobody wrote in, so reopening chats does not fill
    // the capped history with empty entries.
    for meta in load_index().iter().filter(|meta| meta.message_count == 0) {
        if let Some(open) = OpenConversation::claim(&meta.id) {
            if switch_active(&meta.id).is_ok_and(|messages| messages.is_empty()) {
                return Ok((open, vec![]));
            }
        }
    }
    Ok((open_new()?, vec![]))
}

/// Start a new active conversation and open it.
pub fn open_new() -> Result<OpenConversation> {
    let id = generate_id();
    // Claimed before it becomes the active one, so no other chat can take it.
    let open = OpenConversation::claim(&id).context("new conversation id is already in use")?;
    create_active(&id)?;
    Ok(open)
}

/// Load all conversation metadata. Caller may filter out the active_id entry
/// when building the /resume picker list.
pub fn load_index() -> Vec<ConversationMeta> {
    match conversations_dir() {
        Ok(dir) => load_index_from(&dir).conversations,
        Err(_) => vec![],
    }
}

/// Ensure there is a valid active conversation. Creates one if none exists.
/// Returns `(active_id, messages)`.
pub fn ensure_active() -> Result<(String, Vec<PersistedMessage>)> {
    let dir = conversations_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let _store = lock_store(&dir);

    let mut idx = load_index_from(&dir);

    // Try to use the existing active conversation.
    if let Some(ref id) = idx.active_id {
        let path = conversation_path(&dir, id);
        if path.exists() {
            match load_conversation_from(&dir, id) {
                Ok(msgs) => return Ok((id.clone(), msgs)),
                Err(e) => {
                    log::warn!("Active conversation unreadable: {e}; creating a new one")
                }
            }
        }
    }

    // No valid active: create one.
    let id = generate_id();
    write_conversation_to(&dir, &id, "…", &[])?;
    let now = unix_now();
    idx.conversations.insert(
        0,
        ConversationMeta {
            id: id.clone(),
            summary: "…".to_string(),
            created_at: now,
            updated_at: now,
            message_count: 0,
        },
    );
    idx.active_id = Some(id.clone());
    idx.version = 1;
    evict_excess(&mut idx, &dir);
    save_index_to(&idx, &dir)?;
    Ok((id, vec![]))
}

/// Write current messages to `<active_id>.json` and update index stats.
pub fn save_active_messages(active_id: &str, messages: &[PersistedMessage]) -> Result<()> {
    if active_id.is_empty() {
        return Ok(());
    }
    let dir = conversations_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let _store = lock_store(&dir);

    // Preserve any existing summary when overwriting messages.
    let existing_summary = {
        let path = conversation_path(&dir, active_id);
        if path.exists() {
            std::fs::read_to_string(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<ConversationFile>(&raw).ok())
                .map(|f| f.summary)
                .unwrap_or_else(|| "…".to_string())
        } else {
            "…".to_string()
        }
    };
    write_conversation_to(&dir, active_id, &existing_summary, messages)?;

    // Update index stats for this entry.
    let mut idx = load_index_from(&dir);
    let now = unix_now();
    if let Some(entry) = idx.conversations.iter_mut().find(|e| e.id == active_id) {
        entry.updated_at = now;
        entry.message_count = messages.len();
        // The next chat opens the one last written to.
        idx.active_id = Some(active_id.to_string());
    }
    idx.conversations
        .sort_by_key(|entry| std::cmp::Reverse(entry.updated_at));
    save_index_to(&idx, &dir)
}

fn create_active(new_id: &str) -> Result<()> {
    let dir = conversations_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let _store = lock_store(&dir);

    write_conversation_to(&dir, new_id, "…", &[])?;

    let mut idx = load_index_from(&dir);
    let now = unix_now();
    idx.conversations.insert(
        0,
        ConversationMeta {
            id: new_id.to_string(),
            summary: "…".to_string(),
            created_at: now,
            updated_at: now,
            message_count: 0,
        },
    );
    idx.active_id = Some(new_id.to_string());
    idx.version = 1;
    evict_excess(&mut idx, &dir);
    save_index_to(&idx, &dir)
}

/// Switch the active conversation to `target_id` (for /resume).
/// Returns the messages of the target conversation.
pub fn switch_active(target_id: &str) -> Result<Vec<PersistedMessage>> {
    let dir = conversations_dir()?;
    let _store = lock_store(&dir);
    let messages = load_conversation_from(&dir, target_id)
        .with_context(|| format!("load conversation {}", target_id))?;
    let mut idx = load_index_from(&dir);
    idx.active_id = Some(target_id.to_string());
    save_index_to(&idx, &dir)?;
    Ok(messages)
}

/// Update the summary for a conversation (called from the async summary thread).
pub fn update_summary(id: &str, summary: &str) -> Result<()> {
    let dir = conversations_dir()?;
    let _store = lock_store(&dir);
    let mut idx = load_index_from(&dir);
    let mut changed = false;
    for meta in idx.conversations.iter_mut() {
        if meta.id == id {
            meta.summary = summary.to_string();
            changed = true;
            break;
        }
    }
    if changed {
        save_index_to(&idx, &dir)?;
        let conv_path = conversation_path(&dir, id);
        if conv_path.exists() {
            if let Ok(raw) = std::fs::read_to_string(&conv_path) {
                if let Ok(mut file) = serde_json::from_str::<ConversationFile>(&raw) {
                    file.summary = summary.to_string();
                    if let Ok(json) = serde_json::to_string_pretty(&file) {
                        let _ = write_atomic(&conv_path, &json);
                    }
                }
            }
        }
    }
    Ok(())
}

// ── cwd index (used by the `k` CLI) ──────────────────────────────────────────

/// Set or update the `cwd -> conv_id` mapping.
pub fn write_cwd_index(cwd: &str, conv_id: &str) -> Result<()> {
    let dir = conversations_dir()?;
    let _store = lock_store(&dir);
    let path = dir.join("cwd_index.json");
    let mut map: std::collections::HashMap<String, String> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    map.insert(cwd.to_string(), conv_id.to_string());
    std::fs::create_dir_all(&dir)?;
    let json = serde_json::to_string_pretty(&map)?;
    write_atomic(&path, &json)
}

/// The conversation `k` last used in `cwd`, or a new one when there is none.
/// When another chat has it open, this one gets a new conversation and the
/// mapping stays.
pub fn open_for_cwd(cwd: &str) -> Result<(OpenConversation, Vec<PersistedMessage>)> {
    let dir = conversations_dir()?;
    let map: std::collections::HashMap<String, String> =
        std::fs::read_to_string(dir.join("cwd_index.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
    let mapped = map
        .get(cwd)
        .filter(|id| conversation_path(&dir, id).exists());
    if let Some(id) = mapped {
        return match OpenConversation::claim(id) {
            Some(open) => {
                let messages = switch_active(id)?;
                Ok((open, messages))
            }
            None => Ok((open_new()?, vec![])),
        };
    }
    for meta in load_index().iter().filter(|meta| meta.message_count == 0) {
        if map.values().any(|mapped_id| mapped_id == &meta.id) {
            continue;
        }
        if let Some(open) = OpenConversation::claim(&meta.id) {
            if switch_active(&meta.id).is_ok_and(|messages| messages.is_empty()) {
                write_cwd_index(cwd, &open)?;
                return Ok((open, vec![]));
            }
        }
    }
    let open = open_new()?;
    write_cwd_index(cwd, &open)?;
    Ok((open, vec![]))
}

// ── Private helpers ───────────────────────────────────────────────────────────

fn write_atomic(path: &PathBuf, content: &str) -> Result<()> {
    // Use a per-call unique name so concurrent writes from different threads
    // (e.g. save_active_messages from the UI thread and update_summary from
    // the background summary thread) never clobber each other's temp file.
    let rand: u16 = fastrand::u16(..);
    let stem = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = path.with_file_name(format!(".{}_{:04x}.tmp", stem, rand));
    std::fs::write(&tmp, content).with_context(|| format!("write {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

fn migrate_visible_reasoning_blocks(mut msg: PersistedMessage) -> PersistedMessage {
    if msg.role == "assistant" {
        let (content, reasoning) = split_visible_reasoning_blocks(&msg.content);
        if !reasoning.is_empty() {
            msg.content = content;
            if msg.reasoning_content.is_empty() {
                msg.reasoning_content = reasoning;
            }
        }
    }
    msg
}

fn split_visible_reasoning_blocks(content: &str) -> (String, String) {
    const TAG_PAIRS: &[(&str, &str)] = &[("<think>", "</think>"), ("<thinking>", "</thinking>")];

    let mut visible = String::new();
    let mut reasoning = String::new();
    let mut rest = content;

    loop {
        let mut best: Option<(usize, &str, &str)> = None;
        for &(open, close) in TAG_PAIRS {
            if let Some(pos) = rest.find(open) {
                if best.is_none_or(|(bp, _, _)| pos < bp) {
                    best = Some((pos, open, close));
                }
            }
        }
        let Some((start, open, close)) = best else {
            break;
        };
        visible.push_str(&rest[..start]);
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(close) else {
            visible.push_str(&rest[start..]);
            return (visible, reasoning);
        };
        let block = after_open[..end].trim_matches('\n');
        if !block.trim().is_empty() {
            if !reasoning.is_empty() {
                reasoning.push('\n');
            }
            reasoning.push_str(block);
        }
        rest = &after_open[end + close.len()..];
    }

    visible.push_str(rest);
    (visible.trim_start_matches('\n').to_string(), reasoning)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn message(content: &str) -> PersistedMessage {
        PersistedMessage {
            role: "user".into(),
            content: content.into(),
            reasoning_content: String::new(),
            responses_items: vec![],
            tool_summary: String::new(),
            attachments: vec![],
            round_id: 0,
        }
    }

    #[test]
    fn a_second_open_chat_keeps_the_first_ones_messages() {
        let dir = tempfile::tempdir().unwrap();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.path().to_path_buf()));

        let (first, _) = open_active().unwrap();
        let (second, messages) = open_active().unwrap();
        assert!(messages.is_empty());
        assert_ne!(*first, *second);
        save_active_messages(&first, &[message("first")]).unwrap();
        save_active_messages(&second, &[message("second")]).unwrap();
        let saved = load_conversation_from(dir.path(), &first).unwrap();
        assert_eq!(saved[0].content, "first");

        // Resuming cannot take a conversation that is still open elsewhere.
        assert!(OpenConversation::claim(&first).is_none());

        // Closing a chat releases its conversation for the next one.
        let second_id = second.to_string();
        drop(second);
        let (reopened, messages) = open_active().unwrap();
        assert_eq!(*reopened, *second_id);
        assert_eq!(messages[0].content, "second");
    }

    #[test]
    fn reopening_beside_another_chat_reuses_an_empty_conversation() {
        let dir = tempfile::tempdir().unwrap();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.path().to_path_buf()));

        let (mut one, _) = open_active().unwrap();
        let (mut two, _) = open_active().unwrap();
        for _ in 0..3 {
            drop(std::mem::take(&mut one));
            one = open_active().unwrap().0;
            drop(std::mem::take(&mut two));
            two = open_active().unwrap().0;
        }
        assert_ne!(*one, *two);
        assert_eq!(load_index().len(), 2);
    }

    #[test]
    fn a_conversation_open_in_another_process_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        TEST_DIR.with(|d| *d.borrow_mut() = Some(dir.path().to_path_buf()));

        let (first, _) = open_for_cwd("/project").unwrap();
        let first_id = first.to_string();
        save_active_messages(&first, &[message("first")]).unwrap();
        // flock belongs to the open file, so a second one stands for `k`.
        assert!(lock_file(&conversation_lock_path(dir.path(), &first_id), false).is_err());
        let (second, messages) = open_for_cwd("/project").unwrap();
        assert!(messages.is_empty());
        assert_ne!(*second, *first_id);

        // The directory still belongs to the first conversation.
        drop(first);
        drop(second);
        let (again, messages) = open_for_cwd("/project").unwrap();
        assert_eq!(*again, *first_id);
        assert_eq!(messages[0].content, "first");
    }

    #[test]
    fn index_round_trip_with_active_id() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();

        let file = IndexFile {
            version: 1,
            active_id: Some("test-active".to_string()),
            conversations: vec![ConversationMeta {
                id: "test-active".to_string(),
                summary: "test".to_string(),
                created_at: 1000,
                updated_at: 1001,
                message_count: 4,
            }],
        };
        save_index_to(&file, &dir_path).unwrap();

        let loaded = load_index_from(&dir_path);
        assert_eq!(loaded.active_id.as_deref(), Some("test-active"));
        assert_eq!(loaded.conversations.len(), 1);
        assert_eq!(loaded.conversations[0].summary, "test");
    }

    #[test]
    fn cap_removes_oldest_non_active() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();

        let active_id = "active-id".to_string();
        // 100 non-active + 1 active = 101 total, one over cap.
        let mut conversations: Vec<ConversationMeta> = (0..100_usize)
            .map(|i| ConversationMeta {
                id: format!("id-{:03}", i),
                summary: String::new(),
                created_at: i as i64,
                updated_at: i as i64,
                message_count: 0,
            })
            .collect();
        conversations.insert(
            0,
            ConversationMeta {
                id: active_id.clone(),
                summary: String::new(),
                created_at: 9999,
                updated_at: 9999,
                message_count: 0,
            },
        );
        assert_eq!(conversations.len(), 101);

        let mut idx = IndexFile {
            version: 1,
            active_id: Some(active_id.clone()),
            conversations,
        };

        // Create persisted data for "id-000" so eviction removes both the
        // conversation JSON and the sidecar tool output directory.
        std::fs::write(conversation_path(&dir_path, "id-000"), "{}").unwrap();
        let tool_dir = dir_path.join("id-000").join("tool_outputs");
        std::fs::create_dir_all(&tool_dir).unwrap();
        std::fs::write(tool_dir.join("r1-0.txt"), "tool output").unwrap();

        evict_excess(&mut idx, &dir_path);

        assert_eq!(idx.conversations.len(), MAX_CONVERSATIONS);
        assert!(idx.conversations.iter().any(|e| e.id == active_id));
        // id-000 had updated_at=0, should be evicted.
        assert!(!idx.conversations.iter().any(|e| e.id == "id-000"));
        assert!(!conversation_path(&dir_path, "id-000").exists());
        assert!(!dir_path.join("id-000").exists());
        // id-001 stays.
        assert!(idx.conversations.iter().any(|e| e.id == "id-001"));
    }

    #[test]
    fn evict_does_not_remove_active() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();

        // Only one conversation and it is the active one.
        let active_id = "only-one".to_string();
        let mut idx = IndexFile {
            version: 1,
            active_id: Some(active_id.clone()),
            conversations: vec![ConversationMeta {
                id: active_id.clone(),
                summary: String::new(),
                created_at: 0,
                updated_at: 0,
                message_count: 0,
            }],
        };
        // len=1 which is <= MAX; evict_excess should be a no-op.
        evict_excess(&mut idx, &dir_path);
        assert_eq!(idx.conversations.len(), 1);
        assert_eq!(idx.conversations[0].id, active_id);
    }

    #[test]
    fn persisted_message_defaults_missing_attachments() {
        let raw = r#"{"role":"user","content":"hello"}"#;
        let msg: PersistedMessage = serde_json::from_str(raw).unwrap();
        assert_eq!(msg.role, "user");
        assert_eq!(msg.content, "hello");
        assert!(msg.reasoning_content.is_empty());
        assert!(msg.attachments.is_empty());
    }

    #[test]
    fn split_visible_reasoning_blocks_removes_legacy_think_tags() {
        let input = "<think>\nfirst\n</think>\n\n<think>\nsecond\n</think>\n\nVisible answer.";
        let (content, reasoning) = split_visible_reasoning_blocks(input);
        assert_eq!(content, "Visible answer.");
        assert_eq!(reasoning, "first\nsecond");
    }

    #[test]
    fn migrate_visible_reasoning_blocks_keeps_user_messages_unchanged() {
        let msg = PersistedMessage {
            role: "user".to_string(),
            content: "<think>\nkeep\n</think>\n\nliteral".to_string(),
            reasoning_content: String::new(),
            responses_items: vec![],
            tool_summary: String::new(),
            attachments: vec![],
            round_id: 0,
        };
        let migrated = migrate_visible_reasoning_blocks(msg);
        assert!(migrated.reasoning_content.is_empty());
        assert!(migrated.content.contains("<think>"));
    }

    #[test]
    fn split_visible_reasoning_blocks_handles_thinking_tags() {
        let input = "<thinking>\nreason\n</thinking>\n\nAnswer here.";
        let (content, reasoning) = split_visible_reasoning_blocks(input);
        assert_eq!(content, "Answer here.");
        assert_eq!(reasoning, "reason");
    }

    #[test]
    fn split_visible_reasoning_blocks_handles_mixed_tags() {
        let input = "<think>a</think>x<thinking>b</thinking>y";
        let (content, reasoning) = split_visible_reasoning_blocks(input);
        assert_eq!(content, "xy");
        assert_eq!(reasoning, "a\nb");
    }

    #[test]
    fn migrate_visible_reasoning_blocks_strips_legacy_tags_when_reasoning_already_exists() {
        let msg = PersistedMessage {
            role: "assistant".to_string(),
            content: "<think>\nduplicate\n</think>\n\nVisible".to_string(),
            reasoning_content: "hidden".to_string(),
            responses_items: vec![],
            tool_summary: String::new(),
            attachments: vec![],
            round_id: 0,
        };
        let migrated = migrate_visible_reasoning_blocks(msg);
        assert_eq!(migrated.content, "Visible");
        assert_eq!(migrated.reasoning_content, "hidden");
    }

    #[test]
    fn conversation_file_round_trip_preserves_attachments() {
        let file = ConversationFile {
            version: 1,
            summary: "summary".to_string(),
            messages: vec![PersistedMessage {
                role: "user".to_string(),
                content: "question".to_string(),
                reasoning_content: String::new(),
                responses_items: vec![],
                tool_summary: String::new(),
                attachments: vec![PersistedAttachment {
                    kind: "cwd".to_string(),
                    label: "@cwd".to_string(),
                    payload: "Directory: /tmp".to_string(),
                }],
                round_id: 0,
            }],
        };
        let json = serde_json::to_string(&file).unwrap();
        let parsed: ConversationFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.messages.len(), 1);
        assert_eq!(parsed.messages[0].attachments.len(), 1);
        assert_eq!(parsed.messages[0].attachments[0].label, "@cwd");
        assert_eq!(parsed.messages[0].attachments[0].payload, "Directory: /tmp");
    }

    #[test]
    fn conversation_file_round_trip_preserves_responses_state() {
        let reasoning = serde_json::json!({
            "id": "reasoning_1",
            "type": "reasoning",
            "encrypted_content": "opaque"
        });
        let file = ConversationFile {
            version: 1,
            summary: "summary".to_string(),
            messages: vec![PersistedMessage {
                role: "assistant".to_string(),
                content: "answer".to_string(),
                reasoning_content: String::new(),
                responses_items: vec![reasoning.clone()],
                tool_summary: String::new(),
                attachments: vec![],
                round_id: 0,
            }],
        };

        let json = serde_json::to_string(&file).unwrap();
        let parsed: ConversationFile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.messages[0].responses_items, vec![reasoning]);
    }
}
