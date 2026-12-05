# forwardPorts: pasta's host-to-guest forwards, between nook's defaults and
# networkArgs, and the NixOS host's firewall for openFirewall ports only.
{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  host =
    (import "${pkgs.path}/nixos/lib/eval-config.nix" {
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
          home-manager.users.alice = {
            home.stateVersion = "26.05";
            programs.nook = {
              enable = true;
              sandboxes.dev = {
                gpu = false;
                audio = false;
                inheritAppearance = false;
                forwardPorts = [
                  {
                    protocol = "udp";
                    port = 50509;
                    address = "0.0.0.0";
                    openFirewall = true;
                  }
                  {
                    protocol = "tcp";
                    port = 8080;
                    guestPort = 80;
                  }
                ];
                networkArgs = [ "--host-lo-to-ns-lo" ];
              };
            };
          };
        }
      ];
    }).config;
  dev = host.home-manager.users.alice.programs.nook.sandboxes.dev;
  expected = pkgs.writeText "expected-pasta-options" (
    lib.concatStringsSep "\n" [
      "--no-map-gw"
      "--dns-forward"
      "169.254.1.1"
      "--tcp-ports"
      "none"
      "--udp-ports"
      "none"
      "--tcp-ns"
      "none"
      "--udp-ns"
      "none"
      "--udp-ports"
      "0.0.0.0/50509"
      "--tcp-ports"
      "8080:80"
      "--host-lo-to-ns-lo"
    ]
  );
in
assert host.networking.firewall.allowedUDPPorts == [ 50509 ];
# Not opened: openFirewall is off.
assert !(lib.elem 8080 host.networking.firewall.allowedTCPPorts);
pkgs.runCommand "forward-ports" { } ''
  diff -u ${expected} ${dev._profile}/pasta
  touch $out
''
