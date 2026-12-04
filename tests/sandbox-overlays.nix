# Per-sandbox nixpkgs overlays: they reach the guest system and the package set
# `shell` and `packages` are called with, not the owner's pkgs, and defaults
# apply them to every sandbox. Plain `shell` and `packages` values keep working
# and are warned about only in a sandbox with overlays. A sandbox without
# overlays uses the owner's pkgs unchanged, and `pkgs` stays usable in a
# sandbox's imports.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  marker = name: final: prev: { ${name} = prev.writeText name name; };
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
          home-manager.users.alice = {
            home.stateVersion = "26.05";
            programs.nook = {
              enable = true;
            }
            // nook;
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

  sandboxes = perSandbox.config.home-manager.users.alice.programs.nook.sandboxes;
  guest = sandboxes.with-overlay._container;

  withDefaults = evaluate {
    defaults.overlays = [ (marker "nook-default-marker") ];
    sandboxes.one = uses "nook-default-marker";
    sandboxes.two = uses "nook-default-marker";
  };
  defaultSandboxes = withDefaults.config.home-manager.users.alice.programs.nook.sandboxes;

  cases = {
    guest-system = guest.environment.etc ? nook-overlay-marker;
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
  };
  failed = lib.attrNames (lib.filterAttrs (_: ok: !ok) cases);
in
if failed == [ ] then
  pkgs.runCommand "sandbox-overlays" { } "touch $out"
else
  throw "sandbox-overlays failed: ${lib.concatStringsSep ", " failed}"
