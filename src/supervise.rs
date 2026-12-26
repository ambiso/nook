use crate::{
    config::{
        Mount, MountSource, Profile, Result, safe_mount, valid_instance, valid_invocation_id,
    },
    device_rules::{Access, Rules},
    directory_completion, host_paths,
};
use std::{
    env,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io::{self, IsTerminal, Read},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
            net::{UnixDatagram, UnixStream},
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use nix::{
    errno::Errno,
    fcntl::{AtFlags, FcntlArg, FdFlag, OFlag, fcntl, openat},
    sys::{
        signal::{Signal, kill},
        stat::{Mode, SFlag, mkdirat, mknod},
    },
    unistd::{
        AccessFlags, Gid, Pid, Uid, chown, faccessat, geteuid, initgroups, setegid, seteuid,
        setgroups,
    },
};
use std::{os::fd::AsFd, sync::Arc};

const SUPERVISOR_CONTRACT: &str = "2";

fn frontend_executable() -> Result<PathBuf> {
    let current = env::current_exe()?;
    let name = current.file_name().and_then(|name| name.to_str());
    let binary = if name == Some(".nook-root-wrapped") {
        ".nk-wrapped"
    } else {
        "nk"
    };
    Ok(current
        .parent()
        .ok_or("privileged helper has no parent directory")?
        .join(binary))
}

fn check_supervisor_executable(profile: &Profile) -> Result<()> {
    if profile.get("supervisorContract")? != SUPERVISOR_CONTRACT {
        return Err(
            "unsupported sandbox supervisor contract; stop and restart the instance".into(),
        );
    }
    let declared = profile.immutable_store_path("supervisorExecutable")?;
    let current = fs::canonicalize(env::current_exe()?)?;
    if declared != current {
        return Err("profile belongs to a different sandbox supervisor executable".into());
    }
    Ok(())
}

// Credential changes are confined to the single-threaded supervisor. Socket
// forwarding runs in a separate unprivileged process, so another thread can
// never perform filesystem operations while these credentials are changed.
fn as_user<T>(profile: &Profile, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    let name = CString::new(profile.get("username")?)?;
    initgroups(&name, Gid::from_raw(profile.host_gid()?))?;
    setegid(Gid::from_raw(profile.host_gid()?))?;
    seteuid(Uid::from_raw(profile.host_uid()?))?;
    let result = operation();
    seteuid(Uid::from_raw(0))?;
    setegid(Gid::from_raw(0))?;
    setgroups(&[])?;
    result
}

fn instance_lock(profile: &Profile, instance: &str) -> Result<File> {
    if !geteuid().is_root() {
        return Err("instance lifecycle locking requires the privileged helper".into());
    }
    profile.machine(instance)?;
    // uid_range_at treats non-hidden entries in its state directory as numeric
    // reservations. Keep lifecycle locks in that allocator's hidden namespace.
    let directory = Path::new("/var/lib/sandbox/uid-ranges/.instance-locks")
        .join(profile.owner_key()?)
        .join(profile.get("name")?);
    instance_lock_at(&directory, instance, 0)
}

fn instance_lock_at(directory: &Path, instance: &str, expected_owner: u32) -> Result<File> {
    fs::create_dir_all(directory)?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.is_dir()
        || metadata.uid() != expected_owner
        || metadata.permissions().mode() & 0o022 != 0
    {
        return Err("instance lock directory must be root-owned and not writable by users".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(OFlag::O_NOFOLLOW.bits())
        .open(directory.join(instance))?;
    file.try_lock().map_err(|error| {
        io::Error::other(format!(
            "instance is busy starting, running, or being deleted: {error}"
        ))
    })?;
    Ok(file)
}
// A new, empty, read-only file at `path`. systemd creates the runtime
// directory anew for every start, so anything already there, a symlink
// included, is refused (O_CREAT | O_EXCL) rather than reused.
fn empty_file(path: &Path) -> Result<()> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(path)?;
    Ok(())
}

fn pin(profile: &Profile, path: &Path, writable: bool) -> Result<File> {
    as_user(profile, || {
        // Pin the inode with the owner's credentials before any privileged
        // mount. No later mount follows a user-controlled source symlink.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_PATH.bits())
            .open(path)?;
        let access = if writable {
            AccessFlags::R_OK | AccessFlags::W_OK
        } else {
            AccessFlags::R_OK
        };
        faccessat(
            &file,
            "",
            access,
            AtFlags::AT_EMPTY_PATH | AtFlags::AT_EACCESS,
        )?;
        Ok(file)
    })
}
fn pin_mount_source(profile: &Profile, source: &MountSource, writable: bool) -> Result<File> {
    as_user(profile, || {
        let file = match source {
            MountSource::Path(path) => OpenOptions::new()
                .read(true)
                .custom_flags(OFlag::O_PATH.bits())
                .open(path)?,
            MountSource::HostHome(path) => {
                crate::storage::open_beneath(Path::new(profile.get("hostHome")?), Path::new(path))?
            }
            MountSource::ProfilePath(_) | MountSource::InstancePath(_) => {
                return Err("managed mount source was not resolved for an instance".into());
            }
        };
        let access = if writable {
            AccessFlags::R_OK | AccessFlags::W_OK
        } else {
            AccessFlags::R_OK
        };
        faccessat(
            &file,
            "",
            access,
            AtFlags::AT_EMPTY_PATH | AtFlags::AT_EACCESS,
        )?;
        Ok(file)
    })
}
fn own(path: &Path, uid: u32, gid: u32) -> Result<()> {
    chown(path, Some(Uid::from_raw(uid)), Some(Gid::from_raw(gid)))?;
    Ok(())
}
// A child must receive the pinned descriptor, rather than resolving the
// original path after the owner has had an opportunity to replace it.
fn inherit(fd: impl AsFd) -> Result<()> {
    fcntl(fd, FcntlArg::F_SETFD(FdFlag::empty()))?;
    Ok(())
}
fn command_ok(c: &mut Command) -> Result<()> {
    if c.status()?.success() {
        Ok(())
    } else {
        Err(format!("command failed: {c:?}").into())
    }
}
struct Helpers {
    children: Vec<Child>,
    latches: Vec<UnixStream>,
    cleanup: Vec<(u32, u32, PathBuf)>,
}
impl Drop for Helpers {
    fn drop(&mut self) {
        self.latches.clear();
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        for (uid, gid, path) in &self.cleanup {
            // These paths live in the owner's runtime directory. Clean them
            // with that owner's credentials, never with host root privileges.
            let _ = Command::new("setpriv")
                .args([
                    "--reuid",
                    &uid.to_string(),
                    "--regid",
                    &gid.to_string(),
                    "--clear-groups",
                    "--",
                    "rm",
                    "-rf",
                    "--",
                ])
                .arg(path)
                .status();
        }
    }
}

/// Profile flag: show the host's os-release to the guest, as nspawn does.
const HOST_OS_RELEASE_FLAG: &str = "hostOsRelease";

// Compare parsed launch-time inputs, including devices and hotplug patterns.
// Guest system/activation, entry commands and environment switch in place.
// The explicit contract and supervisor executable force a restart whenever the
// implementation changes unless a future migration deliberately says otherwise.
// Host credentials/name are checked separately by check_running_identity.
// Runtime Wayland sockets and allocated subordinate IDs belong to this lifetime.
fn supervisor_identity(profile: &Profile) -> Result<String> {
    let mut supervisor_identity = String::new();
    let append = |identity: &mut String, key: &str, value: &str| {
        use std::fmt::Write;
        let _ = writeln!(identity, "{key}\t{}\t{}", value.len(), value);
    };
    let mount_value = profile
        .mounts
        .iter()
        .map(|mount| format!("{}\0{}\0{}\0", mount.mode, mount.source, mount.target))
        .collect::<String>();
    append(&mut supervisor_identity, "mounts", &mount_value);
    append(
        &mut supervisor_identity,
        "session-rules",
        &profile.session_rules.join("\n"),
    );
    append(
        &mut supervisor_identity,
        "system-rules",
        &profile.system_rules.join("\n"),
    );
    append(&mut supervisor_identity, "pasta", &profile.pasta.join("\n"));
    for key in [
        "hostname",
        "home",
        "uid",
        "gid",
        "portalAppId",
        "state",
        "persistent",
        "network",
        "audio",
        "nix",
        "hostSessionBus",
        "portals",
        "inheritAppearance",
        "extraSystemCalls",
        "supervisorContract",
        "supervisorExecutable",
    ] {
        append(&mut supervisor_identity, key, profile.get(key)?);
    }
    // The completion share is mounted only at start. A profile from before
    // the option has it off.
    append(
        &mut supervisor_identity,
        directory_completion::PROFILE_FLAG,
        if profile.flag(directory_completion::PROFILE_FLAG) {
            "1"
        } else {
            "0"
        },
    );
    // Set up only at start. A profile from before the option hides it.
    append(
        &mut supervisor_identity,
        HOST_OS_RELEASE_FLAG,
        if profile.flag(HOST_OS_RELEASE_FLAG) {
            "1"
        } else {
            "0"
        },
    );
    append(
        &mut supervisor_identity,
        "resourceLimits",
        profile
            .values
            .get("resourceLimits")
            .map_or("", String::as_str),
    );
    if let Some(rules) = profile.values.get("deviceRules") {
        append(&mut supervisor_identity, "deviceRules", rules);
    }
    Ok(supervisor_identity)
}

fn reload_restart_reason(running: &Profile, requested: &Profile) -> Result<Option<String>> {
    if !requested.values.contains_key("activation") || !requested.values.contains_key("system") {
        return Err("the installed profile generation does not support in-place reloads".into());
    }
    if !running.values.contains_key("activation") || !running.values.contains_key("system") {
        return Ok(Some(
            "the running profile predates live reload support".into(),
        ));
    }
    let requested_identity = supervisor_identity(requested)?;
    let running_identity = match supervisor_identity(running) {
        Ok(identity) => identity,
        Err(error) => {
            return Ok(Some(format!(
                "the running profile has an older supervisor contract ({error})"
            )));
        }
    };
    Ok((requested_identity != running_identity)
        .then(|| "the sandbox supervisor contract changed".into()))
}

fn restart_required(instance: &str, reason: impl std::fmt::Display) -> Result<i32> {
    eprintln!("nook-root: reload skipped for {instance}: restart required: {reason}");
    Ok(0)
}

#[cfg(test)]
mod reload_tests {
    use super::{MountSource, Profile, reload_restart_reason, supervisor_identity};
    use crate::directory_completion;
    use std::{fs, path::Path};

    fn write_profile(root: &Path) -> Profile {
        fs::write(
            root.join("mounts"),
            "rw\t/source\t/target\ndevice\t/dev/dri\t/dev/dri\ndevice-pattern\t/dev/hidraw*\t/dev/hidraw*\n",
        )
        .unwrap();
        for name in ["session-rules", "system-rules", "pasta"] {
            fs::write(root.join(name), "").unwrap();
        }
        fs::write(root.join("environment"), "").unwrap();
        fs::write(root.join("host-environment"), "").unwrap();
        fs::write(
            root.join("profile"),
            concat!(
                "name\tdev\n",
                "username\tuser\n",
                "uid\t1000\n",
                "gid\t100\n",
                "home\t/home/user\n",
                "portalAppId\teu.example.dev\n",
                "hostname\tdev\n",
                "state\t/state\n",
                "persistent\t1\n",
                "network\t1\n",
                "audio\t1\n",
                "nix\t1\n",
                "hostSessionBus\t1\n",
                "portals\t0\n",
                "inheritAppearance\t0\n",
                "extraSystemCalls\tperf_event_open\n",
                "directoryCompletion\t1\n",
                "hostOsRelease\t1\n",
                "supervisorContract\t1\n",
                "supervisorExecutable\t/nix/store/test-nook/bin/.nook-root-wrapped\n",
            ),
        )
        .unwrap();
        Profile::load(root).unwrap()
    }

    #[test]
    fn device_rule_mounts_require_a_matching_policy_and_track_changes() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        write_profile(dir);
        fs::write(dir.join("mounts"), "device-rule\t/dev/input\t/dev/input\n").unwrap();
        assert!(Profile::load(dir).is_err());
        let manifest = fs::read_to_string(dir.join("profile")).unwrap();
        let policy = r#"[{"subsystem":"input","access":"read","properties":{}}]"#;
        fs::write(
            dir.join("profile"),
            format!("{manifest}deviceRules\t{policy}\n"),
        )
        .unwrap();
        let mut profile = Profile::load(dir).unwrap();
        let identity = supervisor_identity(&profile).unwrap();
        profile
            .values
            .insert("deviceRules".into(), policy.replace("read", "read-write"));
        assert_ne!(identity, supervisor_identity(&profile).unwrap());
        fs::write(
            dir.join("mounts"),
            "device-rule\t/dev/bus/usb\t/dev/bus/usb\n",
        )
        .unwrap();
        assert!(Profile::load(dir).is_err());
    }

    #[test]
    fn supervisor_identity_includes_every_device_mount_kind() {
        let root = tempfile::tempdir().unwrap();
        let profile = write_profile(root.path());
        let identity = supervisor_identity(&profile).unwrap();
        assert!(
            identity.contains("device-pattern")
                && identity.contains("device\0host:/dev/dri\0/dev/dri\0")
                && identity.contains("rw\0host:/source\0/target\0")
        );
    }

    #[test]
    fn supervisor_identity_covers_launch_inputs_and_frames_values() {
        let root = tempfile::tempdir().unwrap();
        let profile = write_profile(root.path());
        let identity = supervisor_identity(&profile).unwrap();
        for key in profile
            .values
            .keys()
            .filter(|key| !["name", "username"].contains(&key.as_str()))
        {
            let mut changed = profile.clone();
            changed.values.insert(key.clone(), "changed".into());
            assert_ne!(identity, supervisor_identity(&changed).unwrap(), "{key}");
        }
        for index in 0..profile.mounts.len() {
            let mut changed = profile.clone();
            changed.mounts[index].source = MountSource::Path("/changed".into());
            assert_ne!(identity, supervisor_identity(&changed).unwrap());
        }
        let mut first = profile.clone();
        first
            .values
            .insert("hostname".into(), "x\nstate\t6\t/state".into());
        let mut second = profile.clone();
        second.values.insert("hostname".into(), "x".into());
        second
            .values
            .insert("state".into(), "/state\nstate\t6\t/state".into());
        assert_ne!(
            supervisor_identity(&first).unwrap(),
            supervisor_identity(&second).unwrap()
        );
    }

    #[test]
    fn incompatible_running_generations_request_a_restart_without_failing_reload() {
        let root = tempfile::tempdir().unwrap();
        let mut requested = write_profile(root.path());
        requested
            .values
            .insert("activation".into(), "/nix/store/new-activation".into());
        requested
            .values
            .insert("system".into(), "/nix/store/new-system".into());

        let mut legacy = requested.clone();
        legacy.values.remove("activation");
        legacy.values.remove("system");
        assert!(
            reload_restart_reason(&legacy, &requested)
                .unwrap()
                .unwrap()
                .contains("predates live reload")
        );

        let mut older_contract = requested.clone();
        older_contract.values.remove("supervisorContract");
        assert!(
            reload_restart_reason(&older_contract, &requested)
                .unwrap()
                .unwrap()
                .contains("older supervisor contract")
        );

        let mut changed = requested.clone();
        changed.values.insert("network".into(), "0".into());
        assert_eq!(
            reload_restart_reason(&changed, &requested)
                .unwrap()
                .as_deref(),
            Some("the sandbox supervisor contract changed")
        );
        assert!(
            reload_restart_reason(&requested, &requested)
                .unwrap()
                .is_none()
        );

        requested.values.remove("activation");
        assert!(reload_restart_reason(&changed, &requested).is_err());
    }

    /// The completion share is mounted only at start, so turning completion
    /// on or off needs a restart. A profile without the flag has it off.
    #[test]
    fn turning_directory_completion_on_or_off_needs_a_restart() {
        let root = tempfile::tempdir().unwrap();
        let mut on = write_profile(root.path());
        on.values
            .insert("activation".into(), "/nix/store/activation".into());
        on.values
            .insert("system".into(), "/nix/store/system".into());
        let mut off = on.clone();
        off.values
            .insert(directory_completion::PROFILE_FLAG.into(), "0".into());
        let mut absent = on.clone();
        absent.values.remove(directory_completion::PROFILE_FLAG);

        for (running, requested) in [(&off, &on), (&on, &off), (&absent, &on)] {
            assert!(reload_restart_reason(running, requested).unwrap().is_some());
        }
        assert!(reload_restart_reason(&absent, &off).unwrap().is_none());
        assert!(reload_restart_reason(&off, &absent).unwrap().is_none());
    }
}

fn print_command_output(output: &std::process::Output, action: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let mut message = format!("{action} failed with status {}", output.status);
    if !output.stdout.is_empty() {
        message.push('\n');
        message.push_str(&String::from_utf8_lossy(&output.stdout));
    }
    if !output.stderr.is_empty() {
        message.push('\n');
        message.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    Err(message.into())
}

fn clear_completed_reload_failure(runtime: &Path, pinned: &Path) -> Result<()> {
    let marker = runtime.join("reload-failed");
    match fs::read(&marker) {
        Ok(target) if target == pinned.as_os_str().as_encoded_bytes() => {
            fs::remove_file(marker)?;
            Ok(())
        }
        Ok(_) => Err(
            "a different generation failed to reload; stop and restart the instance before entering"
                .into(),
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn user_command(profile: &Profile, exe: &str) -> Result<Command> {
    let mut c = Command::new("setpriv");
    c.args([
        "--reuid",
        &profile.host_uid()?.to_string(),
        "--regid",
        &profile.host_gid()?.to_string(),
        "--init-groups",
        "--",
        exe,
    ]);
    Ok(c)
}
fn proxy(
    profile: &Profile,
    directory: &Path,
    system: bool,
    helpers: &mut Helpers,
    portal_metadata: Option<(&Path, &Path)>,
    rules_override: Option<&[String]>,
) -> Result<PathBuf> {
    let socket = directory.join(if system { "system-bus" } else { "session-bus" });
    // A previous lifetime can only leave a stale socket in this user-owned
    // runtime directory. The service never follows it as a bind source.
    as_user(profile, || {
        if socket.symlink_metadata().is_ok() {
            fs::remove_file(&socket)?;
        }
        Ok(())
    })?;
    let (mut reader, writer) = UnixStream::pair()?;
    inherit(&writer)?;
    let mut cmd = user_command(
        profile,
        if portal_metadata.is_some() {
            "bwrap"
        } else {
            "xdg-dbus-proxy"
        },
    )?;
    let info_file = if let Some((metadata, info)) = portal_metadata {
        let file = as_user(profile, || Ok(File::create(info)?))?;
        inherit(&file)?;
        // Only the portal proxy advertises sandbox metadata. Actual GUI
        // processes keep their upstream Wayland/desktop identity for GNOME.
        // Only /nix/store has the same contents in host and guest. Mount the
        // proxy's sockets under private names: exposing host /home, /tmp or
        // /run at their usual paths makes the portal wrongly skip document
        // export for files that the guest cannot actually reach.
        cmd.args(["--ro-bind", "/nix/store", "/nix/store", "--ro-bind"])
            .arg(format!("/run/user/{}/bus", profile.host_uid()?))
            .arg("/host-bus")
            .arg("--bind")
            .arg(directory)
            .arg("/proxy")
            .arg("--ro-bind")
            .arg(metadata)
            .arg("/.flatpak-info")
            .arg("--info-fd")
            .arg(file.as_raw_fd().to_string())
            .arg("--")
            .arg("xdg-dbus-proxy");
        Some(file)
    } else {
        None
    };
    let upstream = if portal_metadata.is_some() {
        "unix:path=/host-bus".into()
    } else if system {
        "unix:path=/run/dbus/system_bus_socket".into()
    } else {
        format!("unix:path=/run/user/{}/bus", profile.host_uid()?)
    };
    cmd.arg(upstream)
        .arg(if portal_metadata.is_some() {
            Path::new("/proxy/session-bus")
        } else {
            &socket
        })
        .arg("--filter")
        .arg(format!("--fd={}", writer.as_raw_fd()));
    cmd.args(rules_override.unwrap_or(if system {
        &profile.system_rules
    } else {
        &profile.session_rules
    }));
    helpers.children.push(cmd.spawn()?);
    drop(info_file);
    drop(writer);
    reader.set_read_timeout(Some(Duration::from_secs(10)))?;
    reader.read_exact(&mut [0])?;
    helpers.latches.push(reader);
    Ok(socket)
}

fn prepare_portals(
    profile: &Profile,
    instance: &str,
    runtime: &Path,
    uid_offset: u32,
    helpers: &mut Helpers,
) -> Result<(PathBuf, PathBuf)> {
    let machine = profile.machine(instance)?;
    let app_id = format!(
        "{}.{}",
        profile.get("portalAppId")?,
        instance.replace('-', "_")
    );
    let metadata_directory = PathBuf::from(format!(
        "/run/user/{}/.flatpak/{machine}",
        profile.host_uid()?
    ));
    let metadata = metadata_directory.join("info");
    as_user(profile, || {
        fs::create_dir_all(&metadata_directory)?;
        fs::write(
            &metadata,
            format!(
                "[Application]\nname={app_id}\n[Instance]\ninstance-id={machine}\n[Context]\nshared={}\n",
                if profile.flag("network") {
                    "network;"
                } else {
                    ""
                }
            ),
        )?;
        Ok(())
    })?;
    helpers.cleanup.push((
        profile.host_uid()?,
        profile.host_gid()?,
        metadata_directory.clone(),
    ));

    let user_runtime = profile.runtime(instance)?;
    let socket = proxy(
        profile,
        &user_runtime,
        false,
        helpers,
        Some((&metadata, &metadata_directory.join("bwrapinfo.json"))),
        None,
    )?;

    let mut query = user_command(
        profile,
        frontend_executable()?
            .to_str()
            .ok_or("invalid executable")?,
    )?;
    let output = query
        .arg("--document-mountpoint")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path=/run/user/{}/bus", profile.host_uid()?),
        )
        .env(
            "XDG_RUNTIME_DIR",
            format!("/run/user/{}", profile.host_uid()?),
        )
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "document portal startup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let source = PathBuf::from(String::from_utf8(output.stdout)?.trim())
        .join("by-app")
        .join(app_id);
    let destination = runtime.join("documents");
    fs::create_dir_all(&destination)?;
    let fuse = OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")?;
    inherit(&fuse)?;
    // FUSE portal mounts normally accept only the host owner's credentials
    // and cannot be assumed to support ID-mapped mounts. Bindfs reads only
    // this instance's granted-document view as that owner, while presenting
    // the shifted guest UID. The root supervisor supplies the mount/FD, so no
    // host-wide user_allow_other setting or extra setuid helper is needed.
    let options = format!(
        "fd={},rootmode=40700,user_id={},group_id={},allow_other,default_permissions",
        fuse.as_raw_fd(),
        profile.host_uid()?,
        profile.host_gid()?
    );
    nix::mount::mount(
        Some("sandbox-documents"),
        &destination,
        Some("fuse.bindfs"),
        nix::mount::MsFlags::MS_NOSUID | nix::mount::MsFlags::MS_NODEV,
        Some(options.as_str()),
    )?;
    let mut bindfs = user_command(profile, "bindfs")?;
    bindfs
        .args([
            "-f",
            &format!("--force-user={}", uid_offset + profile.guest_uid()?),
            &format!("--force-group={}", uid_offset + profile.guest_gid()?),
            "--chown-deny",
            "--chmod-deny",
            "--direct-io",
            "-o",
            "attr_timeout=0,entry_timeout=0,negative_timeout=0",
        ])
        .arg(source)
        .arg(format!("/dev/fd/{}", fuse.as_raw_fd()));
    helpers.children.push(bindfs.spawn()?);
    // Closing our copy also makes a failed daemon startup abort the mount,
    // rather than leaving the readiness stat waiting on an unserved FUSE FD.
    drop(fuse);
    fs::metadata(&destination)?;
    Ok((socket, destination))
}
// mount(8)'s triples describe the on-disk ID, the ID visible to nspawn,
// and the range length. Host and guest owners need not have the same number.
fn owner_id_mappings(owner: u32, guest: u32, offset: u32) -> Result<[(u32, u32, u32); 3]> {
    if owner == 0 || guest == 0 || guest >= 100000 || (offset..offset + 262144).contains(&owner) {
        return Err("owner IDs conflict with the instance's subordinate range".into());
    }
    Ok([
        (owner, offset + guest, 1),
        (offset, offset, guest),
        (offset + guest + 1, offset + guest + 1, 262144 - guest - 1),
    ])
}

// The arguments for systemd-nspawn. Add its mounts only with bind() and
// tmpfs(), never as raw arguments: they also record each mount's guest
// path, so mount_targets lists every mount nspawn makes from them. nspawn
// splits these options at ':', and every path in them is fixed or refused
// with ':' by safe_mount.
#[derive(Default)]
struct NspawnArguments {
    arguments: Vec<String>,
    mount_targets: Vec<String>,
}

impl NspawnArguments {
    fn push(&mut self, argument: impl Into<String>) {
        self.arguments.push(argument.into());
    }

    fn extend(&mut self, arguments: impl IntoIterator<Item = String>) {
        self.arguments.extend(arguments);
    }

    // `--bind=SOURCE:TARGET:OPTIONS` or `--bind-ro=SOURCE:TARGET:OPTIONS`.
    fn bind(&mut self, mode: BindMode, source: &str, target: &str, options: &str) {
        let flag = match mode {
            BindMode::ReadWrite => "--bind",
            BindMode::ReadOnly => "--bind-ro",
        };
        self.push(format!("{flag}={source}:{target}:{options}"));
        self.mount_targets.push(target.into());
    }

    // `--tmpfs=PATH:OPTIONS`.
    fn tmpfs(&mut self, path: &str, options: &str) {
        self.push(format!("--tmpfs={path}:{options}"));
        self.mount_targets.push(path.into());
    }
}

// How nspawn binds a staged mount: `--bind` or `--bind-ro`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindMode {
    ReadWrite,
    ReadOnly,
}

// The bind for a profile mount's mode. Device nodes are bound read-write.
// device-pattern and device-rule mounts are staged as a "device" clone,
// never bound themselves, so they are refused here.
impl std::str::FromStr for BindMode {
    type Err = String;

    fn from_str(mode: &str) -> std::result::Result<Self, Self::Err> {
        match mode {
            "rw" | "device" => Ok(Self::ReadWrite),
            "ro" => Ok(Self::ReadOnly),
            _ => Err(format!("mount mode {mode:?} cannot be bound by nspawn")),
        }
    }
}

fn stage_mount(
    profile: &Profile,
    root: &Path,
    stage: &Path,
    index: usize,
    bind: &Mount,
    nspawn_arguments: &mut NspawnArguments,
    uid_offset: u32,
) -> Result<()> {
    let mode: BindMode = bind.mode.parse()?;
    safe_mount("/checked-source", &bind.target)?;
    let file = pin_mount_source(profile, &bind.source, bind.mode == "rw")?;
    let canonical = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    safe_mount(&canonical.to_string_lossy(), &bind.target)?;
    let directory = file.metadata()?.is_dir();
    let destination = root.join(bind.target.trim_start_matches('/'));
    if directory {
        fs::create_dir_all(&destination)?;
    } else {
        fs::create_dir_all(destination.parent().ok_or("missing parent")?)?;
        File::create(&destination)?;
    }
    own(&destination, profile.host_uid()?, profile.host_gid()?)?;
    let pinned = stage.join(index.to_string());
    if directory {
        fs::create_dir_all(&pinned)?;
    } else {
        File::create(&pinned)?;
    }
    inherit(&file)?;
    let mut mount = Command::new("mount");
    mount.arg("--bind");
    if bind.mode == "device" || file.metadata()?.uid() == profile.host_uid()? {
        // Expose the host owner's IDs as the guest owner, and preserve this
        // instance's disjoint high IDs for guest root, system services and
        // Podman. All other low host IDs, especially host root, stay unmapped.
        // Split the high range around the owner to avoid overlapping mappings.
        for (option, owner, guest) in [
            ("--map-users", profile.host_uid()?, profile.guest_uid()?),
            ("--map-groups", profile.host_gid()?, profile.guest_gid()?),
        ] {
            for (disk, mapped, count) in owner_id_mappings(owner, guest, uid_offset)? {
                mount.arg(format!("{option}={disk}:{mapped}:{count}"));
            }
        }
    }
    command_ok(
        mount
            .arg(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .arg(&pinned),
    )?;
    if bind.mode == "device" {
        // /run is normally nodev. The private staging mount inherits that
        // flag, which would make a correctly owned GPU/USB node fail on open.
        // Clear it only on the mount containing these checked device clones.
        command_ok(
            Command::new("mount")
                .args(["-o", "remount,bind,dev"])
                .arg(&pinned),
        )?;
    }
    let pinned = pinned
        .to_str()
        .ok_or_else(|| format!("{} is not UTF-8", pinned.display()))?;
    nspawn_arguments.bind(mode, pinned, &bind.target, "noidmap");
    Ok(())
}

// Create a mountpoint without following guest-controlled symlinks out of the
// selected parent mount. Directory FDs also keep concurrent path replacements
// from redirecting later components. The caller runs with the owner's IDs.
fn create_mountpoint_beneath(
    root: &File,
    relative: &Path,
    directory: bool,
    create: bool,
) -> Result<()> {
    let components: Vec<_> = relative.components().collect();
    let mut parent = root.try_clone()?;
    for (index, component) in components.iter().enumerate() {
        let std::path::Component::Normal(name) = component else {
            return Err("nested mountpoints must stay beneath their parent".into());
        };
        let is_directory = index + 1 < components.len() || directory;
        let flags = OFlag::O_PATH
            | OFlag::O_CLOEXEC
            | OFlag::O_NOFOLLOW
            | if is_directory {
                OFlag::O_DIRECTORY
            } else {
                OFlag::empty()
            };
        let descriptor = match openat(&parent, *name, flags, Mode::empty()) {
            Ok(descriptor) => descriptor,
            Err(Errno::ENOENT) if !create => {
                return Err("nested mountpoint is absent beneath a read-only source".into());
            }
            Err(Errno::ENOENT) => {
                let created = if is_directory {
                    mkdirat(&parent, *name, Mode::S_IRWXU)
                } else {
                    openat(
                        &parent,
                        *name,
                        OFlag::O_CREAT
                            | OFlag::O_EXCL
                            | OFlag::O_WRONLY
                            | OFlag::O_CLOEXEC
                            | OFlag::O_NOFOLLOW,
                        Mode::S_IRUSR | Mode::S_IWUSR,
                    )
                    .map(drop)
                };
                // Reopen with no-follow flags even when another process won
                // the creation race; never trust an existing symlink.
                match created {
                    Ok(()) | Err(Errno::EEXIST) => (),
                    Err(error) => return Err(error.into()),
                }
                openat(&parent, *name, flags, Mode::empty())?
            }
            Err(error) => return Err(error.into()),
        };
        let file = File::from(descriptor);
        let metadata = file.metadata()?;
        if metadata.file_type().is_symlink() || (!is_directory && metadata.is_dir()) {
            return Err("nested mountpoint has an incompatible type or is a symlink".into());
        }
        parent = file;
    }
    Ok(())
}

fn prepare_nested_mountpoints(profile: &Profile, mounts: &[Mount]) -> Result<()> {
    for child in mounts
        .iter()
        .filter(|mount| matches!(mount.mode.as_str(), "ro" | "rw"))
    {
        let target = Path::new(&child.target);
        // An outer bind hides mountpoints created in the temporary image.
        // Prepare each nested target in its nearest containing bind source
        // instead. In particular, a new bind beneath a persistent home
        // must exist in that home before nspawn overlays it on the image.
        let parent = mounts
            .iter()
            .filter(|parent| {
                matches!(parent.mode.as_str(), "ro" | "rw")
                    && target != Path::new(&parent.target)
                    && target.starts_with(&parent.target)
            })
            .max_by_key(|parent| Path::new(&parent.target).components().count());
        let Some(parent) = parent else { continue };
        let relative = target.strip_prefix(&parent.target)?;
        let writable = parent.mode == "rw";
        let root = pin_mount_source(profile, &parent.source, writable)?;
        if !root.metadata()?.is_dir() {
            return Err(
                format!("parent mount source is not a directory: {}", parent.source).into(),
            );
        }
        let directory = pin_mount_source(profile, &child.source, false)?
            .metadata()?
            .is_dir();
        as_user(profile, || {
            create_mountpoint_beneath(&root, relative, directory, writable).map_err(|error| {
                format!(
                    "cannot prepare nested mountpoint {} beneath {}: {error}",
                    child.target, parent.source
                )
            })?;
            Ok(())
        })?;
    }
    Ok(())
}

fn resolve_managed_mounts(
    profile: &Profile,
    instance: &str,
    runtime: &Path,
    persistent_home: Option<&Path>,
    mounts: &[Mount],
) -> Result<Vec<Mount>> {
    let state = Path::new(profile.get("state")?);
    mounts
        .iter()
        .map(|mount| {
            let source = match &mount.source {
                MountSource::Path(path) => MountSource::Path(path.clone()),
                MountSource::HostHome(path) => MountSource::HostHome(path.clone()),
                MountSource::ProfilePath(relative) => {
                    let path = as_user(profile, || {
                        crate::storage::ensure_directory_beneath(
                            state,
                            &Path::new("shared").join(relative),
                        )
                    })?;
                    MountSource::Path(path.to_string_lossy().into_owned())
                }
                MountSource::InstancePath(relative) => {
                    let path = if persistent_home.is_some() {
                        // Main and named instances have the same storage model.
                        // Keeping the instance name in the path also makes the
                        // lifecycle boundary apparent during manual inspection.
                        let instance_root = Path::new("instances").join(instance);
                        as_user(profile, || {
                            crate::storage::ensure_directory_beneath(
                                state,
                                &instance_root.join(relative),
                            )
                        })?
                    } else {
                        // RuntimeDirectory is root-owned so unprivileged clients
                        // cannot replace the anchor before the supervisor opens it.
                        // The volume itself belongs to the sandbox owner and is
                        // removed together with the instance runtime directory.
                        let anchor = runtime.join("volumes");
                        fs::create_dir_all(&anchor)?;
                        own(&anchor, profile.host_uid()?, profile.host_gid()?)?;
                        as_user(profile, || {
                            crate::storage::ensure_directory_beneath(&anchor, Path::new(relative))
                        })?
                    };
                    MountSource::Path(path.to_string_lossy().into_owned())
                }
            };
            Ok(Mount {
                mode: mount.mode.clone(),
                source,
                target: mount.target.clone(),
            })
        })
        .collect()
}

fn validate_and_order_mounts(mounts: &mut [Mount]) -> Result<()> {
    let mut targets = std::collections::BTreeSet::new();
    for mount in mounts.iter() {
        if !targets.insert(mount.target.as_str()) {
            return Err(format!("duplicate mount target: {}", mount.target).into());
        }
    }
    mounts.sort_by(|left, right| {
        Path::new(&left.target)
            .components()
            .count()
            .cmp(&Path::new(&right.target).components().count())
            .then_with(|| left.target.cmp(&right.target))
    });
    Ok(())
}
fn clone_devices(
    profile: &Profile,
    source: &Path,
    destination: &Path,
    depth: usize,
    rules: Option<&Rules>,
) -> Result<()> {
    if depth > 5 {
        return Err("device directory nesting exceeds limit".into());
    }
    let meta = fs::symlink_metadata(source)?;
    if meta.is_dir() {
        fs::create_dir_all(destination)?;
        // Keep directory entries root-owned: the owner can use the cloned
        // nodes, but must never replace a path that the root refresher chowns.
        for entry in fs::read_dir(source)? {
            let e = entry?;
            let target = destination.join(e.file_name());
            if clone_devices(profile, &e.path(), &target, depth + 1, rules).is_err() {
                remove_device_clone(&target)?;
            }
        }
        for entry in fs::read_dir(destination)? {
            let entry = entry?;
            if fs::symlink_metadata(source.join(entry.file_name())).is_err() {
                remove_device_clone(&entry.path())?;
            }
        }
    } else if meta.file_type().is_char_device() {
        let access = match rules {
            Some(rules) => rules
                .access(source, meta.rdev())
                .ok_or("device not selected")?,
            None => Access::ReadWrite,
        };
        let file = pin(profile, source, access == Access::ReadWrite)?;
        let actual = file.metadata()?;
        if !actual.file_type().is_char_device()
            || actual.dev() != meta.dev()
            || actual.ino() != meta.ino()
        {
            return Err("device changed while selecting it".into());
        }
        if fs::symlink_metadata(destination).is_ok_and(|meta| meta.rdev() != actual.rdev()) {
            remove_device_clone(destination)?;
        }
        if !destination.exists() {
            mknod(destination, SFlag::S_IFCHR, Mode::empty(), actual.rdev())?;
        }
        // A guest-owned 0400 node could be chmod'ed back to 0600. Host root
        // is unmapped in the guest; only the owner's group gets read access.
        let (uid, mode) = match access {
            Access::Read => (0, 0o040),
            Access::ReadWrite => (profile.host_uid()?, 0o600),
        };
        own(destination, uid, profile.host_gid()?)?;
        fs::set_permissions(destination, fs::Permissions::from_mode(mode))?;
    } else {
        return Err("only character devices and device directories can be forwarded".into());
    }
    Ok(())
}

fn remove_device_clone(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            // A guest may retain a nested node through an open descriptor or
            // bind mount. Revoke each inode before removing its directory.
            for entry in fs::read_dir(path)? {
                remove_device_clone(&entry?.path())?;
            }
            fs::remove_dir(path)?;
        }
        Ok(metadata) => {
            if metadata.file_type().is_char_device() {
                fs::set_permissions(path, fs::Permissions::from_mode(0o000))?;
                own(path, 0, 0)?;
            }
            fs::remove_file(path)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

struct DeviceSource {
    source: PathBuf,
    destination: PathBuf,
    pattern: bool,
    rules: Option<Rules>,
}

impl DeviceSource {
    fn revoke(&self) -> Result<()> {
        if fs::symlink_metadata(&self.destination)?
            .file_type()
            .is_char_device()
        {
            // The node's inode can still be bind-mounted in the guest. Remove
            // its access before unlinking the staged path.
            fs::set_permissions(&self.destination, fs::Permissions::from_mode(0o000))?;
            own(&self.destination, 0, 0)?;
        } else {
            // Keep the mounted directory itself so hotplug can recover.
            for entry in fs::read_dir(&self.destination)? {
                remove_device_clone(&entry?.path())?;
            }
        }
        Ok(())
    }

    fn refresh(&self, profile: &Profile) -> Result<()> {
        if !self.pattern {
            if clone_devices(
                profile,
                &self.source,
                &self.destination,
                0,
                self.rules.as_ref(),
            )
            .is_err()
            {
                self.revoke()?;
            }
            return Ok(());
        }
        // This directory was staged and mounted before the guest started.
        // Recreating it here would hide an unexpected loss of that mount.
        fs::read_dir(&self.destination)?;
        let pattern = self.source.to_str().ok_or("invalid device pattern")?;
        let mut permitted = std::collections::HashSet::new();
        for source in glob::glob(pattern)? {
            let source = match source {
                Ok(source) => source,
                Err(error) if error.error().kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            let metadata = match fs::symlink_metadata(&source) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if !metadata.file_type().is_char_device() {
                continue;
            }
            let name = source.file_name().ok_or("device has no filename")?;
            let target = self.destination.join(name);
            if clone_devices(profile, &source, &target, 0, self.rules.as_ref()).is_ok() {
                permitted.insert(name.to_owned());
            }
        }
        // Revoke stale nodes as well as adding new ones. Otherwise a device
        // removed, renumbered, or made inaccessible on the host stays usable.
        for entry in fs::read_dir(&self.destination)? {
            let entry = entry?;
            if !permitted.contains(&entry.file_name()) {
                remove_device_clone(&entry.path())?;
            }
        }
        Ok(())
    }
}
struct Allocation {
    uid_offset: u32,
    _lock: File,
    transient: bool,
    path: PathBuf,
    alias: PathBuf,
}
impl Drop for Allocation {
    fn drop(&mut self) {
        if self.transient {
            let _ = fs::remove_file(&self.alias);
            let _ = fs::remove_file(&self.path);
        }
    }
}
fn uid_range(machine: &str, legacy_machine: &str, transient: bool) -> Result<Allocation> {
    uid_range_at(
        Path::new("/var/lib/sandbox/uid-ranges"),
        machine,
        legacy_machine,
        transient,
    )
}

fn uid_range_at(
    directory: &Path,
    machine: &str,
    legacy_machine: &str,
    transient: bool,
) -> Result<Allocation> {
    fs::create_dir_all(directory)?;
    let allocator = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(".lock"))?;
    allocator.lock()?;
    // Keep the numeric reservation's contents and lock inode compatible with
    // older Nook versions, including after a NixOS rollback. A separate hidden
    // record gives the new username-based identity a stable reference to it.
    // Older allocators read this record as an unrelated string and ignore it.
    let alias = directory.join(format!(".owner-{machine}"));
    let lock_range = |uid_offset: u32| -> Result<Allocation> {
        if !(0x40000000..0xc0000000).contains(&uid_offset) || !uid_offset.is_multiple_of(262144) {
            return Err("invalid subordinate-range reservation".into());
        }
        let path = directory.join(uid_offset.to_string());
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        file.try_lock()?;
        Ok(Allocation {
            uid_offset,
            _lock: file,
            transient,
            path,
            alias: alias.clone(),
        })
    };
    match fs::read_to_string(&alias) {
        Ok(offset) => return lock_range(offset.parse()?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    let publish_alias = |offset: u32| -> Result<()> {
        use std::io::Write;
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        write!(temporary, "{offset}")?;
        temporary.as_file().sync_all()?;
        temporary.persist(&alias)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    };
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let reservation = fs::read_to_string(entry.path())?;
        if reservation == machine || reservation == legacy_machine {
            let uid_offset = entry.file_name().to_string_lossy().parse()?;
            let allocation = lock_range(uid_offset)?;
            publish_alias(uid_offset)?;
            return Ok(allocation);
        }
    }
    let hash = machine
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32));
    for n in 0..8192u32 {
        let uid_offset = 0x40000000 + ((hash.wrapping_add(n)) % 8192) * 262144;
        let path = directory.join(uid_offset.to_string());
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.try_lock()?;
                file.write_all(legacy_machine.as_bytes())?;
                file.sync_all()?;
                publish_alias(uid_offset)?;
                return Ok(Allocation {
                    uid_offset,
                    _lock: file,
                    transient,
                    path,
                    alias,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err("no sandbox UID ranges available".into())
}
// Always use a private network namespace, even for offline profiles: abstract
// Unix sockets (including X11) live in the network namespace. Its owning user
// namespace lets pasta configure it after dropping host root privileges.
fn netns(profile: &Profile, helpers: &mut Helpers) -> Result<PathBuf> {
    let original = fs::metadata("/proc/self/ns/net")?.ino();
    let mut c = user_command(profile, "unshare")?;
    c.args([
        "--user",
        "--map-root-user",
        "--net",
        "--",
        "/bin/sh",
        "-ec",
        "ip link set lo up; exec sleep infinity",
    ]);
    let mut child = c.spawn()?;
    let path = PathBuf::from(format!("/proc/{}/ns/net", child.id()));
    for _ in 0..200 {
        if child.try_wait()?.is_some() {
            return Err("network namespace setup failed".into());
        }
        if fs::metadata(&path).is_ok_and(|s| s.ino() != original) {
            helpers.children.push(child);
            return Ok(path);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("network namespace setup timed out".into())
}
fn notify_ready() -> Result<()> {
    use std::os::linux::net::SocketAddrExt;
    let name = std::env::var("NOTIFY_SOCKET")?;
    let socket = UnixDatagram::unbound()?;
    if let Some(abstract_name) = name.strip_prefix('@') {
        let address = std::os::unix::net::SocketAddr::from_abstract_name(abstract_name.as_bytes())?;
        socket.send_to_addr(b"READY=1", &address)?;
    } else {
        socket.send_to(b"READY=1", name)?;
    }
    Ok(())
}

fn received_ready(socket: &UnixDatagram) -> Result<bool> {
    let mut message = [0; 4096];
    match socket.recv(&mut message) {
        Ok(length) => Ok(message[..length]
            .split(|byte| *byte == b'\n')
            .any(|field| field == b"READY=1")),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub fn serve(profile: &Profile, instance: &str) -> Result<i32> {
    if !geteuid().is_root() {
        return Err("the nspawn supervisor runs only through its installed system service".into());
    }
    let canonical = fs::canonicalize(&profile.dir)?;
    if !canonical.starts_with("/nix/store/") {
        return Err("system services require an immutable Nix store profile".into());
    }
    check_supervisor_executable(profile)?;
    // Persistent homes can change while stopped: named homes may be deleted,
    // and main may need its one-time layout migration. Keep the owner-side
    // lifecycle lock until this supervisor exits so those operations cannot
    // overlap startup or a running instance.
    let _storage_lock = if instance == "main" || instance.starts_with("n-") {
        Some(instance_lock(profile, instance)?)
    } else {
        None
    };
    let legacy_machine = profile.machine(instance)?;
    let runtime = if std::env::var_os("NOOK_LEGACY_RUNTIME").is_some() {
        PathBuf::from(format!("/run/{legacy_machine}"))
    } else {
        profile.declared_runtime(instance)?
    };
    if !runtime.is_dir() {
        return Err("missing systemd RuntimeDirectory".into());
    }
    if instance == "main" && profile.flag("persistent") {
        let old_home = Path::new(profile.get("state")?).join("home");
        match fs::symlink_metadata(&old_home) {
            Ok(_) => {
                return Err(format!(
                    "old main home {} still exists; stop the sandbox and retry nk, or resolve a conflicting instances/main/home manually",
                    old_home.display()
                )
                .into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    let persistent_home = profile.persistent_home(instance)?;
    let reservation_key = format!(
        "nook-{}-{}-{instance}",
        profile.owner_key()?,
        profile.get("name")?
    );
    let allocation = uid_range(&reservation_key, &legacy_machine, persistent_home.is_none())?;
    let uid_offset = allocation.uid_offset;
    let invocation = env::var("INVOCATION_ID")?;
    if !valid_invocation_id(&invocation) {
        return Err("invalid systemd invocation ID for the sandbox supervisor".into());
    }
    let machine = format!("nook-{invocation}");
    let boot = runtime.join(&machine);
    fs::create_dir(&boot)?;
    fs::write(boot.join("host-identity"), profile.host_identity()?)?;
    // A running instance may outlive the host generation that declared it.
    // Keep its complete guest/profile closure alive until systemd removes the
    // runtime directory, including when the supervisor is forcibly killed.
    command_ok(
        Command::new("nix-store")
            .arg("--add-root")
            .arg(boot.join("profile-root"))
            .args(["--indirect", "--realise"])
            .arg(&canonical)
            .stdout(Stdio::null()),
    )?;
    symlink(
        Path::new(&machine).join("profile-root"),
        runtime.join("profile-root"),
    )?;
    // Some guest directories must be owned by the host owner before ID
    // mapping. Hide their ancestors from host processes during preparation,
    // otherwise the owner could race root's target creation with symlinks.
    let image_directory = runtime.join("image");
    fs::create_dir_all(&image_directory)?;
    fs::set_permissions(&image_directory, fs::Permissions::from_mode(0o700))?;
    let root = image_directory.join("root");
    let stage = runtime.join("mounts");
    fs::create_dir_all(&stage)?;
    command_ok(
        Command::new("cp")
            .args(["-a", "--no-preserve=ownership"])
            .arg(profile.dir.join("root"))
            .arg(&root),
    )?;
    if profile.get("uid")? == "host" {
        // NixOS keeps the UID of an existing account when its declarative UID
        // is null. Seed only this fresh, root-owned image: the host account's
        // ID was resolved from the account database, and no persistent home or
        // host passwd file is changed.
        let username = profile.get("username")?;
        if username
            .bytes()
            .any(|byte| matches!(byte, b':' | b'\n' | b'\r'))
        {
            return Err("invalid sandbox username for passwd entry".into());
        }
        fs::write(
            root.join("etc/passwd"),
            format!(
                "{username}:x:{}:{}::/var/empty:/bin/sh\n",
                profile.host_uid()?,
                profile.guest_gid()?
            ),
        )?;
    }
    // The fresh tree belongs to root; the application's home belongs to its
    // container user before nspawn applies its private user namespace mapping.
    let home = root.join(profile.get("home")?.trim_start_matches('/'));
    fs::create_dir_all(&home)?;
    own(&home, profile.guest_uid()?, profile.guest_gid()?)?;
    let user_runtime = profile.runtime(instance)?;
    let wayland = as_user(profile, || {
        Ok(fs::read_to_string(user_runtime.join("wayland"))?)
    })?;
    if !wayland.is_empty()
        && (!wayland
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)))
    {
        return Err("invalid Wayland socket name".into());
    }
    let mut helpers = Helpers {
        children: vec![],
        latches: vec![],
        cleanup: vec![],
    };
    let mut nspawn_arguments = NspawnArguments::default();
    nspawn_arguments.extend([
        "--quiet".into(),
        "--keep-unit".into(),
        "--register=yes".into(),
        "--settings=no".into(),
        "--link-journal=no".into(),
        "--notify-ready=yes".into(),
        "--kill-signal=SIGRTMIN+3".into(),
        format!("--machine={machine}"),
        format!("--hostname={}", profile.hostname(instance)?),
        format!("--directory={}", root.display()),
        format!("--private-users={uid_offset}:262144"),
        "--private-users-ownership=map".into(),
    ]);
    nspawn_arguments.bind(BindMode::ReadOnly, "/nix/store", "/nix/store", "noidmap");
    nspawn_arguments.tmpfs("/tmp", "mode=1777");
    nspawn_arguments.extend([
        // The guest NixOS closure declares the host's IANA timezone. Keep its
        // identifiable /etc/localtime symlink instead of replacing it with an
        // anonymous copy, which Steam reports as Etc/Unknown.
        "--timezone=off".into(),
        "--resolv-conf=off".into(),
    ]);
    if !profile.flag(HOST_OS_RELEASE_FLAG) {
        // nspawn copies the host's os-release ID, VERSION_ID, BUILD_ID and
        // VARIANT_ID into the environment of the guest's PID 1, and has no
        // option to leave them out. A later --setenv wins, so these empty
        // values keep the host's distribution and build from the guest.
        for name in [
            "container_host_id",
            "container_host_version_id",
            "container_host_build_id",
            "container_host_variant_id",
        ] {
            nspawn_arguments.push(format!("--setenv={name}="));
        }
        // nspawn also binds the host's os-release to /run/host/os-release. It
        // makes that mount before the --bind-ro ones, so an empty file bound
        // to the same path covers it; the mounts are locked in the guest's
        // user namespace, so the guest can't unmount the empty file.
        let os_release = image_directory.join("os-release");
        empty_file(&os_release)?;
        let os_release = os_release
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", os_release.display()))?;
        nspawn_arguments.bind(
            BindMode::ReadOnly,
            os_release,
            "/run/host/os-release",
            "noidmap",
        );
    }
    let namespace = netns(profile, &mut helpers)?;
    nspawn_arguments.push(format!("--network-namespace-path={}", namespace.display()));
    let mut system_call_filter = profile.get("extraSystemCalls")?.to_owned();
    if profile
        .values
        .get("resourceLimits")
        .is_some_and(|limits| limits.lines().any(|limit| limit.starts_with("MEMLOCK=")))
    {
        // nspawn's default allowlist rejects these syscalls with EPERM. A
        // useful limit therefore has to permit the syscall group as well; the
        // configured rlimit still bounds how much memory may be locked.
        if !system_call_filter.is_empty() {
            system_call_filter.push(' ');
        }
        system_call_filter.push_str("@memlock");
    }
    if !system_call_filter.is_empty() {
        // nspawn always starts from its container allowlist. A positive filter
        // adds narrowly selected calls without replacing that baseline.
        nspawn_arguments.push(format!("--system-call-filter={system_call_filter}"));
    }
    if profile.flag("network") {
        // pasta configures a dedicated netns and drops host root privileges.
        let mut pasta = Command::new("pasta");
        pasta
            .args([
                "--foreground",
                "--config-net",
                "--runas",
                profile.get("username")?,
                "--userns",
            ])
            .arg(
                namespace
                    .parent()
                    .ok_or("missing namespace parent")?
                    .join("user"),
            )
            .arg("--netns")
            .arg(&namespace)
            .args(&profile.pasta);
        helpers.children.push(pasta.spawn()?);
    }
    let mut mounts = resolve_managed_mounts(
        profile,
        instance,
        &runtime,
        persistent_home.as_deref(),
        &profile.mounts,
    )
    .map_err(|error| format!("cannot resolve managed mounts: {error}"))?;
    if !wayland.is_empty() {
        mounts.push(Mount {
            mode: "ro".into(),
            source: MountSource::Path(format!("/run/user/{}/{wayland}", profile.host_uid()?)),
            target: "/run/host/wayland".into(),
        });
    }
    for (flag, source, target) in [
        (
            "audio",
            format!("/run/user/{}/pipewire-0", profile.host_uid()?),
            "/run/host/pipewire".into(),
        ),
        (
            "audio",
            format!("/run/user/{}/pulse/native", profile.host_uid()?),
            "/run/host/pulse".into(),
        ),
    ] {
        if profile.flag(flag) && Path::new(&source).exists() {
            mounts.push(Mount {
                mode: "rw".into(),
                source: MountSource::Path(source),
                target,
            });
        }
    }
    if profile.flag("portals") {
        let (socket, documents) =
            prepare_portals(profile, instance, &runtime, uid_offset, &mut helpers)?;
        mounts.push(Mount {
            mode: "rw".into(),
            source: MountSource::Path(socket.to_string_lossy().into()),
            target: "/run/host/portal-bus".into(),
        });
        // This mount is prepared privately by root and already presents the
        // guest's shifted IDs. It must not be mapped a second time.
        let documents = documents
            .to_str()
            .ok_or_else(|| format!("{} is not UTF-8", documents.display()))?;
        nspawn_arguments.bind(BindMode::ReadWrite, documents, "/run/host/doc", "noidmap");
        if profile.flag("hostSessionBus") {
            mounts.push(Mount {
                mode: "rw".into(),
                source: MountSource::Path(socket.to_string_lossy().into()),
                target: "/run/host/session-bus".into(),
            });
        }
    }
    // The selector never completes in an ephemeral instance (it has no saved
    // entry directory), so it gets no share; without it, the guest's socket
    // unit fails its ConditionPathIsDirectory and never listens.
    if profile.flag(directory_completion::PROFILE_FLAG) && !instance.starts_with("e-") {
        // The guest's completion socket unit listens in this directory, and
        // the selector connects from the host (`directory_completion::connect`,
        // which never follows a link the guest puts here). The guest owns it,
        // as it owns its home: anything it leaves here stays, and nothing
        // here may stop the start. Only a socket from an earlier run must go,
        // or the guest cannot listen again; removing a link removes the link
        // itself. Whatever cannot be removed (a directory the guest put in
        // the socket's place) only breaks the guest's own completion.
        let directory = user_runtime.join(directory_completion::HOST_DIRECTORY);
        as_user(profile, || {
            fs::create_dir_all(&directory)?;
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
            let _ = fs::remove_file(directory.join(directory_completion::SOCKET));
            Ok(())
        })?;
        mounts.push(Mount {
            mode: "rw".into(),
            source: MountSource::Path(directory.to_string_lossy().into()),
            target: "/run/host/directory-completion".into(),
        });
    }
    if profile.flag("inheritAppearance") && !profile.flag("portals") {
        // Keep this proxy separate from the optional host session bus: an
        // application-specific policy must not widen the appearance bridge.
        let directory = user_runtime.join("appearance");
        as_user(profile, || {
            fs::create_dir_all(&directory)?;
            Ok(())
        })?;
        let rules = [
            "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.*".into(),
            "--broadcast=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.SettingChanged".into(),
        ];
        let socket = proxy(profile, &directory, false, &mut helpers, None, Some(&rules))?;
        mounts.push(Mount {
            mode: "rw".into(),
            source: MountSource::Path(socket.to_string_lossy().into()),
            target: "/run/host/appearance-bus".into(),
        });
    }
    for (enabled, system, target) in [
        (
            profile.flag("hostSessionBus") && !profile.flag("portals"),
            false,
            "/run/host/session-bus",
        ),
        (
            !profile.system_rules.is_empty(),
            true,
            "/run/host/system-bus",
        ),
    ] {
        if enabled {
            let socket = proxy(profile, &user_runtime, system, &mut helpers, None, None)?;
            mounts.push(Mount {
                mode: "rw".into(),
                source: MountSource::Path(socket.to_string_lossy().into()),
                target: target.into(),
            });
        }
    }
    if profile.flag("nix") {
        let socket = user_runtime.join("nix-daemon");
        as_user(profile, || {
            if socket.symlink_metadata().is_ok() {
                fs::remove_file(&socket)?;
            }
            Ok(())
        })?;
        // Let Nix enforce the protocol boundary itself. The intermediary runs
        // as the owner so it can use that account's host store connection, but
        // every guest connection is explicitly untrusted even when the owner
        // appears in the host daemon's trusted-users setting.
        let mut c = user_command(profile, "systemd-socket-activate")?;
        c.arg("--listen")
            .arg(&socket)
            .arg("--")
            .arg("nix")
            .args([
                "--extra-experimental-features",
                "nix-command daemon-trust-override",
                "daemon",
                "--force-untrusted",
            ])
            .env("NIX_REMOTE", "daemon");
        helpers.children.push(c.spawn()?);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !socket.exists() {
            if Instant::now() > deadline {
                return Err("Nix daemon proxy startup timed out".into());
            }
            thread::sleep(Duration::from_millis(20));
        }
        as_user(profile, || {
            fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))?;
            Ok(())
        })?;
        mounts.push(Mount {
            mode: "rw".into(),
            source: MountSource::Path(socket.to_string_lossy().into()),
            target: "/nix/var/nix/daemon-socket/socket".into(),
        });
    }
    // The retained-build-log mount requires the daemon's log directory, which
    // Nix creates lazily on the first logged build; create it here (same
    // location and 0755 permissions nix would use) instead of failing to
    // start on fresh hosts. The mount itself stays read-only.
    if profile.flag("nixBuildLogs") && !Path::new("/nix/var/log/nix").is_dir() {
        fs::create_dir_all("/nix/var/log/nix")?;
    }

    // Host root is deliberately absent from owner-mapped bind mounts. It
    // cannot mkdir there (EOVERFLOW), so prepare targets as the host owner
    // before nspawn enters its mount setup. Do not weaken the UID mappings.
    validate_and_order_mounts(&mut mounts)?;
    prepare_nested_mountpoints(profile, &mounts)?;
    let mut devices = Vec::new();
    for (i, bind) in mounts.iter().enumerate() {
        let rules = (bind.mode == "device-rule")
            .then(|| Rules::parse(profile.get("deviceRules")?))
            .transpose()?;
        if bind.mode == "device-pattern" || (rules.is_some() && bind.target == "/dev/hidraw*") {
            let selection = DeviceSource {
                source: PathBuf::from(bind.source.path()?),
                destination: stage.join(format!("device-patterns-{i}")),
                pattern: true,
                rules,
            };
            fs::create_dir_all(&selection.destination)?;
            selection.refresh(profile)?;
            let clone = Mount {
                mode: "device".into(),
                source: MountSource::Path(selection.destination.to_string_lossy().into()),
                target: format!("/run/host/device-patterns/{i}"),
            };
            stage_mount(
                profile,
                &root,
                &stage,
                i,
                &clone,
                &mut nspawn_arguments,
                uid_offset,
            )?;
            devices.push(selection);
            continue;
        }
        if bind.mode == "device" || rules.is_some() {
            // nspawn supplies shared virtual devices with their required modes.
            // Replacing /dev/null with an owner-only clone breaks guest system
            // services running under other UIDs.
            if [
                "/dev/null",
                "/dev/zero",
                "/dev/full",
                "/dev/random",
                "/dev/urandom",
                "/dev/tty",
            ]
            .contains(&bind.source.path()?)
            {
                continue;
            }
            let deferred_directory =
                ["/dev/dri", "/dev/input", "/dev/bus/usb"].contains(&bind.source.path()?);
            if !Path::new(bind.source.path()?).exists() && !deferred_directory {
                continue;
            }
            let cloned = stage.join(format!("devices-{i}"));
            if deferred_directory {
                fs::create_dir_all(&cloned)?;
            }
            if let Err(error) = clone_devices(
                profile,
                Path::new(bind.source.path()?),
                &cloned,
                0,
                rules.as_ref(),
            ) {
                // Explicit device lists can include hardware whose ACLs are
                // unavailable in this session. Forward only accessible nodes;
                // lack of access must not prevent the whole sandbox booting.
                eprintln!("Skipping device {}: {error}", bind.source);
                if !deferred_directory {
                    continue;
                }
            }
            if !cloned.exists() {
                continue;
            }
            let mut clone = bind.clone();
            clone.mode = "device".into();
            clone.source = MountSource::Path(cloned.to_string_lossy().into());
            stage_mount(
                profile,
                &root,
                &stage,
                i,
                &clone,
                &mut nspawn_arguments,
                uid_offset,
            )?;
            devices.push(DeviceSource {
                source: PathBuf::from(bind.source.path()?),
                destination: cloned,
                pattern: false,
                rules,
            });
        } else {
            stage_mount(
                profile,
                &root,
                &stage,
                i,
                bind,
                &mut nspawn_arguments,
                uid_offset,
            )
            .map_err(|error| {
                format!(
                    "cannot stage mount {} at {}: {error}",
                    bind.source, bind.target
                )
            })?;
        }
    }
    // nspawn makes these mounts before it clones the guest into its user
    // namespace, so they are locked there and the guest can't unmount them.
    // Tell the guest's init which ones they are: a generator in the guest
    // (nix/container.nix) reads this from /proc/1/environ and leaves those
    // mounts to the namespace teardown instead of failing to unmount each
    // at stop. The system manager doesn't pass its own environment to the
    // services it starts.
    let mount_targets = nspawn_arguments.mount_targets.join(":");
    nspawn_arguments.push(format!("--setenv=NOOK_NSPAWN_MOUNTS={mount_targets}"));
    nspawn_arguments.push(profile.get("init")?);
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    // nspawn relays PID 1's boot-complete notification. Receive that privately,
    // then check the activation result once: systemd can finish booting with a
    // failed wanted service. Only the supervisor may tell the host we're ready.
    // The socket is outside the guest root, beneath a root-only directory, so
    // neither the owner nor a guest process can forge the relayed notification.
    let notification_path = image_directory.join("notify");
    let notifications = UnixDatagram::bind(&notification_path)?;
    notifications.set_nonblocking(true)?;
    fs::set_permissions(&notification_path, fs::Permissions::from_mode(0o600))?;
    let mut nspawn = Command::new("systemd-nspawn");
    nspawn
        .args(&nspawn_arguments.arguments)
        .env("NOTIFY_SOCKET", &notification_path);
    let mut child = nspawn.spawn()?;
    // sandbox-ready's own start budget covers the folded Home Manager
    // activation (five minutes); keep the supervisor bound behind it.
    let deadline = Instant::now() + Duration::from_secs(330);
    let mut ready = false;
    let mut stopping_since = None;
    let mut forced_shutdown = false;
    let mut refresh = Instant::now();
    let mut device_refresh_failed = vec![false; devices.len()];
    loop {
        if let Some(status) = child.try_wait()? {
            // A stop request may end with nspawn being killed by the forced
            // shutdown below. That is still a successful requested stop, not
            // a crashed sandbox.
            return Ok(if stopping_since.is_some() {
                0
            } else {
                status.code().unwrap_or(1)
            });
        }
        if stop.load(Ordering::Relaxed) && stopping_since.is_none() {
            let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
            stopping_since = Some(Instant::now());
        }
        // nspawn interprets the first SIGTERM as a request for an orderly
        // shutdown and a second as an immediate termination. A broken guest
        // service must not leave `nk stop` and configuration activation
        // waiting for systemd's much longer per-unit shutdown timeout.
        if stopping_since.is_some_and(|started| started.elapsed() >= Duration::from_secs(10))
            && !forced_shutdown
        {
            let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
            forced_shutdown = true;
        }
        let stopping = stopping_since.is_some();
        let timed_out = Instant::now() > deadline;
        if !ready && !stopping && (received_ready(&notifications)? || timed_out) {
            let status = Command::new("systemctl")
                .args([
                    "--machine",
                    &machine,
                    "is-active",
                    "--quiet",
                    "sandbox-ready.service",
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if status.success() {
                notify_ready()?;
                ready = true;
            } else {
                let _ = Command::new("systemctl")
                    .args([
                        "--machine",
                        &machine,
                        "status",
                        "--no-pager",
                        "--full",
                        "sandbox-ready.service",
                    ])
                    .status();
                if timed_out {
                    let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
                    return Err("container boot or Home Manager activation timed out".into());
                }
                fs::write(
                    runtime.join("activation-failed"),
                    b"Home Manager activation failed\n",
                )?;
                eprintln!(
                    "Home Manager activation failed; keeping the sandbox running for recovery"
                );
                notify_ready()?;
                ready = true;
            }
        }
        if !stopping {
            for helper in &mut helpers.children {
                if let Some(status) = helper.try_wait()? {
                    let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
                    return Err(format!("sandbox helper exited: {status}").into());
                }
            }
        }
        if refresh.elapsed() > Duration::from_secs(1) {
            for (source, failed) in devices.iter().zip(&mut device_refresh_failed) {
                match source.refresh(profile) {
                    Ok(()) if *failed => {
                        eprintln!("Device refresh recovered for {}", source.source.display());
                        *failed = false;
                    }
                    Ok(()) => (),
                    Err(error) => {
                        // A failed scan may have left previously forwarded
                        // nodes accessible. Revoke them all before retrying.
                        if let Err(revoke_error) = source.revoke() {
                            let _ = kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM);
                            return Err(format!(
                                "cannot refresh or revoke device {}: {error}; {revoke_error}",
                                source.source.display()
                            )
                            .into());
                        }
                        if !*failed {
                            eprintln!(
                                "Device refresh failed for {}: {error}; forwarded devices revoked",
                                source.source.display()
                            );
                            *failed = true;
                        }
                    }
                }
            }
            refresh = Instant::now();
        }
        thread::sleep(Duration::from_millis(if ready || stopping {
            100
        } else {
            10
        }));
    }
}

fn main_units_stopped(profile: &Profile) -> Result<bool> {
    let units = [
        profile.unit("main")?,
        format!(
            "sandbox-{}-{}@main.service",
            profile.host_uid()?,
            profile.get("name")?
        ),
    ];
    for unit in units {
        let output = Command::new(host_paths::systemctl())
            .args(["show", "--property=ActiveState", "--value", &unit])
            .output()?;
        if !output.status.success() {
            return Err(format!("cannot check whether {unit} is running").into());
        }
        if !matches!(
            String::from_utf8_lossy(&output.stdout).trim(),
            "inactive" | "failed"
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn migrate_stopped_main_home(profile: &Profile) -> Result<i32> {
    if !geteuid().is_root() {
        return Err("instance migration requires the privileged Nook helper".into());
    }
    if !profile.flag("persistent") || !main_units_stopped(profile)? {
        return Ok(0);
    }
    let canonical = fs::canonicalize(&profile.dir)?;
    if !canonical.starts_with("/nix/store/") {
        return Err("instance migration requires an immutable installed profile".into());
    }
    check_supervisor_executable(profile)?;
    // The lock also excludes a new supervisor starting between the two state
    // checks. The second check covers older numeric units without this lock.
    let _lock = instance_lock(profile, "main")?;
    if !main_units_stopped(profile)? {
        return Ok(0);
    }
    if as_user(profile, || {
        crate::storage::migrate_legacy_main_home(profile)
    })? {
        eprintln!(
            "nk: migrated {}/main to the instance home layout",
            profile.get("name")?
        );
    }
    Ok(0)
}

pub fn delete(profile: &Profile, instance: &str) -> Result<i32> {
    if !geteuid().is_root() {
        return Err("instance deletion requires the privileged Nook helper".into());
    }
    if !instance.starts_with("n-") || !valid_instance(instance) {
        return Err("only named persistent instances can be deleted".into());
    }
    let canonical = fs::canonicalize(&profile.dir)?;
    if !canonical.starts_with("/nix/store/") {
        return Err("instance deletion requires an immutable installed profile".into());
    }
    check_supervisor_executable(profile)?;

    // The supervisor holds the same root-managed lock for its whole lifetime.
    // The additional unit-state check covers supervisors from before this lock
    // moved out of the user-controlled state directory.
    let lock = instance_lock(profile, instance)?;
    let state = Command::new(host_paths::systemctl())
        .args([
            "show",
            "--property=ActiveState",
            "--value",
            &profile.unit(instance)?,
        ])
        .output()?;
    if !state.status.success() || String::from_utf8_lossy(&state.stdout).trim() != "inactive" {
        return Err("stop the instance with nk stop before deleting it".into());
    }
    let saved = as_user(profile, || {
        crate::storage::SavedInstance::open(profile, instance)
    })?;
    // The walk below is the only part that touches guest-written files.
    crate::landlock::restrict(
        saved.removal_rules()?,
        crate::landlock::Target::Process,
        crate::landlock::Mode::of(profile),
        "instance deletion",
    )?;
    saved.remove_privileged(profile.host_uid()?)?;
    drop(lock);
    Ok(0)
}

pub fn enter(
    profile: &Profile,
    instance: &str,
    command: &[String],
    start: &crate::entry_directory::Start,
    host_environment: &[String],
    expected_machine: Option<&str>,
) -> Result<i32> {
    use crate::entry_directory::{ENTRY_FALLBACK_FLAG, Start, valid_guest_path};
    let caller: u32 = env::var("PKEXEC_UID")?.parse()?;
    if caller != profile.host_uid()? {
        return Err("caller does not own this sandbox profile".into());
    }
    let registered = PathBuf::from(format!(
        "/etc/sandbox/profiles/{}/{}",
        profile.owner_key()?,
        profile.get("name")?
    ));
    let declared = fs::canonicalize(registered)?;
    if !declared.starts_with("/nix/store/") || declared != fs::canonicalize(&profile.dir)? {
        return Err("entry helper accepts only profiles installed by the host module".into());
    }
    // Authorization and the host terminal relay use today's installed profile.
    // The guest command uses its pinned generation, which can outlive a rebuild.
    let relay_mode = crate::landlock::Mode::of(profile);
    let running = profile.running_instance(instance)?;
    if expected_machine.is_some_and(|expected| running.boot_machine() != Some(expected)) {
        return Err("sandbox restarted before entry; retry the command".into());
    }
    let profile = &running.entry_profile(profile)?;
    if host_environment.iter().any(|assignment| {
        !crate::config::valid_forwarded_environment_assignment(
            assignment,
            &profile.host_environment,
        )
    }) {
        return Err("host environment variable is not allowed by the running profile".into());
    }
    let home = Path::new(profile.get("home")?);
    // Which host directories may become guest ones is decided by the
    // unprivileged client: it translates only paths inside the instance's
    // backing home, and such a working directory exists in the guest. A
    // configured directory is any guest path, which the guest user could
    // `cd` to anyway; it may be missing, so only generations whose entry
    // script falls back to the home accept one. Both cross D-Bus as strings.
    let (working_directory, entry_directory) = match start {
        Start::Home => (home, None),
        Start::Working(directory) => {
            if valid_guest_path(directory).is_none() || !directory.starts_with(home) {
                return Err(
                    "working directory must be a printable path within the sandbox's home".into(),
                );
            }
            (directory.as_path(), None)
        }
        Start::Configured(directory) => {
            let Some(text) = valid_guest_path(directory) else {
                return Err(
                    "entry directory must be absolute, printable and contain no parent traversal"
                        .into(),
                );
            };
            if directory == home {
                (home, None)
            } else if profile.flag(ENTRY_FALLBACK_FLAG) {
                (home, Some(text))
            } else {
                return Err(
                    "the running generation cannot fall back from a missing entry directory; \
                     restart the instance to enter elsewhere"
                        .into(),
                );
            }
        }
    };
    let default_shell = [profile.get("shell")?.to_owned()];
    let command = if command.is_empty() {
        &default_shell
    } else {
        command
    };
    let machine = &running.machine;
    let destination = format!("{}@{machine}", profile.get("username")?);
    // The entry client controls neither executable lookup nor this root
    // process's environment. The root-installed running profile restricts the
    // supplied assignments. systemd-run carries them to the guest command
    // without importing any other part of the host environment.
    let mut run = Command::new(host_paths::systemd_run());
    run.env_clear();
    run.args([
        "--user",
        "--machine",
        &destination,
        "--quiet",
        "--wait",
        "--collect",
        "--service-type=exec",
        "--expand-environment=no",
    ]);
    // Pass the terminal slave explicitly for interactive sessions. For a
    // noninteractive invocation, --pipe continues to pass through our stdio.
    run.arg("--pipe");
    if !host_environment.is_empty() {
        let names = host_environment
            .iter()
            .filter_map(|assignment| assignment.split_once('=').map(|(name, _)| name))
            .collect::<Vec<_>>()
            .join(":");
        // The guest entry script reloads its static NixOS/Home Manager
        // environment. Tell it exactly which already-validated values came
        // from the caller so those explicit values can be restored afterward.
        run.arg(format!("--setenv=NOOK_FORWARDED_ENVIRONMENT={names}"));
    }
    for assignment in host_environment {
        run.arg(format!("--setenv={assignment}"));
    }
    run.arg("--working-directory").arg(working_directory);
    // The entry script changes to it, or warns and stays in the home. Always
    // set, empty for none: the command inherits the guest user manager's
    // environment, so an unset name would let the guest's own value decide.
    run.arg(format!(
        "--setenv=NOOK_ENTRY_DIRECTORY={}",
        entry_directory.unwrap_or_default()
    ));
    if io::stdin().is_terminal() && io::stdout().is_terminal() {
        return crate::session_pty::run(
            run,
            machine,
            profile.guest_uid()?,
            profile.get("entry")?,
            command,
            relay_mode,
        );
    }
    run.arg("--").arg(profile.get("entry")?).args(command);
    Ok(run
        .status()
        .map_err(|error| format!("cannot invoke trusted systemd-run: {error}"))?
        .code()
        .unwrap_or(1))
}

pub fn reload(profile: &Profile, instance: &str) -> Result<i32> {
    if !geteuid().is_root() {
        return Err("the reload helper runs only through its installed system service".into());
    }
    if !valid_instance(instance) {
        return Err("invalid sandbox instance".into());
    }
    let canonical = fs::canonicalize(&profile.dir)?;
    if !canonical.starts_with("/nix/store/") {
        return Err("system services require an immutable Nix store profile".into());
    }
    check_supervisor_executable(profile)?;
    let boot = profile.running_instance(instance)?;
    let runtime = &boot.runtime;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(runtime.join("reload.lock"))?;
    lock.try_lock()?;
    // Apply the same pinned host-identity check used by entry. A host account
    // whose numeric IDs changed must restart rather than switching a lifetime
    // that was created with the previous credentials.
    let running = match boot.load_profile(profile) {
        Ok(running) => running,
        Err(error) => return restart_required(instance, error),
    };
    if let Some(reason) = reload_restart_reason(&running, profile)? {
        return restart_required(instance, reason);
    }
    if running.dir == canonical {
        // A crash after repinning but before removing the marker is safe to
        // finish. A marker naming another generation represents a partial
        // switch that this profile cannot repair and must remain fail-closed.
        clear_completed_reload_failure(runtime, &canonical)?;
        return Ok(0);
    }
    let machine = &boot.machine;
    let output = Command::new("systemctl")
        .arg("is-active")
        .arg("--quiet")
        .arg(profile.unit(instance)?)
        .output()?;
    if !output.status.success() {
        return Ok(0);
    }

    // Publish the failure state before changing either guest generation. If
    // this process fails or is killed, entry remains closed until a successful
    // retry or a full restart removes the root-owned runtime directory.
    let reload_failed = runtime.join("reload-failed");
    fs::write(&reload_failed, canonical.as_os_str().as_encoded_bytes())?;

    let new_system = profile.immutable_store_path("system")?;
    let current_system = running.immutable_store_path("system")?;
    if current_system != new_system {
        let switch = fs::canonicalize(new_system.join("bin/switch-to-configuration"))?;
        if !switch.starts_with("/nix/store/") {
            return Err(
                "guest switch executable must resolve within the immutable Nix store".into(),
            );
        }
        let output = Command::new("systemd-run")
            .arg("--machine")
            .arg(machine)
            .arg("--wait")
            .arg("--pipe")
            .arg(switch)
            .arg("switch")
            .output()?;
        print_command_output(&output, "guest NixOS switch")?;
    }

    // Home Manager activation runs inside the guest through its own
    // home-manager unit, which the switch above restarts whenever the
    // evaluated generation changes. Wait for a bounded terminal state so a
    // re-pinned profile never reopens entry while the activation is
    // unsettled, and keep the reload-failed marker on failure (fail closed).
    let home_manager_service = profile
        .values
        .get("homeManagerService")
        .map(String::as_str)
        .unwrap_or("");
    if !home_manager_service.is_empty() {
        let deadline = Instant::now() + Duration::from_secs(330);
        loop {
            let output = Command::new("systemctl")
                .args(["--machine", machine, "show", home_manager_service])
                .args(["--property=ActiveState", "--value"])
                .output()?;
            if !output.status.success() {
                return Err("cannot query the guest Home Manager service".into());
            }
            match String::from_utf8_lossy(&output.stdout).trim() {
                "active" | "inactive" => break,
                "failed" => return Err("Home Manager activation failed; entry stays closed".into()),
                _ if Instant::now() > deadline => {
                    return Err("Home Manager activation timed out".into());
                }
                _ => thread::sleep(Duration::from_millis(200)),
            }
        }
    }

    command_ok(
        Command::new("nix-store")
            .arg("--add-root")
            .arg(runtime.join("profile-root"))
            .args(["--indirect", "--realise"])
            .arg(&canonical)
            .stdout(Stdio::null()),
    )?;
    fs::remove_file(reload_failed)?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{
        BindMode, NspawnArguments, clear_completed_reload_failure, empty_file, instance_lock_at,
        owner_id_mappings, uid_range_at,
    };
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        path::Path,
    };

    #[test]
    fn the_empty_file_is_new_and_never_follows_a_symlink() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("os-release");
        empty_file(&path).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.len(), 0);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o444);
        // Anything already there is refused, not reused.
        assert!(empty_file(&path).is_err());
        // A symlink is refused, and its target stays as it was.
        let target = directory.path().join("target");
        fs::write(&target, "ID=nixos\n").unwrap();
        let link = directory.path().join("link");
        symlink(&target, &link).unwrap();
        assert!(empty_file(&link).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "ID=nixos\n");
        // So is a directory.
        let subdirectory = directory.path().join("directory");
        fs::create_dir(&subdirectory).unwrap();
        assert!(empty_file(&subdirectory).is_err());
    }

    #[test]
    fn lifecycle_locks_use_one_protected_inode() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path().join("locks");
        let owner = nix::unistd::geteuid().as_raw();
        let lock = instance_lock_at(&directory, "n-test", owner).unwrap();
        assert!(instance_lock_at(&directory, "n-test", owner).is_err());
        drop(lock);
        assert!(instance_lock_at(&directory, "n-test", owner).is_ok());

        let target = temporary.path().join("target");
        fs::create_dir(&target).unwrap();
        let linked = temporary.path().join("linked-locks");
        std::os::unix::fs::symlink(&target, &linked).unwrap();
        assert!(instance_lock_at(&linked, "n-test", owner).is_err());
    }

    #[test]
    fn only_the_completed_reload_generation_can_clear_its_failure_marker() {
        let runtime = tempfile::tempdir().unwrap();
        let pinned = Path::new("/nix/store/pinned-profile");
        let marker = runtime.path().join("reload-failed");

        clear_completed_reload_failure(runtime.path(), pinned).unwrap();
        fs::write(&marker, pinned.as_os_str().as_encoded_bytes()).unwrap();
        clear_completed_reload_failure(runtime.path(), pinned).unwrap();
        assert!(!marker.exists());

        fs::write(&marker, b"/nix/store/partially-applied-profile").unwrap();
        assert!(clear_completed_reload_failure(runtime.path(), pinned).is_err());
        assert!(marker.exists());
    }

    #[test]
    fn nested_mountpoint_creation_cannot_follow_symlinks() {
        use super::create_mountpoint_beneath;
        use std::{fs, os::unix::fs::symlink, path::Path};

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("existing"), "keep this content").unwrap();
        symlink(outside.path(), root.path().join("escape")).unwrap();
        symlink(outside.path().join("existing"), root.path().join("file")).unwrap();
        let directory = fs::File::open(root.path()).unwrap();

        assert!(
            create_mountpoint_beneath(&directory, Path::new("escape/new"), true, true).is_err()
        );
        assert!(create_mountpoint_beneath(&directory, Path::new("file"), false, true).is_err());
        assert!(create_mountpoint_beneath(&directory, Path::new("../new"), true, true).is_err());
        assert!(!outside.path().join("new").exists());
        assert_eq!(
            fs::read_to_string(outside.path().join("existing")).unwrap(),
            "keep this content"
        );
    }

    #[test]
    fn read_only_parent_mounts_are_not_modified_for_nested_targets() {
        use super::create_mountpoint_beneath;
        use std::{fs, path::Path};

        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("existing")).unwrap();
        let directory = fs::File::open(root.path()).unwrap();

        create_mountpoint_beneath(&directory, Path::new("existing"), true, false).unwrap();
        assert!(create_mountpoint_beneath(&directory, Path::new("missing"), true, false).is_err());
        assert!(!root.path().join("missing").exists());
    }

    #[test]
    fn nspawn_arguments_record_the_guest_side_of_binds_and_tmpfs() {
        let mut arguments = NspawnArguments::default();
        arguments.push("--quiet");
        arguments.bind(BindMode::ReadOnly, "/nix/store", "/nix/store", "noidmap");
        arguments.tmpfs("/tmp", "mode=1777");
        arguments.bind(
            BindMode::ReadWrite,
            "/run/nook/stage/0",
            "/home/alice/Projects",
            "noidmap",
        );
        arguments.push("--setenv=NOOK_X=--bind=/not:/a/mount");
        assert_eq!(
            arguments.arguments,
            [
                "--quiet",
                "--bind-ro=/nix/store:/nix/store:noidmap",
                "--tmpfs=/tmp:mode=1777",
                "--bind=/run/nook/stage/0:/home/alice/Projects:noidmap",
                "--setenv=NOOK_X=--bind=/not:/a/mount",
            ]
        );
        assert_eq!(
            arguments.mount_targets,
            ["/nix/store", "/tmp", "/home/alice/Projects"]
        );
        assert!(NspawnArguments::default().mount_targets.is_empty());
    }

    #[test]
    fn mount_modes_parse_into_the_bind_nspawn_makes() {
        assert_eq!("ro".parse(), Ok(BindMode::ReadOnly));
        assert_eq!("rw".parse(), Ok(BindMode::ReadWrite));
        assert_eq!("device".parse(), Ok(BindMode::ReadWrite));
        for mode in ["device-pattern", "device-rule", "", "RO", "ro "] {
            assert_eq!(
                mode.parse::<BindMode>(),
                Err(format!("mount mode {mode:?} cannot be bound by nspawn"))
            );
        }
    }

    #[test]
    fn owner_mapping_translates_different_ids_and_preserves_podman_ids() {
        let offset = 0x40000000;
        for (owner, guest) in [(4242, 1000), (4343, 100), (123456, 2345)] {
            let mappings = owner_id_mappings(owner, guest, offset).unwrap();
            let translate = |id| {
                mappings.iter().find_map(|&(disk, mapped, count)| {
                    (disk..disk + count)
                        .contains(&id)
                        .then(|| mapped + id - disk)
                })
            };
            assert_eq!(translate(owner), Some(offset + guest));
            assert_eq!(translate(0), None);
            assert_eq!(translate(owner + 1), None);
            assert_eq!(translate(offset), Some(offset));
            assert_eq!(translate(offset + guest), None);
            assert_eq!(translate(offset + 100000), Some(offset + 100000));
        }
        assert!(owner_id_mappings(0, 1000, offset).is_err());
        assert!(owner_id_mappings(offset + 1000, 1000, offset).is_err());
    }

    #[test]
    #[cfg_attr(miri, ignore = "reservation migration uses OS file locks")]
    fn legacy_reservations_are_adopted_only_after_the_old_supervisor_exits() {
        use std::fs;
        let directory = tempfile::tempdir().unwrap();
        let legacy = "sbx-4242-dev-main";
        let stable = "nook-ualice-dev-main";
        let old = uid_range_at(directory.path(), legacy, legacy, false).unwrap();
        let offset = old.uid_offset;
        let reservation_path = directory.path().join(offset.to_string());
        use std::os::unix::fs::MetadataExt;
        let original_inode = fs::metadata(&reservation_path).unwrap().ino();
        assert!(uid_range_at(directory.path(), stable, legacy, false).is_err());
        assert_eq!(
            fs::read_to_string(directory.path().join(offset.to_string())).unwrap(),
            legacy
        );
        // Other parallel tests spawn children. Release explicitly so a child
        // between fork and exec cannot briefly retain this test's flock.
        old._lock.unlock().unwrap();
        drop(old);
        let migrated = uid_range_at(directory.path(), stable, legacy, false).unwrap();
        assert_eq!(migrated.uid_offset, offset);
        assert_eq!(
            fs::metadata(&reservation_path).unwrap().ino(),
            original_inode
        );
        assert_eq!(
            fs::read_to_string(directory.path().join(offset.to_string())).unwrap(),
            legacy
        );
        assert!(directory.path().join(format!(".owner-{stable}")).exists());
        assert!(uid_range_at(directory.path(), stable, legacy, false).is_err());
        migrated._lock.unlock().unwrap();
        drop(migrated);
        // A later change to the host UID must still find the same range.
        let restarted = uid_range_at(directory.path(), stable, "sbx-5252-dev-main", false).unwrap();
        assert_eq!(restarted.uid_offset, offset);
    }

    #[test]
    fn uid_ranges_do_not_map_host_root() {
        for hash in [0u32, 8191, 8192, u32::MAX] {
            let uid_offset = 0x40000000 + (hash % 8192) * 262144;
            assert!(uid_offset > 65535);
            assert!((uid_offset as u64) + 262144 < (u32::MAX as u64));
        }
    }
}
