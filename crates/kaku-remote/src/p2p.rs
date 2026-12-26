//! A direct path between the page and this Mac beside the relay: a WebRTC
//! data channel the page offers once it is connected. The offer and answer
//! travel inside the session, so through the relay they are sealed end to
//! end and carry each side's DTLS fingerprint; the relay cannot put itself
//! in the middle. Once the channel opens, the session's interactive replies
//! take it, and page messages arriving on it join the relay's. Files stay on the relay. If the channel closes, both
//! go back to the relay.
//!
//! Every relay hop costs a round trip to the relay's region; a direct path
//! on the same network or across a friendly NAT skips it (maintainer,
//! 2026-10-21, asking for the simplest direct path to test; on 2026-10-22
//! for every session, terminal included). Both sides ask public STUN
//! servers for their address as the internet sees it, so two Macs or
//! browsers behind ordinary home NATs can punch through to each other.
use crate::queue;
use parking_lot::Mutex;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// One message for the page, split into pieces no larger than this: a
/// keyframe is larger than some browsers take in one data channel message.
const PIECE: usize = 16 * 1024;
/// Data the channel may hold unsent before the session waits, so a slow path
/// pushes back on the session instead of piling up here.
const MAX_BUFFERED: usize = 1024 * 1024;
/// How long a direct path may take to open before the page's offer is
/// dropped and the relay carries on alone.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Public STUN servers asked for each socket's address as the internet sees
/// it, the same ones the page asks. None in tests, which stay offline.
/// Xiaomi's answers inside mainland China within about 40 ms, where Google's
/// sometimes never does and Cloudflare's takes about 220 ms (2026-10-26).
const STUN_SERVERS: &[&str] = if cfg!(test) { &[] } else { PUBLIC_STUN };
const PUBLIC_STUN: &[&str] = &[
    "stun.cloudflare.com:3478",
    "stun.l.google.com:19302",
    "stun.miwifi.com:3478",
];
/// How long the answer waits for them, DNS included; a server that has not
/// answered by then leaves that socket with its host address only.
const STUN_WAIT: Duration = Duration::from_millis(800);
const STUN_MAGIC: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];

/// A JSON text message for the page.
type Outgoing = Vec<u8>;

/// The open direct path: its number, which the page's messages about it
/// carry, and where the session's messages for it go.
#[derive(Clone)]
struct Path {
    id: u64,
    tx: mpsc::Sender<Outgoing>,
}
type Slot = Arc<Mutex<Option<Path>>>;

/// The page's messages about the direct path: `rtc_offer` starts one,
/// `rtc_ready` says the page sends on it from here on, `rtc_close` says the
/// page gave it up.
#[derive(serde::Deserialize)]
struct Control {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    sdp: String,
    #[serde(default)]
    id: u64,
}

fn control(text: &str) -> Option<Control> {
    if !text.contains("\"rtc_") {
        return None;
    }
    serde_json::from_str::<Control>(text)
        .ok()
        .filter(|c| c.kind.starts_with("rtc_"))
}

/// The last message sent by the relay before moving to path `id`, so the
/// page takes what comes on the path only after what was already on the way
/// through the relay. Keeps `"lane": "text"` for cached pages.
fn ready_text(id: u64) -> String {
    serde_json::json!({ "type": "rtc_ready", "lane": "text", "id": id }).to_string()
}

/// Messages the page sent on the path before its `rtc_ready` came through
/// the relay are held at most this many; past it the page is not following
/// the order and they go on.
const MAX_HELD: usize = 1024;

/// Put a direct path beside the session's own: returns the inbox and outbox
/// the session uses instead.
pub(crate) fn wrap(
    inbox: mpsc::Receiver<String>,
    outbox: queue::Sender<String>,
) -> (mpsc::Receiver<String>, queue::Sender<String>) {
    let (session_in, session_out, _direct) = wrap_inner(inbox, outbox);
    (session_in, session_out)
}

fn wrap_inner(
    mut inbox: mpsc::Receiver<String>,
    outbox: queue::Sender<String>,
) -> (mpsc::Receiver<String>, queue::Sender<String>, Slot) {
    let (inner_in, session_in) = mpsc::channel::<String>(64);
    let (session_out, inner_out) = queue::channel::<String>(64);
    let direct: Slot = Arc::new(Mutex::new(None));

    // The page's messages, from the relay and from the path, in one order:
    // what came on the path waits for the page's `rtc_ready` on the relay,
    // after everything it sent there before.
    {
        let direct = direct.clone();
        let outbox = outbox.clone();
        let (from_path, mut on_path) = mpsc::channel::<(u64, String)>(64);
        tokio::spawn(async move {
            let mut current: Option<(u64, tokio::task::JoinHandle<()>)> = None;
            let mut last_id = 0u64;
            let mut ready = false;
            let mut held: Vec<String> = Vec::new();
            loop {
                let (text, from) = tokio::select! {
                    got = inbox.recv() => match got {
                        Some(text) => (text, None),
                        None => break,
                    },
                    Some((id, text)) = on_path.recv() => (text, Some(id)),
                };
                let current_id = current.as_ref().map(|(id, _)| *id);
                if let Some(id) = from {
                    if current_id != Some(id) {
                        continue;
                    }
                    if !ready && held.len() < MAX_HELD {
                        held.push(text);
                        continue;
                    }
                } else if let Some(c) = control(&text) {
                    match c.kind.as_str() {
                        "rtc_offer" => {
                            // A new offer replaces the old path.
                            stop(&mut current, &direct);
                            last_id += 1;
                            ready = false;
                            held.clear();
                            let path = answer(last_id, &c.sdp, &outbox, &from_path, &direct);
                            if let Some(task) = path.await {
                                current = Some((last_id, task));
                            }
                        }
                        "rtc_ready" if current_id == Some(c.id) && !ready => {
                            ready = true;
                            for text in held.drain(..) {
                                if inner_in.send(text).await.is_err() {
                                    break;
                                }
                            }
                        }
                        "rtc_close" if current_id == Some(c.id) => {
                            stop(&mut current, &direct);
                            log::info!("kaku-remote p2p: the page closed the direct path");
                        }
                        _ => {}
                    }
                    continue;
                }
                if inner_in.send(text).await.is_err() {
                    break;
                }
            }
            stop(&mut current, &direct);
        });
    }

    let queue::Receiver {
        mut interactive,
        mut bulk,
        ..
    } = inner_out;
    {
        let direct = direct.clone();
        let outbox = outbox.clone();
        tokio::spawn(async move {
            let mut on = None;
            while let Some(text) = interactive.recv().await {
                let path = direct.lock().clone();
                let text = match path {
                    Some(path) => {
                        if on != Some(path.id) {
                            if outbox.send(ready_text(path.id)).await.is_err() {
                                break;
                            }
                            on = Some(path.id);
                        }
                        match path.tx.send(text.into_bytes()).await {
                            Ok(()) => continue,
                            Err(mpsc::error::SendError(bytes)) => {
                                on = None;
                                String::from_utf8(bytes).unwrap_or_default()
                            }
                        }
                    }
                    None => {
                        on = None;
                        text
                    }
                };
                if outbox.send(text).await.is_err() {
                    break;
                }
            }
        });
    }
    {
        let outbox = outbox.clone();
        tokio::spawn(async move {
            while let Some(text) = bulk.recv().await {
                if outbox.send_bulk(text).await.is_err() {
                    break;
                }
            }
        });
    }
    (session_in, session_out, direct)
}

/// End the current path, if any, and stop sending on it.
fn stop(current: &mut Option<(u64, tokio::task::JoinHandle<()>)>, direct: &Slot) {
    let Some((id, task)) = current.take() else {
        return;
    };
    task.abort();
    let mut slot = direct.lock();
    if slot.as_ref().is_some_and(|p| p.id == id) {
        *slot = None;
    }
}

/// Answer the page's offer through the session and start path `id`.
async fn answer(
    id: u64,
    sdp: &str,
    outbox: &queue::Sender<String>,
    from_path: &mpsc::Sender<(u64, String)>,
    direct: &Slot,
) -> Option<tokio::task::JoinHandle<()>> {
    let started = match start(sdp).await {
        Ok(started) => started,
        Err(e) => {
            log::info!("kaku-remote p2p: no direct path: {e:#}");
            let closed = serde_json::json!({ "type": "rtc_closed", "id": id }).to_string();
            let _ = outbox.send(closed).await;
            return None;
        }
    };
    let (rtc, sockets, answer) = started;
    let reply = serde_json::json!({ "type": "rtc_answer", "sdp": answer, "id": id }).to_string();
    outbox.send(reply).await.ok()?;
    let ends = Ends {
        id,
        outbox: outbox.clone(),
        from_path: from_path.clone(),
        direct: direct.clone(),
    };
    Some(tokio::spawn(run(rtc, sockets, ends)))
}

async fn start(sdp: &str) -> anyhow::Result<(Rtc, Sockets, String)> {
    let offer = SdpOffer::from_sdp_string(sdp)?;
    let sockets = Sockets::bind(&local_ips()).await?;
    let mut rtc = RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        // For the selected pair, which the log names once the path opens.
        .set_stats_interval(Some(Duration::from_secs(1)))
        .build(Instant::now());
    for local in sockets.locals() {
        rtc.add_local_candidate(Candidate::host(local, "udp")?);
    }
    for &(public, base) in &sockets.reflexive {
        if let Ok(candidate) = Candidate::server_reflexive(public, base, "udp") {
            rtc.add_local_candidate(candidate);
        }
    }
    let answer = rtc.sdp_api().accept_offer(offer)?;
    log::info!(
        "kaku-remote p2p: offering {} local and {} public addresses for the page's {}",
        sockets.sockets.len(),
        sockets.reflexive.len(),
        candidate_summary(sdp)
    );
    Ok((rtc, sockets, answer.to_sdp_string()))
}

/// What kinds of candidates the page's offer carries, for the log: counts
/// only, so diagnostic bundles hold no addresses.
fn candidate_summary(sdp: &str) -> String {
    let (mut host, mut mdns, mut public, mut relayed) = (0, 0, 0, 0);
    for line in sdp.lines().filter(|l| l.starts_with("a=candidate")) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let kind = fields
            .iter()
            .position(|&f| f == "typ")
            .and_then(|i| fields.get(i + 1));
        match kind {
            Some(&"host") if fields.get(4).is_some_and(|a| a.ends_with(".local")) => mdns += 1,
            Some(&"host") => host += 1,
            Some(&"srflx") | Some(&"prflx") => public += 1,
            Some(&"relay") => relayed += 1,
            _ => {}
        }
    }
    format!("{host} local, {mdns} mDNS, {public} public and {relayed} relayed candidates")
}

/// The Mac's IPv4 and global unicast IPv6 addresses a peer may reach directly.
/// Left out: loopback, link-local, ULA, and 198.18.0.0/15, where proxy apps in
/// TUN mode (Stash, Clash) put a fake interface that no peer can reach.
/// Tailscale's 100.64/10 stays, and global IPv6 unicast enables direct P2P
/// across cellular CGNAT networks. Each comes with its interface index for
/// `Sockets::bind`.
fn local_ips() -> Vec<(IpAddr, u32)> {
    let mut ipv4s = Vec::new();
    let mut ipv6s = Vec::new();
    // SAFETY: getifaddrs hands back a list that stays valid until
    // freeifaddrs, and every pointer read is checked for null first.
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return Vec::new();
        }
        let mut at = head;
        while !at.is_null() {
            let ifa = &*at;
            let up = ifa.ifa_flags & libc::IFF_UP as u32 != 0
                && ifa.ifa_flags & libc::IFF_LOOPBACK as u32 == 0;
            if up && !ifa.ifa_addr.is_null() {
                let family = i32::from((*ifa.ifa_addr).sa_family);
                if family == libc::AF_INET {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = IpAddr::V4(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
                    let index = libc::if_nametoindex(ifa.ifa_name);
                    if reachable_ip(ip) && !ipv4s.iter().any(|&(known, _)| known == ip) {
                        ipv4s.push((ip, index));
                    }
                } else if family == libc::AF_INET6 {
                    let sin6 = &*(ifa.ifa_addr as *const libc::sockaddr_in6);
                    let ip = IpAddr::V6(std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr));
                    let index = libc::if_nametoindex(ifa.ifa_name);
                    if reachable_ip(ip) && !ipv6s.iter().any(|&(known, _)| known == ip) {
                        ipv6s.push((ip, index));
                    }
                }
            }
            at = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    ipv4s.truncate(4);
    ipv6s.truncate(2);
    ipv4s.extend(ipv6s);
    ipv4s
}

fn reachable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => reachable(v4),
        IpAddr::V6(v6) => reachable_v6(v6),
    }
}

fn reachable_v6(ip: std::net::Ipv6Addr) -> bool {
    let seg = ip.segments();
    // Global unicast (2000::/3), excluding documentation (2001:db8::/32).
    (seg[0] & 0xe000) == 0x2000 && !(seg[0] == 0x2001 && seg[1] == 0x0db8)
}

fn reachable(ip: Ipv4Addr) -> bool {
    !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || proxy_fake(ip))
}

/// 198.18.0.0/15, where proxy apps in TUN mode put their fake interface and
/// fake DNS answers.
fn proxy_fake(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && b & 0xfe == 18
}

/// One UDP socket per address, and the datagrams they hear.
struct Sockets {
    sockets: Vec<Arc<UdpSocket>>,
    /// Each socket's address as the internet sees it, where that differs
    /// from its own, beside its own.
    reflexive: Vec<(SocketAddr, SocketAddr)>,
    heard: mpsc::Receiver<(SocketAddr, SocketAddr, Vec<u8>)>,
    readers: Vec<tokio::task::JoinHandle<()>>,
}

impl Sockets {
    async fn bind(ips: &[(IpAddr, u32)]) -> anyhow::Result<Self> {
        let (tx, heard) = mpsc::channel(256);
        let mut sockets = Vec::new();
        for &(ip, index) in ips {
            let Ok(socket) = UdpSocket::bind(SocketAddr::new(ip, 0)).await else {
                continue;
            };
            pin_to_interface(&socket, ip, index);
            sockets.push(Arc::new(socket));
        }
        anyhow::ensure!(!sockets.is_empty(), "no local address");
        // Before the readers start, so the servers' answers reach us and
        // not the connection.
        let reflexive = reflexive_all(&sockets, STUN_SERVERS).await;
        let mut readers = Vec::new();
        for socket in &sockets {
            let local = socket.local_addr()?;
            let reader = socket.clone();
            let tx = tx.clone();
            readers.push(tokio::spawn(async move {
                let mut buf = vec![0u8; 2048];
                while let Ok((n, source)) = reader.recv_from(&mut buf).await {
                    if tx.send((local, source, buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
            }));
        }
        Ok(Self {
            sockets,
            reflexive,
            heard,
            readers,
        })
    }

    fn locals(&self) -> Vec<SocketAddr> {
        self.sockets
            .iter()
            .filter_map(|s| s.local_addr().ok())
            .collect()
    }

    fn send(&self, from: SocketAddr, to: SocketAddr, bytes: &[u8]) {
        let socket = self
            .sockets
            .iter()
            .find(|s| s.local_addr().ok() == Some(from))
            .unwrap_or(&self.sockets[0]);
        let _ = socket.try_send_to(bytes, to);
    }
}

impl Drop for Sockets {
    fn drop(&mut self) {
        for reader in &self.readers {
            reader.abort();
        }
    }
}

/// Send this socket's datagrams out of the interface that owns its address.
/// A proxy app in TUN mode (Stash, Clash) otherwise takes them through its
/// tunnel: binding the address alone does not stop that, STUN then saw the
/// proxy's exit or nothing within `STUN_WAIT`, and a path that did open ran
/// through the proxy's UDP relay at seconds of round trip (2026-10-26). Only
/// these sockets are affected; the relay link and other apps keep the proxy.
fn pin_to_interface(socket: &UdpSocket, ip: IpAddr, index: u32) {
    use std::os::fd::AsRawFd;
    if index == 0 {
        return;
    }
    let (level, opt) = match ip {
        IpAddr::V4(_) => (libc::IPPROTO_IP, libc::IP_BOUND_IF),
        IpAddr::V6(_) => (libc::IPPROTO_IPV6, libc::IPV6_BOUND_IF),
    };
    let value = index as libc::c_int;
    // SAFETY: the fd belongs to `socket`, and both IP_BOUND_IF and IPV6_BOUND_IF take a c_int.
    let set = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            opt,
            (&value as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if set != 0 {
        log::info!(
            "kaku-remote p2p: cannot pin a socket to its interface: {}",
            std::io::Error::last_os_error()
        );
    }
}

/// Ask the STUN servers about every socket at once, within `STUN_WAIT`.
/// Each socket keeps what it learned by then: a socket that cannot reach
/// the servers (a Parallels bridge, once sockets are pinned to their
/// interface) must not cost the others their answers.
async fn reflexive_all(
    sockets: &[Arc<UdpSocket>],
    names: &[&str],
) -> Vec<(SocketAddr, SocketAddr)> {
    if names.is_empty() {
        return Vec::new();
    }
    let deadline = tokio::time::Instant::now() + STUN_WAIT;
    let mut servers_v4 = Vec::new();
    let mut servers_v6 = Vec::new();
    for name in names {
        if let Ok(Ok(found)) =
            tokio::time::timeout_at(deadline, tokio::net::lookup_host(name)).await
        {
            let all: Vec<SocketAddr> = found.collect();
            let found_v4: Vec<SocketAddr> = all.iter().copied().filter(|a| a.is_ipv4()).collect();
            let real_v4 = |a: &&SocketAddr| !matches!(a.ip(), IpAddr::V4(v4) if proxy_fake(v4));
            match found_v4.iter().find(real_v4) {
                Some(&server) => servers_v4.push(server),
                // The sockets are pinned past the proxy, so a fake address
                // from its DNS leads nowhere.
                None if !found_v4.is_empty() => log::info!(
                    "kaku-remote p2p: {name} resolves only to a proxy's fake address, skipped"
                ),
                None => {}
            }
            if let Some(&server_v6) = all
                .iter()
                .find(|a| matches!(a.ip(), IpAddr::V6(v6) if reachable_v6(v6)))
            {
                servers_v6.push(server_v6);
            }
        }
    }
    let asks = sockets.iter().map(|socket| {
        let servers_v4 = &servers_v4;
        let servers_v6 = &servers_v6;
        async move {
            let base = socket.local_addr().ok()?;
            let servers = if base.is_ipv4() {
                servers_v4
            } else {
                servers_v6
            };
            let public = tokio::time::timeout_at(deadline, reflexive(socket, servers))
                .await
                .ok()??;
            (public != base && reachable_public(public.ip())).then_some((public, base))
        }
    });
    futures_util::future::join_all(asks)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// The network a selected pair crosses, named by the page's address: the
/// same LAN, Tailscale, or the internet.
fn path_kind(remote: IpAddr) -> &'static str {
    match remote {
        IpAddr::V4(v4) if v4.is_private() => "the local network",
        IpAddr::V4(v4) if v4.octets()[0] == 100 && v4.octets()[1] & 0xc0 == 64 => "Tailscale",
        _ => "the internet",
    }
}

fn reachable_public(ip: IpAddr) -> bool {
    reachable_ip(ip)
}

/// This socket's address as the STUN servers see it: a binding request to
/// each, sent again every 300 ms, and the first answer that matches it.
async fn reflexive(socket: &UdpSocket, servers: &[SocketAddr]) -> Option<SocketAddr> {
    if servers.is_empty() {
        return None;
    }
    let id: [u8; 12] = std::array::from_fn(|_| fastrand::u8(..));
    let request = binding_request(&id);
    let mut buf = [0u8; 512];
    loop {
        for &server in servers {
            let _ = socket.send_to(&request, server).await;
        }
        let resend = tokio::time::Instant::now() + Duration::from_millis(300);
        while let Ok(got) = tokio::time::timeout_at(resend, socket.recv_from(&mut buf)).await {
            let (n, _) = got.ok()?;
            if let Some(public) = mapped_address(&buf[..n], &id) {
                return Some(public);
            }
        }
    }
}

fn binding_request(id: &[u8; 12]) -> [u8; 20] {
    let mut request = [0u8; 20];
    request[1] = 0x01;
    request[4..8].copy_from_slice(&STUN_MAGIC);
    request[8..].copy_from_slice(id);
    request
}

/// The XOR-MAPPED-ADDRESS of a successful binding response to request
/// `id`, supporting both IPv4 (0x01) and IPv6 (0x02) per RFC 5389.
fn mapped_address(msg: &[u8], id: &[u8; 12]) -> Option<SocketAddr> {
    if msg.len() < 20 || msg[..2] != [0x01, 0x01] || msg[4..8] != STUN_MAGIC || msg[8..20] != id[..]
    {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([msg[2], msg[3]]));
    let body = msg.get(20..20 + len)?;
    let mut at = 0;
    while at + 4 <= body.len() {
        let kind = u16::from_be_bytes([body[at], body[at + 1]]);
        let size = usize::from(u16::from_be_bytes([body[at + 2], body[at + 3]]));
        let value = body.get(at + 4..at + 4 + size)?;
        if kind == 0x0020 && size >= 8 && value[1] == 0x01 {
            let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
            let ip = u32::from_be_bytes([value[4], value[5], value[6], value[7]])
                ^ u32::from_be_bytes(STUN_MAGIC);
            return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port));
        }
        if kind == 0x0020 && size >= 20 && value[1] == 0x02 {
            let port = u16::from_be_bytes([value[2], value[3]]) ^ 0x2112;
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&STUN_MAGIC);
            mask[4..].copy_from_slice(id);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = value[4 + i] ^ mask[i];
            }
            return Some(SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::from(octets)),
                port,
            ));
        }
        at += 4 + size.div_ceil(4) * 4;
    }
    None
}

/// Pieces of one text message: a flag byte (1 last, 2 text, kept for wire
/// compatibility with cached pages) and up to `PIECE` bytes in all.
fn pieces(bytes: &[u8]) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = if bytes.is_empty() {
        vec![&[][..]]
    } else {
        bytes.chunks(PIECE - 1).collect()
    };
    let last = chunks.len() - 1;
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let mut piece = Vec::with_capacity(chunk.len() + 1);
            piece.push(2 | u8::from(i == last));
            piece.extend_from_slice(chunk);
            piece
        })
        .collect()
}

/// What a path needs beyond its connection: where the page's messages on it
/// go, and who to tell when it ends.
struct Ends {
    id: u64,
    outbox: queue::Sender<String>,
    from_path: mpsc::Sender<(u64, String)>,
    direct: Slot,
}

/// Run path `ends.id` until it ends, then go back to the relay and tell the
/// page, which otherwise keeps sending on a channel nobody reads until its
/// browser notices, about 30 seconds later.
async fn run(rtc: Rtc, sockets: Sockets, ends: Ends) {
    let began = Instant::now();
    let mut sent = 0u64;
    let mut opened = false;
    let why = carry(rtc, sockets, &ends, began, &mut sent, &mut opened).await;
    {
        let mut slot = ends.direct.lock();
        if slot.as_ref().is_some_and(|p| p.id == ends.id) {
            *slot = None;
        }
    }
    if opened {
        log::info!(
            "kaku-remote p2p: direct path closed after {} s, {} KB sent: {why}",
            began.elapsed().as_secs(),
            sent / 1024
        );
    } else {
        log::info!("kaku-remote p2p: no direct path: {why}");
    }
    let closed = serde_json::json!({ "type": "rtc_closed", "id": ends.id }).to_string();
    let _ = ends.outbox.send(closed).await;
}

/// The path's loop; returns why it ended.
async fn carry(
    mut rtc: Rtc,
    mut sockets: Sockets,
    ends: &Ends,
    began: Instant,
    sent: &mut u64,
    opened: &mut bool,
) -> String {
    let (tx, mut rx) = mpsc::channel::<Outgoing>(8);
    let mut channel: Option<ChannelId> = None;
    let mut pending: std::collections::VecDeque<Vec<u8>> = Default::default();
    // The kind of network the selected pair runs over, once logged.
    let mut logged_kind: Option<&str> = None;
    loop {
        // Hand the channel what it can take.
        if let Some(id) = channel {
            while let Some(piece) = pending.front() {
                let Some(mut ch) = rtc.channel(id) else { break };
                if ch.buffered_amount() > MAX_BUFFERED || !matches!(ch.write(true, piece), Ok(true))
                {
                    break;
                }
                *sent += piece.len() as u64;
                pending.pop_front();
            }
        }
        let deadline = loop {
            match rtc.poll_output() {
                Ok(Output::Timeout(at)) => break at,
                Ok(Output::Transmit(t)) => sockets.send(t.source, t.destination, &t.contents),
                Ok(Output::Event(event)) => match event {
                    Event::ChannelOpen(id, _) => {
                        channel = Some(id);
                        *opened = true;
                        *ends.direct.lock() = Some(Path {
                            id: ends.id,
                            tx: tx.clone(),
                        });
                        log::info!(
                            "kaku-remote p2p: direct path open in {} ms",
                            began.elapsed().as_millis()
                        );
                    }
                    Event::ChannelData(data) => {
                        if let Ok(text) = String::from_utf8(data.data) {
                            if ends.from_path.send((ends.id, text)).await.is_err() {
                                return "the session ended".into();
                            }
                        }
                    }
                    Event::ChannelClose(_) => return "the channel closed".into(),
                    Event::PeerStats(stats) if channel.is_some() => {
                        if let Some(pair) = stats.selected_candidate_pair {
                            let kind = path_kind(pair.remote.addr.ip());
                            if logged_kind != Some(kind) {
                                logged_kind = Some(kind);
                                log::info!(
                                    "kaku-remote p2p: direct path runs over {kind}, {} ms round trip",
                                    pair.current_round_trip_time
                                        .map_or("unknown".into(), |rtt| rtt.as_millis().to_string())
                                );
                            }
                        }
                    }
                    // The page offers again when it can; a path that comes
                    // back on its own would need the lanes ordered again.
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                        return "the connection dropped".into()
                    }
                    _ => {}
                },
                Err(e) => return e.to_string(),
            }
        };
        if channel.is_none() && began.elapsed() > CONNECT_TIMEOUT {
            return format!("none within {} s", CONNECT_TIMEOUT.as_secs());
        }
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_secs(1));
        let room = pending.is_empty();
        tokio::select! {
            got = sockets.heard.recv() => {
                let Some((local, source, bytes)) = got else { return "the sockets closed".into() };
                let Ok(contents) = bytes.as_slice().try_into() else { continue };
                let input = Input::Receive(Instant::now(), Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: local,
                    contents,
                });
                // Only datagrams from an address ICE checked, or STUN with
                // this path's credentials. The DTLS server runs without
                // cookies on the understanding that ICE filters first: a
                // stranger's ClientHello sent before the page's took the
                // handshake and the path never opened.
                if !rtc.accepts(&input) {
                    continue;
                }
                if let Err(e) = rtc.handle_input(input) {
                    return e.to_string();
                }
            }
            msg = rx.recv(), if room => {
                let Some(bytes) = msg else { return "the session ended".into() };
                pending.extend(pieces(&bytes));
            }
            _ = tokio::time::sleep(wait) => {
                if let Err(e) = rtc.handle_input(Input::Timeout(Instant::now())) {
                    return e.to_string();
                }
            }
            _ = ends.from_path.closed() => return "the session ended".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_cut_into_flagged_pieces() {
        let big = vec![7u8; PIECE * 2];
        let parts = pieces(&big);
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|p| p.len() <= PIECE));
        assert_eq!(parts.iter().map(|p| p[0]).collect::<Vec<_>>(), [2, 2, 3]);
        assert_eq!(parts.iter().map(|p| p.len() - 1).sum::<usize>(), big.len());
        assert_eq!(pieces(b"{}"), [vec![3, b'{', b'}']]);
        assert_eq!(pieces(b""), [vec![3]]);
    }

    /// A binding response from a stand-in server naming `public`.
    fn binding_response(id: &[u8], public: SocketAddr) -> Vec<u8> {
        let SocketAddr::V4(v4) = public else {
            unreachable!()
        };
        let mut value = vec![0, 0x01];
        value.extend_from_slice(&(v4.port() ^ 0x2112).to_be_bytes());
        value.extend_from_slice(
            &(u32::from(*v4.ip()) ^ u32::from_be_bytes(STUN_MAGIC)).to_be_bytes(),
        );
        // An attribute it does not read comes first, padded to four bytes.
        let mut body = vec![0x80, 0x22, 0, 3, b'k', b'k', b'k', 0];
        body.extend_from_slice(&[0, 0x20, 0, 8]);
        body.extend_from_slice(&value);
        let mut msg = vec![0x01, 0x01];
        msg.extend_from_slice(&(body.len() as u16).to_be_bytes());
        msg.extend_from_slice(&STUN_MAGIC);
        msg.extend_from_slice(id);
        msg.extend_from_slice(&body);
        msg
    }

    #[test]
    fn a_binding_response_names_the_mapped_address() {
        let id = [5u8; 12];
        let public: SocketAddr = "203.0.113.7:40123".parse().unwrap();
        let msg = binding_response(&id, public);
        assert_eq!(mapped_address(&msg, &id), Some(public));
        // Another request's answer, or a cut-short one, names nothing.
        assert_eq!(mapped_address(&msg, &[6u8; 12]), None);
        assert_eq!(mapped_address(&msg[..msg.len() - 2], &id), None);
        let request = binding_request(&id);
        assert_eq!(&request[..8], &[0, 1, 0, 0, 0x21, 0x12, 0xa4, 0x42]);
        assert_eq!(mapped_address(&request, &id), None);
    }

    #[tokio::test]
    async fn a_socket_learns_its_public_address_from_a_server_that_answers() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let public: SocketAddr = "203.0.113.7:40123".parse().unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            // The first request is lost; the resend is answered.
            server.recv_from(&mut buf).await.unwrap();
            let (n, from) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, 20);
            let reply = binding_response(&buf[8..20], public);
            server.send_to(&reply, from).await.unwrap();
        });
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let servers = [silent.local_addr().unwrap(), addr];
        let found =
            tokio::time::timeout(Duration::from_secs(2), reflexive(&socket, &servers)).await;
        assert_eq!(found.unwrap(), Some(public));
    }

    #[tokio::test]
    async fn a_stun_server_at_a_proxys_fake_address_is_not_asked() {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let began = std::time::Instant::now();
        let found = reflexive_all(&[socket], &["198.18.0.9:3478"]).await;
        assert!(found.is_empty());
        assert!(began.elapsed() < STUN_WAIT / 2, "waited on a fake address");
    }

    #[test]
    fn a_path_is_named_by_the_network_it_crosses() {
        let kind = |ip: &str| path_kind(ip.parse().unwrap());
        assert_eq!(kind("192.168.1.20"), "the local network");
        assert_eq!(kind("10.0.0.3"), "the local network");
        assert_eq!(kind("100.101.102.103"), "Tailscale");
        assert_eq!(kind("100.128.0.1"), "the internet");
        assert_eq!(kind("183.129.154.206"), "the internet");
    }

    #[tokio::test]
    async fn every_socket_is_pinned_to_the_interface_of_its_address() {
        use std::os::fd::AsRawFd;
        let ips = local_ips();
        if ips.is_empty() {
            return;
        }
        let sockets = Sockets::bind(&ips).await.unwrap();
        for socket in &sockets.sockets {
            let local = socket.local_addr().unwrap().ip();
            let &(_, index) = ips.iter().find(|(ip, _)| *ip == local).unwrap();
            let mut value: libc::c_int = 0;
            let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            // SAFETY: reads one c_int option from a socket this test owns.
            let got = unsafe {
                libc::getsockopt(
                    socket.as_raw_fd(),
                    libc::IPPROTO_IP,
                    libc::IP_BOUND_IF,
                    (&mut value as *mut libc::c_int).cast(),
                    &mut len,
                )
            };
            assert_eq!(got, 0);
            assert_ne!(index, 0);
            assert_eq!(value as u32, index, "{local} is not pinned");
        }
    }

    #[tokio::test]
    async fn a_socket_the_servers_never_answer_leaves_the_others_their_address() {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap().to_string();
        let public: SocketAddr = "203.0.113.7:40123".parse().unwrap();
        let heard = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let deaf = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let answered = heard.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            // Only one socket gets answers, as when another one is pinned
            // to an interface with no route to the servers.
            while let Ok((_, from)) = server.recv_from(&mut buf).await {
                if from == answered {
                    let reply = binding_response(&buf[8..20], public);
                    let _ = server.send_to(&reply, from).await;
                }
            }
        });
        let found = reflexive_all(&[heard, deaf], &[addr.as_str()]).await;
        assert_eq!(found, vec![(public, answered)]);
    }

    /// The public servers answer from this network: `cargo test -p
    /// kaku-remote public_stun -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn public_stun() {
        let sockets = Sockets::bind(&local_ips()).await.unwrap();
        let found = reflexive_all(&sockets.sockets, PUBLIC_STUN).await;
        println!("locals {:?} reflexive {found:?}", sockets.locals());
        assert!(!found.is_empty());
    }

    /// Drive one side until `done` says so or ten seconds pass.
    async fn drive(
        rtc: &mut Rtc,
        socket: &UdpSocket,
        mut on: impl FnMut(&mut Rtc, Event) -> bool,
    ) -> bool {
        let local = socket.local_addr().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        let mut buf = vec![0u8; 2048];
        while Instant::now() < until {
            let deadline = loop {
                match rtc.poll_output().unwrap() {
                    Output::Timeout(at) => break at,
                    Output::Transmit(t) => {
                        let _ = socket.try_send_to(&t.contents, t.destination);
                    }
                    Output::Event(event) => {
                        if on(rtc, event) {
                            return true;
                        }
                    }
                }
            };
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            tokio::select! {
                got = socket.recv_from(&mut buf) => {
                    let (n, source) = got.unwrap();
                    let input = Input::Receive(Instant::now(), Receive {
                        proto: Protocol::Udp,
                        source,
                        destination: local,
                        contents: buf[..n].try_into().unwrap(),
                    });
                    rtc.handle_input(input).unwrap();
                }
                _ = tokio::time::sleep(wait) => {
                    rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
                }
            }
        }
        false
    }

    /// The session's ends of a wrapped pipe, and the page's side of an
    /// open path.
    struct Opened {
        page: Rtc,
        socket: UdpSocket,
        channel: ChannelId,
        path: u64,
        direct: Slot,
        page_in: mpsc::Sender<String>,
        relay_out: queue::Receiver<String>,
        session_in: mpsc::Receiver<String>,
        session_out: queue::Sender<String>,
    }

    async fn open() -> Option<Opened> {
        open_with(|_| async {}).await
    }

    /// A DTLS ClientHello from a peer nobody negotiated with.
    fn stranger_client_hello() -> Vec<Vec<u8>> {
        let now = Instant::now();
        let cert = dimpl::certificate::generate_self_signed_certificate().unwrap();
        let config = Arc::new(dimpl::Config::builder().build().unwrap());
        let mut dtls = dimpl::Dtls::new_auto(
            config,
            dimpl::DtlsCertificate {
                certificate: cert.certificate,
                private_key: cert.private_key,
            },
            now,
        );
        dtls.set_active(true);
        let _ = dtls.handle_timeout(now);
        let _ = dtls.handle_packet(&[]);
        let mut out = Vec::new();
        let mut buf = vec![0u8; 4096];
        while let dimpl::Output::Packet(p) = dtls.poll_output(&mut buf) {
            out.push(p.to_vec());
        }
        out
    }

    /// Like `open`, running `before` with Kaku's answer before the page
    /// takes it.
    async fn open_with<F, Fut>(before: F) -> Option<Opened>
    where
        F: FnOnce(String) -> Fut,
        Fut: std::future::Future<Output = ()>,
    {
        let &(ip, _) = local_ips().first()?;
        let (page_in, inbox) = mpsc::channel::<String>(8);
        let (outbox, mut relay_out) = queue::channel::<String>(8);
        let (session_in, session_out, direct) = wrap_inner(inbox, outbox);

        // The page's side, offering one channel.
        let socket = UdpSocket::bind(SocketAddr::new(ip, 0)).await.unwrap();
        let mut page = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .build(Instant::now());
        page.add_local_candidate(Candidate::host(socket.local_addr().unwrap(), "udp").unwrap());
        let mut change = page.sdp_api();
        let channel = change.add_channel("kaku".into());
        let (offer, pending) = change.apply().unwrap();
        let offer = serde_json::json!({ "type": "rtc_offer", "sdp": offer.to_sdp_string() });
        page_in.send(offer.to_string()).await.unwrap();

        // The answer comes back on the relay, never to the session.
        let answer = relay_out.recv().await.unwrap();
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["type"], "rtc_answer");
        let path = answer["id"].as_u64().unwrap();
        before(answer["sdp"].as_str().unwrap().to_string()).await;
        let answer =
            str0m::change::SdpAnswer::from_sdp_string(answer["sdp"].as_str().unwrap()).unwrap();
        page.sdp_api().accept_answer(pending, answer).unwrap();
        assert!(
            drive(&mut page, &socket, |_, e| matches!(
                e,
                Event::ChannelOpen(..)
            ))
            .await
        );
        // Kaku's side opens a moment later and publishes the path in `direct`.
        let deadline = Instant::now() + Duration::from_secs(5);
        while direct.lock().is_none() {
            assert!(Instant::now() < deadline, "Kaku side did not open path");
            let _ = tokio::time::timeout(
                Duration::from_millis(20),
                drive(&mut page, &socket, |_, _| false),
            )
            .await;
        }
        Some(Opened {
            page,
            socket,
            channel,
            path,
            direct,
            page_in,
            relay_out,
            session_in,
            session_out,
        })
    }

    /// What the page hears on the path until it has `count` messages.
    async fn heard(o: &mut Opened, count: usize) -> Vec<(bool, Vec<u8>)> {
        let mut got = Vec::new();
        let mut whole = Vec::new();
        assert!(
            drive(&mut o.page, &o.socket, |_, e| {
                if let Event::ChannelData(data) = e {
                    got.extend_from_slice(&data.data[1..]);
                    if data.data[0] & 1 == 1 {
                        whole.push((data.data[0] & 2 == 2, std::mem::take(&mut got)));
                    }
                }
                whole.len() == count
            })
            .await
        );
        whole
    }

    /// Someone on the LAN or the tailnet who sees the path's ports must not
    /// be able to take the handshake before the page's own arrives.
    #[tokio::test]
    async fn a_strangers_handshake_sent_first_does_not_stop_the_path() {
        let opened = open_with(|sdp| async move {
            let stranger = UdpSocket::bind("0.0.0.0:0").await.unwrap();
            let hello = stranger_client_hello();
            assert!(!hello.is_empty());
            for line in sdp.lines().filter(|l| l.starts_with("a=candidate")) {
                let fields: Vec<&str> = line.split_whitespace().collect();
                let Some(Ok(to)) = fields
                    .get(4)
                    .zip(fields.get(5))
                    .map(|(ip, port)| format!("{ip}:{port}").parse::<SocketAddr>())
                else {
                    continue;
                };
                for packet in &hello {
                    let _ = stranger.send_to(packet, to).await;
                }
            }
            // Let Kaku read them before the page starts its own.
            tokio::time::sleep(Duration::from_millis(200)).await;
        })
        .await;
        // `open` asserts the channel opened on both sides.
        let _ = opened;
    }

    #[tokio::test]
    async fn an_offered_channel_carries_text_and_page_messages() {
        let Some(mut o) = open().await else { return };
        let large = format!(
            "{{\"type\":\"frame\",\"data\":\"{}\"}}",
            "x".repeat(40 * 1024)
        );
        o.session_out.send(large.clone()).await.unwrap();
        o.session_out
            .send("{\"type\":\"pong\"}".into())
            .await
            .unwrap();
        let texts = heard(&mut o, 2).await;
        assert_eq!(texts[0], (true, large.into_bytes()));
        assert_eq!(texts[1], (true, b"{\"type\":\"pong\"}".to_vec()));

        // The lane's last word on the relay says it moved, so the page
        // takes the path's messages after those still on the way.
        assert_eq!(o.relay_out.recv().await.unwrap(), ready_text(o.path));

        // What the page sends on the channel waits for its own `rtc_ready`
        // on the relay, then reaches the session after what came before it.
        let ping = b"{\"type\":\"ping\"}";
        assert!(o
            .page
            .channel(o.channel)
            .unwrap()
            .write(false, ping)
            .unwrap());
        let early = tokio::select! {
            got = o.session_in.recv() => got,
            _ = async {
                drive(&mut o.page, &o.socket, |_, _| false).await;
            } => None,
            _ = tokio::time::sleep(Duration::from_millis(500)) => None,
        };
        assert_eq!(early, None, "taken before the page's rtc_ready");
        o.page_in
            .send("{\"type\":\"key\",\"data\":\"a\"}".into())
            .await
            .unwrap();
        let ready = serde_json::json!({ "type": "rtc_ready", "id": o.path }).to_string();
        o.page_in.send(ready).await.unwrap();
        assert_eq!(
            o.session_in.recv().await.as_deref(),
            Some("{\"type\":\"key\",\"data\":\"a\"}")
        );
        assert_eq!(
            o.session_in.recv().await.as_deref(),
            Some("{\"type\":\"ping\"}")
        );
    }

    #[tokio::test]
    async fn a_path_the_page_gives_up_sends_everything_by_the_relay_again() {
        let Some(mut o) = open().await else { return };
        let close = serde_json::json!({ "type": "rtc_close", "id": o.path }).to_string();
        o.page_in.send(close).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while o.direct.lock().is_some() {
            assert!(
                Instant::now() < deadline,
                "path was not cleared after rtc_close"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        o.session_out
            .send("{\"type\":\"pong\"}".into())
            .await
            .unwrap();
        assert_eq!(
            o.relay_out.recv().await.as_deref(),
            Some("{\"type\":\"pong\"}")
        );
    }

    #[tokio::test]
    async fn a_path_that_ends_on_its_own_is_told_to_the_page() {
        let Some(mut o) = open().await else { return };
        o.page.direct_api().close_data_channel(o.channel);
        let closed = tokio::select! {
            closed = o.relay_out.recv() => closed,
            _ = drive(&mut o.page, &o.socket, |_, _| false) => None,
        };
        let closed: serde_json::Value = serde_json::from_str(&closed.unwrap()).unwrap();
        assert_eq!(closed["type"], "rtc_closed");
        assert_eq!(closed["id"], o.path);
        o.session_out
            .send("{\"type\":\"pong\"}".into())
            .await
            .unwrap();
        assert_eq!(
            o.relay_out.recv().await.as_deref(),
            Some("{\"type\":\"pong\"}")
        );
    }

    #[test]
    fn ipv6_reachability_accepts_global_unicast_only() {
        assert!(reachable_ip("2409:8a1e:1234::1".parse().unwrap()));
        assert!(reachable_ip("2606:4700:4700::1111".parse().unwrap()));
        assert!(!reachable_ip("::1".parse().unwrap()));
        assert!(!reachable_ip("::".parse().unwrap()));
        assert!(!reachable_ip("fe80::1".parse().unwrap()));
        assert!(!reachable_ip("fc00::1".parse().unwrap()));
        assert!(!reachable_ip("fd12:3456::1".parse().unwrap()));
        assert!(!reachable_ip("2001:db8::1".parse().unwrap()));
        assert!(!reachable_ip("ff02::1".parse().unwrap()));
    }

    #[test]
    fn mapped_address_decodes_rfc5389_ipv6_xor_mapped() {
        let id: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let target: std::net::Ipv6Addr = "2409:8a1e:abcd:1::42".parse().unwrap();
        let port: u16 = 54321;
        let mut mask = [0u8; 16];
        mask[..4].copy_from_slice(&STUN_MAGIC);
        mask[4..].copy_from_slice(&id);
        let octets = target.octets();
        let mut xored = [0u8; 16];
        for i in 0..16 {
            xored[i] = octets[i] ^ mask[i];
        }
        let mut msg = Vec::new();
        msg.extend_from_slice(&[0x01, 0x01]); // Binding Success
        msg.extend_from_slice(&24u16.to_be_bytes()); // attr header (4) + value (20)
        msg.extend_from_slice(&STUN_MAGIC);
        msg.extend_from_slice(&id);
        msg.extend_from_slice(&0x0020u16.to_be_bytes()); // XOR-MAPPED-ADDRESS
        msg.extend_from_slice(&20u16.to_be_bytes());
        msg.push(0);
        msg.push(0x02); // IPv6
        msg.extend_from_slice(&(port ^ 0x2112).to_be_bytes());
        msg.extend_from_slice(&xored);

        assert_eq!(
            mapped_address(&msg, &id),
            Some(SocketAddr::new(IpAddr::V6(target), port))
        );
    }

    /// A real browser on the other side: `tests/p2p_probe.cjs` writes the
    /// page's offer to `$KAKU_P2P_DIR/offer.sdp` and reads the answer.
    #[tokio::test]
    #[ignore]
    async fn browser_probe() {
        let dir = std::path::PathBuf::from(std::env::var("KAKU_P2P_DIR").unwrap());
        let offer_path = dir.join("offer.sdp");
        while !offer_path.exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sdp = std::fs::read_to_string(&offer_path).unwrap();
        let (page_in, inbox) = mpsc::channel::<String>(8);
        let (outbox, mut relay_out) = queue::channel::<String>(8);
        let (mut session_in, session_out) = wrap(inbox, outbox);
        let offer = serde_json::json!({ "type": "rtc_offer", "sdp": sdp });
        page_in.send(offer.to_string()).await.unwrap();
        let answer = tokio::time::timeout(Duration::from_secs(5), relay_out.recv())
            .await
            .unwrap()
            .unwrap();
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        std::fs::write(dir.join("answer.sdp"), answer["sdp"].as_str().unwrap()).unwrap();
        // The probe sends nothing by the relay: its path messages go on at once.
        let ready = serde_json::json!({ "type": "rtc_ready", "id": answer["id"] });
        page_in.send(ready.to_string()).await.unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while let Ok(Some(text)) = tokio::time::timeout_at(until.into(), session_in.recv()).await {
            session_out
                .send(text.replace("ping", "pong"))
                .await
                .unwrap();
        }
    }
}
