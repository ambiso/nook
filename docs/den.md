# Sandboxes with den

Nook has an optional module for [den](https://den.denful.dev). With it, a
sandbox is a den entity. You define it once as an aspect, and attach it to a
user the way a user is attached to a host. The sandbox's username, system and
hostname are never written down: they come from the owner and from nspawn.

Without den, nothing changes. The module is a separate flake output, and only
the files under `nix/den/` use the flake's `den` input.

## Import

Add nook next to your `nixpkgs`, `home-manager` and `den` inputs, and let it
follow all three:

```nix
inputs.nook = {
  url = "github:ambiso/nook/stable";
  inputs.nixpkgs.follows = "nixpkgs";
  inputs.home-manager.follows = "home-manager";
  inputs.den.follows = "den";
};
```

den itself has no inputs: it uses your flake's `nixpkgs` and `home-manager`.
With these `follows`, den, nook and your configuration all use the same ones
(see [Home Manager input](#home-manager-input)). nook's `den` input is only
used by nook's own checks.

Then import the module, in a flake-parts module next to den's:

```nix
imports = [ inputs.den.flakeModule inputs.nook.flakeModules.den ];
```

Owners need Home Manager (`classes = [ "homeManager" ]`), because nook
configures sandboxes in the owner's home. Add it yourself; if it's missing,
evaluation stops with an error that tells you to.

## Declare a sandbox

A sandbox belongs to a user, and you declare it on that user, the same way a
user is declared on a host:

```nix
# NixOS: nook's NixOS module is added because alice owns sandboxes
den.hosts.x86_64-linux.laptop.users.alice = {
  classes = [ "homeManager" ];
  sandboxes.steam = { };
  sandboxes.dev = { };
  sandboxes.tiny.userClasses = [ "user" ];   # no Home Manager in this guest
};

# standalone Home Manager (Arch etc.): nook's Home Manager module and
# programs.nook.hostIntegration are turned on. Not for a home bound to one of
# your den hosts (`"alice@laptop"`): declare the sandboxes on that host's user.
# A home named after a host den doesn't declare (`"alice@archbox"`) is fine.
den.homes.x86_64-linux.alice.sandboxes.steam = { };
```

- `userClasses` are the classes of the guest's only user, the owner, as for
  any den user. The default, `[ "user" "homeManager" ]`, gives the guest user a
  Home Manager home. It is on by default because an owner already uses Home
  Manager (nook needs it), so the aspects a sandbox reuses likely carry
  `homeManager` content. With `[ "user" ]`, the guest has no Home Manager at all,
  like plain nook without `homeManagerModules`, and `homeManager` content for
  the guest user is dropped.
- A user or home without sandboxes gets nothing from nook. No host includes a
  nook aspect.
- The same sandbox works on x86_64 and aarch64 hosts: the guest uses the
  owner's system.
- `sandboxes.<name>.aspect` defaults to `den.aspects."nook:<name>"`, like a host's
  `aspect`.
- A sandbox entry takes what a host declaration takes, except `system`,
  `users` and a hostname. Options you add with `den.schema.host.imports` are
  available there, so `sandboxes.steam.settings.foo = …` sets the guest's
  `host.settings.foo`.
- Names are 1-24 lowercase letters, digits or hyphens.

## Define what's in it

Each declared sandbox becomes a small den host of its own, the guest. The guest
has exactly one user: the owner (alice above), under the same name. The guest
is configured with den's rules for hosts and users
([What lands where](https://den.denful.dev/explanation/where-config-lands/#what-lands-where)),
and its aspects have the same names as a host's and a user's, with a `nook:`
prefix, so they never mix with your real hosts and users. For a sandbox
`steam` owned by `alice`:

| You write                                    | It reaches                                       | Named like den's      |
| -------------------------------------------- | ------------------------------------------------ | --------------------- |
| `den.aspects."nook:steam"`                   | the guest system of every `steam`                | `<host>`              |
| `den.aspects."nook:steam".provides.to-users` | the guest user of every `steam`, whoever owns it | `<host>.provides.to-users` |
| `den.aspects."nook:alice"`                   | alice's guest user in every sandbox she owns     | `<user>`              |
| `den.aspects."nook:alice@steam"`             | alice's guest user in every `steam` she owns     | `<user>@<host>`       |
| `den.aspects."nook:steam".alice`             | the same as `"nook:alice@steam"`                 | `<host>.<user>`       |

As for den's users, the guest user gets every one of its aspects that exists.
The unprefixed `den.aspects.alice` and `den.aspects.steam` never reach a
sandbox: they are your real user and a real host. A declaration can still point
the sandbox at another aspect with `sandboxes.<name>.aspect`.

One name, one aspect, as in den: a sandbox and an owner with the same name
share `"nook:<name>"`, just as den's `den.aspects.<name>` serves both a host and
a user with that name. A sandbox `dev` and a user `dev` both get
`den.aspects."nook:dev"`: its `nixos` part in the sandbox `dev`, and its user
parts (`homeManager`, `nook`, …) in every sandbox `dev` owns. nook keeps den's
rule rather than invent its own (such as `"nook:dev@*"`), so the names read the
same as den's. If the overlap is unwanted, name the sandbox differently from
its owners, or point it at another aspect with `sandboxes.<name>.aspect`.

### Recommended: fan out, and admit the user

```nix
den.aspects."nook:steam" = {
  includes = [
    den.aspects.desktop               # guest system
    den.batteries.user-aspects        # the guest user may change the guest system
  ];
  provides.to-users.includes = [ den.aspects.gaming ];   # the guest user
};
```

Written this way, the sandbox doesn't name its owner, so any user can declare
`sandboxes.steam`. Nothing here is added for you:

- `provides.to-users` is den's own host-to-users fan-out, which every den host
  has. It isn't a battery.
- `den.batteries.user-aspects` lets the guest user's own aspects
  (`"nook:alice"`, `"nook:alice@steam"`) change the guest system. It is up to
  the sandbox, as on a real host. The bare form (without `users`) is fine
  here: a guest has no other users.

### One owner's additions

```nix
# alice's guest user in every steam she owns, on every host
den.aspects."nook:alice@steam" = {
  includes = [ den.aspects.streaming ];
  homeManager.programs.obs-studio.enable = true;
};

# alice's guest user in every sandbox she owns
den.aspects."nook:alice".includes = [ den.aspects.shell ];
```

These reach no one else's guest user. Their `nixos` parts land in the guest
system only if the sandbox admits its user (`den.batteries.user-aspects`
above).

### Where a part lands

An aspect with a `nixos` part goes into the guest system with a plain include:

```nix
den.aspects.example.nixos = { … };
den.aspects."nook:steam".includes = [ den.aspects.example ];
```

| `example` has …       | in `"nook:steam".includes`         | in `"nook:steam".provides.to-users.includes` | in `"nook:alice@steam".includes`     |
| --------------------- | ---------------------------------- | -------------------------------------------- | ------------------------------------ |
| `nixos`               | guest system                       | guest system                                 | guest system, if the user is admitted |
| `homeManager`, `user` | dropped, unless `example` fans out | guest user                                   | guest user                           |
| `nook`                | runtime options                    | runtime options, if the user is admitted      | runtime options, if the user is admitted |

## Defaults for many sandboxes

Two ways work, and you can mix them.

**An aspect in every sandbox.** Add it to the sandbox schema:

```nix
den.schema.sandbox.includes = [ den.aspects.sandbox-defaults ];
```

It is part of every sandbox, wherever the sandbox is used. It reaches the
guest system and fans out to the guest user like any host aspect, so it can
carry `nixos`, `homeManager`, `user` and `nook` content.

**nook's `programs.nook.defaults`.** It applies to every sandbox in the owner's
home, so you choose which sandboxes it reaches by choosing the aspect that
sets it:

```nix
# every user's sandboxes on my-host
den.aspects.my-host.provides.to-users.includes = [ den.aspects.my-host-sandboxes ];
den.aspects.my-host-sandboxes.homeManager.programs.nook.defaults.devices = [ "/dev/kvm" ];

# alice's sandboxes on my-host only
den.aspects.my-host.alice.includes = [ den.aspects.alice-on-my-host ];
den.aspects.alice-on-my-host.homeManager.programs.nook.defaults.dnsSearch = [ "lan" ];

# alice's sandboxes on every host
den.aspects.alice.homeManager.programs.nook.defaults.environment.EDITOR = "vim";
```

`programs.nook` exists only where nook was added: on NixOS hosts where some
user owns sandboxes (for all users there), and in standalone homes that own
sandboxes. Setting it anywhere else is an evaluation error.

| You want …                                     | Use                                                    |
| ---------------------------------------------- | ------------------------------------------------------ |
| the same content in every sandbox              | either: `den.schema.sandbox.includes`, or `defaults` set in every owner's home |
| content only on one host, or for one user      | `programs.nook.defaults` from that host's or user's aspect |
| den aspects in the guest (`nixos`, `homeManager`) | `den.schema.sandbox.includes`; with `defaults`, as `nixosModules` / `homeManagerModules` |

An aspect in every sandbox can still depend on where the sandbox runs, through
`sandbox.ownerHost` and `sandbox.ownerUser` (see below), for example by
reading a setting of the real host. `defaults` instead puts the decision in the
host's or user's aspect, without touching the sandbox's own aspects.

## The `nook` class

The `nook` class sets the sandbox's runtime options
(`programs.nook.sandboxes.<name>` in the owner's home). It takes every
per-sandbox option: they are declared, with their descriptions, in the
`options` of `profileModule` in [`nix/home-manager.nix`](../nix/home-manager.nix).
The README's [profile examples](../README.md#3-define-profiles-and-rebuild-nixos)
show them in use.

Any aspect in the sandbox can use it, so a feature brings the access it
needs. From the user side, fanned out or in `"nook:alice@steam"`, it counts
only if the sandbox admits its user (`den.batteries.user-aspects`), as in
the recommended setup.

```nix
den.aspects.gaming.nook = {
  startX = true;
  devicePatterns = [ "/dev/hidraw*" ];
};
den.aspects.dev.nook = {
  nix = true;
  podman = true;
  devices = [ "/dev/kvm" ];
};
```

`nook` modules get the owner's Home Manager config as `ownerConfig`, for
values copied from the owner:

```nix
# every sandbox gets the owner's git name
den.schema.sandbox.includes = [ den.aspects.sandbox-defaults ];

den.aspects.sandbox-defaults.nook =
  { ownerConfig, ... }:
  {
    homeManagerModules = [
      { programs.git.settings.user.name = ownerConfig.programs.git.settings.user.name; }
    ];
  };
```

A `nook` key on an aspect outside a sandbox does nothing.

## What a sandbox needs on its host: quirks

A sandbox changes nothing outside itself, except through nook's own settings
(the `nook` class). No `nixos` or `homeManager` part of a sandbox reaches its
owner or the owner's host.

Some sandboxes still need something there, most often a port: an app in the
sandbox listens, the sandbox forwards the port (`nook.networkArgs`), and the
host has to open it in its firewall. That moves as data, through a
[quirk](https://den.denful.dev/guides/quirks/), and only through a policy you write. nook
forwards nothing itself; it makes a sandbox's quirk records readable:

```nix
den.lib.nook.sandboxQuirks { inherit host user; } "firewall"
# => { steam = [ { udp = [ 50509 ]; } ]; dev = [ ]; }
```

It takes a policy's context (`host` and `user`, or a standalone `home`) and
returns, per sandbox of that owner, the records its aspects emit for the
quirk, from the guest system and the guest user alike. Each record is what a
consumer inside the sandbox gets: a list gives one record per element, and a
record written as a function of `{ host, user, sandbox, ... }` is applied in the
sandbox, so its `host` is the guest. A record that needs the guest's `config`
or `pkgs` can't be read outside it. The guest user's records come from its own
aspects (`"nook:<owner>@<sandbox>"` and the others below); what the sandbox fans
out to it (`provides.to-users`) is among them only where the sandbox admits its
user (`den.batteries.user-aspects`), as in step 1.

A complete example, with the data visible at each step:

```nix
# A quirk for firewall ports, and its consumer on every host.
den.quirks.firewall.description = "ports an aspect needs open";
den.schema.host.includes = [ den.aspects.firewall ];
den.aspects.firewall.nixos =
  { firewall, lib, ... }:
  {
    networking.firewall.allowedUDPPorts = lib.concatMap (f: f.udp or [ ]) firewall;
  };

# 1. In the sandbox: the app listens, the sandbox forwards the port, and the
#    port is a firewall record (the guest's own firewall opens it too).
den.aspects.vtubing = {
  homeManager.programs.obs-studio.enable = true;
  nook.networkArgs = [ "-u" "0.0.0.0/50509" ];
  firewall.udp = [ 50509 ];
};
den.aspects."nook:steam" = {
  includes = [ den.batteries.user-aspects ];
  provides.to-users.includes = [ den.aspects.vtubing ];
};

# 2. Your policy: the steam sandbox's firewall records join its owner's scope.
den.policies.sandbox-ports =
  { host, user, ... }:
  lib.imap0 (
    i: record:
    den.lib.policy.include {
      name = "sandbox-port-steam-${toString i}";
      firewall = record;
    }
  ) ((den.lib.nook.sandboxQuirks { inherit host user; } "firewall").steam or [ ]);

# 3. Your pipe: a user's firewall records go to the user's host.
den.policies.expose-ports =
  { user, ... }:
  [ (den.lib.policy.pipe.from "firewall" [ den.lib.policy.pipe.expose ]) ];

den.schema.user.includes = [
  den.policies.sandbox-ports
  den.policies.expose-ports
];
```

Every step is something you wrote, and each answers one question:

- which data a sandbox offers: the quirks its aspects emit (step 1);
- which of it the owner takes: your policy picks the quirk, and here the
  sandbox (step 2);
- what reaches the host: your pipe, as for any of the user's own quirks
  (step 3).

Quirks you don't forward stay in the sandbox. In a standalone home, step 2
reads `den.lib.nook.sandboxQuirks { inherit home; }` and the records stay in
the home.

## What aspects see in a sandbox

Three entities are in scope, so aspects choose by their arguments:

- `host` is the guest system. `host.isSandbox` is `true` there and `false` on
  real hosts. `den.schema.host.includes` reaches guests too.
- `user` is the guest user. Its `userName` is the owner's. Its aspects are
  `"nook:<owner>"`, `"nook:<owner>@<sandbox>"` and `"nook:<sandbox>".<owner>`,
  plus what the sandbox fans out and `den.schema.user.includes`. The owner's
  own `den.aspects.<owner>` doesn't reach it.
- `sandbox` is the sandbox (`sandbox.name`). `({ sandbox, ... }: …)` includes
  apply only in sandboxes.
  - `sandbox.ownerUser` is the real user who owns it. For a standalone home,
    it is the user den binds for the home.
  - `sandbox.ownerHost` is the real host it runs on. For a standalone home,
    it is den's record (`{ name, system }`) of the host named by `user@host`,
    or `null`.

`host` and `user` stay the guest's own. A sandbox that should depend on where
it runs asks its owner:

```nix
den.aspects."nook:steam".includes = [
  ({ sandbox, ... }: lib.optionalAttrs (sandbox.ownerHost.settings.gpu or false) {
    includes = [ den.aspects.gpu-tools ];
  })
];
```

Reading the owner makes a sandbox depend on where it runs again, so prefer
values the host or user sets (settings, host options) over checking names.

```nix
# a part that only makes sense on a real machine
den.aspects.audio.includes = [
  ({ host, ... }: lib.optionalAttrs (!host.isSandbox) { includes = [ den.aspects.audio.pipewire ]; })
];
```

## Filled in by the module

- the guest user's name, and the guest's system, from the owner
- an empty `networking.hostName`, so nspawn names the guest
  `<sandbox>-<instance>`
- nook's `homeManager` switch (`programs.nook.sandboxes.<name>.homeManager`),
  from `userClasses`: with `"homeManager"` (the default), den's Home Manager
  integration is folded into the guest
- the guest account's home directory (and its Home Manager `homeDirectory`):
  the owner's, forced, so a guest user aspect like `den.batteries.define-user`
  (which assumes `/home/<name>`) can't move it

## Sandboxes don't add hosts

A guest is a den host while den resolves it, but it is not one of your hosts:
it never appears in `den.hosts`, and a sandbox doesn't create one. So:

- there is no `nixosConfigurations` entry for a sandbox, and a guest isn't
  built or evaluated on its own;
- anything that walks `den.hosts` doesn't see sandboxes, for example a policy
  that collects data from every host in the fleet.

Inside the guest, den works as on any host: `den.schema.host.includes` and the
guest's own aspects apply. To look at a guest, go through its owner:

```sh
nix eval .#nixosConfigurations.laptop.config.home-manager.users.alice.programs.nook.sandboxes.steam._container.<option>
```

## Home Manager input

den and nook must use the same Home Manager. Both import its NixOS module into
the guest: den through your flake's `home-manager` input, nook through its own.
Two different revisions conflict. `inputs.nook.inputs.home-manager.follows =
"home-manager"` (see [Import](#import)) makes them one.

## Example: the README's profiles with den

The five profiles from the README's
[NixOS example](../README.md#3-define-profiles-and-rebuild-nixos), written for
den. Runtime options go in the `nook` class. The guest user's packages and home
go in den's own `user` and `homeManager` classes, fanned out to whoever owns
the sandbox.

```nix
{ den, lib, ... }:
{
  den.hosts.x86_64-linux.my-host.users.alice = {
    classes = [ "homeManager" ];
    sandboxes = {
      dev = { };
      zotero = { };
      steam = { };
      heroic = { };
      signal = { };
    };
  };

  # alice's account and home directory on my-host. nook gives every guest the
  # owner's home directory, so the account must exist (without it, the home is
  # /var/empty).
  den.aspects.alice.includes = [ den.batteries.define-user ];

  # The host, as in the README: unfree packages and graphics.
  den.aspects.my-host.nixos = {
    nixpkgs.config.allowUnfree = true;
    home-manager.useGlobalPkgs = true;
    hardware.graphics = {
      enable = true;
      enable32Bit = true;
    };
  };

  # Like programs.nook.defaults: in every sandbox.
  den.schema.sandbox.includes = [ den.aspects.sandbox-defaults ];
  den.aspects.sandbox-defaults.nook =
    { pkgs, ... }:
    {
      shell = lib.mkDefault pkgs.bashInteractive;
      hostSessionBus = lib.mkDefault false;
    };

  den.aspects."nook:dev" = {
    nook = {
      nix = true;
      podman = true;
      portals = true;
      startX = true;
      extraSystemCalls = [ "perf_event_open" ]; # Let perf profile guest processes.
      devices = [ "/dev/kvm" ];
    };
    provides.to-users.includes = [
      {
        user =
          { pkgs, ... }:
          {
            packages = with pkgs; [ git ripgrep rustup qemu perf ];
          };
      }
    ];
  };

  den.aspects."nook:zotero" = {
    nook = {
      guiEntryPoint = "/bin/zotero";
      desktopFile = "zotero.desktop";
      portals = true;
      audio = false;
      environment.MOZ_ENABLE_WAYLAND = "1";
      # Let a host browser's Zotero Connector reach this instance.
      networkArgs = [ "--tcp-ports" "127.0.0.1/23119" "--host-lo-to-ns-lo" ];
    };
    provides.to-users.includes = [
      {
        user =
          { pkgs, ... }:
          {
            packages = [ pkgs.zotero ];
          };
      }
    ];
  };

  den.aspects."nook:steam" = {
    nook = {
      guiEntryPoint = "/bin/steam";
      desktopFile = "steam.desktop";
      # Add host launchers for the game shortcuts Steam creates.
      exportDesktopEntries = true;
      startX = true;
      portals = true;
      devices = [ "/dev/input" "/dev/uinput" "/dev/bus/usb" ];
      devicePatterns = [ "/dev/hidraw*" ];
    };
    provides.to-users.includes = [
      {
        user =
          { pkgs, ... }:
          {
            packages = [ pkgs.steam ];
          };
        homeManager =
          { pkgs, ... }:
          {
            home.file.".icons/default".source = "${pkgs.kdePackages.breeze}/share/icons/breeze_cursors";
          };
      }
    ];
  };

  den.aspects."nook:heroic" = {
    nook = {
      guiEntryPoint = "/bin/heroic";
      desktopFile = "com.heroicgameslauncher.hgl.desktop";
      startX = true;
      portals = true;
      devices = [ "/dev/input" "/dev/uinput" "/dev/bus/usb" ];
      devicePatterns = [ "/dev/hidraw*" ];
    };
    provides.to-users.includes = [
      {
        user =
          { pkgs, ... }:
          {
            packages = [ pkgs.heroic ];
          };
      }
    ];
  };

  den.aspects."nook:signal" = {
    nook = {
      guiEntryPoint = "/bin/signal-desktop";
      desktopFile = "signal.desktop";
      portals = true;
      hostSessionBus = true;
      sessionBusPolicies."org.freedesktop.secrets" = "talk";
    };
    provides.to-users.includes = [
      {
        user =
          { pkgs, ... }:
          {
            packages = [ pkgs.signal-desktop ];
          };
      }
    ];
  };
}
```

Two differences from the README:

- The guest user's packages come from den's `user` class
  (`users.users.alice.packages` in the guest), as the README's `packages`
  option does. The nook option works here too: `nook.packages`.
- `homeManagerModules` becomes the guest user's `homeManager`: den configures
  the guest's Home Manager itself.

Keep the owner's `home.stateVersion` in alice's own aspect, as before. The
guest's home uses it as its default.
