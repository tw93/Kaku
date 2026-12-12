#![allow(clippy::all)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[cfg(feature = "lua")]
use wezterm_dynamic::{FromDynamic, ToDynamic};

mod macos;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "lua", derive(FromDynamic, ToDynamic))]
pub enum LocalProcessStatus {
    Idle,
    Run,
    Sleep,
    Stop,
    Zombie,
    Tracing,
    Dead,
    Wakekill,
    Waking,
    Parked,
    LockBlocked,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub uid: u32,
    pub start_time_sec: u64,
    pub start_time_usec: u64,
    pub status: LocalProcessStatus,
    pub controlling_tty_dev: u32,
}

#[derive(Debug, Clone)]
#[cfg_attr(feature = "lua", derive(FromDynamic, ToDynamic))]
pub struct LocalProcessInfo {
    /// The process identifier
    pub pid: u32,
    /// The parent process identifier
    pub ppid: u32,
    /// The process group identifier. Used to distinguish the tty's
    /// foreground job from backgrounded processes in the same tree.
    pub pgid: u32,
    /// The COMM name of the process. May not bear any relation to
    /// the executable image name. May be changed at runtime by
    /// the process.
    /// Many systems truncate this
    /// field to 15-16 characters.
    pub name: String,
    /// Path to the executable image
    pub executable: PathBuf,
    /// The argument vector.
    /// Some systems allow changing the argv block at runtime
    /// eg: setproctitle().
    pub argv: Vec<String>,
    /// The current working directory for the process, or an empty
    /// path if it was not accessible for some reason.
    pub cwd: PathBuf,
    /// The status of the process. Not all possible values are
    /// portably supported on all systems.
    pub status: LocalProcessStatus,
    /// A clock value in unspecified system dependent units that
    /// indicates the relative age of the process.
    pub start_time: u64,
    /// Child processes, keyed by pid
    pub children: HashMap<u32, LocalProcessInfo>,
}
#[cfg(feature = "lua")]
luahelper::impl_lua_conversion_dynamic!(LocalProcessInfo);

impl LocalProcessInfo {
    /// Walk this sub-tree of processes and return a unique set
    /// of executable base names. eg: `foo/bar` and `woot/bar`
    /// produce a set containing just `bar`.
    pub fn flatten_to_exe_names(&self) -> HashSet<String> {
        let mut names = HashSet::new();

        fn flatten(item: &LocalProcessInfo, names: &mut HashSet<String>) {
            if let Some(name) = executable_display_name(&item.executable) {
                names.insert(name);
            }
            for proc in item.children.values() {
                flatten(proc, names);
            }
        }

        flatten(self, &mut names);
        names
    }

    /// Like `flatten_to_exe_names`, but only includes processes whose process
    /// group id matches `pgid`. Lets callers consider just the tty's foreground
    /// job and ignore backgrounded daemons (e.g. gitstatusd) that live in the
    /// same process tree but a different process group.
    pub fn flatten_to_exe_names_in_group(&self, pgid: u32) -> HashSet<String> {
        let mut names = HashSet::new();

        fn flatten(item: &LocalProcessInfo, pgid: u32, names: &mut HashSet<String>) {
            if item.pgid == pgid {
                if let Some(name) = executable_display_name(&item.executable) {
                    names.insert(name);
                }
            }
            for proc in item.children.values() {
                flatten(proc, pgid, names);
            }
        }

        flatten(self, pgid, &mut names);
        names
    }
}

/// The name a person knows an executable by. Tools that install each
/// release side by side name the file after the release
/// (`~/.local/share/claude/versions/2.1.346`), and the product is the
/// directory above `versions`.
fn executable_display_name(path: &std::path::Path) -> Option<String> {
    let file = path.file_name()?.to_string_lossy();
    let is_version = file.starts_with(|c: char| c.is_ascii_digit())
        && file.chars().all(|c| c.is_ascii_digit() || c == '.');
    if is_version {
        let versions = path.parent()?;
        if versions.file_name().is_some_and(|dir| dir == "versions") {
            if let Some(product) = versions.parent().and_then(|dir| dir.file_name()) {
                return Some(product.to_string_lossy().into_owned());
            }
        }
    }
    Some(file.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_versioned_install_is_named_after_its_product() {
        let mut claude = proc(7, 7, "claude", vec![]);
        claude.executable = PathBuf::from("/Users/u/.local/share/claude/versions/2.1.346");
        let tree = proc(1, 1, "zsh", vec![claude]);
        assert_eq!(
            tree.flatten_to_exe_names(),
            HashSet::from(["zsh".to_string(), "claude".to_string()])
        );
        assert_eq!(
            tree.flatten_to_exe_names_in_group(7),
            HashSet::from(["claude".to_string()])
        );
        // A version-looking name anywhere else stays what it is.
        assert_eq!(
            executable_display_name(std::path::Path::new("/opt/tools/3.12")),
            Some("3.12".to_string())
        );
        assert_eq!(
            executable_display_name(std::path::Path::new("/usr/bin/python3.12")),
            Some("python3.12".to_string())
        );
    }

    fn proc(pid: u32, pgid: u32, exe: &str, children: Vec<LocalProcessInfo>) -> LocalProcessInfo {
        LocalProcessInfo {
            pid,
            ppid: 0,
            pgid,
            name: exe.to_string(),
            executable: PathBuf::from(format!("/usr/bin/{exe}")),
            argv: vec![],
            cwd: PathBuf::new(),
            status: LocalProcessStatus::Run,
            start_time: 0,
            children: children.into_iter().map(|c| (c.pid, c)).collect(),
        }
    }

    #[test]
    fn group_filter_ignores_background_daemon() {
        // Idle shell in foreground group 100, with a backgrounded gitstatusd
        // daemon in its own group 200 living in the same process tree.
        let tree = proc(100, 100, "zsh", vec![proc(150, 200, "gitstatusd", vec![])]);

        // Whole-tree view sees both processes.
        assert_eq!(
            tree.flatten_to_exe_names(),
            HashSet::from(["zsh".to_string(), "gitstatusd".to_string()])
        );

        // Foreground-group view sees only the shell.
        assert_eq!(
            tree.flatten_to_exe_names_in_group(100),
            HashSet::from(["zsh".to_string()])
        );
    }

    #[test]
    fn group_filter_keeps_foreground_job_children() {
        // A foreground `./build.sh` (bash) that shells out to make stays in the
        // same foreground group and must remain visible.
        let tree = proc(100, 300, "bash", vec![proc(160, 300, "make", vec![])]);

        assert_eq!(
            tree.flatten_to_exe_names_in_group(300),
            HashSet::from(["bash".to_string(), "make".to_string()])
        );
    }
}
