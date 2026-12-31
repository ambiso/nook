# The README's "Settings of your own": an option every sandbox declares in
# `defaults`, which sets nook's networkArgs (pasta forwards the port, once) and
# which the host's configuration reads (its firewall opens the ports of the
# sandboxes that have a network, while nook is on).
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  sandbox = {
    gpu = false;
    audio = false;
    inheritAppearance = false;
  };
  evaluate =
    enable: sandboxes:
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
      system = pkgs.stdenv.hostPlatform.system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        (
          { config, ... }:
          {
            nixpkgs.pkgs = pkgs;
            system.stateVersion = "26.05";
            users.users.alice = {
              isNormalUser = true;
              group = "alice";
            };
            users.groups.alice = { };
            networking.firewall.allowedUDPPorts =
              let
                nook = config.home-manager.users.alice.programs.nook;
              in
              lib.optionals nook.enable (
                lib.concatMap (sandbox: sandbox.ports.udp) (
                  lib.filter (sandbox: sandbox.network) (lib.attrValues nook.sandboxes)
                )
              );
            home-manager.users.alice = {
              home.stateVersion = "26.05";
              programs.nook = {
                inherit enable;
                defaults =
                  { config, lib, ... }:
                  {
                    options.ports.udp = lib.mkOption {
                      type = lib.types.listOf (lib.types.ints.between 1 65535);
                      default = [ ];
                    };
                    # Any name is the configuration's own, `warnings` too
                    # (nook's den integration declares one only for den's
                    # sandboxes).
                    options.warnings = lib.mkOption {
                      type = lib.types.listOf lib.types.str;
                      default = [ ];
                    };
                    config.warnings = [ "custom warning" ];
                    config.networkArgs = lib.concatMap (port: [
                      "--udp-ports"
                      (toString port)
                    ]) (lib.unique config.ports.udp);
                  };
                inherit sandboxes;
              };
            };
          }
        )
      ];
    }).config;

  host = evaluate true {
    steam = sandbox // {
      deviceRules = [
        {
          subsystem = "input";
          properties.ID_INPUT_JOYSTICK = "1";
        }
        {
          subsystem = "input";
          vendor = "1234";
          product = "abcd";
          access = "read-write";
        }
        {
          subsystem = "hidraw";
          vendor = "6603";
          product = "1007";
          interface = "00";
        }
        {
          subsystem = "usb";
          vendor = "1234";
          product = "5678";
        }
      ];
      ports.udp = [ 50509 ];
      deviceIdentity = "laptop";
    };
    # Two definitions merge into the list; a port both name is forwarded once.
    dev = {
      imports = [
        sandbox
        { ports.udp = [ 6000 ]; }
      ];
      ports.udp = [
        6000
        6001
      ];
    };
    # Without a network, nothing is forwarded or opened.
    offline = sandbox // {
      network = false;
      ports.udp = [ 7000 ];
    };
    plain = sandbox;
  };
  sandboxes = host.home-manager.users.alice.programs.nook.sandboxes;

  # With nook off, no sandbox runs, so the host opens nothing.
  nookOff = evaluate false {
    steam = sandbox // {
      ports.udp = [ 50509 ];
    };
  };

  refusesEmptyDeviceIdentity =
    !(builtins.tryEval
      (evaluate true {
        dev = sandbox // {
          deviceIdentity = "";
        };
      }).home-manager.users.alice.programs.nook.sandboxes.dev.deviceIdentity
    ).success;

  # pasta refuses port 0, so the option does too.
  refusesPortZero =
    !(builtins.tryEval (
      builtins.deepSeq
        (evaluate true {
          dev = sandbox // {
            ports.udp = [ 0 ];
          };
        }).home-manager.users.alice.programs.nook.sandboxes.dev.ports.udp
        true
    )).success;
in
assert
  lib.sort lib.lessThan (lib.unique host.networking.firewall.allowedUDPPorts) == [
    6000
    6001
    50509
  ];
assert !(lib.elem 7000 host.networking.firewall.allowedUDPPorts);
assert nookOff.networking.firewall.allowedUDPPorts == [ ];
assert
  sandboxes.dev.networkArgs == [
    "--udp-ports"
    "6000"
    "--udp-ports"
    "6001"
  ];
assert sandboxes.plain.networkArgs == [ ];
assert refusesPortZero;
assert refusesEmptyDeviceIdentity;
assert sandboxes.plain.deviceRules == [ ];
assert (builtins.head sandboxes.steam.deviceRules).access == "read";
assert sandboxes.steam._container.systemd.services ? sandbox-device-links;
assert sandboxes.plain.warnings == [ "custom warning" ];
pkgs.runCommand "sandbox-options" { } ''
  # pasta gets the forward after nook's defaults (the file has no trailing
  # newline).
  tail -n 2 ${sandboxes.steam._profile}/pasta | diff -u - ${pkgs.writeText "expected" "--udp-ports\n50509"}
  grep -F 'deviceRules' ${sandboxes.steam._profile}/profile | grep -F '"interface":"00"'
  # The profile holds framed pairs; without the option it has no such key.
  grep -aF deviceIdentity ${sandboxes.steam._profile}/profile | grep -aF laptop
  if grep -aF deviceIdentity ${sandboxes.plain._profile}/profile; then exit 1; fi
  grep '^device-rule' ${sandboxes.steam._profile}/mounts | diff -u - ${pkgs.writeText "expected-devices" ''
    device-rule	/dev/input	/dev/input
    device-rule	/dev/hidraw*	/dev/hidraw*
    device-rule	/dev/bus/usb	/dev/bus/usb
  ''}
  touch $out
''
