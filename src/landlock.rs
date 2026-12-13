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
    ABI, Access, AccessFs, AccessNet, BitFlags, LandlockStatus, PathBeneath, RestrictSelfAttr,
    RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope,
};
use std::os::fd::OwnedFd;

/// The newest ABI whose access rights Nook has reviewed. Older kernels
/// enforce the subset they know.
const ABI_REVIEWED: ABI = ABI::V10;

/// Manifest key set by `programs.nook.landlock.minimumAbi`.
pub const PROFILE_KEY: &str = "landlockMinimumAbi";

/// The Landlock ABI a helper must have enforced before it handles guest
/// data, or `None` to run with whatever the kernel enforces.
///
/// `None` sorts below every minimum, so the strictest of several profiles
/// is their maximum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct MinimumAbi(pub Option<i32>);

impl MinimumAbi {
    /// The minimum the owner chose for this profile. Profiles without one
    /// require nothing. A value this build does not know is an error, never
    /// a weaker requirement.
    pub fn of(profile: &Profile) -> Result<Self> {
        let Some(value) = profile.values.get(PROFILE_KEY) else {
            return Ok(Self(None));
        };
        match value.parse::<i32>() {
            Ok(abi) if (1..=ABI_REVIEWED as i32).contains(&abi) => Ok(Self(Some(abi))),
            _ => Err(format!(
                "invalid {PROFILE_KEY} {value:?}: expected 1 to {}",
                ABI_REVIEWED as i32
            )
            .into()),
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
/// denied: files, TCP and UDP ports, pathname and abstract UNIX sockets.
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
/// With a minimum, fails when the kernel enforces an older ABI than that
/// (or nothing), or when a [`Target::Process`] restriction would leave other
/// threads unrestricted. Without one, says so on standard error and
/// continues; an older ABI is then enforced as far as it goes, silently.
pub fn restrict(
    rules: Rules,
    target: Target,
    minimum: MinimumAbi,
    what: &str,
) -> Result<Enforcement> {
    restrict_reporting(rules, target, minimum, what, true)
}

/// [`restrict`] without the message when there is no minimum, for callers
/// whose standard error is a full-screen terminal interface.
pub fn restrict_quietly(
    rules: Rules,
    target: Target,
    minimum: MinimumAbi,
    what: &str,
) -> Result<Enforcement> {
    restrict_reporting(rules, target, minimum, what, false)
}

fn restrict_reporting(
    rules: Rules,
    target: Target,
    minimum: MinimumAbi,
    what: &str,
    report: bool,
) -> Result<Enforcement> {
    let applied = apply(rules, target).map_err(|error| format!("Landlock for {what}: {error}"))?;
    match (problem(&applied, minimum), minimum.0) {
        (Some(problem), Some(minimum)) => Err(format!(
            "{}, and programs.nook.landlock.minimumAbi is {minimum}; refusing to run {what}",
            problem.what
        )
        .into()),
        (Some(problem), None) => {
            if report {
                eprintln!("nook: {}; {what} runs {}", problem.what, problem.how);
            }
            Ok(applied.enforcement)
        }
        (None, _) => Ok(applied.enforcement),
    }
}

/// What the kernel did with a restriction.
struct Applied {
    enforcement: Enforcement,
    /// The ABI the kernel enforced, `0` without Landlock.
    abi: i32,
    /// Whether every thread that needed the restriction got it.
    all_threads: bool,
}

struct Problem {
    what: String,
    how: &'static str,
}

/// Why `applied` falls short of `minimum`, or of a full restriction of the
/// target when there is no minimum. A lower ABI without a minimum is not a
/// problem: the helper is restricted as far as the kernel goes.
fn problem(applied: &Applied, minimum: MinimumAbi) -> Option<Problem> {
    if applied.enforcement == Enforcement::None {
        return Some(Problem {
            what: "Landlock is not available".into(),
            how: "without it",
        });
    }
    if let Some(minimum) = minimum.0
        && applied.abi < minimum
    {
        return Some(Problem {
            what: format!(
                "this kernel enforces Landlock ABI {}, older than {minimum}",
                applied.abi
            ),
            how: "restricted as far as this kernel goes",
        });
    }
    if !applied.all_threads {
        return Some(Problem {
            what: "Landlock cannot restrict this process's other threads before Linux 7.0".into(),
            how: "with only its current thread restricted",
        });
    }
    None
}

fn apply(rules: Rules, target: Target) -> Result<Applied> {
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
    let abi = match status.landlock {
        LandlockStatus::Available { effective_abi, .. } => effective_abi as i32,
        LandlockStatus::NotEnabled | LandlockStatus::NotImplemented => 0,
    };
    let all_threads = target == Target::Thread || status.all_threads || threads == 1;
    Ok(Applied {
        enforcement,
        abi,
        all_threads,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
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
            match restrict(rules, Target::Thread, MinimumAbi(None), "a test").unwrap() {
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
        // TCP needs ABI 4 (Linux 6.7).
        if landlock::Ruleset::default()
            .handle_access(AccessNet::BindTcp)
            .is_ok()
        {
            assert!(connect, "TCP connect must be denied");
        }
    }

    #[test]
    fn minimum_comes_from_the_profile() {
        let mut profile = Profile {
            dir: "/nonexistent".into(),
            values: Default::default(),
            mounts: vec![],
            host_environment: vec![],
            session_rules: vec![],
            system_rules: vec![],
            pasta: vec![],
        };
        assert_eq!(MinimumAbi::of(&profile).unwrap(), MinimumAbi(None));
        profile.values.insert(PROFILE_KEY.into(), "7".into());
        assert_eq!(MinimumAbi::of(&profile).unwrap(), MinimumAbi(Some(7)));
        // Unknown values never weaken the requirement.
        for invalid in ["0", "11", "-1", "required", ""] {
            profile.values.insert(PROFILE_KEY.into(), invalid.into());
            assert!(MinimumAbi::of(&profile).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn the_strictest_minimum_is_the_maximum() {
        assert!(MinimumAbi(None) < MinimumAbi(Some(1)));
        assert!(MinimumAbi(Some(6)) < MinimumAbi(Some(7)));
    }

    #[test]
    fn a_minimum_turns_shortfalls_into_problems() {
        let applied = |enforcement, abi, all_threads| Applied {
            enforcement,
            abi,
            all_threads,
        };
        let full = applied(Enforcement::Full, 10, true);
        let older = applied(Enforcement::Partial, 6, true);
        let unavailable = applied(Enforcement::None, 0, true);
        let one_thread = applied(Enforcement::Full, 7, false);
        // Without a minimum, an older ABI is enforced as far as it goes.
        assert!(problem(&full, MinimumAbi(None)).is_none());
        assert!(problem(&older, MinimumAbi(None)).is_none());
        assert!(problem(&unavailable, MinimumAbi(None)).is_some());
        assert!(problem(&one_thread, MinimumAbi(None)).is_some());
        // With one, the kernel must enforce at least that ABI.
        assert!(problem(&older, MinimumAbi(Some(6))).is_none());
        assert!(problem(&older, MinimumAbi(Some(7))).is_some());
        assert!(problem(&full, MinimumAbi(Some(10))).is_none());
        assert!(problem(&unavailable, MinimumAbi(Some(1))).is_some());
        assert!(problem(&one_thread, MinimumAbi(Some(1))).is_some());
    }
}
