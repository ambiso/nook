//! Landlock restrictions for host code that handles guest data.
//!
//! A helper opens what it needs first, then gives up every other file,
//! network and IPC access before it reads, parses or walks anything the guest
//! wrote. This is a second layer behind the `openat2` resolution and size
//! limits, not a replacement for them.
//!
//! Rules take descriptors, never paths: callers open each hierarchy with the
//! same symlink-refusing resolution they already use, so a guest symlink
//! cannot widen a rule.

use crate::config::Profile;
use crate::config::Result;
use landlock::{
    ABI, Access, AccessFs, AccessNet, BitFlags, PathBeneath, RestrictSelfAttr, RulesetAttr,
    RulesetCreatedAttr, RulesetStatus, Scope,
};
use std::os::fd::OwnedFd;

/// The newest ABI whose access rights Nook has reviewed. Older kernels
/// enforce the subset they know.
const ABI_REVIEWED: ABI = ABI::V10;

/// Manifest key set by `programs.nook.landlock`.
pub const PROFILE_KEY: &str = "landlock";

/// Whether a missing Landlock restriction is an error.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Run without the restriction when the kernel cannot enforce it, and
    /// say so on standard error.
    #[default]
    BestEffort,
    /// Fail instead of running unrestricted.
    Required,
}

impl Mode {
    /// The mode the owner chose for this profile. Profiles from before the
    /// option, and the default, are best effort.
    pub fn of(profile: &Profile) -> Self {
        match profile.values.get(PROFILE_KEY).map(String::as_str) {
            Some("required") => Self::Required,
            _ => Self::BestEffort,
        }
    }
}

/// What a restriction applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Every thread of the process. Needs Landlock ABI 8 (Linux 7.0) when
    /// the process has more than one thread.
    Process,
    /// Only the calling thread. The rest of the process keeps its access.
    Thread,
}

/// The hierarchies a restricted helper may still use. Everything else is
/// denied: files, TCP and UDP ports, pathname and abstract UNIX sockets, as
/// far as the kernel's ABI knows them.
#[derive(Default)]
pub struct Rules {
    /// Read files and list directories beneath these.
    pub read: Vec<OwnedFd>,
    /// Also create, replace, truncate and remove regular files and
    /// directories beneath these.
    pub write: Vec<OwnedFd>,
    /// List directories and remove entries beneath these, and nothing else.
    pub remove: Vec<OwnedFd>,
    /// Deny signals to processes outside the restriction. Leave this off
    /// when the helper must still signal a child it started before.
    pub scope_signals: bool,
}

/// How much of the restriction the kernel enforces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enforcement {
    /// Everything requested.
    Full,
    /// The part this kernel's Landlock ABI knows.
    Partial,
    /// Nothing: the kernel lacks Landlock, or it is disabled at boot.
    None,
}

fn read_access() -> BitFlags<AccessFs> {
    AccessFs::ReadFile | AccessFs::ReadDir
}

fn write_access() -> BitFlags<AccessFs> {
    read_access()
        | AccessFs::WriteFile
        | AccessFs::Truncate
        | AccessFs::MakeReg
        | AccessFs::MakeDir
        | AccessFs::RemoveFile
        | AccessFs::RemoveDir
        | AccessFs::Refer
}

fn remove_access() -> BitFlags<AccessFs> {
    AccessFs::ReadDir | AccessFs::RemoveFile | AccessFs::RemoveDir
}

fn thread_count() -> std::io::Result<usize> {
    Ok(std::fs::read_dir("/proc/self/task")?.count())
}

/// Restricts `target` to `rules`. `what` names the helper in messages.
///
/// In [`Mode::Required`], fails when the kernel enforces nothing, or when a
/// [`Target::Process`] restriction would leave other threads unrestricted.
/// In [`Mode::BestEffort`], says so on standard error and continues.
pub fn restrict(rules: Rules, target: Target, mode: Mode, what: &str) -> Result<Enforcement> {
    restrict_reporting(rules, target, mode, what, true)
}

/// [`restrict`] without the message in [`Mode::BestEffort`], for callers
/// whose standard error is a full-screen terminal interface.
pub fn restrict_quietly(
    rules: Rules,
    target: Target,
    mode: Mode,
    what: &str,
) -> Result<Enforcement> {
    restrict_reporting(rules, target, mode, what, false)
}

fn restrict_reporting(
    rules: Rules,
    target: Target,
    mode: Mode,
    what: &str,
    report: bool,
) -> Result<Enforcement> {
    let (enforcement, all_threads) =
        apply(rules, target).map_err(|error| format!("Landlock for {what}: {error}"))?;
    let problem = match (enforcement, all_threads) {
        (Enforcement::None, _) => Some(("Landlock is not available", "without it")),
        (_, false) => Some((
            "Landlock cannot restrict this process's other threads before Linux 7.0",
            "with only its current thread restricted",
        )),
        _ => None,
    };
    match (problem, mode) {
        (Some((problem, _)), Mode::Required) => Err(format!(
            "{problem}, and programs.nook.landlock is \"required\"; refusing to run {what}"
        )
        .into()),
        (Some((problem, how)), Mode::BestEffort) => {
            if report {
                eprintln!("nook: {problem}; {what} runs {how}");
            }
            Ok(enforcement)
        }
        (None, _) => Ok(enforcement),
    }
}

/// Returns the enforcement and whether every thread that needed it got it.
fn apply(rules: Rules, target: Target) -> Result<(Enforcement, bool)> {
    // Count before restricting: /proc may be out of reach afterwards.
    let threads = match target {
        Target::Process => thread_count()?,
        Target::Thread => 1,
    };
    let mut scopes: BitFlags<Scope> = Scope::AbstractUnixSocket.into();
    if rules.scope_signals {
        scopes |= Scope::Signal;
    }
    let mut ruleset = landlock::Ruleset::default()
        .handle_access(AccessFs::from_all(ABI_REVIEWED))?
        .handle_access(AccessNet::from_all(ABI_REVIEWED))?
        .scope(scopes)?
        .create()?;
    for (fds, access) in [
        (rules.read, read_access()),
        (rules.write, write_access()),
        (rules.remove, remove_access()),
    ] {
        for fd in fds {
            ruleset = ruleset.add_rule(PathBeneath::new(fd, access))?;
        }
    }
    if target == Target::Process {
        ruleset = ruleset.all_threads(true)?;
    }
    let status = ruleset.restrict_self()?;
    let enforcement = match status.ruleset {
        RulesetStatus::FullyEnforced => Enforcement::Full,
        RulesetStatus::PartiallyEnforced => Enforcement::Partial,
        RulesetStatus::NotEnforced => Enforcement::None,
    };
    let all_threads = target == Target::Thread || status.all_threads || threads == 1;
    Ok((enforcement, all_threads))
}

#[cfg(test)]
mod tests {
    use super::*;
    use landlock::{CompatLevel, Compatible};
    use std::fs::File;
    use std::net::TcpListener;
    use std::path::Path;

    fn open_path(path: &Path) -> OwnedFd {
        rustix::fs::open(
            path,
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )
        .unwrap()
    }

    /// Runs `check` on a fresh thread restricted to `rules`, so the test
    /// harness keeps its access. Returns `None` when this kernel or
    /// container does not enforce Landlock.
    fn restricted<T: Send + 'static>(
        rules: Rules,
        check: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        std::thread::spawn(move || {
            match restrict(rules, Target::Thread, Mode::BestEffort, "a test").unwrap() {
                Enforcement::None => {
                    eprintln!("skipped: Landlock is not enforced here");
                    None
                }
                _ => Some(check()),
            }
        })
        .join()
        .unwrap()
    }

    #[test]
    fn rules_allow_only_their_hierarchies() {
        let root = tempfile::tempdir().unwrap();
        for name in ["read", "write", "remove", "other"] {
            std::fs::create_dir(root.path().join(name)).unwrap();
            std::fs::write(root.path().join(name).join("file"), "data").unwrap();
        }
        let path = root.path().to_owned();
        let rules = Rules {
            read: vec![open_path(&path.join("read"))],
            write: vec![open_path(&path.join("write"))],
            remove: vec![open_path(&path.join("remove"))],
            scope_signals: true,
        };
        let Some(results) = restricted(rules, move || {
            let p = |name: &str| path.join(name);
            [
                std::fs::read(p("read/file")).is_ok(),
                std::fs::write(p("read/new"), "x").is_err(),
                std::fs::read(p("other/file")).is_err(),
                std::fs::read_dir(p("other")).is_err(),
                std::fs::write(p("write/new"), "x").is_ok(),
                std::fs::rename(p("write/new"), p("write/renamed")).is_ok(),
                std::fs::create_dir(p("write/dir")).is_ok(),
                std::fs::remove_file(p("write/file")).is_ok(),
                std::fs::read_dir(p("remove")).is_ok(),
                File::open(p("remove/file")).is_err(),
                std::fs::remove_file(p("remove/file")).is_ok(),
                std::fs::write(p("remove/new"), "x").is_err(),
            ]
        }) else {
            return;
        };
        assert_eq!(results, [true; 12]);
    }

    #[test]
    fn network_and_unrelated_files_are_denied() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let Some((connect, passwd)) = restricted(Rules::default(), move || {
            (
                std::net::TcpStream::connect(address).is_err(),
                std::fs::read("/etc/passwd").is_err(),
            )
        }) else {
            return;
        };
        assert!(passwd, "files outside every rule must be denied");
        // Best-effort silently ignores TCP before ABI 4 (Linux 6.7).
        if landlock::Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessNet::ConnectTcp)
            .is_ok()
        {
            assert!(connect, "TCP connect must be denied");
        }
    }

    #[test]
    fn mode_comes_from_the_profile() {
        let mut profile = Profile {
            dir: "/nonexistent".into(),
            values: Default::default(),
            mounts: vec![],
            host_environment: vec![],
            session_rules: vec![],
            system_rules: vec![],
            pasta: vec![],
        };
        assert_eq!(Mode::of(&profile), Mode::BestEffort);
        profile.values.insert(PROFILE_KEY.into(), "required".into());
        assert_eq!(Mode::of(&profile), Mode::Required);
        profile
            .values
            .insert(PROFILE_KEY.into(), "something else".into());
        assert_eq!(Mode::of(&profile), Mode::BestEffort);
    }
}
