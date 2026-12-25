//! Shell execution tools: shell_exec, shell_bg, shell_poll.

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::paths::resolve;

/// Wall-clock ceiling for a single `shell_exec` invocation.
pub(super) const SHELL_EXEC_TIMEOUT_SECS: u64 = 60;

/// How long to keep reading after a process exits. A background child inherits
/// the output pipes and can hold them open for as long as it runs, so waiting
/// for end-of-file alone would hang the tool.
const READER_GRACE: Duration = Duration::from_secs(1);

/// Upper bound for a model-supplied `shell_poll` wait.
const MAX_POLL_WAIT_SECS: u64 = 3600;

/// SIGKILL the entire process group. Required because `Child::kill()` only
/// signals the direct child (the login shell), leaving grandchildren running.
pub(super) fn kill_process_group(child: &std::process::Child) {
    unsafe {
        libc::killpg(child.id() as libc::pid_t, libc::SIGKILL);
    }
}

/// The trailer starts on its own line: appended to the last line of `command`
/// it would corrupt a heredoc terminator or vanish into a trailing comment.
fn shell_exec_wrapper(command: &str, cwd_tmp_path: &Path, shell: &str) -> String {
    let is_fish = Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "fish");

    if is_fish {
        format!(
            "{}\nset __kaku_rc $status; printf '%s' (pwd) > {}; exit $__kaku_rc",
            command,
            cwd_tmp_path.display()
        )
    } else {
        format!(
            "{}\n__kaku_rc=$?; printf '%s' \"$(pwd)\" > {}; exit $__kaku_rc",
            command,
            cwd_tmp_path.display()
        )
    }
}

// ─── Background process registry ─────────────────────────────────────────────

struct BgProcess {
    child: std::process::Child,
    output: Arc<Mutex<Vec<u8>>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for BgProcess {
    fn drop(&mut self) {
        kill_process_group(&self.child);
        let _ = self.child.wait();
    }
}

static BG_PROCS: OnceLock<Mutex<HashMap<u32, BgProcess>>> = OnceLock::new();

fn bg_registry() -> &'static Mutex<HashMap<u32, BgProcess>> {
    BG_PROCS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Spawn a reader thread that drains `reader` into `buf`, up to `cap` bytes
/// total (shared across sibling threads via `bytes_total`).
pub(super) fn pump_reader_capped<R: Read + Send + 'static>(
    reader: R,
    buf: Arc<Mutex<Vec<u8>>>,
    bytes_total: Arc<AtomicUsize>,
    cap: usize,
) -> std::thread::JoinHandle<()> {
    crate::thread_util::spawn_with_pool(move || {
        let mut r = reader;
        let mut chunk = [0u8; 8192];
        loop {
            match r.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let prev = bytes_total.fetch_add(n, Ordering::Relaxed);
                    if prev < cap {
                        if let Ok(mut g) = buf.lock() {
                            let room = cap.saturating_sub(g.len());
                            if room > 0 {
                                let to_write = n.min(room);
                                g.extend_from_slice(&chunk[..to_write]);
                            }
                        }
                    }
                }
            }
        }
    })
}

fn captured_text(buf: &Mutex<Vec<u8>>) -> String {
    buf.lock()
        .map(|g| String::from_utf8_lossy(&g).into_owned())
        .unwrap_or_default()
}

/// Wait up to `READER_GRACE` for the output pipes to reach end-of-file.
/// Returns false when another process still holds them open; the readers are
/// then left running so that process does not die of a broken pipe.
fn wait_for_readers(readers: &[std::thread::JoinHandle<()>], cancel: &AtomicBool) -> bool {
    let deadline = Instant::now() + READER_GRACE;
    while !readers.iter().all(|r| r.is_finished()) {
        if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

pub(super) struct CapturedRun {
    pub stdout: String,
    pub stderr: String,
    pub status: Option<std::process::ExitStatus>,
    pub total_bytes: usize,
    pub canceled: bool,
    pub timed_out: bool,
    /// Another process still held the output open when we stopped reading.
    pub output_held: bool,
}

/// Run `cmd` in its own process group and capture up to `cap` bytes, killing
/// the group on cancel or timeout.
pub(super) fn run_captured(
    cmd: &mut std::process::Command,
    cap: usize,
    timeout: Duration,
    cancel: &AtomicBool,
) -> std::io::Result<CapturedRun> {
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()?;

    let bytes_total = Arc::new(AtomicUsize::new(0));
    let stdout_buf = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    if let Some(s) = child.stdout.take() {
        readers.push(pump_reader_capped(
            s,
            stdout_buf.clone(),
            bytes_total.clone(),
            cap,
        ));
    }
    if let Some(s) = child.stderr.take() {
        readers.push(pump_reader_capped(
            s,
            stderr_buf.clone(),
            bytes_total.clone(),
            cap,
        ));
    }

    let start = Instant::now();
    let mut canceled = false;
    let mut timed_out = false;
    loop {
        if cancel.load(Ordering::Relaxed) {
            kill_process_group(&child);
            canceled = true;
            break;
        }
        if start.elapsed() >= timeout {
            kill_process_group(&child);
            timed_out = true;
            break;
        }
        if let Ok(Some(_)) = child.try_wait() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = child.wait().ok();
    let output_held = !wait_for_readers(&readers, cancel);

    Ok(CapturedRun {
        stdout: captured_text(&stdout_buf),
        stderr: captured_text(&stderr_buf),
        status,
        total_bytes: bytes_total.load(Ordering::Relaxed),
        canceled,
        timed_out,
        output_held,
    })
}

pub(super) fn exec_shell_exec(
    args: &serde_json::Value,
    cwd: &mut String,
    cap: usize,
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let command = args["command"].as_str().context("missing command")?;
    let exec_cwd = args["cwd"]
        .as_str()
        .map(|p| resolve(p, cwd))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(cwd.as_str()));

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let cwd_tmp_path =
        std::env::temp_dir().join(format!("kaku_cwd_{}_{}.txt", std::process::id(), ts));
    // create_new + mode 0o600 ensures we own the file exclusively before the shell writes to it.
    // Propagate on failure: an EEXIST or symlink collision here would allow the shell redirection
    // to follow a pre-placed symlink, turning this into a write-anywhere primitive.
    std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&cwd_tmp_path)
        .with_context(|| format!("could not create temp cwd file {}", cwd_tmp_path.display()))?;
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    exec_in_shell(command, &shell, &exec_cwd, &cwd_tmp_path, cwd, cap, cancel)
}

fn exec_in_shell(
    command: &str,
    shell: &str,
    exec_cwd: &Path,
    cwd_tmp_path: &Path,
    cwd: &mut String,
    cap: usize,
    cancel: &AtomicBool,
) -> Result<String> {
    let wrapped = shell_exec_wrapper(command, cwd_tmp_path, shell);
    let streaming_cap = cap.saturating_sub(512);

    let run = run_captured(
        std::process::Command::new(shell)
            .arg("-l")
            .arg("-c")
            .arg(&wrapped)
            .current_dir(exec_cwd),
        streaming_cap,
        Duration::from_secs(SHELL_EXEC_TIMEOUT_SECS),
        cancel,
    );
    let run = match run {
        Ok(run) => run,
        Err(error) => {
            let _ = std::fs::remove_file(cwd_tmp_path);
            return Err(error).with_context(|| format!("shell exec failed ({})", shell));
        }
    };

    if let Ok(new_dir) = std::fs::read_to_string(cwd_tmp_path) {
        let new_dir = new_dir.trim().to_string();
        if !new_dir.is_empty() {
            *cwd = new_dir;
        }
    }
    let _ = std::fs::remove_file(cwd_tmp_path);

    let mut stdout_lines: Vec<&str> = run.stdout.lines().collect();
    stdout_lines.retain(|l| !l.starts_with("__KAKU_CWD__:"));
    let mut out = stdout_lines.join("\n");
    if run.stdout.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    if !run.stderr.is_empty() {
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str("[stderr] ");
        out.push_str(&run.stderr);
    }
    if run.total_bytes >= streaming_cap {
        out.push_str(&format!(
            "\n[truncated: first ~{} bytes shown ({} total). \
             For large output, use shell_bg + shell_poll to avoid waiting.]",
            streaming_cap, run.total_bytes
        ));
    }
    if run.canceled {
        out.push_str("\n[canceled by user before completion]");
    }
    if run.timed_out {
        out.push_str(&format!(
            "\n[killed: exceeded {}s timeout. For long-running commands \
             use shell_bg + shell_poll; for searching code use grep_search.]",
            SHELL_EXEC_TIMEOUT_SECS
        ));
    }
    if run.output_held && !run.canceled && !run.timed_out {
        out.push_str(
            "\n[the command returned but a process it started is still running; \
             its later output is not shown]",
        );
    }
    if let Some(s) = run.status {
        if !s.success() && !run.canceled && !run.timed_out {
            let code = s.code().unwrap_or(-1);
            out.push_str(&format!("\n[exit {}]", code));
        }
    }
    if out.trim().is_empty() {
        Ok("(no output)".into())
    } else {
        Ok(out)
    }
}

// Signature matches the rest of the tool dispatch table in mod.rs which all
// take `&mut String` even when individual tools only read; keeping it
// uniform makes the dispatcher symmetric.
#[allow(clippy::ptr_arg)]
pub(super) fn exec_shell_bg(args: &serde_json::Value, cwd: &mut String) -> Result<String> {
    let command = args["command"].as_str().context("missing command")?;
    let exec_cwd = args["cwd"]
        .as_str()
        .map(|p| resolve(p, cwd))
        .transpose()?
        .unwrap_or_else(|| PathBuf::from(cwd.as_str()));
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let mut child = std::process::Command::new(&shell)
        .arg("-l")
        .arg("-c")
        .arg(command)
        .current_dir(&exec_cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .process_group(0)
        .spawn()
        .with_context(|| format!("failed to spawn background command: {}", command))?;
    let pid = child.id();
    let output = Arc::new(Mutex::new(Vec::new()));
    let mut readers = Vec::new();
    let bg_cap = super::registry::budget_for("shell_bg", "default");
    let bg_bytes = Arc::new(AtomicUsize::new(0));
    if let Some(stdout) = child.stdout.take() {
        readers.push(pump_reader_capped(
            stdout,
            output.clone(),
            bg_bytes.clone(),
            bg_cap,
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(pump_reader_capped(
            stderr,
            output.clone(),
            bg_bytes.clone(),
            bg_cap,
        ));
    }
    bg_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            pid,
            BgProcess {
                child,
                output,
                readers,
            },
        );
    Ok(format!(
        "Background process started (pid {}). Use shell_poll to check status.",
        pid
    ))
}

pub(super) fn exec_shell_poll(
    args: &serde_json::Value,
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let pid = args["pid"].as_u64().context("missing pid")? as u32;
    let timeout_secs = args["timeout_secs"]
        .as_u64()
        .unwrap_or(0)
        .min(MAX_POLL_WAIT_SECS);

    let status_opt = {
        let mut registry = bg_registry().lock().unwrap_or_else(|e| e.into_inner());
        let proc = registry
            .get_mut(&pid)
            .ok_or_else(|| anyhow::anyhow!("no background process with pid {}", pid))?;
        proc.child.try_wait().ok().flatten()
    };

    let final_status = if timeout_secs == 0 || status_opt.is_some() {
        status_opt
    } else {
        let deadline = Instant::now() + Duration::from_secs(timeout_secs);
        loop {
            std::thread::sleep(Duration::from_millis(200));
            if cancel.load(Ordering::Relaxed) || Instant::now() >= deadline {
                break None;
            }
            let mut registry = bg_registry().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(proc) = registry.get_mut(&pid) {
                if let Ok(Some(s)) = proc.child.try_wait() {
                    break Some(s);
                }
            } else {
                break None;
            }
        }
    };

    // Read the output only now, so text printed during the wait is included.
    let final_snapshot = if final_status.is_some() {
        let finished = bg_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pid);
        finished
            .map(|proc| {
                wait_for_readers(&proc.readers, cancel);
                captured_text(&proc.output)
            })
            .unwrap_or_default()
    } else {
        bg_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .map(|proc| captured_text(&proc.output))
            .unwrap_or_default()
    };

    let (done_str, exit_str): (String, String) = match final_status {
        Some(s) => {
            let code = s.code().unwrap_or(-1);
            ("done".into(), format!("[exit {}]", code))
        }
        None => ("running".into(), String::new()),
    };

    if final_snapshot.is_empty() {
        Ok(format!("pid {}: {} {}", pid, done_str, exit_str))
    } else {
        Ok(format!(
            "pid {}: {} {}\n{}",
            pid, done_str, exit_str, final_snapshot
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHELLS: [&str; 2] = ["/bin/bash", "/bin/zsh"];

    fn run_in(dir: &Path, shell: &str, command: &str, cancel: &AtomicBool) -> (String, String) {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let mut cwd = dir.to_string_lossy().into_owned();
        let out = exec_in_shell(command, shell, dir, tmp.path(), &mut cwd, 16_384, cancel).unwrap();
        (out, cwd)
    }

    #[test]
    fn shell_exec_wrapper_uses_fish_syntax() {
        let wrapped =
            shell_exec_wrapper("false", Path::new("/tmp/kaku-cwd"), "/usr/local/bin/fish");

        assert_eq!(
            wrapped,
            "false\nset __kaku_rc $status; printf '%s' (pwd) > /tmp/kaku-cwd; exit $__kaku_rc"
        );
    }

    #[test]
    fn shell_exec_wrapper_keeps_posix_syntax_for_zsh_and_bash() {
        for shell in SHELLS {
            let wrapped = shell_exec_wrapper("false", Path::new("/tmp/kaku-cwd"), shell);

            assert_eq!(
                wrapped,
                "false\n__kaku_rc=$?; printf '%s' \"$(pwd)\" > /tmp/kaku-cwd; exit $__kaku_rc"
            );
        }
    }

    #[test]
    fn heredoc_and_trailing_comment_survive_the_wrapper() {
        for shell in SHELLS {
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir(dir.path().join("sub")).unwrap();
            let never = AtomicBool::new(false);
            run_in(
                dir.path(),
                shell,
                "cat > note.txt <<'EOF'\nhello\nEOF",
                &never,
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join("note.txt")).unwrap(),
                "hello\n",
                "{}",
                shell
            );

            let (out, cwd) = run_in(dir.path(), shell, "cd sub; false # check", &never);
            assert!(out.contains("[exit 1]"), "{}: {}", shell, out);
            assert!(cwd.ends_with("/sub"), "{}: {}", shell, cwd);
        }
    }

    #[test]
    fn background_child_does_not_hang_the_tool_or_get_killed() {
        let dir = tempfile::tempdir().unwrap();
        let start = Instant::now();
        let (out, _) = run_in(
            dir.path(),
            "/bin/bash",
            "echo before; sleep 30 & echo $! > pid",
            &AtomicBool::new(false),
        );
        assert!(start.elapsed() < Duration::from_secs(15));
        assert!(out.contains("before"), "{}", out);
        assert!(out.contains("still running"), "{}", out);
        let pid: i32 = std::fs::read_to_string(dir.path().join("pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0, "child must stay alive");
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }

    #[test]
    fn cancel_interrupts_a_running_command() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        let out = std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                cancel.store(true, Ordering::Relaxed);
            });
            run_in(dir.path(), "/bin/bash", "sleep 30", &cancel).0
        });
        assert!(start.elapsed() < Duration::from_secs(15));
        assert!(out.contains("canceled by user"), "{}", out);
    }

    #[test]
    fn multibyte_output_is_not_split_between_reads() {
        let dir = tempfile::tempdir().unwrap();
        let text = format!("a{}", "中".repeat(5000));
        std::fs::write(dir.path().join("f"), &text).unwrap();
        let (out, _) = run_in(dir.path(), "/bin/bash", "cat f", &AtomicBool::new(false));
        assert_eq!(out, text);
    }

    #[test]
    fn poll_returns_output_printed_during_the_wait() {
        let dir = tempfile::tempdir().unwrap();
        let mut cwd = dir.path().to_string_lossy().into_owned();
        let args = serde_json::json!({
            "command": "until [ -e go ]; do sleep 0.05; done; echo late; sleep 30"
        });
        let started = exec_shell_bg(&args, &mut cwd).unwrap();
        let pid: u32 = started
            .split("(pid ")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .unwrap()
            .parse()
            .unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let go = dir.path().join("go");
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            std::fs::write(go, "").unwrap();
        });
        let out = exec_shell_poll(
            &serde_json::json!({ "pid": pid, "timeout_secs": 4 }),
            &cancel,
        )
        .unwrap();
        release.join().unwrap();
        bg_registry().lock().unwrap().remove(&pid);
        assert!(out.contains("running"), "{}", out);
        assert!(out.contains("late"), "{}", out);
    }
}
