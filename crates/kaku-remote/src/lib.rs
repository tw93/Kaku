use anyhow::Context;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt as _;
use axum::Router;
use config::{configuration, RgbaColor};
use mux::{Mux, MuxNotification};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

mod awake;
mod fonts;
mod p2p;
mod pairing;
mod queue;
mod share;
mod web;

pub use pairing::{
    answer_request, is_paired, list_devices, pending_request, revoke_device, Device, PairRequest,
    OFFER_LIFETIME,
};
pub use share::{
    access_fingerprint, load_or_create_identity, reset_identity, save_access_code, ShareIdentity,
};
pub use web::{
    claim_tab_size_on_gui_thread, publish_agent_title, publish_tab_title, release_web_size,
    set_ai_chat_open, set_tab_action_handler, tab_is_web_sized, window_relayout_resizes_tab,
    TabAction, TabActionHandler,
};

// ── Token ─────────────────────────────────────────────────────────────────────

static TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn get_or_init_token() -> &'static str {
    TOKEN.get_or_init(|| {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).expect("getrandom failed");
        bytes.iter().map(|b| format!("{:02x}", b)).collect()
    })
}

// ── Page config ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
struct ConfigInfo {
    background: Option<String>,
    foreground: Option<String>,
    cursor_fg: Option<String>,
    /// Kaku's selection colors. Without them the page fell back to
    /// xterm.js's translucent white, under which white text vanished.
    selection_bg: Option<String>,
    selection_fg: Option<String>,
    cursor_bg: Option<String>,
    ansi: Vec<String>,
    brights: Vec<String>,
    font_family: String,
    /// Every family of Kaku's font config, in order, for the page's stack.
    font_families: Vec<String>,
    /// Files of those families the user installed, for the page to fetch.
    font_files: Vec<fonts::FontFile>,
    /// This Kaku answers the page's offer of a direct path beside the
    /// relay; a page talking to an older one offers nothing.
    direct: bool,
    /// The page may check its screen with `Verify::digest` and send rows
    /// only when asked (`verify_rows`); an older Kaku needs the rows.
    verify_digest: bool,
    font_size: f64,
    line_height: f64,
    copy_on_select: bool,
    /// Which Option key types composed characters (é, @ on some layouts)
    /// rather than acting as Alt, as Kaku does on the Mac.
    compose_left_option: bool,
    compose_right_option: bool,
    /// Where Kaku draws its tab bar, so the page puts its tabs there too.
    tab_bar_at_bottom: bool,
    /// Kaku's tab bar colors, so the page's tabs look like the window's.
    tab_bar: Option<TabBarInfo>,
}

#[derive(Debug, Clone, Serialize)]
struct TabBarInfo {
    background: Option<String>,
    active_bg: Option<String>,
    active_fg: Option<String>,
    inactive_fg: Option<String>,
    hover_bg: Option<String>,
    hover_fg: Option<String>,
}

#[derive(Deserialize)]
struct WsQuery {
    token: Option<String>,
}

fn rgba_to_hex(c: &RgbaColor) -> String {
    c.to_string()
}

fn opt_hex(c: Option<&RgbaColor>) -> Option<String> {
    c.map(rgba_to_hex)
}

fn config_info() -> ConfigInfo {
    let cfg = configuration();
    let palette = &cfg.resolved_palette;

    let ansi_colors = palette
        .ansi
        .map(|arr| arr.iter().map(|c| c.to_string()).collect::<Vec<_>>())
        .unwrap_or_default();

    let bright_colors = palette
        .brights
        .map(|arr| arr.iter().map(|c| c.to_string()).collect::<Vec<_>>())
        .unwrap_or_default();

    let font_family = cfg
        .font
        .font
        .first()
        .map(|f| f.family.clone())
        .unwrap_or_else(|| "JetBrains Mono".to_string());
    let page_fonts = fonts::page_fonts(&cfg);

    ConfigInfo {
        background: opt_hex(palette.background.as_ref()),
        foreground: opt_hex(palette.foreground.as_ref()),
        cursor_fg: opt_hex(palette.cursor_fg.as_ref()),
        selection_bg: opt_hex(palette.selection_bg.as_ref()),
        selection_fg: opt_hex(palette.selection_fg.as_ref()),
        cursor_bg: opt_hex(palette.cursor_bg.as_ref()),
        ansi: ansi_colors,
        brights: bright_colors,
        font_family,
        font_families: page_fonts.families,
        font_files: page_fonts.files,
        direct: true,
        verify_digest: true,
        font_size: cfg.font_size,
        line_height: cfg.line_height,
        copy_on_select: cfg.copy_on_select,
        compose_left_option: cfg.send_composed_key_when_left_alt_is_pressed,
        compose_right_option: cfg.send_composed_key_when_right_alt_is_pressed,
        tab_bar_at_bottom: cfg.tab_bar_at_bottom,
        tab_bar: palette.tab_bar.as_ref().map(|bar| TabBarInfo {
            background: opt_hex(bar.background.as_ref()),
            active_bg: bar.active_tab.as_ref().map(|t| rgba_to_hex(&t.bg_color)),
            active_fg: bar.active_tab.as_ref().map(|t| rgba_to_hex(&t.fg_color)),
            inactive_fg: bar.inactive_tab.as_ref().map(|t| rgba_to_hex(&t.fg_color)),
            hover_bg: bar
                .inactive_tab_hover
                .as_ref()
                .map(|t| rgba_to_hex(&t.bg_color)),
            hover_fg: bar
                .inactive_tab_hover
                .as_ref()
                .map(|t| rgba_to_hex(&t.fg_color)),
        }),
    }
}

fn check_token(query: &WsQuery, headers: &axum::http::HeaderMap) -> bool {
    let expected = get_or_init_token();
    let header = headers.get("x-kaku-token").and_then(|v| v.to_str().ok());
    header.is_some_and(|t| same_secret(t, expected))
        || query
            .token
            .as_deref()
            .is_some_and(|t| same_secret(t, expected))
}

/// Compare a presented secret without leaking, through timing, how much of
/// it matched.
fn same_secret(presented: &str, expected: &str) -> bool {
    let (a, b) = (presented.as_bytes(), expected.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

// ── Host guard ────────────────────────────────────────────────────────────────

/// Whether `host` names this server by a loopback name. A web page on
/// another site can rebind its own name to 127.0.0.1 and then read
/// same-origin responses from this port; its requests still carry that name,
/// so they stay out. `port` is the listener's, which a config reload does not
/// move. The server listens on loopback only (2026-10-16: no LAN access).
fn host_allowed(host: &str, port: u16) -> bool {
    let Some((name, host_port)) = host.rsplit_once(':') else {
        return false;
    };
    host_port == port.to_string() && matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

async fn require_own_host(
    axum::extract::State(port): axum::extract::State<u16>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let host = req
        .headers()
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !host_allowed(host, port) {
        return (StatusCode::FORBIDDEN, "unexpected host").into_response();
    }
    next.run(req).await
}

/// Write a file only this user can read, in full or not at all: it is
/// created with mode 0600 (never briefly world-readable) under a temporary
/// name, then renamed over the target.
pub(crate) fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    // One name per writer: the GUI and the CLI may write the same file at
    // once, and a shared name let one delete the other's half-written copy.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{n}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, path)
}

// ── State file ────────────────────────────────────────────────────────────────

fn state_path() -> std::path::PathBuf {
    std::env::temp_dir().join("kaku-remote.json")
}

/// Remove the state file unless another running Kaku wrote it. A copy with
/// remote access off (say a test instance with its own HOME, whose lock file
/// cannot see this one) used to delete the serving Kaku's file, and `kaku
/// remote` then failed until that Kaku restarted.
fn remove_state_unless_live_owner(path: &std::path::Path) {
    let owner = std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
        .and_then(|state| state.get("pid")?.as_u64())
        .and_then(|pid| u32::try_from(pid).ok());
    if let Some(pid) = owner {
        if pid != std::process::id() && process_alive(pid) {
            log::info!("kaku-remote: state file belongs to running Kaku {pid}; leaving it");
            return;
        }
    }
    let _ = std::fs::remove_file(path);
}

fn process_alive(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // Signal 0 only checks that the process exists; EPERM still means it does.
    let signalled = unsafe { libc::kill(pid, 0) } == 0;
    signalled || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn write_state_at(path: &std::path::Path, port: u16, token: &str, tunnel_relay: Option<&str>) {
    let mut val = serde_json::json!({
        "port": port,
        "token": token,
        "pid": std::process::id(),
    });
    if let Some(relay) = tunnel_relay {
        val["tunnel_relay"] = serde_json::Value::String(relay.to_string());
    }
    if let Ok(json) = serde_json::to_string(&val) {
        if let Err(e) = write_private(path, json.as_bytes()) {
            log::warn!("kaku-remote: failed to write state file: {e}");
        }
    }
}

#[derive(serde::Deserialize)]
pub struct RemoteState {
    pub port: u16,
    pub token: String,
    #[serde(default)]
    pub tunnel_relay: Option<String>,
}

pub fn read_state() -> anyhow::Result<RemoteState> {
    let data = std::fs::read_to_string(state_path())
        .with_context(|| "Kaku remote bridge not running (state file not found)")?;
    serde_json::from_str(&data).context("invalid state file")
}

/// What the relay bridge last saw, for `kaku doctor`. Holds nothing secret:
/// no token, key or relay id.
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, Default, PartialEq)]
pub struct RelayStatus {
    pub relay: String,
    pub connected: bool,
    /// Unix seconds when `connected` last changed.
    pub since: u64,
    #[serde(default)]
    pub last_error: String,
    /// The Kaku that wrote it; the file outlives it when it quits.
    #[serde(default)]
    pub pid: u32,
    /// Unix seconds of the attempt this records, so `kaku remote` can tell
    /// that the bridge tried again after a new access code was saved.
    #[serde(default)]
    pub checked: u64,
    /// `share::access_fingerprint` of the access code that attempt
    /// presented, "" for none.
    #[serde(default)]
    pub access: String,
}

impl RelayStatus {
    /// Whether the relay turned this Mac away for its access code.
    pub fn needs_access_code(&self) -> bool {
        !self.connected && self.last_error.contains(share::ACCESS_REFUSAL)
    }

    /// Whether the Kaku that wrote this is still running.
    pub fn is_current(&self) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        self.pid != 0 && unsafe { libc::kill(self.pid as libc::pid_t, 0) } == 0
    }
}

fn relay_status_path() -> std::path::PathBuf {
    std::env::temp_dir().join("kaku-remote-relay.json")
}

/// Record a change in the relay link; `since` moves only when `connected`
/// flips, so a link failing every 30 s still reads as down since it fell.
pub(crate) fn record_relay_status(relay: &str, connected: bool, error: Option<String>) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let previous = read_relay_status();
    let status = next_relay_status(
        previous.as_ref(),
        relay,
        connected,
        error,
        now,
        std::process::id(),
    );
    if previous.as_ref() == Some(&status) {
        return;
    }
    if let Ok(json) = serde_json::to_string(&status) {
        if let Err(e) = write_private(&relay_status_path(), json.as_bytes()) {
            log::debug!("kaku-remote: failed to write relay status: {e}");
        }
    }
}

fn next_relay_status(
    previous: Option<&RelayStatus>,
    relay: &str,
    connected: bool,
    error: Option<String>,
    now: u64,
    pid: u32,
) -> RelayStatus {
    let since = match previous {
        Some(p) if p.connected == connected && p.relay == relay && p.pid == pid => p.since,
        _ => now,
    };
    RelayStatus {
        relay: relay.to_string(),
        connected,
        since,
        last_error: error.unwrap_or_default(),
        pid,
        checked: now,
        access: share::tried_access(),
    }
}

pub fn read_relay_status() -> Option<RelayStatus> {
    let data = std::fs::read_to_string(relay_status_path()).ok()?;
    serde_json::from_str(&data).ok()
}

// ── Entry point ───────────────────────────────────────────────────────────────

/// The relay when `remote.tunnel_url` is empty. It lives here, not in the
/// config crate, so builds without the web terminal do not carry it.
const DEFAULT_RELAY: &str = "wss://r.kaku.fun";
/// Where the page lives for the default relay: its own origin, apart from
/// the relay, which only forwards ciphertext and redirects old links here.
const DEFAULT_PAGE: &str = "https://t.kaku.fun";

/// Whether the bridge is serving; it follows `remote.enabled` on reload.
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WEB_DIRTY: std::sync::OnceLock<web::WebDirty> = std::sync::OnceLock::new();
/// This Kaku's hold on `remote.lock`, kept until it quits. flock locks
/// belong to the open file, so opening it again in this process to turn
/// remote access back on would conflict with this hold and wait on itself.
static SOLE_LOCK: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// Called once at GUI startup. Remote access stays off until the user turns
/// it on (`kaku remote` writes `remote.enabled`); the bridge then starts on
/// that config reload, and stops, ending every web session, when it is
/// turned off again.
pub fn start() {
    // install_default() returns Err if a provider is already installed; that is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();

    WEB_DIRTY.get_or_init(|| {
        let web_dirty: web::WebDirty = Arc::new(Mutex::new(HashMap::new()));
        let web_dirty_for_sub = web_dirty.clone();
        if let Some(mux) = Mux::try_get() {
            mux.subscribe(move |notification| {
                match notification {
                    MuxNotification::PaneOutput(pane_id) => {
                        web::notify_output(&web_dirty_for_sub, (*pane_id).into());
                    }
                    MuxNotification::AssignClipboard {
                        pane_id,
                        clipboard: Some(text),
                        ..
                    } => {
                        web::publish_clipboard((*pane_id).into(), text.clone());
                    }
                    MuxNotification::Alert {
                        pane_id,
                        alert: wezterm_term::Alert::ToastNotification { title, body, .. },
                    } => {
                        web::publish_notification((*pane_id).into(), title.as_deref(), body);
                    }
                    MuxNotification::PaneRemoved(pane_id) => {
                        web::pane_removed(&web_dirty_for_sub, (*pane_id).into());
                        web::tabs_changed(true);
                    }
                    MuxNotification::PaneAdded(_)
                    | MuxNotification::PaneFocused(_)
                    | MuxNotification::TabAddedToWindow { .. }
                    | MuxNotification::TabResized(_)
                    | MuxNotification::WindowCreated(_)
                    | MuxNotification::WindowRemoved(_)
                    | MuxNotification::WindowInvalidated(_)
                    | MuxNotification::WindowWorkspaceChanged(_) => web::tabs_changed(true),
                    MuxNotification::TabTitleChanged { .. }
                    | MuxNotification::WindowTitleChanged { .. } => web::tabs_changed(false),
                    _ => {}
                }
                true
            });
        }
        web_dirty
    });

    // Kept for the life of the process.
    std::mem::forget(config::subscribe_to_config_reload(|| {
        follow_config();
        true
    }));
    follow_config();
}

/// Start the bridge if remote access is on and it is not running.
fn follow_config() {
    use std::sync::atomic::Ordering;
    if !configuration().remote.enabled {
        if !RUNNING.load(Ordering::SeqCst) {
            // A state file left by an earlier run would tell `kaku remote`
            // that sharing is on.
            remove_state_unless_live_owner(&state_path());
        }
        return;
    }
    if !RUNNING.swap(true, Ordering::SeqCst) {
        launch_when_sole();
    }
}

/// One Kaku per data directory serves remote access. A second one (a copy
/// opened from a build folder, or `kaku start` starting another GUI) shares
/// the identity, so it registered with the relay as the same Mac and took
/// the browser over to its own terminals; it also overwrote the state file
/// `kaku remote` reads. It now waits for the first to quit and takes over.
fn launch_when_sole() {
    let path = config::DATA_DIR.join("remote.lock");
    match hold_sole_lock(&SOLE_LOCK, &path) {
        Ok(true) => launch(),
        Ok(false) => {
            log::info!(
                "kaku-remote: another Kaku serves remote access; this one takes over when it quits"
            );
            let spawned = std::thread::Builder::new()
                .name("kaku-remote-wait".to_string())
                .spawn(move || match wait_sole_lock(&path) {
                    Ok(lock) => {
                        let _ = SOLE_LOCK.set(lock);
                        if configuration().remote.enabled {
                            launch();
                        } else {
                            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    Err(e) => log::warn!("kaku-remote: {e:#}"),
                });
            if let Err(e) = spawned {
                log::warn!("kaku-remote: cannot wait for remote access: {e}");
            }
        }
        Err(e) => {
            // Without a lock file nothing can tell two copies apart; serve
            // anyway rather than leave remote access off.
            log::warn!("kaku-remote: {e:#}");
            launch();
        }
    }
}

fn open_lock(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).context("create data dir")?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("open {}", path.display()))
}

/// Whether this process holds the lock, taking it when no other process
/// does. Once taken it stays in `held`, so a later call reuses it.
fn hold_sole_lock(
    held: &std::sync::OnceLock<std::fs::File>,
    path: &std::path::Path,
) -> anyhow::Result<bool> {
    if held.get().is_some() {
        return Ok(true);
    }
    match try_sole_lock(path)? {
        Some(file) => {
            let _ = held.set(file);
            Ok(true)
        }
        None => Ok(false),
    }
}

/// The lock if no other process holds it. It is released when the returned
/// file closes, which the OS also does for a Kaku that crashed.
fn try_sole_lock(path: &std::path::Path) -> anyhow::Result<Option<std::fs::File>> {
    use std::os::unix::io::AsRawFd;
    let file = open_lock(path)?;
    // SAFETY: flock on a descriptor this function owns.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(err).context("lock remote access")
    }
}

fn wait_sole_lock(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let file = open_lock(path)?;
    loop {
        // SAFETY: flock on a descriptor this function owns.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
            return Ok(file);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err).context("wait for remote access");
        }
    }
}

/// Resolves once remote access is turned off.
async fn turned_off() {
    while configuration().remote.enabled {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

fn launch() {
    let cfg = configuration();
    let port = cfg.remote.port;
    let tunnel = cfg.remote.tunnel;
    let tunnel_url = match cfg.remote.tunnel_url.trim() {
        "" => DEFAULT_RELAY.to_string(),
        url => url.to_string(),
    };
    let token = get_or_init_token();
    let web_dirty = WEB_DIRTY.get().expect("start() sets it").clone();
    // The status left by an earlier run (say "remote access is off") must
    // not stand in for this one's first attempt.
    let _ = std::fs::remove_file(relay_status_path());

    log::info!("kaku-remote: starting on 127.0.0.1:{}", port);

    let tunnel_relay_opt: Option<String> = if tunnel { Some(tunnel_url) } else { None };
    std::thread::Builder::new()
        .name("kaku-remote".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("kaku-remote tokio runtime");

            let relay_for_status = tunnel_relay_opt.clone();
            rt.block_on(async move {
                tokio::select! {
                    _ = serve_all(port, token, tunnel_relay_opt, web_dirty) => {}
                    _ = turned_off() => log::info!("kaku-remote: remote access turned off"),
                }
            });
            // Dropping the runtime ends the relay link and every session.
            drop(rt);
            remove_state_unless_live_owner(&state_path());
            if let Some(relay) = relay_for_status {
                record_relay_status(&relay, false, Some("remote access is off".into()));
            }
            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
            // Turned back on while this one was stopping.
            follow_config();
        })
        .expect("spawn kaku-remote thread");
}

/// Bind the local page's port, then record the state `kaku remote` reads.
/// The token and port go into the state only once the port is Kaku's: with
/// another app (another account, a sandboxed one) holding it, the printed
/// link would hand that app the token and a page of its own to type into.
/// Port 0 then says the local page is not served; the relay link still is.
async fn bind_and_record(
    path: &std::path::Path,
    addr: SocketAddr,
    token: &str,
    tunnel_relay: Option<&str>,
) -> Option<tokio::net::TcpListener> {
    match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => {
            write_state_at(path, addr.port(), token, tunnel_relay);
            Some(listener)
        }
        Err(e) => {
            log::error!("kaku-remote: failed to bind {addr}: {e}");
            write_state_at(path, 0, "", tunnel_relay);
            None
        }
    }
}

async fn serve_all(
    port: u16,
    token: &'static str,
    tunnel_relay_opt: Option<String>,
    web_dirty: web::WebDirty,
) {
    if let Some(relay_url) = tunnel_relay_opt.clone() {
        tokio::spawn(share::run(relay_url, web_dirty.clone()));
    }

    let app = Router::new()
        .route("/", get(web::route_index))
        .route("/assets/{name}", get(web::route_asset))
        .route("/web/ws", get(web::route_ws))
        .with_state(web_dirty)
        .layer(axum::middleware::from_fn_with_state(port, require_own_host));

    // The relay link does not depend on the local listener, so a busy port
    // must not take it down with this task.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));

    let Some(listener) =
        bind_and_record(&state_path(), addr, token, tunnel_relay_opt.as_deref()).await
    else {
        return std::future::pending().await;
    };
    log::info!("kaku-remote: listening on http://{}", addr);
    // Keystrokes and frames are small writes; Nagle would hold one back
    // until the previous is acknowledged, as the relay already avoids on its
    // own sockets.
    let listener = listener.tap_io(|tcp| {
        let _ = tcp.set_nodelay(true);
    });
    if let Err(e) = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    {
        log::error!("kaku-remote: server error: {e}");
    }
    std::future::pending().await
}

#[cfg(test)]
mod relay_status_tests {
    use super::*;

    /// Another app on the port must not be handed the token in the link
    /// `kaku remote` prints.
    #[tokio::test]
    async fn a_port_held_by_another_app_keeps_the_token_out_of_the_state() {
        let squatter = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = squatter.local_addr().unwrap();
        let path =
            std::env::temp_dir().join(format!("kaku-remote-squat-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert!(bind_and_record(&path, addr, "secret-token", Some("wss://relay"))
            .await
            .is_none());
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(state["port"], 0);
        assert_eq!(state["token"], "");
        assert_eq!(state["tunnel_relay"], "wss://relay");
        drop(squatter);
        // Free, the port and token are recorded.
        assert!(bind_and_record(&path, addr, "secret-token", None)
            .await
            .is_some());
        let state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(state["port"], addr.port());
        assert_eq!(state["token"], "secret-token");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn only_one_kaku_per_data_dir_serves_remote_access() {
        let dir = std::env::temp_dir().join(format!("kaku-remote-lock-{}", std::process::id()));
        let path = dir.join("remote.lock");
        let first = try_sole_lock(&path)
            .unwrap()
            .expect("the first copy serves");
        // flock locks belong to the open file, so a second open in this
        // process stands in for a second Kaku.
        assert!(try_sole_lock(&path).unwrap().is_none());
        let (tx, rx) = std::sync::mpsc::channel();
        let waiting = path.clone();
        std::thread::spawn(move || tx.send(wait_sole_lock(&waiting).is_ok()).unwrap());
        assert!(rx
            .recv_timeout(std::time::Duration::from_millis(200))
            .is_err());
        drop(first);
        assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_kaku_with_remote_off_leaves_a_running_kakus_state_file() {
        let dir = std::env::temp_dir().join(format!("kaku-remote-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kaku-remote.json");
        let write = |pid: Option<u32>| {
            let mut state = serde_json::json!({"port": 9988, "token": "t"});
            if let Some(pid) = pid {
                state["pid"] = pid.into();
            }
            std::fs::write(&path, state.to_string()).unwrap();
        };

        // Another Kaku that is still running keeps its file.
        let mut serving = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        write(Some(serving.id()));
        remove_state_unless_live_owner(&path);
        assert!(path.exists(), "a running Kaku lost its state file");

        // Once it has exited, the file is stale.
        serving.kill().unwrap();
        serving.wait().unwrap();
        remove_state_unless_live_owner(&path);
        assert!(!path.exists());

        // This Kaku removes its own file, and so does one written before
        // the file recorded a pid.
        write(Some(std::process::id()));
        remove_state_unless_live_owner(&path);
        assert!(!path.exists());
        write(None);
        remove_state_unless_live_owner(&path);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn turning_remote_access_back_on_reuses_this_kakus_lock() {
        let dir = std::env::temp_dir().join(format!("kaku-remote-relock-{}", std::process::id()));
        let path = dir.join("remote.lock");
        let held = std::sync::OnceLock::new();
        assert!(hold_sole_lock(&held, &path).unwrap());
        // Off and on again in the same Kaku: it must not wait on itself.
        assert!(hold_sole_lock(&held, &path).unwrap());
        // Another Kaku still waits.
        let other = std::sync::OnceLock::new();
        assert!(!hold_sole_lock(&other, &path).unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_link_failing_over_and_over_reads_as_down_since_it_fell() {
        let up = next_relay_status(None, "wss://r", true, None, 100, 7);
        assert_eq!(up.since, 100);
        let down = next_relay_status(Some(&up), "wss://r", false, Some("reset".into()), 200, 7);
        assert_eq!((down.since, down.last_error.as_str()), (200, "reset"));
        let still_down = next_relay_status(
            Some(&down),
            "wss://r",
            false,
            Some("timed out".into()),
            230,
            7,
        );
        assert_eq!(
            (still_down.since, still_down.last_error.as_str()),
            (200, "timed out")
        );
        // A new Kaku, or another relay, starts its own clock.
        assert_eq!(
            next_relay_status(Some(&down), "wss://r", false, None, 300, 8).since,
            300
        );
        assert_eq!(
            next_relay_status(Some(&down), "wss://x", false, None, 300, 7).since,
            300
        );
    }

    #[test]
    fn an_access_code_refusal_is_told_apart() {
        let refused = |why: &str| {
            next_relay_status(
                None,
                "wss://r",
                false,
                Some(format!("relay refused this Mac (401 Unauthorized): {why}")),
                1,
                7,
            )
        };
        assert!(refused("access code required").needs_access_code());
        assert!(refused("wrong access code").needs_access_code());
        assert!(!refused("registration token refused").needs_access_code());
        assert!(!next_relay_status(None, "wss://r", true, None, 1, 7).needs_access_code());
        // Every attempt is stamped, even one that changes nothing else.
        let again = next_relay_status(
            Some(&refused("wrong access code")),
            "wss://r",
            false,
            Some("x".into()),
            9,
            7,
        );
        assert_eq!(again.checked, 9);
    }

    #[test]
    fn only_a_running_writer_makes_the_status_current() {
        let mine = next_relay_status(None, "wss://r", true, None, 0, std::process::id());
        assert!(mine.is_current());
        let gone = RelayStatus { pid: 0, ..mine };
        assert!(!gone.is_current());
    }
}

#[cfg(test)]
mod host_guard_tests {
    use super::*;

    #[test]
    fn only_loopback_names_are_accepted() {
        let ok = |host: &str| host_allowed(host, 9988);
        assert!(ok("127.0.0.1:9988"));
        assert!(ok("localhost:9988"));
        assert!(ok("[::1]:9988"));
        // A rebound name, another port, a LAN address, a missing header.
        assert!(!ok("evil.example:9988"));
        assert!(!ok("127.0.0.1:9989"));
        assert!(!ok("192.168.1.5:9988"));
        assert!(!ok(""));
    }

    #[test]
    fn secrets_compare_whole() {
        assert!(same_secret("abc123", "abc123"));
        assert!(!same_secret("abc124", "abc123"));
        assert!(!same_secret("abc12", "abc123"));
        assert!(!same_secret("", "abc123"));
    }
}

