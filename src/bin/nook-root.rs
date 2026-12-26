#![forbid(unsafe_code)]

use clap::{Args, Parser, Subcommand};
use nook::{
    config::{Profile, Result, owner_key, valid_environment_name, valid_name},
    entry_directory::{self, Start},
    supervise,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

#[derive(Parser)]
#[command(name = "nook-root", about = "Internal privileged Nook helper")]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Run the installed supervisor service.
    Serve(Target),
    /// Switch a compatible running guest to a new installed generation.
    Reload(Target),
    /// Enter a running guest after pkexec authentication.
    Enter(Enter),
    /// Delete a stopped named instance after pkexec authentication.
    Delete(Delete),
    /// Move a stopped profile's old main home into the instance layout.
    Migrate(Migrate),
}

#[derive(Args)]
struct Target {
    profile: PathBuf,
    instance: String,
}

#[derive(Args)]
struct Enter {
    #[arg(value_parser = parse_profile_name)]
    profile: String,
    instance: String,
    /// A host directory inside the backing home, as the guest path it maps to
    #[arg(long, value_parser = parse_guest_directory)]
    working_directory: Option<PathBuf>,
    /// A configured guest directory; the guest falls back to the home
    #[arg(long, value_parser = parse_guest_directory, conflicts_with = "working_directory")]
    entry_directory: Option<PathBuf>,
    #[arg(long, value_parser = parse_host_environment)]
    host_environment: Vec<String>,
    #[arg(long)]
    expected_machine: Option<String>,
    /// Open the shell for `nk --stay`: the terminal is on standard input and
    /// error, and what the shell asks for next goes to standard output
    #[arg(long, conflicts_with = "command")]
    stay: bool,
    #[arg(last = true)]
    command: Vec<String>,
}

#[derive(Args)]
struct Delete {
    #[arg(value_parser = parse_profile_name)]
    profile: String,
    instance: String,
    expected_profile: PathBuf,
}

#[derive(Args)]
struct Migrate {
    #[arg(value_parser = parse_profile_name)]
    profile: String,
    expected_profile: PathBuf,
}

fn parse_profile_name(value: &str) -> std::result::Result<String, String> {
    if valid_name(value) {
        Ok(value.to_owned())
    } else {
        Err("profile must be 1–24 lowercase letters, digits or hyphens".into())
    }
}

fn parse_guest_directory(value: &str) -> std::result::Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if entry_directory::valid_guest_path(&path).is_some() {
        Ok(path)
    } else {
        Err("directory must be absolute, printable and contain no parent traversal".into())
    }
}

fn parse_host_environment(value: &str) -> std::result::Result<String, String> {
    if value.split_once('=').is_some_and(|(name, value)| {
        valid_environment_name(name)
            && !value.is_empty()
            && value.len() <= 1024
            && !value.chars().any(char::is_control)
    }) {
        Ok(value.to_owned())
    } else {
        Err("host environment must have a valid name and a short, printable value".into())
    }
}

fn installed_user_profile(name: &str) -> Result<Profile> {
    let caller: u32 = env::var("PKEXEC_UID")?.parse()?;
    let account = nix::unistd::User::from_uid(nix::unistd::Uid::from_raw(caller))?
        .ok_or("authenticated caller has no host account")?;
    if account.uid.is_root() || account.gid.as_raw() == 0 {
        return Err("sandbox owner must have non-root UID and primary GID".into());
    }
    let registered = Path::new("/etc/sandbox/profiles")
        .join(owner_key(&account.name))
        .join(name);
    let declared = fs::canonicalize(&registered).map_err(|error| {
        format!(
            "cannot resolve installed profile {}: {error}",
            registered.display()
        )
    })?;
    if !declared.starts_with("/nix/store/") {
        return Err(
            "privileged user operations accept only profiles installed by the host module".into(),
        );
    }
    // Load only after the caller's UID and bounded profile name have selected
    // a root-managed registry entry. A pkexec client never supplies a path for
    // the privileged process to open.
    let profile = Profile::load(&declared)
        .map_err(|error| format!("cannot load installed profile {name}: {error}"))?;
    if profile.get("name")? != name
        || profile.get("username")? != account.name
        || profile.host_uid()? != caller
    {
        return Err("installed profile does not belong to the authenticated caller".into());
    }
    Ok(profile)
}

fn run() -> Result<i32> {
    // Refuse before parsing caller-controlled arguments. This binary has no
    // useful unprivileged mode and is installed only for systemd and pkexec.
    if !nix::unistd::geteuid().is_root() {
        return Err("the privileged Nook helper must run as root".into());
    }
    let cli = Cli::parse();
    match cli.command {
        Action::Enter(request) => {
            if env::var_os("PKEXEC_UID").is_none() {
                return Err("entry requires pkexec authentication".into());
            }
            let profile = installed_user_profile(&request.profile)?;
            let start = match (request.working_directory, request.entry_directory) {
                (Some(directory), _) => Start::Working(directory),
                (None, Some(directory)) => Start::Configured(directory),
                (None, None) => Start::Home,
            };
            supervise::enter(
                &profile,
                &request.instance,
                &request.command,
                &start,
                &request.host_environment,
                request.expected_machine.as_deref(),
                request.stay,
            )
        }
        Action::Delete(request) => {
            if env::var_os("PKEXEC_UID").is_none() {
                return Err("deletion requires pkexec authentication".into());
            }
            let profile = installed_user_profile(&request.profile)?;
            if profile.dir != request.expected_profile {
                return Err("installed profile changed; retry the deletion".into());
            }
            supervise::delete(&profile, &request.instance)
        }
        Action::Migrate(request) => {
            if env::var_os("PKEXEC_UID").is_none() {
                return Err("migration requires pkexec authentication".into());
            }
            let profile = installed_user_profile(&request.profile)?;
            if profile.dir != request.expected_profile {
                return Err("installed profile changed; retry the migration".into());
            }
            supervise::migrate_stopped_main_home(&profile)
        }
        Action::Serve(target) => {
            if env::var_os("PKEXEC_UID").is_some() {
                return Err(
                    "pkexec authorization is restricted to authenticated user operations".into(),
                );
            }
            supervise::serve(&Profile::load(&target.profile)?, &target.instance)
        }
        Action::Reload(target) => {
            if env::var_os("PKEXEC_UID").is_some() {
                return Err(
                    "pkexec authorization is restricted to authenticated user operations".into(),
                );
            }
            supervise::reload(&Profile::load(&target.profile)?, &target.instance)
        }
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("nook-root: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn entry_accepts_a_profile_name_not_a_path() {
        assert_eq!(parse_profile_name("dev-1").unwrap(), "dev-1");
        for rejected in ["", "../dev", "/nix/store/profile", "Dev", "dev_name"] {
            assert!(parse_profile_name(rejected).is_err());
        }
    }

    fn enter(arguments: &[&OsStr]) -> std::result::Result<Enter, clap::Error> {
        let mut command = vec![OsStr::new("nook-root"), OsStr::new("enter")];
        command.extend([OsStr::new("dev"), OsStr::new("main")]);
        command.extend_from_slice(arguments);
        match Cli::try_parse_from(command)?.command {
            Action::Enter(request) => Ok(request),
            _ => unreachable!(),
        }
    }

    #[test]
    fn entry_directories_are_absolute_printable_utf8_without_parent_traversal() {
        for flag in ["--working-directory", "--entry-directory"] {
            for directory in [
                "/home/test",
                "/home/test/Projects/project's %h",
                "/etc/café",
            ] {
                assert_eq!(
                    parse_guest_directory(directory).unwrap(),
                    Path::new(directory)
                );
                assert!(enter(&[OsStr::new(flag), OsStr::new(directory)]).is_ok());
            }
            for directory in ["Projects", "/home/test/../other", "", "/home/a\tb"] {
                assert!(parse_guest_directory(directory).is_err(), "{directory:?}");
                assert!(enter(&[OsStr::new(flag), OsStr::new(directory)]).is_err());
            }
            // A valid Linux name, but not UTF-8 (Latin-1 é).
            let latin1 = OsStr::from_bytes(b"/home/test/caf\xe9");
            assert!(enter(&[OsStr::new(flag), latin1]).is_err(), "{flag}");
        }
        let both = enter(&[
            OsStr::new("--working-directory"),
            OsStr::new("/home/test"),
            OsStr::new("--entry-directory"),
            OsStr::new("/etc"),
        ]);
        assert!(both.is_err());
    }

    #[test]
    fn only_the_shell_can_be_entered_for_stay() {
        let enter = |arguments: &[&str]| {
            enter(&arguments.iter().map(OsStr::new).collect::<Vec<_>>()).map(|enter| enter.stay)
        };
        assert!(enter(&["--stay", "--"]).unwrap());
        assert!(!enter(&["--", "--stay"]).unwrap());
        assert!(enter(&["--stay", "--", "true"]).is_err());
    }
}
