# Per-sandbox nixpkgs overlays: they reach the guest system and the package set
# that `shell` and `packages` definitions written as functions get, not the
# owner's pkgs, and defaults apply them to every sandbox. Plain `shell` and
# `packages` definitions keep working and are warned about only in a sandbox
# with overlays. The options' values stay the package and the list. A sandbox
# without overlays uses the owner's pkgs unchanged, and `pkgs` stays usable in
# a sandbox's imports. With `inheritPkgs = false`, a sandbox has a nixpkgs of
# its own, without the owner's overlays, and with the owner's config.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  marker = name: final: prev: { ${name} = prev.writeText name name; };
  # `nook` is programs.nook's definition, or a function of the Home Manager
  # config that returns it; `ownerPkgs` the host's (and, with useGlobalPkgs,
  # the owner's) pkgs.
  evaluateWith =
    ownerPkgs: nook:
    import "${pkgs.path}/nixos/lib/eval-config.nix" {
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        {
          nixpkgs.pkgs = ownerPkgs;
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
  evaluate = evaluateWith pkgs;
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
  # module adds again would (stylix's); and a config value of their own.
  counting = _final: prev: { nook-overlay-count = (prev.nook-overlay-count or 0) + 1; };
  ownerPkgs = import pkgs.path {
    localSystem = pkgs.stdenv.hostPlatform;
    config.nook-test-config = "owner";
    overlays = [
      counting
      (marker "nook-owner-marker")
    ];
  };
  # The guest system adds the same overlay again, as stylix's module does.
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
            hello = builtins.unsafeDiscardStringContext pkgs.hello.outPath;
          };
        }
      )
    ];
  };
  guestAddsCounting = {
    imports = [ reportsPkgs ];
    nixosModules = [ { nixpkgs.overlays = [ counting ]; } ];
  };
  ownPkgs = evaluateWith ownerPkgs {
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
  };
  ownSandboxes = ownPkgs.config.home-manager.users.alice.programs.nook.sandboxes;
  guestPkgs =
    sandbox: builtins.fromJSON ownSandboxes.${sandbox}._container.environment.etc.nook-pkgs.text;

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
    inherit-pkgs-default = (guestPkgs "inherited").count == 2 && (guestPkgs "inherited").owner-marker;
    own-pkgs-without-owner-overlays = !(guestPkgs "own").owner-marker;
    own-pkgs-guest-overlay-once = (guestPkgs "own").count == 1;
    own-pkgs-own-overlays =
      ownSandboxes.own-with-overlay._container.environment.etc ? nook-overlay-marker
      && lib.any (p: p.name or null == "nook-overlay-marker") ownSandboxes.own-with-overlay.packages;
    own-pkgs-owner-config = (guestPkgs "own").config == "owner";
    own-pkgs-config = (guestPkgs "own-config").config == "sandbox";
    own-pkgs-profile-evaluates = builtins.isString ownSandboxes.own-with-overlay._profile.drvPath;
    own-pkgs-same-store-paths = (guestPkgs "own").hello == ownerPkgs.hello.outPath;
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) cases);
in
if failed == [ ] then
  pkgs.runCommand "sandbox-overlays" { } "touch $out"
else
  throw "sandbox-overlays failed: ${lib.concatStringsSep ", " failed}"
