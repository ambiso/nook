//! Per-instance entry directories. A value is stored exactly as the owner typed
//! it and resolved against the guest home on every entry. The guest decides
//! whether it exists: its entry script falls back to the home.

use crate::config::{Profile, Result, valid_instance};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

pub const FILE_NAME: &str = "entry-directory";
/// Profile value of generations whose entry script honors
/// `NOOK_ENTRY_DIRECTORY` and falls back to the home when it is missing.
pub const ENTRY_FALLBACK_FLAG: &str = "entryDirectoryFallback";
const MAX_LENGTH: usize = 4096;

/// Resolve a stored value to an absolute guest path.
///
/// `~`, `~/sub` and relative paths are relative to the guest home; absolute
/// paths name any guest directory. This is the configured value only: a host
/// working directory is translated only inside the instance's backing home
/// (`Profile::guest_working_directory`), so a host `/etc` never becomes `/etc`.
pub fn resolve(guest_home: &Path, value: &str) -> std::result::Result<PathBuf, String> {
    if value.is_empty() {
        return Err("the entry directory is empty".into());
    }
    if value.chars().any(char::is_control) {
        return Err("the entry directory contains control characters".into());
    }
    let relative = if value == "~" {
        Path::new("")
    } else if let Some(rest) = value.strip_prefix("~/") {
        Path::new(rest)
    } else if value.starts_with('~') {
        return Err("~user paths are not supported; use ~/… for the sandbox home".into());
    } else {
        Path::new(value)
    };
    let mut path = if relative.is_absolute() {
        PathBuf::from("/")
    } else {
        guest_home.to_path_buf()
    };
    for component in relative.components() {
        match component {
            Component::Normal(name) => path.push(name),
            Component::CurDir | Component::RootDir => (),
            Component::ParentDir => {
                return Err("the entry directory must not contain `..`".into());
            }
            Component::Prefix(_) => return Err("the entry directory is not a plain path".into()),
        }
    }
    Ok(path)
}

/// The one rule for a directory an entry starts in: an absolute path without
/// `..`, valid UTF-8 and without control characters. systemd-run carries it to
/// the guest over D-Bus, whose strings must be UTF-8, and a control character
/// could drive a terminal when the path is printed.
pub fn valid_guest_path(path: &Path) -> Option<&str> {
    let text = path.to_str()?;
    (path.is_absolute()
        && !text.chars().any(char::is_control)
        && !path
            .components()
            .any(|component| component == Component::ParentDir))
    .then_some(text)
}

/// Where an entry starts. A working directory is the guest path of a host
/// directory inside the backing home, so it exists and is entered as is. A
/// configured directory may be missing; the guest falls back to the home.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    Home,
    Working(PathBuf),
    Configured(PathBuf),
}

/// Where an entry starts, with an explanation when the host directory or a
/// configured directory could not be used.
#[derive(Debug)]
pub struct Entry {
    pub start: Start,
    pub warning: Option<String>,
}

/// How one entry treats the saved entry directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice<'a> {
    /// Use the saved value, if any.
    Saved,
    /// `--cwd DIR`: this directory, even from inside the backing home.
    Override(&'a str),
    /// `--no-cwd`: as if none were saved. A host directory inside the backing
    /// home is still translated, so this does not always start in the home;
    /// that is `Override("~")`, which `--no-cwd`'s help points to for anyone
    /// who expected it.
    Ignore,
}

impl Profile {
    /// The per-instance setting file. Ephemeral instances have none.
    pub fn entry_directory_file(&self, instance: &str) -> Result<Option<PathBuf>> {
        if !valid_instance(instance) {
            return Err("invalid sandbox instance".into());
        }
        if instance.starts_with("e-") {
            return Ok(None);
        }
        Ok(Some(
            Path::new(self.get("state")?)
                .join("instances")
                .join(instance)
                .join(FILE_NAME),
        ))
    }

    pub fn entry_directory(&self, instance: &str) -> Result<Option<String>> {
        let Some(file) = self.entry_directory_file(instance)? else {
            return Ok(None);
        };
        let mut value = String::new();
        match fs::File::open(&file) {
            Ok(file) => {
                file.take(MAX_LENGTH as u64 + 1)
                    .read_to_string(&mut value)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        if value.len() > MAX_LENGTH {
            return Err(format!("{} is too long", file.display()).into());
        }
        let value = value.strip_suffix('\n').unwrap_or(&value);
        Ok((!value.is_empty()).then(|| value.to_owned()))
    }

    /// Store `value` as typed, or remove the setting for `None` or an empty
    /// value. Returns the previous value. Only what the file cannot hold is
    /// refused: NUL, a newline, or more than 4096 bytes. Anything else is
    /// stored even when invalid: every entry resolves the value again and
    /// falls back to home.
    pub fn set_entry_directory(
        &self,
        instance: &str,
        value: Option<&str>,
    ) -> Result<Option<String>> {
        if self.entry_directory_file(instance)?.is_none() {
            return Err("ephemeral instances have no saved entry directory".into());
        }
        let value = value.filter(|value| !value.is_empty());
        if let Some(value) = value {
            if value.contains(['\0', '\n']) {
                return Err(
                    "the entry directory must not contain NUL or newline characters".into(),
                );
            }
            if value.len() > MAX_LENGTH {
                return Err("the entry directory is too long".into());
            }
        }
        let previous = self.entry_directory(instance).unwrap_or(None);
        let directory = crate::storage::ensure_directory_beneath(
            Path::new(self.get("state")?),
            &Path::new("instances").join(instance),
        )?;
        match value {
            Some(value) => {
                let mut file = tempfile::NamedTempFile::new_in(&directory)?;
                writeln!(file, "{value}")?;
                file.persist(directory.join(FILE_NAME))?;
            }
            None => match fs::remove_file(directory.join(FILE_NAME)) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error.into()),
            },
        }
        Ok(previous)
    }

    /// The guest directory an entry starts in. `--cwd` wins outright. A host
    /// directory inside this instance's backing home comes next; any other
    /// host directory is ignored, and the saved directory applies unless
    /// `--no-cwd` ignores it. Whether a configured directory exists is checked
    /// by the guest's entry script, which falls back to the home.
    pub fn entry_working_directory(
        &self,
        instance: &str,
        host_directory: Option<&Path>,
        choice: Choice<'_>,
    ) -> Result<Entry> {
        let home = PathBuf::from(self.get("home")?);
        let fallback = self.flag(ENTRY_FALLBACK_FLAG);
        if let Choice::Override(value) = choice {
            let path =
                resolve(&home, value).map_err(|reason| format!("--cwd {value}: {reason}"))?;
            if !fallback && path != home {
                return Err("the running instance predates --cwd; restart it".into());
            }
            return Ok(Entry {
                start: Start::Configured(path),
                warning: None,
            });
        }
        let mut warnings = Vec::new();
        if let Some(directory) = host_directory
            && let Some(path) = self.guest_working_directory(instance, directory)?
        {
            if valid_guest_path(&path).is_some() {
                return Ok(Entry {
                    start: Start::Working(path),
                    warning: None,
                });
            }
            warnings.push(
                "the current directory is not valid UTF-8 or contains control characters".into(),
            );
        }
        let saved = match choice {
            Choice::Ignore => Ok(None),
            _ => self.entry_directory(instance),
        };
        let start = match saved {
            Ok(None) => Start::Home,
            Err(error) => {
                warnings.push(format!("cannot read the entry directory: {error}"));
                Start::Home
            }
            // Older generations' entry scripts cannot fall back from a missing
            // directory, so they ignore the setting until restarted.
            Ok(Some(value)) if !fallback => {
                warnings.push(format!(
                    "ignoring entry directory {value} until the instance is restarted"
                ));
                Start::Home
            }
            Ok(Some(value)) => match resolve(&home, &value) {
                Ok(path) => Start::Configured(path),
                Err(reason) => {
                    warnings.push(format!("ignoring entry directory {value}: {reason}"));
                    Start::Home
                }
            },
        };
        let warning = (!warnings.is_empty()).then(|| {
            let path = match &start {
                Start::Configured(path) => path,
                _ => &home,
            };
            format!("{}; starting in {}", warnings.join("; "), path.display())
        });
        Ok(Entry { start, warning })
    }
}

/// What the TUI shows below the entry-directory input.
#[derive(Debug, PartialEq, Eq)]
pub enum Preview {
    /// An empty input removes the setting.
    Unset {
        guest: PathBuf,
    },
    Invalid {
        reason: String,
    },
    /// `host` is the backing path of a directory inside a persistent home;
    /// anything else is only visible inside the guest.
    Valid {
        guest: PathBuf,
        host: Option<PathBuf>,
    },
}

pub fn preview(guest_home: &Path, host_home: Option<&Path>, input: &str) -> Preview {
    if input.is_empty() {
        return Preview::Unset {
            guest: guest_home.to_path_buf(),
        };
    }
    match resolve(guest_home, input) {
        Err(reason) => Preview::Invalid { reason },
        Ok(guest) => {
            let host = host_home.and_then(|host_home| {
                let relative = guest.strip_prefix(guest_home).ok()?;
                // Joining an empty path would append a trailing slash.
                Some(if relative.as_os_str().is_empty() {
                    host_home.to_path_buf()
                } else {
                    host_home.join(relative)
                })
            });
            Preview::Valid { guest, host }
        }
    }
}

/// How the selector shows a saved value: the guest path it resolves to, with
/// the guest home as `~`, so `~/x/`, `x`, `./x` and `/home/alice/x` all read
/// `~/x`. An invalid value names no directory and is shown as typed.
pub fn display(guest_home: &Path, value: &str) -> String {
    let Ok(path) = resolve(guest_home, value) else {
        return value.to_owned();
    };
    match path.strip_prefix(guest_home) {
        Ok(relative) if relative.as_os_str().is_empty() => "~".into(),
        Ok(relative) => format!("~/{}", relative.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Recognize a pasted host path into this instance's backing home, including
/// a symlink alias of it, and offer it as `~/…`.
pub fn host_path_as_home_relative(host_home: Option<&Path>, input: &str) -> Option<String> {
    let host_home = host_home?;
    let path = Path::new(input);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return None;
    }
    let canonical_home = fs::canonicalize(host_home).ok();
    let relative = path
        .strip_prefix(host_home)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let home = canonical_home.as_deref()?;
            path.strip_prefix(home)
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| {
                    fs::canonicalize(path)
                        .ok()?
                        .strip_prefix(home)
                        .ok()
                        .map(Path::to_path_buf)
                })
        })?;
    let relative = relative.to_str()?;
    if relative.is_empty() {
        return Some("~".into());
    }
    let trailing = if input.ends_with('/') { "/" } else { "" };
    Some(format!("~/{relative}{trailing}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        ffi::OsStr,
        os::unix::{ffi::OsStrExt, fs::symlink},
    };

    const HOME: &str = "/home/test";

    fn profile(state: &Path, persistent: bool) -> Profile {
        Profile {
            dir: PathBuf::new(),
            values: BTreeMap::from([
                ("state".into(), state.to_string_lossy().into_owned()),
                ("home".into(), HOME.into()),
                ("name".into(), "dev".into()),
                ("supervisorContract".into(), "2".into()),
                (ENTRY_FALLBACK_FLAG.into(), "1".into()),
                (
                    "persistent".into(),
                    if persistent { "1" } else { "0" }.into(),
                ),
            ]),
            mounts: Vec::new(),
            host_environment: Vec::new(),
            session_rules: Vec::new(),
            system_rules: Vec::new(),
            pasta: Vec::new(),
        }
    }

    fn configured(path: &str) -> Start {
        Start::Configured(path.into())
    }

    #[test]
    fn values_resolve_against_the_guest_home_or_root() {
        let home = Path::new(HOME);
        for (value, expected) in [
            ("~", "/home/test"),
            ("~/", "/home/test"),
            ("~/nixos", "/home/test/nixos"),
            ("~/a/./b/", "/home/test/a/b"),
            ("./nixos", "/home/test/nixos"),
            ("nixos", "/home/test/nixos"),
            (".", "/home/test"),
            ("~/my dir/%h", "/home/test/my dir/%h"),
            ("/home/test/nixos", "/home/test/nixos"),
            ("/etc/nixos", "/etc/nixos"),
            ("/etc/./nixos/", "/etc/nixos"),
            ("/", "/"),
        ] {
            assert_eq!(
                resolve(home, value).unwrap(),
                Path::new(expected),
                "{value}"
            );
        }
        for value in [
            "",
            "/home/test/../other",
            "/etc/../root",
            "~/..",
            "~/nixos/../../etc",
            "./..",
            "..",
            "~root",
            "~root/nixos",
            "~/a\nb",
        ] {
            assert!(resolve(home, value).is_err(), "{value}");
        }
    }

    #[test]
    fn saved_values_display_as_guest_paths_with_the_home_as_tilde() {
        let home = Path::new(HOME);
        for (value, expected) in [
            ("~", "~"),
            ("~/", "~"),
            (".", "~"),
            ("/home/test", "~"),
            ("/home/test/", "~"),
            ("~/cv/", "~/cv"),
            ("cv", "~/cv"),
            ("./cv", "~/cv"),
            ("/home/test/cv", "~/cv"),
            ("~/a/./b//", "~/a/b"),
            ("/home/tester", "/home/tester"),
            ("/etc/./nixos/", "/etc/nixos"),
            ("/", "/"),
            // Invalid values name no directory and stay as typed.
            ("~root", "~root"),
            ("~/../x/", "~/../x/"),
        ] {
            assert_eq!(display(home, value), expected, "{value}");
        }
    }

    #[test]
    fn guest_paths_are_absolute_printable_utf8_without_parent_traversal() {
        for path in ["/", "/home/test", "/home/test/project's %h", "/etc/café"] {
            assert_eq!(valid_guest_path(Path::new(path)), Some(path));
        }
        for path in [
            "relative",
            "/home/test/../other",
            "/home/a\tb",
            "/home/a\nb",
        ] {
            assert_eq!(valid_guest_path(Path::new(path)), None, "{path:?}");
        }
        // A valid Linux name, but not UTF-8 (Latin-1 é).
        let latin1 = Path::new(OsStr::from_bytes(b"/home/test/caf\xe9"));
        assert_eq!(valid_guest_path(latin1), None);
    }

    #[test]
    fn settings_round_trip_and_report_the_previous_value() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path(), true);
        assert_eq!(profile.entry_directory("n-test").unwrap(), None);
        assert_eq!(
            profile
                .set_entry_directory("n-test", Some("~/nixos"))
                .unwrap(),
            None
        );
        assert_eq!(
            fs::read_to_string(directory.path().join("instances/n-test/entry-directory")).unwrap(),
            "~/nixos\n"
        );
        // Invalid values are kept as typed; entry decides whether they apply.
        assert_eq!(
            profile
                .set_entry_directory("n-test", Some("~root"))
                .unwrap(),
            Some("~/nixos".into())
        );
        assert_eq!(
            profile.entry_directory("n-test").unwrap().as_deref(),
            Some("~root")
        );
        assert_eq!(
            profile.set_entry_directory("n-test", Some("")).unwrap(),
            Some("~root".into())
        );
        assert_eq!(profile.entry_directory("n-test").unwrap(), None);
        assert_eq!(profile.set_entry_directory("n-test", None).unwrap(), None);
        assert!(profile.set_entry_directory("n-test", Some("a\nb")).is_err());
        assert!(
            profile
                .set_entry_directory("e-0123456789abcdef", Some("~"))
                .is_err()
        );
        assert!(profile.set_entry_directory("../escape", Some("~")).is_err());
        assert_eq!(
            profile.set_entry_directory("main", Some("src")).unwrap(),
            None
        );
        assert_eq!(
            profile.entry_directory("main").unwrap().as_deref(),
            Some("src")
        );
    }

    #[test]
    fn only_the_backing_home_translates_host_directories() {
        let directory = tempfile::tempdir().unwrap();
        let state = directory.path().join("dev");
        let profile = profile(&state, true);
        let host_home = state.join("instances/n-test/home");
        fs::create_dir_all(host_home.join("Projects")).unwrap();
        let from = |host: &str| {
            profile
                .entry_working_directory("n-test", Some(Path::new(host)), Choice::Saved)
                .unwrap()
        };
        // From host /etc, /tmp or /, entry uses the configured value, else
        // the home; it never becomes the guest's /etc.
        for host in ["/etc", "/tmp", "/"] {
            assert_eq!(
                profile
                    .guest_working_directory("n-test", Path::new(host))
                    .unwrap(),
                None
            );
            profile.set_entry_directory("n-test", None).unwrap();
            let unset = from(host);
            assert_eq!(unset.start, Start::Home, "{host}");
            assert!(unset.warning.is_none());
            for (value, expected) in [("~/nixos", "/home/test/nixos"), ("/etc", "/etc")] {
                profile.set_entry_directory("n-test", Some(value)).unwrap();
                let entry = from(host);
                assert_eq!(entry.start, configured(expected), "{host} {value}");
                assert!(entry.warning.is_none());
            }
        }
        // Inside the backing home, the host directory wins over the setting
        // and is entered as a working directory, not a configured one.
        let projects = host_home.join("Projects");
        assert_eq!(
            from(projects.to_str().unwrap()).start,
            Start::Working("/home/test/Projects".into())
        );
        assert_eq!(
            profile
                .entry_working_directory("n-test", None, Choice::Saved)
                .unwrap()
                .start,
            configured("/etc")
        );
    }

    #[test]
    fn cwd_overrides_everything_and_no_cwd_ignores_the_saved_value() {
        let directory = tempfile::tempdir().unwrap();
        let mut profile = profile(directory.path(), true);
        let projects = directory.path().join("instances/n-test/home/Projects");
        fs::create_dir_all(&projects).unwrap();
        profile.set_entry_directory("n-test", Some("/etc")).unwrap();
        let entry =
            |host: Option<&Path>, choice| profile.entry_working_directory("n-test", host, choice);

        // --cwd wins over the saved value and over the backing home.
        for host in [None, Some(projects.as_path())] {
            let entry = entry(host, Choice::Override("~/src")).unwrap();
            assert_eq!(entry.start, configured("/home/test/src"));
            assert!(entry.warning.is_none());
        }
        // An explicit request that cannot apply is an error, not a warning.
        for invalid in ["~root", "/etc/../root", ""] {
            assert!(entry(None, Choice::Override(invalid)).is_err(), "{invalid}");
        }
        // --no-cwd starts as if nothing were saved: the home, or the guest
        // path of a host directory inside the backing home.
        let ignored = entry(None, Choice::Ignore).unwrap();
        assert_eq!(ignored.start, Start::Home);
        assert!(ignored.warning.is_none());
        assert_eq!(
            entry(Some(&projects), Choice::Ignore).unwrap().start,
            Start::Working("/home/test/Projects".into())
        );
        // `--cwd '~'` is the way to start in the home from anywhere.
        assert_eq!(
            entry(Some(&projects), Choice::Override("~")).unwrap().start,
            configured(HOME)
        );
        // Ephemeral instances have no saved value, but --cwd still applies.
        assert_eq!(
            profile
                .entry_working_directory("e-0123456789abcdef", None, Choice::Override("/etc"))
                .unwrap()
                .start,
            configured("/etc")
        );

        // An older generation cannot fall back, so it refuses --cwd elsewhere.
        profile.values.remove(ENTRY_FALLBACK_FLAG);
        assert!(
            profile
                .entry_working_directory("n-test", None, Choice::Override("/etc"))
                .is_err()
        );
        assert_eq!(
            profile
                .entry_working_directory("n-test", None, Choice::Override("~"))
                .unwrap()
                .start,
            configured(HOME)
        );
    }

    #[test]
    fn unusable_settings_start_in_the_home_with_a_warning() {
        let directory = tempfile::tempdir().unwrap();
        let mut profile = profile(directory.path(), true);
        profile
            .set_entry_directory("n-test", Some("~root"))
            .unwrap();
        let invalid = profile
            .entry_working_directory("n-test", None, Choice::Saved)
            .unwrap();
        assert_eq!(invalid.start, Start::Home);
        assert!(invalid.warning.unwrap().contains("~user"));

        // A setting that is not UTF-8 cannot be read; entry still works.
        fs::write(
            directory.path().join("instances/n-test/entry-directory"),
            b"~/caf\xe9\n",
        )
        .unwrap();
        let unreadable = profile
            .entry_working_directory("n-test", None, Choice::Saved)
            .unwrap();
        assert_eq!(unreadable.start, Start::Home);
        let warning = unreadable.warning.unwrap();
        assert!(
            warning.starts_with("cannot read the entry directory"),
            "{warning}"
        );
        assert!(warning.ends_with("; starting in /home/test"), "{warning}");

        // A generation without the guest fallback ignores the setting.
        profile.values.remove(ENTRY_FALLBACK_FLAG);
        profile
            .set_entry_directory("n-test", Some("~/nixos"))
            .unwrap();
        let legacy = profile
            .entry_working_directory("n-test", None, Choice::Saved)
            .unwrap();
        assert_eq!(legacy.start, Start::Home);
        assert!(legacy.warning.unwrap().contains("restarted"));
    }

    #[test]
    fn host_directories_that_are_not_printable_utf8_fall_back_with_a_warning() {
        let directory = tempfile::tempdir().unwrap();
        let profile = profile(directory.path(), true);
        let projects = directory.path().join("instances/n-test/home/Projects");
        // Both are valid Linux directory names that cannot reach the guest.
        let latin1 = projects.join(OsStr::from_bytes(b"caf\xe9"));
        let tab = projects.join("a\tb");
        for host in [&latin1, &tab] {
            fs::create_dir_all(host).unwrap();
            profile.set_entry_directory("n-test", None).unwrap();
            let home = profile
                .entry_working_directory("n-test", Some(host), Choice::Saved)
                .unwrap();
            assert_eq!(home.start, Start::Home, "{host:?}");
            let warning = home.warning.unwrap();
            assert!(warning.contains("not valid UTF-8"), "{warning}");
            assert!(warning.ends_with("; starting in /home/test"), "{warning}");

            profile.set_entry_directory("n-test", Some("/etc")).unwrap();
            let saved = profile
                .entry_working_directory("n-test", Some(host), Choice::Saved)
                .unwrap();
            assert_eq!(saved.start, configured("/etc"), "{host:?}");
            assert!(saved.warning.unwrap().ends_with("; starting in /etc"));
        }
    }

    #[test]
    fn preview_shows_the_guest_path_and_a_backing_path_in_the_home() {
        let host_home = Path::new("/state/instances/n-test/home");
        let home = Path::new(HOME);
        let valid = |guest: &str, host: Option<&Path>| Preview::Valid {
            guest: guest.into(),
            host: host.map(Path::to_path_buf),
        };
        assert_eq!(
            preview(home, Some(host_home), "~"),
            valid(HOME, Some(host_home))
        );
        assert_eq!(
            preview(home, Some(host_home), "./nixos"),
            valid("/home/test/nixos", Some(&host_home.join("nixos")))
        );
        assert_eq!(
            preview(home, None, "~/nixos"),
            valid("/home/test/nixos", None)
        );
        assert_eq!(
            preview(home, Some(host_home), "/etc/nixos"),
            valid("/etc/nixos", None)
        );
        assert_eq!(
            preview(home, Some(host_home), ""),
            Preview::Unset { guest: home.into() }
        );
        for invalid in ["/etc/../root", "~/..", "~root"] {
            assert!(
                matches!(
                    preview(home, Some(host_home), invalid),
                    Preview::Invalid { .. }
                ),
                "{invalid}"
            );
        }
    }

    #[test]
    fn pasted_host_paths_become_home_relative() {
        let directory = tempfile::tempdir().unwrap();
        let host_home = directory.path().join("instances/n-test/home");
        fs::create_dir_all(host_home.join("nixos")).unwrap();
        let alias = directory.path().join("alias");
        symlink(&host_home, &alias).unwrap();
        let rewrite = |input: &str| host_path_as_home_relative(Some(&host_home), input);
        let pasted = format!("{}/nixos", host_home.display());
        assert_eq!(rewrite(&pasted).as_deref(), Some("~/nixos"));
        assert_eq!(rewrite(&format!("{pasted}/")).as_deref(), Some("~/nixos/"));
        assert_eq!(
            rewrite(&host_home.display().to_string()).as_deref(),
            Some("~")
        );
        assert_eq!(
            rewrite(&format!("{}/nixos", alias.display())).as_deref(),
            Some("~/nixos")
        );
        for other in ["/etc/nixos", "~/nixos", "nixos"] {
            assert_eq!(rewrite(other), None, "{other}");
        }
        // A pasted host path with `..` is never rewritten.
        assert_eq!(
            rewrite(&format!("{}/../inside-sibling", host_home.display())),
            None
        );
        assert_eq!(host_path_as_home_relative(None, &pasted), None);
    }
}
