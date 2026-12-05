# A sandbox's own `pkgs`: it reaches the guest system and the package set that
# `shell` and `packages` definitions written as functions get, not the owner's
# pkgs. Defaults set it for every sandbox, and a sandbox's own replaces
# theirs. Plain `shell` and `packages` definitions keep working and are warned
# about only in a sandbox with a `pkgs` of its own. The options' values stay
# the package and the list. A sandbox without one uses the owner's pkgs
# unchanged, and the `pkgs` argument stays usable in a sandbox's imports.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  marker = name: final: prev: { ${name} = prev.writeText name name; };
  # The owner's pkgs with overlays, as `pkgs.extend` makes them.
  extended = overlays: pkgs.extend (lib.composeManyExtensions overlays);
  # `nook` is programs.nook's definition, or a function of the Home Manager
  # config that returns it.
  evaluate =
    nook:
    import "${pkgs.path}/nixos/lib/eval-config.nix" {
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        {
          nixpkgs.pkgs = pkgs;
          system.stateVersion = "26.05";
          users.users.alice = {
            isNormalUser = true;
            group = "alice";
          };
          users.groups.alice = { };
          home-manager.useGlobalPkgs = true;
          home-manager.users.alice =
            { config, ... }:
            {
              home.stateVersion = "26.05";
              programs.nook = {
                enable = true;
              }
              // (if builtins.isFunction nook then nook config else nook);
            };
        }
      ];
    };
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
    sandboxes.with-pkgs = {
      imports = [ (uses "nook-overlay-marker") ];
      pkgs = extended [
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
  # sandboxes had a `pkgs` option: the argument must stay available during
  # import resolution.
  pkgsImports = evaluate {
    sandboxes.pkgs-imports =
      { pkgs, ... }:
      {
        imports = lib.optional pkgs.stdenv.hostPlatform.isLinux {
          gpu = false;
          audio = false;
          inheritAppearance = false;
        };
        pkgs = extended [ (marker "nook-imports-marker") ];
      };
  };

  # Plain values: supported, and only warned about with a `pkgs` of its own.
  plain = evaluate {
    sandboxes.plain-with-pkgs = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      pkgs = extended [ (marker "nook-plain-marker") ];
      packages = [ pkgs.hello ];
      shell = pkgs.bashInteractive;
    };
    sandboxes.plain-empty-with-pkgs = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      pkgs = extended [ (marker "nook-plain-marker") ];
      packages = [ ];
    };
    sandboxes.plain-without-pkgs = {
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
      pkgs = extended [ (final: prev: { nook-own-shell = prev.zsh; }) ];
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
  guest = sandboxes.with-pkgs._container;

  withDefaults = evaluate {
    defaults.pkgs = lib.mkDefault (extended [ (marker "nook-default-marker") ]);
    sandboxes.one = uses "nook-default-marker";
    sandboxes.two = uses "nook-default-marker";
  };
  defaultSandboxes = withDefaults.config.home-manager.users.alice.programs.nook.sandboxes;

  # A sandbox's own `pkgs` replaces the default's; plain values are warned
  # about with the default's too. A fresh nixpkgs import works as well.
  overridden = evaluate {
    defaults.pkgs = lib.mkDefault (extended [ (marker "nook-default-marker") ]);
    sandboxes.own = uses "nook-own-marker" // {
      pkgs = extended [ (marker "nook-own-marker") ];
    };
    sandboxes.plain = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      packages = [ pkgs.hello ];
      shell = pkgs.zsh;
    };
    sandboxes.fresh = uses "nook-fresh-marker" // {
      pkgs = import pkgs.path {
        inherit (pkgs.stdenv.hostPlatform) system;
        overlays = [ (marker "nook-fresh-marker") ];
      };
    };
  };
  overriddenSandboxes = overridden.config.home-manager.users.alice.programs.nook.sandboxes;

  # A package set for another platform than the owner's: the guest is
  # evaluated for its platform.
  otherSystem = if pkgs.stdenv.hostPlatform.system == "x86_64-linux" then "aarch64-linux" else "x86_64-linux";
  otherPlatform =
    (evaluate {
      sandboxes.other = bare // {
        pkgs = import pkgs.path { system = otherSystem; };
      };
    }).config.home-manager.users.alice.programs.nook.sandboxes.other;

  # Plain `shell` and `packages` in defaults: warned about in a sandbox with
  # a `pkgs` of its own, or with `pkgs` from defaults, not otherwise.
  plainDefaults = {
    shell = pkgs.zsh;
    packages = [ pkgs.hello ];
  };
  bare = {
    gpu = false;
    audio = false;
    inheritAppearance = false;
  };
  plainDefaultSandboxes =
    (evaluate {
      defaults = plainDefaults;
      sandboxes.own-pkgs = bare // {
        pkgs = extended [ (marker "nook-own-marker") ];
      };
      sandboxes.owners-pkgs = bare;
    }).config.home-manager.users.alice.programs.nook.sandboxes;
  plainDefaultsWithPkgs = evaluate {
    defaults = plainDefaults // {
      pkgs = extended [ (marker "nook-default-marker") ];
    };
    sandboxes.one = bare;
  };

  cases = {
    guest-system = guest.environment.etc ? nook-overlay-marker;
    values-are-packages =
      lib.any (p: p.name or null == "nook-overlay-marker") sandboxes.with-pkgs.packages
      && sandboxes.with-pkgs.shell == pkgs.zsh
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
    functions-not-warned = sandboxes.with-pkgs._warnings == [ ];
    plain-warned =
      map (w: lib.elemAt (lib.splitString " " w) 0) (warningsOf "plain-with-pkgs") == [
        "programs.nook.sandboxes.plain-with-pkgs.shell"
        "programs.nook.sandboxes.plain-with-pkgs.packages"
      ];
    plain-warnings-reach-home-manager = lib.length plain.config.home-manager.users.alice.warnings == 2;
    plain-empty-not-warned = warningsOf "plain-empty-with-pkgs" == [ ];
    plain-without-pkgs-not-warned = warningsOf "plain-without-pkgs" == [ ];
    plain-still-works =
      lib.elem pkgs.hello plainSandboxes.plain-without-pkgs._container.users.users.alice.packages
      && plainSandboxes.plain-with-pkgs._container.users.users.alice.shell == pkgs.bashInteractive;
    profile-evaluates = builtins.isString sandboxes.with-pkgs._profile.drvPath;
    pkgs-dependent-imports =
      !pkgsImports.config.home-manager.users.alice.programs.nook.sandboxes.pkgs-imports.gpu;
    owner-unchanged = !(perSandbox._module.args.pkgs ? nook-overlay-marker);
    without-pkgs-same-pkgs =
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
    sandbox-replaces-default =
      overriddenSandboxes.own._container.environment.etc ? nook-own-marker
      && !(overriddenSandboxes.own.pkgs ? nook-default-marker);
    # `pkgs` from defaults, plain values in the sandbox.
    default-pkgs-plain-warned =
      map (w: lib.elemAt (lib.splitString " " w) 0) overriddenSandboxes.plain._warnings == [
        "programs.nook.sandboxes.plain.shell"
        "programs.nook.sandboxes.plain.packages"
      ];
    # Plain values from defaults, `pkgs` in the sandbox or in defaults.
    default-plain-warned =
      map (w: lib.elemAt (lib.splitString " " w) 0) plainDefaultSandboxes.own-pkgs._warnings == [
        "programs.nook.sandboxes.own-pkgs.shell"
        "programs.nook.sandboxes.own-pkgs.packages"
      ]
      && plainDefaultSandboxes.owners-pkgs._warnings == [ ]
      &&
        map (
          w: lib.elemAt (lib.splitString " " w) 0
        ) plainDefaultsWithPkgs.config.home-manager.users.alice.programs.nook.sandboxes.one._warnings == [
          "programs.nook.sandboxes.one.shell"
          "programs.nook.sandboxes.one.packages"
        ];
    fresh-import =
      overriddenSandboxes.fresh._container.environment.etc ? nook-fresh-marker
      && lib.any (p: p.name or null == "nook-fresh-marker") overriddenSandboxes.fresh.packages
      && builtins.isString overriddenSandboxes.fresh._profile.drvPath;
    guest-platform =
      otherPlatform._container.nixpkgs.system == otherSystem;
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) cases);
in
if failed == [ ] then
  pkgs.runCommand "sandbox-pkgs" { } "touch $out"
else
  throw "sandbox-pkgs failed: ${lib.concatStringsSep ", " failed}"
