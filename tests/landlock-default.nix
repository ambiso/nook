# The default of `programs.nook.landlock.minimumAbi`: the Landlock ABI of the
# NixOS host's kernel when `security.lsm` starts Landlock, otherwise null, and
# a profile records it only when it is set.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  landlock = import ../nix/landlock.nix { inherit lib; };
  evaluate =
    host: nook:
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        host
        {
          nixpkgs.pkgs = pkgs;
          system.stateVersion = "26.05";
          users.users.alice = {
            isNormalUser = true;
            group = "alice";
          };
          users.groups.alice = { };
          home-manager.users.alice = {
            home.stateVersion = "26.05";
            programs.nook = {
              enable = true;
              sandboxes.dev = {
                gpu = false;
                audio = false;
                inheritAppearance = false;
              };
            }
            // nook;
          };
        }
      ];
    }).config;
  nookOf = config: config.home-manager.users.alice.programs.nook;
  minimumOf = host: (nookOf (evaluate host { })).landlock.minimumAbi;
  profileOf = config: "${(nookOf config).sandboxes.dev._profile}/profile";

  lts = {
    boot.kernelPackages = pkgs.linuxPackages_6_12;
  };
  withoutLandlock = {
    security.lsm = lib.mkForce [ "yama" ];
  };
  container = {
    boot.isContainer = true;
  };
  explicitNull = evaluate { } { landlock.minimumAbi = null; };
  explicitOld = evaluate { } { landlock.minimumAbi = 4; };

  refuses =
    value:
    !(builtins.tryEval (
      builtins.deepSeq (nookOf (evaluate { } { landlock.minimumAbi = value; })).landlock.minimumAbi true
    )).success;

  # A helper rejects a minimum newer than the ABI it has reviewed.
  reviewed = builtins.match ".*const ABI_REVIEWED: ABI = ABI::V([0-9]+);.*" (
    builtins.readFile ../src/landlock.rs
  );
in
assert landlock.abiOfKernel "5.12.19" == null;
assert landlock.abiOfKernel "5.13" == 1;
assert landlock.abiOfKernel "6.12.112" == 6;
assert landlock.abiOfKernel "6.18.56" == 7;
assert landlock.abiOfKernel "7.0-rc3" == 8;
assert landlock.abiOfKernel "7.0.1" == 8;
assert landlock.abiOfKernel "7.3.8" == 10;
assert landlock.hostMinimumAbi null == null;
assert reviewed == [ (toString landlock.maximumAbi) ];
assert minimumOf { } == landlock.abiOfKernel pkgs.linuxPackages.kernel.version;
assert minimumOf { } != null;
assert minimumOf lts == 6;
assert minimumOf withoutLandlock == null;
assert minimumOf container == null;
assert refuses 0;
assert refuses (landlock.maximumAbi + 1);
pkgs.runCommand "landlock-default" { } ''
  grep -qxF $'landlockMinimumAbi\t1\t${toString (minimumOf { })}' ${profileOf (evaluate { } { })}
  grep -qxF $'landlockMinimumAbi\t1\t4' ${profileOf explicitOld}
  ! grep -q '^landlock' ${profileOf explicitNull}
  touch $out
''
