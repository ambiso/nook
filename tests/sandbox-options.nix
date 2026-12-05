# The README's "Settings of your own": an option every sandbox declares in
# `defaults`, which sets nook's networkArgs (pasta forwards the port) and which
# the host's configuration reads (its firewall opens the port).
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  sandbox = {
    gpu = false;
    audio = false;
    inheritAppearance = false;
  };
  host =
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
            networking.firewall.allowedUDPPorts = lib.concatMap (sandbox: sandbox.ports.udp) (
              lib.attrValues config.home-manager.users.alice.programs.nook.sandboxes
            );
            home-manager.users.alice = {
              home.stateVersion = "26.05";
              programs.nook = {
                enable = true;
                defaults =
                  { config, lib, ... }:
                  {
                    options.ports.udp = lib.mkOption {
                      type = lib.types.listOf lib.types.port;
                      default = [ ];
                    };
                    config.networkArgs = lib.concatMap (port: [
                      "--udp-ports"
                      (toString port)
                    ]) config.ports.udp;
                  };
                sandboxes.steam = sandbox // {
                  ports.udp = [ 50509 ];
                };
                # A second definition merges into the list.
                sandboxes.dev = {
                  imports = [
                    sandbox
                    { ports.udp = [ 6000 ]; }
                  ];
                  ports.udp = [ 6001 ];
                };
                sandboxes.plain = sandbox;
              };
            };
          }
        )
      ];
    }).config;
  sandboxes = host.home-manager.users.alice.programs.nook.sandboxes;
in
assert
  lib.sort lib.lessThan host.networking.firewall.allowedUDPPorts == [
    6000
    6001
    50509
  ];
assert
  sandboxes.steam.networkArgs == [
    "--udp-ports"
    "50509"
  ];
assert sandboxes.plain.networkArgs == [ ];
pkgs.runCommand "sandbox-options" { } ''
  # pasta gets the forward after nook's defaults (the file has no trailing
  # newline).
  tail -n 2 ${sandboxes.steam._profile}/pasta | diff -u - ${pkgs.writeText "expected" "--udp-ports\n50509"}
  touch $out
''
