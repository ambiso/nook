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
        # sandbox quirks, below
        den.aspects.quirk-consumers
      ];
      den.schema.user.includes = [
        den.aspects.base
        den.batteries.define-user
        # sandbox quirks, below
        den.policies.sandbox-ports
        den.policies.expose-ports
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

      den.schema.sandbox.includes = [ den.aspects.every-sandbox ];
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

      # Sandbox quirks: what a sandbox emits stays in it, unless a policy the
      # user writes forwards it. Here ports, and only vtube's, reach the
      # owner's scope; den's expose pipe takes them on to the host.
      den.quirks.firewall.description = "ports";
      den.quirks.autostart.description = "programs to start";
      den.hosts.x86_64-linux.lan.users.gina = {
        classes = [ "homeManager" ];
        sandboxes.vtube = { };
        sandboxes.chat = { };
      };
      den.homes.x86_64-linux.kim.sandboxes.vtube = { };
      # Every host, guests included, opens the ports and lists the programs
      # (in den.schema.host.includes above).
      den.aspects.quirk-consumers.nixos =
        { firewall, autostart, ... }:
        {
          networking.firewall.allowedUDPPorts = lib.concatMap (f: f.udp or [ ]) firewall;
          environment.etc.autostart.text = builtins.toJSON autostart;
        };
      den.aspects."nook:vtube" = {
        includes = [ den.batteries.user-aspects ];
        provides.to-users.includes = [ den.aspects.vtuber ];
      };
      # From the guest user's side; the sandbox forwards the port.
      den.aspects.vtuber = {
        nook.networkArgs = [
          "-u"
          "0.0.0.0/50509"
        ];
        firewall.udp = [ 50509 ];
        autostart.name = "vtuber";
      };
      # From the sandbox's own side; not forwarded by the policy below.
      den.aspects."nook:chat".firewall.udp = [ 6000 ];
      # What policies read: lists give one record each, and functions are
      # applied in the guest (`host` is the sandbox's, not the reader's).
      # chat doesn't admit its user; its user's records are read all the same.
      den.quirks.probe.description = "records as policies read them";
      den.aspects."nook:chat" = {
        probe = [
          { n = 1; }
          { n = 2; }
        ];
        includes = [
          {
            probe =
              { host, sandbox, ... }:
              {
                scope = "${host.name}/${sandbox.name}";
              };
          }
        ];
      };
      den.aspects."nook:gina@chat".probe =
        { user, sandbox, ... }:
        {
          scope = "${user.userName}@${sandbox.name}";
        };
      # A home on a host den doesn't declare has readable records too.
      den.aspects."nook:gina@steam".probe.home = "archbox";
      # The user's policies (in den.schema.user.includes above): vtube's ports
      # into the owner's scope, and every user's ports up to its host.
      den.policies.sandbox-ports =
        { host, user, ... }:
        lib.imap0 (
          i: record:
          den.lib.policy.include {
            name = "sandbox-port-vtube-${toString i}";
            firewall = record;
          }
        ) ((den.lib.nook.sandboxQuirks { inherit host user; } "firewall").vtube or [ ]);
      den.policies.expose-ports =
        { user, ... }:
        lib.flip lib.const user [
          (den.lib.policy.pipe.from "firewall" [ den.lib.policy.pipe.expose ])
        ];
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

  fleet =
    (lib.evalModules {
      specialArgs.inputs = {
        inherit nixpkgs home-manager den;
      };
      modules = [
        den.flakeModule
        self.flakeModules.den
        fixture
      ];
    }).config;
  flake = fleet.flake;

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
  pi = flake.nixosConfigurations.pi.config;
  plain = flake.nixosConfigurations.plain.config;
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
    guest-user-packages = lib.elem pkgs.hello guest.users.users.alice.packages;
    owner-aspect-on-real-host = myHost.home-manager.users.alice.home.file ? owner-only;
    owner-aspect-stays-out = !(guestHome.home.file ? owner-only);
    profile-evaluates = steam._profile ? drvPath && builtins.isString steam._profile.drvPath;
    real-host-is-not-sandbox = !(myHost.environment.etc ? is-sandbox);
  };

  den-nook-class = expect "nook-class" {
    from-user-side = steam.startX;
    # dev fans out the same aspect but doesn't admit its user.
    user-side-needs-admission = !myHostSandboxes.dev.startX;
    from-schema-includes = steam.podman && myHostSandboxes.dev.podman;
    schema-include-includes = guest.environment.etc.every-sandbox.text == "system";
    schema-include-fan-out = guestHome.home.file.every-sandbox.text == "user";
    home-manager-folded = steam.homeManager;
    module-args = steam.shell == pkgs.bashInteractive;
    owner-config = myHostSandboxes.dev.environment.OWNER_HOME == "/home/alice";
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
      srv = flake.nixosConfigurations.srv.config;
      srvGuest = srv.home-manager.users.hana.programs.nook.sandboxes.steam._container;
    in
    expect "owner-home" {
      owner = srv.users.users.hana.home == "/srv/hana";
      guest-account = srvGuest.users.users.hana.home == "/srv/hana";
      guest-home = srvGuest.home-manager.users.hana.home.homeDirectory == "/srv/hana";
    };

  den-sandbox-quirks =
    let
      lan = flake.nixosConfigurations.lan.config;
      vtubeGuest = lan.home-manager.users.gina.programs.nook.sandboxes.vtube._container;
      chatGuest = lan.home-manager.users.gina.programs.nook.sandboxes.chat._container;
      kim = fleet.den.homes.x86_64-linux.kim;
      lanGina = {
        host = fleet.den.hosts.x86_64-linux.lan;
        user = fleet.den.hosts.x86_64-linux.lan.users.gina;
      };
    in
    expect "sandbox-quirks" {
      forwarded = lib.elem 50509 lan.networking.firewall.allowedUDPPorts;
      only-trusted-sandbox = !(lib.elem 6000 lan.networking.firewall.allowedUDPPorts);
      only-forwarded-quirk = lan.environment.etc.autostart.text == "[]";
      guest-keeps-its-own =
        lib.elem 50509 vtubeGuest.networking.firewall.allowedUDPPorts
        && lib.elem 6000 chatGuest.networking.firewall.allowedUDPPorts
        # readable, though no policy forwards it
        && (fleet.den.lib.nook.sandboxQuirks lanGina "autostart").vtube == [ { name = "vtuber"; } ];
      nook-settings =
        lan.home-manager.users.gina.programs.nook.sandboxes.vtube.networkArgs == [
          "-u"
          "0.0.0.0/50509"
        ];
      elsewhere-untouched = !(lib.elem 50509 myHost.networking.firewall.allowedUDPPorts);
      readable-in-a-home =
        fleet.den.lib.nook.sandboxQuirks { home = kim; } "firewall" == {
          vtube = [ { udp = [ 50509 ]; } ];
        };
      resolved-in-the-guest =
        (fleet.den.lib.nook.sandboxQuirks lanGina "probe").chat == [
          { n = 1; }
          { n = 2; }
          { scope = "chat/chat"; }
          { scope = "gina@chat"; }
        ];
      readable-in-a-home-on-an-undeclared-host =
        fleet.den.lib.nook.sandboxQuirks { home = fleet.den.homes.x86_64-linux."gina@archbox"; } "probe"
        == {
          steam = [ { home = "archbox"; } ];
        };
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
