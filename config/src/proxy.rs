//! System proxy detection for `kaku update`-style curl invocations.
//!
//! When Kaku is launched from the menu bar or a notification, the process
//! env inherited from launchd has no proxy vars, so curl cannot reach the
//! internet through a user-configured proxy. This module resolves the
//! macOS system proxy from Network Settings via `/usr/sbin/scutil --proxy`
//! and exposes it for the update code paths in both `kaku` and `kaku-gui`.
//!
//! On non-macOS platforms `scutil` will simply fail to spawn and the
//! detection returns `None`, which is the correct fallback.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const PROXY_ENV_VARS: &[&str] = &[
    "https_proxy",
    "HTTPS_PROXY",
    "http_proxy",
    "HTTP_PROXY",
    "ALL_PROXY",
    "all_proxy",
];

const SCUTIL_CACHE_TTL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct ScutilProxySnapshot {
    fetched_at: Instant,
    proxy: Option<String>,
    exceptions: Vec<String>,
}

fn scutil_proxy_snapshot() -> ScutilProxySnapshot {
    static CACHE: OnceLock<Mutex<Option<ScutilProxySnapshot>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some(snap) = guard.as_ref() {
            if snap.fetched_at.elapsed() < SCUTIL_CACHE_TTL {
                return snap.clone();
            }
        }
    }

    let (proxy, exceptions) = match Command::new("/usr/sbin/scutil").arg("--proxy").output() {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout);
            (parse_scutil_proxy(&text), parse_scutil_exceptions(&text))
        }
        _ => (None, Vec::new()),
    };
    let snap = ScutilProxySnapshot {
        fetched_at: Instant::now(),
        proxy,
        exceptions,
    };
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(snap.clone());
    }
    snap
}

/// Detect the system proxy.
///
/// Returns `None` when any proxy env var is already set (curl picks it up
/// automatically) or when detection is unavailable on this platform.
pub fn detect_system_proxy() -> Option<String> {
    if PROXY_ENV_VARS.iter().any(|v| std::env::var(v).is_ok()) {
        return None;
    }
    scutil_proxy_snapshot().proxy
}

/// Parse `scutil --proxy` output and return the preferred proxy URL
/// (HTTPS > HTTP > SOCKS). Returns `None` when no enabled proxy has both
/// host and port set.
pub fn parse_scutil_proxy(text: &str) -> Option<String> {
    let mut https_enabled = false;
    let mut https_host = String::new();
    let mut https_port = String::new();
    let mut http_enabled = false;
    let mut http_host = String::new();
    let mut http_port = String::new();
    let mut socks_enabled = false;
    let mut socks_host = String::new();
    let mut socks_port = String::new();

    for line in text.lines() {
        if let Some((key, val)) = line.trim().split_once(" : ") {
            match key.trim() {
                "HTTPSEnable" => https_enabled = val.trim() == "1",
                "HTTPSProxy" => https_host = val.trim().to_string(),
                "HTTPSPort" => https_port = val.trim().to_string(),
                "HTTPEnable" => http_enabled = val.trim() == "1",
                "HTTPProxy" => http_host = val.trim().to_string(),
                "HTTPPort" => http_port = val.trim().to_string(),
                "SOCKSEnable" => socks_enabled = val.trim() == "1",
                "SOCKSProxy" => socks_host = val.trim().to_string(),
                "SOCKSPort" => socks_port = val.trim().to_string(),
                _ => {}
            }
        }
    }

    if https_enabled && is_valid_host(&https_host) && is_valid_port(&https_port) {
        return Some(format!("http://{}:{}", https_host, https_port));
    }
    if http_enabled && is_valid_host(&http_host) && is_valid_port(&http_port) {
        return Some(format!("http://{}:{}", http_host, http_port));
    }
    if socks_enabled && is_valid_host(&socks_host) && is_valid_port(&socks_port) {
        return Some(format!("socks5h://{}:{}", socks_host, socks_port));
    }
    None
}

fn is_valid_port(s: &str) -> bool {
    s.parse::<u16>().map(|p| p > 0).unwrap_or(false)
}

fn is_valid_host(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c == '/' || c == ':')
}

/// Detect the macOS system proxy bypass list (`scutil --proxy` ExceptionsList).
///
/// These are the hosts the user marked "Bypass proxy settings for these Hosts"
/// in Network Settings. Entries are normalized into reqwest `NoProxy` syntax
/// (partial CIDR masks like `169.254/16` are expanded to `169.254.0.0/16`).
/// Returns an empty vec on non-macOS or when no exceptions are configured.
pub fn system_proxy_exceptions() -> Vec<String> {
    scutil_proxy_snapshot().exceptions
}

/// Parse the `ExceptionsList` array out of `scutil --proxy` output and
/// normalize each entry for reqwest `NoProxy::from_string`.
pub fn parse_scutil_exceptions(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut in_list = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if !in_list {
            if trimmed.starts_with("ExceptionsList") && trimmed.contains('{') {
                in_list = true;
            }
            continue;
        }
        if trimmed.starts_with('}') {
            break;
        }
        // Entries look like `0 : *.local`.
        if let Some((_, val)) = trimmed.split_once(" : ") {
            let val = val.trim();
            if !val.is_empty() {
                entries.push(normalize_no_proxy_entry(val));
            }
        }
    }
    entries
}

/// Convert a macOS proxy-exception entry into reqwest `NoProxy` syntax.
///
/// macOS writes `*.local` for "this domain and subdomains" and abbreviated
/// CIDRs like `169.254/16` or `10/8`. reqwest expects `.local` and full
/// dotted CIDRs (`169.254.0.0/16`). Domains, wildcards (`*`), and already
/// well-formed IPs pass through unchanged.
fn normalize_no_proxy_entry(entry: &str) -> String {
    if let Some(rest) = entry.strip_prefix("*.") {
        return format!(".{rest}");
    }
    let Some((ip, mask)) = entry.split_once('/') else {
        return entry.to_string();
    };
    // Only pad dotted IPv4-style addresses; leave IPv6 and anything odd alone.
    let is_dotted_ipv4 = !ip.contains(':')
        && ip
            .split('.')
            .all(|o| !o.is_empty() && o.bytes().all(|b| b.is_ascii_digit()));
    let mut octets: Vec<&str> = ip.split('.').collect();
    if !is_dotted_ipv4 || octets.len() >= 4 {
        return entry.to_string();
    }
    while octets.len() < 4 {
        octets.push("0");
    }
    format!("{}/{}", octets.join("."), mask)
}

/// Apply `proxy` to `cmd` by setting the standard curl proxy env vars.
/// No-op when `proxy` is `None`.
pub fn apply_to_command(cmd: &mut Command, proxy: &Option<String>) {
    if let Some(p) = proxy {
        cmd.env("https_proxy", p)
            .env("HTTPS_PROXY", p)
            .env("http_proxy", p)
            .env("HTTP_PROXY", p)
            .env("all_proxy", p)
            .env("ALL_PROXY", p);
    }
}

/// Apply `proxy` to `cmd` only when `url` is an external endpoint that should
/// not bypass the system proxy (loopback, private LAN, link-local, CGNAT,
/// `.local`, `NO_PROXY`, and macOS `ExceptionsList` all connect directly).
pub fn apply_to_command_for_url(cmd: &mut Command, url: &str, proxy: &Option<String>) {
    if proxy.is_none() {
        return;
    }
    let mut exceptions = system_proxy_exceptions();
    for var in ["NO_PROXY", "no_proxy"] {
        if let Ok(v) = std::env::var(var) {
            exceptions.extend(
                v.split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_no_proxy_entry),
            );
        }
    }
    if !url_bypasses_system_proxy(url, &exceptions) {
        apply_to_command(cmd, proxy);
    }
}

/// Returns `true` when `url` targets a loopback, private/LAN, link-local,
/// CGNAT/Tailscale, `.local`, or exception-listed host that must connect
/// directly instead of through a detected system proxy.
pub fn url_bypasses_system_proxy(url: &str, exceptions: &[String]) -> bool {
    let Some(host) = extract_url_host(url) else {
        return false;
    };
    let host_lower = host.trim_end_matches('.').to_ascii_lowercase();
    if host_lower.is_empty() {
        return false;
    }
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.ends_with(".local")
    {
        return true;
    }
    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        if is_local_or_private_ip(ip) {
            return true;
        }
        return exceptions
            .iter()
            .any(|entry| exception_matches_ip(entry, ip));
    }
    exceptions
        .iter()
        .any(|entry| exception_matches_host(entry, &host_lower))
}

fn extract_url_host(url: &str) -> Option<&str> {
    let rest = url.split_once("://").map(|(_, after)| after).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority
        .rsplit_once('@')
        .map(|(_, hp)| hp)
        .unwrap_or(authority);
    if let Some(after_open) = host_port.strip_prefix('[') {
        after_open.split(']').next()
    } else {
        Some(host_port.split(':').next().unwrap_or(host_port))
    }
}

fn is_local_or_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_local_or_private_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

fn exception_matches_host(entry: &str, host_lower: &str) -> bool {
    let e = entry.trim().to_ascii_lowercase();
    if e.is_empty() {
        return false;
    }
    if e == "*" {
        return true;
    }
    if let Some(suffix) = e.strip_prefix('.') {
        return host_lower == suffix || host_lower.ends_with(&format!(".{suffix}"));
    }
    host_lower == e || host_lower.ends_with(&format!(".{e}"))
}

fn exception_matches_ip(entry: &str, ip: IpAddr) -> bool {
    let e = entry.trim();
    if e == "*" {
        return true;
    }
    if let Some((net_str, prefix_str)) = e.split_once('/') {
        let Ok(prefix) = prefix_str.parse::<u32>() else {
            return false;
        };
        return match (net_str.parse::<IpAddr>(), ip) {
            (Ok(IpAddr::V4(net)), IpAddr::V4(addr)) if prefix <= 32 => {
                ipv4_in_cidr(addr, net, prefix)
            }
            (Ok(IpAddr::V6(net)), IpAddr::V6(addr)) if prefix <= 128 => {
                ipv6_in_cidr(addr, net, prefix)
            }
            _ => false,
        };
    }
    e.parse::<IpAddr>().ok() == Some(ip)
}

fn ipv4_in_cidr(addr: Ipv4Addr, net: Ipv4Addr, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        !0u32 << (32 - prefix)
    };
    (u32::from(addr) & mask) == (u32::from(net) & mask)
}

fn ipv6_in_cidr(addr: Ipv6Addr, net: Ipv6Addr, prefix: u32) -> bool {
    let mask = if prefix == 0 {
        0
    } else {
        !0u128 << (128 - prefix)
    };
    (u128::from(addr) & mask) == (u128::from(net) & mask)
}

#[cfg(test)]
mod tests {
    use super::{
        normalize_no_proxy_entry, parse_scutil_exceptions, parse_scutil_proxy,
        url_bypasses_system_proxy,
    };

    #[test]
    fn bypasses_local_private_and_exception_hosts_only() {
        let exceptions = vec![".corp.internal".to_string(), "198.51.100.0/24".to_string()];
        for direct in [
            "http://localhost:11434/v1/models",
            "http://127.0.0.1:8080/v1/models",
            "http://[::1]:11434/v1/models",
            "http://192.168.1.50:8000/v1/models",
            "http://10.0.0.5:8000/v1/models",
            "http://100.64.1.2:8000/v1/models",
            "http://mac-studio.local:11434/v1/models",
            "https://llm.corp.internal/v1/models",
            "https://198.51.100.42/v1/models",
        ] {
            assert!(
                url_bypasses_system_proxy(direct, &exceptions),
                "expected direct bypass for {}",
                direct
            );
        }
        for external in [
            "https://api.openai.com/v1/models",
            "https://models.dev/api.json",
            "https://api.anthropic.com/api/oauth/usage",
        ] {
            assert!(
                !url_bypasses_system_proxy(external, &exceptions),
                "expected proxy usage for {}",
                external
            );
        }
    }

    #[test]
    fn normalizes_macos_exception_forms() {
        assert_eq!(normalize_no_proxy_entry("169.254/16"), "169.254.0.0/16");
        assert_eq!(normalize_no_proxy_entry("10/8"), "10.0.0.0/8");
        assert_eq!(normalize_no_proxy_entry("*.local"), ".local");
        // Already well-formed entries pass through untouched.
        assert_eq!(normalize_no_proxy_entry("192.168.1.0/24"), "192.168.1.0/24");
        assert_eq!(normalize_no_proxy_entry("example.com"), "example.com");
        assert_eq!(normalize_no_proxy_entry("100.65.0.14"), "100.65.0.14");
    }

    #[test]
    fn parses_scutil_exceptions_list() {
        let text = r#"
<dictionary> {
  ExceptionsList : <array> {
    0 : *.local
    1 : 169.254/16
  }
  SOCKSEnable : 1
  SOCKSPort : 7070
  SOCKSProxy : 100.65.0.2
}
"#;
        assert_eq!(
            parse_scutil_exceptions(text),
            vec![".local".to_string(), "169.254.0.0/16".to_string()]
        );
    }

    #[test]
    fn parses_no_exceptions_when_list_absent() {
        let text = "<dictionary> {\n  SOCKSEnable : 1\n}\n";
        assert!(parse_scutil_exceptions(text).is_empty());
    }

    #[test]
    fn prefers_https_then_http_then_socks() {
        let text = r#"
<dictionary> {
  HTTPEnable : 1
  HTTPPort : 8080
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 8443
  HTTPSProxy : proxy.example.com
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : socks.example.com
}
"#;
        assert_eq!(
            parse_scutil_proxy(text).as_deref(),
            Some("http://proxy.example.com:8443")
        );
    }

    #[test]
    fn uses_socks5h_for_socks_proxy() {
        let text = r#"
<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1080
  SOCKSProxy : 127.0.0.1
}
"#;
        assert_eq!(
            parse_scutil_proxy(text).as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
    }

    #[test]
    fn returns_none_when_no_enabled_proxy_has_endpoint() {
        let text = r#"
<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 0
}
"#;
        assert_eq!(parse_scutil_proxy(text), None);
    }

    #[test]
    fn rejects_invalid_port() {
        let text = r#"
<dictionary> {
  HTTPSEnable : 1
  HTTPSPort : not-a-number
  HTTPSProxy : proxy.example.com
}
"#;
        assert_eq!(parse_scutil_proxy(text), None);
    }

    #[test]
    fn rejects_host_with_whitespace_or_separator() {
        let text = r#"
<dictionary> {
  HTTPSEnable : 1
  HTTPSPort : 8443
  HTTPSProxy : bad host/value
}
"#;
        assert_eq!(parse_scutil_proxy(text), None);
    }
}
