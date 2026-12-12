use crate::cli::resolve_relative_cwd;
use crate::cli::wait::list_with_retry;
use clap::{Parser, ValueHint};
use config::keyassignment::SpawnTabDomain;
use config::ConfigHandle;
use mux::pane::PaneId;
use mux::window::WindowId;
use portable_pty::cmdbuilder::CommandBuilder;
use std::ffi::OsString;
use std::path::Path;
use std::time::{Duration, Instant};
use wezterm_client::client::Client;
use wezterm_term::StableRowIndex;

// Each poll is a ListPanes round trip answered on the GUI main thread, and a
// handed-off login can run for minutes.
const HANDOFF_POLL_INTERVAL: Duration = Duration::from_millis(250);
// The `timeout(1)` convention, so a command that itself exits 2 is not read
// as a timeout.
const TIMEOUT_EXIT_CODE: i32 = 124;
const CANCELLED_EXIT_CODE: i32 = 130;

// Constant POSIX shell wrapper: user command arguments arrive strictly as
// positional parameters (`"$@"`), never interpolated into shell source text.
// Writes the command's exit status atomically to `$1` via `$2`, optionally
// holds the pane open (`$3 == 1`) until the caller captures the last N lines
// and closes it, then exits 0 so the tab closes cleanly under CloseOnCleanExit.
//
// Ctrl+C reaches the whole foreground process group. Without a handler the
// wrapper dies with the command, no exit status is written, and the pane is
// kept open as an unclean exit while the caller waits. A handler (not an
// ignore, which the command would inherit) lets the wrapper outlive it.
const HANDOFF_WRAPPER_SCRIPT: &str = concat!(
    r#"rc_file="$1"; rc_tmp="$2"; hold="$3"; shift 3; "#,
    r#"trap ':' INT; "$@"; rc=$?; trap - INT; "#,
    r#"printf '%d\n' "$rc" > "$rc_tmp" && mv -f "$rc_tmp" "$rc_file"; "#,
    r#"if [ "$hold" = "1" ]; then while :; do sleep 1; done; fi; "#,
    r#"exit 0"#,
);

#[derive(Debug, Parser, Clone)]
pub struct Handoff {
    /// Caller pane to return focus to after the command finishes.
    /// Defaults to WEZTERM_PANE when set.
    #[arg(long)]
    pane_id: Option<PaneId>,

    /// Target window for the new tab.
    /// Defaults to the window containing the caller pane.
    #[arg(long)]
    window_id: Option<WindowId>,

    /// Working directory for the new tab.
    /// Defaults to the current directory.
    #[arg(long, value_parser, value_hint = ValueHint::DirPath)]
    cwd: Option<OsString>,

    /// Optional title for the new tab.
    #[arg(long)]
    title: Option<String>,

    /// Open a shell tab and type the command without pressing Enter so the
    /// user can inspect it before running. Prints the new pane id and exits.
    #[arg(long, conflicts_with_all = &["lines", "timeout"])]
    type_only: bool,

    /// Print up to the last N non-empty lines of output from the handoff pane
    /// after the command exits. Omitted by default so passwords or secrets
    /// typed by the user are not read back into output.
    #[arg(long)]
    lines: Option<usize>,

    /// Give up after this duration (such as 90s or 15m), switch focus back to
    /// the caller pane, and exit with code 124.
    #[arg(long)]
    timeout: Option<humantime::Duration>,

    /// Keep focus on the new tab instead of returning to the caller pane.
    #[arg(long)]
    no_focus_back: bool,

    /// Command and arguments to hand off to the user.
    #[arg(value_parser, value_hint = ValueHint::CommandWithArguments, num_args = 1.., required = true)]
    prog: Vec<OsString>,
}

/// The text typed into the shell for `--type-only`. It is written as raw
/// keystrokes, so a line break or any other control character in it would
/// run the command (or edit the line) instead of leaving it for the user.
fn format_type_only_command(prog: &[OsString]) -> anyhow::Result<String> {
    let text = if prog.len() == 1 {
        prog[0].to_string_lossy().into_owned()
    } else {
        let parts: Vec<String> = prog
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        shell_words::join(parts)
    };
    anyhow::ensure!(
        !text.chars().any(char::is_control),
        "--type-only cannot type a command that contains line breaks or control characters"
    );
    Ok(text)
}

fn build_handoff_wrapper_command(
    rc_path: &Path,
    rc_tmp: &Path,
    hold_for_capture: bool,
    prog: &[OsString],
) -> CommandBuilder {
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.args(["-c", HANDOFF_WRAPPER_SCRIPT, "kaku-handoff"]);
    cmd.arg(rc_path.as_os_str());
    cmd.arg(rc_tmp.as_os_str());
    cmd.arg(if hold_for_capture { "1" } else { "0" });
    cmd.args(prog);
    cmd
}

fn read_exit_code(path: &Path) -> Option<i32> {
    let raw = std::fs::read_to_string(path).ok()?;
    raw.trim().parse::<i32>().ok()
}

fn tail_non_empty_lines(lines: &[String], count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let mut end = lines.len();
    while end > 0 && lines[end - 1].trim().is_empty() {
        end -= 1;
    }
    let start = end.saturating_sub(count);
    lines[start..end].to_vec()
}

async fn capture_last_lines(client: &Client, pane_id: PaneId, count: usize) -> Vec<String> {
    if count == 0 {
        return Vec::new();
    }
    let Ok(info) = client
        .get_dimensions(codec::GetPaneRenderableDimensions { pane_id })
        .await
    else {
        return Vec::new();
    };
    let bottom = info.dimensions.physical_top + info.dimensions.viewport_rows as StableRowIndex;
    // Fetch enough lines above bottom to cover trailing blank rows plus `count`.
    let window = (count as StableRowIndex)
        .saturating_add(info.dimensions.viewport_rows as StableRowIndex)
        .saturating_add(64);
    let start = (bottom - window).max(info.dimensions.scrollback_top);
    let Ok(resp) = client
        .get_lines(codec::GetLines {
            pane_id: pane_id.into(),
            lines: vec![start..bottom],
        })
        .await
    else {
        return Vec::new();
    };
    let raw_lines: Vec<String> = resp
        .lines
        .extract_data()
        .0
        .into_iter()
        .map(|(_, line)| line.as_str().into_owned())
        .collect();
    tail_non_empty_lines(&raw_lines, count)
}

async fn restore_caller_focus(client: &Client, caller_pane: Option<PaneId>, no_focus_back: bool) {
    if no_focus_back {
        return;
    }
    if let Some(pane_id) = caller_pane {
        let _ = client
            .set_focused_pane_id(codec::SetFocusedPane { pane_id })
            .await;
    }
}

impl Handoff {
    pub async fn run(self, client: Client, config: &ConfigHandle) -> anyhow::Result<()> {
        let caller_pane = self.pane_id.or_else(|| {
            std::env::var("WEZTERM_PANE")
                .ok()
                .and_then(|s| s.parse::<PaneId>().ok())
        });

        let window_id = match self.window_id {
            Some(w) => Some(w),
            None => match caller_pane {
                Some(pane_id) => {
                    let entries = list_with_retry(&client).await?;
                    entries
                        .into_iter()
                        .find(|(entry, _, _)| entry.pane_id == pane_id)
                        .map(|(entry, _, _)| entry.window_id)
                }
                None => None,
            },
        };

        let command_dir = match resolve_relative_cwd(self.cwd)? {
            Some(dir) => Some(dir),
            None => std::env::current_dir()
                .ok()
                .and_then(|p| p.to_str().map(str::to_string)),
        };

        let workspace = config
            .default_workspace
            .as_deref()
            .unwrap_or(mux::DEFAULT_WORKSPACE)
            .to_string();
        let size = config.initial_size(0, None);

        if self.type_only {
            let text = format_type_only_command(&self.prog)?;
            let spawned = client
                .spawn_v2(codec::SpawnV2 {
                    domain: SpawnTabDomain::DefaultDomain,
                    window_id,
                    command: None,
                    command_dir,
                    size,
                    workspace,
                })
                .await?;
            if let Some(title) = self.title {
                let _ = client
                    .set_tab_title(codec::TabTitleChanged {
                        tab_id: spawned.tab_id,
                        title,
                    })
                    .await;
            }
            client
                .write_to_pane(codec::WriteToPane {
                    pane_id: spawned.pane_id,
                    data: text.into_bytes(),
                })
                .await?;
            println!("{}", spawned.pane_id);
            return Ok(());
        }

        let temp_dir = tempfile::Builder::new().prefix("kaku-handoff-").tempdir()?;
        let rc_path = temp_dir.path().join("exit_code");
        let rc_tmp = temp_dir.path().join("exit_code.tmp");
        let capture_lines = self.lines.unwrap_or(0);
        let hold_for_capture = capture_lines > 0;
        let cmd = build_handoff_wrapper_command(&rc_path, &rc_tmp, hold_for_capture, &self.prog);

        let spawned = client
            .spawn_v2(codec::SpawnV2 {
                domain: SpawnTabDomain::DefaultDomain,
                window_id,
                command: Some(cmd),
                command_dir,
                size,
                workspace,
            })
            .await?;

        if let Some(title) = self.title {
            let _ = client
                .set_tab_title(codec::TabTitleChanged {
                    tab_id: spawned.tab_id,
                    title,
                })
                .await;
        }

        let deadline = self
            .timeout
            .map(|timeout| Instant::now() + Duration::from(timeout));

        loop {
            if let Some(exit_code) = read_exit_code(&rc_path) {
                if hold_for_capture {
                    let output = capture_last_lines(&client, spawned.pane_id, capture_lines).await;
                    for line in output {
                        println!("{}", line);
                    }
                    let _ = client
                        .kill_pane(codec::KillPane {
                            pane_id: spawned.pane_id,
                        })
                        .await;
                } else {
                    // Give the pane a brief moment to finish closing on its own
                    // before switching focus back to the caller pane.
                    let close_deadline = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < close_deadline {
                        let Ok(entries) = list_with_retry(&client).await else {
                            break;
                        };
                        if !entries
                            .iter()
                            .any(|(entry, _, _)| entry.pane_id == spawned.pane_id)
                        {
                            break;
                        }
                        smol::Timer::after(Duration::from_millis(50)).await;
                    }
                }
                restore_caller_focus(&client, caller_pane, self.no_focus_back).await;
                drop(temp_dir);
                if exit_code == 0 {
                    return Ok(());
                }
                std::process::exit(exit_code);
            }

            let entries = list_with_retry(&client).await?;
            let alive = entries
                .iter()
                .any(|(entry, _, _)| entry.pane_id == spawned.pane_id);
            if !alive {
                let final_code = read_exit_code(&rc_path);
                restore_caller_focus(&client, caller_pane, self.no_focus_back).await;
                drop(temp_dir);
                match final_code {
                    Some(0) => return Ok(()),
                    Some(code) => std::process::exit(code),
                    None => {
                        eprintln!(
                            "handoff pane {} closed before command exited",
                            spawned.pane_id
                        );
                        std::process::exit(CANCELLED_EXIT_CODE);
                    }
                }
            }

            if deadline.is_some_and(|d| Instant::now() >= d) {
                restore_caller_focus(&client, caller_pane, self.no_focus_back).await;
                drop(temp_dir);
                eprintln!(
                    "timed out waiting for handoff command in pane {}",
                    spawned.pane_id
                );
                std::process::exit(TIMEOUT_EXIT_CODE);
            }

            smol::Timer::after(HANDOFF_POLL_INTERVAL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_only_command_preserves_single_string_and_quotes_multi_arg() {
        assert_eq!(
            format_type_only_command(&[OsString::from("sudo make install")]).unwrap(),
            "sudo make install"
        );
        assert_eq!(
            format_type_only_command(&[
                OsString::from("git"),
                OsString::from("commit"),
                OsString::from("-m"),
                OsString::from("fix bug"),
            ])
            .unwrap(),
            "git commit -m 'fix bug'"
        );
    }

    #[test]
    fn type_only_refuses_text_that_would_press_enter() {
        for text in ["rm -rf build\n", "echo hi\rdate", "ls \u{3}"] {
            assert!(
                format_type_only_command(&[OsString::from(text)]).is_err(),
                "{:?}",
                text
            );
        }
        assert!(
            format_type_only_command(&[OsString::from("printf"), OsString::from("a\nb"),]).is_err()
        );
    }

    #[test]
    fn wrapper_survives_ctrl_c_and_records_the_interrupted_status() {
        use std::os::unix::process::CommandExt;

        let dir = tempfile::tempdir().unwrap();
        let rc_path = dir.path().join("exit_code");
        let rc_tmp = dir.path().join("exit_code.tmp");
        // The command signals its own process group, which is what the tty
        // does on Ctrl+C: wrapper and command both receive SIGINT.
        let cmd = build_handoff_wrapper_command(
            &rc_path,
            &rc_tmp,
            false,
            &[
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from("kill -INT 0; sleep 5"),
            ],
        );
        let argv = cmd.get_argv();
        let status = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            // A group of its own, so the signal stays away from the test runner.
            .process_group(0)
            .status()
            .unwrap();
        assert!(status.success(), "wrapper must exit 0, got {:?}", status);
        assert_eq!(read_exit_code(&rc_path), Some(130));
    }

    #[test]
    fn wrapper_script_passes_metacharacters_verbatim_and_records_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let rc_path = dir.path().join("exit_code");
        let rc_tmp = dir.path().join("exit_code.tmp");
        let cmd = build_handoff_wrapper_command(
            &rc_path,
            &rc_tmp,
            false,
            &[
                OsString::from("/bin/sh"),
                OsString::from("-c"),
                OsString::from(r#"printf '%s|%s\n' "$1" "$2"; exit 42"#),
                OsString::from("_"),
                OsString::from("$(uname)"),
                OsString::from("; id"),
            ],
        );
        let argv = cmd.get_argv();
        let out = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(out.status.success(), "wrapper itself must exit 0");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "$(uname)|; id\n");
        assert_eq!(read_exit_code(&rc_path), Some(42));
    }

    #[test]
    fn tail_non_empty_lines_drops_trailing_blanks_and_caps_count() {
        let lines: Vec<String> = ["one", "two", "", "three", "", "   "]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(tail_non_empty_lines(&lines, 2), vec!["", "three"]);
        assert_eq!(
            tail_non_empty_lines(&lines, 10),
            vec!["one", "two", "", "three"]
        );
        assert!(tail_non_empty_lines(&lines, 0).is_empty());
    }
}
