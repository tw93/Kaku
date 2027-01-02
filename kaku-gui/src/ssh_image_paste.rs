//! Pasting clipboard images and dropping files while `ssh` is the pane's
//! foreground job (#634).
//!
//! A TUI on the remote host (Claude Code, Codex) reads images from the remote
//! clipboard, which an SSH session does not have, so the Ctrl+V that local
//! image paste forwards finds nothing there. Likewise, dragging local files
//! into an SSH pane would otherwise paste macOS paths that do not exist on the
//! remote host. Instead the files are copied to `/tmp` on the remote host with
//! `scp` (which uses SFTP by default on OpenSSH 9+), reusing the connection
//! options the running `ssh` was started with, and their remote paths are
//! pasted like typed text. cmux does the same for SSH sessions it detects.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30);
/// Dropped files can be larger than clipboard screenshots, so allow a longer
/// transfer window per item while still bounding a stalled connection.
const FILE_UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
/// `ssh -G` only reads configuration; it never connects.
const CONFIG_TIMEOUT: Duration = Duration::from_secs(5);
/// An upload still running after this long gets a toast, so a slow host or a
/// key waiting for a touch is not mistaken for a paste that did nothing.
pub const SLOW_UPLOAD_NOTICE: Duration = Duration::from_secs(1);
/// A failure that took longer than this no longer sends the fallback Ctrl+V:
/// by then the user may be typing something else, where a stray Ctrl+V is
/// bash's quoted-insert or vim's literal-next.
pub const LATE_FALLBACK: Duration = Duration::from_secs(3);
/// How long the slow-paste toast stays up at most: the configuration check
/// and the upload both time out within it, and the result clears it sooner.
pub const SLOW_TOAST_MS: u64 = (CONFIG_TIMEOUT.as_secs() + UPLOAD_TIMEOUT.as_secs() + 5) * 1000;
/// Cap the sanitized filename segment so `/tmp/kaku-drop-<stamp>-<name>` stays
/// well under Linux's 255-byte `NAME_MAX`.
const MAX_REMOTE_FILENAME_BYTES: usize = 128;
/// Maximum size of a single dropped file uploaded over ssh (50 MiB).
pub const MAX_DROP_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum combined size of a dropped-file batch uploaded over ssh (50 MiB).
pub const MAX_DROP_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum size of a remote file downloaded for local preview/open (50 MiB).
pub const MAX_DOWNLOAD_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// Maximum number of downloaded remote items retained per Kaku process.
const MAX_CACHED_DOWNLOAD_ITEMS: usize = 24;
/// Maximum number of cached `ssh -G` remote-hop lookups kept in memory.
const MAX_HOP_CACHE_ENTRIES: usize = 32;
/// How long the slow-download toast stays up at most; completion clears it sooner.
pub const SLOW_DOWNLOAD_TOAST_MS: u64 =
    (CONFIG_TIMEOUT.as_secs() + FILE_UPLOAD_TIMEOUT.as_secs() + 5) * 1000;

/// Result of uploading a batch of dropped files over ssh.
#[derive(Debug, PartialEq, Eq)]
pub struct DropUploadResult {
    /// Remote `/tmp/...` paths for the regular files that were copied.
    pub remote_paths: Vec<String>,
    /// Number of dropped items skipped because they were directories,
    /// symlinks, or other non-regular files.
    pub skipped_non_regular: usize,
}

/// How long the slow-drop toast stays up at most for `file_count` items; the
/// upload result clears it sooner.
pub fn slow_file_toast_ms(file_count: usize) -> u64 {
    let count = (file_count as u64).max(1);
    CONFIG_TIMEOUT
        .as_secs()
        .saturating_add(FILE_UPLOAD_TIMEOUT.as_secs().saturating_mul(count))
        .saturating_add(5)
        .saturating_mul(1000)
}

/// How to reach the host a running `ssh` is connected to, as `scp` arguments.
#[derive(Debug, PartialEq, Eq)]
pub struct SshTarget {
    /// The running `ssh` binary, asked for its effective configuration.
    pub ssh: PathBuf,
    /// The arguments that `ssh` was started with.
    pub args: Vec<String>,
    /// The `ssh` binary's own directory, so the matching `scp` is used.
    pub scp: PathBuf,
    /// Options carried over from the `ssh` command line.
    pub options: Vec<String>,
    /// `[user@]host` as `scp` expects it before the `:path`.
    pub destination: String,
    /// The host name alone, for messages.
    pub host: String,
    /// The `ssh` process, so a late upload result is pasted only while that
    /// same session is still the pane's foreground job.
    pub pid: u32,
    /// The `ssh` process's working directory, where relative `-i`, `-F` and
    /// `-S` paths resolve.
    pub cwd: PathBuf,
}

/// Remote commands that start a further hop (another host, a container or
/// another user). The image would land on the first host where the TUI
/// cannot read it, so those sessions keep the plain Ctrl+V.
const HOP_COMMANDS: &[&str] = &[
    "ssh",
    "autossh",
    "mosh",
    "et",
    "docker",
    "podman",
    "nerdctl",
    "kubectl",
    "oc",
    "lxc",
    "incus",
    "distrobox",
    "toolbox",
    "vagrant",
    "sudo",
    "su",
    "doas",
    "runuser",
    "machinectl",
    "nsenter",
    "chroot",
];

impl SshTarget {
    /// The upload target when the foreground process is an interactive
    /// `ssh` session.
    pub fn from_process(executable: &Path, argv: &[String], pid: u32, cwd: &Path) -> Option<Self> {
        if executable.file_name()? != "ssh" {
            return None;
        }
        let sibling = executable.with_file_name("scp");
        let scp = if sibling.is_file() {
            sibling
        } else {
            PathBuf::from("/usr/bin/scp")
        };
        let mut target = Self::from_argv(argv.get(1..)?, scp)?;
        target.ssh = executable.to_path_buf();
        target.pid = pid;
        target.cwd = cwd.to_path_buf();
        Some(target)
    }

    fn from_argv(args: &[String], scp: PathBuf) -> Option<Self> {
        let mut options = vec![];
        let mut user = None;
        let mut port = None;
        let mut iter = args.iter();
        let mut destination = None;
        let mut command: Vec<&String> = vec![];

        // ssh reads options before the destination and again right after it
        // (`ssh devbox -p 2222`); the first plain word after the destination
        // starts the remote command.
        while let Some(arg) = iter.next() {
            if arg == "--" {
                if destination.is_none() {
                    destination = iter.next();
                }
                command.extend(iter.by_ref());
                break;
            }
            let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) else {
                if destination.is_none() {
                    destination = Some(arg);
                    continue;
                }
                command.push(arg);
                command.extend(iter.by_ref());
                break;
            };
            for (idx, flag) in cluster.char_indices() {
                match flag {
                    // Options with a value, attached (-p22) or as the next word.
                    'B' | 'b' | 'c' | 'D' | 'E' | 'e' | 'F' | 'I' | 'i' | 'J' | 'L' | 'l' | 'm'
                    | 'O' | 'o' | 'P' | 'p' | 'Q' | 'R' | 'S' | 'W' | 'w' => {
                        let rest = &cluster[idx + flag.len_utf8()..];
                        let value = if rest.is_empty() {
                            iter.next()?.clone()
                        } else {
                            rest.to_string()
                        };
                        let as_option = |name: &str| ["-o".to_string(), format!("{name}={value}")];
                        match flag {
                            // Not a session that takes typed input.
                            'O' | 'Q' | 'W' => return None,
                            'F' | 'i' | 'J' | 'o' | 'c' => {
                                options.push(format!("-{flag}"));
                                options.push(value);
                            }
                            // The first -p and -l win, as in ssh.
                            'p' => {
                                port.get_or_insert(value);
                            }
                            'l' => {
                                user.get_or_insert(value);
                            }
                            // scp's -S names the ssh program; ssh's is the control socket.
                            'S' => options.extend(as_option("ControlPath")),
                            'b' => options.extend(as_option("BindAddress")),
                            'B' => options.extend(as_option("BindInterface")),
                            'm' => options.extend(as_option("MACs")),
                            'I' => options.extend(as_option("PKCS11Provider")),
                            // Selects `Match tagged` blocks in ssh_config.
                            'P' => options.extend(as_option("Tag")),
                            // Forwardings, escape char and log file do not
                            // affect reaching the host.
                            _ => {}
                        }
                        break;
                    }
                    '4' | '6' | 'C' => options.push(format!("-{flag}")),
                    'K' => options.extend([
                        "-o".to_string(),
                        "GSSAPIAuthentication=yes".to_string(),
                        "-o".to_string(),
                        "GSSAPIDelegateCredentials=yes".to_string(),
                    ]),
                    // Background, no-command, config-dump and subsystem modes.
                    'f' | 'N' | 'G' | 'V' | 's' => return None,
                    _ => {}
                }
            }
        }

        let starts_a_hop = command_starts_a_hop(command.iter().map(|s| s.as_str()));
        if starts_a_hop {
            return None;
        }

        let destination = destination?;
        let (dest_user, host, dest_port) = split_destination(destination)?;
        if let Some(port) = port.or(dest_port) {
            options.push("-P".into());
            options.push(port);
        }
        let user = user.or(dest_user);
        let host_part = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.clone()
        };
        let destination = match user {
            Some(user) => format!("{user}@{host_part}"),
            None => host_part,
        };
        Some(Self {
            ssh: PathBuf::new(),
            args: args.to_vec(),
            scp,
            options,
            destination,
            host,
            pid: 0,
            cwd: PathBuf::new(),
        })
    }

    /// The `scp` arguments that copy `local` to `remote_path`. The local file
    /// is 0600 and `-p` keeps that mode on the remote copy.
    pub fn scp_args(&self, local: &Path, remote_path: &str) -> Vec<String> {
        // No -q: it also silences ssh's diagnostics, the reason the toast shows.
        let mut args: Vec<String> = ["-p", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        args.extend(self.options.iter().cloned());
        args.push("--".into());
        args.push(local.to_string_lossy().into_owned());
        args.push(format!("{}:{remote_path}", self.destination));
        args
    }

    /// The `scp` arguments that fetch `remote_path` to `local_dest`.
    /// Deliberately omits `-r` (directories are rejected) and `-p` (local file
    /// permissions are locked down to `0600` after transfer).
    pub fn scp_download_args(&self, remote_path: &str, local_dest: &Path) -> Vec<String> {
        let mut args: Vec<String> = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=10"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        args.extend(self.options.iter().cloned());
        args.push("--".into());
        args.push(format!("{}:{remote_path}", self.destination));
        args.push(local_dest.to_string_lossy().into_owned());
        args
    }

    /// True when ssh_config gives this session a `RemoteCommand` or a
    /// non-shell session type, which the command line does not show: the
    /// host then runs something else first (`tmux attach`, a further `ssh`),
    /// so the file may not land where the remote session reads it. Blocks while
    /// `ssh -G` reads the configuration.
    pub fn configured_remote_command(&self, on_slow: impl FnOnce()) -> bool {
        let mut args = vec!["-G".to_string()];
        args.extend(self.args.iter().cloned());
        match run_with_timeout(&self.ssh, &args, &self.cwd, CONFIG_TIMEOUT, on_slow) {
            Ok(config) => config_runs_a_command(&config),
            Err(err) => {
                log::debug!("ssh -G for {} failed: {err:#}", self.host);
                false
            }
        }
    }

    /// True when ssh_config runs a non-shell `SessionType` or a `RemoteCommand`
    /// that starts another hop (e.g. `ssh`, `docker`, `kubectl`, `sudo`).
    /// Unlike `configured_remote_command`, a `RemoteCommand` such as `tmux attach`
    /// on the target host is allowed so remote tmux links still open cleanly.
    ///
    /// Results are cached per running `ssh` process (`pid != 0`) so repeated
    /// Cmd+Clicks in the same session do not spawn `ssh -G` every time.
    pub fn configured_remote_hop(&self, on_slow: impl FnOnce()) -> bool {
        type HopCacheKey = (u32, PathBuf, Vec<String>, PathBuf);
        static HOP_CACHE: std::sync::OnceLock<Mutex<std::collections::HashMap<HopCacheKey, bool>>> =
            std::sync::OnceLock::new();

        let key = (self.pid != 0).then(|| {
            (
                self.pid,
                self.ssh.clone(),
                self.args.clone(),
                self.cwd.clone(),
            )
        });
        if let Some(ref key) = key {
            if let Ok(cache) = HOP_CACHE
                .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
                .lock()
            {
                if let Some(&cached) = cache.get(key) {
                    return cached;
                }
            }
        }

        let mut args = vec!["-G".to_string()];
        args.extend(self.args.iter().cloned());
        let is_hop = match run_with_timeout(&self.ssh, &args, &self.cwd, CONFIG_TIMEOUT, on_slow) {
            Ok(config) => config_runs_hop_command(&config),
            Err(err) => {
                log::debug!("ssh -G for {} failed: {err:#}", self.host);
                false
            }
        };

        if let Some(key) = key {
            if let Ok(mut cache) = HOP_CACHE
                .get_or_init(|| Mutex::new(std::collections::HashMap::new()))
                .lock()
            {
                if cache.len() >= MAX_HOP_CACHE_ENTRIES {
                    cache.clear();
                }
                cache.insert(key, is_hop);
            }
        }
        is_hop
    }

    /// Fetches a single regular file at `remote_path` into a private `0700`
    /// local temp directory (with mode `0600` and capped at
    /// `MAX_DOWNLOAD_FILE_BYTES`) and returns the local file path.
    pub fn download_file(
        &self,
        remote_path: &str,
        on_slow: impl FnOnce(),
    ) -> anyhow::Result<PathBuf> {
        self.download_file_with_limit(remote_path, MAX_DOWNLOAD_FILE_BYTES, on_slow)
    }

    fn download_file_with_limit(
        &self,
        remote_path: &str,
        max_bytes: u64,
        on_slow: impl FnOnce(),
    ) -> anyhow::Result<PathBuf> {
        validate_remote_download_path(remote_path)?;
        let raw_name = remote_path.rsplit('/').next().unwrap_or("file");
        let safe_name = sanitize_remote_filename(raw_name);
        let item_dir = create_remote_download_item_dir()?;
        let local_dest = item_dir.join(&safe_name);

        let result = run_with_timeout_impl(
            &self.scp,
            &self.scp_download_args(remote_path, &local_dest),
            &self.cwd,
            FILE_UPLOAD_TIMEOUT,
            Instant::now(),
            Some((&local_dest, max_bytes)),
            on_slow,
        );
        if let Err(err) = result {
            let _ = std::fs::remove_dir_all(&item_dir);
            return Err(err);
        }

        let meta = match std::fs::symlink_metadata(&local_dest) {
            Ok(meta) => meta,
            Err(err) => {
                let _ = std::fs::remove_dir_all(&item_dir);
                return Err(anyhow::anyhow!("{}: {err}", local_dest.display()));
            }
        };
        if !meta.file_type().is_file() {
            let _ = std::fs::remove_dir_all(&item_dir);
            anyhow::bail!("only regular files can be opened from remote hosts");
        }
        if meta.len() > max_bytes {
            let len = meta.len();
            let _ = std::fs::remove_dir_all(&item_dir);
            anyhow::bail!(
                "exceeds the {} limit ({})",
                format_byte_limit(max_bytes),
                format_over_limit(len, max_bytes)
            );
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(err) =
                std::fs::set_permissions(&local_dest, std::fs::Permissions::from_mode(0o600))
            {
                let _ = std::fs::remove_dir_all(&item_dir);
                return Err(anyhow::anyhow!(
                    "set 0600 permissions on {}: {err}",
                    local_dest.display()
                ));
            }
        }

        Ok(local_dest)
    }

    /// Copies `local` to the remote temporary directory and returns the
    /// remote path. Blocks until `scp` exits or the timeout passes; `on_slow`
    /// runs once if that takes longer than `SLOW_UPLOAD_NOTICE`.
    pub fn upload(&self, local: &Path, on_slow: impl FnOnce()) -> anyhow::Result<String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let extension = local.extension().and_then(|e| e.to_str()).unwrap_or("png");
        let remote_path = format!("/tmp/kaku-clipboard-{nanos}.{extension}");
        run_with_timeout(
            &self.scp,
            &self.scp_args(local, &remote_path),
            &self.cwd,
            UPLOAD_TIMEOUT,
            on_slow,
        )?;
        Ok(remote_path)
    }

    /// Copies dropped local regular files to `/tmp` on the remote host as
    /// `0600` files and returns their remote paths in order.
    ///
    /// Directories, symlinks, and other non-regular files are skipped without
    /// invoking `scp`. Drops exceeding the per-file or total size cap
    /// (`MAX_DROP_FILE_BYTES` / `MAX_DROP_TOTAL_BYTES`) are rejected before
    /// starting `scp`. Each regular file is staged locally as `0600` (opened
    /// with `O_NOFOLLOW`) so `scp -p` creates owner-only remote copies in
    /// world-readable `/tmp` without altering the source file's permissions.
    pub fn upload_files(
        &self,
        locals: &[PathBuf],
        on_slow: impl Fn(),
    ) -> anyhow::Result<DropUploadResult> {
        self.upload_files_with_limits(locals, MAX_DROP_FILE_BYTES, MAX_DROP_TOTAL_BYTES, on_slow)
    }

    fn upload_files_with_limits(
        &self,
        locals: &[PathBuf],
        max_file_bytes: u64,
        max_total_bytes: u64,
        on_slow: impl Fn(),
    ) -> anyhow::Result<DropUploadResult> {
        if locals.is_empty() {
            return Ok(DropUploadResult {
                remote_paths: Vec::new(),
                skipped_non_regular: 0,
            });
        }

        // Validate every dropped item up front before staging or starting scp.
        let mut regular_files = Vec::with_capacity(locals.len());
        let mut skipped_non_regular = 0usize;
        let mut total_bytes = 0u64;
        for local in locals {
            let meta = std::fs::symlink_metadata(local)
                .map_err(|err| anyhow::anyhow!("{}: {err}", local.display()))?;
            if !meta.file_type().is_file() {
                skipped_non_regular += 1;
                continue;
            }
            let size = meta.len();
            if size > max_file_bytes {
                anyhow::bail!(
                    "{}",
                    format_file_too_large_error(local, locals.len(), size, max_file_bytes)
                );
            }
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > max_total_bytes {
                anyhow::bail!(
                    "total size {} exceeds the {} limit",
                    format_over_limit(total_bytes, max_total_bytes),
                    format_byte_limit(max_total_bytes)
                );
            }
            regular_files.push(local);
        }

        if regular_files.is_empty() {
            anyhow::bail!("only regular files are supported (folders and symlinks are skipped)");
        }

        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let staging_dir = StagingDir::create(stamp)?;
        let batch_started = Instant::now();
        let mut uploaded = Vec::with_capacity(regular_files.len());
        let mut staged_total = 0u64;
        for (idx, local) in regular_files.iter().enumerate() {
            let remaining = max_total_bytes.saturating_sub(staged_total);
            let allowed = max_file_bytes.min(remaining);
            let (staged_path, copied) = stage_regular_file(
                local,
                staging_dir.path(),
                idx,
                allowed,
                locals.len(),
                max_file_bytes,
                max_total_bytes,
                staged_total,
            )?;
            staged_total = staged_total.saturating_add(copied);

            let remote_path = remote_drop_path(local, stamp, idx, regular_files.len());
            let upload_res = run_with_timeout_since(
                &self.scp,
                &self.scp_args(&staged_path, &remote_path),
                &self.cwd,
                FILE_UPLOAD_TIMEOUT,
                batch_started,
                &on_slow,
            );
            let _ = std::fs::remove_file(&staged_path);
            upload_res?;
            uploaded.push(remote_path);
        }

        Ok(DropUploadResult {
            remote_paths: uploaded,
            skipped_non_regular,
        })
    }
}

/// Exclusively created `0700` local directory for staging `0600` copies before
/// `scp -p`, removed automatically when the upload batch returns.
struct StagingDir(PathBuf);

impl StagingDir {
    fn create(stamp: u128) -> anyhow::Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..16 {
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = base.join(format!("kaku-ssh-drop-{pid}-{stamp}-{seq}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(anyhow::anyhow!(
                        "create staging directory {}: {err}",
                        path.display()
                    ));
                }
            }
        }
        anyhow::bail!("could not create unique staging directory");
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Stages `local` into a `0600` file inside `staging_dir` so `scp -p` writes
/// an owner-only file in remote `/tmp`. Uses `O_NOFOLLOW` and `fstat` to avoid
/// symlink TOCTOU races and bounds the copy to enforce the size cap even if
/// the source file grows while being read.
#[allow(clippy::too_many_arguments)]
fn stage_regular_file(
    local: &Path,
    staging_dir: &Path,
    index: usize,
    allowed_bytes: u64,
    total_files: usize,
    max_file_bytes: u64,
    max_total_bytes: u64,
    staged_so_far: u64,
) -> anyhow::Result<(PathBuf, u64)> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut src = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(local)
        .map_err(|err| anyhow::anyhow!("{}: {err}", local.display()))?;
    let meta = src
        .metadata()
        .map_err(|err| anyhow::anyhow!("{}: {err}", local.display()))?;
    if !meta.file_type().is_file() {
        anyhow::bail!("{} is not a regular file", local.display());
    }
    if meta.len() > allowed_bytes {
        if meta.len() > max_file_bytes {
            anyhow::bail!(
                "{}",
                format_file_too_large_error(local, total_files, meta.len(), max_file_bytes)
            );
        }
        let projected = staged_so_far.saturating_add(meta.len());
        anyhow::bail!(
            "total size {} exceeds the {} limit",
            format_over_limit(projected, max_total_bytes),
            format_byte_limit(max_total_bytes)
        );
    }

    let staged_path = staging_dir.join(format!("item-{index}"));
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staged_path)?;
    dst.set_permissions(std::fs::Permissions::from_mode(0o600))?;

    let mut limited = (&mut src).take(allowed_bytes.saturating_add(1));
    let copied = std::io::copy(&mut limited, &mut dst)?;
    if copied > allowed_bytes {
        let _ = std::fs::remove_file(&staged_path);
        if copied > max_file_bytes {
            anyhow::bail!(
                "{}",
                format_file_too_large_error(local, total_files, copied, max_file_bytes)
            );
        }
        let projected = staged_so_far.saturating_add(copied);
        anyhow::bail!(
            "total size {} exceeds the {} limit",
            format_over_limit(projected, max_total_bytes),
            format_byte_limit(max_total_bytes)
        );
    }

    Ok((staged_path, copied))
}

fn format_file_too_large_error(local: &Path, total_files: usize, size: u64, limit: u64) -> String {
    let over = format_over_limit(size, limit);
    let cap = format_byte_limit(limit);
    if total_files > 1 {
        let name = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| local.display().to_string());
        format!("{name} exceeds the {cap} limit ({over})")
    } else {
        format!("exceeds the {cap} limit ({over})")
    }
}

fn format_byte_limit(limit: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if limit >= MIB && limit % MIB == 0 {
        format!("{} MB", limit / MIB)
    } else if limit >= MIB {
        format!("{:.1} MB", limit as f64 / MIB as f64)
    } else {
        format!("{limit} bytes")
    }
}

fn format_over_limit(bytes: u64, limit: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    if limit >= MIB {
        // Round up to 0.1 MB so `limit + 1 byte` never displays as equal to `limit`.
        let tenths = ((bytes as f64) / (MIB as f64) * 10.0).ceil();
        format!("{:.1} MB", tenths / 10.0)
    } else {
        format!("{bytes} bytes")
    }
}

/// Builds a collision-free `/tmp/...` destination for a dropped regular file
/// while preserving its readable name and extension.
fn remote_drop_path(local: &Path, stamp: u128, index: usize, total: usize) -> String {
    let raw_name = local.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let safe_name = sanitize_remote_filename(raw_name);
    if total > 1 {
        format!("/tmp/kaku-drop-{stamp}-{index}-{safe_name}")
    } else {
        format!("/tmp/kaku-drop-{stamp}-{safe_name}")
    }
}

/// Keeps alphanumeric characters (including Unicode), `.`, `-`, and `_`,
/// replacing whitespace and shell metacharacters with `_` so the destination
/// is safe even under legacy `scp` and clean when pasted into a remote shell.
fn sanitize_remote_filename(raw: &str) -> String {
    const FALLBACK: &str = "file";
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_underscore = false;
    for ch in raw.chars() {
        if ch.is_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            if ch == '_' {
                if !prev_underscore {
                    cleaned.push('_');
                    prev_underscore = true;
                }
            } else {
                cleaned.push(ch);
                prev_underscore = false;
            }
        } else if !prev_underscore {
            cleaned.push('_');
            prev_underscore = true;
        }
    }
    let cleaned = cleaned.trim_matches('_');
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.' || c == '-') {
        return FALLBACK.to_string();
    }

    let cleaned = match cleaned.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() => {
            let trimmed_stem = stem.trim_end_matches('_');
            if trimmed_stem.is_empty() {
                format!(".{ext}")
            } else {
                format!("{trimmed_stem}.{ext}")
            }
        }
        _ => cleaned.to_string(),
    };

    truncate_filename_bytes(&cleaned, MAX_REMOTE_FILENAME_BYTES, FALLBACK)
}

fn truncate_filename_bytes(name: &str, max_bytes: usize, fallback: &str) -> String {
    if name.len() <= max_bytes {
        return name.to_string();
    }
    if let Some((stem, ext)) = name.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 && ext.len() + 2 <= max_bytes {
            let budget = max_bytes - 1 - ext.len();
            let prefix = take_utf8_prefix(stem, budget).trim_end_matches('_');
            if !prefix.is_empty() {
                return format!("{prefix}.{ext}");
            }
        }
    }
    let prefix = take_utf8_prefix(name, max_bytes).trim_end_matches('_');
    if prefix.is_empty() {
        fallback.to_string()
    } else {
        prefix.to_string()
    }
}

fn take_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// `[user@]host[:port]` from an ssh destination, which is either
/// `[user@]host` or `ssh://[user@]host[:port]`.
fn split_destination(dest: &str) -> Option<(Option<String>, String, Option<String>)> {
    let (uri, rest) = match dest.strip_prefix("ssh://") {
        Some(rest) => (true, rest.trim_end_matches('/')),
        None => (false, dest),
    };
    let (user, host_port) = match rest.rsplit_once('@') {
        Some((user, host)) => (Some(user.to_string()), host),
        None => (None, rest),
    };
    let (host, port) = if !uri {
        (host_port.to_string(), None)
    } else if let Some(bracketed) = host_port.strip_prefix('[') {
        let (host, after) = bracketed.split_once(']')?;
        let port = after.strip_prefix(':').map(str::to_string);
        (host.to_string(), port)
    } else {
        match host_port.split_once(':') {
            Some((host, port)) => (host.to_string(), Some(port.to_string())),
            None => (host_port.to_string(), None),
        }
    };
    // A host never starts with '-' or holds '/'; either would turn the scp
    // target into an option or a local path.
    if host.is_empty() || host.starts_with('-') || host.contains('/') {
        return None;
    }
    Some((user, host, port))
}

fn validate_remote_download_path(remote_path: &str) -> anyhow::Result<()> {
    if remote_path.is_empty()
        || remote_path.contains('\0')
        || remote_path.contains('\n')
        || remote_path.contains('\r')
    {
        anyhow::bail!("invalid remote path");
    }
    if !remote_path.starts_with('/') && !remote_path.starts_with("~/") {
        anyhow::bail!("remote path must be absolute or start with ~/");
    }
    if remote_path.ends_with('/') {
        anyhow::bail!("only regular files can be opened from remote hosts");
    }
    Ok(())
}

fn parse_cache_root_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("kaku-remote-open-")?;
    let pid_str = rest.split('-').next()?;
    pid_str.parse::<u32>().ok().filter(|&pid| pid > 0)
}

fn sweep_stale_download_cache_roots(base: &Path) {
    let current_pid = std::process::id();
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Some(pid) = parse_cache_root_pid(name_str) else {
            continue;
        };
        if pid == current_pid {
            continue;
        }
        let Ok(pid_t) = <libc::pid_t as std::convert::TryFrom<u32>>::try_from(pid) else {
            continue;
        };
        // SAFETY: signal 0 only probes whether `pid_t` still exists.
        let rc = unsafe { libc::kill(pid_t, 0) };
        if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn prune_download_cache_items(root: &Path, max_items: usize) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut items: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let seq = name.to_str()?.strip_prefix("item-")?.parse::<u64>().ok()?;
            Some((seq, entry.path()))
        })
        .collect();
    if items.len() <= max_items {
        return;
    }
    items.sort_by_key(|(seq, _)| *seq);
    let excess = items.len() - max_items;
    for (_, path) in items.into_iter().take(excess) {
        let _ = std::fs::remove_dir_all(path);
    }
}

fn remote_download_cache_root() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::OnceLock;

    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(root) = ROOT.get() {
        if root.is_dir() {
            return Ok(root.clone());
        }
    }

    let base = std::env::temp_dir();
    sweep_stale_download_cache_roots(&base);
    let pid = std::process::id();
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    for attempt in 0..16u64 {
        let path = base.join(format!("kaku-remote-open-{pid}-{stamp}-{attempt}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => {
                let _ = ROOT.set(path.clone());
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "create download cache directory {}: {err}",
                    path.display()
                ));
            }
        }
    }
    anyhow::bail!("could not create remote download cache directory");
}

fn create_remote_download_item_dir() -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let root = remote_download_cache_root()?;
    for _ in 0..16 {
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = root.join(format!("item-{seq}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {
                prune_download_cache_items(&root, MAX_CACHED_DOWNLOAD_ITEMS);
                return Ok(dir);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(anyhow::anyhow!(
                    "create download item directory {}: {err}",
                    dir.display()
                ));
            }
        }
    }
    anyhow::bail!("could not create unique download item directory");
}

fn command_starts_a_hop<'a>(args: impl IntoIterator<Item = &'a str>) -> bool {
    args.into_iter()
        .flat_map(|arg| arg.split_whitespace())
        // Quotes and shell operators around a word: `bash -lc 'ssh inner'`.
        .map(|word| word.trim_matches(|c: char| "'\"`;&|(){}".contains(c)))
        .any(|word| HOP_COMMANDS.contains(&word.rsplit('/').next().unwrap_or(word)))
}

/// Whether `ssh -G` output sets a remote command or a non-shell session.
fn config_runs_a_command(config: &str) -> bool {
    config.lines().any(|line| {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        match key.to_ascii_lowercase().as_str() {
            "remotecommand" => !value.is_empty() && !value.eq_ignore_ascii_case("none"),
            "sessiontype" => !value.eq_ignore_ascii_case("default"),
            _ => false,
        }
    })
}

/// Whether `ssh -G` output sets a non-shell session or a `RemoteCommand` that
/// starts another hop (`ssh`, `docker`, `sudo`, ...). Commands that stay on
/// the same host (such as `tmux attach`) return `false`.
fn config_runs_hop_command(config: &str) -> bool {
    config.lines().any(|line| {
        let (key, value) = line.split_once(' ').unwrap_or((line, ""));
        let value = value.trim();
        match key.to_ascii_lowercase().as_str() {
            "remotecommand" => {
                !value.is_empty()
                    && !value.eq_ignore_ascii_case("none")
                    && command_starts_a_hop(std::iter::once(value))
            }
            "sessiontype" => !value.eq_ignore_ascii_case("default"),
            _ => false,
        }
    })
}

/// The line of `scp`'s stderr that says why it failed. ssh prints notices
/// before the real error (an sshd `Banner`, OpenSSH 10's post-quantum
/// warning, a new known_hosts entry) and scp ends with a generic
/// `Connection closed`, so neither the first nor the last line will do.
fn failure_reason(stderr: &str) -> Option<String> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with("**"))
        .filter(|line| !line.starts_with("Warning: Permanently added"))
        // `LogLevel DEBUG` in ssh_config.
        .filter(|line| !line.starts_with("debug1:") && !line.starts_with("debug2:"))
        .filter(|line| !line.starts_with("debug3:"))
        .collect();
    let generic = |line: &str| {
        let line = line.trim_start_matches("scp: ");
        line.eq_ignore_ascii_case("Connection closed")
            || line.eq_ignore_ascii_case("lost connection")
    };
    lines
        .iter()
        .rev()
        .find(|line| !generic(line))
        .or_else(|| lines.last())
        .map(|line| line.to_string())
}

/// Reads a child's pipe on its own thread. Waiting for the child before
/// reading would let a chatty `LogLevel DEBUG3` fill the pipe and stall
/// scp; reading to the end on the waiting thread would hang when a
/// `ProxyCommand` leaves a process holding the pipe open.
struct PipeReader {
    buffer: Arc<Mutex<(Vec<u8>, bool)>>,
}

impl PipeReader {
    fn spawn(mut pipe: impl Read + Send + 'static) -> Self {
        let buffer = Arc::new(Mutex::new((Vec::new(), false)));
        let shared = Arc::clone(&buffer);
        crate::thread_util::spawn_with_pool(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut buffer = shared.lock().unwrap();
                        buffer.0.extend_from_slice(&chunk[..n]);
                        // Keep the tail, where the reason is, and only drain
                        // the rest.
                        if buffer.0.len() > 128 * 1024 {
                            let excess = buffer.0.len() - 64 * 1024;
                            buffer.0.drain(..excess);
                        }
                    }
                }
            }
            shared.lock().unwrap().1 = true;
        });
        Self { buffer }
    }

    /// What was read, waiting briefly for the end of the stream.
    fn take(self) -> String {
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.buffer.lock().unwrap().1 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let buffer = self.buffer.lock().unwrap();
        String::from_utf8_lossy(&buffer.0).into_owned()
    }
}

/// The PATH a child gets: Kaku's own, plus the usual Homebrew and user bin
/// directories. A Kaku opened from the Dock has launchd's minimal PATH, and
/// a `ProxyCommand` or `Match exec` in ssh_config often names a Homebrew
/// tool (`cloudflared`, `tsh`, `aws`).
fn child_path() -> String {
    let mut dirs: Vec<String> = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(str::to_string)
        .collect();
    let mut extra = vec![];
    if let Some(home) = dirs_next::home_dir() {
        extra.push(home.join(".local/bin").to_string_lossy().into_owned());
    }
    extra.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(str::to_string));
    for dir in extra {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

/// Runs `program` and returns its stdout. Fails with the reason from its
/// stderr when it exits unsuccessfully, or when `timeout` passes.
fn run_with_timeout(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
    on_slow: impl FnOnce(),
) -> anyhow::Result<String> {
    run_with_timeout_since(program, args, cwd, timeout, Instant::now(), on_slow)
}

fn run_with_timeout_since(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
    notice_since: Instant,
    on_slow: impl FnOnce(),
) -> anyhow::Result<String> {
    run_with_timeout_impl(program, args, cwd, timeout, notice_since, None, on_slow)
}

fn kill_child_process_group(child: &mut std::process::Child) {
    // Killing scp alone left its ssh (waiting on a key touch, say)
    // running as an orphan that held the pipes open.
    if let Ok(group) = <libc::pid_t as std::convert::TryFrom<u32>>::try_from(child.id()) {
        // SAFETY: `group` is the process group created for this
        // child above, and the child has not been reaped yet.
        unsafe {
            libc::killpg(group, libc::SIGKILL);
        }
    }
    child.kill().ok();
    child.wait().ok();
}

fn run_with_timeout_impl(
    program: &Path,
    args: &[String],
    cwd: &Path,
    timeout: Duration,
    notice_since: Instant,
    size_guard: Option<(&Path, u64)>,
    on_slow: impl FnOnce(),
) -> anyhow::Result<String> {
    let mut command = Command::new(program);
    if cwd.is_dir() {
        command.current_dir(cwd);
    }
    // A group of its own: scp runs ssh as a child, and the timeout below has
    // to end both.
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let mut child = command
        .args(args)
        .env("PATH", child_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| anyhow::anyhow!("{}: {err}", program.display()))?;
    let stdout = child.stdout.take().map(PipeReader::spawn);
    let stderr = child.stderr.take().map(PipeReader::spawn);
    let started = Instant::now();
    let mut on_slow = Some(on_slow);
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() {
                return Ok(stdout.map(PipeReader::take).unwrap_or_default());
            }
            let stderr = stderr.map(PipeReader::take).unwrap_or_default();
            let reason = failure_reason(&stderr)
                .unwrap_or_else(|| format!("{} exited with {status}", program.display()));
            anyhow::bail!("{reason}");
        }
        if let Some((path, max_bytes)) = size_guard {
            if let Ok(meta) = std::fs::symlink_metadata(path) {
                if meta.len() > max_bytes {
                    kill_child_process_group(&mut child);
                    anyhow::bail!(
                        "exceeds the {} limit ({})",
                        format_byte_limit(max_bytes),
                        format_over_limit(meta.len(), max_bytes)
                    );
                }
            }
        }
        if started.elapsed() > timeout {
            kill_child_process_group(&mut child);
            anyhow::bail!("timed out after {}s", timeout.as_secs());
        }
        if notice_since.elapsed() > SLOW_UPLOAD_NOTICE {
            if let Some(notice) = on_slow.take() {
                notice();
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeout_ends_the_helper_and_what_it_started() {
        // scp runs ssh as a child. Stand in for the pair with a shell that
        // starts a long sleep and records its pid.
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let args = vec![
            "-c".to_string(),
            "sleep 60 & echo $! > \"$0\"; wait".to_string(),
            pid_file.to_string_lossy().into_owned(),
        ];
        let err = run_with_timeout(
            Path::new("/bin/sh"),
            &args,
            dir.path(),
            Duration::from_millis(400),
            || {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{:#}", err);

        let grandchild: libc::pid_t = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        // SAFETY: signal 0 only asks whether the process exists.
        while unsafe { libc::kill(grandchild, 0) } == 0 {
            assert!(
                Instant::now() < deadline,
                "the helper's child {} outlived the timeout",
                grandchild
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn target(args: &[&str]) -> Option<SshTarget> {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        SshTarget::from_argv(&args, PathBuf::from("/usr/bin/scp"))
    }

    fn dest_and_options(args: &[&str]) -> Option<(String, Vec<String>)> {
        target(args).map(|t| (t.destination, t.options))
    }

    #[test]
    fn plain_destinations_keep_their_user() {
        assert_eq!(
            dest_and_options(&["devbox"]),
            Some(("devbox".into(), vec![]))
        );
        assert_eq!(
            dest_and_options(&["me@devbox", "-t", "tmux", "attach"]),
            Some(("me@devbox".into(), vec![]))
        );
        assert_eq!(
            dest_and_options(&["-l", "me", "devbox"]),
            Some(("me@devbox".into(), vec![]))
        );
    }

    #[test]
    fn connection_options_carry_over_to_scp() {
        let (dest, options) = dest_and_options(&[
            "-p2222",
            "-i",
            "~/.ssh/work",
            "-o",
            "IdentitiesOnly=yes",
            "-J",
            "bastion",
            "-tt",
            "-4A",
            "-S",
            "/tmp/ctl",
            "-L",
            "8080:localhost:80",
            "host",
        ])
        .unwrap();
        assert_eq!(dest, "host");
        assert_eq!(
            options,
            [
                "-i",
                "~/.ssh/work",
                "-o",
                "IdentitiesOnly=yes",
                "-J",
                "bastion",
                "-4",
                "-o",
                "ControlPath=/tmp/ctl",
                "-P",
                "2222",
            ]
        );
    }

    #[test]
    fn uri_and_ipv6_destinations_become_scp_targets() {
        assert_eq!(
            dest_and_options(&["ssh://me@host:2200"]),
            Some(("me@host".into(), vec!["-P".into(), "2200".into()]))
        );
        assert_eq!(
            dest_and_options(&["ssh://[::1]:2200/"]),
            Some(("[::1]".into(), vec!["-P".into(), "2200".into()]))
        );
        assert_eq!(
            dest_and_options(&["me@fe80::1"]),
            Some(("me@[fe80::1]".into(), vec![]))
        );
    }

    #[test]
    fn sessions_without_typed_input_are_skipped() {
        for args in [
            &["-N", "-L", "8080:localhost:80", "host"][..],
            &["-f", "host", "sleep", "60"],
            &["-W", "target:22", "bastion"],
            &["-O", "check", "host"],
            &["-G", "host"],
            &["-s", "host", "sftp"],
            &["-p"],
            &[],
            &["--", "-oProxyCommand=evil"],
            &["a/b"],
            // Read after the destination too.
            &["host", "-N", "-L", "8080:localhost:80"],
            &["host", "-W", "target:22"],
        ] {
            assert_eq!(target(args), None, "{args:?}");
        }
    }

    #[test]
    fn options_after_the_destination_still_apply() {
        let (dest, options) = dest_and_options(&["devbox", "-p", "2222", "-i", "key.pem"]).unwrap();
        assert_eq!(dest, "devbox");
        assert_eq!(options, ["-i", "key.pem", "-P", "2222"]);
        // The first plain word after the destination starts the command, so
        // its own flags are not ssh's.
        assert_eq!(
            dest_and_options(&["devbox", "tmux", "-p", "9"]),
            Some(("devbox".into(), vec![]))
        );
    }

    #[test]
    fn the_first_user_and_port_win_like_ssh() {
        assert_eq!(
            dest_and_options(&["-l", "alice", "bob@host"]),
            Some(("alice@host".into(), vec![]))
        );
        assert_eq!(
            dest_and_options(&["-p", "3333", "ssh://host:2200"]),
            Some(("host".into(), vec!["-P".into(), "3333".into()]))
        );
        assert_eq!(
            dest_and_options(&["-p", "1", "host", "-p", "2"]),
            Some(("host".into(), vec!["-P".into(), "1".into()]))
        );
    }

    #[test]
    fn tags_and_gssapi_reach_scp() {
        assert_eq!(
            dest_and_options(&["-K", "-P", "work", "host"]).unwrap().1,
            [
                "-o",
                "GSSAPIAuthentication=yes",
                "-o",
                "GSSAPIDelegateCredentials=yes",
                "-o",
                "Tag=work",
            ]
        );
    }

    #[test]
    fn a_further_hop_keeps_ctrl_v() {
        for args in [
            &["-t", "bastion", "ssh", "inner"][..],
            &["-t", "host", "sudo", "-iu", "svc", "claude"],
            &["-t", "host", "docker", "exec", "-it", "c", "claude"],
            &["-t", "host", "bash -lc 'ssh inner'"],
            &["-t", "host", "/usr/bin/ssh", "inner"],
        ] {
            assert_eq!(target(args), None, "{args:?}");
        }
        assert!(target(&["-t", "host", "tmux", "new", "-As", "main"]).is_some());
    }

    #[test]
    fn scp_args_end_the_options_before_the_paths() {
        let t = target(&["-p", "22", "me@host"]).unwrap();
        assert_eq!(
            t.scp_args(Path::new("/tmp/a.png"), "/tmp/kaku-clipboard-1.png"),
            [
                "-p",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-P",
                "22",
                "--",
                "/tmp/a.png",
                "me@host:/tmp/kaku-clipboard-1.png",
            ]
        );
    }

    #[test]
    fn upload_reports_the_remote_path_or_why_it_failed() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("clip.png");
        std::fs::write(&image, b"png").unwrap();
        let fake_scp = dir.path().join("scp");
        // Copies to <dir>/<remote path> so the test can see what arrived,
        // and records the directory it ran in.
        std::fs::write(
            &fake_scp,
            format!(
                "#!/bin/sh\npwd -P > '{root}/cwd'\nfor last; do :; done\n\
                 src=\"$(eval echo \\${{$(($#-1))}})\"\n\
                 mkdir -p '{root}/tmp' && cp \"$src\" '{root}'\"${{last#*:}}\"\n",
                root = dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            &fake_scp,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let ssh_cwd = dir.path().join("keys");
        std::fs::create_dir(&ssh_cwd).unwrap();
        let mut t = target(&["me@host"]).unwrap();
        t.scp = fake_scp.clone();
        t.cwd = ssh_cwd.clone();
        let remote = t
            .upload(&image, || panic!("a quick copy needs no notice"))
            .unwrap();
        // Relative -i/-F paths resolve where ssh was started.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("cwd"))
                .unwrap()
                .trim(),
            std::fs::canonicalize(&ssh_cwd).unwrap().to_str().unwrap()
        );
        assert!(remote.starts_with("/tmp/kaku-clipboard-") && remote.ends_with(".png"));
        assert_eq!(
            std::fs::read(dir.path().join(remote.trim_start_matches('/'))).unwrap(),
            b"png"
        );

        // OpenSSH 10 warns before the real error, and scp closes with a
        // generic line after it.
        std::fs::write(
            &fake_scp,
            "#!/bin/sh\necho >&2\n\
             echo '** WARNING: connection is not using a post-quantum key exchange algorithm.' >&2\n\
             echo '** This session may be vulnerable to \"store now, decrypt later\" attacks.' >&2\n\
             echo 'Welcome to the build farm' >&2\n\
             echo 'me@host: Permission denied (publickey).' >&2\n\
             echo 'scp: Connection closed' >&2\nexit 1\n",
        )
        .unwrap();
        let err = t.upload(&image, || {}).unwrap_err().to_string();
        assert_eq!(err, "me@host: Permission denied (publickey).");

        // More stderr than a pipe holds must not stall scp until the timeout.
        std::fs::write(
            &fake_scp,
            "#!/bin/sh\nyes 'debug3: chatty' | head -c 300000 >&2\n\
             echo 'ssh: connect to host host port 22: Connection refused' >&2\nexit 255\n",
        )
        .unwrap();
        let started = Instant::now();
        let err = t.upload(&image, || {}).unwrap_err().to_string();
        assert!(started.elapsed() < Duration::from_secs(10), "{}", err);
        assert_eq!(err, "ssh: connect to host host port 22: Connection refused");

        // A slow copy announces itself once.
        std::fs::write(&fake_scp, "#!/bin/sh\nsleep 1.5\nexit 1\n").unwrap();
        let mut notices = 0;
        t.upload(&image, || notices += 1).unwrap_err();
        assert_eq!(notices, 1);
    }

    #[test]
    fn failure_reason_skips_notices_and_the_closing_line() {
        assert_eq!(failure_reason(""), None);
        assert_eq!(
            failure_reason("scp: Connection closed\n").as_deref(),
            Some("scp: Connection closed")
        );
        assert_eq!(
            failure_reason(
                "Warning: Permanently added 'h' (ED25519) to the list of known hosts.\n\
                 ssh: connect to host h port 22: Operation timed out\nlost connection\n"
            )
            .as_deref(),
            Some("ssh: connect to host h port 22: Operation timed out")
        );
    }

    #[test]
    fn a_configured_remote_command_keeps_ctrl_v() {
        assert!(!config_runs_a_command(
            "user me\nhostname h\nrequesttty auto\nsessiontype default\n"
        ));
        assert!(config_runs_a_command(
            "sessiontype default\nremotecommand tmux attach\n"
        ));
        assert!(config_runs_a_command("sessiontype none\n"));
        assert!(config_runs_a_command("sessiontype subsystem\n"));

        // Asks the session's own ssh, with the arguments it started with.
        let dir = tempfile::tempdir().unwrap();
        let fake_ssh = dir.path().join("ssh");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\necho \"$@\" > '{}/args'\n\
                 echo 'sessiontype default'\necho 'remotecommand ssh inner'\n",
                dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(
            &fake_ssh,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let mut t = target(&["-p", "2222", "bastion"]).unwrap();
        t.ssh = fake_ssh;
        assert!(t.configured_remote_command(|| {}));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("args"))
                .unwrap()
                .trim(),
            "-G -p 2222 bastion"
        );

        // A slow check (`Match exec` in ssh_config) gets the toast too.
        std::fs::write(
            &dir.path().join("ssh"),
            "#!/bin/sh\nsleep 1.5\necho 'sessiontype default'\n",
        )
        .unwrap();
        let slow = std::cell::Cell::new(0);
        assert!(!t.configured_remote_command(|| slow.set(slow.get() + 1)));
        assert_eq!(slow.get(), 1);
    }

    #[test]
    fn sanitize_remote_filename_keeps_safe_names_and_strips_metacharacters() {
        assert_eq!(sanitize_remote_filename("report.pdf"), "report.pdf");
        assert_eq!(
            sanitize_remote_filename("my report (1).pdf"),
            "my_report_1.pdf"
        );
        assert_eq!(sanitize_remote_filename("archive.tar.gz"), "archive.tar.gz");
        assert_eq!(sanitize_remote_filename("测试 报告.pdf"), "测试_报告.pdf");
        assert_eq!(sanitize_remote_filename(".env"), ".env");
        assert_eq!(sanitize_remote_filename("..."), "file");
        assert_eq!(sanitize_remote_filename("$$$"), "file");
        assert_eq!(sanitize_remote_filename(""), "file");

        let injected = sanitize_remote_filename("$(whoami); rm -rf /.txt");
        assert!(
            injected
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_')),
            "unsafe chars remained in {:?}",
            injected
        );
        assert!(injected.ends_with(".txt"), "{:?}", injected);

        // Long UTF-8 filename stays within MAX_REMOTE_FILENAME_BYTES and keeps its extension.
        let long_cjk = format!("{}.png", "日志".repeat(40));
        let truncated = sanitize_remote_filename(&long_cjk);
        assert!(truncated.len() <= MAX_REMOTE_FILENAME_BYTES);
        assert!(truncated.ends_with(".png"), "{:?}", truncated);
    }

    #[test]
    fn remote_drop_path_disambiguates_multiple_files() {
        let a = Path::new("/tmp/a/notes.txt");
        let b = Path::new("/tmp/b/notes.txt");
        assert_eq!(remote_drop_path(a, 42, 0, 1), "/tmp/kaku-drop-42-notes.txt");
        let p0 = remote_drop_path(a, 42, 0, 2);
        let p1 = remote_drop_path(b, 42, 1, 2);
        assert_eq!(p0, "/tmp/kaku-drop-42-0-notes.txt");
        assert_eq!(p1, "/tmp/kaku-drop-42-1-notes.txt");
        assert_ne!(p0, p1);
    }

    #[test]
    fn size_limit_formatting_rounds_up_above_cap() {
        assert_eq!(format_byte_limit(MAX_DROP_FILE_BYTES), "50 MB");
        assert_eq!(
            format_over_limit(MAX_DROP_FILE_BYTES + 1, MAX_DROP_FILE_BYTES),
            "50.1 MB"
        );
        assert_eq!(format_byte_limit(100), "100 bytes");
        assert_eq!(format_over_limit(101, 100), "101 bytes");
    }

    #[test]
    fn upload_files_enforces_regular_files_0600_mode_and_size_caps() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let src_a = dir.path().join("src_a");
        let src_b = dir.path().join("src_b");
        let sub_dir = dir.path().join("bundle");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::create_dir_all(&sub_dir).unwrap();

        let file_a = src_a.join("my report (1).txt");
        let file_b = src_b.join("my report (1).txt");
        std::fs::write(&file_a, b"alpha").unwrap();
        std::fs::write(&file_b, b"beta").unwrap();
        // World-readable source modes must become 0600 when staged for scp -p,
        // without altering the original local files.
        std::fs::set_permissions(&file_a, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&file_b, std::fs::Permissions::from_mode(0o755)).unwrap();

        let symlink_to_file = dir.path().join("link.txt");
        std::os::unix::fs::symlink(&file_a, &symlink_to_file).unwrap();

        let call_log = dir.path().join("scp-calls");
        let fake_scp = dir.path().join("scp");
        // Stand-in scp that rejects `-r`, asserts the staged source file is 0600,
        // and copies with `-p` to `<dir>/<remote path>`.
        std::fs::write(
            &fake_scp,
            format!(
                "#!/bin/sh\n\
                 echo call >> '{calls}'\n\
                 for arg; do\n\
                   if [ \"$arg\" = \"-r\" ]; then\n\
                     echo 'unexpected -r flag' >&2\n\
                     exit 2\n\
                   fi\n\
                 done\n\
                 for last; do :; done\n\
                 src=\"$(eval echo \\\"\\${{$(($#-1))}}\\\")\"\n\
                 mode=\"$(stat -f %Lp \"$src\")\"\n\
                 if [ \"$mode\" != \"600\" ]; then\n\
                   echo \"expected 600 staged mode, got $mode\" >&2\n\
                   exit 3\n\
                 fi\n\
                 dst='{root}'\"${{last#*:}}\"\n\
                 mkdir -p \"$(dirname \"$dst\")\"\n\
                 cp -p \"$src\" \"$dst\"\n",
                calls = call_log.display(),
                root = dir.path().display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_scp, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut t = target(&["me@host"]).unwrap();
        t.scp = fake_scp.clone();
        t.cwd = dir.path().to_path_buf();

        // Single regular file uploads as 0600 without changing local permissions.
        let single = t
            .upload_files(std::slice::from_ref(&file_a), || {
                panic!("quick upload needs no notice")
            })
            .unwrap();
        assert_eq!(single.skipped_non_regular, 0);
        assert_eq!(single.remote_paths.len(), 1);
        assert!(single.remote_paths[0].starts_with("/tmp/kaku-drop-"));
        assert!(
            single.remote_paths[0].ends_with("-my_report_1.txt"),
            "{}",
            single.remote_paths[0]
        );
        let copied_a = dir
            .path()
            .join(single.remote_paths[0].trim_start_matches('/'));
        assert_eq!(std::fs::read(&copied_a).unwrap(), b"alpha");
        assert_eq!(
            std::fs::metadata(&copied_a).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&file_a).unwrap().permissions().mode() & 0o777,
            0o644
        );

        // Mixed drop skips directories and symlinks and uploads only the regular files.
        let mixed = t
            .upload_files(
                &[
                    file_a.clone(),
                    sub_dir.clone(),
                    symlink_to_file.clone(),
                    file_b.clone(),
                ],
                || {},
            )
            .unwrap();
        assert_eq!(mixed.skipped_non_regular, 2);
        assert_eq!(mixed.remote_paths.len(), 2);
        assert_ne!(mixed.remote_paths[0], mixed.remote_paths[1]);
        let copied_b = dir
            .path()
            .join(mixed.remote_paths[1].trim_start_matches('/'));
        assert_eq!(std::fs::read(&copied_b).unwrap(), b"beta");
        assert_eq!(
            std::fs::metadata(&copied_b).unwrap().permissions().mode() & 0o777,
            0o600
        );

        // Directories or symlinks alone are rejected without invoking scp.
        let _ = std::fs::remove_file(&call_log);
        let err = t
            .upload_files(&[sub_dir.clone(), symlink_to_file.clone()], || {})
            .unwrap_err();
        assert!(err.to_string().contains("only regular files"), "{:#}", err);
        assert!(
            !call_log.exists(),
            "scp must not run for directories/symlinks"
        );

        // Per-file and total size limits reject before invoking scp.
        let err = t
            .upload_files_with_limits(std::slice::from_ref(&file_a), 4, 100, || {})
            .unwrap_err();
        assert!(err.to_string().contains("4 bytes"), "{:#}", err);
        assert!(
            !call_log.exists(),
            "scp must not run when per-file cap is exceeded"
        );

        let err = t
            .upload_files_with_limits(&[file_a.clone(), file_b.clone()], 5, 8, || {})
            .unwrap_err();
        assert!(err.to_string().contains("total size"), "{:#}", err);
        assert!(
            !call_log.exists(),
            "scp must not run when total cap is exceeded"
        );

        // Exact boundary (5 + 4 == 9) succeeds.
        let exact = t
            .upload_files_with_limits(&[file_a.clone(), file_b.clone()], 5, 9, || {})
            .unwrap();
        assert_eq!(exact.remote_paths.len(), 2);

        // Missing local path fails before invoking scp.
        let _ = std::fs::remove_file(&call_log);
        let missing = dir.path().join("does-not-exist.txt");
        let err = t.upload_files(&[missing], || {}).unwrap_err();
        assert!(err.to_string().contains("does-not-exist.txt"), "{:#}", err);
        assert!(!call_log.exists());

        // A failing upload returns the scp stderr reason and stops the batch.
        let count_file = dir.path().join("calls");
        std::fs::write(
            &fake_scp,
            format!(
                "#!/bin/sh\n\
                 echo x >> '{calls}'\n\
                 echo 'me@host: Permission denied (publickey).' >&2\n\
                 echo 'scp: Connection closed' >&2\n\
                 exit 1\n",
                calls = count_file.display()
            ),
        )
        .unwrap();
        let err = t
            .upload_files(&[file_a.clone(), file_b.clone()], || {})
            .unwrap_err()
            .to_string();
        assert_eq!(err, "me@host: Permission denied (publickey).");
        assert_eq!(
            std::fs::read_to_string(&count_file)
                .unwrap()
                .lines()
                .count(),
            1,
            "batch should stop after the first failed transfer"
        );

        // Cumulative slow multi-file upload triggers the slow notice.
        std::fs::write(&fake_scp, "#!/bin/sh\nsleep 0.7\nexit 0\n").unwrap();
        let notices = std::sync::atomic::AtomicUsize::new(0);
        t.upload_files(&[file_a, file_b], || {
            notices.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })
        .unwrap();
        assert!(
            notices.load(std::sync::atomic::Ordering::Relaxed) >= 1,
            "expected slow upload notice across cumulative batch"
        );
    }

    #[test]
    fn remote_hop_config_allows_tmux_and_blocks_further_hops() {
        assert!(!config_runs_hop_command(
            "sessiontype default\nremotecommand tmux attach\n"
        ));
        assert!(!config_runs_hop_command(
            "sessiontype default\nremotecommand tmux new -As main\n"
        ));
        assert!(!config_runs_hop_command(
            "sessiontype default\nremotecommand none\n"
        ));
        assert!(config_runs_hop_command(
            "sessiontype default\nremotecommand ssh inner\n"
        ));
        assert!(config_runs_hop_command(
            "sessiontype default\nremotecommand docker exec -it dev bash\n"
        ));
        assert!(config_runs_hop_command("sessiontype none\n"));
        assert!(config_runs_hop_command("sessiontype subsystem\n"));
    }

    #[test]
    fn scp_download_args_fetch_single_file_without_recursive_or_preserve_mode() {
        let t = target(&["-p", "2222", "me@host"]).unwrap();
        assert_eq!(
            t.scp_download_args("/tmp/chart.png", Path::new("/local/chart.png")),
            [
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=10",
                "-P",
                "2222",
                "--",
                "me@host:/tmp/chart.png",
                "/local/chart.png",
            ]
        );
    }

    #[test]
    fn download_file_fetches_as_0600_and_enforces_size_and_path_guards() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let remote_root = dir.path().join("remote");
        std::fs::create_dir_all(remote_root.join("tmp")).unwrap();
        let remote_img = remote_root.join("tmp/chart.png");
        std::fs::write(&remote_img, b"PNGDATA").unwrap();
        // Even if remote copy had 0755, downloaded local file must be 0600.
        std::fs::set_permissions(&remote_img, std::fs::Permissions::from_mode(0o755)).unwrap();

        let fake_scp = dir.path().join("scp");
        std::fs::write(
            &fake_scp,
            format!(
                "#!/bin/sh\n\
                 for last; do :; done\n\
                 src=\"$(eval echo \\\"\\${{$(($#-1))}}\\\")\"\n\
                 rpath=\"${{src#*:}}\"\n\
                 cp '{root}'\"$rpath\" \"$last\"\n\
                 chmod 755 \"$last\"\n",
                root = remote_root.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_scp, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut t = target(&["me@host"]).unwrap();
        t.scp = fake_scp.clone();
        t.cwd = dir.path().to_path_buf();

        let downloaded = t
            .download_file_with_limit("/tmp/chart.png", 1024, || {
                panic!("quick download needs no notice")
            })
            .unwrap();
        assert_eq!(downloaded.file_name().unwrap(), "chart.png");
        assert_eq!(std::fs::read(&downloaded).unwrap(), b"PNGDATA");
        assert_eq!(
            std::fs::metadata(&downloaded).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let _ = std::fs::remove_dir_all(downloaded.parent().unwrap());

        // Rejects invalid/relative/directory remote paths before invoking scp.
        assert!(t
            .download_file_with_limit("relative/a.png", 1024, || {})
            .is_err());
        assert!(t.download_file_with_limit("", 1024, || {}).is_err());
        assert!(t
            .download_file_with_limit("/tmp/bad\npath", 1024, || {})
            .is_err());
        assert!(t
            .download_file_with_limit("/tmp/dir/", 1024, || {})
            .is_err());

        // Rejects files exceeding the byte cap.
        let err = t
            .download_file_with_limit("/tmp/chart.png", 4, || {})
            .unwrap_err();
        assert!(err.to_string().contains("4 bytes"), "{:#}", err);

        // Surfaces scp stderr errors cleanly.
        std::fs::write(
            &fake_scp,
            "#!/bin/sh\necho 'scp: /tmp/missing.png: No such file or directory' >&2\nexit 1\n",
        )
        .unwrap();
        let err = t
            .download_file_with_limit("/tmp/missing.png", 1024, || {})
            .unwrap_err();
        assert!(
            err.to_string().contains("No such file or directory"),
            "{:#}",
            err
        );
    }

    #[test]
    fn configured_remote_hop_caches_per_ssh_pid() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let fake_ssh = dir.path().join("ssh");
        std::fs::write(
            &fake_ssh,
            format!(
                "#!/bin/sh\necho x >> '{}'\necho 'sessiontype default'\necho 'remotecommand tmux attach'\n",
                calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut t = target(&["me@devbox"]).unwrap();
        t.ssh = fake_ssh;
        t.pid = 999_991;
        t.cwd = dir.path().to_path_buf();

        assert!(!t.configured_remote_hop(|| {}));
        assert!(!t.configured_remote_hop(|| {}));
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap().lines().count(),
            1,
            "second lookup for the same ssh pid should hit the cache"
        );
    }

    #[test]
    fn download_cache_prunes_oldest_items_and_parses_owner_pids() {
        assert_eq!(
            parse_cache_root_pid("kaku-remote-open-12345-999-0"),
            Some(12345)
        );
        assert_eq!(parse_cache_root_pid("kaku-remote-open-0-999-0"), None);
        assert_eq!(parse_cache_root_pid("other-dir"), None);

        let dir = tempfile::tempdir().unwrap();
        for seq in 0..5 {
            let item = dir.path().join(format!("item-{seq}"));
            std::fs::create_dir(&item).unwrap();
            std::fs::write(item.join("a.png"), b"x").unwrap();
        }
        prune_download_cache_items(dir.path(), 2);
        assert!(!dir.path().join("item-0").exists());
        assert!(!dir.path().join("item-1").exists());
        assert!(!dir.path().join("item-2").exists());
        assert!(dir.path().join("item-3").exists());
        assert!(dir.path().join("item-4").exists());
    }
}
