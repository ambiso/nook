# Per-sandbox nixpkgs overlays: they reach the guest system and the package set
# that `shell` and `packages` definitions written as functions get, not the
# owner's pkgs, and defaults apply them to every sandbox. Plain `shell` and
# `packages` definitions keep working and are warned about only in a sandbox
# with overlays or a nixpkgs of its own. The options' values stay the package
# and the list. A sandbox without overlays uses the owner's pkgs unchanged,
# and `pkgs` stays usable in a sandbox's imports. With `inheritPkgs = false`,
# a sandbox has a nixpkgs of its own (cross-compiled like the owner's),
# without the owner's overlays, with the owner's written config (Home
# Manager's, else the host's).
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  marker = name: final: prev: { ${name} = prev.writeText name name; };
  # `nook` is programs.nook's definition, or a function of the Home Manager
  # config that returns it. `nixpkgs` is the host's nixpkgs module (the
  # test's pkgs by default), `useGlobalPkgs` whether alice's home uses the
  # host's pkgs, `home` more of alice's Home Manager configuration.
  evaluateWith =
    {
      nixpkgs ? {
        nixpkgs.pkgs = pkgs;
      },
      system ? pkgs.stdenv.hostPlatform.system,
      useGlobalPkgs ? true,
      home ? { },
    }:
    nook:
    import "${pkgs.path}/nixos/lib/eval-config.nix" {
      inherit system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        nixpkgs
        {
          system.stateVersion = "26.05";
          users.users.alice = {
            isNormalUser = true;
            group = "alice";
          };
          users.groups.alice = { };
          home-manager.useGlobalPkgs = useGlobalPkgs;
          home-manager.users.alice =
            { config, ... }:
            {
              imports = [ home ];
              home.stateVersion = "26.05";
              programs.nook = {
                enable = true;
              }
              // (if builtins.isFunction nook then nook config else nook);
            };
        }
      ];
    };
  evaluate = evaluateWith { };
  # A module of a sandbox that uses an overlaid package for its packages
  # and in the guest system.
  uses = name: {
    gpu = false;
    audio = false;
    inheritAppearance = false;
    packages = pkgs: [ pkgs.${name} ];
    nixosModules = [
      (
        { pkgs, ... }:
        {
          environment.etc.${name}.source = pkgs.${name};
        }
      )
    ];
  };

  perSandbox = evaluate {
    sandboxes.with-overlay = {
      imports = [ (uses "nook-overlay-marker") ];
      overlays = [
        (marker "nook-overlay-marker")
        # A shell only the overlay provides.
        (final: prev: { nook-overlay-shell = prev.zsh; })
      ];
      shell = pkgs: pkgs.nook-overlay-shell;
    };
    sandboxes.without = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
    };
  };
  # A sandbox whose imports depend on `pkgs`, as profiles could before
  # overlays existed: `pkgs` must stay available during import resolution.
  pkgsImports = evaluate {
    sandboxes.pkgs-imports =
      { pkgs, ... }:
      {
        imports = lib.optional pkgs.stdenv.hostPlatform.isLinux {
          gpu = false;
          audio = false;
          inheritAppearance = false;
        };
        overlays = [ (marker "nook-imports-marker") ];
      };
  };

  # Plain values: supported, and only warned about with overlays.
  plain = evaluate {
    sandboxes.plain-with-overlay = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      overlays = [ (marker "nook-plain-marker") ];
      packages = [ pkgs.hello ];
      shell = pkgs.bashInteractive;
    };
    sandboxes.plain-empty-with-overlay = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      overlays = [ (marker "nook-plain-marker") ];
      packages = [ ];
    };
    sandboxes.plain-without-overlays = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      packages = [ pkgs.hello ];
      shell = pkgs.bashInteractive;
    };
  };
  plainSandboxes = plain.config.home-manager.users.alice.programs.nook.sandboxes;
  warningsOf = sandbox: plainSandboxes.${sandbox}._warnings;

  # The values of `packages` and `shell` are the list and the package, as
  # before they took functions: another sandbox can reuse them.
  reuse = evaluate (config: {
    sandboxes.dev = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      packages = [ pkgs.hello ];
    };
    sandboxes.ci = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      packages = config.programs.nook.sandboxes.dev.packages ++ [ pkgs.git ];
      shell = config.programs.nook.sandboxes.dev.shell;
    };
    # A sandbox's packages may hold its own shell, read from either config.
    sandboxes.own-shell = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      overlays = [ (final: prev: { nook-own-shell = prev.zsh; }) ];
      shell = pkgs: pkgs.nook-own-shell;
      packages = [ config.programs.nook.sandboxes.own-shell.shell ] ++ [ pkgs.git ];
    };
    sandboxes.own-shell-inner =
      { config, ... }:
      {
        gpu = false;
        audio = false;
        inheritAppearance = false;
        packages = pkgs: [
          config.shell
          pkgs.git
        ];
      };
  });
  reuseSandboxes = reuse.config.home-manager.users.alice.programs.nook.sandboxes;

  sandboxes = perSandbox.config.home-manager.users.alice.programs.nook.sandboxes;
  guest = sandboxes.with-overlay._container;

  withDefaults = evaluate {
    defaults.overlays = [ (marker "nook-default-marker") ];
    sandboxes.one = uses "nook-default-marker";
    sandboxes.two = uses "nook-default-marker";
  };
  defaultSandboxes = withDefaults.config.home-manager.users.alice.programs.nook.sandboxes;

  # A sandbox's own nixpkgs (`inheritPkgs = false`). The owner's pkgs have
  # an overlay that counts how often it applied, as a host overlay a guest
  # module adds again would (stylix's).
  counting = _final: prev: { nook-overlay-count = (prev.nook-overlay-count or 0) + 1; };
  # The guest reports its pkgs in /etc (the sandbox's _container is its
  # config, not its evaluation).
  reportsPkgs = {
    gpu = false;
    audio = false;
    inheritAppearance = false;
    nixosModules = [
      (
        { pkgs, ... }:
        {
          environment.etc.nook-pkgs.text = builtins.toJSON {
            count = pkgs.nook-overlay-count or 0;
            owner-marker = pkgs ? nook-owner-marker;
            config = pkgs.config.nook-test-config or null;
            matchers = lib.length pkgs.config.problems.matchers;
            hello = builtins.unsafeDiscardStringContext pkgs.hello.outPath;
            hello-system = pkgs.hello.system;
            # Where the 32-bit package set runs: i686 in a native x86_64 set
            # (an equal crossSystem made it x86_64, an i686-to-x86_64 cross).
            i686-host =
              if pkgs.stdenv.hostPlatform.isx86_64 then pkgs.pkgsi686Linux.stdenv.hostPlatform.system else null;
          };
        }
      )
    ];
  };
  # The guest system adds the owner's overlay again, as stylix's module does.
  guestAddsCounting = {
    imports = [ reportsPkgs ];
    nixosModules = [ { nixpkgs.overlays = [ counting ]; } ];
  };
  # The owner's nixpkgs, written in the NixOS host's configuration.
  ownerNixpkgs = {
    nixpkgs.hostPlatform = pkgs.stdenv.hostPlatform.system;
    nixpkgs.config.nook-test-config = "host";
    nixpkgs.overlays = [
      counting
      (marker "nook-owner-marker")
    ];
  };
  ownPkgs = evaluateWith { nixpkgs = ownerNixpkgs; } {
    sandboxes.inherited = guestAddsCounting;
    sandboxes.own = {
      imports = [ guestAddsCounting ];
      inheritPkgs = false;
    };
    sandboxes.own-with-overlay = {
      imports = [ (uses "nook-overlay-marker") ];
      inheritPkgs = false;
      overlays = [ (marker "nook-overlay-marker") ];
    };
    sandboxes.own-config = {
      imports = [ reportsPkgs ];
      inheritPkgs = false;
      nixpkgsConfig.nook-test-config = "sandbox";
    };
    # Plain values keep the owner's packages: warned about, overlays or not.
    sandboxes.own-plain = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      inheritPkgs = false;
      packages = [ pkgs.hello ];
      shell = pkgs.bashInteractive;
    };
  };
  ownSandboxes = ownPkgs.config.home-manager.users.alice.programs.nook.sandboxes;
  ownerPkgs = ownPkgs._module.args.pkgs;
  guestPkgs =
    sandboxes: sandbox:
    builtins.fromJSON sandboxes.${sandbox}._container.environment.etc.nook-pkgs.text;

  # Home Manager's nixpkgs.config comes first (without useGlobalPkgs).
  homeManagerConfig =
    evaluateWith
      {
        nixpkgs = ownerNixpkgs;
        useGlobalPkgs = false;
        home.nixpkgs.config.nook-test-config = "home";
      }
      {
        sandboxes.own = reportsPkgs // {
          inheritPkgs = false;
        };
      };

  # A standalone home on another distribution: no NixOS host.
  standalone =
    homeConfig:
    (home-manager.lib.homeManagerConfiguration {
      inherit pkgs;
      modules = [
        (import ../nix/home-manager.nix { inherit home-manager; })
        homeConfig
        {
          home.username = "alice";
          home.homeDirectory = "/home/alice";
          home.stateVersion = "26.05";
          programs.nook.enable = true;
          programs.nook.sandboxes.own = reportsPkgs // {
            inheritPkgs = false;
          };
        }
      ];
    }).config.programs.nook.sandboxes;

  # An owner built on x86_64-linux for aarch64-linux: its packages are
  # cross-compiled, and so are the sandbox's own.
  cross =
    evaluateWith
      {
        nixpkgs = {
          nixpkgs.buildPlatform = "x86_64-linux";
          nixpkgs.hostPlatform = "aarch64-linux";
        };
        system = null;
      }
      {
        sandboxes.own = reportsPkgs // {
          inheritPkgs = false;
        };
      };

  cases = {
    guest-system = guest.environment.etc ? nook-overlay-marker;
    values-are-packages =
      lib.any (p: p.name or null == "nook-overlay-marker") sandboxes.with-overlay.packages
      && sandboxes.with-overlay.shell == pkgs.zsh
      && sandboxes.without.shell == pkgs.fish
      && sandboxes.without.packages == [ ];
    values-reusable =
      reuseSandboxes.ci.packages == [
        pkgs.hello
        pkgs.git
      ]
      && reuseSandboxes.ci.shell == pkgs.fish
      && lib.elem pkgs.git reuseSandboxes.ci._container.users.users.alice.packages;
    own-shell-in-packages =
      reuseSandboxes.own-shell.packages == [
        pkgs.zsh
        pkgs.git
      ]
      && reuseSandboxes.own-shell._container.users.users.alice.shell == pkgs.zsh
      &&
        reuseSandboxes.own-shell-inner.packages == [
          pkgs.fish
          pkgs.git
        ]
      && builtins.isString reuseSandboxes.own-shell._profile.drvPath;
    profile-packages = lib.any (
      p: p.name or null == "nook-overlay-marker"
    ) guest.users.users.alice.packages;
    shell = !(pkgs ? nook-overlay-shell) && guest.users.users.alice.shell == pkgs.zsh;
    functions-not-warned = sandboxes.with-overlay._warnings == [ ];
    plain-warned =
      map (w: lib.elemAt (lib.splitString " " w) 0) (warningsOf "plain-with-overlay") == [
        "programs.nook.sandboxes.plain-with-overlay.shell"
        "programs.nook.sandboxes.plain-with-overlay.packages"
      ];
    plain-warnings-reach-home-manager = lib.length plain.config.home-manager.users.alice.warnings == 2;
    plain-empty-not-warned = warningsOf "plain-empty-with-overlay" == [ ];
    plain-without-overlays-not-warned = warningsOf "plain-without-overlays" == [ ];
    plain-still-works =
      lib.elem pkgs.hello plainSandboxes.plain-without-overlays._container.users.users.alice.packages
      && plainSandboxes.plain-with-overlay._container.users.users.alice.shell == pkgs.bashInteractive;
    profile-evaluates = builtins.isString sandboxes.with-overlay._profile.drvPath;
    pkgs-dependent-imports =
      !pkgsImports.config.home-manager.users.alice.programs.nook.sandboxes.pkgs-imports.gpu;
    owner-unchanged = !(perSandbox._module.args.pkgs ? nook-overlay-marker);
    without-overlays-same-pkgs =
      sandboxes.without._container.system.build.toplevel.drvPath == (evaluate {
        sandboxes.without = {
          gpu = false;
          audio = false;
          inheritAppearance = false;
        };
      })
      .config.home-manager.users.alice.programs.nook.sandboxes.without._container.system.build.toplevel.drvPath;
    defaults-every-sandbox =
      defaultSandboxes.one._container.environment.etc ? nook-default-marker
      && defaultSandboxes.two._container.environment.etc ? nook-default-marker;
    # The owner's pkgs, with their overlays: a guest overlay that is also
    # the owner's applies twice.
    inherit-pkgs-default =
      (guestPkgs ownSandboxes "inherited").count == 2
      && (guestPkgs ownSandboxes "inherited").owner-marker;
    own-pkgs-without-owner-overlays = !(guestPkgs ownSandboxes "own").owner-marker;
    own-pkgs-guest-overlay-once = (guestPkgs ownSandboxes "own").count == 1;
    own-pkgs-own-overlays =
      ownSandboxes.own-with-overlay._container.environment.etc ? nook-overlay-marker
      && lib.any (p: p.name or null == "nook-overlay-marker") ownSandboxes.own-with-overlay.packages;
    own-pkgs-profile-evaluates = builtins.isString ownSandboxes.own-with-overlay._profile.drvPath;
    own-pkgs-same-store-paths = (guestPkgs ownSandboxes "own").hello == ownerPkgs.hello.outPath;
    # The config: Home Manager's, else the host's, else none; as written,
    # so nixpkgs processes it once (its default problem matchers aren't
    # doubled); nixpkgsConfig overrides it.
    own-pkgs-host-config = (guestPkgs ownSandboxes "own").config == "host";
    own-pkgs-home-manager-config =
      (guestPkgs homeManagerConfig.config.home-manager.users.alice.programs.nook.sandboxes "own").config
      == "home";
    own-pkgs-standalone-config =
      (guestPkgs (standalone { nixpkgs.config.nook-test-config = "home"; }) "own").config == "home";
    own-pkgs-standalone-no-config = (guestPkgs (standalone { }) "own").config == null;
    own-pkgs-config-processed-once =
      (guestPkgs ownSandboxes "own").matchers == lib.length ownerPkgs.config.problems.matchers;
    own-pkgs-config = (guestPkgs ownSandboxes "own-config").config == "sandbox";
    # A native owner's sandbox is native (its 32-bit set too), a
    # cross-compiled owner's is cross-compiled.
    own-pkgs-native =
      (guestPkgs ownSandboxes "own").i686-host == (
        if ownerPkgs.stdenv.hostPlatform.isx86_64 then
          ownerPkgs.pkgsi686Linux.stdenv.hostPlatform.system
        else
          null
      );
    own-pkgs-cross =
      (guestPkgs cross.config.home-manager.users.alice.programs.nook.sandboxes "own").hello-system
      == "x86_64-linux";
    # Plain values are warned about without overlays too.
    own-pkgs-plain-warned =
      map (w: lib.elemAt (lib.splitString " " w) 0) ownSandboxes.own-plain._warnings == [
        "programs.nook.sandboxes.own-plain.shell"
        "programs.nook.sandboxes.own-plain.packages"
      ];
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) cases);
in
if failed == [ ] then
  pkgs.runCommand "sandbox-overlays" { } "touch $out"
else
  throw "sandbox-overlays failed: ${lib.concatStringsSep ", " failed}"
