# Architecture and configuration

Nook uses systemd-nspawn to boot a small NixOS system for each instance. The host
system manager owns its lifetime, networking helpers, and D-Bus proxies. The
first terminal is just a client: closing it does not shut down the instance.

## Modules and profiles

Import `nook.nixosModules.default` in a NixOS system. It includes the Home Manager
NixOS module and makes `programs.nook` available in each Home Manager user
configuration. Set `programs.nook.enable = true` and define profiles under
`programs.nook.sandboxes`.

`programs.nook.defaults` is a module applied to every profile. Profiles are typed
submodules, so imports and definitions from several files merge normally. Use
`lib.mkDefault` for defaults that individual profiles should be able to override:

```nix
programs.nook = {
  enable = true;
  defaults = { lib, ... }: {
    shell = lib.mkDefault pkgs.bashInteractive;
    audio = lib.mkDefault false;
  };
  sandboxes.dev = {
    packages = [ pkgs.git pkgs.postgresql ];
    podman = true;
    nix = true;
    hostSessionBus = false;
    homeManagerModules = [ ./development-home.nix ];
    nixosModules = [ ./development-services.nix ];
  };
};
```

The shell is a package with a main executable, such as `pkgs.fish` or
`pkgs.bashInteractive`. It is configured per profile and needs no
`extraSpecialArgs`. Guest Home Manager modules receive the profile's name as
the `profileName` argument for configuration that needs to identify its
template. Their `name` argument is Home Manager's own: the guest username.

`nook.homeManagerModules.default` is also exported for standalone Home Manager
use. It generates profiles and launchers. On a non-NixOS systemd host,
`programs.nook.hostIntegration.enable` makes activation request administrator
authorization to install the matching host units and Polkit rules. NixOS
installations should use the NixOS module, which installs each owner's profiles
by username. Host numeric IDs are resolved at launch, so NixOS may assign them
automatically during activation.

The flake exports a launcher package, app, development shell, and optional
`overlays.default`. An overlay is not required. `programs.nook.package` can
replace the launcher for a user; their host services and guest helpers use that
same package.

## Homes and configuration activation

A profile describes packages, guest modules, and host permissions. Its main,
named, and ephemeral instances reuse that description, each with a separate home:

| Instance | Home on the host | Lifetime |
| --- | --- | --- |
| Main, default | `${config.xdg.stateHome}/nook/<profile>/instances/main/home` | Survives shutdown |
| Named | `${config.xdg.stateHome}/nook/<profile>/instances/n-<name>/home` | Survives shutdown |
| Ephemeral | Beneath `/run/nook-<owner-key>-<profile>-<instance>/image/root` | Deleted at shutdown |

`persistent = false` makes the main home temporary. Explicitly named homes
always persist. Ephemeral roots and homes use the host's `/run` tmpfs, which can
spill into swap. The guest root is temporary for every instance, including main
and named ones. Persist system-service data deliberately; a database under
`/var/lib` will otherwise disappear at shutdown. User services storing data in
the home naturally follow that home's lifetime.

The default host state root follows Home Manager's `config.xdg.stateHome` at
profile evaluation time (normally `~/.local/state`). Runtime changes to
`XDG_STATE_HOME` do not relocate an already installed profile. Profiles can
override `stateDirectory` with an absolute path; relative overrides remain
home-relative for compatibility.

Home Manager is part of the guest's own NixOS configuration: the guest imports
home-manager's NixOS module, so activation runs behind the guest user manager as
`home-manager-<user>.service`, and every guest switch or boot restarts it when
the evaluated generation changed. Nook's readiness gate (`sandbox-ready`) waits
for that unit, so entry stays closed until the user environment is complete.
Use systemd services for work needed at every boot.

Home Manager keeps its normal collision protection: activation that would
replace an unmanaged file fails, and the sandbox stays running in recovery
mode with the conflicting file untouched. Resolve the file by hand, or set
`home-manager.backupFileExtension` for the profile, then stop and relaunch.

Podman image downloads normally stage compressed layers in `/var/tmp`, which is
part of the guest's temporary root. In Podman-enabled profiles, Nook's command
wrapper defaults `TMPDIR` to `~/.local/share/containers/tmp` so large pulls use
the instance home alongside its image store. An explicitly supplied `TMPDIR`
still takes precedence. For ephemeral instances both the home and image store
remain temporary by design.

Rebuilds do not restart running instances (`restartIfChanged = false`). If a
service's launch-time supervisor contract is unchanged, NixOS requests an
`ExecReload`. The narrow `nook-root` helper holds a per-instance reload lock, verifies the
installed and pinned immutable profile identities, runs the guest's new
`switch-to-configuration switch`, activates the new Home Manager generation,
and only then repins the running profile. Joins continue to use that pinned
generation. If either switch fails, the old pin remains active. Bind mounts,
devices, network and proxy setup, host access, persistent-home placement, and
other launch-time settings cannot be changed live; Nook refuses the reload and
logs `restart required`, but does not fail the host configuration switch. The
instance keeps its pinned generation until it is stopped and launched again.
Compatibility checks include ordinary binds, device paths, patterns and the
full device rule policy. Guest UID/GID, home, and portal app identity also belong to that contract;
entry commands, environment, system, and activation paths may change in place.
Restarting `systemd-machined` or removing a profile from the next configuration
does not stop an existing instance; instances run until explicitly stopped or
the host shuts down.
Profile and environment records use a versioned byte-length framing so tabs and
newlines in values cannot become additional fields. Legacy line records remain
readable for existing generations. The public `nk` CLI contains no supervisor,
reload, or privileged-entry mode. Polkit authorizes only the current `nook-root`
through a root-managed per-owner path under `/etc/sandbox/helpers`; launchers
from the preceding Home Manager generation therefore keep working while a host
switch publishes the new generation. The helper
entry subcommand verifies the caller against the current installed profile.
Its system-service subcommands reject every invocation carrying pkexec
credentials. The unprivileged portal helpers remain in `nk`. The Nix broker
uses Nix's own daemon implementation and both kinds of helper run with the
sandbox owner's credentials.

NixOS's `/etc/set-environment` and Home Manager's generated session-variable
fragment are the canonical static command environment. A systemd user
environment generator evaluates the same fragments from an empty environment
before the guest user manager starts. Entry commands evaluate them again so a
compatible live reload takes effect without restarting the manager. Values
explicitly allow-listed with `hostEnvironment` override those static values for
one command; Nook applies its required identity, path, display, and bus values
last. Static values are Nix store content and must not contain secrets.

Shell, command and GUI launches translate the host's physical current directory
when it lies within the selected instance's backing home. Symlink aliases work.
Elsewhere, an entry starts in the instance's configured entry directory
(`<state>/instances/<instance>/entry-directory`, set with `nk cwd` or the
selector), or in the guest home when none is set. `--cwd DIR` replaces both
for one entry; `--no-cwd` ignores only the configured value. Which host
directories may become guest ones is decided by `nk` alone: it translates only
paths inside the backing home, so a host `/etc` never becomes the guest's
`/etc`. A configured value is a guest path and may name any guest directory;
`nk` resolves it against the guest home on every entry. The guest decides
whether it exists.

`nk` passes the result to the privileged helper as one of two flags. Both take
an absolute path without `..` that is valid UTF-8 without control characters,
since systemd-run carries it over D-Bus as a string; `nk` warns and falls back
when a translated host directory breaks that rule. `--working-directory` is a
translated host directory: it must lie inside the guest home, exists through
the bind mount, and becomes systemd-run's working directory. `--entry-directory`
is a configured or `--cwd` directory that may be missing. Only generations
whose profile sets `entryDirectoryFallback` accept it: the helper starts the
entry in the home and passes the directory as `NOOK_ENTRY_DIRECTORY`, and the
guest entry script changes to it, or warns and stays in the home, and unsets
the variable. The helper always sets it, empty when there is none, and the
script changes to it before the guest's own environment loads, keeping it in
no shell variable: nothing the guest exports, under that name or another,
decides where an entry starts. `environment` and `hostEnvironment` refuse the
name. Older running generations ignore the
setting until restarted. This translation does not add mounts or expose
another instance's files.

Entry-directory completion is off unless a sandbox sets `directoryCompletion`,
and always off in ephemeral instances, by design: they have no saved entry
directory, so the selector never completes in them. For the main and named
instances, the helper creates `directory-completion/` in the instance's runtime
directory, removes a socket left from an earlier run (or a link in its place),
and bind-mounts it at
`/run/host/directory-completion`, where a guest user socket unit listens with
`Accept=yes`. Every instance boots the same guest system, so the unit is in
ephemeral instances too; without the mount its `ConditionPathIsDirectory`
fails and nothing listens. Nothing runs until the selector connects on the first Tab; each
connection starts `nk --directory-completion-bridge` as the guest user, with
the connection as stdin and stdout, and closing it ends the session. Questions
are guest paths, each ending in NUL. Every question gets exactly one record,
in order, so records match questions by counting. A record is a status and
NUL-terminated fields, ended by an empty field: `0` with the subdirectory
names, `1` with the reason it could not list them (without the path, which the
selector knows already), or `2` when the first byte of the next
question cancelled a listing that had not finished. The bridge logs errors and
cancellations to the guest journal.

The guest is untrusted, and it owns the shared directory, as it owns its home:
it can write there as the guest user or guest root, and what it leaves there
stays. Nothing in it stops the instance from starting: the helper removes
only a stale socket and ignores what it cannot remove, which breaks only the
guest's own completion. The selector opens
the socket with `openat2` beneath the runtime directory, refusing every
symlink, checks that it is a socket, and connects through `/proc/self/fd`,
so the guest cannot redirect it to another host socket. It accepts only the
record shape above, bounds fields, names and records, decodes text lossily,
ends the session on anything else, takes a record only for a question it has
asked, checks every count, and still filters every name. The guest also
decides when it accepts and reads, so the selector connects and writes on
threads of its own and never waits for the guest. Each attempt connects
without blocking. A missing, not yet listening or busy socket is tried again
for up to 30 s, since an instance the selector has just started may still be
booting, or until the prompt closes; an answer is given up on after 10 s. It
never retries beyond that: after any failure, only the next Tab connects
again.

Guest text is shown without control characters, Unicode format characters
(bidi overrides and isolates, zero-width characters, the byte order mark),
line or paragraph separators, or any other character Unicode marks
`Default_Ignorable_Code_Point` (Hangul fillers, variation selectors), which
shows as nothing; the data comes from the `icu_properties` crate. So guest
text cannot disguise itself; names containing
any of them are not offered, nor are names that were not UTF-8 (decoded with
U+FFFD), since no directory has them. A reason longer than 200 characters is cut and
marked `… (trimmed)`; an honest one, an I/O error's text, is far shorter. The
prompt's key line has a row of its own that no other text reaches. A guest can
still word its reason to mislead, by design: it shows as the guest's words in
the prompt's notice, and no key does anything but what the prompt offers. No
privileged helper is involved, and the mount exposes nothing else of the host
or of other instances.

## Filesystem and process isolation

Each instance has a delegated cgroup and a disjoint private UID range. Container
root maps to a high host UID, never host root. Native systemd managers own system
and user services inside the guest. Rootless Podman uses subordinate UIDs/GIDs
and native mapping helpers within this private namespace.

Instances share the host kernel. Nspawn supplies namespace, capability and
system-call isolation, but Nook does not turn it into a virtual-machine security
boundary. By default, Nook replaces nspawn's masked procfs view with a fresh
procfs inside the guest namespaces so nested Podman and bubblewrap runtimes
can mount procfs. `remountProcfs = false` keeps nspawn's view in profiles that
do not need those runtimes. Nook sets no per-instance CPU, memory, I/O or
process ceilings, so a hostile workload can exhaust host resources. Apply
host systemd limits when those properties are part of the threat model.

### Landlock for host helpers

Host helpers that handle guest data restrict themselves with Landlock once
they have opened what they need. Filesystem rules use open directory
descriptors. The desktop sync still resolves guest files beneath each
opened home with `openat2`. Landlock leaves existing descriptors usable.
The running kernel's ABI determines which new operations it can deny.

| Denied | Landlock ABI | Linux |
| --- | --- | --- |
| Other files | 1 | 5.13 |
| TCP ports | 4 | 6.7 |
| Abstract UNIX sockets | 6 | 6.12 |
| Pathname UNIX sockets | 9 | 7.1 |
| UDP ports | 10 | 7.2 |

On an older kernel, the rest stays allowed: on Linux 6.18 (ABI 7), a helper
can still use UDP and pathname UNIX sockets.

| Helper | Runs as | Keeps |
| --- | --- | --- |
| Desktop entry sync (`nk sync-desktop-entries`) | owner | Reading the exported main homes; writing `~/.local/share/applications/nook-sandbox` and `~/.local/share/nook-sandbox/icons` |
| Instance deletion (`nook-root delete`) | root | Listing and removing entries beneath the profile's `instances` directory |
| Entry terminal forwarder (`nook-root enter`) | root | Its open descriptors only; it may still signal `systemd-run` |
| Selector directory completion | owner | Its socket and channel, in the reading thread only |

The terminal relay takes its Landlock mode from the installed host profile.
The guest command still uses the running instance's pinned generation.
The selector's other threads stay unrestricted, because the selector later
starts `pkexec`. The supervisor (`nook-root serve`) is not restricted. The
non-interactive entry path relays nothing itself and is not restricted either.

`programs.nook.landlock` decides what happens when the kernel cannot enforce
a restriction. With `"best-effort"` (the default), the helper runs without it
and says so on standard error; the selector does not report it. With
`"required"`, the helper fails when the kernel enforces no Landlock at all, or
when a whole-process restriction cannot reach the helper's other threads
(that needs Linux 7.0 or later). `"required"` does not require a newer ABI:
on an older kernel, the helper runs with the denials that kernel knows, as in
the table above. Check that `/sys/kernel/security/lsm` lists `landlock`.

The Nix store is shared read-only. Mutable homes, build output, caches, and
rootless Podman storage are separate. `bindMounts` adds deliberate exceptions:

```nix
programs.nook.sandboxes.dev.bindMounts = [ {
  source = "/home/alice/Exports";
  target = "/home/alice/Exports";
  readOnly = true;
} ];
```

Every instance of that profile receives those same mounts, including ephemeral
ones. A clean home does not make an explicitly shared directory private.
Home mounts do not automatically include host child mounts. Nested targets are
prepared in the enclosing source using the owner's credentials, without
following symlinks or truncating existing files. The supervisor pins source
inodes before mounting and uses owner ID mappings rather than exposing host root.

The launcher forbids broad runtime/device mounts and host X11 sockets. Use
[`deviceRules`](../README.md#selective-device-forwarding) to select devices by
host udev metadata. Explicit `devices` and top-level `devicePatterns` grants
still work independently. New profiles with rules use a distinct mount record
so older supervisors reject them.

The supervisor checks the owner's access to the selected inode and stages a
clone with the same device number. Read-only nodes belong to unmapped host
root with read permission for the mapped group. The guest user cannot restore
write permission with chmod. The helper rescans for hotplug and permission
changes every second. Existing open handles keep the kernel's usual semantics.
These checks do not mediate individual ioctls or prevent device number reuse
between scans.

## Display, audio, and desktop integration

The selected Wayland socket is forwarded. The guest entry environment declares
`XDG_SESSION_TYPE=wayland`, which newer Electron versions use to select Ozone's
Wayland backend. Host `DISPLAY`, `XAUTHORITY`, and X11
sockets are excluded. `startX = true` starts a private
[`xwayland-satellite`](https://github.com/Supreeeme/xwayland-satellite) for
applications needing X11; guest `:0` refers to that server. Separate network
namespaces also keep host abstract X11 sockets out of reach.
Nook does not select an SSH askpass implementation. OpenSSH therefore uses its
normal guest configuration and fallback behavior.

The direct Wayland connection exposes every global that the host compositor
offers to that connection. This includes ordinary clipboard protocols: a GUI
application in a sandbox can replace the host clipboard and may read clipboard
data when the compositor grants it selection access. On compositors that expose
unrestricted screencopy, output-management, virtual-input or desktop-shell
extensions, the corresponding capture or control operations are available too.
The read-only socket bind does not restrict messages sent over the socket. Do
not treat the host display or clipboard as a secret boundary while a GUI-capable
sandbox is running; strong isolation requires compositor policy or a Wayland
protocol proxy that filters globals.

Start GUI-capable instances from a Wayland session. An instance first started
without a Wayland socket must be stopped and started from that session to gain
one. GPU and audio access default to enabled and can be disabled per profile.
Audio forwards the host PipeWire and PulseAudio sockets directly; the host media
session's policy determines whether that permits microphone capture or other
graph access. GPU forwarding exposes the host kernel driver to sandbox clients.

A `guiEntryPoint` exports a host desktop launcher and its icons. `desktopFile`
selects an upstream desktop ID when it differs from the executable's name;
`desktopNameSuffix` changes its displayed name. Upstream application IDs and
`StartupWMClass` are preserved so the desktop can associate windows with icons.
D-Bus desktop activation is disabled so launches go through Nook. Named instances
do not export additional desktop files and may be grouped together by the shell.

Launchers pass only a desktop entry ID into the guest. A guest-side launcher
resolves it through the guest's XDG data directories, so what an entry runs is
decided inside the sandbox. Entries are spawned in their own `app.slice` scope
and therefore outlive the short-lived entry command; D-Bus activatable entries
are activated on the guest's own session bus, where their services are
installed, even in profiles whose commands use the host's proxied bus.

`exportDesktopEntries` extends this to entries the guest creates at runtime.
The host user's `nk sync-desktop-entries` reads the main instance's
`~/.local/share/applications` as untrusted data: through directory descriptors
with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV)`, regular
files only, non-blocking and size-limited. Each host launcher is written from
scratch as `applications/nook-sandbox/PROFILE_NAME-HASH.desktop`. GLib turns
that path into the desktop ID `nook-sandbox-PROFILE_NAME-HASH.desktop`; profile
names cannot contain `_`, and the hash covers the guest's file name, so a
launcher can neither shadow a host application nor take over another
profile's. Its `Exec` and `TryExec` are fixed to the stable
`nk launch-desktop PROFILE --encoded-id HEX`; the guest's file name, which may
contain spaces as Steam's do, travels hex-encoded, so no quoting or field codes
apply, and must be a single path component without a leading dot. Only the
entry's name and comment (decoded, stripped of control and invisible
formatting characters, length-limited, and prefixed with the profile name so
truncation cannot hide it), registered main categories, a window class, and a
PNG icon named by the entry and found in the guest's hicolor theme are used.
The icon is decoded in-process by the pure-Rust `png` crate, within dimension and
allocation limits, and re-encoded as 8-bit RGBA with only header, image data
and end chunks, so the desktop's image loaders parse Nook's encoding rather
than guest bytes; it is stored in a host-owned directory and referenced by
absolute path. MIME and URL handler registration, actions, D-Bus activation,
working directories, terminal entries and all other keys are dropped. The
window class (`StartupWMClass`) is what lets the desktop match an exported
launcher's windows and show its icon. It is the guest's declared class, the
`steam_app_ID` of a Steam shortcut (which declares none), or the guest's file
name, which is what the desktop matches window app IDs against; a class that
any host desktop entry claims, as its desktop ID or `StartupWMClass`, is never
used, so a guest cannot have host windows shown, grouped or closed as its own.
A user path unit re-runs the sync when that directory changes, and every sync
removes launchers whose guest entries, or profiles, are gone.

Host appearance settings come through the Settings portal by default, including
live updates. This does not enable file dialogs or screen capture. Set
`inheritAppearance = false` to disable the appearance connection when interactive
portals are also disabled. Custom GTK themes still need their assets installed
inside the guest.

## Portals, D-Bus, and Nix

`portals.enable` defaults to false. When enabled, the host performs consent checks for
file selection and other portal requests. Selected host files are exported
through the document portal under `/run/user/<uid>/doc`, despite the guest's
separate home. Each instance sees its own grants. Main and named instances keep
a stable portal permission identity across restarts.

With `hostSessionBus = false`, applications use the guest's native user bus.
A Rust bridge forwards opted-in portal requests, signals, sessions, and Unix
file descriptors through a filtered host connection. Only the proxy advertises
portal sandbox metadata; real GUI processes keep their upstream desktop identity.
Bindfs presents selected documents with the guest's shifted ownership without
requiring a host-wide FUSE `user_allow_other` setting.

`hostSessionBus` defaults to true. With `portals.fileChooser` and `portals.openUri`
in host mode, applications then use a filtered host bus connection directly.
Systemd tools and Podman always use the private bus.
`sessionBusPolicies` and `systemBusPolicies` grant additional named access using
`see`, `talk`, or `own`; the system bus is otherwise not forwarded. Required
portal rules are combined with extra application policies.

With portals enabled and `portals.fileChooser = "guest";`, applications use
the private bus in both configurations. The filtered host socket remains
mounted when requested. The bridge owns Desktop and Documents and calls
the guest FileChooser implementation directly on the private bus. It reads
the first matching `portals.conf`, prefers the FileChooser entry over
`default`, and resolves each name through its installed `.portal` file.
Guest selections return guest URIs. The bridge keeps the caller's request
path across attempts, forwards Close to the active picker and drops the
request when the caller disconnects. Host fallback goes through the same
filtered proxy and document grants as host mode. Other interfaces continue
to use the host.

Ask mode works the same way, except that the bridge first runs a dialog inside
the guest and sends the request to the chosen side. If the dialog fails, the
request goes to the host picker. The question is a convenience, not a
boundary: guest programs can answer it themselves or call the host portal
directly, but a host file still has to be picked in the host's own picker.

`portals.openUri` works like this for links, independently of
`fileChooser`; either one in guest or ask mode puts applications on the private
bus. The bridge answers `OpenURI` itself. For each link it asks GLib for the
guest's default application for the scheme, in the environment of a sandbox
command without the variables forwarded from the host, and starts that desktop
entry like `nk launch` does, in a scope of its own. The link is always a single argument, and an activation token from the
caller goes along unless the application is started through D-Bus. The caller's
parent window and its request for an application chooser don't reach guest
applications. `xdg-open` disconnects before the link is open, so only Close
ends such a request.

Nook sees whether an application started, not whether it opened the link. Most
applications are commands, and starting one is enough. For a D-Bus activatable
application, the bridge first has the bus start it, without the link, and
sends the link once it runs:

- If it doesn't start within 60 seconds, or the bus reports an error, the link
  opens on the host. The application never got it, so it can't open twice.
- An error in reply to the link, or an application that exits without a reply,
  also sends the link to the host.
- Without any reply for 25 seconds, the link counts as open, since the
  application may still get to it.

The caller gets its response after that. Other requests don't wait for it.
Closing the request while the application starts drops the link; once the
application has the link, closing no longer stops it.

Everything else on the interface keeps going to the host: `file:` links, which
the host refuses as before, and `OpenFile` and `OpenDirectory`. `SchemeSupported`
is true if the guest has an application for the scheme, and is otherwise the
host's answer.

A guest application may hand its link back to the portal, for example through
`xdg-open`. After the same link was given to the guest ten times within 30
seconds, guest mode sends it to the host. In ask mode the dialog interrupts
such a loop. The dialog percent-encodes everything but printable ASCII, and
shortens long links around their host name. It remembers the last choice per
desktop file name of the guest's application, not per scheme or display name.

`nix = true` exposes a broker backed by the host daemon. Adding
`homeManagerModules` also enables it for activation, even with `nix = false`;
the connection remains available to the instance. The broker connects upstream
as the owner but forces every guest connection to Nix's untrusted-client policy.
Consequently, membership in the host daemon's `trusted-users` list does not pass
into the sandbox. This is a brokered host store, not a separate guest daemon.

## Networking and hostnames

Nspawn sets each guest's hostname at launch: `<profile>-main`,
`<profile>-<name>` for named instances, and `<profile>-e-<id>` for ephemeral
instances. This does not evaluate or build a new NixOS system per instance.
Leading and trailing hyphens are trimmed to make valid hostname labels.
The guest leaves `networking.hostName` empty by default so boot preserves this
runtime hostname. To override it for every instance of a profile:

```nix
programs.nook.sandboxes.dev.nixosModules = [ {
  networking.hostName = "workstation";
} ];
```

Pasta provides networking in a separate namespace. Automatic forwarding is
disabled in both directions, so host listeners do not reserve guest loopback
ports and guest listeners are not published on the host. Nook prepends those
safe defaults to `networkArgs`; a later explicit pasta port option replaces
only its corresponding `none` setting. Use `networkArgs` to configure explicit
mappings or `network = false` for an offline instance. Even offline instances
retain a separate namespace for abstract-socket isolation.

`dnsSearch` configures client-side search domains. Forwarding a DNS zone on the
host does not add a guest search domain. Guest-only hostname overrides use normal
NixOS options and refer to each instance's own loopback:

```nix
programs.nook.sandboxes.dev.nixosModules = [ {
  networking.hosts."127.0.0.1" = [ "project.test" ];
} ];
```

The NixOS integration passes the host's timezone into each guest evaluation,
and nspawn leaves that declarative `/etc/localtime` symlink intact. Applications
can therefore distinguish an IANA zone such as `Europe/Vienna` from another
zone with the same current UTC offset. Standalone Home Manager evaluations can
set `programs.nook.host.timeZone` explicitly.

## Inspecting an instance

```sh
nk list
nk list --format=json
nk path dev --instance n-project
systemctl status sandbox-uambiso-dev@main.service
journalctl -u sandbox-uambiso-dev@main.service
machinectl list
nk launch dev -- systemctl --user status
```

The host unit is `sandbox-<owner-key>-<profile>@<instance>.service`; the registered
machine is `sbx-<uid>-<profile>-<instance>`. Activation output is copied into the
host unit's journal so errors remain available when a failed guest root is
removed.

The separate `nook-root` entry helper accepts only a bounded profile name,
resolves it through the authenticated caller's root-managed profile registry,
and then verifies the immutable profile and caller's UID before entering its
namespaces. It forwards only environment variables explicitly allowed by the
installed profile and runs commands as the guest owner through that guest's
user manager. Permission to join does not authorize other root helper modes.

## Compatibility with the earlier sandbox launcher

`nk` and `nk-<profile>` are the primary commands. `sandbox` and
`sandbox-<profile>` remain aliases. Existing service names, profile registry,
UID reservations, portal IDs, and home paths retain their `sandbox` names. These
are persistent identities: renaming them casually can lose grants or subordinate
ownership, or start two instances over the same application data.

The former Nix API now lives under `programs.nook`. Shared modules become
`programs.nook.defaults`, and shell selection becomes a typed profile option.
There is no required `pkgs.home-manager` overlay or shell module argument.

Homes left by the older bwrap setup must be repaired by hand: activation fails
closed on their placeholder files, keeping the conflicting paths (and their
originals) untouched. Remove or move the pre-existing files once, then stop and
relaunch the instance.

## Owner and guest identities

The configured owner is a host username, resolved through the host account
database at launch. Numeric host IDs are not part of the guest derivation.
`programs.nook.guest.uid` and `.gid` default to 1000 and 100; these are the IDs
inside the guest. Owner-mapped mounts translate the host account to those guest
IDs while preserving each instance's separate subordinate range. Host root is
not included in that mapping.

The catalog is `/etc/sandbox/profiles/<owner-key>`. An owner key starts with `u`,
then the username with every byte except lowercase ASCII letters and digits
escaped as `-xx` hexadecimal: `alice` becomes `ualice`, while `a_b` becomes
`ua-5fb`. Escaping hyphens too prevents collisions. No UID is needed to evaluate
these paths or service definitions.

The privileged supervisor records its resolved host UID/GID in root-owned
runtime state. Entry checks the current account against this record and refuses
to join after an account ID change. Existing numeric service templates remain
installed for explicitly numbered accounts during migration. The launcher can
join their pinned profiles, and stopped persistent instances adopt their old
subordinate-range reservation without changing file ownership. Numeric range
records and their lock inodes remain compatible with older launchers for NixOS
rollbacks; a separate root-owned alias records the stable owner identity. Registered
machine names retain their numeric host UID for compatibility.

A bind source may start with `@host-runtime@/`, expanded by the launcher to the
owner's `/run/user/<host-uid>/`. The target remains an explicit guest path. This
allows sharing a particular runtime socket without putting a host UID in Nix.
