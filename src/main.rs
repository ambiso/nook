#![forbid(unsafe_code)]

mod completion;
mod completion_session;
mod portal;
mod program_status;
mod resume;
mod tui;
mod tui_colors;
mod usage;

use clap::{Args, Parser, Subcommand, ValueEnum};
use colored_json::{Color, ColorMode, Paint, Style};
use nook::{
    config::{
        self, Profile, Result, catalog, valid_forwarded_environment_assignment, valid_instance,
    },
    desktop, entry_directory, host_paths, storage,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, HashMap},
    env, fs,
    io::{self, IsTerminal, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
};

#[derive(Parser)]
#[command(name = "nk", about = "Nook: native systemd sandboxes", version)]
struct Cli {
    /// Profile catalog; defaults to the current owner's installed profiles
    #[arg(long, env = "NOOK_PROFILES", value_hint = clap::ValueHint::DirPath)]
    profiles: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Action>,
    #[arg(long, hide = true)]
    portal_bridge: Option<String>,
    #[arg(long, hide = true)]
    appearance_bridge: Option<String>,
    #[arg(long, hide = true)]
    document_mountpoint: bool,
    /// Inside a guest: answer entry-directory completion on stdin and stdout,
    /// a connection to the guest's completion socket, until it closes
    #[arg(long, hide = true)]
    directory_completion_bridge: bool,
    /// After leaving an instance entered from the selector, offer to return to it
    ///
    /// Without --stay or --no-stay, NOOK_STAY decides: unset, empty, 0, false,
    /// no or off mean no. Of the two flags, the last one given wins.
    #[arg(long, overrides_with = "no_stay")]
    stay: bool,
    /// Exit after leaving an instance entered from the selector, even with NOOK_STAY set
    #[arg(long, overrides_with = "stay")]
    no_stay: bool,
}

impl Cli {
    /// Whether bare `nk` offers the selector again after an entry ends. A flag
    /// wins over NOOK_STAY, which `programs.nook.stay` sets in the wrapper.
    /// clap's own `env` would count the variable as a given `--stay` and then
    /// refuse `--no-stay` as a conflict, so the variable is read here.
    fn stays(&self, environment: Option<&std::ffi::OsStr>) -> bool {
        if self.stay || self.no_stay {
            return self.stay;
        }
        environment.is_some_and(|value| {
            !matches!(
                value.to_str().map(str::to_ascii_lowercase).as_deref(),
                Some("" | "0" | "false" | "no" | "off")
            )
        })
    }
}

#[derive(Subcommand)]
enum Action {
    /// List configured profiles and running instances
    List(List),
    /// Print an instance's persistent host home directory
    Path(Instance),
    /// Show or set the directory an instance's shells and commands start in
    Cwd(Cwd),
    /// Launch an instance if necessary, then run a command or shell
    #[command(visible_aliases = ["l", "start", "s"])]
    Launch(Launch),
    /// Run the configured shell; used by nk-PROFILE wrappers
    Shell(Launch),
    /// Launch a desktop entry by ID inside the main instance; used by exported launchers
    LaunchDesktop(LaunchDesktop),
    /// Export desktop entries created inside sandboxes as host launchers
    SyncDesktopEntries(SyncDesktopEntries),
    /// Re-enter a session a terminal saved (program resume protocol)
    ///
    /// Terminals that implement the program resume protocol (OSC 7577) run
    /// this after they restart, as `nk` reported it. `-v1` names the version
    /// of the arguments after it; each version keeps its meaning for good:
    /// `nk resume -v1 PROFILE INSTANCE [--cwd DIR | --prefer-cwd DIR] [-- ARGV...]`.
    /// Only sandboxes with `resume` enabled accept it. `--prefer-cwd` is for
    /// shells only and preserves the original fallback to home.
    Resume(Resume),
    /// Stop an instance; ephemeral homes are deleted on shutdown
    Stop(Stop),
    /// Permanently delete a stopped, named instance and its saved home
    Delete(Delete),
}

#[derive(Args)]
struct List {
    /// Output representation
    #[arg(long, value_enum, default_value_t)]
    format: ListFormat,
}

#[derive(Clone, Copy, Default, ValueEnum)]
enum ListFormat {
    #[default]
    Text,
    Json,
}

#[derive(Args)]
struct Instance {
    profile: String,
    /// main, n-NAME for a persistent instance, or an existing e-ID
    #[arg(long, default_value = "main", value_parser = parse_instance)]
    instance: String,
    /// Name a persistent instance using this profile as its template
    #[arg(long, conflicts_with = "instance", value_parser = parse_name)]
    name: Option<String>,
}

impl Instance {
    fn id(&self) -> String {
        match &self.name {
            Some(name) => format!("n-{name}"),
            None => self.instance.clone(),
        }
    }
}

#[derive(Args)]
struct Stop {
    #[arg(required_unless_present_any = ["all"], value_name = "PROFILE")]
    profile: Option<String>,
    /// Stop every running instance of PROFILE, or every configured profile if omitted
    #[arg(long)]
    all: bool,
    #[arg(
        long,
        default_value = "main",
        value_parser = parse_instance,
        conflicts_with_all = ["all", "name"]
    )]
    instance: String,
    #[arg(long, conflicts_with_all = ["all", "instance"], value_parser = parse_name)]
    name: Option<String>,
}

impl Stop {
    fn id(&self) -> String {
        match &self.name {
            Some(name) => format!("n-{name}"),
            None => self.instance.clone(),
        }
    }
}

#[derive(Args)]
struct Launch {
    #[command(flatten)]
    selection: Instance,
    /// Create an independent instance with a clean, temporary home
    #[arg(long, conflicts_with_all = ["instance", "name"])]
    ephemeral: bool,
    /// Require an already running instance instead of starting it
    #[arg(long, conflicts_with = "ephemeral")]
    join: bool,
    /// Start in this guest directory, whatever the saved one or the host directory
    ///
    /// DIR is ~/DIR, DIR or ./DIR relative to the guest home, or any absolute
    /// guest path; quote '~/DIR' so the host shell does not expand it. It wins
    /// over the saved entry directory (see `nk cwd`) and over the host
    /// directory, even when `nk` runs inside the instance's backing home.
    /// `--cwd '~'` always starts in the guest home. A missing directory starts
    /// in the home with a warning from the guest. Applies to this entry only.
    #[arg(long, value_name = "DIR", value_hint = clap::ValueHint::Other)]
    cwd: Option<String>,
    // The help's last sentence is for users who expect `--no-cwd` to mean
    // "start in the home": from inside the backing home it does not, and
    // `--cwd '~'` is what they want.
    /// Ignore the saved entry directory for this entry
    ///
    /// Starts as if no entry directory were saved: a host directory inside the
    /// instance's backing home still opens the matching guest directory, and
    /// anywhere else starts in the guest home. Use `--cwd '~'` to start in the
    /// guest home regardless of the host directory.
    #[arg(long, conflicts_with = "cwd")]
    no_cwd: bool,
    /// Command after --; GUI and shell wrappers accept application arguments
    #[arg(last = true)]
    command: Vec<String>,
}

#[derive(Args)]
struct LaunchDesktop {
    profile: String,
    /// Desktop entry ID, resolved by the guest's XDG data directories
    #[arg(
        value_parser = parse_desktop_id,
        required_unless_present = "encoded_id",
        conflicts_with = "encoded_id"
    )]
    id: Option<String>,
    /// The ID as hexadecimal UTF-8; used by exported launchers
    #[arg(long, value_parser = parse_encoded_desktop_id)]
    encoded_id: Option<String>,
    /// Files or URLs for the application
    #[arg(last = true)]
    arguments: Vec<String>,
}

#[derive(Args)]
struct Resume {
    /// Version of the arguments that follow, as in -v1
    #[arg(short = 'v', value_name = "VERSION", required = true)]
    version: u32,
    /// The arguments of that version
    #[arg(trailing_var_arg = true, value_name = "ARGUMENTS")]
    arguments: Vec<String>,
}

#[derive(Args)]
struct SyncDesktopEntries {
    /// Only this profile; otherwise every profile, removing stale launchers
    profile: Option<String>,
}

#[derive(Args)]
struct Cwd {
    #[command(flatten)]
    selection: Instance,
    /// ~/DIR, DIR or ./DIR relative to the guest home, or any absolute guest path
    #[arg(conflicts_with = "unset", value_hint = clap::ValueHint::Other)]
    directory: Option<String>,
    /// Remove the setting; entries start in the sandbox home again
    #[arg(long)]
    unset: bool,
}

#[derive(Args)]
struct Delete {
    #[command(flatten)]
    selection: Instance,
    /// Skip the interactive confirmation
    #[arg(long, short = 'y')]
    yes: bool,
}

fn require_stopped(profile: &Profile, instance: &str) -> Result<()> {
    // A failed is-active call can mean a missing bus, not a stopped service.
    // Destructive operations require a successful, explicit state query.
    let output = Command::new("systemctl")
        .args([
            "show",
            "--property=ActiveState",
            "--value",
            &profile.unit(instance)?,
        ])
        .output()?;
    if !output.status.success() {
        return Err("cannot verify instance state; refusing deletion".into());
    }
    if String::from_utf8_lossy(&output.stdout).trim() != "inactive" {
        return Err("stop the instance with nk stop before deleting it".into());
    }
    Ok(())
}

fn prepare_deletion(profile: &Profile, instance: &str) -> Result<storage::SavedInstance> {
    let saved = storage::SavedInstance::open(profile, instance)?;
    require_stopped(profile, instance)?;
    Ok(saved)
}

fn delete_instance(profile: &Profile, instance: &str) -> Result<()> {
    require_stopped(profile, instance)?;
    let expected_profile = fs::canonicalize(&profile.dir)?;
    let status = Command::new(host_paths::pkexec())
        .arg(privileged_helper(profile)?)
        .arg("delete")
        .arg(profile.get("name")?)
        .arg(instance)
        .arg(expected_profile)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err("privileged instance deletion failed".into())
    }
}

fn confirm_deletion(
    profile: &Profile,
    instance: &str,
    saved: &storage::SavedInstance,
) -> Result<bool> {
    if !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return Err("deletion requires confirmation in a terminal; use --yes for scripts".into());
    }
    eprint!(
        "Permanently delete {}/{instance} and all data in {:?}? [y/N] ",
        profile.get("name")?,
        saved.path,
    );
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn default_profiles() -> PathBuf {
    // Module-generated wrappers select their own catalog. A bare packaged nk
    // instead discovers this owner's profiles in the installed host registry.
    match nix::unistd::User::from_uid(nix::unistd::getuid()) {
        Ok(Some(user)) => {
            PathBuf::from("/etc/sandbox/profiles").join(config::owner_key(&user.name))
        }
        // Return an absent path so catalog loading reports failure, never a
        // different user's profiles or a caller-controlled environment name.
        _ => PathBuf::from("/etc/sandbox/profiles/.unknown-account"),
    }
}

fn parse_instance(value: &str) -> std::result::Result<String, String> {
    if valid_instance(value) {
        Ok(value.to_owned())
    } else {
        Err("use main, n-NAME, or e- followed by 16 lowercase hex digits".into())
    }
}

fn parse_name(value: &str) -> std::result::Result<String, String> {
    if config::valid_name(value) {
        Ok(value.to_owned())
    } else {
        Err("use 1–24 lowercase letters, digits or hyphens".into())
    }
}

fn parse_desktop_id(value: &str) -> std::result::Result<String, String> {
    if desktop::valid_desktop_id(value) {
        Ok(value.to_owned())
    } else {
        Err("use a desktop entry file name such as \"Portal 2.desktop\"".into())
    }
}

fn parse_encoded_desktop_id(value: &str) -> std::result::Result<String, String> {
    desktop::decode_desktop_id(value)
        .ok_or_else(|| "not a hex-encoded desktop entry file name".into())
}

fn find_profile<'a>(profiles: &'a [Profile], name: &str) -> Result<&'a Profile> {
    profiles
        .iter()
        .find(|profile| profile.values["name"] == name)
        .ok_or_else(|| format!("unknown sandbox profile: {name}").into())
}

fn control_instance(profile: &Profile, instance: &str, verb: &str) -> Result<ExitStatus> {
    Ok(Command::new("systemctl")
        .args([verb, &profile.unit(instance)?])
        .status()?)
}

fn request_stop(profile: &Profile, instance: &str) -> Result<ExitStatus> {
    Ok(Command::new("systemctl")
        .args(["stop", "--no-block", &profile.unit(instance)?])
        .status()?)
}

fn is_running(profile: &Profile, instance: &str) -> bool {
    profile.unit(instance).is_ok_and(|unit| {
        Command::new("systemctl")
            .args(["is-active", "--quiet", &unit])
            .status()
            .is_ok_and(|status| status.success())
    })
}

fn migrate_stopped_profile(profile: &Profile) -> Result<()> {
    if !profile.flag("persistent") {
        return Ok(());
    }
    let old_home = PathBuf::from(profile.get("state")?).join("home");
    match fs::symlink_metadata(&old_home) {
        Ok(_) => (),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    if is_running(profile, "main") {
        return Ok(());
    }

    // Only the authenticated helper may take the supervisor's root-managed
    // lifecycle lock. An old Home Manager wrapper must not migrate a different
    // generation's state, so the helper verifies this exact installed profile.
    let expected_profile = fs::canonicalize(&profile.dir)?;
    let status = Command::new(host_paths::pkexec())
        .arg(privileged_helper(profile)?)
        .arg("migrate")
        .arg(profile.get("name")?)
        .arg(expected_profile)
        .status()?;
    if !status.success() {
        return Err("privileged instance migration failed".into());
    }
    Ok(())
}

fn migrate_stopped_profiles(profiles: &[Profile]) {
    for profile in profiles {
        if let Err(error) = migrate_stopped_profile(profile) {
            eprintln!(
                "nk: could not migrate {}/main: {error}",
                profile.values["name"]
            );
        }
    }
}

fn new_ephemeral_id() -> Result<String> {
    let mut random = [0; 8];
    fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
    let suffix = random
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(format!("e-{suffix}"))
}

fn start_instance(profile: &Profile, instance: &str) -> Result<()> {
    if let Some(warning) = bring_up(profile, instance, Lifecycle::Start, Output::Terminal)? {
        eprintln!("nk: {warning}");
    }
    Ok(())
}

/// What `bring_up` asks systemd to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    Start,
    /// Stops every session inside the instance first.
    Restart,
}

/// Where systemctl may write: the selector's screen must stay untouched.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Output {
    Terminal,
    Silent,
}

/// Start or restart an instance from the selector, where nothing may write to
/// the terminal. Returns a warning to show, such as recovery mode.
pub(crate) fn bring_up_quietly(
    profile: &Profile,
    instance: &str,
    lifecycle: Lifecycle,
) -> std::result::Result<Option<String>, String> {
    bring_up(profile, instance, lifecycle, Output::Silent).map_err(|error| error.to_string())
}

/// Start or restart an instance and wait until it runs. Returns a warning for
/// the user instead of printing it.
fn bring_up(
    profile: &Profile,
    instance: &str,
    lifecycle: Lifecycle,
    output: Output,
) -> Result<Option<String>> {
    let runtime = profile.runtime(instance)?;
    fs::create_dir_all(&runtime)?;
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700))?;

    // The root supervisor accepts only a socket basename under this owner's
    // runtime directory. Never import DISPLAY, XAUTHORITY or a host socket path.
    let wayland = env::var("WAYLAND_DISPLAY").unwrap_or_default();
    if !wayland
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err("WAYLAND_DISPLAY must name a socket within XDG_RUNTIME_DIR".into());
    }
    // Concurrent cold starts must never let the supervisor read a truncated
    // socket name. Publish each complete selection with an atomic rename.
    let mut selection = tempfile::NamedTempFile::new_in(&runtime)?;
    selection.write_all(wayland.as_bytes())?;
    selection.persist(runtime.join("wayland"))?;
    let verb = match lifecycle {
        Lifecycle::Start => "start",
        Lifecycle::Restart => "restart",
    };
    let started = if output == Output::Terminal {
        control_instance(profile, instance, verb)?
    } else {
        // The owner may control these units without authentication; never
        // let a password agent take over the selector's terminal.
        Command::new("systemctl")
            .args(["--no-ask-password", verb, &profile.unit(instance)?])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
    };
    if !started.success() {
        let unit = profile.unit(instance)?;
        // Query only on failure: ordinary starts need no extra bus round trip.
        // Home Manager can install nk without installing its host services.
        let state = Command::new("systemctl")
            .args(["show", "--property=LoadState", "--value", &unit])
            .output()?;
        if state.status.success() && String::from_utf8_lossy(&state.stdout).trim() == "not-found" {
            return Err(format!(
                concat!(
                    "no matching host service: {}\n\n",
                    "Install this user's Nook host profiles, then retry.\n",
                    "On NixOS, import nook.nixosModules.default. On other systemd hosts, ",
                    "enable programs.nook.hostIntegration in standalone Home Manager."
                ),
                unit
            )
            .into());
        }
        return Err(format!("sandbox startup failed; inspect journalctl -u {unit}").into());
    }
    if profile
        .supervisor_runtime(instance)?
        .join("activation-failed")
        .exists()
    {
        return Ok(Some(format!(
            concat!(
                "Home Manager activation failed; continuing in recovery mode.\n",
                "Resolve the conflicting files (or set home-manager.backupFileExtension), ",
                "then stop and relaunch {}/{}."
            ),
            profile.get("name")?,
            instance
        )));
    }
    Ok(None)
}

#[derive(Clone, Copy)]
enum EntryPoint<'a> {
    Command,
    Shell,
    Desktop,
    /// Keep the original directory policy when reporting a resumed shell.
    Resume(&'a resume::V1),
}

fn privileged_helper(profile: &Profile) -> Result<PathBuf> {
    // Always enter through the root-managed host registry. A launcher from the
    // previous Home Manager generation may remain visible briefly during a
    // host switch; tying pkexec authorization to its sibling store path would
    // make that harmless skew produce an authentication prompt.
    Ok(PathBuf::from("/etc/sandbox/helpers").join(profile.owner_key()?))
}

fn forwarded_environment(profile: &Profile) -> Vec<String> {
    profile
        .host_environment
        .iter()
        .filter_map(|name| env::var(name).ok().map(|value| format!("{name}={value}")))
        .filter(|assignment| {
            valid_forwarded_environment_assignment(assignment, &profile.host_environment)
        })
        .collect()
}

fn launch(
    profile: &Profile,
    instance: &str,
    command: &[String],
    start_if_stopped: bool,
    entry_point: EntryPoint<'_>,
    choice: entry_directory::Choice<'_>,
) -> Result<i32> {
    // Tell a terminal that tracks programs (OSC 7501) while the instance
    // starts, and keep an error of `nk`'s own visible there after `nk` has
    // exited. What fails after the hand-over to the privileged helper only
    // returns an exit status, the same as the guest command's own, so it
    // leaves no error.
    let status = program_status::Record::new(profile.get("name")?, instance);
    let result = enter_instance(
        profile,
        instance,
        command,
        start_if_stopped,
        entry_point,
        choice,
        &status,
    );
    if let Err(error) = &result {
        status.error(&error.to_string());
    }
    result
}

fn enter_instance(
    profile: &Profile,
    instance: &str,
    command: &[String],
    start_if_stopped: bool,
    entry_point: EntryPoint<'_>,
    choice: entry_directory::Choice<'_>,
    status: &program_status::Record,
) -> Result<i32> {
    // Refuse an unusable --cwd before starting anything, such as a new
    // ephemeral instance; entry checks it again against the running home.
    if let entry_directory::Choice::Override(value) = choice {
        entry_directory::resolve(Path::new(profile.get("home")?), value)
            .map_err(|reason| format!("--cwd {value}: {reason}"))?;
    }
    if !is_running(profile, instance) {
        if !start_if_stopped {
            return Err("instance is not running; omit --join to start it".into());
        }
        status.working(&format!("Starting {} {instance}", profile.get("name")?));
        start_instance(profile, instance)?;
    }
    let boot = profile.running_instance(instance)?;
    let running = boot.entry_profile(profile)?;
    let mut arguments = Vec::new();
    let executable =
        match entry_point {
            EntryPoint::Command => None,
            EntryPoint::Shell => Some(running.get("shell")?),
            EntryPoint::Desktop => Some(running.get("desktopLauncher").map_err(
                |_| "the running instance predates desktop entry launching; restart it",
            )?),
            EntryPoint::Resume(_) => Some(
                running
                    .get("resumeLauncher")
                    .map_err(|_| "the running instance predates resume; restart it")?,
            ),
        };
    if let Some(executable) = executable {
        arguments.push(executable.to_owned());
    }
    if let EntryPoint::Resume(session) = entry_point {
        // Only strict directories go to the launcher. The normal entry script
        // handles --prefer-cwd before the launcher runs.
        arguments.push(session.cwd.clone().unwrap_or_default());
    }
    arguments.extend_from_slice(command);
    // pkexec replaces the host working directory. Translate it while still
    // unprivileged, then carry it as data to the guest user service. Only a
    // host directory inside the instance's backing home is translated; from
    // anywhere else, the instance's own entry directory applies.
    let entry =
        running.entry_working_directory(instance, env::current_dir().ok().as_deref(), choice)?;
    if let Some(warning) = entry.warning {
        eprintln!("nk: {warning}");
    }
    let mut enter = entry_command(profile, instance, &boot, &entry.start)?;
    // pkexec deliberately sanitizes its environment. Carry only variables
    // selected by the root-installed profile; the privileged helper validates
    // the same allow-list against the pinned running generation.
    for assignment in forwarded_environment(&running) {
        enter.arg("--host-environment").arg(assignment);
    }
    enter.arg("--").args(arguments);
    // The instance runs: drop the starting record, and an error left by an
    // earlier failed entry. What runs inside reports for itself.
    status.clear();
    // Program resume (OSC 7577): tell the terminal how to bring this session
    // back, and forget it again once the user has ended it. Closing the
    // terminal kills `nk` first, so the report outlives it, as it should. A
    // session killed by SIGHUP, SIGTERM or SIGKILL keeps it too, and so does
    // one whose main or named instance stopped: the entry helper then returns
    // 0. A stopped ephemeral instance is gone, so its session is forgotten.
    let reporter = resumable_session(
        profile,
        &running,
        instance,
        command,
        entry_point,
        &entry.start,
    )
    .and_then(|session| {
        let reporter = resume::Reporter::new(env::var("OSC7577_TOKEN").ok())?;
        reporter.report(&session);
        Some(reporter)
    });
    let exit = enter.status();
    if let Some(reporter) = &reporter
        && resume::forget(
            instance,
            exit.as_ref().map_or(true, resume::ended_by_user),
            || is_running(profile, instance),
        )
    {
        reporter.clear();
    }
    Ok(exit?.code().unwrap_or(1))
}

/// The `nk resume -v1` arguments that bring an entry back, if it can come
/// back: an interactive shell, entered directly or resumed. A command is
/// never reported: a terminal reruns a resumed command after a restart, and
/// one interrupted by closing the terminal (a push, a migration) may not be
/// safe to run twice. Desktop entries and shells given arguments are not
/// reported either.
fn resumable_session(
    profile: &Profile,
    running: &Profile,
    instance: &str,
    command: &[String],
    entry_point: EntryPoint<'_>,
    start: &entry_directory::Start,
) -> Option<resume::V1> {
    use entry_directory::Start;
    // Current policy must allow resume and the pinned generation must support it.
    if !profile.flag("resume") || !running.flag("resume") || !command.is_empty() {
        return None;
    }
    match entry_point {
        EntryPoint::Desktop => return None,
        EntryPoint::Resume(session) => return Some(session.clone()),
        EntryPoint::Command | EntryPoint::Shell => {}
    }
    let directory = |path: &Path| entry_directory::valid_guest_path(path).map(str::to_owned);
    let (cwd, prefer_cwd) = match start {
        Start::Home => (None, None),
        Start::Working(path) => (Some(directory(path)?), None),
        // Only the guest knows whether this directory could be entered.
        Start::Configured(path) => (None, Some(directory(path)?)),
    };
    Some(resume::V1 {
        profile: profile.get("name").ok()?.to_owned(),
        instance: instance.to_owned(),
        cwd,
        prefer_cwd,
        command: Vec::new(),
    })
}

/// Why `nk resume` cannot bring an instance back, if it cannot: starting it
/// would be another session, with a clean home. An ephemeral instance comes
/// back only while it still runs; a named one while its saved home exists.
/// The main instance always can.
fn gone_instance(
    profile: &Profile,
    instance: &str,
    running: impl FnOnce() -> bool,
) -> Result<Option<String>> {
    let kind = if instance.starts_with("e-") {
        "ephemeral"
    } else if instance.starts_with("n-") {
        "named"
    } else {
        return Ok(None);
    };
    if running() {
        return Ok(None);
    }
    if kind == "named"
        && profile
            .saved_instances()?
            .iter()
            .any(|saved| saved == instance)
    {
        return Ok(None);
    }
    Ok(Some(format!("{kind} instance {instance} no longer exists")))
}

/// `nk resume -v<N>`: every released version stays readable; a newer one
/// than this `nk` knows is refused rather than guessed at.
fn resume_session(profiles: &[Profile], request: Resume) -> Result<i32> {
    if !resume::VERSIONS.contains(&request.version) {
        return Err(format!(
            "nk resume: -v{} is not supported by this nk (supported: {})",
            request.version,
            resume::VERSIONS
                .iter()
                .map(|version| format!("-v{version}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
        .into());
    }
    let session = resume::V1::parse(&request.arguments).map_err(|error| {
        format!(
            "nk resume -v1: {}",
            error
                .render()
                .to_string()
                .trim_start_matches("error: ")
                .trim_end()
        )
    })?;
    let profile = find_profile(profiles, &session.profile)?;
    if !profile.flag("resume") {
        return Err(format!(
            "resume is turned off for {0} (programs.nook.sandboxes.{0}.resume)",
            session.profile
        )
        .into());
    }
    if !resume::interactive() {
        return Err("nk resume needs a terminal".into());
    }
    if let Some(gone) = gone_instance(profile, &session.instance, || {
        is_running(profile, &session.instance)
    })? {
        return Err(gone.into());
    }
    let ephemeral = session.instance.starts_with("e-");
    launch(
        profile,
        &session.instance,
        &session.command,
        !ephemeral,
        EntryPoint::Resume(&session),
        entry_directory::Choice::Override(session.prefer_cwd.as_deref().unwrap_or("~")),
    )
}

/// The privileged entry into a running instance, up to the `--` before the
/// guest command, which the caller appends with any forwarded environment.
fn entry_command(
    profile: &Profile,
    instance: &str,
    boot: &config::RunningInstance,
    start: &entry_directory::Start,
) -> Result<Command> {
    // systemd's machine bus transport needs host privileges to enter the
    // machine namespaces. Polkit authorizes the separate, narrow privileged
    // helper, which validates the installed profile and enters as its owner.
    let mut enter = Command::new(host_paths::pkexec());
    // pkexec clears its environment anyway; the terminal's resume token must
    // never reach the guest, so do not rely on that alone.
    enter.env_remove("OSC7577_TOKEN");
    enter
        .arg(privileged_helper(profile)?)
        .arg("enter")
        .arg(profile.get("name")?)
        .arg(instance);
    if let Some(machine) = boot.boot_machine() {
        enter.arg("--expected-machine").arg(machine);
    }
    enter.args(directory_arguments(start));
    Ok(enter)
}

/// The helper flag for where an entry starts: a working directory is a
/// translated host directory, used as is; an entry directory is configured and
/// may be missing, so the guest falls back to the home.
fn directory_arguments(start: &entry_directory::Start) -> Vec<&std::ffi::OsStr> {
    use entry_directory::Start;
    match start {
        Start::Home => Vec::new(),
        Start::Working(directory) => vec!["--working-directory".as_ref(), directory.as_os_str()],
        Start::Configured(directory) => vec!["--entry-directory".as_ref(), directory.as_os_str()],
    }
}

/// Whether sandbox `name`'s instance can be asked. `configured` is the option
/// in the sandbox's current profile; `running` says whether the instance's
/// running generation has it, or `None` when the instance is stopped.
fn completion_available(
    name: &str,
    configured: bool,
    running: impl FnOnce() -> std::result::Result<Option<bool>, tui::completion::Unavailable>,
) -> std::result::Result<(), tui::completion::Unavailable> {
    use tui::completion::Unavailable;
    let turned_off = || {
        Unavailable::Failed(format!(
            "Directory completion is turned off for {name} \
             (programs.nook.sandboxes.{name}.directoryCompletion)."
        ))
    };
    // The current profile decides first: turned off, the selector stops
    // reading the guest at once, even from an instance that still listens,
    // and starting or restarting it would not help.
    if !configured {
        return Err(turned_off());
    }
    match running()? {
        None => Err(Unavailable::Stopped),
        Some(true) => Ok(()),
        // It runs: say why it cannot answer rather than offering to start it.
        Some(false) => Err(Unavailable::NeedsRestart(
            "The instance started before directory completion was turned on.".into(),
        )),
    }
}

/// Connect to the completion bridge in `instance`'s guest. The error says why
/// the guest cannot be asked and, for the first two kinds, what would fix it.
/// It stops trying once nobody holds `wanted`'s `Arc`.
pub(crate) fn connect_completion(
    profile: &Profile,
    instance: &str,
    wanted: &std::sync::Weak<()>,
) -> std::result::Result<completion_session::SocketSession, tui::completion::Unavailable> {
    use tui::completion::Unavailable;
    let flag = nook::directory_completion::PROFILE_FLAG;
    completion_available(
        profile.get("name").unwrap_or("?"),
        profile.flag(flag),
        || {
            if !is_running(profile, instance) {
                return Ok(None);
            }
            let boot = profile.running_instance(instance).map_err(|error| {
                Unavailable::Failed(format!(
                    "Completion failed: cannot read the running instance: {error}"
                ))
            })?;
            let running = boot.entry_profile(profile).map_err(|error| {
                Unavailable::NeedsRestart(format!("The instance cannot be entered: {error}."))
            })?;
            Ok(Some(running.flag(flag)))
        },
    )?;
    let failed = |error: io::Error| Unavailable::Failed(format!("Completion failed: {error}"));
    let runtime = profile
        .runtime(instance)
        .map_err(|error| Unavailable::Failed(format!("Completion failed: {error}")))?;
    let stream = nook::directory_completion::connect(
        &runtime,
        nook::directory_completion::CONNECT_TIMEOUT,
        wanted,
    )
    .map_err(failed)?;
    completion_session::SocketSession::start(stream, nook::landlock::Mode::of(profile))
        .map_err(failed)
}

#[derive(Clone)]
struct Choice {
    profile: usize,
    instance: String,
    state: InstanceState,
}

#[derive(Clone, Copy, Default)]
struct InstanceState {
    running: bool,
    stopping: bool,
}

#[derive(Deserialize)]
struct LoadedUnit {
    unit: String,
    active: String,
    job: Option<String>,
}

impl LoadedUnit {
    fn state(&self) -> InstanceState {
        InstanceState {
            running: matches!(self.active.as_str(), "active" | "reloading" | "refreshing"),
            // A queued stop may still have ActiveState=active.
            stopping: self.active == "deactivating" || self.job.as_deref() == Some("stop"),
        }
    }
}

#[derive(Serialize)]
struct ListedInstance<'a> {
    profile: &'a str,
    instance: &'a str,
    running: bool,
    entry_directory: Option<String>,
    #[serde(flatten)]
    usage: usage::Usage,
}

fn write_choices(
    entries: &[ListedInstance<'_>],
    format: ListFormat,
    terminal: bool,
    color: bool,
    output: &mut impl Write,
) -> Result<()> {
    let paint = |text: String, style: Style| {
        if color {
            text.paint(style).to_string()
        } else {
            text
        }
    };
    match format {
        ListFormat::Text if terminal => {
            let profile_width = entries
                .iter()
                .map(|entry| entry.profile.len())
                .max()
                .unwrap_or(0)
                .max("PROFILE".len());
            let instance_width = entries
                .iter()
                .map(|entry| entry.instance.len())
                .max()
                .unwrap_or(0)
                .max("INSTANCE".len());
            writeln!(
                output,
                "{}  {}  {}",
                paint(
                    format!("{:<profile_width$}", "PROFILE"),
                    Style::new().bold()
                ),
                paint(
                    format!("{:<instance_width$}", "INSTANCE"),
                    Style::new().bold()
                ),
                paint("STATE".into(), Style::new().bold()),
            )?;
            for entry in entries {
                let (state, state_style) = if entry.running {
                    ("● running", Color::Green.foreground())
                } else {
                    ("○ stopped", Style::new().dim())
                };
                writeln!(
                    output,
                    "{}  {:<instance_width$}  {}",
                    paint(
                        format!("{:<profile_width$}", entry.profile),
                        Color::Cyan.foreground()
                    ),
                    entry.instance,
                    paint(state.into(), state_style),
                )?;
            }
        }
        ListFormat::Text => {
            for entry in entries {
                writeln!(
                    output,
                    "{}\t{}\t{}",
                    entry.profile,
                    entry.instance,
                    if entry.running { "running" } else { "stopped" }
                )?;
            }
        }
        ListFormat::Json => {
            if terminal {
                colored_json::write_colored_json_with_mode(
                    &entries,
                    &mut *output,
                    if color { ColorMode::On } else { ColorMode::Off },
                )?;
            } else {
                serde_json::to_writer(&mut *output, entries)?;
            }
            writeln!(output)?;
        }
    }
    Ok(())
}

fn print_choices(profiles: &[Profile], choices: &[Choice], format: ListFormat) -> Result<()> {
    let mut usage = match format {
        ListFormat::Json => usage::UsageMonitor::snapshot(profiles, choices),
        ListFormat::Text => Vec::new(),
    }
    .into_iter();
    let entries = choices
        .iter()
        .map(|choice| {
            Ok(ListedInstance {
                profile: profiles[choice.profile].get("name")?,
                instance: &choice.instance,
                running: choice.state.running,
                entry_directory: profiles[choice.profile]
                    .entry_directory(&choice.instance)
                    .unwrap_or(None),
                usage: usage.next().unwrap_or_default(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let terminal = io::stdout().is_terminal();
    let color = terminal && ColorMode::default().use_color();
    write_choices(&entries, format, terminal, color, &mut io::stdout().lock())
}

fn print_instance_path(profile: &Profile, instance: &str) -> Result<()> {
    let path = profile.persistent_home(instance)?.ok_or_else(|| {
        format!(
            "{}/{} has no persistent host path; ephemeral homes exist only while running",
            profile.values["name"], instance
        )
    })?;
    println!("{}", path.display());
    Ok(())
}

/// Quote one word for a POSIX shell like Nix's `lib.escapeShellArg`: words of
/// ASCII letters, digits and `,._+:@%/-` stay as they are; anything else,
/// including `~` and the empty word, is single-quoted.
fn escape_shell_arg(word: &str) -> String {
    if !word.is_empty()
        && word
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b",._+:@%/-".contains(&byte))
    {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Like Nix's `lib.escapeShellArgs`: quote each word and join with spaces.
fn escape_shell_args<S: AsRef<str>>(words: &[S]) -> String {
    words
        .iter()
        .map(|word| escape_shell_arg(word.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The `nk cwd` command that sets `value` again, or removes the setting.
fn entry_directory_command(profile: &str, instance: &str, value: Option<&str>) -> String {
    let mut words = vec!["nk", "cwd", profile];
    if let Some(name) = instance.strip_prefix("n-") {
        words.extend(["--name", name]);
    }
    match value {
        // `--` keeps a value that starts with `-` from reading as an option.
        Some(value) => words.extend(["--", value]),
        None => words.push("--unset"),
    }
    escape_shell_args(&words)
}

/// What `nk cwd` prints after a change: where entries start now, and how to
/// restore the previous value.
fn entry_directory_changed(
    profile: &str,
    instance: &str,
    value: Option<&str>,
    previous: Option<&str>,
) -> String {
    let now = match value {
        Some(value) => format!("{profile}/{instance} starts in {value}"),
        None => format!("{profile}/{instance} starts in its home again"),
    };
    format!(
        "{now}\nTo restore the previous entry directory, run:\n  {}\n",
        entry_directory_command(profile, instance, previous)
    )
}

fn configure_entry_directory(profile: &Profile, instance: &str, request: &Cwd) -> Result<()> {
    if instance.starts_with("e-") {
        return Err(
            "ephemeral instances have no saved entry directory; use `nk launch --cwd DIR`".into(),
        );
    }
    if instance != "main"
        && !profile
            .saved_instances()?
            .iter()
            .any(|saved| saved == instance)
    {
        return Err(format!(
            "{}/{instance} does not exist; launch it once to create it",
            profile.get("name")?
        )
        .into());
    }
    if request.directory.is_none() && !request.unset {
        let saved = profile.entry_directory(instance).map_err(|error| {
            format!(
                "cannot read the entry directory: {error}; `{}` removes it",
                entry_directory_command(profile.get("name").unwrap_or("?"), instance, None)
            )
        })?;
        if let Some(value) = saved {
            println!("{value}");
        }
        return Ok(());
    }
    let value = request
        .directory
        .as_deref()
        .filter(|value| !value.is_empty());
    if let Some(value) = value
        && let Err(reason) = entry_directory::resolve(Path::new(profile.get("home")?), value)
    {
        eprintln!("nk: warning: {reason}; saved anyway, but entries will start in the home");
    }
    let previous = profile.set_entry_directory(instance, value)?;
    print!(
        "{}",
        entry_directory_changed(profile.get("name")?, instance, value, previous.as_deref())
    );
    Ok(())
}

fn choices(profiles: &[Profile]) -> Result<Vec<Choice>> {
    let output = Command::new("systemctl")
        .args([
            "list-units",
            "--all",
            "--no-legend",
            "--plain",
            "--output=json",
            "sandbox-*@*.service",
        ])
        .output()?;
    if !output.status.success() {
        return Err("cannot list sandbox services".into());
    }
    let units: HashMap<_, _> = serde_json::from_slice::<Vec<LoadedUnit>>(&output.stdout)?
        .into_iter()
        .map(|unit| {
            let state = unit.state();
            (unit.unit, state)
        })
        .collect();
    let mut choices = Vec::new();
    for (index, profile) in profiles.iter().enumerate() {
        let state = |instance: &str| -> Result<InstanceState> {
            Ok(units
                .get(&profile.unit(instance)?)
                .copied()
                .unwrap_or_default())
        };
        choices.push(Choice {
            profile: index,
            instance: "main".into(),
            state: state("main")?,
        });
        // Loaded units disappear after shutdown or a host reboot. The saved
        // homes are the durable catalog for named instances.
        let mut instances: BTreeSet<String> = profile.saved_instances()?.into_iter().collect();
        let prefixes = [
            format!("sandbox-{}-{}@", profile.owner_key()?, profile.get("name")?),
            format!("sandbox-{}-{}@", profile.host_uid()?, profile.get("name")?),
        ];
        for (unit, unit_state) in &units {
            let instance = prefixes
                .iter()
                .find_map(|prefix| unit.strip_prefix(prefix))
                .and_then(|unit| unit.strip_suffix(".service"));
            if let Some(instance) = instance
                && instance != "main"
                && valid_instance(instance)
                && (unit_state.running || unit_state.stopping)
                && *unit == profile.unit(instance)?
            {
                instances.insert(instance.into());
            }
        }
        for instance in instances {
            choices.push(Choice {
                profile: index,
                state: state(&instance)?,
                instance,
            });
        }
    }
    Ok(choices)
}

fn stop_all(profiles: &[Profile], profile: Option<&str>) -> Result<i32> {
    let targets: Vec<Choice> = choices(profiles)?
        .into_iter()
        .filter(|choice| {
            profile.is_none_or(|profile| profiles[choice.profile].values["name"] == profile)
        })
        .collect();
    if targets.is_empty() {
        return Err("no running instances".into());
    }
    let mut exit_code = 0;
    let mut failures = 0;
    for choice in targets {
        let profile = &profiles[choice.profile];
        if !is_running(profile, &choice.instance) {
            continue;
        }
        if !control_instance(profile, &choice.instance, "stop")?.success() {
            exit_code = exit_code.max(1);
            failures += 1;
            eprintln!(
                "nk: failed to stop {}/{instance}",
                profile.values["name"],
                instance = choice.instance
            );
        } else {
            println!(
                "Stopped {}/{instance}",
                profile.values["name"],
                instance = choice.instance
            );
        }
    }
    if failures > 0 {
        eprintln!("nk: {failures} instance stop request(s) failed");
    }
    Ok(exit_code)
}

fn run_selector(profiles: &[Profile], stay: bool) -> Result<i32> {
    let mut previous = None;
    while let Some(choice) = tui::select(profiles, previous.as_ref())? {
        let profile = &profiles[choice.profile];
        let result = launch(
            profile,
            &choice.instance,
            &[],
            true,
            EntryPoint::Command,
            entry_directory::Choice::Saved,
        );
        if !stay {
            return result;
        }
        let next = tui::exit_screen::show(profile.get("name")?, &choice.instance, &result)?;
        if next == tui::exit_screen::Next::Quit {
            break;
        }
        previous = Some(choice);
    }
    Ok(0)
}

fn run() -> Result<i32> {
    completion::complete();
    let cli = Cli::parse();
    if let Some(address) = cli.portal_bridge {
        return portal::bridge(&address, false);
    }
    if let Some(address) = cli.appearance_bridge {
        return portal::bridge(&address, true);
    }
    if cli.document_mountpoint {
        return portal::document_mountpoint();
    }
    if cli.directory_completion_bridge {
        nook::directory_completion::serve(
            io::stdin().lock(),
            io::stdout(),
            io::stderr(),
            nook::directory_completion::list_directories,
        );
        // Returning ends the process, including any listing still running.
        eprintln!("nk: the selector closed the completion session");
        return Ok(0);
    }
    let stay = cli.stays(env::var_os("NOOK_STAY").as_deref());
    let profiles = catalog(&cli.profiles.unwrap_or_else(default_profiles))?;
    migrate_stopped_profiles(&profiles);
    let Some(action) = cli.command else {
        return run_selector(&profiles, stay);
    };
    match action {
        Action::List(request) => {
            print_choices(&profiles, &choices(&profiles)?, request.format)?;
            Ok(0)
        }
        Action::Path(request) => {
            let profile = find_profile(&profiles, &request.profile)?;
            print_instance_path(profile, &request.id())?;
            Ok(0)
        }
        Action::Cwd(request) => {
            let profile = find_profile(&profiles, &request.selection.profile)?;
            configure_entry_directory(profile, &request.selection.id(), &request)?;
            Ok(0)
        }
        Action::Stop(request) => {
            if request.all {
                stop_all(&profiles, request.profile.as_deref())
            } else {
                let Some(profile_name) = request.profile.as_deref() else {
                    return Err("stop requires a profile, or --all".into());
                };
                let profile = find_profile(&profiles, profile_name)?;
                Ok(control_instance(profile, &request.id(), "stop")?
                    .code()
                    .unwrap_or(1))
            }
        }
        Action::Delete(request) => {
            let profile = find_profile(&profiles, &request.selection.profile)?;
            let instance = request.selection.id();
            let saved = prepare_deletion(profile, &instance)?;
            if request.yes || confirm_deletion(profile, &instance, &saved)? {
                delete_instance(profile, &instance)?;
                println!("Deleted {}/{instance}", profile.get("name")?);
            }
            Ok(0)
        }
        Action::SyncDesktopEntries(request) => {
            desktop::sync(&profiles, request.profile.as_deref())?;
            Ok(0)
        }
        Action::LaunchDesktop(request) => {
            let profile = find_profile(&profiles, &request.profile)?;
            let id = request
                .encoded_id
                .or(request.id)
                .ok_or("missing desktop entry ID")?;
            let mut command = vec![id];
            command.extend(request.arguments);
            launch(
                profile,
                "main",
                &command,
                true,
                EntryPoint::Desktop,
                entry_directory::Choice::Saved,
            )
        }
        Action::Resume(request) => resume_session(&profiles, request),
        action => {
            let (request, entry_point) = match action {
                Action::Launch(request) => (request, EntryPoint::Command),
                Action::Shell(request) => (request, EntryPoint::Shell),
                _ => unreachable!(),
            };
            let profile = find_profile(&profiles, &request.selection.profile)?;
            let instance = if request.ephemeral {
                new_ephemeral_id()?
            } else {
                request.selection.id()
            };
            let choice = match (&request.cwd, request.no_cwd) {
                (Some(directory), _) => entry_directory::Choice::Override(directory),
                (None, true) => entry_directory::Choice::Ignore,
                (None, false) => entry_directory::Choice::Saved,
            };
            launch(
                profile,
                &instance,
                &request.command,
                !request.join,
                entry_point,
                choice,
            )
        }
    }
}

fn main() {
    match run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("nk: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn completion_needs_the_option_in_the_profile_and_in_the_running_instance() {
        use tui::completion::Unavailable;
        let off = Err(Unavailable::Failed(
            "Directory completion is turned off for dev \
             (programs.nook.sandboxes.dev.directoryCompletion)."
                .into(),
        ));
        let check = |configured, running| completion_available("dev", configured, || Ok(running));
        assert_eq!(check(true, Some(true)), Ok(()));
        assert_eq!(check(true, None), Err(Unavailable::Stopped));
        assert!(matches!(
            check(true, Some(false)),
            Err(Unavailable::NeedsRestart(_))
        ));
        assert_eq!(check(false, None), off);
        assert_eq!(check(false, Some(false)), off);
        // Turned off since the instance started: the selector stops reading
        // the guest at once, though the instance still listens.
        assert_eq!(check(false, Some(true)), off);
    }

    #[test]
    fn a_sandbox_with_completion_off_never_looks_at_the_instance() {
        let outcome = completion_available("dev", false, || panic!("the instance was looked at"));
        assert!(matches!(
            outcome,
            Err(tui::completion::Unavailable::Failed(_))
        ));
    }

    #[test]
    fn resume_reads_its_version_first() {
        let parse = |arguments: &[&str]| {
            let cli = Cli::try_parse_from(arguments)?;
            let Some(Action::Resume(request)) = cli.command else {
                panic!("expected resume");
            };
            Ok::<_, clap::Error>((request.version, request.arguments))
        };
        assert_eq!(
            parse(&[
                "nk", "resume", "-v1", "dev", "main", "--cwd", "/x", "--", "vim", "-S"
            ])
            .unwrap(),
            (
                1,
                ["dev", "main", "--cwd", "/x", "--", "vim", "-S"]
                    .map(str::to_owned)
                    .to_vec()
            )
        );
        assert_eq!(parse(&["nk", "resume", "-v", "2", "dev"]).unwrap().0, 2);
        assert!(parse(&["nk", "resume", "dev", "main"]).is_err());
        assert!(parse(&["nk", "resume", "-vx", "dev", "main"]).is_err());
        for version in [0, 2] {
            let request = Resume {
                version,
                arguments: ["dev", "main"].map(str::to_owned).to_vec(),
            };
            assert_eq!(
                resume_session(&[], request).unwrap_err().to_string(),
                format!("nk resume: -v{version} is not supported by this nk (supported: -v1)")
            );
        }
        let request = Resume {
            version: 1,
            arguments: ["dev", "main", "--cwd", "src"].map(str::to_owned).to_vec(),
        };
        assert!(
            resume_session(&[], request)
                .unwrap_err()
                .to_string()
                .starts_with("nk resume -v1: invalid value 'src' for '--cwd <DIR>'")
        );
    }

    #[test]
    fn resume_refuses_instances_that_are_gone() {
        let state = tempfile::tempdir().unwrap();
        fs::create_dir_all(state.path().join("instances/n-kept/home")).unwrap();
        let profile = Profile {
            dir: PathBuf::new(),
            values: [(
                "state".to_owned(),
                state.path().to_str().unwrap().to_owned(),
            )]
            .into(),
            mounts: Vec::new(),
            host_environment: Vec::new(),
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            pasta: Vec::new(),
        };
        let gone =
            |instance: &str, running: bool| gone_instance(&profile, instance, || running).unwrap();
        assert_eq!(gone("main", false), None);
        assert_eq!(gone("n-kept", false), None);
        assert_eq!(gone("n-deleted", true), None);
        assert_eq!(
            gone("n-deleted", false).as_deref(),
            Some("named instance n-deleted no longer exists")
        );
        assert_eq!(gone("e-0123456789abcdef", true), None);
        assert_eq!(
            gone("e-0123456789abcdef", false).as_deref(),
            Some("ephemeral instance e-0123456789abcdef no longer exists")
        );
    }

    #[test]
    fn resumable_sessions_name_what_comes_back() {
        use entry_directory::Start;
        let profile = Profile {
            dir: PathBuf::new(),
            values: [
                ("name".to_owned(), "dev".to_owned()),
                ("resume".to_owned(), "1".to_owned()),
            ]
            .into(),
            mounts: Vec::new(),
            host_environment: Vec::new(),
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            pasta: Vec::new(),
        };
        let text = |parts: &[&str]| parts.iter().map(|&p| p.to_owned()).collect::<Vec<_>>();
        let mut disabled = profile.clone();
        disabled.values.remove("resume");
        for (installed, running) in [
            (&profile, &disabled),
            (&disabled, &profile),
            (&disabled, &disabled),
        ] {
            assert!(
                resumable_session(
                    installed,
                    running,
                    "n-x",
                    &[],
                    EntryPoint::Shell,
                    &Start::Home
                )
                .is_none()
            );
        }
        let session = |command: &[&str], entry_point, start: &Start| {
            resumable_session(
                &profile,
                &profile,
                "n-x",
                &text(command),
                entry_point,
                start,
            )
            .map(|session| session.arguments())
        };
        let configured = Start::Configured(PathBuf::from("/etc/nixos"));
        assert_eq!(
            session(&[], EntryPoint::Command, &Start::Home),
            Some(text(&["dev", "n-x"]))
        );
        assert_eq!(
            session(&[], EntryPoint::Command, &configured),
            Some(text(&["dev", "n-x", "--prefer-cwd", "/etc/nixos"]))
        );
        // Commands are never reported: a terminal would rerun them.
        assert_eq!(
            session(&["htop", "-d", "5"], EntryPoint::Command, &configured),
            None
        );
        assert_eq!(
            session(
                &[],
                EntryPoint::Shell,
                &Start::Working("/home/me/src".into())
            ),
            Some(text(&["dev", "n-x", "--cwd", "/home/me/src"]))
        );
        for args in [
            &["dev", "n-x"][..],
            &["dev", "n-x", "--cwd", "/srv"],
            &["dev", "n-x", "--prefer-cwd", "/srv"],
            &["dev", "n-x", "--", "vim"],
        ] {
            let saved = resume::V1::parse(&text(args)).unwrap();
            let report = resumable_session(
                &profile,
                &profile,
                "n-x",
                &saved.command,
                EntryPoint::Resume(&saved),
                &Start::Home,
            );
            assert_eq!(report, saved.command.is_empty().then_some(saved));
        }
        assert_eq!(session(&["-c", "x"], EntryPoint::Shell, &Start::Home), None);
        assert_eq!(session(&["./run"], EntryPoint::Command, &Start::Home), None);
        assert_eq!(
            session(&["a.desktop"], EntryPoint::Desktop, &Start::Home),
            None
        );
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
        for command in ["launch", "l", "start", "s"] {
            let cli = Cli::try_parse_from(["nk", command, "dev", "--join"]).unwrap();
            let Some(Action::Launch(request)) = cli.command else {
                panic!("expected launch command");
            };
            assert!(request.join);
        }
        for removed in ["join", "j"] {
            assert!(Cli::try_parse_from(["nk", removed, "dev"]).is_err());
        }
    }

    #[test]
    fn the_last_stay_flag_wins_over_the_environment() {
        for (arguments, stays) in [
            (&["--stay"][..], true),
            (&["--no-stay"][..], false),
            (&["--stay", "--no-stay"][..], false),
            (&["--no-stay", "--stay"][..], true),
        ] {
            let cli = Cli::try_parse_from(["nk"].iter().chain(arguments)).unwrap();
            for environment in [None, Some("1"), Some("0")] {
                assert_eq!(
                    cli.stays(environment.map(std::ffi::OsStr::new)),
                    stays,
                    "{arguments:?} with NOOK_STAY={environment:?}"
                );
            }
        }
    }

    #[test]
    fn without_a_flag_nook_stay_decides() {
        let cli = Cli::try_parse_from(["nk"]).unwrap();
        assert!(!cli.stays(None));
        for off in ["", "0", "false", "No", "OFF"] {
            assert!(!cli.stays(Some(std::ffi::OsStr::new(off))), "{off:?}");
        }
        for on in ["1", "true", "yes", "on"] {
            assert!(cli.stays(Some(std::ffi::OsStr::new(on))), "{on:?}");
        }
    }

    #[test]
    fn ephemeral_and_named_instances_are_exclusive() {
        assert!(Cli::try_parse_from(["nk", "launch", "dev", "--ephemeral"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "nk",
                "launch",
                "dev",
                "--ephemeral",
                "--instance",
                "n-review"
            ])
            .is_err()
        );
        assert!(Cli::try_parse_from(["nk", "launch", "dev", "--instance", "../dev"]).is_err());
        for arguments in [
            vec!["--name", "project", "--ephemeral"],
            vec!["--name", "project", "--instance", "n-other"],
            vec!["--name", "../escape"],
            vec!["--name", ""],
            vec!["--ephemeral", "--join"],
        ] {
            assert!(
                Cli::try_parse_from(["nk", "launch", "dev"].into_iter().chain(arguments)).is_err()
            );
        }
    }

    #[test]
    fn friendly_names_address_the_same_persistent_instance() {
        let cli = Cli::try_parse_from(["nk", "launch", "dev", "--name", "my-project"]).unwrap();
        let Some(Action::Launch(request)) = cli.command else {
            panic!("expected launch command");
        };
        assert_eq!(request.selection.id(), "n-my-project");

        let cli = Cli::try_parse_from(["nk", "stop", "dev", "--name", "my-project"]).unwrap();
        let Some(Action::Stop(request)) = cli.command else {
            panic!("expected stop command");
        };
        assert_eq!(request.id(), "n-my-project");

        let cli = Cli::try_parse_from(["nk", "path", "--instance", "n-my-project", "dev"]).unwrap();
        let Some(Action::Path(request)) = cli.command else {
            panic!("expected path command");
        };
        assert_eq!(request.profile, "dev");
        assert_eq!(request.id(), "n-my-project");
    }

    #[test]
    fn list_accepts_json_format() {
        let cli = Cli::try_parse_from(["nk", "list", "--format=json"]).unwrap();
        let Some(Action::List(request)) = cli.command else {
            panic!("expected list command");
        };
        assert!(matches!(request.format, ListFormat::Json));
    }

    #[test]
    fn list_output_adapts_to_terminals_and_pipes() {
        let entries = [
            ListedInstance {
                profile: "dev",
                instance: "main",
                running: true,
                entry_directory: Some("~/nixos".into()),
                usage: usage::Usage {
                    uptime_seconds: Some(3600),
                    cpu_percent: Some(12.5),
                    ram_bytes: Some(1_048_576),
                    memory_current_bytes: Some(2_097_152),
                    swap_bytes: Some(0),
                },
            },
            ListedInstance {
                profile: "dev",
                instance: "n-example",
                running: false,
                entry_directory: None,
                usage: usage::Usage::default(),
            },
        ];

        let mut output = Vec::new();
        write_choices(&entries, ListFormat::Text, false, false, &mut output).unwrap();
        assert_eq!(
            String::from_utf8(output).unwrap(),
            "dev\tmain\trunning\ndev\tn-example\tstopped\n"
        );

        let mut output = Vec::new();
        write_choices(&entries, ListFormat::Text, true, true, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("PROFILE"));
        assert!(output.contains("● running"));
        assert!(output.contains("\u{1b}["));

        let mut output = Vec::new();
        write_choices(&entries, ListFormat::Json, false, false, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(!output.trim_end().contains('\n'));
        assert!(!output.contains("\u{1b}["));
        let decoded: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(decoded[1]["instance"], "n-example");
        assert_eq!(decoded[0]["uptime_seconds"], 3600);
        assert_eq!(decoded[0]["cpu_percent"], 12.5);
        assert_eq!(decoded[0]["ram_bytes"], 1_048_576);
        assert_eq!(decoded[0]["memory_current_bytes"], 2_097_152);
        assert!(decoded[1].get("memory_current_bytes").unwrap().is_null());
        assert_eq!(decoded[0]["swap_bytes"], 0);
        assert!(decoded[1].get("cpu_percent").unwrap().is_null());
        assert_eq!(decoded[0]["entry_directory"], "~/nixos");
        assert!(decoded[1].get("entry_directory").unwrap().is_null());

        let mut output = Vec::new();
        write_choices(&entries, ListFormat::Json, true, false, &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        assert!(output.contains("\n  {"));
        assert!(!output.contains("\u{1b}["));
    }

    #[test]
    fn stop_all_selects_a_profile_or_everything() {
        let cli = Cli::try_parse_from(["nk", "stop", "dev", "--all"]).unwrap();
        let Some(Action::Stop(request)) = cli.command else {
            panic!("expected stop command");
        };
        assert_eq!(request.profile.as_deref(), Some("dev"));
        assert!(request.all);

        let cli = Cli::try_parse_from(["nk", "stop", "--all"]).unwrap();
        let Some(Action::Stop(request)) = cli.command else {
            panic!("expected stop command");
        };
        assert_eq!(request.profile, None);
        assert!(request.all);

        for arguments in [
            vec!["--all", "--instance", "n-project"],
            vec!["--all", "--name", "project"],
        ] {
            assert!(
                Cli::try_parse_from(["nk", "stop", "dev"].into_iter().chain(arguments.clone()))
                    .is_err(),
                "{arguments:?}"
            );
        }
    }

    #[test]
    fn stop_accepts_one_profile_or_all() {
        let cli = Cli::try_parse_from(["nk", "stop", "dev"]).unwrap();
        let Some(Action::Stop(request)) = cli.command else {
            panic!("expected stop command");
        };
        assert_eq!(request.profile.as_deref(), Some("dev"));
        assert!(!request.all);

        let cli = Cli::try_parse_from(["nk", "stop", "--all"]).unwrap();
        let Some(Action::Stop(request)) = cli.command else {
            panic!("expected stop command");
        };
        assert_eq!(request.profile, None);
        assert!(request.all);

        assert!(Cli::try_parse_from(["nk", "stop"]).is_err());
    }

    #[test]
    fn cwd_shows_sets_or_unsets_one_instance() {
        let cli = Cli::try_parse_from(["nk", "cwd", "dev", "--name", "nixos", "~/nixos"]).unwrap();
        let Some(Action::Cwd(request)) = cli.command else {
            panic!("expected cwd command");
        };
        assert_eq!(request.selection.id(), "n-nixos");
        assert_eq!(request.directory.as_deref(), Some("~/nixos"));
        assert!(!request.unset);

        let cli = Cli::try_parse_from(["nk", "cwd", "dev", "--unset"]).unwrap();
        let Some(Action::Cwd(request)) = cli.command else {
            panic!("expected cwd command");
        };
        assert_eq!(request.selection.id(), "main");
        assert!(request.unset && request.directory.is_none());

        assert!(Cli::try_parse_from(["nk", "cwd", "dev", "src", "--unset"]).is_err());
    }

    #[test]
    fn shell_words_are_quoted_like_nix_escape_shell_arg() {
        for (value, word) in [
            ("nixos", "nixos"),
            ("/home/alice/nixos", "/home/alice/nixos"),
            ("./src/nook", "./src/nook"),
            ("-x", "-x"),
            ("a,b.c_d+e:f@g%h", "a,b.c_d+e:f@g%h"),
            ("~/nixos", "'~/nixos'"),
            ("~", "'~'"),
            ("a=b", "'a=b'"),
            ("~/my dir", "'~/my dir'"),
            ("it's", r"'it'\''s'"),
            ("$HOME/x", "'$HOME/x'"),
            ("café", "'café'"),
            ("", "''"),
        ] {
            assert_eq!(escape_shell_arg(value), word, "{value}");
        }
        assert_eq!(escape_shell_args(&["nk", "cwd", "~", ""]), "nk cwd '~' ''");
    }

    #[test]
    fn cwd_changes_print_where_entries_start_and_how_to_restore() {
        assert_eq!(
            entry_directory_changed("dev", "n-nixos", Some("~/new/path"), Some("~/nixos")),
            "dev/n-nixos starts in ~/new/path\n\
             To restore the previous entry directory, run:\n  \
             nk cwd dev --name nixos -- '~/nixos'\n"
        );
        assert_eq!(
            entry_directory_changed("dev", "main", None, Some("-odd")),
            "dev/main starts in its home again\n\
             To restore the previous entry directory, run:\n  \
             nk cwd dev -- -odd\n"
        );
        assert_eq!(
            entry_directory_command("dev", "n-nixos", None),
            "nk cwd dev --name nixos --unset"
        );
        // The printed command parses back to the same request.
        let cli = Cli::try_parse_from(["nk", "cwd", "dev", "--", "-odd"]).unwrap();
        let Some(Action::Cwd(request)) = cli.command else {
            panic!("expected cwd command");
        };
        assert_eq!(request.directory.as_deref(), Some("-odd"));
    }

    #[test]
    fn launch_takes_cwd_or_no_cwd_for_one_entry() {
        let parse = |arguments: &[&str]| -> std::result::Result<_, clap::Error> {
            let cli = Cli::try_parse_from(arguments)?;
            match cli.command {
                Some(Action::Launch(request) | Action::Shell(request)) => {
                    Ok((request.cwd, request.no_cwd))
                }
                _ => panic!("expected an entry"),
            }
        };
        assert_eq!(
            parse(&["nk", "launch", "dev", "--cwd", "~/src", "--", "pwd"]).unwrap(),
            (Some("~/src".into()), false)
        );
        assert_eq!(
            parse(&["nk", "shell", "dev", "--ephemeral", "--cwd", "/etc"]).unwrap(),
            (Some("/etc".into()), false)
        );
        assert_eq!(
            parse(&["nk", "launch", "dev", "--no-cwd"]).unwrap(),
            (None, true)
        );
        assert!(parse(&["nk", "launch", "dev", "--cwd", "/etc", "--no-cwd"]).is_err());
        let help = Cli::command()
            .find_subcommand_mut("launch")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains("--cwd '~'"), "{help}");
        assert!(help.contains("--no-cwd"), "{help}");
    }

    #[test]
    fn entries_name_a_working_or_an_entry_directory() {
        use entry_directory::Start;
        assert!(directory_arguments(&Start::Home).is_empty());
        assert_eq!(
            directory_arguments(&Start::Working("/home/test/src".into())),
            ["--working-directory", "/home/test/src"]
        );
        assert_eq!(
            directory_arguments(&Start::Configured("/etc".into())),
            ["--entry-directory", "/etc"]
        );
    }

    #[test]
    fn cwd_refuses_values_that_are_not_utf8() {
        use std::ffi::OsStr;
        let value = OsStr::from_bytes(b"~/caf\xe9");
        assert!(
            Cli::try_parse_from([OsStr::new("nk"), "cwd".as_ref(), "dev".as_ref(), value]).is_err()
        );
        assert!(
            Cli::try_parse_from([
                OsStr::new("nk"),
                "launch".as_ref(),
                "dev".as_ref(),
                "--cwd".as_ref(),
                value
            ])
            .is_err()
        );
    }
}
