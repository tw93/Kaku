//! Filesystem read/write/patch/delete tools.

use anyhow::{Context, Result};
use std::io::{BufRead, Read};
use std::path::PathBuf;

use super::paths::resolve_checked_arg;

/// Maximum size of a file `fs_patch` will load into memory. Patching needs the
/// whole file in memory (the replacement scans the full content), so unlike
/// `fs_read` it cannot truncate. Hand-written source files stay well under this;
/// the cap exists to refuse multi-hundred-MB build artifacts, logs, datasets, or
/// checked-in binaries before `read_to_string` allocates their full contents.
const MAX_PATCH_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Ceiling for full-file `fs_read` before handing off to `truncate_and_spill`,
/// so large files actually spill their real body to disk instead of being
/// pre-truncated at `cap + 512`.
const MAX_READ_SPILL_BYTES: usize = 2 * 1024 * 1024;

/// Write `bytes` atomically while preserving existing symlink targets and
/// file permissions. A failed write leaves the original target untouched.
fn write_through_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    };
    let existing_perms = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    std::fs::create_dir_all(parent).with_context(|| format!("mkdir {}", parent.display()))?;

    let tmp_name = format!(
        ".{}.kaku.{}.{}.tmp",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp_path = parent.join(tmp_name);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_data()?;
        if let Some(perms) = existing_perms {
            let _ = std::fs::set_permissions(&tmp_path, perms);
        }
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("write {}", target.display()));
    }
    if let Err(err) = std::fs::rename(&tmp_path, &target) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| format!("rename {}", target.display()));
    }
    Ok(())
}

/// Reject a patch target whose on-disk size exceeds `limit` bytes, before any
/// read allocates the full file. Returns the file length when within budget.
fn ensure_patchable_size(path: &std::path::Path, limit: u64) -> Result<u64> {
    let len = std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .len();
    if len > limit {
        anyhow::bail!(
            "{} is {} bytes, exceeds fs_patch limit of {} bytes",
            path.display(),
            len,
            limit
        );
    }
    Ok(len)
}

pub(super) fn exec_fs_read(args: &serde_json::Value, cwd: &str, cap: usize) -> Result<String> {
    let path = resolve_checked_arg(args, cwd)?;
    let file = std::fs::File::open(&path).with_context(|| format!("read {}", path.display()))?;

    let start_line = args["start_line"].as_u64().map(|n| n as usize);
    let end_line = args["end_line"].as_u64().map(|n| n as usize);

    if start_line.is_some() || end_line.is_some() {
        let reader = std::io::BufReader::new(file);
        let start = start_line.unwrap_or(1);
        let end = end_line.unwrap_or(usize::MAX);
        let mut out = String::new();
        let mut line_num = 1usize;
        for line_result in reader.lines() {
            let line = line_result.with_context(|| format!("read {}", path.display()))?;
            if line_num < start {
                line_num += 1;
                continue;
            }
            if line_num > end {
                break;
            }
            out.push_str(&format!("{line_num} | {line}\n"));
            if out.len() >= cap {
                out.push_str(&format!(
                    "[truncated: output exceeded {} bytes at line {}]",
                    cap, line_num
                ));
                break;
            }
            line_num += 1;
        }
        if out.is_empty() {
            Ok(format!(
                "(no content in lines {}..={})",
                start,
                end_line
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "EOF".into())
            ))
        } else {
            Ok(out)
        }
    } else {
        let read_limit = cap.max(MAX_READ_SPILL_BYTES);
        let mut buf = Vec::with_capacity(read_limit.min(64 * 1024));
        file.take(read_limit as u64)
            .read_to_end(&mut buf)
            .with_context(|| format!("read {}", path.display()))?;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

pub(super) fn exec_fs_list(args: &serde_json::Value, cwd: &str) -> Result<String> {
    let path = resolve_checked_arg(args, cwd)?;
    let mut entries: Vec<String> = std::fs::read_dir(&path)
        .with_context(|| format!("list {}", path.display()))?
        .filter_map(|e| e.ok())
        .map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                format!("{}/", name)
            } else {
                name
            }
        })
        .collect();
    entries.sort();
    Ok(entries.join("\n"))
}

pub(super) fn exec_fs_write(args: &serde_json::Value, cwd: &str) -> Result<String> {
    let path = resolve_checked_arg(args, cwd)?;
    let content = args["content"].as_str().context("missing content")?;
    write_through_atomic(&path, content.as_bytes())?;
    Ok(format!(
        "Written {} bytes to {}",
        content.len(),
        path.display()
    ))
}

/// Pre-validate `fs_patch` arguments before prompting the user for approval:
/// reject missing/empty `old_text`, nonexistent/oversized files, zero matches,
/// or ambiguous multi-occurrence matches so the model can self-correct without
/// interrupting the user.
pub fn validate_fs_patch(args: &serde_json::Value, cwd: &str) -> Result<()> {
    let path = resolve_checked_arg(args, cwd)?;
    let old_text = args["old_text"].as_str().context("missing old_text")?;
    if old_text.is_empty() {
        anyhow::bail!("old_text must not be empty");
    }
    let _new_text = args["new_text"].as_str().context("missing new_text")?;
    ensure_patchable_size(&path, MAX_PATCH_FILE_BYTES)?;
    let original =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let count = original.matches(old_text).count();
    if count == 0 {
        anyhow::bail!("old_text not found in {}", path.display());
    }
    if count > 1 {
        anyhow::bail!(
            "old_text matched {} occurrences in {}; include more surrounding context so the match is unique",
            count,
            path.display()
        );
    }
    Ok(())
}

pub(super) fn exec_fs_patch(args: &serde_json::Value, cwd: &str) -> Result<String> {
    let path = resolve_checked_arg(args, cwd)?;
    let old_text = args["old_text"].as_str().context("missing old_text")?;
    if old_text.is_empty() {
        anyhow::bail!("old_text must not be empty");
    }
    let new_text = args["new_text"].as_str().context("missing new_text")?;
    ensure_patchable_size(&path, MAX_PATCH_FILE_BYTES)?;
    let original =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    let count = original.matches(old_text).count();
    if count == 0 {
        anyhow::bail!("old_text not found in {}", path.display());
    }
    if count > 1 {
        anyhow::bail!(
            "old_text matched {} occurrences in {}; include more surrounding context so the match is unique",
            count,
            path.display()
        );
    }
    let patched = original.replacen(old_text, new_text, 1);
    write_through_atomic(&path, patched.as_bytes())?;
    Ok(format!(
        "Patched {} (replaced 1 occurrence)",
        path.display()
    ))
}

pub(super) fn exec_fs_mkdir(args: &serde_json::Value, cwd: &str) -> Result<String> {
    let path = resolve_checked_arg(args, cwd)?;
    std::fs::create_dir_all(&path).with_context(|| format!("mkdir {}", path.display()))?;
    Ok(format!("Created {}", path.display()))
}

pub(super) fn exec_fs_delete(args: &serde_json::Value, cwd: &str) -> Result<String> {
    let path: PathBuf = resolve_checked_arg(args, cwd)?;
    if path.is_dir() {
        std::fs::remove_dir_all(&path).with_context(|| format!("rmdir {}", path.display()))?;
    } else {
        std::fs::remove_file(&path).with_context(|| format!("rm {}", path.display()))?;
    }
    Ok(format!("Deleted {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        p.push(format!(
            "kaku_fs_patch_test_{}_{}",
            std::process::id(),
            name
        ));
        p
    }

    #[test]
    fn ensure_patchable_size_rejects_oversized_file() {
        let path = tmp_path("oversize");
        std::fs::write(&path, b"0123456789").unwrap();
        let err = ensure_patchable_size(&path, 4).unwrap_err();
        assert!(err.to_string().contains("exceeds fs_patch limit"));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn ensure_patchable_size_accepts_file_within_limit() {
        let path = tmp_path("withinlimit");
        std::fs::write(&path, b"0123456789").unwrap();
        assert_eq!(ensure_patchable_size(&path, 1024).unwrap(), 10);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn fs_patch_replaces_unique_occurrence_and_rejects_ambiguous() {
        let path = tmp_path("patch_ok");
        std::fs::write(&path, "hello world\nhello again\n").unwrap();

        // Ambiguous match must be rejected before modifying the file.
        let ambiguous = serde_json::json!({
            "path": path.to_string_lossy(),
            "old_text": "hello",
            "new_text": "hi",
        });
        let err = exec_fs_patch(&ambiguous, "/").unwrap_err();
        assert!(err.to_string().contains("matched 2 occurrences"));

        // Unique match succeeds cleanly.
        let unique = serde_json::json!({
            "path": path.to_string_lossy(),
            "old_text": "hello world",
            "new_text": "hi world",
        });
        let out = exec_fs_patch(&unique, "/").unwrap();
        assert!(out.contains("replaced 1 occurrence"));
        let patched = std::fs::read_to_string(&path).unwrap();
        assert_eq!(patched, "hi world\nhello again\n");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn fs_write_preserves_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.txt");
        let link = dir.path().join("link.txt");
        std::fs::write(&target, "before").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let args = serde_json::json!({
            "path": link.to_string_lossy(),
            "content": "after",
        });
        exec_fs_write(&args, dir.path().to_str().unwrap()).unwrap();
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "after");
    }
}
