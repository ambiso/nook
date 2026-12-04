# Per-sandbox nixpkgs overlays: they reach the guest system and the sandbox's
# own modules (`packages`), not the owner's pkgs, and defaults apply them to
# every sandbox. A sandbox without overlays uses the owner's pkgs unchanged.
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
  # A module of a sandbox that uses an overlaid package for the profile and
  # in the guest system.
  uses =
    name:
    { pkgs, ... }:
    {
      gpu = false;
      audio = false;
      inheritAppearance = false;
      packages = [ pkgs.${name} ];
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
      overlays = [ (marker "nook-overlay-marker") ];
    };
    sandboxes.without = {
      gpu = false;
      audio = false;
      inheritAppearance = false;
    };
  };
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
    profile-packages = lib.any (p: p.name == "nook-overlay-marker") sandboxes.with-overlay.packages;
    profile-evaluates = builtins.isString sandboxes.with-overlay._profile.drvPath;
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
