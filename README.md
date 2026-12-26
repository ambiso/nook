![WARN: LLM GENERATED](https://img.shields.io/badge/WARN-LLM%20GENERATED-FF6347)

# Nook

Nook runs NixOS sandboxes managed by systemd. Define environments in Nix, then
use **`nk`** to open a shell, launch a desktop application, or create another
instance from the same configuration. Each instance has its own home, user
namespace, network namespace, and systemd managers. Closing a terminal leaves
the instance running.

![The Nook selector in GNOME Console, showing demo instances and their resource use](docs/nook-tui.png)

The launcher and terminal selector are written in Rust. Sandboxes can run
ordinary systemd services, including user services configured with Home Manager.
Named instances keep their homes; ephemeral instances get clean temporary homes.
The guest root is temporary in both cases. A system service that stores data
under `/var/lib` needs an explicit persistent mount for that data.

## Install on NixOS

Nook targets current NixOS unstable, with cgroup v2 and support for ID-mapped
mounts. Desktop applications require a Wayland session. File dialogs and screen
sharing additionally require a working desktop portal backend on the host.

### 1. Add the flake input

Add Nook alongside your existing `nixpkgs` and `home-manager` flake inputs:

```nix
inputs.nook = {
  url = "github:ambiso/nook/stable";
  inputs.nixpkgs.follows = "nixpkgs";
  inputs.home-manager.follows = "home-manager";
};
```

### 2. Import the NixOS module and connect Home Manager

Add `nook` to your flake's outputs arguments, then put its **NixOS module** in
the system's `modules` list. For example, in `flake.nix`:

```nix
outputs = { nixpkgs, nook, ... }: {
  nixosConfigurations.my-host = nixpkgs.lib.nixosSystem {
    system = "x86_64-linux"; # or aarch64-linux
    modules = [
      ./configuration.nix
      nook.nixosModules.default
      {
        home-manager.useGlobalPkgs = true;
        home-manager.users.alice = import ./home.nix;
      }
    ];
  };
};
```

Use your existing system name, username, and configuration files in place of
`my-host`, `alice`, and these paths. The module includes Home Manager's NixOS
module, registers Nook's Home Manager options, and installs the host services
and authorization rules. Importing only `nook.homeManagerModules.default` does
not install those services.

Host UIDs and primary GIDs may be automatically assigned by NixOS. The launcher
resolves the configured owner account when starting an instance. The guest UID
defaults to that account's UID, including when NixOS assigns it at activation;
the guest primary GID defaults to 100. Existing instances need a stop and
restart after changing their guest UID. Remove any old
`programs.nook.host.uid` or `.gid` overrides when updating from the numeric-ID
implementation.

Older releases stored a persistent main home at `<state>/home`. On the next
`nk` invocation, Nook migrates stopped, configured profiles into the instance
layout and skips running ones. See the [migration guide](docs/migration-xdg-state.md#main-instance-directory-layout)
for conflicts or profiles that are no longer configured.

For these desktop and development examples, enable unfree packages and graphics
on the host and use the host's package set in Home Manager. Steam and many games
need the 32-bit drivers on x86_64:

```nix
nixpkgs.config.allowUnfree = true;
home-manager.useGlobalPkgs = true;
hardware.graphics = {
  enable = true;
  enable32Bit = true;
};
```

### 3. Define profiles and rebuild NixOS

In `home.nix` (your Home Manager user configuration), the following defines five
profiles. GPU access, audio, networking, and persistent homes are enabled by
default. Each GUI profile installs an application entry in your desktop launcher.

```nix
{ pkgs, lib, ... }:
let
  controllers = [
    {
      subsystem = "input";
      properties.ID_INPUT_JOYSTICK = "1";
      access = "read-write"; # Rumble and other supported controller events
    }
  ];
in
{
  programs.nook = {
    enable = true;
    defaults = {
      shell = lib.mkDefault pkgs.bashInteractive;
      hostSessionBus = lib.mkDefault false;
    };
    sandboxes.dev = {
      packages = with pkgs; [ git ripgrep rustup qemu perf ];
      nix = true;
      podman = true;
      portals.enable = true;
      startX = true;
      extraSystemCalls = [ "perf_event_open" ]; # Let perf profile guest processes.
      devices = [
        "/dev/kvm"
        # "/dev/kfd" # AMD ROCm compute; gpu = true already exposes /dev/dri.
        # NVIDIA CUDA device access (driver libraries are also needed):
        # "/dev/nvidia0" # Select the GPU; use nvidia1, etc. for other GPUs.
        # "/dev/nvidiactl"
        # "/dev/nvidia-uvm"
      ];
    };
    sandboxes.zotero = {
      packages = [ pkgs.zotero ];
      guiEntryPoint = "/bin/zotero";
      desktopFile = "zotero.desktop";
      portals.enable = true;
      audio = false;
      environment.MOZ_ENABLE_WAYLAND = "1";
      # Let a host browser's Zotero Connector reach this instance.
      networkArgs = [
        "--tcp-ports" "127.0.0.1/23119" "--host-lo-to-ns-lo"
      ];
    };
    sandboxes.steam = {
      packages = [ pkgs.steam ];
      homeManagerModules = [
        {
          home.file.".icons/default".source = "${pkgs.kdePackages.breeze}/share/icons/breeze_cursors";
        }
      ];
      guiEntryPoint = "/bin/steam";
      desktopFile = "steam.desktop";
      # Add host launchers for the game shortcuts Steam creates.
      exportDesktopEntries = true;
      startX = true;
      portals.enable = true;
      deviceRules = controllers;
    };
    sandboxes.heroic = {
      packages = [ pkgs.heroic ];
      guiEntryPoint = "/bin/heroic";
      desktopFile = "com.heroicgameslauncher.hgl.desktop";
      startX = true;
      portals.enable = true;
      deviceRules = controllers;
    };
    sandboxes.signal = {
      packages = [ pkgs.signal-desktop ];
      guiEntryPoint = "/bin/signal-desktop";
      desktopFile = "signal.desktop";
      portals.enable = true;
      hostSessionBus = true;
      sessionBusPolicies."org.freedesktop.secrets" = "talk";
    };
  };
}
```

Steam and Heroic use private Xwayland for games; they do not receive the host's
X11 socket. The [controller rules](#selective-device-forwarding) allow physical
gamepads with rumble. Steam Input features that create virtual devices may
be unavailable. Signal's secrets policy allows it to
use the host keyring. Remove it and disable `hostSessionBus` if that access is
unwanted. These examples keep app data in each profile's own home. Moving an
existing installation's data requires copying it or adding an explicit mount.
Zotero's Connector port can be published by only one instance at a time.

Keep your existing `home.stateVersion` setting; if this is a new Home Manager
configuration, set it before rebuilding. Activate the complete NixOS
configuration, then launch a profile:

```sh
sudo nixos-rebuild switch --flake .#my-host
nk launch dev
```

A standalone `home-manager switch` without the experimental host integration
installs launchers but cannot install the required host services. If the service
is missing despite the NixOS import,
check that the system and Home Manager use the same Nook version and profile
configuration, then rebuild NixOS. On the old numeric-ID implementation, forcing
only `programs.nook.host.uid` could make the launcher request a different service
from the one generated by NixOS.

Running instances are not restarted by a NixOS rebuild. When the host-supervisor
contract is unchanged, Nook reloads the matching sandbox services: the guest runs
`switch-to-configuration switch`, which also restarts its folded Home Manager
unit so the user environment re-activates in place, and repins the running
profile. Changing bind mounts, devices, network, D-Bus
proxies, host access, persistent-home placement, UID mapping, or other launch-time
settings skips that instance's reload and logs `restart required` without failing
the host switch. Stop and launch the instance to apply those changes. Shells
are package options: set `sandboxes.dev.shell = pkgs.fish`, for example. The
default shell is Fish.

`defaults` and each sandbox are Nix modules: imports, merged definitions,
`lib.mkDefault`, and `lib.mkForce` work normally. Add guest system services with
`nixosModules` and guest user configuration with `homeManagerModules`.

For example, load a Home Manager module into dev, together with an inline setting:

```nix
programs.nook.sandboxes.dev.homeManagerModules = [
  ./dev-home.nix
  { programs.git.enable = true; }
];
```

Create `dev-home.nix` next to the file defining that profile:

```nix
{ pkgs, ... }:
{
  home.packages = [ pkgs.neovim ];
  home.sessionVariables.EDITOR = "nvim";
}
```

These settings apply inside dev, including its named and ephemeral instances.
The host's Home Manager settings are not copied into the guest. Nook supplies
the username, home directory, and state version automatically and activates the
modules once per successful generation in each instance's home. Guest modules
receive the profile's name as `profileName`; their `name` argument is Home
Manager's own and holds the guest username.

Sandboxes use the host user's `pkgs` by default. Set `pkgs` to give a sandbox
a package set of your own; it builds its guest system and its Home Manager
configuration, but not the host. nook uses it as given: its platform, config
and overlays are yours to choose, and the guest system is evaluated with the
NixOS modules of its nixpkgs (`pkgs.path`) for its platform. For its `shell` and `packages` to use it,
define those as functions of the sandbox's package set:

```nix
programs.nook.sandboxes.dev = {
  pkgs = import inputs.nixpkgs {
    system = "x86_64-linux";
    config.allowUnfree = true;
    overlays = [ (final: prev: { my-tool = prev.callPackage ./my-tool.nix { }; }) ];
  };
  packages = pkgs: [ pkgs.my-tool ];
  shell = pkgs: pkgs.zsh;
};
```

A fresh import like this one has none of the host's overlays, so an overlay
the guest system sets as well (`nixpkgs.overlays` in `nixosModules`) applies
once. `pkgs = pkgs.extend overlay` builds on the host's instead.

Plain values (`packages = [ pkgs.git ]`, `shell = pkgs.zsh`) keep working and
use whatever `pkgs` they were written with; in a sandbox with a `pkgs` of its
own, nook warns about each one, since it misses it. Either way, the options'
values are what they always were: `packages` is the list and `shell` the
package, so `config.programs.nook.sandboxes.dev.packages ++ [ pkgs.git ]` still
works. The `pkgs` argument of a sandbox's own modules stays the host user's, so
`imports` may depend on it.

Set `programs.nook.defaults.pkgs = lib.mkDefault (import inputs.nixpkgs { … })`
for every sandbox; a sandbox that sets its own `pkgs` uses that instead. A
sandbox's `pkgs` replaces the default's as a whole, so a sandbox that needs
overlays shared by every sandbox and some of its own composes them:

```nix
programs.nook.defaults.pkgs = lib.mkDefault (pkgs.extend sharedOverlay);
programs.nook.sandboxes.dev.pkgs =
  pkgs.extend (lib.composeManyExtensions [ sharedOverlay devOverlay ]);
```

A package set of its own costs one more nixpkgs evaluation; packages that come
out the same as the host's are the same store paths.

#### Settings of your own

A sandbox can declare options of its own, in `defaults` for every sandbox.
They can set nook's options, and your host configuration can read them. nook
changes nothing on the host for a sandbox, so this is how a sandbox asks for
something there. For example, a port that pasta forwards into the sandbox and
the host opens in its firewall:

```nix
# Home Manager: every sandbox has `ports.udp`, which pasta forwards.
programs.nook.defaults = { config, lib, ... }: {
  options.ports.udp = lib.mkOption {
    # pasta refuses port 0.
    type = lib.types.listOf (lib.types.ints.between 1 65535);
    default = [ ];
  };
  # Once each: pasta refuses the same port twice.
  config.networkArgs = lib.concatMap (port: [ "--udp-ports" (toString port) ]) (
    lib.unique config.ports.udp
  );
};
programs.nook.sandboxes.steam.ports.udp = [ 50509 ];

# NixOS: the host opens the ports of alice's sandboxes that have a network,
# while nook is on for her.
networking.firewall.allowedUDPPorts =
  let
    nook = config.home-manager.users.alice.programs.nook;
  in
  lib.optionals nook.enable (
    lib.concatMap (sandbox: sandbox.ports.udp) (
      lib.filter (sandbox: sandbox.network) (lib.attrValues nook.sandboxes)
    )
  );
```

Definitions from several modules merge by the option's type, as anywhere in
NixOS. The host's read is yours to write, so nothing on the host depends on the
sandboxes unless your configuration says so.

In this example, the firewall rule opens the port on the host for good, whether
or not the sandbox runs. pasta listens on the port while an instance of the
sandbox runs. Every instance forwards the same host port, so run one instance
at a time: for UDP, several can bind the port, but each packet reaches only one
of them. The same holds for two different sandboxes that declare the same
port; the example doesn't check for that, so add a check if your configuration
needs one.

Nix-enabled sandboxes can read the host's retained build logs by default:

```nix
programs.nook.sandboxes.dev = {
  nix = true;
};
```

Use `nix-log` in that sandbox like `nix log`, for example
`nix-log /nix/store/…-package.drv`. Builds and ordinary Nix commands still use
the untrusted daemon connection. Build logs can contain paths, command lines,
and build output from every host user and sandbox. Set `nixBuildLogs = false`
to retain Nix access without exposing them.

Guest Home Manager modules can also set `dconf.settings`: Nook provides the
native guest dconf service. This configures the guest's database, separately
from the Settings portal used to follow the host's appearance.

Backend and portal environment settings are defaults. Override them in a guest
NixOS module when an application needs a different choice:

```nix
programs.nook.sandboxes.dev.nixosModules = [
  ({ lib, ... }: {
    environment.variables.QT_QPA_PLATFORM = "xcb"; # Requires startX = true.
    environment.sessionVariables.XCURSOR_PATH = lib.mkBefore [ "/path/to/icons" ];
    fonts.fontconfig.enable = false; # Optional; enabled by default.
  })
];
```

Cursor lookup includes the guest's `~/.icons`, `~/.local/share/icons`, and NixOS
profile icon directories. Use NixOS's list-valued
`environment.sessionVariables.XCURSOR_PATH` option, as above, to add search
directories while retaining those defaults. Guest Qt and cursor settings also
reach apps launched as transient systemd services.
Portal environment flags control application behavior; the profile's `portals.enable`
option controls whether Nook grants portal access.

Nook uses the guest NixOS and Home Manager evaluations as the source of its
static environment. Both `environment.variables` in `nixosModules` and
`home.sessionVariables` in `homeManagerModules` apply to interactive commands
and systemd user services. The profile-level `environment` option is a short
form for simple NixOS environment values:

```nix
programs.nook.sandboxes.dev.environment.EDITOR = "nvim";
```

Static environment values are part of the world-readable Nix store. Keep keys,
tokens, and other secrets out of all three settings. Nook does not select an
SSH askpass program; configure one in the guest only when an application needs
it.

Nook forwards common desktop identity variables such as
`XDG_CURRENT_DESKTOP`, along with `TERM` and `COLORTERM`, automatically.
Nix-enabled sandboxes also receive the host's `NIX_PATH`, so legacy expressions
such as `import <nixpkgs> {}` use the host's configured search path. Extend that
allow-list per sandbox when an application needs another value from the host
session:

```nix
programs.nook.sandboxes.dev.hostEnvironment = [ "MY_EDITOR_INTEGRATION" ];
```

The current value is passed only when launching a command and is not stored in
the Nix store. An explicitly forwarded value overrides a static NixOS or Home
Manager value for that command. Nook then sets the identity, runtime directory,
command path, display sockets, and D-Bus addresses required to enter the
sandbox. Those runtime variables cannot be configured through `environment` or
`hostEnvironment`; use the corresponding Nook options instead.

## Use with den

Configurations built with [den](https://den.denful.dev) can import
`nook.flakeModules.den` instead of setting `programs.nook` by hand. A sandbox
is then an aspect, attached to a user like a user to a host, and its username,
system and hostname come from the owner:

```nix
den.hosts.x86_64-linux.laptop.users.alice.sandboxes.steam = { };
den.aspects."nook:steam".provides.to-users.includes = [ den.aspects.gaming ];
```

See [docs/den.md](docs/den.md). Without den, nothing changes.

## Experimental Arch host installation

Nook can evaluate its NixOS guests from standalone Home Manager on an Arch host.
This integration has been tested with a terminal-only guest in an Arch KVM VM.

### 1. Prepare the host

Install Arch's [Nix](https://archlinux.org/packages/extra/x86_64/nix/) and
[Polkit](https://archlinux.org/packages/extra/x86_64/polkit/) packages, then
start the multi-user Nix daemon:

```sh
sudo pacman -Syu --needed nix polkit
sudo systemctl enable --now nix-daemon.socket
```

Arch's [systemd package](https://archlinux.org/packages/core/x86_64/systemd/files/)
already includes `systemd-nspawn` and `systemd-machined.socket`; Nook starts the
socket when needed. Open a new login shell so Arch's Nix profile script is
loaded. Add `experimental-features = nix-command flakes` to
`~/.config/nix/nix.conf` (or the system Nix configuration), preserving any
existing settings. Check `nix store ping` and `command -v systemd-nspawn`.

The kernel and filesystem backing the sandbox homes must support ID-mapped
mounts. By default, `findmnt -no FSTYPE -T "$HOME"` shows that filesystem;
if you set `xdg.stateHome` or a profile's `stateDirectory`, check the
filesystem at that path instead. See the
[mount_setattr documentation](https://man.archlinux.org/man/mount_setattr.2.en)
for supported filesystems and kernel versions. A graphical session also needs
a [Polkit authentication agent](https://wiki.archlinux.org/title/Polkit) for
the first privileged install. GNOME and KDE normally run one; on another
desktop, for example install `polkit-gnome` with
`sudo pacman -S --needed polkit-gnome` and add
`/usr/lib/polkit-gnome/polkit-gnome-authentication-agent-1` to your session
startup. The account must be allowed to authenticate administrative actions.

### 2. Add Nook to Home Manager

If Home Manager is not installed yet, follow its
[standalone setup](https://nix-community.github.io/home-manager/nix-flakes/standalone.html):
`nix run home-manager/master -- init --switch` creates
`~/.config/home-manager/flake.nix` and `home.nix`. Replace the generated
`flake.nix` with this complete example, retaining your settings in `home.nix`:

```nix
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
    home-manager = {
      url = "github:nix-community/home-manager";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    nook = {
      url = "github:ambiso/nook";
      inputs.nixpkgs.follows = "nixpkgs";
      inputs.home-manager.follows = "home-manager";
    };
  };

  outputs = { nixpkgs, home-manager, nook, ... }: {
    homeConfigurations.alice = home-manager.lib.homeManagerConfiguration {
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      modules = [
        ./home.nix
        nook.homeManagerModules.default
        {
          programs.nook = {
            enable = true;
            hostIntegration.enable = true;
            host.timeZone = "Europe/Berlin";
            sandboxes.dev = {
              nix = true;
              gpu = false;
              audio = false;
              network = false;
              inheritAppearance = false;
              hostSessionBus = false;
              portals.enable = false;
            };
          };
        }
      ];
    };
  };
}
```

Replace `alice`, the system architecture, and timezone for your host. Confirm
that the generated `home.nix` has your actual `home.username`,
`home.homeDirectory`, and `home.stateVersion`.

### 3. Activate and launch

Run `home-manager switch --flake ~/.config/home-manager#alice`. The first switch
builds a NixOS guest closure, so allow time and disk space. Home Manager prints
the immutable profile catalog and a summary of permissions, mounts, and
forwarded access, then invokes `pkexec` if the host
configuration changed. The authenticated installer writes per-profile systemd
templates, the profile registry, and narrow Polkit rules, then reloads systemd.
An unchanged catalog needs no prompt. `nix build .#arch-host` also exposes the
installer as a separate Nix package for inspection or manual use from Nook's
source checkout. Launch with `nk launch dev` after activation. Enable audio,
networking, appearance inheritance, and other access individually once the
terminal profile works.

To remove every installed host profile, first stop its running instances. Keep
`hostIntegration.enable = true`, set `programs.nook.enable = false`, and run one
more Home Manager switch. The installer refuses to remove an active profile.
It leaves instance homes and other sandbox state untouched. After that, the host
integration option can be removed. The installer also checks files left by the
original Arch prototype against that version's immutable catalog before
removing them.

If a switch is interrupted, retry the same Home Manager generation first. If
you have already moved to a newer generation, the installer prints the pending
catalog path. Run the new generation's `nook-host-install install USER CATALOG`
with administrative authentication using that path, then retry your Home Manager
switch. Keep the pending catalog available in the Nix store until recovery is
complete.

The deployment source is trusted input: a sandbox or host process that can edit
it can plant a change before you authorize the switch. Keep the flake and any
imported files outside writable sandbox mounts, or use a root-owned deployment
configuration if this is part of your security boundary. The preview helps you
review changes but cannot make user-writable inputs trustworthy. The Arch
installer does not yet reload running guests when a compatible profile changes;
stop and relaunch them to apply a new generation. GPU integration, especially
proprietary drivers, needs separate testing; wrapping `nk` with nixGL does not
configure the guest's driver stack. See Home Manager's
[non-NixOS GPU guide](https://nix-community.github.io/home-manager/usage/gpu-non-nixos.html)
for the host side; nixGL is optional.

## Use

```sh
nk                                    # interactive selector
nk --stay                             # selector again after leaving a shell
nk launch dev                         # start or join dev's main instance
nk launch dev --name my-project        # independent persistent instance
nk launch dev --ephemeral              # new instance with a temporary home
nk launch dev -- git --version         # run a command
nk launch dev --join -- git status    # require an already running instance
nk list
nk list --format=json                 # machine-readable instance inventory
nk path dev --instance n-my-project   # print an instance's host home path
nk cwd dev --name my-project nixos    # start entries in ~/nixos (also '~/nixos')
nk cwd dev /etc/nixos                 # or anywhere in the guest
nk cwd dev --name my-project          # show the configured entry directory
nk cwd dev --name my-project --unset  # start in the home again
nk shell dev --cwd /etc/nixos         # this entry only, whatever is saved
nk shell dev --cwd '~'                # this entry in the home, from anywhere
nk shell dev --no-cwd                 # this entry as if nothing were saved
nk stop dev --name my-project
nk stop dev --all                         # stop every running instance of dev
nk stop --all                             # stop every running sandbox
nk delete dev --name my-project        # confirm permanent removal of saved data
```

`nk list` shows an aligned, colored table on a terminal and retains its
tab-separated output when redirected. JSON is pretty-printed and colored on a
terminal, while redirected `--format=json` output is compact JSON without ANSI
escapes. Set `NO_COLOR` to disable color without disabling terminal formatting.
Each JSON entry includes `entry_directory`, `uptime_seconds`, `cpu_percent`,
`ram_bytes`, `memory_current_bytes`, and `swap_bytes`. `ram_bytes` is the same estimate the
TUI shows. `memory_current_bytes` is the full cgroup memory charge, including
file cache. Unavailable readings are `null`. CPU is sampled over a short
interval, with 100% representing one fully used core.

If Home Manager refuses to replace an existing file, the activation fails and
the sandbox stays running in recovery mode. Resolve the conflicting file by
hand (or set `home-manager.backupFileExtension` for the profile), then stop and
relaunch the instance; the guest's own `home-manager` service re-runs
activation on the next boot or switch.

`launch` also accepts the aliases `l`, `start`, and `s`: `nk s dev` and
`nk start dev` do the same thing as `nk launch dev`. Add `--join` to fail if the
selected instance is stopped. This flag also works with `shell`;
it cannot be combined with `--ephemeral`, which always creates a new instance.

In the selector, use arrows or **j/k** to select a row, **Enter** to launch/enter,
**/** to search profile and instance names (matching text is underlined,
**Enter** keeps the filter, **Esc** cancels or clears it, and **Backspace** on an
empty query exits search),
**n** to create a named instance from that profile, **e** for an ephemeral
instance, **c** to set the instance's entry directory, **s** to stop, **d** to
delete a stopped named instance after confirmation, and **q** to quit. The Status column shows **● running**, **○ stopped**, and
**◌ stopping…** while systemd has a stop pending or is shutting the instance
down. Named instances remain listed when stopped. Names accept 1–24 lowercase
letters, digits, or hyphens.

Each profile row represents its main instance. Named and ephemeral instances
appear beneath it. When a search matches only a child, its profile stays visible
for context and the cursor moves among the matches.

By default, leaving a shell launched from the selector exits `nk` with the
shell's status. With `nk --stay`, Nook resets the terminal's colors and modes
and prints the result below the shell output. A successful exit appears in
green and an error in red.

```text
Shell in dev n-example exited with status 3.
Enter: back to Nook · q, Esc, Ctrl+C or Ctrl+D: quit
```

**Enter** reopens the selector on the same instance, or on the first row if
that instance is gone. **q**, **Esc**, **Ctrl+C** and **Ctrl+D** exit `nk`
with status 0. To enable this behavior by default, set `programs.nook.stay = true`
in Home Manager or export `NOOK_STAY=1`. Use `nk --no-stay` to turn it off for
one run. These settings only affect the interactive selector.

On wider terminals the selector shows RAM, Swap, Uptime, and CPU. RAM estimates
the working set as `memory.current - inactive_file`, like `docker stats` on
cgroup v2. It shows the full charge when the inactive file count is unavailable
or is at least the current charge. Swap is the amount charged to the sandbox
by the kernel. Uptime starts when systemd marks the sandbox ready. CPU is
averaged between refreshes, with 100% representing one fully used core. A dash
means no reading is available.

New instances reuse their profile's configuration and permissions, starting
with a clean home. They do not copy projects, credentials, or caches from the
main instance. Main homes persist by default; `persistent = false` makes only
the main home temporary. Named homes always persist. Exiting a shell leaves the
instance running; stopping an ephemeral instance deletes its home.
`nk list` shows its ID so you can rejoin
or stop it with `--instance e-…`. `--name project` is shorthand for
`--instance n-project`. `nk stop PROFILE --all` stops every running instance of
that profile, while `nk stop --all` stops every running instance in the profile
catalog. Both commands skip already stopped instances and report each stop
request; if one request fails, remaining instances are still stopped and the
command exits nonzero.

Main and named instances can each have an entry directory, where shells,
commands and GUI applications start. It is unset by default, which starts in
the guest home. Set it with **c** in the selector or `nk cwd`. Accepted values
are `~/DIR`, `DIR` or `./DIR` relative to the guest home, or any absolute guest
path such as `/etc/nixos`; quote `'~/DIR'` on the command line so the host shell
does not expand it. The value is saved as typed. An invalid value (`..` or
`~user`) produces a warning, and entries then start in the home; so does a
directory that does not exist, which the guest reports when you enter. Running
`nk` from inside the instance's backing home still opens the corresponding guest
directory instead; any other host directory, such as the host's `/etc`, is never
carried into the guest. A host directory whose name is not valid UTF-8 or
contains control characters cannot be passed to the guest; `nk` warns and uses
the entry directory or the home instead.

`nk launch` and `nk shell` take `--cwd DIR` to start one entry in DIR, with the
same syntax, even when run from inside the backing home; `--cwd '~'` therefore
always starts in the home. An invalid `--cwd` is an error. `--no-cwd` ignores
the saved entry directory for one entry, so a host directory inside the backing
home is still translated. Ephemeral instances have no saved entry directory,
but `--cwd` works for them too.

The selector's prompt shows the resulting guest path, and the host path for one
in a persistent home. A pasted host path into the backing home is offered as
a guest path, `~/…`; **Tab** uses it. Enter saves the value as typed, even an
invalid one, and Esc leaves the saved value unchanged.

**Tab** can also complete directory names inside the running instance. This is
off by default; turn it on per sandbox:

```nix
programs.nook.sandboxes.dev.directoryCompletion = true;
```

It applies to the main and named instances. Ephemeral instances never get it,
by design: they have no saved entry directory, so there is nothing to complete
in them, and the host shares nothing with them for it.

Nothing runs until you press Tab: the guest then starts `nk` as your guest
user to list directories, so completion shows exactly what you can see inside.
Turning the option on needs a restart of running instances; turning it off
stops the selector asking them at once.

What this means for a compromised guest: it learns which directories you
complete, and it can word an error to mislead you, so read the prompt's notice
as the guest's words. It cannot change what a key does; the prompt's key line
always keeps its place. It can write to the directory the host shares with it
for the socket, in your runtime directory, as it can to its home. How the selector treats the guest's answers is in
[architecture and configuration](docs/architecture.md).

One match is filled in with its trailing `/`; typing `/` right after it steps
over that slash, and the next Tab lists inside. Several matches fill in what
they share and open a menu: typing narrows it without asking the guest again,
Tab or ↓/↑ show a candidate in the input, Enter accepts it, and Esc goes back
to what you typed. On a stopped instance, a second Tab starts it and then
completes. An instance started before the option was turned on restarts on
Ctrl+R pressed twice, which closes its open sessions. When completion fails or
is turned off, the prompt says why, and you can still type a path and save it.

When `nk cwd` changes a value, it prints where entries start now and the
`nk cwd` command that restores the previous value. Instances started before an
update ignore the setting until restarted, and refuse `--cwd` for any directory
other than `~`.

Guest hostnames default to the template and instance name: `dev-main`,
`dev-project` for `--name project`, or `dev-e-…` for an ephemeral instance.
These are set at launch; instances reuse the same NixOS build. Set
`networking.hostName` in `nixosModules` to use a fixed hostname for a profile.

Homes are stored under
`${config.xdg.stateHome}/nook/<profile>/instances/<instance>/home`, where the
instance is `main` or `n-<name>`. Home Manager fixes this path when it evaluates
the profile, so changing the runtime `XDG_STATE_HOME` alone does not move an
installed profile's state. Set a profile's `stateDirectory` to an absolute path to override it.
Relative values remain supported under the home directory. Ephemeral homes live
on the host's `/run` tmpfs. Running `nk-dev` from inside dev's backing home opens
the corresponding guest directory; host symlink aliases work too.
See [the migration guide](docs/migration-xdg-state.md) before changing existing
profiles from their previous `~/.sandbox` paths.
GUI entry points also appear in desktop application search.

Some applications create desktop entries at runtime, such as a game launcher
adding one per installed game. With `exportDesktopEntries = true`, entries that
programs in the main instance write to `~/.local/share/applications` appear on
the host too, kept in sync by a user path unit (or `nk sync-desktop-entries`).
The sandbox is treated as untrusted: each host launcher is generated from
scratch and only runs `nk launch-desktop PROFILE ID`, which launches that entry
inside the sandbox. From the guest's entry, Nook takes only its name and comment
(sanitized, and prefixed with the profile name, as in "[steam] Portal 2"),
registered categories, a window class for matching its windows to the launcher
(never one a host application uses), and a PNG icon from the guest's hicolor
theme. The icon is decoded by Nook's memory-safe Rust PNG decoder within size
limits and written anew as a plain RGBA image, so the desktop's image loaders
never see guest bytes. File and URL handlers, actions, D-Bus activation and
anything else the guest declares are dropped, and guest symlinks are never
followed.

Bash, Zsh, and Fish completions are installed with the package and exported by
the Home Manager launchers. They use Clap's CLI definitions for subcommands and
flags, and discover configured profiles and saved/running instances when you
press Tab. Both `nk` and `sandbox` are supported. Completion respects
`NOOK_PROFILES` and an explicit `--profiles` catalog.

To remove a named instance, stop it and run `nk delete PROFILE --name NAME`.
The command shows the directory and asks for confirmation; use `--yes` for
scripts. It removes that instance's saved directory and home with your host
permissions. It refuses running instances, symlink roots, and mounted directories,
and does not follow symlinks inside the home. File permission errors are reported;
deletion is not transactional. Bind-mount sources outside the instance's saved
directory are left alone. Main instances belong to their Nix profile and cannot be
deleted this way; ephemeral homes disappear when stopped.

### Terminal status

Terminals that track several programs at once, such as
[Rex](https://www.superlogical.com/rex/docs/build/program-status), learn what a
program is doing through the program status protocol (OSC 7501). `nk` reports
an instance it starts as working, `Starting dev main`, and removes that report
once the instance runs. When `nk` fails before it hands over to the
instance, such as when the instance doesn't start, it leaves an error with
the message, so the terminal can keep showing it after `nk` has exited. A
refused entry, such as cancelled authentication, and a failing command inside
the sandbox end with their exit status and leave no error.
Programs inside the sandbox that report for themselves reach the terminal
unchanged. Terminals without the protocol ignore the reports.

### Resuming after a terminal restart

Terminals that implement the
[program resume protocol](https://www.superlogical.com/rex/docs/build/program-resume)
(OSC 7577), such as Rex, can bring a sandbox session back after they restart.
It is off by default; turn it on per sandbox:

```nix
programs.nook.sandboxes.dev.resume = true;
```

When `nk` starts an interactive shell in such a sandbox (`nk shell dev`, or
`nk launch dev` without a command) on a terminal that gave it a resume token,
it reports `nk resume -v1 dev main` with the directory policy described below.
Both stdin and stdout must be terminals. The current profile and the running
instance must both have resume enabled. Disabling it stops new reports
immediately. Enabling it for an older instance requires a restart or reload.

When the shell exits normally, `nk` withdraws the report. The record survives
a terminal closure, a stopped main or named instance, or a session ended by
SIGHUP, SIGTERM or SIGKILL. A stopped ephemeral instance cannot come back, so
`nk` withdraws that record. It learns of a signal in the guest only from the exit
status, 128 plus the signal's number, so it cannot tell a shell killed that
way from one that exits with 129, 137 or 143 itself: `exit` right after a
command killed by SIGTERM keeps the session too.
Commands (`nk launch dev -- make`) are never reported: the terminal would run
them again after a restart, and one interrupted by closing the terminal may
not be safe to run twice. Shells started with arguments and desktop launchers
are not reported either.

`nk resume` restores interactive shells only. Terminals save this command,
so each released version keeps its argument format.

```sh
nk resume -v1 PROFILE INSTANCE [--cwd DIR | --prefer-cwd DIR]
```

- `INSTANCE` is `main`, `n-NAME` or `e-ID`. A stopped main or named instance
  is started; a named one comes back only while its saved home exists, an
  ephemeral one only while it still runs.
- `--cwd` requires the specified absolute guest directory to exist. Nook uses
  this for a working directory translated from the host.
- `--prefer-cwd` is for shells only. A saved entry directory or a directory
  specified with `nk launch --cwd` or `nk shell --cwd` can be missing. Only
  the guest knows whether it entered that directory. On each restore it
  tries the same absolute path and falls back to home with a warning.
- Without either option, the session starts in the guest home. Changes to
  the saved entry directory and the host working directory do not apply.
- Use `nk launch PROFILE -- COMMAND …` to run a command explicitly.
  `nk resume` rejects commands and unknown versions.

The token stays with `nk` on the host. Whoever holds it can register commands
that the terminal later runs as you, so Nook never passes it into a sandbox:
`hostEnvironment` and `environment` refuse `OSC7577_TOKEN`. Programs inside
the sandbox cannot register commands of their own.

### Volumes and host directories

Use `mounts` when an application needs storage outside its sandbox home. A
mount has an explicit source scope and target. The default source is an
instance volume, so named instances do not silently share writable data with
each other:

```nix
programs.nook.sandboxes.dev.mounts = {
  build-store = {
    # source.scope = "instance"; is the default
    target = "/build-store";
  };

  shared-downloads = {
    # Sharing across trust zones is explicit.
    source.scope = "profile";
    target = {
      scope = "sandboxHome";
      path = "Downloads";
    };
  };

  projects = {
    source = {
      scope = "hostHome";
      path = "Projects";
    };
    target = {
      scope = "sandboxHome";
      path = "Projects";
    };
  };

  system-sources = {
    source = {
      scope = "host";
      path = "/usr/src";
    };
    target = "/usr/src";
    readOnly = true;
  };
};
```

`instance` volumes persist with a persistent main or named instance. They are
temporary for ephemeral instances and for a main instance whose profile has
`persistent = false`. `profile` volumes live below `state/shared/volumes` and
are shared by its main, named, and ephemeral instances. `hostHome` avoids
embedding a username or home directory in a reusable module; its path is
relative to the owning account's home. `host` accepts an explicit absolute
path. A structured `sandboxHome` target is similarly relative to the sandbox
user's home. Nook declares the sandbox home itself through the same mount
manifest and instance-lifecycle resolver. Every persistent instance uses the
same layout: `state/instances/main/home` for main and
`state/instances/n-NAME/home` for a named instance. Managed instance volumes
sit beside it below `volumes`.
At launch, the kernel resolves `hostHome` paths beneath an open descriptor for
the owner's home. Symlinks that remain inside the home work, while `..`,
absolute symlinks, and magic-link escapes are rejected.

Nook creates managed `profile` and `instance` volumes as the owning host user.
It refuses symlinks and filesystem mount transitions below their managed
roots. Volume names come from the `mounts` attribute names and may contain
lowercase letters, digits, and hyphens. Existing `bindMounts` remain available
as the low-level interface for absolute host paths.

Resource limits apply at both systemd layers, so entered commands and guest
services inherit them. For example, a workload that locks memory can use
`resourceLimits.MEMLOCK = "1G";` or `"infinity"`; other standard limits such as
`CORE`, `NOFILE`, and `NPROC` use the same interface. Values follow systemd's
`Limit*` syntax, including `soft:hard` pairs. Restart running instances after
changing resource limits.

## Isolation and host access

Instances keep build output, sccache, and rootless Podman storage separate. The
Nix store is shared read-only. Container root maps to a high host UID, never
host root. Writable host mounts and profile volumes deliberately grant shared
access to their sources. Instance volumes keep each named or ephemeral
instance in its own trust zone.

Only Wayland is forwarded from the host display. `startX = true` starts a private
[`xwayland-satellite`](https://github.com/Supreeeme/xwayland-satellite) inside
each instance; the host's X11 sockets are not exposed.
GPU and audio access are enabled by default and can be disabled with `gpu` and
`audio`. Other devices are selected with `devices`, `devicePatterns` or
[`deviceRules`](#selective-device-forwarding).
The commented CUDA entries show device forwarding only. CUDA also needs
NVIDIA user-space driver libraries compatible with the host driver, plus the
CUDA libraries required by the application; see
[NVIDIA's container documentation](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/latest/docker-specialized.html#driver-capabilities).
Nook's `gpu` option currently supplies Mesa rather than the NVIDIA driver
libraries. The CUDA example has not been tested on NVIDIA hardware.

For hardware-accelerated VMs, the dev example explicitly forwards `/dev/kvm`.
It is not forwarded by default. The host must provide KVM and the owner must
have read/write access to that device; Nook does not grant missing host access.
Set `programs.nook.defaults.devices = [ "/dev/kvm" ];` to allow it in every profile.
Use `qemu-system-x86_64 -accel kvm …` inside dev. VM disk images stored in its
home remain private to that instance.

Interactive desktop portals are **off by default**. Set `portals.enable = true;`
to allow host consent dialogs and access to selected host files through the
document portal. The old boolean `portals` option still works with a warning.
To migrate, change `portals` to `portals.enable` and keep the same value.

`portals.fileChooser` defaults to `"host"`. To open and save files from
the guest home, configure a picker inside the sandbox. For example, this
uses the GTK picker:

```nix
portals = {
  enable = true;
  fileChooser = "guest";
};
nixosModules = [
  ({ pkgs, ... }: {
    xdg.portal = {
      enable = true;
      extraPortals = [ pkgs.xdg-desktop-portal-gtk ];
      config.common."org.freedesktop.impl.portal.FileChooser" = [ "gtk" ];
    };
  })
];
```

Nook tries the listed pickers in order. To prefer another one, such as
Luciole, add its package to `extraPortals` and put its name before `"gtk"`.

Set `portals.fileChooser = "ask";` to choose Guest, Host or Cancel for
each request. Enter confirms the focused button and Escape cancels.
Focus starts on Guest and follows your last explicit choice until the
instance stops. Only this mode installs the GTK dialog helper.

`portals.openUri` decides where links open and also defaults to `"host"`.
Use `"guest"` for the sandbox's own default application, or `"ask"` to
choose Guest, Host or Cancel for each link. For example, this opens links
in the sandbox's Firefox:

```nix
portals = {
  enable = true;
  openUri = "guest";
};
packages = [ pkgs.firefox ];
nixosModules = [
  {
    xdg.mime.defaultApplications = {
      "x-scheme-handler/http" = "firefox.desktop";
      "x-scheme-handler/https" = "firefox.desktop";
    };
  }
];
```

Nook looks up the default application for every link, so changes inside
the sandbox apply at once. To see it, run
`gio mime x-scheme-handler/https` in the sandbox. If there is none or it
can't be started, the link opens on the host. Applications that D-Bus starts
have a minute for that. A link that an application sends back to the portal
over and over ends up on the host too.

Ask shows the link and the application. Focus starts on Guest and follows
your last explicit choice for that application until the instance stops. So
web links that open in Firefox share one choice, and mail links that open in
Thunderbird have their own.

This covers links that programs send to the desktop portal, as `xdg-open`
does and with it Chromium and Electron. Some programs start an application
themselves: those using GLib for it, such as Firefox and GTK 3 applications,
open the sandbox's default application in every mode if there is one, and many
terminal programs run `$BROWSER` if it is set. Files and folders that
programs pass to the portal's OpenURI interface still open on the host.

Guest and Ask, for files or links, use the guest session bus for
applications. If `hostSessionBus = true;`, the filtered host bus remains
available at `unix:path=/run/host/session-bus` for explicit connections.
Applications looking for the host keyring on their default bus may need host
mode. If no guest picker starts, Nook opens the host picker. It logs such
failures, and those of links, in the guest at
`$XDG_STATE_HOME/nook/portals.log` (normally
`~/.local/state/nook/portals.log`). Cancel stops the request.

Host appearance settings are inherited separately by default. Disable
`inheritAppearance` to turn off that connection when interactive portals are
disabled. The direct host session bus is enabled by default. Keeping the guest
UID equal to the host UID avoids an
[`xdg-dbus-proxy` authentication mismatch](https://github.com/flatpak/xdg-dbus-proxy/issues/75)
for ordinary D-Bus clients and Nook's portal bridges. An explicitly different
`programs.nook.guest.uid` can still trigger that mismatch; use the default UID
when a profile needs those connections.
Nook's ID-mapped home mount still presents the host owner's files as the guest
owner. `nix = true` grants untrusted-client access to the host Nix daemon.
The broker strips trusted-user authority even when the owner is trusted by the
host daemon. Home Manager activation does not need that connection:
`homeManagerModules` alone leave the daemon unreachable, and Nix inside such a
guest can evaluate but not use a store. `podman = true` enables rootless Podman
inside the instance. Nook remounts `/proc` by default so nested Podman and
bubblewrap runtimes can mount procfs. Set `remountProcfs = false` in a profile
that does not need them; this keeps nspawn's masked procfs view.

Networking uses a separate namespace and pasta. Guest loopback is independent
of host loopback, and automatic port forwarding is disabled in both directions.
`networkArgs` adds options after those safe defaults, so an explicit mapping
does not re-enable pasta's automatic forwarding for unrelated protocols or
directions. nook doesn't open ports in the host's firewall; see
[Settings of your own](#settings-of-your-own) for a sandbox that asks the host
to. Use `network = false` to disable network access. See
[architecture and configuration](docs/architecture.md) for the D-Bus policies,
storage model, permissions, and troubleshooting commands.

### Selective device forwarding

Use `deviceRules` for trusted peripherals. For example, to give a development
sandbox access to the vendor interface of a composite USB device while leaving
its keyboard interface out of the sandbox:

```nix
programs.nook.sandboxes.dev.deviceRules = [
  {
    subsystem = "hidraw";
    vendor = "6603";
    product = "1007";
    interface = "00";
    access = "read-write";
  }
];
```

- `input` selects `/dev/input/event*` and `js*` nodes classified by host udev
  as joysticks. Nook excludes keyboard and pointer classifications, relative
  motion and key codes outside the controller button ranges. Some controllers
  with extra media keys will therefore be skipped.
- `hidraw` selects `/dev/hidraw*` nodes. Use the USB interface number to
  distinguish interfaces on the same device.
- `usb` selects whole devices under `/dev/bus/usb`. This grants access to
  **all** interfaces, so the `interface` option is rejected.

For `hidraw` and `usb`, specify both four-digit hexadecimal USB IDs or a
nonempty set of exact `properties` matches. Inspect properties with
`udevadm info --query=property --name=/dev/hidraw0`. All fields within one
rule must match. Grants add up across rules and other device options, so
remove broader device paths and patterns first.

Access defaults to `"read"`. Use `"read-write"` for output such as rumble.
The owner must already have the requested host permissions. Nook checks
devices at startup and periodically for hotplug and permission changes.
Restart running instances after changing rules. Removing a node does not
close open descriptors, and device numbers can be reused between scans.

These are real host devices. Writable event nodes can send supported events
to host applications. Granting `/dev/uinput` separately allows creating
virtual keyboards and mice on the host. Read access can still allow
device-specific ioctls. A rule limits guest access to nodes, but does not
authenticate hardware or prevent the host from using other interfaces.

## Security

You are responsible for the code you run and the access you give it. Shared
mounts, devices, the host Nix daemon, and desktop services expose parts of the
host to sandboxed programs. Direct Wayland access includes all globals exposed
by the compositor, potentially including clipboard, screen-capture and desktop
control protocols. Direct audio sockets rely on the host PipeWire/PulseAudio
policy. Configuration and environment values are stored in the world-readable
Nix store and must not contain secrets.

Host helpers that read guest data, such as the desktop entry sync and
instance deletion, restrict themselves with Landlock before they touch it.
Set `programs.nook.landlock = "required"` to make them fail on kernels
without Landlock instead of running unrestricted. What they deny depends on
the running kernel's Landlock ABI, also with `"required"`; see
[architecture](docs/architecture.md#landlock-for-host-helpers).

Instances share the host kernel, and Nook does not currently install CPU,
memory, I/O or process ceilings for them. Treat hostile workloads as capable of
kernel attack and host resource exhaustion. Review the configuration before
using it for untrusted code, and keep backups of data you care about.

Nook is experimental. I provide no guarantee of security, isolation, correctness,
or protection against data loss. Use it at your own risk; the license's warranty
and liability terms apply.

## Development

See [development and tests](docs/development.md) for the Rust environment, native
tests, Miri, and NixOS VM integration tests, and
[startup measurements](docs/benchmarks.md) for profiling tools and recorded results.

Run `./scripts/update-screenshot` to regenerate the image above. It renders KGX
on a private virtual display with sample profiles and metrics.

## AI assistance

Most of Nook's code and documentation was written with AI assistance. It grew
out of a personal NixOS configuration, where development included desktop use,
Rust tests, Miri, and headless VM tests. The [development notes](docs/development.md)
distinguish checks on this extraction from earlier testing. Desktop dialogs,
GPU applications, and hardware still need testing on the system where you use them.

## Credits

Nook started as a [NixPak](https://github.com/nixpak/nixpak) configuration. NixPak
provided the foundation for the original setup and shaped how applications,
mounts, and desktop access were configured. Thanks to its authors and contributors.
