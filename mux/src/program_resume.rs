//! OSC 7577 (Program Resume Protocol) per-pane token, verification, PID
//! ownership validation, and record lifetime management.
//!
//! Specification: <https://www.superlogical.com/rex/docs/build/program-resume/>

use base64::Engine;
use procinfo::{LocalProcessInfo, LocalProcessStatus, ProcessIdentity};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::convert::TryFrom;
use std::fmt;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use termwiz::escape::osc::{is_valid_program_resume_cwd, ProgramResumeAction, ProgramResumePacket};

/// Environment variable injected into the first process of each local PTY.
pub const OSC7577_TOKEN_ENV: &str = "OSC7577_TOKEN";

/// Spec-recommended clock window for `time=` verification (seconds).
pub const PROGRAM_RESUME_TIME_WINDOW_SECS: u64 = 60;

/// Grace window for an owning process that exits right as the terminal itself
/// is shutting down (e.g. logout/SIGTERM race). Once a process has been gone
/// longer than this while Kaku is still running, its record is cleared.
pub const PROGRAM_RESUME_EXIT_GRACE: Duration = Duration::from_secs(2);

const MAX_RECORDS_PER_PANE: usize = 16;
const MAX_ANCESTOR_DEPTH: usize = 64;

/// Per-pane secret token used to authenticate OSC 7577 reports.
///
/// The raw secret is never printed in `Debug` output so it cannot leak into
/// logs or crash reports.
#[derive(Clone, PartialEq, Eq)]
pub struct ProgramResumeToken(String);

impl fmt::Debug for ProgramResumeToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgramResumeToken(<redacted>)")
    }
}

impl ProgramResumeToken {
    /// Generate a fresh 256-bit cryptographically random token encoded as 43
    /// URL-safe base64 characters (`[A-Za-z0-9_-]`), within the spec's 22..=64
    /// character requirement.
    pub fn generate() -> anyhow::Result<Self> {
        let mut raw = [0u8; 32];
        getrandom::fill(&mut raw)
            .map_err(|err| anyhow::anyhow!("generate OSC 7577 token: {err}"))?;
        let encoded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        debug_assert!((22..=64).contains(&encoded.len()));
        Ok(Self(encoded))
    }

    #[cfg(test)]
    pub fn from_test_str(token: &str) -> Self {
        Self(token.to_string())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Compute the OSC 7577 MAC: `SHA-256(signed_body || ":" || token)`.
    pub fn compute_mac(&self, signed_body: &str) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(signed_body.as_bytes());
        hasher.update(b":");
        hasher.update(self.0.as_bytes());
        hasher.finalize().into()
    }

    /// Verify `mac` in constant time against `signed_body`.
    pub fn verify_mac(&self, signed_body: &str, mac: &[u8; 32]) -> bool {
        let expected = self.compute_mac(signed_body);
        ct_eq_32(&expected, mac)
    }
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Verified, snapshot-ready resume record for one pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramResumeSnapshot {
    pub argv: Vec<String>,
    /// Explicit `cwd=` from the OSC 7577 report. If present and missing on
    /// disk when restoring, the terminal MUST skip resuming this command.
    pub report_cwd: Option<String>,
    /// OS-observed working directory of the owning process when the report was
    /// accepted, used only if `report_cwd` is absent.
    pub process_cwd: Option<String>,
    /// Effective UID when the report was accepted.
    pub uid: u32,
    /// True if the owning process was the first process on the PTY.
    pub is_first_process: bool,
}

#[derive(Debug, Clone)]
struct ProgramResumeRecord {
    pid: u32,
    start_time: (u64, u64),
    uid: u32,
    argv: Vec<String>,
    report_cwd: Option<String>,
    process_cwd: Option<String>,
    is_first_process: bool,
    accepted_at: Instant,
    exited_at: Option<Instant>,
}

impl ProgramResumeRecord {
    fn to_snapshot(&self) -> ProgramResumeSnapshot {
        ProgramResumeSnapshot {
            argv: self.argv.clone(),
            report_cwd: self.report_cwd.clone(),
            process_cwd: self.process_cwd.clone(),
            uid: self.uid,
            is_first_process: self.is_first_process,
        }
    }
}

/// Outcome of handling one OSC 7577 packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleOutcome {
    /// Failed MAC, timestamp, or elevation check; zero effect on stored state.
    Ignored,
    /// Passed MAC and time checks, failed semantic or PID validation, and
    /// removed any existing record for the owner PID.
    Rejected { state_changed: bool },
    /// Accepted a resume or clear report.
    Accepted { state_changed: bool },
}

impl HandleOutcome {
    pub fn state_changed(self) -> bool {
        matches!(
            self,
            Self::Rejected {
                state_changed: true
            } | Self::Accepted {
                state_changed: true
            }
        )
    }
}

/// Abstraction over OS process queries so PID ownership, reuse, elevation, and
/// exit clearing are deterministically testable.
pub trait ProcessInspector {
    fn current_euid(&self) -> u32;
    fn is_elevated(&self) -> bool;
    fn identity(&self, pid: u32) -> Option<ProcessIdentity>;
    fn current_working_dir(&self, pid: u32) -> Option<PathBuf>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct OsProcessInspector;

impl ProcessInspector for OsProcessInspector {
    fn current_euid(&self) -> u32 {
        unsafe { libc::geteuid() }
    }

    fn is_elevated(&self) -> bool {
        unsafe { libc::geteuid() == 0 || libc::getuid() == 0 }
    }

    fn identity(&self, pid: u32) -> Option<ProcessIdentity> {
        LocalProcessInfo::process_identity(pid)
    }

    fn current_working_dir(&self, pid: u32) -> Option<PathBuf> {
        LocalProcessInfo::current_working_dir(pid)
    }
}

/// Return true if the current process is running as root/elevated.
pub fn is_current_process_elevated() -> bool {
    OsProcessInspector.is_elevated()
}

/// Resolve the controlling TTY device number (`st_rdev`) for a slave PTY path.
pub fn tty_device_number(tty_name: Option<&std::path::Path>) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    let path = tty_name?;
    let meta = std::fs::metadata(path).ok()?;
    u32::try_from(meta.rdev()).ok().filter(|&dev| dev != 0)
}

#[derive(Debug)]
pub struct ProgramResumeState {
    token: Option<ProgramResumeToken>,
    pane_root_pid: Option<u32>,
    tty_dev: Option<u32>,
    records: HashMap<u32, ProgramResumeRecord>,
    last_accepted_time: HashMap<u32, u64>,
}

impl ProgramResumeState {
    pub fn new(
        token: Option<ProgramResumeToken>,
        pane_root_pid: Option<u32>,
        tty_dev: Option<u32>,
    ) -> Self {
        Self {
            token,
            pane_root_pid,
            tty_dev,
            records: HashMap::new(),
            last_accepted_time: HashMap::new(),
        }
    }

    pub fn disabled() -> Self {
        Self::new(None, None, None)
    }

    pub fn has_records(&self) -> bool {
        !self.records.is_empty()
    }

    /// Process an incoming OSC 7577 packet using the system clock and real OS
    /// process inspector.
    pub fn handle_packet_os(&mut self, packet: &ProgramResumePacket) -> HandleOutcome {
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.handle_packet(packet, now_secs, Instant::now(), &OsProcessInspector)
    }

    /// Process an incoming OSC 7577 packet with injectable time and inspector.
    pub fn handle_packet(
        &mut self,
        packet: &ProgramResumePacket,
        now_secs: u64,
        now_instant: Instant,
        inspector: &dyn ProcessInspector,
    ) -> HandleOutcome {
        if inspector.is_elevated() {
            return HandleOutcome::Ignored;
        }
        let Some(token) = self.token.as_ref() else {
            return HandleOutcome::Ignored;
        };
        if !token.verify_mac(&packet.signed_body, &packet.mac) {
            return HandleOutcome::Ignored;
        }
        let Some(report_time) = packet.time else {
            return HandleOutcome::Ignored;
        };
        if report_time.abs_diff(now_secs) > PROGRAM_RESUME_TIME_WINDOW_SECS {
            return HandleOutcome::Ignored;
        }

        // A timestamp only stops an older report from being replayed, and one
        // older than the window is refused above. Keep those of live records
        // and of the window; the rest grew by one for every run of a tool
        // that registers on start and clears on exit, for the pane's life.
        let records = &self.records;
        self.last_accepted_time.retain(|pid, time| {
            records.contains_key(pid)
                || time.saturating_add(PROGRAM_RESUME_TIME_WINDOW_SECS) >= now_secs
        });

        // If the PID was reused by a different process since we last accepted
        // a report for it, clear the stale record and monotonic timestamp.
        if let Some(owner_pid) = packet.owner_pid {
            if let Some(existing) = self.records.get(&owner_pid) {
                if !is_record_alive(existing, inspector) {
                    self.records.remove(&owner_pid);
                    self.last_accepted_time.remove(&owner_pid);
                }
            }
            if let Some(&prev_time) = self.last_accepted_time.get(&owner_pid) {
                if report_time < prev_time {
                    return HandleOutcome::Ignored;
                }
            }
        }

        // MAC and time checks passed. From here on, invalid reports are
        // REJECTED and remove all records owned by `owner_pid`.
        let report = match &packet.report {
            Ok(report) => report,
            Err(_) => {
                let mut state_changed = false;
                if let Some(owner_pid) = packet.owner_pid {
                    self.last_accepted_time.insert(owner_pid, report_time);
                    state_changed = self.records.remove(&owner_pid).is_some();
                }
                return HandleOutcome::Rejected { state_changed };
            }
        };

        self.last_accepted_time.insert(report.pid, report.time);

        match &report.action {
            ProgramResumeAction::Clear => {
                let state_changed = self.records.remove(&report.pid).is_some();
                HandleOutcome::Accepted { state_changed }
            }
            ProgramResumeAction::Resume { argv, cwd } => {
                let Some(identity) = self.validate_owner_pid(report.pid, inspector) else {
                    let state_changed = self.records.remove(&report.pid).is_some();
                    return HandleOutcome::Rejected { state_changed };
                };

                let process_cwd = inspector
                    .current_working_dir(report.pid)
                    .and_then(|p| p.to_str().map(str::to_string))
                    .filter(|s| is_valid_program_resume_cwd(s));

                if self.records.len() >= MAX_RECORDS_PER_PANE
                    && !self.records.contains_key(&report.pid)
                {
                    if let Some((&oldest_pid, _)) =
                        self.records.iter().min_by_key(|(_, rec)| rec.accepted_at)
                    {
                        self.records.remove(&oldest_pid);
                    }
                }

                let record = ProgramResumeRecord {
                    pid: report.pid,
                    start_time: (identity.start_time_sec, identity.start_time_usec),
                    uid: identity.uid,
                    argv: argv.clone(),
                    report_cwd: cwd.clone(),
                    process_cwd,
                    is_first_process: self.pane_root_pid == Some(report.pid),
                    accepted_at: now_instant,
                    exited_at: None,
                };
                self.records.insert(report.pid, record);
                HandleOutcome::Accepted {
                    state_changed: true,
                }
            }
        }
    }

    /// Refresh process liveness for all stored records and remove any whose
    /// owning process has been gone longer than `grace`. Returns `true` if any
    /// record was removed.
    pub fn prune_exited(
        &mut self,
        now: Instant,
        grace: Duration,
        inspector: &dyn ProcessInspector,
    ) -> bool {
        if self.records.is_empty() {
            return false;
        }
        let mut to_remove = Vec::new();
        for (&pid, record) in self.records.iter_mut() {
            if is_record_alive(record, inspector) {
                record.exited_at = None;
            } else {
                let exited_at = *record.exited_at.get_or_insert(now);
                if grace.is_zero() || now.saturating_duration_since(exited_at) > grace {
                    to_remove.push(pid);
                }
            }
        }
        if to_remove.is_empty() {
            return false;
        }
        for pid in to_remove {
            self.records.remove(&pid);
            self.last_accepted_time.remove(&pid);
        }
        true
    }

    pub fn prune_exited_os(&mut self) -> bool {
        self.prune_exited(
            Instant::now(),
            PROGRAM_RESUME_EXIT_GRACE,
            &OsProcessInspector,
        )
    }

    /// Choose the best restorable record for this pane, preferring ancestors
    /// over descendants and then the foreground process group.
    ///
    /// When `for_shutdown` is `true`, records whose process exited within
    /// `PROGRAM_RESUME_EXIT_GRACE` (e.g. during app quit/logout) are still
    /// eligible. When `false`, only currently alive records are returned.
    pub fn select_record(
        &mut self,
        now: Instant,
        for_shutdown: bool,
        fg_pgid: Option<u32>,
        inspector: &dyn ProcessInspector,
    ) -> Option<ProgramResumeSnapshot> {
        if inspector.is_elevated() {
            return None;
        }
        self.prune_exited(now, PROGRAM_RESUME_EXIT_GRACE, inspector);

        let candidates: Vec<&ProgramResumeRecord> = self
            .records
            .values()
            .filter(|rec| for_shutdown || rec.exited_at.is_none())
            .collect();
        if candidates.is_empty() {
            return None;
        }
        if candidates.len() == 1 {
            return Some(candidates[0].to_snapshot());
        }

        let candidate_pids: HashSet<u32> = candidates.iter().map(|rec| rec.pid).collect();
        let top_level: Vec<&ProgramResumeRecord> = candidates
            .iter()
            .copied()
            .filter(|rec| !has_ancestor_in_set(rec.pid, &candidate_pids, inspector))
            .collect();
        let pool = if top_level.is_empty() {
            &candidates
        } else {
            &top_level
        };

        pool.iter()
            .copied()
            .max_by_key(|rec| {
                let in_fg = fg_pgid.is_some_and(|pgid| {
                    inspector
                        .identity(rec.pid)
                        .is_some_and(|id| id.pgid == pgid)
                });
                (in_fg, rec.accepted_at)
            })
            .map(ProgramResumeRecord::to_snapshot)
    }

    pub fn select_record_os(
        &mut self,
        for_shutdown: bool,
        fg_pgid: Option<u32>,
    ) -> Option<ProgramResumeSnapshot> {
        self.select_record(Instant::now(), for_shutdown, fg_pgid, &OsProcessInspector)
    }

    fn validate_owner_pid(
        &self,
        pid: u32,
        inspector: &dyn ProcessInspector,
    ) -> Option<ProcessIdentity> {
        let identity = inspector.identity(pid)?;
        if matches!(
            identity.status,
            LocalProcessStatus::Zombie | LocalProcessStatus::Dead
        ) {
            return None;
        }
        if identity.uid != inspector.current_euid() {
            return None;
        }
        let matches_tree = self
            .pane_root_pid
            .is_some_and(|root| is_same_or_descendant(identity, root, inspector));
        let matches_tty = self
            .tty_dev
            .is_some_and(|dev| dev != 0 && identity.controlling_tty_dev == dev);
        if !matches_tree && !matches_tty {
            return None;
        }
        Some(identity)
    }
}

fn is_record_alive(record: &ProgramResumeRecord, inspector: &dyn ProcessInspector) -> bool {
    let Some(identity) = inspector.identity(record.pid) else {
        return false;
    };
    !matches!(
        identity.status,
        LocalProcessStatus::Zombie | LocalProcessStatus::Dead
    ) && (identity.start_time_sec, identity.start_time_usec) == record.start_time
}

fn is_same_or_descendant(
    start: ProcessIdentity,
    root_pid: u32,
    inspector: &dyn ProcessInspector,
) -> bool {
    if start.pid == root_pid {
        return true;
    }
    let mut cur_ppid = start.ppid;
    let mut visited = HashSet::new();
    visited.insert(start.pid);
    for _ in 0..MAX_ANCESTOR_DEPTH {
        if cur_ppid == root_pid {
            return true;
        }
        if cur_ppid <= 1 || !visited.insert(cur_ppid) {
            return false;
        }
        let Some(parent) = inspector.identity(cur_ppid) else {
            return false;
        };
        cur_ppid = parent.ppid;
    }
    false
}

fn has_ancestor_in_set(pid: u32, set: &HashSet<u32>, inspector: &dyn ProcessInspector) -> bool {
    let Some(mut cur) = inspector.identity(pid) else {
        return false;
    };
    let mut visited = HashSet::new();
    visited.insert(pid);
    for _ in 0..MAX_ANCESTOR_DEPTH {
        let ppid = cur.ppid;
        if set.contains(&ppid) {
            return true;
        }
        if ppid <= 1 || !visited.insert(ppid) {
            return false;
        }
        let Some(parent) = inspector.identity(ppid) else {
            return false;
        };
        cur = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::escape::osc::{OperatingSystemCommand, ProgramResume};

    struct MockInspector {
        euid: u32,
        elevated: bool,
        procs: HashMap<u32, (ProcessIdentity, Option<PathBuf>)>,
    }

    impl MockInspector {
        fn new(euid: u32) -> Self {
            Self {
                euid,
                elevated: false,
                procs: HashMap::new(),
            }
        }

        fn add(&mut self, id: ProcessIdentity, cwd: Option<&str>) {
            self.procs.insert(id.pid, (id, cwd.map(PathBuf::from)));
        }

        fn remove(&mut self, pid: u32) {
            self.procs.remove(&pid);
        }
    }

    impl ProcessInspector for MockInspector {
        fn current_euid(&self) -> u32 {
            self.euid
        }

        fn is_elevated(&self) -> bool {
            self.elevated
        }

        fn identity(&self, pid: u32) -> Option<ProcessIdentity> {
            self.procs.get(&pid).map(|(id, _)| *id)
        }

        fn current_working_dir(&self, pid: u32) -> Option<PathBuf> {
            self.procs.get(&pid).and_then(|(_, cwd)| cwd.clone())
        }
    }

    fn proc_id(pid: u32, ppid: u32, pgid: u32, uid: u32, start: u64, tty: u32) -> ProcessIdentity {
        ProcessIdentity {
            pid,
            ppid,
            pgid,
            uid,
            start_time_sec: start,
            start_time_usec: 0,
            status: LocalProcessStatus::Run,
            controlling_tty_dev: tty,
        }
    }

    fn hex_encode(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            use std::fmt::Write;
            let _ = write!(&mut out, "{:02x}", b);
        }
        out
    }

    fn parse_packet(body: &str) -> ProgramResumePacket {
        match OperatingSystemCommand::parse(&[b"7577", body.as_bytes()]) {
            OperatingSystemCommand::ProgramResume(ProgramResume::Packet(pkt)) => pkt,
            other => panic!("expected ProgramResume::Packet, got {:?}", other),
        }
    }

    fn sign(signed_body: &str, token: &ProgramResumeToken) -> ProgramResumePacket {
        let mac = hex_encode(&token.compute_mac(signed_body));
        parse_packet(&format!("{signed_body}:mac={mac}"))
    }

    #[test]
    fn generated_token_meets_spec_and_redacts_debug() {
        let a = ProgramResumeToken::generate().unwrap();
        let b = ProgramResumeToken::generate().unwrap();
        assert_ne!(a.as_str(), b.as_str());
        assert!((22..=64).contains(&a.as_str().len()));
        assert!(a
            .as_str()
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'));
        let dbg = format!("{a:?}");
        assert!(!dbg.contains(a.as_str()));
        assert!(dbg.contains("<redacted>"));
    }

    #[test]
    fn verifies_all_official_spec_test_vectors() {
        let token = ProgramResumeToken::from_test_str("dummy-token-replace-me");
        let vectors = [
            "pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b",
            "pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93",
            "pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1",
            "pid=90412:time=1795543200:argv=cmVzdW1lLXdyYXA=,c3No,ZGV2Ym94:mac=e76149d0ba54a83570ffab0583867dacdfa23928ba9d18604f0badea88b62b65",
        ];
        for vec in vectors {
            let pkt = parse_packet(vec);
            assert!(
                token.verify_mac(&pkt.signed_body, &pkt.mac),
                "official spec vector failed MAC verification: {}",
                vec
            );
        }
    }

    #[test]
    fn forged_tampered_cross_pane_and_stale_reports_are_ignored_without_clearing() {
        let token_a = ProgramResumeToken::generate().unwrap();
        let token_b = ProgramResumeToken::generate().unwrap();
        let mut inspector = MockInspector::new(501);
        inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
        inspector.add(proc_id(200, 100, 200, 501, 20, 42), Some("/Users/u/proj"));

        let now_secs = 1_795_543_200u64;
        let now = Instant::now();
        let mut state = ProgramResumeState::new(Some(token_a.clone()), Some(100), Some(42));

        // 1. Valid report succeeds.
        let valid = sign("pid=200:time=1795543200:argv=bnZpbQ==", &token_a);
        assert_eq!(
            state.handle_packet(&valid, now_secs, now, &inspector),
            HandleOutcome::Accepted {
                state_changed: true
            }
        );

        // 2. Forged MAC (zeros) is ignored and keeps the valid record intact.
        let forged = parse_packet(&format!(
            "pid=200:time=1795543200:clear=1:mac={}",
            "0".repeat(64)
        ));
        assert_eq!(
            state.handle_packet(&forged, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );

        // 3. Tampered payload (reusing valid MAC on a modified body) is ignored.
        let tampered = parse_packet(&format!(
            "pid=200:time=1795543200:argv=bGF6eWdpdA==:mac={}",
            hex_encode(&valid.mac)
        ));
        assert_eq!(
            state.handle_packet(&tampered, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );

        // 4. Cross-pane token (signed with pane B's token) is ignored.
        let cross_pane = sign("pid=200:time=1795543200:clear=1", &token_b);
        assert_eq!(
            state.handle_packet(&cross_pane, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );

        // 5. Out-of-window timestamps (>60s past or future) are ignored.
        let too_old = sign("pid=200:time=1795543139:clear=1", &token_a);
        assert_eq!(
            state.handle_packet(&too_old, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );
        let too_future = sign("pid=200:time=1795543261:clear=1", &token_a);
        assert_eq!(
            state.handle_packet(&too_future, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );

        // 6. Earlier timestamp within the 60s window is ignored (monotonic per pid).
        let earlier = sign("pid=200:time=1795543199:argv=bGF6eWdpdA==", &token_a);
        assert_eq!(
            state.handle_packet(&earlier, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );

        // Original record survived every ignored attempt.
        let snap = state
            .select_record(now, false, Some(200), &inspector)
            .expect("record must remain intact");
        assert_eq!(snap.argv, vec!["nvim"]);
        assert_eq!(snap.process_cwd.as_deref(), Some("/Users/u/proj"));
        assert!(!snap.is_first_process);
    }

    #[test]
    fn authenticated_invalid_report_rejects_and_removes_owner_record() {
        let token = ProgramResumeToken::generate().unwrap();
        let mut inspector = MockInspector::new(501);
        inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
        inspector.add(proc_id(200, 100, 200, 501, 20, 42), Some("/Users/u/proj"));

        let now_secs = 1_795_543_200u64;
        let now = Instant::now();
        let mut state = ProgramResumeState::new(Some(token.clone()), Some(100), Some(42));

        let valid = sign("pid=200:time=1795543200:argv=bnZpbQ==", &token);
        assert!(state
            .handle_packet(&valid, now_secs, now, &inspector)
            .state_changed());
        assert!(state.has_records());

        // Relative path ./run.sh with valid MAC and time -> REJECTED and clears pid 200.
        let invalid = sign("pid=200:time=1795543201:argv=Li9ydW4uc2g=", &token);
        assert_eq!(
            state.handle_packet(&invalid, now_secs + 1, now, &inspector),
            HandleOutcome::Rejected {
                state_changed: true
            }
        );
        assert!(!state.has_records());
    }

    #[test]
    fn foreign_pid_wrong_uid_and_elevated_terminal_are_refused() {
        let token = ProgramResumeToken::generate().unwrap();
        let mut inspector = MockInspector::new(501);
        inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
        // Process in another pane (different root, different tty)
        inspector.add(proc_id(300, 999, 300, 501, 30, 99), Some("/Users/u"));
        // Process owned by another user
        inspector.add(proc_id(201, 100, 201, 0, 31, 42), Some("/root"));

        let now_secs = 1_795_543_200u64;
        let now = Instant::now();
        let mut state = ProgramResumeState::new(Some(token.clone()), Some(100), Some(42));

        let other_pane = sign("pid=300:time=1795543200:argv=bnZpbQ==", &token);
        assert_eq!(
            state.handle_packet(&other_pane, now_secs, now, &inspector),
            HandleOutcome::Rejected {
                state_changed: false
            }
        );

        let wrong_uid = sign("pid=201:time=1795543200:argv=bnZpbQ==", &token);
        assert_eq!(
            state.handle_packet(&wrong_uid, now_secs, now, &inspector),
            HandleOutcome::Rejected {
                state_changed: false
            }
        );

        // Elevated terminal refuses everything.
        inspector.elevated = true;
        let root_ok = sign("pid=100:time=1795543200:argv=bnZpbQ==", &token);
        assert_eq!(
            state.handle_packet(&root_ok, now_secs, now, &inspector),
            HandleOutcome::Ignored
        );
        assert!(!state.has_records());
    }

    #[test]
    fn clear_process_exit_grace_pid_reuse_and_ancestor_preference() {
        let token = ProgramResumeToken::generate().unwrap();
        let mut inspector = MockInspector::new(501);
        inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
        inspector.add(proc_id(200, 100, 200, 501, 20, 42), Some("/Users/u/a"));
        inspector.add(proc_id(201, 200, 200, 501, 21, 42), Some("/Users/u/b"));

        let now_secs = 1_795_543_200u64;
        let t0 = Instant::now();
        let mut state = ProgramResumeState::new(Some(token.clone()), Some(100), Some(42));

        // Ancestor (200) and descendant (201) both report -> ancestor wins.
        let parent_rep = sign("pid=200:time=1795543200:argv=bnZpbQ==", &token);
        let child_rep = sign("pid=201:time=1795543200:argv=bGF6eWdpdA==", &token);
        state.handle_packet(&parent_rep, now_secs, t0, &inspector);
        state.handle_packet(
            &child_rep,
            now_secs,
            t0 + Duration::from_millis(5),
            &inspector,
        );

        let snap = state
            .select_record(t0 + Duration::from_millis(10), false, Some(200), &inspector)
            .unwrap();
        assert_eq!(snap.argv, vec!["nvim"]);

        // Explicit clear for parent removes parent; descendant remains.
        let clear_parent = sign("pid=200:time=1795543200:clear=1", &token);
        assert_eq!(
            state.handle_packet(
                &clear_parent,
                now_secs,
                t0 + Duration::from_millis(20),
                &inspector
            ),
            HandleOutcome::Accepted {
                state_changed: true
            }
        );
        let snap = state
            .select_record(t0 + Duration::from_millis(30), false, Some(200), &inspector)
            .unwrap();
        assert_eq!(snap.argv, vec!["lazygit"]);

        // Descendant exits back to shell:
        inspector.remove(201);
        let t_exit = t0 + Duration::from_secs(1);
        // Not alive for live snapshot, but within 2s shutdown grace window!
        assert!(state
            .select_record(t_exit, false, Some(100), &inspector)
            .is_none());
        assert_eq!(
            state
                .select_record(t_exit + Duration::from_secs(1), true, Some(100), &inspector)
                .map(|s| s.argv),
            Some(vec!["lazygit".to_string()])
        );
        // Once past the 2s grace period, it is permanently cleared.
        assert!(state
            .select_record(t_exit + Duration::from_secs(3), true, Some(100), &inspector)
            .is_none());
        assert!(!state.has_records());

        // PID reuse (same pid 200, new start_time 999) counts as exited for old record.
        let rep = sign("pid=200:time=1795543201:argv=bnZpbQ==", &token);
        state.handle_packet(
            &rep,
            now_secs + 1,
            t_exit + Duration::from_secs(4),
            &inspector,
        );
        inspector.add(proc_id(200, 100, 200, 501, 999, 42), Some("/Users/u/new"));
        assert!(state.prune_exited(t_exit + Duration::from_secs(5), Duration::ZERO, &inspector));
        assert!(!state.has_records());
    }

    #[test]
    fn accepted_times_do_not_outlive_their_record_and_the_replay_window() {
        let token = ProgramResumeToken::generate().unwrap();
        let mut inspector = MockInspector::new(501);
        inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
        let mut state = ProgramResumeState::new(Some(token.clone()), Some(100), Some(42));
        let t0 = Instant::now();
        let start = 1_795_543_200u64;

        // A tool that registers on start and clears on exit, run 500 times
        // under fresh pids, a few seconds apart.
        for run in 0..500u64 {
            let pid = 1000 + run as u32;
            let now = start + run * 5;
            inspector.add(proc_id(pid, 100, pid, 501, now, 42), Some("/Users/u"));
            let resume = sign(&format!("pid={pid}:time={now}:argv=bnZpbQ=="), &token);
            assert!(state
                .handle_packet(&resume, now, t0, &inspector)
                .state_changed());
            let clear = sign(&format!("pid={pid}:time={}:clear=1", now + 1), &token);
            state.handle_packet(&clear, now + 1, t0, &inspector);
            inspector.remove(pid);
        }
        assert!(!state.has_records());
        // Only the runs inside the last 60 seconds are still remembered.
        assert!(
            state.last_accepted_time.len() <= 13,
            "{} timestamps kept",
            state.last_accepted_time.len()
        );

        // Inside the window a cleared pid still refuses an older report.
        let last_pid = 1499;
        let last_now = start + 499 * 5;
        inspector.add(proc_id(last_pid, 100, last_pid, 501, last_now, 42), None);
        let replay = sign(
            &format!("pid={last_pid}:time={last_now}:argv=bnZpbQ=="),
            &token,
        );
        assert_eq!(
            state.handle_packet(&replay, last_now + 2, t0, &inspector),
            HandleOutcome::Ignored
        );
    }

    /// Stateful randomized model check verifying all 5 OSC 7577 security and
    /// lifetime invariants across 150 episodes x 40 adversarial transitions.
    #[test]
    fn model_check_program_resume_security_invariants() {
        let mut seed: u64 = 0x7577_0000_cafe_0005;
        let mut next = || {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        };

        for episode in 0..150 {
            let token = ProgramResumeToken::generate().unwrap();
            let other_token = ProgramResumeToken::generate().unwrap();
            let mut inspector = MockInspector::new(501);
            // Root shell (100), direct child (200), grandchild (201), sibling (202),
            // foreign pane process (300), root-owned process (400).
            inspector.add(proc_id(100, 1, 100, 501, 10, 42), Some("/Users/u"));
            inspector.add(proc_id(200, 100, 200, 501, 20, 42), Some("/Users/u/a"));
            inspector.add(proc_id(201, 200, 200, 501, 21, 42), Some("/Users/u/b"));
            inspector.add(proc_id(202, 100, 202, 501, 22, 42), Some("/Users/u/c"));
            inspector.add(proc_id(300, 999, 300, 501, 30, 99), Some("/Users/u/other"));
            inspector.add(proc_id(400, 100, 400, 0, 40, 42), Some("/root"));

            let mut now_secs = 1_795_543_200u64;
            let mut now_inst = Instant::now();
            let mut state = ProgramResumeState::new(Some(token.clone()), Some(100), Some(42));
            let pids = [100u32, 200, 201, 202, 300, 400];

            for step in 0..40 {
                let pid = pids[next() as usize % pids.len()];
                let action = next() % 11;
                // Selecting prunes exited records, so take the keys after it:
                // the "zero state change" checks below must not span a prune.
                let before_live = state.select_record(now_inst, false, Some(200), &inspector);
                let before_keys: HashSet<u32> = state.records.keys().copied().collect();

                match action {
                    0 | 1 => {
                        // Valid signed resume report for `pid`.
                        let body = format!("pid={}:time={}:argv=bnZpbQ==", pid, now_secs);
                        let pkt = sign(&body, &token);
                        state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                    }
                    2 => {
                        // Forged MAC -> MUST be Ignored with zero state change.
                        let pkt = parse_packet(&format!(
                            "pid={}:time={}:clear=1:mac={}",
                            pid,
                            now_secs,
                            "0".repeat(64)
                        ));
                        let out = state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                        assert_eq!(out, HandleOutcome::Ignored, "ep {episode} step {step}");
                        let after_keys: HashSet<u32> = state.records.keys().copied().collect();
                        assert_eq!(before_keys, after_keys, "ep {episode} step {step}");
                        assert_eq!(
                            before_live,
                            state.select_record(now_inst, false, Some(200), &inspector)
                        );
                    }
                    3 => {
                        // Cross-pane token -> MUST be Ignored with zero state change.
                        let body = format!("pid={}:time={}:argv=bGF6eWdpdA==", pid, now_secs);
                        let pkt = sign(&body, &other_token);
                        let out = state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                        assert_eq!(out, HandleOutcome::Ignored, "ep {episode} step {step}");
                        let after_keys: HashSet<u32> = state.records.keys().copied().collect();
                        assert_eq!(before_keys, after_keys, "ep {episode} step {step}");
                    }
                    4 => {
                        // Stale timestamp (>60s) -> MUST be Ignored with zero state change.
                        let body = format!("pid={}:time={}:clear=1", pid, now_secs - 61);
                        let pkt = sign(&body, &token);
                        let out = state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                        assert_eq!(out, HandleOutcome::Ignored, "ep {episode} step {step}");
                        let after_keys: HashSet<u32> = state.records.keys().copied().collect();
                        assert_eq!(before_keys, after_keys, "ep {episode} step {step}");
                    }
                    5 => {
                        // Authenticated invalid report (relative path) -> MUST remove ONLY `pid`!
                        let body = format!("pid={}:time={}:argv=Li9ydW4uc2g=", pid, now_secs);
                        let pkt = sign(&body, &token);
                        let out = state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                        if !inspector.elevated
                            && state
                                .last_accepted_time
                                .get(&pid)
                                .is_none_or(|&prev| now_secs >= prev)
                        {
                            assert!(
                                matches!(out, HandleOutcome::Rejected { .. }),
                                "ep {} step {}: expected Rejected, got {:?}",
                                episode,
                                step,
                                out
                            );
                            assert!(
                                !state.records.contains_key(&pid),
                                "ep {} step {}: rejected owner record must be removed",
                                episode,
                                step
                            );
                            for &other in &before_keys {
                                if other != pid {
                                    assert!(
                                        state.records.contains_key(&other),
                                        "ep {} step {}: rejection must not touch other pid {}",
                                        episode,
                                        step,
                                        other
                                    );
                                }
                            }
                        }
                    }
                    6 => {
                        // Explicit clear=1
                        let body = format!("pid={}:time={}:clear=1", pid, now_secs);
                        let pkt = sign(&body, &token);
                        state.handle_packet(&pkt, now_secs, now_inst, &inspector);
                    }
                    7 => {
                        // Process exit or respawn with new start_time (PID reuse).
                        if matches!(pid, 200..=202) {
                            if inspector.identity(pid).is_some() {
                                inspector.remove(pid);
                            } else {
                                let new_start = 1000 + step as u64;
                                let ppid = if pid == 201 { 200 } else { 100 };
                                inspector.add(
                                    proc_id(pid, ppid, pid, 501, new_start, 42),
                                    Some("/Users/u/respawn"),
                                );
                            }
                        }
                    }
                    8 => {
                        // Advance clock by 1..=3s.
                        let delta = 1 + (next() % 3);
                        now_secs += delta;
                        now_inst += Duration::from_secs(delta);
                        state.prune_exited(now_inst, PROGRAM_RESUME_EXIT_GRACE, &inspector);
                    }
                    9 => {
                        // Toggle elevated status.
                        inspector.elevated = !inspector.elevated;
                    }
                    _ => {
                        now_secs += 1;
                        now_inst += Duration::from_secs(1);
                    }
                }

                // Universal invariants that MUST hold after EVERY transition:
                // 1. Memory cap
                assert!(state.records.len() <= MAX_RECORDS_PER_PANE);
                // 2. Foreign (300) and wrong-UID (400) PIDs can NEVER enter records.
                assert!(!state.records.contains_key(&300));
                assert!(!state.records.contains_key(&400));
                // 3. Elevated terminal NEVER yields a resume snapshot.
                if inspector.elevated {
                    assert!(state
                        .select_record(now_inst, true, Some(200), &inspector)
                        .is_none());
                } else {
                    // 4. Live selection always matches current UID and respects ancestor dominance
                    // (if both live 200 and live 201 hold records, 201 must never beat 200).
                    if let Some(snap) = state.select_record(now_inst, false, Some(200), &inspector)
                    {
                        assert_eq!(snap.uid, 501);
                    }
                    if state.records.contains_key(&200)
                        && state.records.contains_key(&201)
                        && inspector.identity(200).is_some()
                        && inspector.identity(201).is_some()
                        && is_record_alive(&state.records[&200], &inspector)
                        && is_record_alive(&state.records[&201], &inspector)
                        && !state.records.contains_key(&100)
                        && !state.records.contains_key(&202)
                    {
                        let chosen = state
                            .select_record(now_inst, false, Some(200), &inspector)
                            .unwrap();
                        assert_eq!(
                            chosen.process_cwd, state.records[&200].process_cwd,
                            "ep {episode} step {step}: ancestor 200 must beat descendant 201"
                        );
                    }
                }
            }
        }
    }
}
