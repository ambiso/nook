{ pkgs, home-manager }:
let
  lib = pkgs.lib;
  evaluateWith =
    packageSet: extra:
    (import "${packageSet.path}/nixos/lib/eval-config.nix" {
      system = packageSet.stdenv.hostPlatform.system;
      modules = [
        (import ../nix/nixos.nix { inherit home-manager; })
        {
          nixpkgs.pkgs = packageSet;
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
              sandboxes.dev = {
                gpu = false;
                audio = false;
                inheritAppearance = false;
              };
            };
          };
        }
        extra
      ];
    }).config;
  evaluate = evaluateWith pkgs;
  automatic = evaluate { };
  emptyProfiles = evaluate {
    home-manager.users.alice.programs.nook.sandboxes = lib.mkForce { };
  };
  disabled = evaluate {
    home-manager.users.alice.programs.nook.enable = lib.mkForce false;
  };
  explicit = evaluate {
    users.users.alice.uid = 4242;
    users.groups.alice.gid = 4343;
    home-manager.users.alice.programs.nook.sandboxes.dev.nixosModules = [
      { networking.hostName = "workstation"; }
    ];
    home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment = [ "CUSTOM_HINT" ];
    home-manager.users.alice.programs.nook.sandboxes.dev.extraSystemCalls = [ "perf_event_open" ];
    home-manager.users.alice.programs.nook.sandboxes.dev.resourceLimits = {
      CORE = 0;
      MEMLOCK = "64M";
    };
  };
  nixDefaults = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.nix = true;
  };
  nixLogsDisabled = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev = {
      nix = true;
      nixBuildLogs = false;
    };
  };
  noProcRemount = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.remountProcfs = false;
  };
  removedOverride = evaluate {
    home-manager.users.alice.programs.nook.host.uid = lib.mkForce 1002;
  };
  reservedStaticEnvironment = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.environment.HOME = "/tmp/escape";
  };
  reservedForwardedEnvironment = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment = [ "DISPLAY" ];
  };
  # Whoever holds the terminal's resume token can register host commands.
  reservedResumeToken = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment = [ "OSC7577_TOKEN" ];
  };
  # The entry script reads NOOK_ENTRY_DIRECTORY from the helper only.
  reservedEntryDirectory = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.environment.NOOK_ENTRY_DIRECTORY = "/etc";
  };
  forwardedEntryDirectory = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment = [ "NOOK_ENTRY_DIRECTORY" ];
  };
  stayOn = evaluate {
    home-manager.users.alice.programs.nook.stay = true;
  };
  # The launcher wrapper's build script: where NOOK_STAY is set, if anywhere.
  launchers =
    config:
    (lib.findFirst (
      p: p.name == "nook-launchers"
    ) (throw "no nook-launchers") config.home-manager.users.alice.home.packages).buildCommand;
  completionOn = evaluate {
    home-manager.users.alice.programs.nook.sandboxes.dev.directoryCompletion = true;
  };
  staleNook = pkgs.writeShellScriptBin "nk" "exit 99";
  stalePackageSet = pkgs.extend (_: _: { nook = staleNook; });
  stalePackageDefault =
    (evaluateWith stalePackageSet { }).home-manager.users.alice.programs.nook.package;
  appearanceGuest =
    extra:
    (evaluate {
      home-manager.users.alice.programs.nook.sandboxes.dev = {
        inheritAppearance = lib.mkForce true;
      }
      // extra;
    }).home-manager.users.alice.programs.nook.sandboxes.dev._container;
  portalTheme = appearanceGuest { };
  qtTheme = appearanceGuest {
    nixosModules = [
      {
        qt.enable = true;
        qt.platformTheme = "qt5ct";
      }
    ];
  };
  explicitTheme = appearanceGuest {
    environment.QT_QPA_PLATFORMTHEME = "custom";
  };
  documentationGuest =
    sandbox:
    (evaluate {
      home-manager.users.alice.programs.nook.sandboxes.dev = sandbox;
    }).home-manager.users.alice.programs.nook.sandboxes.dev._container;
  documentationModule = module: documentationGuest { nixosModules = [ module ]; };
  hasMan =
    guest:
    lib.elem pkgs.man-db guest.environment.systemPackages
    && lib.elem "/share/man" guest.environment.pathsToLink;
  documentationOn = documentationGuest { documentation = true; };
  # What Home Manager in the guest does about man pages.
  homeMan =
    sandbox:
    let
      home = (documentationGuest ({ homeManager = true; } // sandbox)).home-manager.users.alice;
    in
    {
      man = home.programs.man.enable;
      manual = home.manual.manpages.enable;
    };
  homeManOf = man: manual: { inherit man manual; };
  preferenceOverrides = {
    MOZ_ENABLE_WAYLAND = "0";
    QT_QPA_PLATFORM = "xcb";
    NIXOS_OZONE_WL = "0";
    XDG_SESSION_TYPE = "x11";
    GDK_DEBUG = "fatal-warnings";
    GTK_USE_PORTAL = "0";
    GIO_USE_PORTALS = "0";
    NOTIFY_FORCE_PORTAL = "0";
    NIXOS_XDG_OPEN_USE_PORTAL = "0";
    QT_STYLE_OVERRIDE = "breeze";
    XCURSOR_THEME = "breeze_cursors";
    XCURSOR_SIZE = "32";
  };
  configuredPreferences = appearanceGuest {
    portals = true;
    nixosModules = [
      {
        environment.variables = preferenceOverrides // {
          XCURSOR_SIZE = 32;
          XDG_STATE_HOME = "$HOME/state/$USER";
        };
        environment.sessionVariables.XCURSOR_PATH = lib.mkBefore [ "/custom/100%/icons" ];
        environment.profileRelativeSessionVariables.XCURSOR_PATH = [ "/custom-cursors" ];
        fonts.fontconfig.enable = false;
      }
    ];
  };
  profilePreferences = appearanceGuest {
    portals = true;
    environment = preferenceOverrides // {
      XCURSOR_PATH = "/preferred/icons:/more/icons";
    };
  };
  unsetPreferences = appearanceGuest {
    nixosModules = [
      { environment.variables.GDK_DEBUG = null; }
    ];
  };
  disabledAppearance = automatic.home-manager.users.alice.programs.nook.sandboxes.dev._container;
  themeReachesApplications = guest: theme: guest.environment.variables.QT_QPA_PLATFORMTHEME == theme;
  service = "sandbox-ualice-dev@";
  guest = automatic.home-manager.users.alice.programs.nook;
in
# This check forces the guest derivation as well as host unit evaluation: an
# accidental dependency on nullable NixOS IDs must fail without booting a VM.
assert lib.any (
  a: !a.assertion && lib.hasInfix "resolved at launch" a.message
) removedOverride.home-manager.users.alice.assertions;
assert lib.any (
  a: !a.assertion && lib.hasInfix "cannot set Nook runtime variables: HOME" a.message
) reservedStaticEnvironment.home-manager.users.alice.assertions;
assert lib.any (
  a: !a.assertion && lib.hasInfix "cannot forward Nook runtime variables: DISPLAY" a.message
) reservedForwardedEnvironment.home-manager.users.alice.assertions;
assert lib.any (
  a: !a.assertion && lib.hasInfix "cannot forward Nook runtime variables: OSC7577_TOKEN" a.message
) reservedResumeToken.home-manager.users.alice.assertions;
assert lib.any (
  a: !a.assertion && lib.hasInfix "cannot set Nook runtime variables: NOOK_ENTRY_DIRECTORY" a.message
) reservedEntryDirectory.home-manager.users.alice.assertions;
assert lib.any (
  a:
  !a.assertion && lib.hasInfix "cannot forward Nook runtime variables: NOOK_ENTRY_DIRECTORY" a.message
) forwardedEntryDirectory.home-manager.users.alice.assertions;
# The selector exits after an entry unless programs.nook.stay is set.
assert !(lib.hasInfix "NOOK_STAY" (launchers automatic));
assert lib.hasInfix "--set-default NOOK_STAY 1" (launchers stayOn);
# Directory completion is off by default: no guest socket unit.
assert !(guest.sandboxes.dev._container.systemd.user.sockets ? sandbox-directory-completion);
assert
  completionOn.home-manager.users.alice.programs.nook.sandboxes.dev._container.systemd.user.sockets
    ? sandbox-directory-completion;
# Documentation is off by default, and a guest module's own setting decides,
# also when it is only a default.
assert !guest.sandboxes.dev._container.documentation.enable;
assert !(lib.elem pkgs.man-db guest.sandboxes.dev._container.environment.systemPackages);
assert hasMan documentationOn;
assert !documentationOn.documentation.nixos.enable;
assert hasMan (documentationModule {
  documentation.enable = true;
});
assert hasMan (documentationModule {
  documentation.enable = lib.mkDefault true;
});
assert
  (documentationModule { documentation.man.enable = lib.mkDefault true; }).documentation.man.enable;
assert
  !(documentationGuest {
    documentation = true;
    nixosModules = [ "${pkgs.path}/nixos/modules/profiles/minimal.nix" ];
  }).documentation.enable;
# Home Manager's man and its own man page follow the guest's documentation,
# unless its modules set them, also when that is only a default.
assert homeMan { } == homeManOf false false;
assert homeMan { documentation = true; } == homeManOf true true;
assert homeMan { nixosModules = [ { documentation.enable = true; } ]; } == homeManOf true true;
assert
  homeMan {
    documentation = true;
    nixosModules = [ { documentation.enable = false; } ];
  } == homeManOf false false;
assert
  homeMan { homeManagerModules = [ { programs.man.enable = true; } ]; } == homeManOf true false;
assert
  homeMan {
    homeManagerModules = [
      {
        programs.man.enable = lib.mkDefault true;
        manual.manpages.enable = lib.mkDefault true;
      }
    ];
  } == homeManOf true true;
assert automatic.users.users.alice.uid == null;
assert !guest.hostIntegration.enable;
assert !(automatic.home-manager.users.alice.home.activation ? installNookHost);
assert emptyProfiles.home-manager.users.alice.home.activation ? removeNookDesktopEntries;
assert disabled.home-manager.users.alice.home.activation ? removeNookDesktopEntries;
assert lib.hasInfix "/applications/nook-sandbox" (
  emptyProfiles.home-manager.users.alice.home.activation.removeNookDesktopEntries.data
);
assert
  !(builtins.hasAttr "nook-desktop-entries" (
    emptyProfiles.home-manager.users.alice.systemd.user.services
  ));
assert automatic.users.groups.alice.gid == null;
assert guest.guest.uid == null && guest.guest.gid == 100;
assert guest.sandboxes.dev._container.users.users.alice.uid == null;
assert explicit.home-manager.users.alice.programs.nook.guest.uid == 4242;
assert lib.elem "XDG_CURRENT_DESKTOP" guest.sandboxes.dev.hostEnvironment;
assert lib.elem "TERM" guest.sandboxes.dev.hostEnvironment;
assert lib.elem "COLORTERM" guest.sandboxes.dev.hostEnvironment;
assert !(lib.elem "NIX_PATH" guest.sandboxes.dev.hostEnvironment);
assert lib.elem "NIX_PATH"
  nixDefaults.home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment;
assert nixDefaults.home-manager.users.alice.programs.nook.sandboxes.dev.nixBuildLogs;
assert !nixLogsDisabled.home-manager.users.alice.programs.nook.sandboxes.dev.nixBuildLogs;
assert guest.sandboxes.dev._container.systemd.services ? sandbox-procfs;
assert
  !(
    noProcRemount.home-manager.users.alice.programs.nook.sandboxes.dev._container.systemd.services
      ? sandbox-procfs
  );
assert
  !(lib.elem "sandbox-procfs.service" noProcRemount.home-manager.users.alice.programs.nook.sandboxes.dev._container.systemd.services.sandbox-ready.requires);
assert
  !(lib.elem "sandbox-procfs.service" noProcRemount.home-manager.users.alice.programs.nook.sandboxes.dev._container.systemd.services.sandbox-user-manager.requires);
assert
  !(lib.elem "sandbox-procfs.service" noProcRemount.home-manager.users.alice.programs.nook.sandboxes.dev._container.systemd.services.sandbox-user-manager.after);
assert lib.elem "CUSTOM_HINT"
  explicit.home-manager.users.alice.programs.nook.sandboxes.dev.hostEnvironment;
assert
  explicit.home-manager.users.alice.programs.nook.sandboxes.dev.extraSystemCalls == [
    "perf_event_open"
  ];
assert stalePackageDefault.outPath != staleNook.outPath;
assert themeReachesApplications portalTheme "xdgdesktopportal";
assert themeReachesApplications qtTheme "qt5ct";
assert themeReachesApplications explicitTheme "custom";
assert lib.all (
  name:
  configuredPreferences.environment.variables.${name} == preferenceOverrides.${name}
  && profilePreferences.environment.variables.${name} == preferenceOverrides.${name}
) (builtins.attrNames preferenceOverrides);
assert !configuredPreferences.fonts.fontconfig.enable;
assert portalTheme.fonts.fontconfig.enable;
assert lib.elem pkgs.adwaita-fonts portalTheme.fonts.packages;
assert !(unsetPreferences.environment.variables ? GDK_DEBUG);
assert !(disabledAppearance.environment.variables ? GDK_DEBUG);
assert !(disabledAppearance.environment.variables ? GTK_USE_PORTAL);
assert profilePreferences.environment.variables.XCURSOR_PATH == "/preferred/icons:/more/icons";
assert
  configuredPreferences.environment.etc
    ? "systemd/user-environment-generators/20-nook-session-environment";
assert guest.sandboxes.dev._container.networking.hostName == "";
assert !(guest.sandboxes.dev._container.environment.etc ? hostname);
assert
  explicit.home-manager.users.alice.programs.nook.sandboxes.dev._container.networking.hostName
  == "workstation";
assert guest.sandboxes.dev._container.programs.dconf.enable;
assert lib.elem pkgs.dconf guest.sandboxes.dev._container.services.dbus.packages;
assert lib.elem pkgs.dconf guest.sandboxes.dev._container.systemd.packages;
assert automatic.systemd.services.${service}.serviceConfig.RuntimeDirectory == "nook-ualice-dev-%i";
assert
  automatic.environment.etc."sandbox/helpers/ualice".source
  == "${guest.package}/bin/.nook-root-wrapped";
assert lib.hasInfix "/etc/sandbox/helpers/ualice" automatic.security.polkit.extraConfig;
assert explicit.systemd.services ? ${service};
assert !(automatic.systemd.services ? "sandbox-4242-dev@");
assert explicit.systemd.services."sandbox-4242-dev@".restartIfChanged == false;
assert explicit.systemd.services."sandbox-4242-dev@".requires == [ ];
assert explicit.systemd.services."sandbox-4242-dev@".wants == [ "systemd-machined.socket" ];
assert explicit.systemd.services."sandbox-4242-dev@".after == [ "systemd-machined.socket" ];
assert explicit.systemd.services."sandbox-4242-dev@".unitConfig.X-StopOnRemoval == false;
assert explicit.systemd.services.${service}.serviceConfig.LimitCORE == 0;
assert explicit.systemd.services.${service}.serviceConfig.LimitMEMLOCK == "64M";
pkgs.writeText "nook-module-identity" (
  builtins.toJSON {
    guestProfile = guest.sandboxes.dev._profile.outPath;
    unit = automatic.systemd.services.${service}.serviceConfig.ExecStart;
    catalog = automatic.environment.etc."sandbox/profiles/ualice/dev".source.outPath;
  }
)
