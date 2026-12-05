# Checks for the den module: a small den fleet evaluated with nook's den input.
# Evaluation only; each check is a derivation that exists if its assertions
# hold.
{
  self,
  nixpkgs,
  home-manager,
  den,
  pkgs,
}:
let
  inherit (nixpkgs) lib;

  fixture =
    { den, ... }:
    {
      # The guest's state versions and the owners' homes.
      # Users change a host only where it admits them (den #694), as in a
      # current den config.
      den.migrations.user-host-content.acknowledged = true;

      den.aspects.base = {
        nixos.system.stateVersion = "26.05";
        homeManager.home.stateVersion = "26.05";
      };
      den.schema.host.includes = [
        den.aspects.base
        # sandbox options, below
        den.aspects.sandbox-firewall
      ];
      den.schema.user.includes = [
        den.aspects.base
        den.batteries.define-user
      ];
      den.schema.home.includes = [
        den.aspects.base
        den.batteries.define-user
      ];

      # Guests have Home Manager by default (the guest user's `homeManager`
      # class); `tiny` opts out.
      den.hosts.x86_64-linux.my-host.users.alice = {
        classes = [ "homeManager" ];
        sandboxes.steam = { };
        sandboxes.dev.aspect = den.aspects.devbox;
        # No Home Manager in this guest.
        sandboxes.tiny.userClasses = [ "user" ];
      };
      # The same sandbox on another architecture, declared nowhere else.
      den.hosts.aarch64-linux.pi.users.alice = {
        classes = [ "homeManager" ];
        sandboxes.steam = { };
      };
      # No sandboxes: no nook.
      den.hosts.x86_64-linux.plain.users.bob.classes = [ "homeManager" ];
      den.homes.x86_64-linux.carol.sandboxes.steam = { };
      den.homes.x86_64-linux.dave = { };
      # Named after a host den doesn't declare: still standalone.
      den.homes.x86_64-linux."gina@archbox".sandboxes.steam = { };

      # A sandbox built through den and the same sandbox written for plain
      # nook (`plainTwin` below) must give the same guest Home Manager.
      den.hosts.x86_64-linux.twin.users.frank = {
        classes = [ "homeManager" ];
        sandboxes.hm-twin = { };
      };
      den.aspects."nook:hm-twin".provides.to-users.includes = [
        {
          homeManager.home.file.twin.text = "twin";
        }
      ];

      # Without the class, the guest user's home content is dropped, as for a
      # den user without Home Manager; the guest system is unaffected.
      den.aspects."nook:tiny" = {
        nixos.environment.etc.tiny.text = "tiny";
        provides.to-users.includes = [
          {
            homeManager.home.file.tiny.text = "tiny";
          }
        ];
      };

      # The owner's own aspect must not reach the guest.
      den.aspects.alice.homeManager.home.file.owner-only.text = "owner";

      # alice's additions to every sandbox she owns.
      den.aspects."nook:alice".homeManager.home.file.alice-all.text = "alice";
      # Unprefixed names are den's hosts and users, never sandboxes.
      den.aspects.steam.nixos.environment.etc.plain-steam.text = "plain";
      den.aspects."alice@steam".homeManager.home.file.plain-alice-steam.text = "plain";

      # alice's additions to her steam sandboxes, wherever they run.
      den.aspects."nook:alice@steam" = {
        homeManager.home.file.alice-steam.text = "alice";
        nixos.environment.etc.alice-steam.text = "alice";
        # sandbox options, below
        nook.ports.udp = [
          6000
          50509
        ];
      };

      den.aspects."nook:steam" = {
        # erin's part of steam, nested as den does for `den.aspects.<host>.<user>`.
        erin.homeManager.home.file.erin-steam.text = "erin";
        nixos =
          { host, ... }:
          {
            environment.etc.is-sandbox.text = lib.boolToString host.isSandbox;
          };
        includes = [
          (
            { sandbox, ... }:
            {
              nixos.environment.etc.sandbox-name.text = sandbox.name;
            }
          )
          den.aspects.steam-owner
          # Reusable for any owner: admit whoever the guest user is.
          den.batteries.user-aspects
          # sandbox options, below
          { nook.ports.udp = [ 50509 ]; }
        ];
        provides.to-users.includes = [ den.aspects.game ];
      };
      den.aspects.game = {
        homeManager.home.file.game.text = "game";
        # den's `user` class: the guest account's packages.
        user =
          { pkgs, ... }:
          {
            packages = [ pkgs.hello ];
          };
        # Its host part lands on the guest of a sandbox that fans it out.
        nixos.environment.etc.game.text = "from-user";
        nook.startX = true;
      };
      # dev doesn't admit its user: alice@dev's `nixos` stays out, but
      # what dev itself fans out still lands (the sandbox drew that edge).
      den.aspects.devbox.provides.to-users.includes = [ den.aspects.game ];
      den.aspects."nook:alice@dev" = {
        homeManager.home.file.alice-dev.text = "alice";
        nixos.environment.etc.alice-dev.text = "alice";
      };
      den.aspects.devbox.nook =
        { ownerConfig, ... }:
        {
          environment.OWNER_HOME = ownerConfig.home.homeDirectory;
        };

      # The real owner, read in the sandbox: a value, and an include that
      # depends on it.
      den.aspects.steam-owner.includes = [
        (
          { sandbox, ... }:
          {
            nixos.environment.etc.owner.text = "${sandbox.ownerUser.userName}@${
              if sandbox.ownerHost == null then "none" else sandbox.ownerHost.name
            }";
          }
        )
        (
          { sandbox, ... }:
          lib.optionalAttrs ((sandbox.ownerHost.system or null) == "aarch64-linux") {
            includes = [ den.aspects.arm-owner ];
          }
        )
      ];
      den.aspects.arm-owner.nixos.environment.etc.arm-owner.text = "yes";

      den.schema.sandbox.includes = [
        den.aspects.every-sandbox
        den.aspects.sandbox-ports
        den.aspects.sandbox-name
      ];
      # A nook module that takes a den argument (`sandbox`) and a module
      # argument (`lib`): den pairs it with a collision validator, which
      # defines `warnings`.
      den.aspects.sandbox-name.nook =
        { sandbox, lib, ... }:
        {
          environment.SANDBOX_NAME = lib.toUpper sandbox.name;
          warnings = lib.optional (sandbox.name == "tiny") "tiny warns";
        };
      # docs/den.md's port example: an option every sandbox declares, which
      # pasta forwards, set by steam (from its own side and its user's) and
      # read by every host.
      den.aspects.sandbox-ports.nook =
        { config, lib, ... }:
        {
          options.ports.udp = lib.mkOption {
            type = lib.types.listOf (lib.types.ints.between 1 65535);
            default = [ ];
          };
          config.networkArgs = lib.concatMap (port: [
            "--udp-ports"
            (toString port)
          ]) (lib.unique config.ports.udp);
        };
      den.aspects.sandbox-firewall.nixos =
        { config, lib, ... }:
        {
          networking.firewall.allowedUDPPorts = lib.concatMap (sandbox: sandbox.ports.udp or [ ]) (
            lib.filter (sandbox: sandbox.network) (
              lib.concatMap (user: lib.attrValues user.programs.nook.sandboxes) (
                lib.filter (user: user.programs.nook.enable or false) (
                  lib.attrValues (config.home-manager.users or { })
                )
              )
            )
          );
        };
      den.aspects.every-sandbox.nook =
        { pkgs, lib, ... }:
        {
          podman = true;
          shell = lib.mkDefault pkgs.bashInteractive;
        };
      # Its includes and its fan-out work as on any host.
      den.aspects.every-sandbox.includes = [ den.aspects.every-sandbox-system ];
      den.aspects.every-sandbox-system.nixos.environment.etc.every-sandbox.text = "system";
      den.aspects.every-sandbox.provides.to-users.includes = [ den.aspects.every-sandbox-user ];
      den.aspects.every-sandbox-user.homeManager.home.file.every-sandbox.text = "user";

      # nook's own programs.nook.defaults, set in the owner's home, reaches
      # every sandbox of that home. A second owner on my-host tells the scopes
      # apart.
      den.hosts.x86_64-linux.my-host.users.erin = {
        classes = [ "homeManager" ];
        sandboxes.steam = { };
      };
      # Every user's sandboxes on my-host: the host fans the defaults out.
      den.aspects.my-host.provides.to-users.includes = [ den.aspects.my-host-sandboxes ];
      den.aspects.my-host-sandboxes.homeManager.programs.nook.defaults.devices = [ "/dev/my-host" ];
      # alice's sandboxes on my-host only.
      den.aspects.my-host.alice.includes = [ den.aspects.alice-on-my-host ];
      den.aspects.alice-on-my-host.homeManager.programs.nook.defaults.dnsSearch = [ "alice.my-host" ];
      # alice's sandboxes on every host.
      den.aspects.alice.homeManager.programs.nook.defaults.environment.OWNER = "alice";

      # A sandbox's excludes reach its admitted guest user, as a host
      # aspect's reach its users: `locked` excludes nix-access, which june's
      # guest user adds; `open`, the same otherwise, keeps it.
      den.hosts.x86_64-linux.vault.users.june = {
        classes = [ "homeManager" ];
        sandboxes.locked = { };
        sandboxes.open = { };
      };
      den.aspects."nook:locked" = {
        includes = [ den.batteries.user-aspects ];
        excludes = [ den.aspects.nix-access ];
      };
      den.aspects."nook:open".includes = [ den.batteries.user-aspects ];
      den.aspects."nook:june".includes = [ den.aspects.nix-access ];
      den.aspects.nix-access.nook = {
        nix = true;
        nixBuildLogs = true;
      };
      # An owner with nook off: the host opens none of its sandboxes' ports.
      den.hosts.x86_64-linux.vault.users.kai = {
        classes = [ "homeManager" ];
        sandboxes.steam = { };
      };
      den.aspects.kai.homeManager.programs.nook.enable = lib.mkForce false;
      # With nook off, kai's sandboxes aren't evaluated: `stale` sets an
      # option no sandbox declares, and tiny's warning doesn't reach kai.
      den.hosts.x86_64-linux.vault.users.kai.sandboxes = {
        stale = { };
        tiny = { };
      };
      den.aspects."nook:stale".nook.removedOption = true;

      # erin declares `warnings` in programs.nook.defaults, as den's
      # validator needed: it merges with the den integration's declaration.
      den.aspects.erin.homeManager.programs.nook.defaults =
        { lib, ... }:
        {
          options.warnings = lib.mkOption {
            type = lib.types.listOf lib.types.str;
            default = [ ];
          };
        };

      # An owner whose home isn't /home/<name>: the guest account and its
      # home follow the owner, not define-user's default.
      den.hosts.x86_64-linux.srv.users.hana = {
        classes = [ "homeManager" ];
        sandboxes.steam = { };
      };
      den.aspects.srv.nixos.users.users.hana.home = lib.mkForce "/srv/hana";
      den.aspects.hana = {
        homeManager.home.homeDirectory = lib.mkForce "/srv/hana";
      };
    };

  # The `hm-twin` sandbox of the fixture, written for plain nook: the same
  # account, state versions, sandbox defaults (`every-sandbox`, with its
  # fan-out) and home.
  plainTwin =
    (lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        self.nixosModules.default
        (
          { pkgs, ... }:
          {
            system.stateVersion = "26.05";
            users.users.frank = {
              isNormalUser = true;
              home = "/home/frank";
            };
            home-manager.users.frank = {
              home.stateVersion = "26.05";
              programs.nook = {
                enable = true;
                sandboxes.hm-twin = {
                  podman = true;
                  shell = pkgs.bashInteractive;
                  homeManagerModules = [
                    {
                      home.file.twin.text = "twin";
                      # every-sandbox's fan-out
                      home.file.every-sandbox.text = "user";
                    }
                  ];
                };
              };
            };
          }
        )
      ];
    }).config;

  flake =
    (lib.evalModules {
      specialArgs.inputs = {
        inherit nixpkgs home-manager den;
      };
      modules = [
        den.flakeModule
        self.flakeModules.den
        fixture
      ];
    }).config.flake;

  # A home bound to a declared host, which nook refuses. On its own: the
  # refusal fails the whole fleet's outputs.
  boundFlake =
    (lib.evalModules {
      specialArgs.inputs = {
        inherit nixpkgs home-manager den;
      };
      modules = [
        den.flakeModule
        self.flakeModules.den
        {
          den.hosts.x86_64-linux.bound.users.ivy.classes = [ "homeManager" ];
          den.homes.x86_64-linux."ivy@bound".sandboxes.dev = { };
        }
      ];
    }).config.flake;

  myHost = flake.nixosConfigurations.my-host.config;
  # my-host is x86_64-linux, whatever system a check is evaluated for: its
  # packages are from its own pkgs, not the check's.
  myHostPkgs = flake.nixosConfigurations.my-host.pkgs;
  pi = flake.nixosConfigurations.pi.config;
  plain = flake.nixosConfigurations.plain.config;
  srv = flake.nixosConfigurations.srv.config;
  carol = flake.homeConfigurations.carol.config;
  dave = flake.homeConfigurations.dave.config;
  gina = flake.homeConfigurations."gina@archbox".config;

  myHostSandboxes = myHost.home-manager.users.alice.programs.nook.sandboxes;
  steam = myHostSandboxes.steam;
  guest = steam._container;
  guestHome = guest.home-manager.users.alice;

  expect =
    name: cases:
    let
      failed = lib.filterAttrs (_: ok: !ok) cases;
    in
    if failed == { } then
      pkgs.runCommand "den-${name}" { } "touch $out"
    else
      throw "nook den check ${name} failed: ${lib.concatStringsSep ", " (lib.attrNames failed)}";
in
{
  den-host = expect "host" {
    sandboxes-declared =
      lib.attrNames myHostSandboxes == [
        "dev"
        "steam"
        "tiny"
      ];
    nook-units = myHost.systemd.services ? "sandbox-ualice-steam@";
    no-nook-without-sandboxes =
      !(plain.home-manager.users.bob ? programs.nook)
      || !plain.home-manager.users.bob.programs.nook.enable;
    no-units-without-sandboxes =
      !(lib.any (lib.hasPrefix "sandbox-") (lib.attrNames plain.systemd.services));
  };

  den-guest = expect "guest" {
    owner-user = guest.users.users ? alice;
    hostname-from-nspawn = guest.networking.hostName == "";
    is-sandbox-flag = guest.environment.etc.is-sandbox.text == "true";
    sandbox-binding = guest.environment.etc.sandbox-name.text == "steam";
    fanned-out-host-part = guest.environment.etc.game.text == "from-user";
    guest-home = guestHome.home.file.game.text == "game";
    guest-user-packages = lib.elem myHostPkgs.hello guest.users.users.alice.packages;
    owner-aspect-on-real-host = myHost.home-manager.users.alice.home.file ? owner-only;
    owner-aspect-stays-out = !(guestHome.home.file ? owner-only);
    profile-evaluates = steam._profile ? drvPath && builtins.isString steam._profile.drvPath;
    real-host-is-not-sandbox = !(myHost.environment.etc ? is-sandbox);
  };

  den-nook-class =
    let
      erinSteam = myHost.home-manager.users.erin.programs.nook.sandboxes.steam;
    in
    expect "nook-class" {
      from-user-side = steam.startX;
      # dev fans out the same aspect but doesn't admit its user.
      user-side-needs-admission = !myHostSandboxes.dev.startX;
      from-schema-includes = steam.podman && myHostSandboxes.dev.podman;
      schema-include-includes = guest.environment.etc.every-sandbox.text == "system";
      schema-include-fan-out = guestHome.home.file.every-sandbox.text == "user";
      home-manager-folded = steam.homeManager;
      module-args = steam.shell == myHostPkgs.bashInteractive;
      owner-config = myHostSandboxes.dev.environment.OWNER_HOME == "/home/alice";
      den-and-module-args = steam.environment.SANDBOX_NAME == "STEAM";
      # The validator's own definition adds no warning; a module's reaches
      # the owner's Home Manager warnings.
      no-validator-warnings = steam.warnings == [ ];
      sandbox-warnings = lib.elem "programs.nook.sandboxes.tiny: tiny warns" myHost.home-manager.users.alice.warnings;
      # erin's own declaration of `warnings` merges with den's.
      own-warnings-declaration =
        erinSteam.environment.SANDBOX_NAME == "STEAM" && erinSteam.warnings == [ ];
      # kai has nook off: neither its stale sandbox nor tiny's warning reaches
      # kai's or the host's warnings.
      no-warnings-with-nook-off =
        let
          vault = flake.nixosConfigurations.vault.config;
          isTiny = lib.hasInfix "tiny warns";
        in
        !(lib.any isTiny vault.home-manager.users.kai.warnings) && !(lib.any isTiny vault.warnings);
    };

  den-defaults =
    let
      erinSteam = myHost.home-manager.users.erin.programs.nook.sandboxes.steam;
      piSteam = pi.home-manager.users.alice.programs.nook.sandboxes.steam;
      hasHostDevice = s: lib.elem "/dev/my-host" s.devices;
      hasUserOnHostDomain = s: lib.elem "alice.my-host" s.dnsSearch;
      hasOwnerVariable = s: (s.environment.OWNER or null) == "alice";
    in
    expect "defaults" {
      host-all-users =
        hasHostDevice steam && hasHostDevice myHostSandboxes.dev && hasHostDevice erinSteam;
      host-not-elsewhere = !(hasHostDevice piSteam);
      user-on-host = hasUserOnHostDomain steam && hasUserOnHostDomain myHostSandboxes.dev;
      user-on-host-not-other-users = !(hasUserOnHostDomain erinSteam);
      user-on-host-not-elsewhere = !(hasUserOnHostDomain piSteam);
      user-everywhere = hasOwnerVariable steam && hasOwnerVariable piSteam;
      user-not-other-users = !(hasOwnerVariable erinSteam);
      merges-with-nook-class =
        steam.startX && myHostSandboxes.dev.environment.OWNER_HOME == "/home/alice";
    };

  den-owner =
    let
      guestOf = sandboxes: sandboxes.steam._container.environment.etc;
      myHostAlice = guestOf myHostSandboxes;
      myHostErin = guestOf myHost.home-manager.users.erin.programs.nook.sandboxes;
      piAlice = guestOf pi.home-manager.users.alice.programs.nook.sandboxes;
      carolHome = guestOf carol.programs.nook.sandboxes;
      ginaHome = guestOf gina.programs.nook.sandboxes;
    in
    expect "owner" {
      owner-on-my-host = myHostAlice.owner.text == "alice@my-host";
      other-owner-on-my-host = myHostErin.owner.text == "erin@my-host";
      owner-on-pi = piAlice.owner.text == "alice@pi";
      standalone-home = carolHome.owner.text == "carol@none";
      standalone-home-undeclared-host = ginaHome.owner.text == "gina@archbox";
      include-by-owner-host = piAlice ? arm-owner && !(myHostAlice ? arm-owner);
    };

  den-guest-user =
    let
      erinSteam = myHost.home-manager.users.erin.programs.nook.sandboxes.steam._container;
      piSteam = pi.home-manager.users.alice.programs.nook.sandboxes.steam._container;
      dev = myHostSandboxes.dev._container;
    in
    expect "guest-user" {
      owner-at-sandbox-home = guestHome.home.file ? alice-steam;
      owner-at-sandbox-system = guest.environment.etc ? alice-steam;
      owner-at-sandbox-on-every-host = piSteam.home-manager.users.alice.home.file ? alice-steam;
      not-other-owners = !(erinSteam.home-manager.users.erin.home.file ? alice-steam);
      not-other-sandboxes = !(dev.home-manager.users.alice.home.file ? alice-steam);
      owner-in-every-sandbox = lib.all (g: g.home-manager.users.alice.home.file ? alice-all) [
        guest
        dev
        piSteam
      ];
      owner-not-other-owners = !(erinSteam.home-manager.users.erin.home.file ? alice-all);
      nested-owner = erinSteam.home-manager.users.erin.home.file ? erin-steam;
      nested-not-other-owners = !(guestHome.home.file ? erin-steam);
      plain-host-name-ignored = !(guest.environment.etc ? plain-steam);
      plain-user-at-host-ignored = !(guestHome.home.file ? plain-alice-steam);
      not-admitted-home-still-lands = dev.home-manager.users.alice.home.file ? alice-dev;
      not-admitted-system-stays-out = !(dev.environment.etc ? alice-dev);
      fan-out-system-lands-without-admission = dev.environment.etc ? game;
    };

  # den only imports Home Manager into the guest and forwards the user's home;
  # everything else is nook's guest integration. So a den-built guest's Home
  # Manager must equal plain nook's, down to the generation.
  den-same-as-nook =
    let
      denGuest =
        flake.nixosConfigurations.twin.config.home-manager.users.frank.programs.nook.sandboxes.hm-twin._container;
      plainGuest = plainTwin.home-manager.users.frank.programs.nook.sandboxes.hm-twin._container;
      homeManagerOf =
        g:
        let
          unit = g.systemd.services."home-manager-frank";
          home = g.home-manager.users.frank;
        in
        {
          inherit (g.home-manager) useGlobalPkgs useUserPackages;
          profileName = g.home-manager.extraSpecialArgs.profileName;
          inherit (home.home)
            username
            homeDirectory
            stateVersion
            activationGenerateGcRoot
            ;
          startServices = home.systemd.user.startServices;
          generation = home.home.activationPackage.outPath;
          unit = {
            inherit (unit)
              before
              after
              requires
              wantedBy
              ;
            inherit (unit.serviceConfig) ExecStart ExecStartPre ExecStartPost;
          };
        };
      denHM = homeManagerOf denGuest;
      plainHM = homeManagerOf plainGuest;
    in
    expect "same-as-nook" (
      lib.mapAttrs (name: value: value == plainHM.${name}) denHM
      // {
        home-file = denGuest.home-manager.users.frank.home.file ? twin;
      }
    );

  # A sandbox can leave Home Manager out (`userClasses = [ "user" ]`), as plain
  # nook does without homeManagerModules.
  den-no-home-manager =
    let
      tiny = myHostSandboxes.tiny;
      tinyGuest = tiny._container;
    in
    expect "no-home-manager" {
      nook-switch-off = !tiny.homeManager;
      no-home-manager-in-guest = !(tinyGuest ? home-manager);
      no-home-manager-unit = !(tinyGuest.systemd.services ? "home-manager-alice");
      guest-system = tinyGuest.environment.etc.tiny.text == "tiny";
      guest-account = tinyGuest.users.users ? alice;
      opted-in-sandbox-has-it = steam.homeManager && guest ? home-manager;
      profile-evaluates = builtins.isString tiny._profile.drvPath;
    };

  den-arch = expect "arch" {
    guest-system =
      pi.home-manager.users.alice.programs.nook.sandboxes.steam._container.system.build.toplevel.system
      == "aarch64-linux";
  };

  den-owner-home =
    let
      srvGuest = srv.home-manager.users.hana.programs.nook.sandboxes.steam._container;
    in
    expect "owner-home" {
      owner = srv.users.users.hana.home == "/srv/hana";
      guest-account = srvGuest.users.users.hana.home == "/srv/hana";
      guest-home = srvGuest.home-manager.users.hana.home.homeDirectory == "/srv/hana";
    };

  den-sandbox-options = expect "sandbox-options" {
    # From the sandbox and its user, merged (50509 from both); and read by the
    # owner's host.
    merged =
      lib.sort lib.lessThan steam.ports.udp == [
        6000
        50509
        50509
      ];
    host-reads-them =
      lib.elem 50509 myHost.networking.firewall.allowedUDPPorts
      && lib.elem 6000 myHost.networking.firewall.allowedUDPPorts;
    # Once each.
    forwarded =
      lib.sort lib.lessThan (builtins.filter (arg: arg != "--udp-ports") steam.networkArgs) == [
        "50509"
        "6000"
      ];
    # srv's hana has nook on and a steam with 50509, but only alice's steam
    # has 6000: srv reads its own users' sandboxes, not other hosts'.
    not-other-hosts =
      lib.elem 50509 srv.networking.firewall.allowedUDPPorts
      && !(lib.elem 6000 srv.networking.firewall.allowedUDPPorts);
    # kai's steam has 50509, but kai has nook off.
    not-with-nook-off =
      !(lib.elem 50509 flake.nixosConfigurations.vault.config.networking.firewall.allowedUDPPorts);
    unset-default = myHostSandboxes.dev.ports.udp == [ ] && myHostSandboxes.dev.networkArgs == [ ];
    # The aspect also runs in guests; tiny's has no Home Manager.
    guest-without-home-manager =
      myHostSandboxes.tiny._container.networking.firewall.allowedUDPPorts == [ ];
  };

  den-excludes =
    let
      vaultSandboxes =
        flake.nixosConfigurations.vault.config.home-manager.users.june.programs.nook.sandboxes;
    in
    expect "excludes" {
      reach-guest-user = !vaultSandboxes.locked.nix && !vaultSandboxes.locked.nixBuildLogs;
      without-exclude = vaultSandboxes.open.nix && vaultSandboxes.open.nixBuildLogs;
    };

  den-home = expect "home" {
    sandboxes-declared = lib.attrNames carol.programs.nook.sandboxes == [ "steam" ];
    host-integration = carol.programs.nook.hostIntegration.enable;
    no-nook-without-sandboxes = !(dave ? programs.nook);
    undeclared-host-home =
      lib.attrNames gina.programs.nook.sandboxes == [ "steam" ]
      && gina.programs.nook.hostIntegration.enable;
    bound-home-refused =
      !(builtins.tryEval boundFlake.homeConfigurations."ivy@bound".config.programs.nook.enable).success
      && !(builtins.tryEval boundFlake.nixosConfigurations.bound.config.networking.hostName).success;
  };
}
