use super::confirm;
use crate::termwindow::TermWindowNotif;
use crate::TermWindow;
use mux::pane::PaneId;
use mux::tab::TabId;
use mux::termwiztermtab::TermWizTerminal;
use mux::window::WindowId;
use mux::Mux;
use termwiz::color::SrgbaTuple;
use window::WindowOps;

const MAX_LISTED_PROCESSES: usize = 5;

fn format_confirmation_message(base: &str, running_processes: &[String]) -> String {
    if running_processes.is_empty() {
        return base.to_string();
    }
    let shown = if running_processes.len() <= MAX_LISTED_PROCESSES {
        running_processes.join(", ")
    } else {
        let head = running_processes[..MAX_LISTED_PROCESSES].join(", ");
        let extra = running_processes.len() - MAX_LISTED_PROCESSES;
        format!("{head} (+{extra} more)")
    };
    format!("{base}\nRunning: {shown}")
}

pub fn confirm_close_pane(
    pane_id: PaneId,
    frame: SrgbaTuple,
    mut term: TermWizTerminal,
    _mux_window_id: WindowId,
    window: ::window::Window,
    running_processes: Vec<String>,
) -> anyhow::Result<()> {
    let message = format_confirmation_message(
        "Close this pane?\nThe running process in this pane will be terminated.",
        &running_processes,
    );
    if confirm::run_confirmation(&message, frame, &mut term)? {
        promise::spawn::spawn_into_main_thread(async move {
            let mux = Mux::get();
            // Resolve the pane's own tab rather than whichever tab is active
            // when the prompt is answered: switching tabs while the prompt is
            // up would otherwise aim kill_pane at a tab that never held this
            // pane, and the pane would silently survive the confirmation.
            let Some((_domain_id, _window_id, tab_id)) = mux.resolve_pane_id(pane_id) else {
                return;
            };
            let Some(tab) = mux.get_tab(tab_id) else {
                return;
            };
            tab.kill_pane(pane_id);
        })
        .detach();
    }
    TermWindow::schedule_cancel_overlay_for_pane(window, pane_id);

    Ok(())
}

pub fn confirm_close_tab(
    tab_id: TabId,
    frame: SrgbaTuple,
    mut term: TermWizTerminal,
    _mux_window_id: WindowId,
    window: ::window::Window,
    running_processes: Vec<String>,
) -> anyhow::Result<()> {
    let message = format_confirmation_message(
        "Close this tab?\nAll panes in this tab will be terminated.",
        &running_processes,
    );
    if confirm::run_confirmation(&message, frame, &mut term)? {
        // Record the cwd from here rather than at the call site: the user may
        // still cancel, and only this branch knows they did not. Without it,
        // every tab that needed a confirmation would be missing from
        // ReopenLastClosedTab.
        window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
            let mux = Mux::get();
            if let Some(tab) = mux.get_tab(tab_id) {
                term_window.record_closed_tab_cwd(&tab);
            }
            mux.remove_tab(tab_id);
        })));
    }
    TermWindow::schedule_cancel_overlay(window, tab_id, None);

    Ok(())
}

pub fn confirm_apply_update(
    frame: SrgbaTuple,
    mut term: TermWizTerminal,
    window: ::window::Window,
    tab_id: TabId,
    running_processes: Vec<String>,
) -> anyhow::Result<()> {
    let message = format_confirmation_message(
        "Update Kaku now?\nAll windows will close and running tasks will stop.",
        &running_processes,
    );
    if confirm::run_confirmation(&message, frame, &mut term)? {
        promise::spawn::spawn_into_main_thread(async move {
            crate::frontend::apply_update_now();
        })
        .detach();
    }
    TermWindow::schedule_cancel_overlay(window, tab_id, None);

    Ok(())
}

pub fn confirm_quit_program(
    frame: SrgbaTuple,
    mut term: TermWizTerminal,
    window: ::window::Window,
    tab_id: TabId,
    running_processes: Vec<String>,
    was_closed: Option<mux::window::WindowId>,
) -> anyhow::Result<()> {
    let message = format_confirmation_message(
        "Quit Kaku?\nAll open tabs and panes will be closed.",
        &running_processes,
    );
    if confirm::run_confirmation(&message, frame, &mut term)? {
        promise::spawn::spawn_into_main_thread(async move {
            if let Some(id) = was_closed {
                crate::session_restore::mark_window_logically_closed(id);
                crate::session_restore::mark_dirty();
            }
            #[cfg(target_os = "macos")]
            {
                ::window::request_terminate(::window::QuitOrigin::ConfirmQuitOverlay);
            }
        })
        .detach();
    }
    TermWindow::schedule_cancel_overlay(window, tab_id, None);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::format_confirmation_message;

    #[test]
    fn confirmation_message_lists_running_processes_and_truncates_long_lists() {
        assert_eq!(format_confirmation_message("Quit Kaku?", &[]), "Quit Kaku?");
        assert_eq!(
            format_confirmation_message("Quit Kaku?", &["claude".to_string(), "node".to_string()],),
            "Quit Kaku?\nRunning: claude, node"
        );
        let many: Vec<String> = ["a", "b", "c", "d", "e", "f", "g"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            format_confirmation_message("Quit Kaku?", &many),
            "Quit Kaku?\nRunning: a, b, c, d, e (+2 more)"
        );
    }
}
