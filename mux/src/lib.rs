#![allow(clippy::bind_instead_of_map)]
#![allow(clippy::box_collection)]
#![allow(clippy::boxed_local)]
#![allow(clippy::empty_line_after_doc_comments)]
#![allow(clippy::io_other_error)]
#![allow(clippy::iter_kv_map)]
#![allow(clippy::let_unit_value)]
#![allow(clippy::map_entry)]
#![allow(clippy::manual_flatten)]
#![allow(clippy::manual_map)]
#![allow(clippy::match_like_matches_macro)]
#![allow(clippy::map_clone)]
#![allow(clippy::needless_borrow)]
#![allow(clippy::needless_borrows_for_generic_args)]
#![allow(clippy::needless_borrowed_reference)]
#![allow(clippy::needless_return)]
#![allow(clippy::new_without_default)]
#![allow(clippy::neg_multiply)]
#![allow(clippy::nonminimal_bool)]
#![allow(clippy::option_map_unit_fn)]
#![allow(clippy::option_as_ref_deref)]
#![allow(clippy::redundant_field_names)]
#![allow(clippy::redundant_guards)]
#![allow(clippy::redundant_pattern)]
#![allow(clippy::redundant_pattern_matching)]
#![allow(clippy::result_large_err)]
#![allow(clippy::search_is_some)]
#![allow(clippy::single_match)]
#![allow(clippy::single_char_add_str)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::type_complexity)]
#![allow(clippy::unnecessary_cast)]
#![allow(clippy::unnecessary_get_then_check)]
#![allow(clippy::unnecessary_lazy_evaluations)]
#![allow(clippy::useless_format)]
#![allow(clippy::useless_conversion)]
#![allow(clippy::wildcard_in_or_patterns)]
#![allow(clippy::borrow_deref_ref)]
#![allow(clippy::clone_on_copy)]
#![allow(clippy::collapsible_else_if)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::derivable_impls)]
#![allow(clippy::explicit_auto_deref)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::from_over_into)]
#![allow(clippy::get_first)]
#![allow(clippy::iter_nth)]
#![allow(clippy::never_loop)]

use crate::client::{ClientId, ClientInfo};
use crate::pane::{CachePolicy, Pane, PaneId, PaneReader};
use crate::pane_encoding::{decode_bytes_to_string, PaneOutputDecoder};
use crate::ssh_agent::AgentProxy;
use crate::tab::{SplitRequest, Tab, TabId};
use crate::window::{Window, WindowId};
use anyhow::{anyhow, Context, Error};
use config::keyassignment::{PaneEncoding, SpawnTabDomain};
use config::{configuration, ExitBehavior, GuiPosition};
use domain::{Domain, DomainId, DomainState, SplitSource};
use filedescriptor::{
    poll, pollfd, socketpair, AsRawSocketDescriptor, FileDescriptor, POLLHUP, POLLIN,
};
#[cfg(unix)]
use libc::{c_int, EBADF, EIO, SOL_SOCKET, SO_RCVBUF, SO_SNDBUF};
use log::error;
use metrics::histogram;
use parking_lot::{
    MappedRwLockReadGuard, MappedRwLockWriteGuard, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use percent_encoding::percent_decode_str;
use portable_pty::{CommandBuilder, PtySize};
use std::collections::{HashMap, HashSet};
use std::convert::TryInto;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread;
use std::time::{Duration, Instant};
use termwiz::escape::csi::{DecPrivateMode, DecPrivateModeCode, Device, Mode};
use termwiz::escape::osc::{ITermProprietary, OperatingSystemCommand};
use termwiz::escape::{Action, CSI};
use wezterm_term::{Clipboard, ClipboardSelection, DownloadHandler, TerminalSize};

pub mod activity;
pub mod client;
pub mod connui;
pub mod domain;
pub mod localpane;
pub mod pane;
pub mod pane_encoding;
pub mod program_resume;
pub mod renderable;
pub mod ssh;
pub mod ssh_agent;
pub mod tab;
pub mod termwiztermtab;
pub mod tmux;
pub mod tmux_commands;
mod tmux_pty;
pub mod window;

use crate::activity::Activity;

pub const DEFAULT_WORKSPACE: &str = "default";

#[derive(Clone, Debug)]
pub enum MuxNotification {
    PaneOutput(PaneId),
    PaneAdded(PaneId),
    PaneRemoved(PaneId),
    PaneProgramResumeChanged(PaneId),
    PaneProgramTitleChanged {
        window_id: WindowId,
        tab_id: TabId,
        pane_id: PaneId,
    },
    WindowCreated(WindowId),
    WindowRemoved(WindowId),
    WindowInvalidated(WindowId),
    WindowWorkspaceChanged(WindowId),
    ActiveWorkspaceChanged(Arc<ClientId>),
    Alert {
        pane_id: PaneId,
        alert: wezterm_term::Alert,
    },
    Empty,
    AssignClipboard {
        pane_id: PaneId,
        selection: ClipboardSelection,
        clipboard: Option<Arc<str>>,
    },
    SaveToDownloads {
        name: Option<String>,
        data: Arc<Vec<u8>>,
    },
    TabAddedToWindow {
        tab_id: TabId,
        window_id: WindowId,
    },
    PaneFocused(PaneId),
    TabResized(TabId),
    TabTitleChanged {
        tab_id: TabId,
        title: String,
    },
    WindowTitleChanged {
        window_id: WindowId,
        title: String,
    },
    WorkspaceRenamed {
        old_workspace: String,
        new_workspace: String,
    },
}

static SUB_ID: AtomicUsize = AtomicUsize::new(0);

pub struct Mux {
    tabs: RwLock<HashMap<TabId, Arc<Tab>>>,
    panes: RwLock<HashMap<PaneId, Arc<dyn Pane>>>,
    windows: RwLock<HashMap<WindowId, Window>>,
    default_domain: RwLock<Option<Arc<dyn Domain>>>,
    domains: RwLock<HashMap<DomainId, Arc<dyn Domain>>>,
    domains_by_name: RwLock<HashMap<String, Arc<dyn Domain>>>,
    subscribers: RwLock<HashMap<usize, Arc<dyn Fn(&MuxNotification) -> bool + Send + Sync>>>,
    banner: RwLock<Option<String>>,
    clients: RwLock<HashMap<ClientId, ClientInfo>>,
    identity: RwLock<Option<Arc<ClientId>>>,
    num_panes_by_workspace: RwLock<HashMap<String, usize>>,
    main_thread_id: std::thread::ThreadId,
    agent: Option<AgentProxy>,
    /// Dead flags for pane reader threads, used to signal thread termination
    pane_dead_flags: RwLock<HashMap<PaneId, Arc<AtomicBool>>>,
}

// Reduced from 1MB to 256KB to lower per-pane memory overhead.
// This affects read buffer and socketpair kernel buffers.
const BUFSIZE: usize = 256 * 1024;

/// Minimum spacing between `PaneOutput` notifications from a single parse
/// thread. When a pane is flooding output (e.g. `yes`), every parsed batch
/// would otherwise hop through `spawn_into_main_thread` and saturate the
/// runloop with repaint wakeups, starving key-event dispatch on sibling
/// panes. Throttling to one notification per pane keeps the main thread
/// responsive while still letting the 8ms paint coalescer downstream
/// see a steady stream of updates.
const PANE_OUTPUT_NOTIFY_THROTTLE: Duration = Duration::from_millis(8);

/// Window after interactive keyboard input during which small PTY output
/// bursts bypass coalescing and throttle delays so single-keystroke echo
/// lands on the very next display frame.
const INTERACTIVE_ECHO_WINDOW: Duration = Duration::from_millis(25);
const INTERACTIVE_ECHO_MAX_BYTES: usize = 512;

static INTERACTIVE_CLOCK_ORIGIN: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
static LAST_INTERACTIVE_INPUT_US: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn interactive_clock_us() -> u64 {
    let origin = INTERACTIVE_CLOCK_ORIGIN.get_or_init(Instant::now);
    // Offset by 1 so 0 remains the sentinel for "no input observed yet".
    (origin.elapsed().as_micros() as u64).saturating_add(1)
}

/// Record that interactive user input was just dispatched to a pane.
pub fn note_interactive_input() {
    LAST_INTERACTIVE_INPUT_US.store(interactive_clock_us(), Ordering::Release);
}

/// Returns true if interactive user input occurred within `window`.
pub fn interactive_input_is_recent(window: Duration) -> bool {
    let last = LAST_INTERACTIVE_INPUT_US.load(Ordering::Acquire);
    if last == 0 {
        return false;
    }
    interactive_clock_us().saturating_sub(last) <= window.as_micros() as u64
}

/// Per-parse-thread throttle state for `PaneOutput` notifications.
#[derive(Default)]
struct PaneOutputNotifyState {
    last_fire: Option<Instant>,
    pending: bool,
}

impl PaneOutputNotifyState {
    /// Fire a `PaneOutput` notification immediately, bypassing throttle.
    /// Used on the interactive echo fast-path so typed characters do not
    /// wait behind the burst throttle window.
    fn notify_immediate(&mut self, pane_id: PaneId) {
        self.last_fire = Some(Instant::now());
        self.pending = false;
        Mux::notify_from_any_thread(MuxNotification::PaneOutput(pane_id));
    }
    /// Fire a `PaneOutput` notification immediately if at least
    /// `PANE_OUTPUT_NOTIFY_THROTTLE` has elapsed since the previous fire,
    /// otherwise mark a deferred fire to be flushed later.
    fn maybe_notify(&mut self, pane_id: PaneId) {
        let now = Instant::now();
        let should_fire = self
            .last_fire
            .map(|t| now.duration_since(t) >= PANE_OUTPUT_NOTIFY_THROTTLE)
            .unwrap_or(true);
        if should_fire {
            self.last_fire = Some(now);
            self.pending = false;
            Mux::notify_from_any_thread(MuxNotification::PaneOutput(pane_id));
        } else {
            self.pending = true;
        }
    }

    /// Flush any deferred notification unconditionally. Used on parse-loop
    /// exit and at drain points so the final frame after a burst is never
    /// lost.
    fn flush(&mut self, pane_id: PaneId) {
        if self.pending {
            self.pending = false;
            self.last_fire = Some(Instant::now());
            Mux::notify_from_any_thread(MuxNotification::PaneOutput(pane_id));
        }
    }

    /// Duration to wait before the next fire is due, or zero if fire is due
    /// now. Used to shorten the parse-loop poll timeout while a deferred
    /// notification is pending.
    fn time_until_due(&self) -> Option<Duration> {
        if !self.pending {
            return None;
        }
        let last = self.last_fire?;
        let elapsed = last.elapsed();
        if elapsed >= PANE_OUTPUT_NOTIFY_THROTTLE {
            Some(Duration::ZERO)
        } else {
            Some(PANE_OUTPUT_NOTIFY_THROTTLE - elapsed)
        }
    }
}

#[derive(Default)]
struct SynchronizedOutputState {
    active: bool,
    last_activity: Option<Instant>,
}

impl SynchronizedOutputState {
    fn begin(&mut self, now: Instant) {
        self.active = true;
        self.last_activity = Some(now);
    }

    fn end(&mut self) {
        self.active = false;
        self.last_activity = None;
    }

    fn note_activity(&mut self, now: Instant) {
        if self.active {
            self.last_activity = Some(now);
        }
    }

    fn time_until_due(
        &self,
        now: Instant,
        timeout_ms: u64,
        has_buffered_actions: bool,
    ) -> Option<Duration> {
        if !self.active || timeout_ms == 0 || !has_buffered_actions {
            return None;
        }
        let last_activity = self.last_activity?;
        let timeout = Duration::from_millis(timeout_ms);
        Some(timeout.saturating_sub(now.duration_since(last_activity)))
    }

    fn is_due(&self, now: Instant, timeout_ms: u64, has_buffered_actions: bool) -> bool {
        self.time_until_due(now, timeout_ms, has_buffered_actions)
            .is_some_and(|remaining| remaining.is_zero())
    }
}

/// This function applies parsed actions to the pane. The caller is
/// responsible for subsequently notifying mux subscribers via the
/// throttled `PaneOutputNotifyState::maybe_notify` path.
fn send_actions_to_mux(
    pane: &Weak<dyn Pane>,
    pane_id: PaneId,
    dead: &Arc<AtomicBool>,
    actions: Vec<Action>,
) {
    let start = Instant::now();
    match pane.upgrade() {
        Some(pane) => {
            pane.perform_actions(actions);
            histogram!("send_actions_to_mux.perform_actions.latency").record(start.elapsed());
        }
        None => {
            // Pane was removed from the mux. Before giving up, rescue any
            // SetUserVar actions that carry critical signals (e.g. config
            // reload from config TUI). These can't go through
            // pane.perform_actions() because the pane is gone, but the
            // notification subscribers (TermWindow) still need them.
            rescue_user_var_actions(pane_id, &actions);
            dead.store(true, Ordering::Release);
        }
    }
    histogram!("send_actions_to_mux.rate").record(1.);
}

/// Extract SetUserVar actions from a batch of terminal actions and post them
/// directly to the Mux notification system, bypassing the (now-dead) pane.
/// This prevents config reload signals from being silently dropped when the
/// config TUI process exits before its OSC 1337 output is fully processed.
fn rescue_user_var_actions(pane_id: PaneId, actions: &[Action]) {
    for action in actions {
        if let Action::OperatingSystemCommand(osc) = action {
            if let OperatingSystemCommand::ITermProprietary(ITermProprietary::SetUserVar {
                name,
                value,
            }) = osc.as_ref()
            {
                log::debug!(
                    "rescue_user_var_actions: rescued SetUserVar {} from dead pane {}",
                    name,
                    pane_id
                );
                Mux::notify_from_any_thread(MuxNotification::Alert {
                    pane_id,
                    alert: wezterm_term::Alert::SetUserVar {
                        name: name.clone(),
                        value: value.clone(),
                    },
                });
            }
        }
    }
}

fn parse_buffered_data(
    pane: Weak<dyn Pane>,
    pane_id: PaneId,
    dead: &Arc<AtomicBool>,
    mut rx: FileDescriptor,
) {
    let mut buf = vec![0; configuration().mux_output_parser_buffer_size];
    let mut parser = termwiz::escape::parser::Parser::new();
    let mut actions = vec![];
    let mut synchronized_output = SynchronizedOutputState::default();
    let mut action_size = 0;
    let mut delay = Duration::from_millis(configuration().mux_output_parser_coalesce_delay_ms);
    let mut deadline = None;
    let mut notify_state = PaneOutputNotifyState::default();

    loop {
        // Check dead flag at the start of each iteration.
        // When set, drain any remaining buffered data before exiting so
        // that critical signals (e.g. config reload from config TUI) are
        // not lost to a race with pane cleanup.
        if dead.load(Ordering::Acquire) {
            log::trace!("parse_buffered_data: dead flag set, draining remaining data");
            drain_socketpair(
                &mut rx,
                &mut buf,
                &mut parser,
                &mut actions,
                &pane,
                pane_id,
                dead,
            );
            break;
        }

        // Use poll with 200ms timeout to balance CPU overhead and close
        // responsiveness. When we owe a deferred PaneOutput notification,
        // shorten the timeout so the final frame after a burst is flushed
        // within the throttle window.
        let mut pfd = [pollfd {
            fd: rx.as_socket_descriptor(),
            events: POLLIN,
            revents: 0,
        }];
        let base_timeout = Duration::from_millis(200);
        // Clamp to 1 ms floor so a remaining of Duration::ZERO never puts
        // poll into non-blocking mode and burns a tight spin iteration.
        let config = configuration();
        let sync_remaining = synchronized_output.time_until_due(
            Instant::now(),
            config.mux_synchronized_output_timeout_ms,
            !actions.is_empty(),
        );
        let poll_timeout = [notify_state.time_until_due(), sync_remaining]
            .iter()
            .flatten()
            .copied()
            .fold(base_timeout, |timeout, remaining| {
                timeout.min(remaining.max(Duration::from_millis(1)))
            });
        match poll(&mut pfd, Some(poll_timeout)) {
            Ok(0) => {
                // Keep an actively arriving synchronized frame atomic even
                // when a slow SSH link makes its total duration exceed the
                // timeout. Only release the frame after actual inactivity.
                notify_state.flush(pane_id);
                if synchronized_output.is_due(
                    Instant::now(),
                    config.mux_synchronized_output_timeout_ms,
                    !actions.is_empty(),
                ) {
                    send_actions_to_mux(&pane, pane_id, &dead, std::mem::take(&mut actions));
                    notify_state.maybe_notify(pane_id);
                    action_size = 0;
                }
                continue;
            }
            Ok(_) if pfd[0].revents & POLLIN == 0 => {
                // No data available (POLLHUP, POLLERR, etc.)
                break;
            }
            Err(_) => {
                break;
            }
            Ok(_) => {
                // Data available, proceed to read
            }
        }

        match rx.read(&mut buf) {
            Ok(size) if size == 0 => {
                dead.store(true, Ordering::Release);
                break;
            }
            Err(_) => {
                dead.store(true, Ordering::Release);
                break;
            }
            Ok(size) => {
                parser.parse(&buf[0..size], |action| {
                    let mut flush = false;
                    match &action {
                        Action::CSI(CSI::Mode(Mode::SetDecPrivateMode(DecPrivateMode::Code(
                            DecPrivateModeCode::SynchronizedOutput,
                        )))) => {
                            synchronized_output.begin(Instant::now());

                            // Flush prior actions
                            if !actions.is_empty() {
                                send_actions_to_mux(
                                    &pane,
                                    pane_id,
                                    &dead,
                                    std::mem::take(&mut actions),
                                );
                                notify_state.maybe_notify(pane_id);
                                action_size = 0;
                            }
                        }
                        Action::CSI(CSI::Mode(Mode::ResetDecPrivateMode(
                            DecPrivateMode::Code(DecPrivateModeCode::SynchronizedOutput),
                        ))) => {
                            synchronized_output.end();
                            flush = true;
                        }
                        Action::CSI(CSI::Mode(Mode::QueryDecPrivateMode(
                            DecPrivateMode::Code(DecPrivateModeCode::SynchronizedOutput),
                        ))) => {
                            // Flush immediately so TerminalState answers DECRQM 2026
                            // even while a synchronized frame is open.
                            flush = true;
                        }
                        Action::CSI(CSI::Device(dev)) if matches!(**dev, Device::SoftReset) => {
                            synchronized_output.end();
                            flush = true;
                        }
                        _ => {}
                    };
                    action.append_to(&mut actions);

                    if flush && !actions.is_empty() {
                        send_actions_to_mux(&pane, pane_id, &dead, std::mem::take(&mut actions));
                        notify_state.maybe_notify(pane_id);
                        action_size = 0;
                    }
                });
                action_size += size;
                synchronized_output.note_activity(Instant::now());
                // Keep a hard 1MB cap even while output is active so a producer
                // cannot grow the synchronized frame without bound.
                if synchronized_output.active && !actions.is_empty() {
                    let size_exceeded = action_size > 1_048_576;
                    if size_exceeded {
                        send_actions_to_mux(&pane, pane_id, &dead, std::mem::take(&mut actions));
                        notify_state.maybe_notify(pane_id);
                        action_size = 0;
                    }
                }
                if !actions.is_empty() && !synchronized_output.active {
                    let interactive_echo = action_size < INTERACTIVE_ECHO_MAX_BYTES
                        && interactive_input_is_recent(INTERACTIVE_ECHO_WINDOW);
                    // If we haven't accumulated too much data,
                    // pause for a short while to increase the chances
                    // that we coalesce a full "frame" from an unoptimized
                    // TUI program. Skip that wait on small interactive echo
                    // right after a keystroke so typing feels instantaneous.
                    if !interactive_echo && action_size < buf.len() {
                        let poll_delay = match deadline {
                            None => {
                                deadline.replace(Instant::now() + delay);
                                Some(delay)
                            }
                            Some(target) => target.checked_duration_since(Instant::now()),
                        };
                        if poll_delay.is_some() {
                            let mut pfd = [pollfd {
                                fd: rx.as_socket_descriptor(),
                                events: POLLIN,
                                revents: 0,
                            }];
                            if let Ok(1) = poll(&mut pfd, poll_delay) {
                                // We can read now without blocking, so accumulate
                                // more data into actions
                                continue;
                            }

                            // Not readable in time: let the data we have flow into
                            // the terminal model
                        }
                    }

                    send_actions_to_mux(&pane, pane_id, &dead, std::mem::take(&mut actions));
                    if interactive_echo {
                        notify_state.notify_immediate(pane_id);
                    } else {
                        notify_state.maybe_notify(pane_id);
                    }
                    deadline = None;
                    action_size = 0;
                }

                let config = configuration();
                buf.resize(config.mux_output_parser_buffer_size, 0);
                delay = Duration::from_millis(config.mux_output_parser_coalesce_delay_ms);
            }
        }
    }

    // Don't forget to send anything that we might have buffered
    // to be displayed before we return from here; this is important
    // for very short lived commands so that we don't forget to
    // display what they displayed.
    if !actions.is_empty() {
        send_actions_to_mux(&pane, pane_id, &dead, std::mem::take(&mut actions));
        notify_state.maybe_notify(pane_id);
    }
    // Force any deferred notification to fire before we tear down, so the
    // final rendered state is never stuck in a suppressed slot.
    notify_state.flush(pane_id);
}

/// Non-blocking drain of any remaining data in the socketpair buffer.
/// Called when the dead flag is set, to rescue critical signals that might
/// still be in the pipe (e.g. OSC 1337 SetUserVar from config TUI).
fn drain_socketpair(
    rx: &mut FileDescriptor,
    buf: &mut [u8],
    parser: &mut termwiz::escape::parser::Parser,
    actions: &mut Vec<Action>,
    pane: &Weak<dyn Pane>,
    pane_id: PaneId,
    dead: &Arc<AtomicBool>,
) {
    loop {
        let mut pfd = [pollfd {
            fd: rx.as_socket_descriptor(),
            events: POLLIN,
            revents: 0,
        }];
        // Non-blocking poll: only read what's already buffered
        match poll(&mut pfd, Some(Duration::ZERO)) {
            Ok(_) if pfd[0].revents & POLLIN != 0 => match rx.read(buf) {
                Ok(0) | Err(_) => break,
                Ok(size) => {
                    parser.parse(&buf[..size], |action| {
                        action.append_to(actions);
                    });
                }
            },
            _ => break,
        }
    }
    if !actions.is_empty() {
        send_actions_to_mux(pane, pane_id, dead, std::mem::take(actions));
        Mux::notify_from_any_thread(MuxNotification::PaneOutput(pane_id));
    }
}

fn set_socket_buffer(fd: &mut FileDescriptor, option: i32, size: usize) -> anyhow::Result<()> {
    let size = size as c_int;
    let socklen = std::mem::size_of_val(&size);
    unsafe {
        let res = libc::setsockopt(
            fd.as_socket_descriptor(),
            SOL_SOCKET,
            option,
            &size as *const c_int as *const _,
            socklen as _,
        );
        if res == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error()).context("setsockopt")
        }
    }
}

fn allocate_socketpair() -> anyhow::Result<(FileDescriptor, FileDescriptor)> {
    let (mut tx, mut rx) = socketpair().context("socketpair")?;
    set_socket_buffer(&mut tx, SO_SNDBUF, BUFSIZE)
        .context("SO_SNDBUF")
        .ok();
    set_socket_buffer(&mut rx, SO_RCVBUF, BUFSIZE)
        .context("SO_RCVBUF")
        .ok();
    Ok((tx, rx))
}

/// This function is run in a separate thread; its purpose is to perform
/// blocking reads from the pty (non-blocking reads are not portable to
/// all platforms and pty/tty types), parse the escape sequences and
/// relay the actions to the mux thread to apply them to the pane.
fn read_from_pane_pty(
    pane: Weak<dyn Pane>,
    banner: Option<String>,
    pane_reader: PaneReader,
    dead: Arc<AtomicBool>,
) {
    let mut reader = pane_reader.reader;
    #[cfg(unix)]
    let reader_fd = pane_reader.fd;

    let mut buf = vec![0; BUFSIZE];
    let mut decoder = PaneOutputDecoder::default();

    let (pane_id, exit_behavior) = match pane.upgrade() {
        Some(pane) => (pane.pane_id(), pane.exit_behavior()),
        None => return,
    };

    let (mut tx, rx) = match allocate_socketpair() {
        Ok(pair) => pair,
        Err(err) => {
            log::error!("read_from_pane_pty: Unable to allocate a socketpair: {err:#}");
            localpane::emit_output_for_pane(
                pane_id,
                &format!(
                    "⚠️  wezterm: read_from_pane_pty: \
                    Unable to allocate a socketpair: {err:#}"
                ),
            );
            return;
        }
    };

    let parse_pane = pane.clone();
    let parse_handle = std::thread::spawn({
        let dead = Arc::clone(&dead);
        move || parse_buffered_data(parse_pane, pane_id, &dead, rx)
    });

    if let Some(banner) = banner {
        if let Err(err) = tx.write_all(banner.as_bytes()) {
            log::warn!("failed to write startup banner to pane parser: {err:#}");
        }
    }

    // Poll timeout in milliseconds. Using 200ms as a balance between
    // responsiveness when closing panes and CPU overhead.
    const POLL_TIMEOUT_MS: u64 = 200;

    // Tracks whether the pty fd became unrecoverable (EBADF/EIO). Used after
    // the loop to force-close the pane instead of obeying exit_behavior, since
    // a broken pty leaves the pane completely non-functional.
    let mut pty_fatal = false;

    loop {
        if dead.load(Ordering::Acquire) {
            log::trace!("read_pty: dead flag set for pane {}", pane_id);
            break;
        }

        // On Unix, poll before read to avoid blocking indefinitely.
        // This allows the dead flag check to happen even if no data arrives.
        // Note: Non-Unix platforms will block on read(); acceptable for macOS-only Kaku.
        #[cfg(unix)]
        if let Some(fd) = reader_fd {
            let mut pfd = [pollfd {
                fd,
                events: POLLIN,
                revents: 0,
            }];
            match poll(&mut pfd, Some(Duration::from_millis(POLL_TIMEOUT_MS))) {
                Ok(0) => continue, // Timeout, check dead flag
                Ok(_) if pfd[0].revents & POLLIN != 0 => {
                    // Data available (possibly with POLLHUP), read it first
                }
                Ok(_) if pfd[0].revents & POLLHUP != 0 => {
                    log::trace!("read_pty POLLHUP: pane_id {}", pane_id);
                    break;
                }
                Err(e) => {
                    error!("read_pty poll failed: pane {} {:?}", pane_id, e);
                    // EBADF/EIO means the pty fd was invalidated (e.g. after macOS
                    // sleep/wake). The pane is unrecoverable; show a visible message.
                    if let filedescriptor::Error::Io(ref io_err) = e {
                        if matches!(io_err.raw_os_error(), Some(EBADF) | Some(EIO)) {
                            let _ = tx.write_all(b"\r\n[pty disconnected]\r\n");
                            pty_fatal = true;
                        }
                    }
                    break;
                }
                Ok(_) => continue, // No data and no hangup, check dead flag
            }
        }

        match reader.read(&mut buf) {
            Ok(size) if size == 0 => {
                log::trace!("read_pty EOF: pane_id {}", pane_id);
                break;
            }
            Err(err) => {
                error!("read_pty failed: pane {} {:?}", pane_id, err);
                // EBADF/EIO means the pty fd is gone; show a message and force-close.
                #[cfg(unix)]
                if matches!(err.raw_os_error(), Some(EBADF) | Some(EIO)) {
                    let _ = tx.write_all(b"\r\n[pty disconnected]\r\n");
                    pty_fatal = true;
                }
                break;
            }
            Ok(size) => {
                histogram!("read_from_pane_pty.bytes.rate").record(size as f64);
                log::trace!("read_pty pane {pane_id} read {size} bytes");
                let decoded = if let Some(pane) = pane.upgrade() {
                    decoder.decode(pane.get_encoding(), &buf[..size])
                } else {
                    buf[..size].to_vec()
                };
                if let Err(err) = tx.write_all(&decoded) {
                    error!(
                        "read_pty failed to write to parser: pane {} {:?}",
                        pane_id, err
                    );
                    break;
                }
            }
        }
    }

    if pty_fatal {
        // The pty fd is gone (EBADF/EIO): no output can arrive, no input can be sent.
        // Force-remove the pane regardless of exit_behavior - holding a completely
        // non-functional pane open indefinitely is worse than closing it.
        promise::spawn::spawn_into_main_thread(async move {
            let mux = Mux::get();
            log::warn!(
                "read_pty: pty disconnected for pane {}, force-removing pane",
                pane_id
            );
            mux.remove_pane(pane_id);
        })
        .detach();
    } else {
        match exit_behavior.unwrap_or_else(|| configuration().exit_behavior) {
            ExitBehavior::Hold | ExitBehavior::CloseOnCleanExit => {
                // We don't know if we can unilaterally close
                // this pane right now, so don't!
                promise::spawn::spawn_into_main_thread(async move {
                    let mux = Mux::get();
                    log::trace!("checking for dead windows after EOF on pane {}", pane_id);
                    mux.prune_dead_windows();
                })
                .detach();
            }
            ExitBehavior::Close => {
                promise::spawn::spawn_into_main_thread(async move {
                    let mux = Mux::get();
                    mux.remove_pane(pane_id);
                })
                .detach();
            }
        }
    }

    dead.store(true, Ordering::Release);

    // Close the write end to signal EOF to parse thread, then wait for it
    drop(tx);
    if let Err(e) = parse_handle.join() {
        log::warn!("parse_buffered_data thread panicked: {:?}", e);
    }
}

lazy_static::lazy_static! {
    static ref MUX: Mutex<Option<Arc<Mux>>> = Mutex::new(None);
}

pub struct MuxWindowBuilder {
    window_id: WindowId,
    activity: Option<Activity>,
    notified: bool,
}

impl MuxWindowBuilder {
    fn notify(&mut self) {
        if self.notified {
            return;
        }
        self.notified = true;
        let activity = self.activity.take().unwrap();
        let window_id = self.window_id;
        let mux = Mux::get();
        if mux.is_main_thread() {
            // If we're already on the mux thread, just send the notification
            // immediately.
            // This is super important for Wayland; if we push it to the
            // spawn queue below then the extra milliseconds of delay
            // causes it to get confused and shutdown the connection!?
            mux.notify(MuxNotification::WindowCreated(window_id));
        } else {
            promise::spawn::spawn_into_main_thread(async move {
                if let Some(mux) = Mux::try_get() {
                    mux.notify(MuxNotification::WindowCreated(window_id));
                    drop(activity);
                }
            })
            .detach();
        }
    }

    pub fn cancel(mut self) {
        self.notified = true;
        self.activity.take();
        let mux = Mux::get();
        mux.kill_window(self.window_id);
    }
}

impl Drop for MuxWindowBuilder {
    fn drop(&mut self) {
        self.notify();
    }
}

impl std::ops::Deref for MuxWindowBuilder {
    type Target = WindowId;

    fn deref(&self) -> &WindowId {
        &self.window_id
    }
}

impl Mux {
    pub fn new(default_domain: Option<Arc<dyn Domain>>) -> Self {
        let mut domains = HashMap::new();
        let mut domains_by_name = HashMap::new();
        if let Some(default_domain) = default_domain.as_ref() {
            domains.insert(default_domain.domain_id(), Arc::clone(default_domain));

            domains_by_name.insert(
                default_domain.domain_name().to_string(),
                Arc::clone(default_domain),
            );
        }

        let agent = if config::configuration().mux_enable_ssh_agent {
            Some(AgentProxy::new())
        } else {
            None
        };

        Self {
            tabs: RwLock::new(HashMap::new()),
            panes: RwLock::new(HashMap::new()),
            windows: RwLock::new(HashMap::new()),
            default_domain: RwLock::new(default_domain),
            domains_by_name: RwLock::new(domains_by_name),
            domains: RwLock::new(domains),
            subscribers: RwLock::new(HashMap::new()),
            banner: RwLock::new(None),
            clients: RwLock::new(HashMap::new()),
            identity: RwLock::new(None),
            num_panes_by_workspace: RwLock::new(HashMap::new()),
            main_thread_id: std::thread::current().id(),
            agent,
            pane_dead_flags: RwLock::new(HashMap::new()),
        }
    }

    fn get_default_workspace(&self) -> String {
        let config = configuration();
        config
            .default_workspace
            .as_deref()
            .unwrap_or(DEFAULT_WORKSPACE)
            .to_string()
    }

    pub fn is_main_thread(&self) -> bool {
        std::thread::current().id() == self.main_thread_id
    }

    fn recompute_pane_count(&self) {
        let mut count = HashMap::new();
        for window in self.windows.read().values() {
            let workspace = window.get_workspace();
            for tab in window.iter() {
                *count.entry(workspace.to_string()).or_insert(0) += match tab.count_panes() {
                    Some(n) => n,
                    None => {
                        // Busy: abort this and we'll retry later
                        return;
                    }
                };
            }
        }
        *self.num_panes_by_workspace.write() = count;
    }

    pub fn client_had_input(&self, client_id: &ClientId) {
        if let Some(info) = self.clients.write().get_mut(client_id) {
            info.update_last_input();
        }
        if let Some(agent) = &self.agent {
            agent.update_target();
        }
    }

    pub fn record_input_for_current_identity(&self) {
        if let Some(ident) = self.identity.read().as_ref() {
            self.client_had_input(ident);
        }
    }

    pub fn record_focus_for_current_identity(&self, pane_id: PaneId) {
        if let Some(ident) = self.identity.read().as_ref() {
            self.record_focus_for_client(ident, pane_id);
        }
    }

    pub fn resolve_focused_pane(
        &self,
        client_id: &ClientId,
    ) -> Option<(DomainId, WindowId, TabId, PaneId)> {
        let pane_id = self.clients.read().get(client_id)?.focused_pane_id?;
        let (domain, window, tab) = self.resolve_pane_id(pane_id)?;
        Some((domain, window, tab, pane_id))
    }

    pub fn record_focus_for_client(&self, client_id: &ClientId, pane_id: PaneId) {
        let mut prior = None;
        if let Some(info) = self.clients.write().get_mut(client_id) {
            prior = info.focused_pane_id;
            info.update_focused_pane(pane_id);
        }

        if prior == Some(pane_id) {
            return;
        }
        // Synthesize focus events
        if let Some(prior_id) = prior {
            if let Some(pane) = self.get_pane(prior_id) {
                pane.focus_changed(false);
            }
        }
        if let Some(pane) = self.get_pane(pane_id) {
            pane.focus_changed(true);
        }
    }

    /// Called by PaneFocused event handlers to reconcile a remote
    /// pane focus event and apply its effects locally
    pub fn focus_pane_and_containing_tab(&self, pane_id: PaneId) -> anyhow::Result<()> {
        let pane = self
            .get_pane(pane_id)
            .ok_or_else(|| anyhow::anyhow!("pane {pane_id} not found"))?;

        let (_domain, window_id, tab_id) = self
            .resolve_pane_id(pane_id)
            .ok_or_else(|| anyhow::anyhow!("can't find {pane_id} in the mux"))?;

        // Focus/activate the containing tab within its window
        {
            let mut win = self
                .get_window_mut(window_id)
                .ok_or_else(|| anyhow::anyhow!("window_id {window_id} not found"))?;
            let tab_idx = win
                .idx_by_id(tab_id)
                .ok_or_else(|| anyhow::anyhow!("tab {tab_id} not in {window_id}"))?;
            win.save_and_then_set_active(tab_idx);
        }

        // Focus/activate the pane locally
        let tab = self
            .get_tab(tab_id)
            .ok_or_else(|| anyhow::anyhow!("tab {tab_id} not found"))?;

        tab.set_active_pane(&pane);

        Ok(())
    }

    pub fn register_client(&self, client_id: Arc<ClientId>) {
        self.clients
            .write()
            .insert((*client_id).clone(), ClientInfo::new(client_id));
    }

    pub fn iter_clients(&self) -> Vec<ClientInfo> {
        self.clients.read().values().cloned().collect()
    }

    /// Returns a list of the unique workspace names known to the mux.
    /// This is taken from all known windows.
    pub fn iter_workspaces(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .windows
            .read()
            .values()
            .map(|w| w.get_workspace().to_string())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Generate a new unique workspace name
    pub fn generate_workspace_name(&self) -> String {
        let used = self.iter_workspaces();
        for candidate in names::Generator::default() {
            if !used.contains(&candidate) {
                return candidate;
            }
        }
        unreachable!();
    }

    /// Returns the effective active workspace name
    pub fn active_workspace(&self) -> String {
        self.identity
            .read()
            .as_ref()
            .and_then(|ident| {
                self.clients
                    .read()
                    .get(&ident)
                    .and_then(|info| info.active_workspace.clone())
            })
            .unwrap_or_else(|| self.get_default_workspace())
    }

    /// Returns the effective active workspace name for a given client
    pub fn active_workspace_for_client(&self, ident: &Arc<ClientId>) -> String {
        self.clients
            .read()
            .get(&ident)
            .and_then(|info| info.active_workspace.clone())
            .unwrap_or_else(|| self.get_default_workspace())
    }

    pub fn set_active_workspace_for_client(&self, ident: &Arc<ClientId>, workspace: &str) {
        let mut clients = self.clients.write();
        if let Some(info) = clients.get_mut(&ident) {
            info.active_workspace.replace(workspace.to_string());
            self.notify(MuxNotification::ActiveWorkspaceChanged(ident.clone()));
        }
    }

    /// Assigns the active workspace name for the current identity
    pub fn set_active_workspace(&self, workspace: &str) {
        if let Some(ident) = self.identity.read().clone() {
            self.set_active_workspace_for_client(&ident, workspace);
        }
    }

    pub fn rename_workspace(&self, old_workspace: &str, new_workspace: &str) {
        if old_workspace == new_workspace {
            return;
        }
        self.notify(MuxNotification::WorkspaceRenamed {
            old_workspace: old_workspace.to_string(),
            new_workspace: new_workspace.to_string(),
        });

        for window in self.windows.write().values_mut() {
            if window.get_workspace() == old_workspace {
                window.set_workspace(new_workspace);
            }
        }
        self.recompute_pane_count();
        for client in self.clients.write().values_mut() {
            if client.active_workspace.as_deref() == Some(old_workspace) {
                client.active_workspace.replace(new_workspace.to_string());
                self.notify(MuxNotification::ActiveWorkspaceChanged(
                    client.client_id.clone(),
                ));
            }
        }
    }

    /// Overrides the current client identity.
    /// Returns `IdentityHolder` which will restore the prior identity
    /// when it is dropped.
    /// This can be used to change the identity for the duration of a block.
    pub fn with_identity(&self, id: Option<Arc<ClientId>>) -> IdentityHolder {
        let prior = self.replace_identity(id);
        IdentityHolder { prior }
    }

    /// Replace the identity, returning the prior identity
    pub fn replace_identity(&self, id: Option<Arc<ClientId>>) -> Option<Arc<ClientId>> {
        std::mem::replace(&mut *self.identity.write(), id)
    }

    /// Returns the active identity
    pub fn active_identity(&self) -> Option<Arc<ClientId>> {
        self.identity.read().clone()
    }

    pub fn unregister_client(&self, client_id: &ClientId) {
        self.clients.write().remove(client_id);
    }

    pub fn subscribe<F>(&self, subscriber: F)
    where
        F: Fn(&MuxNotification) -> bool + 'static + Send + Sync,
    {
        let sub_id = SUB_ID.fetch_add(1, Ordering::Relaxed);
        self.subscribers
            .write()
            .insert(sub_id, Arc::new(subscriber));
    }

    /// Fan out `notification` to every subscriber.
    ///
    /// Subscribers receive `&MuxNotification` so a callback that only inspects
    /// or filters does not pay for a clone. **If your subscriber forwards the
    /// notification across threads (channel send, async task, deferred main
    /// thread handoff) you must `.clone()` it explicitly.** Most existing
    /// subscribers in this repo do exactly that — see
    /// `kaku-gui/src/termwindow/mod.rs`, `kaku-gui/src/frontend.rs`,
    /// `crates/wezterm-client/src/domain.rs`, and
    /// `crates/wezterm-mux-server-impl/src/dispatch.rs`.
    pub fn notify(&self, notification: MuxNotification) {
        // Collect subscribers while holding the lock briefly
        let subscribers: Vec<(usize, Arc<dyn Fn(&MuxNotification) -> bool + Send + Sync>)> = self
            .subscribers
            .read()
            .iter()
            .map(|(k, v)| (*k, Arc::clone(v)))
            .collect();

        // Call subscribers outside the lock to avoid deadlock/reentrancy
        let to_remove: Vec<usize> = subscribers
            .into_iter()
            .filter_map(|(sub_id, notify)| {
                if !notify(&notification) {
                    Some(sub_id)
                } else {
                    None
                }
            })
            .collect();

        // Remove unsubscribed callbacks
        if !to_remove.is_empty() {
            let mut subscribers = self.subscribers.write();
            for sub_id in to_remove {
                subscribers.remove(&sub_id);
            }
        }
    }

    pub fn notify_from_any_thread(notification: MuxNotification) {
        if let Some(mux) = Mux::try_get() {
            if mux.is_main_thread() {
                mux.notify(notification);
                return;
            }
        }
        promise::spawn::spawn_into_main_thread(async {
            if let Some(mux) = Mux::try_get() {
                mux.notify(notification);
            }
        })
        .detach();
    }

    pub fn default_domain(&self) -> Arc<dyn Domain> {
        self.default_domain.read().as_ref().map(Arc::clone).unwrap()
    }

    pub fn set_default_domain(&self, domain: &Arc<dyn Domain>) {
        *self.default_domain.write() = Some(Arc::clone(domain));
    }

    pub fn get_domain(&self, id: DomainId) -> Option<Arc<dyn Domain>> {
        self.domains.read().get(&id).cloned()
    }

    pub fn get_domain_by_name(&self, name: &str) -> Option<Arc<dyn Domain>> {
        self.domains_by_name.read().get(name).cloned()
    }

    pub fn add_domain(&self, domain: &Arc<dyn Domain>) {
        if self.default_domain.read().is_none() {
            *self.default_domain.write() = Some(Arc::clone(domain));
        }
        self.domains
            .write()
            .insert(domain.domain_id(), Arc::clone(domain));
        self.domains_by_name
            .write()
            .insert(domain.domain_name().to_string(), Arc::clone(domain));
    }

    pub fn set_mux(mux: &Arc<Mux>) {
        MUX.lock().replace(Arc::clone(mux));
    }

    pub fn shutdown() {
        MUX.lock().take();
    }

    pub fn get() -> Arc<Mux> {
        Self::try_get().unwrap()
    }

    pub fn try_get() -> Option<Arc<Mux>> {
        MUX.lock().as_ref().map(Arc::clone)
    }

    pub fn get_pane(&self, pane_id: PaneId) -> Option<Arc<dyn Pane>> {
        self.panes.read().get(&pane_id).map(Arc::clone)
    }

    pub fn get_tab(&self, tab_id: TabId) -> Option<Arc<Tab>> {
        self.tabs.read().get(&tab_id).map(Arc::clone)
    }

    pub fn add_pane(&self, pane: &Arc<dyn Pane>) -> Result<(), Error> {
        if self.panes.read().contains_key(&pane.pane_id()) {
            return Ok(());
        }

        let clipboard: Arc<dyn Clipboard> = Arc::new(MuxClipboard {
            pane_id: pane.pane_id(),
        });
        pane.set_clipboard(&clipboard);

        let downloader: Arc<dyn DownloadHandler> = Arc::new(MuxDownloader {});
        pane.set_download_handler(&downloader);

        self.panes.write().insert(pane.pane_id(), Arc::clone(pane));
        let pane_id = pane.pane_id();
        if let Some(reader) = pane.reader()? {
            let banner = self.banner.read().clone();
            let pane_weak = Arc::downgrade(pane);
            // Create dead flag for this pane's reader threads and store it
            let dead = Arc::new(AtomicBool::new(false));
            self.pane_dead_flags
                .write()
                .insert(pane_id, Arc::clone(&dead));
            thread::spawn(move || read_from_pane_pty(pane_weak, banner, reader, dead));
        }
        self.recompute_pane_count();
        self.notify(MuxNotification::PaneAdded(pane_id));
        Ok(())
    }

    pub fn add_tab_no_panes(&self, tab: &Arc<Tab>) {
        self.tabs.write().insert(tab.tab_id(), Arc::clone(tab));
        self.recompute_pane_count();
    }

    pub fn add_tab_and_active_pane(&self, tab: &Arc<Tab>) -> Result<(), Error> {
        self.tabs.write().insert(tab.tab_id(), Arc::clone(tab));
        let pane = tab
            .get_active_pane()
            .ok_or_else(|| anyhow!("tab MUST have an active pane"))?;
        self.add_pane(&pane)
    }

    fn remove_pane_internal(&self, pane_id: PaneId) {
        log::debug!("removing pane {}", pane_id);
        let mut changed = false;

        // Signal the pane's reader threads to terminate via dead flag.
        // Threads will exit on their own when they check the flag.
        if let Some(dead) = self.pane_dead_flags.write().remove(&pane_id) {
            log::debug!("setting dead flag for pane {} reader threads", pane_id);
            dead.store(true, Ordering::Release);
        }

        if let Some(pane) = self.panes.write().remove(&pane_id) {
            log::debug!("killing pane {}", pane_id);
            pane.kill();
            self.notify(MuxNotification::PaneRemoved(pane_id));
            changed = true;
        }

        if changed {
            self.recompute_pane_count();
        }
    }

    fn remove_tab_internal(&self, tab_id: TabId) -> Option<Arc<Tab>> {
        log::debug!("remove_tab_internal tab {}", tab_id);

        let tab = self.tabs.write().remove(&tab_id)?;

        if let Some(mut windows) = self.windows.try_write() {
            for w in windows.values_mut() {
                w.remove_by_id(tab_id);
            }
        }

        let mut pane_ids = vec![];
        for pos in tab.iter_panes_ignoring_zoom() {
            pane_ids.push(pos.pane.pane_id());
        }
        log::debug!("panes to remove: {pane_ids:?}");
        for pane_id in pane_ids {
            self.remove_pane_internal(pane_id);
        }
        self.recompute_pane_count();

        Some(tab)
    }

    fn remove_window_internal(&self, window_id: WindowId) {
        log::debug!("remove_window_internal {}", window_id);

        let window = self.windows.write().remove(&window_id);
        if let Some(window) = window {
            // Gather all the domains referenced by this window
            let mut domains_of_window = HashSet::new();
            for tab in window.iter() {
                for pane in tab.iter_panes_ignoring_zoom() {
                    domains_of_window.insert(pane.pane.domain_id());
                }
            }

            for domain_id in domains_of_window {
                if let Some(domain) = self.get_domain(domain_id) {
                    if domain.detachable() {
                        log::info!("detaching domain");
                        if let Err(err) = domain.detach() {
                            log::error!(
                                "while detaching domain {domain_id} {}: {err:#}",
                                domain.domain_name()
                            );
                        }
                    }
                }
            }

            for tab in window.iter() {
                self.remove_tab_internal(tab.tab_id());
            }
            self.notify(MuxNotification::WindowRemoved(window_id));
        }
        self.recompute_pane_count();
    }

    pub fn remove_pane(&self, pane_id: PaneId) {
        self.remove_pane_internal(pane_id);
        self.prune_dead_windows();
    }

    pub fn remove_tab(&self, tab_id: TabId) -> Option<Arc<Tab>> {
        let tab = self.remove_tab_internal(tab_id);
        self.prune_dead_windows();
        tab
    }

    pub fn prune_dead_windows(&self) {
        if Activity::count() > 0 {
            log::trace!("prune_dead_windows: Activity::count={}", Activity::count());
            return;
        }
        let live_tab_ids: Vec<TabId> = self.tabs.read().keys().cloned().collect();
        let mut dead_windows = vec![];
        let dead_tab_ids: Vec<TabId>;

        {
            let mut windows = match self.windows.try_write() {
                Some(w) => w,
                None => {
                    // It's ok if our caller already locked it; we can prune later.
                    log::trace!("prune_dead_windows: self.windows already borrowed");
                    return;
                }
            };
            for (window_id, win) in windows.iter_mut() {
                win.prune_dead_tabs(&live_tab_ids);
                if win.is_empty() {
                    log::trace!("prune_dead_windows: window is now empty");
                    dead_windows.push(*window_id);
                }
            }

            dead_tab_ids = self
                .tabs
                .read()
                .iter()
                .filter_map(|(&id, tab)| if tab.is_dead() { Some(id) } else { None })
                .collect();
        }

        for tab_id in dead_tab_ids {
            log::trace!("tab {} is dead", tab_id);
            self.remove_tab_internal(tab_id);
        }

        for window_id in dead_windows {
            log::trace!("window {} is dead", window_id);
            self.remove_window_internal(window_id);
        }

        if self.is_empty() {
            log::trace!("prune_dead_windows: is_empty, send MuxNotification::Empty");
            self.notify(MuxNotification::Empty);
        } else {
            log::trace!("prune_dead_windows: not empty");
        }
    }

    pub fn kill_window(&self, window_id: WindowId) {
        self.remove_window_internal(window_id);
        self.prune_dead_windows();
    }

    pub fn get_window(&self, window_id: WindowId) -> Option<MappedRwLockReadGuard<'_, Window>> {
        let guard = self.windows.read();
        if !guard.contains_key(&window_id) {
            return None;
        }
        Some(RwLockReadGuard::map(guard, |windows| {
            windows.get(&window_id).unwrap()
        }))
    }

    pub fn get_window_mut(
        &self,
        window_id: WindowId,
    ) -> Option<MappedRwLockWriteGuard<'_, Window>> {
        // Use a read guard first to check existence, then upgrade to write lock.
        // Re-check inside the write lock to avoid a TOCTOU race where the window
        // is removed between the read check and the write lock acquisition.
        if !self.windows.read().contains_key(&window_id) {
            return None;
        }
        let guard = self.windows.write();
        if !guard.contains_key(&window_id) {
            return None;
        }
        Some(RwLockWriteGuard::map(guard, |windows| {
            windows.get_mut(&window_id).unwrap()
        }))
    }

    pub fn get_active_tab_for_window(&self, window_id: WindowId) -> Option<Arc<Tab>> {
        let window = self.get_window(window_id)?;
        window.get_active().map(Arc::clone)
    }

    pub fn new_empty_window(
        &self,
        workspace: Option<String>,
        position: Option<GuiPosition>,
    ) -> MuxWindowBuilder {
        let window = Window::new(workspace, position);
        let window_id = window.window_id();
        self.windows.write().insert(window_id, window);
        MuxWindowBuilder {
            window_id,
            activity: Some(Activity::new()),
            notified: false,
        }
    }

    pub fn add_tab_to_window(&self, tab: &Arc<Tab>, window_id: WindowId) -> anyhow::Result<()> {
        let tab_id = tab.tab_id();
        {
            let mut window = self
                .get_window_mut(window_id)
                .ok_or_else(|| anyhow!("add_tab_to_window: no such window_id {}", window_id))?;
            window.push(tab);
        }
        self.recompute_pane_count();
        self.notify(MuxNotification::TabAddedToWindow { tab_id, window_id });
        Ok(())
    }

    pub fn window_containing_tab(&self, tab_id: TabId) -> Option<WindowId> {
        for w in self.windows.read().values() {
            for t in w.iter() {
                if t.tab_id() == tab_id {
                    return Some(w.window_id());
                }
            }
        }
        None
    }

    pub fn is_empty(&self) -> bool {
        self.panes.read().is_empty()
    }

    pub fn is_workspace_empty(&self, workspace: &str) -> bool {
        *self
            .num_panes_by_workspace
            .read()
            .get(workspace)
            .unwrap_or(&0)
            == 0
    }

    pub fn is_active_workspace_empty(&self) -> bool {
        let workspace = self.active_workspace();
        self.is_workspace_empty(&workspace)
    }

    pub fn iter_panes(&self) -> Vec<Arc<dyn Pane>> {
        self.panes
            .read()
            .iter()
            .map(|(_, v)| Arc::clone(v))
            .collect()
    }

    pub fn iter_windows_in_workspace(&self, workspace: &str) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self
            .windows
            .read()
            .iter()
            .filter_map(|(k, w)| {
                if w.get_workspace() == workspace {
                    Some(k)
                } else {
                    None
                }
            })
            .cloned()
            .collect();
        windows.sort();
        windows
    }

    pub fn iter_windows(&self) -> Vec<WindowId> {
        self.windows.read().keys().cloned().collect()
    }

    pub fn iter_domains(&self) -> Vec<Arc<dyn Domain>> {
        self.domains.read().values().cloned().collect()
    }

    pub fn resolve_pane_id(&self, pane_id: PaneId) -> Option<(DomainId, WindowId, TabId)> {
        let mut ids = None;
        for tab in self.tabs.read().values() {
            for p in tab.iter_panes_ignoring_zoom() {
                if p.pane.pane_id() == pane_id {
                    ids = Some((tab.tab_id(), p.pane.domain_id()));
                    break;
                }
            }
        }
        let (tab_id, domain_id) = ids?;
        let window_id = self.window_containing_tab(tab_id)?;
        Some((domain_id, window_id, tab_id))
    }

    pub fn domain_was_detached(&self, domain: DomainId) {
        let mut dead_panes = vec![];
        for pane in self.panes.read().values() {
            if pane.domain_id() == domain {
                dead_panes.push(pane.pane_id());
            }
        }

        {
            let mut windows = self.windows.write();
            for (_, win) in windows.iter_mut() {
                for tab in win.iter() {
                    tab.kill_panes_in_domain(domain);
                }
            }
        }

        log::info!("domain detached panes: {:?}", dead_panes);
        for pane_id in dead_panes {
            self.remove_pane_internal(pane_id);
        }

        self.prune_dead_windows();
    }

    pub fn set_banner(&self, banner: Option<String>) {
        *self.banner.write() = banner;
    }

    pub fn resolve_spawn_tab_domain(
        &self,
        // TODO: disambiguate with TabId
        pane_id: Option<PaneId>,
        domain: &config::keyassignment::SpawnTabDomain,
    ) -> anyhow::Result<Arc<dyn Domain>> {
        let domain = match domain {
            SpawnTabDomain::DefaultDomain => self.default_domain(),
            SpawnTabDomain::CurrentPaneDomain => match pane_id {
                Some(pane_id) => {
                    let (pane_domain_id, _window_id, _tab_id) = self
                        .resolve_pane_id(pane_id)
                        .ok_or_else(|| anyhow!("pane_id {} invalid", pane_id))?;
                    self.get_domain(pane_domain_id)
                        .expect("resolve_pane_id to give valid domain_id")
                }
                None => self.default_domain(),
            },
            SpawnTabDomain::DomainId(domain_id) => self
                .get_domain(DomainId::from(*domain_id))
                .ok_or_else(|| anyhow!("domain id {} is invalid", domain_id))?,
            SpawnTabDomain::DomainName(name) => {
                self.get_domain_by_name(&name).ok_or_else(|| {
                    let names: Vec<String> = self
                        .domains_by_name
                        .read()
                        .keys()
                        .map(|name| format!("\"{name}\""))
                        .collect();
                    anyhow!(
                        "domain name \"{name}\" is invalid. Possible names are {}.",
                        names.join(", ")
                    )
                })?
            }
        };
        Ok(domain)
    }

    fn resolve_cwd(
        &self,
        command_dir: Option<String>,
        pane: Option<Arc<dyn Pane>>,
        target_domain: DomainId,
        policy: CachePolicy,
        inherit_working_directory: bool,
    ) -> Option<String> {
        if command_dir.is_some() {
            return command_dir;
        }

        if !inherit_working_directory {
            return None;
        }

        match pane {
            Some(pane) if pane.domain_id() == target_domain => pane
                .get_current_working_dir(policy)
                .and_then(|url| {
                    let raw_bytes: Vec<u8> = percent_decode_str(url.path()).collect();
                    Some(decode_bytes_to_string(pane.get_encoding(), &raw_bytes))
                })
                .map(|path| {
                    // On Windows the file URI can produce a path like:
                    // `/C:\Users` which is valid in a file URI, but the leading slash
                    // is not liked by the windows file APIs, so we strip it off here.
                    let bytes = path.as_bytes();
                    if bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
                        path[1..].to_owned()
                    } else {
                        path
                    }
                }),
            _ => None,
        }
    }

    pub async fn split_pane(
        &self,
        // TODO: disambiguate with TabId
        pane_id: PaneId,
        request: SplitRequest,
        source: SplitSource,
        domain: config::keyassignment::SpawnTabDomain,
    ) -> anyhow::Result<(Arc<dyn Pane>, TerminalSize)> {
        let (_pane_domain_id, window_id, tab_id) = self
            .resolve_pane_id(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} invalid", pane_id))?;

        let domain = self
            .resolve_spawn_tab_domain(Some(pane_id), &domain)
            .context("resolve_spawn_tab_domain")?;

        if domain.state() == DomainState::Detached {
            domain.attach(Some(window_id)).await?;
        }

        let current_pane = self
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", pane_id))?;
        let term_config = current_pane.get_config();
        let config = configuration();

        let source = match source {
            SplitSource::Spawn {
                command,
                command_dir,
            } => SplitSource::Spawn {
                command,
                command_dir: self.resolve_cwd(
                    command_dir,
                    Some(Arc::clone(&current_pane)),
                    domain.domain_id(),
                    CachePolicy::FetchImmediate,
                    config.split_pane_inherit_working_directory,
                ),
            },
            other => other,
        };

        let pane = domain
            .split_pane(self, source, tab_id, pane_id, request)
            .await?;
        if let Some(config) = term_config {
            pane.set_config(config);
        }

        // FIXME: clipboard

        let dims = pane.get_dimensions();

        let size = TerminalSize {
            cols: dims.cols,
            rows: dims.viewport_rows,
            pixel_height: 0, // FIXME: split pane pixel dimensions
            pixel_width: 0,
            dpi: dims.dpi,
        };

        Ok((pane, size))
    }

    pub async fn move_pane_to_new_tab(
        &self,
        pane_id: PaneId,
        window_id: Option<WindowId>,
        workspace_for_new_window: Option<String>,
    ) -> anyhow::Result<(Arc<Tab>, WindowId)> {
        let (domain_id, _src_window, src_tab) = self
            .resolve_pane_id(pane_id)
            .ok_or_else(|| anyhow::anyhow!("pane {} not found", pane_id))?;

        let domain = self
            .get_domain(domain_id)
            .ok_or_else(|| anyhow::anyhow!("domain {domain_id} of pane {pane_id} not found"))?;

        if let Some((tab, window_id)) = domain
            .move_pane_to_new_tab(pane_id, window_id, workspace_for_new_window.clone())
            .await?
        {
            return Ok((tab, window_id));
        }

        let src_tab = match self.get_tab(src_tab) {
            Some(t) => t,
            None => anyhow::bail!("Invalid tab id {}", src_tab),
        };

        let window_builder;
        let (window_id, size) = if let Some(window_id) = window_id {
            let window = self
                .get_window_mut(window_id)
                .ok_or_else(|| anyhow!("window_id {} not found on this server", window_id))?;
            let tab = window
                .get_active()
                .ok_or_else(|| anyhow!("window {} has no tabs", window_id))?;
            let size = tab.get_size();

            (window_id, size)
        } else {
            window_builder = self.new_empty_window(workspace_for_new_window, None);
            (*window_builder, src_tab.get_size())
        };

        let pane = src_tab
            .remove_pane(pane_id)
            .ok_or_else(|| anyhow::anyhow!("pane {} wasn't in its containing tab!?", pane_id))?;

        let tab = Arc::new(Tab::new(&size));
        tab.assign_pane(&pane);
        pane.resize(size)?;
        self.add_tab_and_active_pane(&tab)?;
        self.add_tab_to_window(&tab, window_id)?;

        if src_tab.is_dead() {
            self.remove_tab(src_tab.tab_id());
        }

        Ok((tab, window_id))
    }

    pub async fn spawn_tab_or_window(
        &self,
        window_id: Option<WindowId>,
        domain: SpawnTabDomain,
        command: Option<CommandBuilder>,
        command_dir: Option<String>,
        encoding: Option<PaneEncoding>,
        size: TerminalSize,
        current_pane_id: Option<PaneId>,
        workspace_for_new_window: String,
        window_position: Option<GuiPosition>,
    ) -> anyhow::Result<(Arc<Tab>, Arc<dyn Pane>, WindowId)> {
        let domain = self
            .resolve_spawn_tab_domain(current_pane_id, &domain)
            .context("resolve_spawn_tab_domain")?;
        let is_new_window = window_id.is_none();
        let config = configuration();
        let inherit_working_directory = if is_new_window {
            config.window_inherit_working_directory
        } else {
            config.tab_inherit_working_directory
        };

        let mut window_builder;
        let term_config;

        let (window_id, size) = if let Some(window_id) = window_id {
            let window = self
                .get_window_mut(window_id)
                .ok_or_else(|| anyhow!("window_id {} not found on this server", window_id))?;
            let tab = window
                .get_active()
                .ok_or_else(|| anyhow!("window {} has no tabs", window_id))?;
            let pane = tab
                .get_active_pane()
                .ok_or_else(|| anyhow!("active tab in window {} has no panes", window_id))?;
            term_config = pane.get_config();

            let size = tab.get_size();

            (window_id, size)
        } else {
            term_config = None;
            window_builder = self.new_empty_window(Some(workspace_for_new_window), window_position);
            // Notify immediately so GUI can materialize the window while
            // the shell/domain spawn work is still in progress.
            window_builder.notify();
            (*window_builder, size)
        };

        if domain.state() == DomainState::Detached {
            domain.attach(Some(window_id)).await?;
        }

        let cwd = self.resolve_cwd(
            command_dir,
            match current_pane_id {
                Some(id) => {
                    // Only use the cwd from the current pane if the domain
                    // is the same as the one we are spawning into
                    let (current_domain_id, _, _) = self
                        .resolve_pane_id(id)
                        .ok_or_else(|| anyhow!("pane_id {} invalid", id))?;
                    if current_domain_id == domain.domain_id() {
                        self.get_pane(id)
                    } else {
                        None
                    }
                }
                None => None,
            },
            domain.domain_id(),
            CachePolicy::FetchImmediate,
            inherit_working_directory,
        );

        let tab = domain
            .spawn(
                self,
                size,
                command.clone(),
                cwd.clone(),
                encoding.unwrap_or_else(|| configuration().default_encoding),
                window_id,
            )
            .await
            .with_context(|| {
                format!(
                    "Spawning in domain `{}`: {size:?} command={command:?} cwd={cwd:?}",
                    domain.domain_name()
                )
            })?;

        let pane = tab
            .get_active_pane()
            .ok_or_else(|| anyhow!("missing active pane on tab!?"))?;

        if let Some(config) = term_config {
            pane.set_config(config);
        }

        // FIXME: clipboard?

        let mut window = self
            .get_window_mut(window_id)
            .ok_or_else(|| anyhow!("no such window!?"))?;
        if let Some(idx) = window.idx_by_id(tab.tab_id()) {
            window.save_and_then_set_active(idx);
        }

        Ok((tab, pane, window_id))
    }
}

pub struct IdentityHolder {
    prior: Option<Arc<ClientId>>,
}

impl Drop for IdentityHolder {
    fn drop(&mut self) {
        if let Some(mux) = Mux::try_get() {
            mux.replace_identity(self.prior.take());
        }
    }
}

pub(crate) fn terminal_size_to_pty_size(size: TerminalSize) -> anyhow::Result<PtySize> {
    Ok(PtySize {
        rows: size.rows.try_into()?,
        cols: size.cols.try_into()?,
        pixel_height: size.pixel_height.try_into()?,
        pixel_width: size.pixel_width.try_into()?,
    })
}

struct MuxClipboard {
    pane_id: PaneId,
}

impl Clipboard for MuxClipboard {
    fn set_contents(
        &self,
        selection: ClipboardSelection,
        clipboard: Option<String>,
    ) -> anyhow::Result<()> {
        let mux =
            Mux::try_get().ok_or_else(|| anyhow::anyhow!("MuxClipboard::set_contents: no Mux?"))?;
        mux.notify(MuxNotification::AssignClipboard {
            pane_id: self.pane_id,
            selection,
            clipboard: clipboard.map(|s| Arc::from(s.as_str())),
        });
        Ok(())
    }
}

struct MuxDownloader {}

impl wezterm_term::DownloadHandler for MuxDownloader {
    fn save_to_downloads(&self, name: Option<String>, data: Vec<u8>) {
        if let Some(mux) = Mux::try_get() {
            mux.notify(MuxNotification::SaveToDownloads {
                name,
                data: Arc::new(data),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SynchronizedOutputState;
    use std::time::{Duration, Instant};

    #[test]
    fn synchronized_output_timeout_tracks_idle_time_not_total_frame_time() {
        let start = Instant::now();
        let mut state = SynchronizedOutputState::default();
        state.begin(start);
        state.note_activity(start + Duration::from_millis(900));

        assert!(!state.is_due(start + Duration::from_millis(1100), 1000, true));
        assert_eq!(
            state.time_until_due(start + Duration::from_millis(1100), 1000, true),
            Some(Duration::from_millis(800))
        );
        assert!(state.is_due(start + Duration::from_millis(1900), 1000, true));
    }

    #[test]
    fn synchronized_output_slow_37kb_frame_stays_held_while_bytes_arrive() {
        let start = Instant::now();
        let mut state = SynchronizedOutputState::default();
        state.begin(start);

        for chunk in 1..=37 {
            let now = start + Duration::from_millis(chunk * 100);
            state.note_activity(now);
            assert!(
                !state.is_due(now, 1000, true),
                "active chunk {} must not split the synchronized frame",
                chunk
            );
        }

        assert!(!state.is_due(start + Duration::from_millis(4600), 1000, true));
        assert!(state.is_due(start + Duration::from_millis(4700), 1000, true));
    }

    #[test]
    fn synchronized_output_timeout_requires_buffered_actions() {
        let start = Instant::now();
        let mut state = SynchronizedOutputState::default();
        state.begin(start);

        assert_eq!(
            state.time_until_due(start + Duration::from_secs(2), 1000, false),
            None
        );
    }

    #[test]
    fn synchronized_output_end_cancels_the_timeout() {
        let start = Instant::now();
        let mut state = SynchronizedOutputState::default();
        state.begin(start);
        state.end();

        assert!(!state.is_due(start + Duration::from_secs(2), 1000, true));
    }

    #[test]
    fn interactive_input_window_tracks_recent_input() {
        super::note_interactive_input();
        assert!(super::interactive_input_is_recent(Duration::from_secs(1)));
    }
}
