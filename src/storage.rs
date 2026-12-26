//! Directory descriptors and openat2 keep saved-instance traversal away from
//! symlinks and mounts. Ordinary deletion runs as the owner; the authenticated
//! root helper uses the same traversal for subordinate-UID container data.

use crate::config::{Profile, Result};
use rustix::{
    fd::{AsFd, OwnedFd},
    fs::{
        AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, fstat, mkdirat, open, openat, openat2,
        renameat, statat, unlinkat,
    },
};

/// Open an existing path relative to an anchor without permitting `..`, an
/// absolute symlink, or a magic link to escape that anchor. Ordinary symlinks
/// and mount points which still resolve beneath the anchor remain usable.
pub fn open_beneath(root_path: &Path, relative: &Path) -> Result<File> {
    let root = File::from(open(
        root_path,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    // Following symlinks, the path can reach `..` (a link to `../x`). The
    // kernel then refuses with EAGAIN whenever a rename or mount anywhere on
    // the system races the lookup, because it cannot prove that `..` stayed
    // beneath the anchor, and documents a retry as the answer. The other
    // openat2 calls here and in desktop.rs forbid symlinks and pass no `..`,
    // so they never get EAGAIN.
    let mut attempts = 0;
    loop {
        match openat2(
            &root,
            relative,
            OFlags::PATH | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
        ) {
            Err(rustix::io::Errno::AGAIN) if attempts < MAX_LOOKUP_RETRIES => attempts += 1,
            result => return Ok(File::from(result?)),
        }
    }
}

/// Bounds the EAGAIN retries of a lookup, so sustained rename or mount
/// activity cannot spin forever; one retry almost always succeeds.
const MAX_LOOKUP_RETRIES: u32 = 1024;

/// Create and reopen a directory without following links or crossing mounts
/// below the configured anchor. Call this with the sandbox owner's credentials
/// when the resulting volume is owner-managed.
pub fn ensure_directory_beneath(root_path: &Path, relative: &Path) -> Result<PathBuf> {
    Ok(open_directory_beneath(root_path, relative)?.0)
}

/// Like `ensure_directory_beneath`, but also return the directory, opened
/// through the same checked lookup.
pub fn open_directory_beneath(root_path: &Path, relative: &Path) -> Result<(PathBuf, File)> {
    if relative.as_os_str().is_empty()
        || relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err("managed directory must use a non-empty relative path".into());
    }
    fs::create_dir_all(root_path)?;
    // stateDirectory itself may intentionally be a host symlink. Resolve that
    // configured anchor once, then forbid links and mount transitions below it.
    let canonical = fs::canonicalize(root_path)?;
    let mut directory = File::open(&canonical)?;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            unreachable!("validated above")
        };
        match mkdirat(&directory, name, Mode::RWXU) {
            Ok(()) | Err(rustix::io::Errno::EXIST) => (),
            Err(error) => return Err(error.into()),
        }
        directory = File::from(openat2(
            &directory,
            Path::new(name),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
        )?);
    }
    Ok((canonical.join(relative), directory))
}

/// The header of every cache directory tag: <https://bford.info/cachedir/>.
const CACHE_SIGNATURE: &str = "Signature: 8a477f597d28d172789f06886806bc55";

/// The line that marks a tag as nook's: the SHA-256 of `nook CACHEDIR.TAG`. It
/// identifies the file and proves nothing, because anyone can copy it. Never
/// change it, or nook stops removing the tags it wrote before. The specification
/// tells software to ignore comments, so it is not one.
const NOOK_CACHE_SIGNATURE: &str =
    "Nook-Signature: 4befd0a6b135cab17ea6facf701f95006d05f21e8ded68ed7e6358a1a923b30c";

/// Larger tags are not nook's. This leaves room for notes and longer texts.
const CACHE_TAG_LIMIT: usize = 4096;

fn cache_directory_tag() -> String {
    format!(
        "{CACHE_SIGNATURE}
# This file was generated automatically by nook, because the volume it is in
# was marked as a cache. Backup tools may skip the volume while this file exists.
# For information about cache directory tags, see:
#    https://bford.info/cachedir/
#
# Nook recognizes its own tag by the signature below. If you change or remove
# that line, nook will not delete this file when the volume is no longer marked
# as a cache.
{NOOK_CACHE_SIGNATURE}
"
    )
}

/// Create `CACHEDIR.TAG` in a directory unless an entry of that name exists.
/// An existing entry, even a symlink, is left alone and never followed. The
/// tag appears complete or not at all: later launches would keep a partial one.
pub fn ensure_cache_tag(directory: &File) -> Result<()> {
    match statat(directory, "CACHEDIR.TAG", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => return Ok(()),
        Err(rustix::io::Errno::NOENT) => (),
        Err(error) => return Err(error.into()),
    }
    // Name the opened directory, not its path, which could be replaced.
    let anchor = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let mut tag = tempfile::Builder::new()
        .prefix(".CACHEDIR.TAG.")
        .permissions(fs::Permissions::from_mode(0o644))
        .tempfile_in(&anchor)?;
    tag.write_all(cache_directory_tag().as_bytes())?;
    tag.as_file().sync_all()?;
    match tag.persist_noclobber(anchor.join("CACHEDIR.TAG")) {
        Ok(_) => Ok(()),
        // Another instance sharing the volume was faster.
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.error.into()),
    }
}

/// Remove `CACHEDIR.TAG` from a directory if it is nook's: a regular file with
/// the specification's header and nook's signature line, whatever the rest
/// says. Any other tag, or a link of that name, is kept.
pub fn remove_cache_tag(directory: &File, path: &Path) -> Result<()> {
    match has_nook_cache_tag(directory) {
        Ok(false) => return Ok(()),
        Err(error) => {
            // An unreadable entry might belong to another application.
            eprintln!("nook-root: cannot inspect {}: {error}", path.display());
            return Ok(());
        }
        Ok(true) => {}
    }
    match unlinkat(directory, "CACHEDIR.TAG", AtFlags::empty()) {
        // Another instance may have already cleared a shared volume's tag.
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(format!(
            "cannot remove {}: {error}. Backups may still skip this volume",
            path.display()
        )
        .into()),
    }
}

fn has_nook_cache_tag(directory: &File) -> Result<bool> {
    let tag = match openat(
        directory,
        "CACHEDIR.TAG",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(tag) => File::from(tag),
        Err(rustix::io::Errno::NOENT | rustix::io::Errno::LOOP) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let metadata = fstat(&tag)?;
    if FileType::from_raw_mode(metadata.st_mode) != FileType::RegularFile {
        return Ok(false);
    }
    let mut content = Vec::new();
    tag.take(CACHE_TAG_LIMIT as u64 + 1)
        .read_to_end(&mut content)?;
    let mut lines = content.split(|byte| *byte == b'\n');
    Ok(content.len() <= CACHE_TAG_LIMIT
        && lines.next() == Some(CACHE_SIGNATURE.as_bytes())
        && lines.any(|line| line == NOOK_CACHE_SIGNATURE.as_bytes()))
}

use std::{
    ffi::CStr,
    fs::{self, File},
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, io::AsRawFd},
    path::{Path, PathBuf},
};

/// Atomically move a stopped profile's old main home into the instance tree.
/// The caller holds main's root-managed lifecycle lock. Return whether there
/// was an old home to move, so an ordinary `nk` invocation stays quiet.
pub fn migrate_legacy_main_home(profile: &Profile) -> Result<bool> {
    if nix::unistd::geteuid().as_raw() != profile.host_uid()? {
        return Err("instance storage must be managed as its host owner".into());
    }

    let state_path = Path::new(profile.get("state")?);
    fs::create_dir_all(state_path)?;
    let state_path = fs::canonicalize(state_path)?;
    let state = File::open(&state_path)?;
    let legacy = match open_directory(&state, Path::new("home")) {
        Ok(home) => home,
        Err(error)
            if error.downcast_ref::<rustix::io::Errno>() == Some(&rustix::io::Errno::NOENT) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(format!("cannot inspect legacy main home: {error}").into()),
    };

    ensure_directory_beneath(&state_path, Path::new("instances/main"))?;
    let destination = open_directory(&state, Path::new("instances/main"))?;
    match statat(&destination, "home", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => {
            return Err(format!(
                "both old main home {} and new main home {} exist; refusing to merge or overwrite them",
                state_path.join("home").display(),
                state_path.join("instances/main/home").display()
            )
            .into());
        }
        Err(rustix::io::Errno::NOENT) => (),
        Err(error) => return Err(error.into()),
    }

    verify_entry(&state, "home", &legacy)?;
    renameat(&state, "home", &destination, "home")?;
    Ok(true)
}

pub struct SavedInstance {
    pub path: PathBuf,
    parent: OwnedFd,
    root: OwnedFd,
    name: String,
}

impl SavedInstance {
    pub fn open(profile: &Profile, instance: &str) -> Result<Self> {
        if !instance.starts_with("n-") || !crate::config::valid_instance(instance) {
            return Err("only named persistent instances can be deleted; ephemeral homes disappear on stop, and main belongs to its profile".into());
        }
        if nix::unistd::geteuid().as_raw() != profile.host_uid()? {
            return Err("instance storage must be managed as its host owner".into());
        }
        // The configured state directory may itself be a deliberate host
        // symlink. Resolve that anchor once; never follow links underneath it.
        let state_path = fs::canonicalize(profile.get("state")?)?;
        let state = File::open(&state_path)?;
        let parent = open_directory(&state, Path::new("instances"))?;
        let root = open_directory(&parent, Path::new(instance))?;
        Ok(Self {
            path: state_path.join("instances").join(instance),
            parent,
            root,
            name: instance.into(),
        })
    }

    pub fn remove(&self) -> Result<()> {
        self.remove_with_privileges(false)
    }

    /// Landlock rules for removing this instance: listing and removing
    /// entries beneath its parent, which also holds the profile's other
    /// saved instances, and nothing else.
    pub fn removal_rules(&self) -> Result<crate::landlock::Rules> {
        Ok(crate::landlock::Rules {
            remove: vec![self.parent.try_clone()?],
            scope_signals: true,
            ..Default::default()
        })
    }

    pub fn remove_privileged(&self, owner: u32) -> Result<()> {
        if !nix::unistd::geteuid().is_root() {
            return Err("privileged instance deletion requires root".into());
        }
        if fstat(&self.root)?.st_uid != owner {
            return Err("instance root does not belong to the authenticated owner".into());
        }
        self.remove_with_privileges(true)
    }

    fn remove_with_privileges(&self, privileged: bool) -> Result<()> {
        verify_entry(&self.parent, self.name.as_str(), &self.root)?;
        // Discover existing mount boundaries before deleting any files.
        // The removal pass repeats the checks, since the tree can change.
        visit(&self.root, false, 0, privileged)?;
        visit(&self.root, true, 0, privileged)?;
        verify_entry(&self.parent, self.name.as_str(), &self.root)?;
        unlinkat(&self.parent, self.name.as_str(), AtFlags::REMOVEDIR)?;
        Ok(())
    }
}

fn open_directory(parent: impl AsFd, path: &Path) -> Result<OwnedFd> {
    Ok(openat2(
        parent,
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )?)
}

fn verify_entry(parent: impl AsFd, name: impl rustix::path::Arg, opened: impl AsFd) -> Result<()> {
    let current = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let expected = fstat(opened)?;
    if current.st_dev != expected.st_dev || current.st_ino != expected.st_ino {
        return Err("instance contents changed during deletion; refusing to continue".into());
    }
    Ok(())
}

fn visit(directory: impl AsFd, remove: bool, depth: usize, privileged: bool) -> Result<()> {
    if depth > 256 {
        return Err("instance directory nesting exceeds the deletion limit".into());
    }
    for entry in Dir::read_from(&directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        visit_entry(&directory, name, remove, depth, privileged)?;
    }
    Ok(())
}

fn visit_entry(
    directory: impl AsFd,
    name: &CStr,
    remove: bool,
    depth: usize,
    privileged: bool,
) -> Result<()> {
    // O_PATH|O_NOFOLLOW opens a symlink itself. NO_XDEV rejects bind mounts too,
    // including mounts whose st_dev matches the enclosing filesystem.
    let entry = openat2(
        &directory,
        name,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV,
    )
    .map_err(|error| {
        format!("cannot safely traverse {name:?} (mount points are refused): {error}")
    })?;
    let metadata = fstat(&entry)?;
    let is_directory = FileType::from_raw_mode(metadata.st_mode) == FileType::Directory;
    if is_directory {
        if !privileged {
            make_directory_removable(&entry, metadata.st_uid, metadata.st_mode)?;
        }
        let child = open_directory(&entry, Path::new("."))?;
        visit(&child, remove, depth + 1, privileged)?;
    }
    if remove {
        verify_entry(&directory, name, &entry)?;
        unlinkat(
            &directory,
            name,
            if is_directory {
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            },
        )?;
    }
    Ok(())
}

fn make_directory_removable(directory: &OwnedFd, owner: u32, mode: u32) -> Result<()> {
    let required = Mode::RWXU.bits();
    if mode & required == required {
        return Ok(());
    }
    if owner != nix::unistd::geteuid().as_raw() {
        return Err("cannot delete a directory not accessible to the instance owner".into());
    }

    // Rootless container storage deliberately creates some overlay work
    // directories with mode 000, and read-only image layers commonly contain
    // mode 0555 directories. Pinning the inode before changing its mode keeps
    // a concurrent path replacement from redirecting chmod outside the saved
    // instance. Linux does not expose fchmodat2(AT_EMPTY_PATH) through rustix,
    // so use the kernel's procfs reference to that already-open O_PATH fd.
    let pinned = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    fs::set_permissions(
        pinned,
        fs::Permissions::from_mode((mode & 0o7777) | required),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        os::unix::fs::{FileTypeExt, symlink},
    };

    fn profile(state: &Path) -> Profile {
        Profile {
            dir: PathBuf::new(),
            values: BTreeMap::from([
                ("name".into(), "test".into()),
                ("uid".into(), nix::unistd::geteuid().to_string()),
                ("state".into(), state.to_string_lossy().into_owned()),
            ]),
            mounts: vec![],
            host_environment: vec![],
            session_rules: vec![],
            system_rules: vec![],
            pasta: vec![],
        }
    }

    #[test]
    fn deletion_is_limited_to_named_instances() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        for instance in ["main", "e-0123456789abcdef", "../outside", "n-../outside"] {
            assert!(SavedInstance::open(&profile, instance).is_err());
        }
    }

    #[test]
    fn deleting_one_home_preserves_neighbors_and_symlink_targets() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        let target = temporary.path().join("instances/n-test");
        fs::create_dir_all(target.join("home/cache")).unwrap();
        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), "outside data").unwrap();
        fs::create_dir_all(temporary.path().join("instances/n-other/home")).unwrap();
        fs::write(target.join("home/cache/output"), "disposable").unwrap();
        symlink(&outside, target.join("home/shared")).unwrap();
        SavedInstance::open(&profile, "n-test")
            .unwrap()
            .remove()
            .unwrap();
        assert!(!target.exists());
        assert_eq!(
            fs::read_to_string(outside.join("keep")).unwrap(),
            "outside data"
        );
        assert!(temporary.path().join("instances/n-other/home").exists());
    }

    #[test]
    fn deletion_works_within_its_landlock_rules() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        let target = temporary.path().join("instances/n-test");
        fs::create_dir_all(target.join("home/cache")).unwrap();
        fs::write(target.join("home/cache/output"), "disposable").unwrap();
        let outside = temporary.path().join("outside");
        fs::write(&outside, "outside data").unwrap();
        let saved = SavedInstance::open(&profile, "n-test").unwrap();
        let rules = saved.removal_rules().unwrap();
        // A fresh thread, so the test harness keeps its access.
        let enforced = std::thread::spawn(move || {
            let enforcement = crate::landlock::restrict(
                rules,
                crate::landlock::Target::Thread,
                crate::landlock::Mode::BestEffort,
                "a test",
            )
            .unwrap();
            saved.remove().unwrap();
            if enforcement != crate::landlock::Enforcement::None {
                assert!(fs::remove_file(&outside).is_err());
                assert!(fs::read(&outside).is_err());
            }
            enforcement != crate::landlock::Enforcement::None
        })
        .join()
        .unwrap();
        assert!(!target.exists());
        if !enforced {
            eprintln!("skipped the denial checks: Landlock is not enforced here");
        }
    }

    #[test]
    fn deletion_opens_owner_locked_and_read_only_directories() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        let target = temporary.path().join("instances/n-test");
        let locked = target.join("home/overlay/work/work");
        fs::create_dir_all(&locked).unwrap();
        fs::write(locked.join("private"), "container data").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let read_only = target.join("home/image-layer");
        fs::create_dir(&read_only).unwrap();
        fs::write(read_only.join("file"), "image data").unwrap();
        fs::set_permissions(&read_only, fs::Permissions::from_mode(0o555)).unwrap();

        SavedInstance::open(&profile, "n-test")
            .unwrap()
            .remove()
            .unwrap();

        assert!(!target.exists());
    }

    #[test]
    fn symlink_instance_roots_are_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        fs::create_dir(temporary.path().join("instances")).unwrap();
        symlink(temporary.path(), temporary.path().join("instances/n-test")).unwrap();
        assert!(SavedInstance::open(&profile, "n-test").is_err());
    }

    #[test]
    fn mounts_are_rejected_before_any_removal() {
        let root = File::open("/").unwrap();
        assert!(visit_entry(&root, c"proc", false, 0, false).is_err());
    }

    #[test]
    fn legacy_main_home_migration_is_atomic_and_refuses_conflicts() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        fs::create_dir(temporary.path().join("home")).unwrap();
        fs::write(temporary.path().join("home/keep"), "main data").unwrap();

        assert!(migrate_legacy_main_home(&profile).unwrap());
        assert!(!temporary.path().join("home").exists());
        assert_eq!(
            fs::read_to_string(temporary.path().join("instances/main/home/keep")).unwrap(),
            "main data"
        );
        assert!(!migrate_legacy_main_home(&profile).unwrap());

        fs::create_dir(temporary.path().join("home")).unwrap();
        fs::write(temporary.path().join("home/legacy"), "legacy").unwrap();
        assert!(migrate_legacy_main_home(&profile).is_err());
        assert_eq!(
            fs::read_to_string(temporary.path().join("home/legacy")).unwrap(),
            "legacy"
        );
        assert_eq!(
            fs::read_to_string(temporary.path().join("instances/main/home/keep")).unwrap(),
            "main data"
        );
    }

    #[test]
    fn managed_directories_stay_beneath_their_anchor() {
        let temporary = tempfile::tempdir().unwrap();
        let anchor = temporary.path().join("state");
        assert_eq!(
            ensure_directory_beneath(&anchor, Path::new("instances/n-test/volumes/cache")).unwrap(),
            fs::canonicalize(&anchor)
                .unwrap()
                .join("instances/n-test/volumes/cache")
        );
        assert!(anchor.join("instances/n-test/volumes/cache").is_dir());

        let outside = temporary.path().join("outside");
        fs::create_dir(&outside).unwrap();
        symlink(&outside, anchor.join("escape")).unwrap();
        assert!(ensure_directory_beneath(&anchor, Path::new("escape/new")).is_err());
        assert!(!outside.join("new").exists());
        assert!(ensure_directory_beneath(&anchor, Path::new("../outside/new")).is_err());
    }

    #[test]
    fn cache_tags_are_created_once_and_never_follow_links() {
        let temporary = tempfile::tempdir().unwrap();
        let anchor = temporary.path().join("state");
        let (path, directory) =
            open_directory_beneath(&anchor, Path::new("shared/volumes/store")).unwrap();
        ensure_cache_tag(&directory).unwrap();
        let tag = path.join("CACHEDIR.TAG");
        let content = fs::read_to_string(&tag).unwrap();
        assert_eq!(content, cache_directory_tag());
        assert_eq!(
            content.lines().next(),
            Some("Signature: 8a477f597d28d172789f06886806bc55")
        );
        // Changing this line would orphan the tags already written.
        assert_eq!(
            content.lines().last(),
            Some(
                "Nook-Signature: 4befd0a6b135cab17ea6facf701f95006d05f21e8ded68ed7e6358a1a923b30c"
            )
        );

        // An existing tag is kept as it is.
        fs::write(&tag, "edited").unwrap();
        ensure_cache_tag(&directory).unwrap();
        assert_eq!(fs::read_to_string(&tag).unwrap(), "edited");

        // A symlink planted in the volume is neither followed nor replaced,
        // whether its target exists or not.
        let outside = temporary.path().join("outside");
        fs::write(&outside, "host file").unwrap();
        for target in [outside.clone(), temporary.path().join("missing")] {
            fs::remove_file(&tag).unwrap();
            symlink(&target, &tag).unwrap();
            ensure_cache_tag(&directory).unwrap();
            assert!(fs::symlink_metadata(&tag).unwrap().is_symlink());
            assert_eq!(fs::read_link(&tag).unwrap(), target);
        }
        assert_eq!(fs::read_to_string(&outside).unwrap(), "host file");
        assert!(!temporary.path().join("missing").exists());
    }

    #[test]
    fn a_cache_tag_is_never_visible_before_it_is_complete() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let temporary = tempfile::tempdir().unwrap();
        let (path, directory) =
            open_directory_beneath(temporary.path(), Path::new("volume")).unwrap();
        let tag = path.join("CACHEDIR.TAG");
        let stop = AtomicBool::new(false);
        let partial = std::thread::scope(|scope| {
            let reader = scope.spawn(|| {
                let mut partial = 0;
                while !stop.load(Ordering::Relaxed) {
                    if fs::read(&tag).is_ok_and(|text| text != cache_directory_tag().as_bytes()) {
                        partial += 1;
                    }
                }
                partial
            });
            for _ in 0..500 {
                ensure_cache_tag(&directory).unwrap();
                fs::remove_file(&tag).unwrap();
            }
            stop.store(true, Ordering::Relaxed);
            reader.join().unwrap()
        });
        assert_eq!(partial, 0);

        // No temporary file stays behind, and backup tools running as another
        // user can read the tag.
        ensure_cache_tag(&directory).unwrap();
        let names: Vec<_> = fs::read_dir(&path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["CACHEDIR.TAG"]);
        assert_eq!(
            fs::metadata(&tag).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn a_cache_tag_never_replaces_one_created_meanwhile() {
        let temporary = tempfile::tempdir().unwrap();
        let (path, directory) =
            open_directory_beneath(temporary.path(), Path::new("volume")).unwrap();
        let tag = path.join("CACHEDIR.TAG");
        fs::write(path.join("other"), "other").unwrap();
        for _ in 0..500 {
            let created = std::thread::scope(|scope| {
                let other = scope.spawn(|| fs::hard_link(path.join("other"), &tag).is_ok());
                ensure_cache_tag(&directory).unwrap();
                other.join().unwrap()
            });
            if created {
                assert_eq!(fs::read_to_string(&tag).unwrap(), "other");
            }
            fs::remove_file(&tag).unwrap();
        }
    }

    #[test]
    fn only_nooks_own_cache_tag_is_removed() {
        let temporary = tempfile::tempdir().unwrap();
        let (path, directory) =
            open_directory_beneath(&temporary.path().join("state"), Path::new("volume")).unwrap();
        let tag = path.join("CACHEDIR.TAG");
        remove_cache_tag(&directory, &tag).unwrap();

        ensure_cache_tag(&directory).unwrap();
        remove_cache_tag(&directory, &tag).unwrap();
        assert!(fs::symlink_metadata(&tag).is_err());

        // Nook's tag is recognized by its two signatures, whatever the rest
        // says, up to the size limit.
        let minimal = format!("{CACHE_SIGNATURE}\n{NOOK_CACHE_SIGNATURE}\n");
        let largest = format!("{minimal:#<CACHE_TAG_LIMIT$}");
        for content in [
            minimal.clone(),
            format!("{}# a note\n", cache_directory_tag()),
            largest.clone(),
        ] {
            fs::write(&tag, &content).unwrap();
            remove_cache_tag(&directory, &tag).unwrap();
            assert!(fs::symlink_metadata(&tag).is_err(), "{content:?}");
        }

        // Without both signatures, or beyond the limit, a tag stays.
        for content in [
            String::new(),
            format!("{CACHE_SIGNATURE}\n"),
            format!("{NOOK_CACHE_SIGNATURE}\n"),
            format!("{NOOK_CACHE_SIGNATURE}\n{CACHE_SIGNATURE}\n"),
            format!("{CACHE_SIGNATURE}\n# {NOOK_CACHE_SIGNATURE}\n"),
            format!("{CACHE_SIGNATURE}\n{NOOK_CACHE_SIGNATURE}0\n"),
            format!("{largest}#"),
        ] {
            fs::write(&tag, &content).unwrap();
            remove_cache_tag(&directory, &tag).unwrap();
            assert_eq!(fs::read_to_string(&tag).unwrap(), content);
        }
        fs::remove_file(&tag).unwrap();

        // A link to a file with nook's tag is neither removed nor followed.
        let outside = temporary.path().join("outside");
        fs::write(&outside, cache_directory_tag()).unwrap();
        symlink(&outside, &tag).unwrap();
        remove_cache_tag(&directory, &tag).unwrap();
        assert!(fs::symlink_metadata(&tag).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&outside).unwrap(), cache_directory_tag());
        fs::remove_file(&tag).unwrap();

        // A FIFO of that name is kept, and opening it doesn't block the launch.
        nix::unistd::mkfifo(&tag, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let fifo = tag.clone();
        std::thread::spawn(move || sender.send(remove_cache_tag(&directory, &fifo).is_ok()));
        assert_eq!(
            receiver.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true),
            "remove_cache_tag blocked on a FIFO"
        );
        assert!(fs::symlink_metadata(&tag).unwrap().file_type().is_fifo());
    }

    #[test]
    fn anchored_paths_allow_internal_symlinks_but_reject_escapes() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("home");
        let outside = temporary.path().join("outside");
        fs::create_dir_all(root.join("state/projects")).unwrap();
        fs::create_dir(&outside).unwrap();
        symlink("state/projects", root.join("Projects")).unwrap();
        symlink(&outside, root.join("escape")).unwrap();

        assert!(open_beneath(&root, Path::new("Projects")).is_ok());
        assert!(open_beneath(&root, Path::new("escape")).is_err());
        assert!(open_beneath(&root, Path::new("../outside")).is_err());
    }

    #[test]
    #[cfg_attr(miri, ignore = "openat2 and threads racing the kernel's rename lock")]
    fn concurrent_renames_do_not_fail_parent_links_beneath_the_anchor() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("home");
        fs::create_dir_all(root.join("src/nixos")).unwrap();
        fs::create_dir(root.join("links")).unwrap();
        // Resolving `..` beneath an anchor makes the kernel check for any
        // concurrent rename or mount, anywhere, and ask for a retry.
        symlink("../src/nixos", root.join("links/nixos")).unwrap();
        let churn = temporary.path().join("churn");
        fs::write(&churn, "").unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let renamer = {
            let stop = stop.clone();
            let (from, to) = (churn.clone(), temporary.path().join("churned"));
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    fs::rename(&from, &to).unwrap();
                    fs::rename(&to, &from).unwrap();
                }
            })
        };
        let failures = (0..20_000)
            .filter(|_| open_beneath(&root, Path::new("links/nixos")).is_err())
            .count();
        stop.store(true, Ordering::Relaxed);
        renamer.join().unwrap();
        assert_eq!(failures, 0);
    }

    #[test]
    fn replacing_a_confirmed_directory_is_refused() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = profile(temporary.path());
        let target = temporary.path().join("instances/n-test");
        fs::create_dir_all(target.join("home")).unwrap();
        let saved = SavedInstance::open(&profile, "n-test").unwrap();
        let moved = temporary.path().join("moved");
        fs::rename(&target, &moved).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep"), "replacement").unwrap();
        assert!(saved.remove().is_err());
        assert!(moved.join("home").is_dir());
        assert_eq!(
            fs::read_to_string(target.join("keep")).unwrap(),
            "replacement"
        );
    }
}
