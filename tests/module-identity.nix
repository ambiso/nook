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
  portalHome =
    portals:
    (evaluate {
      home-manager.users.alice = {
        _file = "/sandbox.nix";
        programs.nook.sandboxes.dev = { inherit portals; };
      };
    }).home-manager.users.alice;
  portalWarning =
    file: value: names:
    "programs.nook: `portals = ${value};` in ${file} is deprecated; write `portals.enable = ${value};` instead. Affected sandboxes: ${names}.";
  # A store path, as in a module imported from a flake input.
  sharedModule = "${pkgs.emptyFile}/shared.nix";
  sharedFile = "${sharedModule}, via option home-manager.users.alice.programs.nook.defaults";
  # The warnings with `portals = true;` in `defaults`, in sharedModule.
  sharedPortalWarnings =
    nook:
    (evaluate {
      home-manager.users.alice.imports = [
        {
          _file = sharedModule;
          programs.nook.defaults.portals = true;
        }
        {
          _file = "/sandbox.nix";
          programs = { inherit nook; };
        }
      ];
    }).home-manager.users.alice.warnings;
  portalMigration =
    enable:
    let
      legacy = portalHome enable;
      current = portalHome { inherit enable; };
      value = lib.boolToString enable;
      profile = home: home.programs.nook.sandboxes.dev._profile.drvPath;
    in
    legacy.warnings == [
      (portalWarning "/sandbox.nix" value "dev")
    ]
    && current.warnings == [ ]
    && current.programs.nook.sandboxes.dev.portals.enable == enable
    && profile legacy == profile current
    && (profile current == profile automatic.home-manager.users.alice) == (!enable);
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
  portalEnvironment =
    portals:
    (appearanceGuest {
      portals = {
        enable = true;
      }
      // portals;
    }).systemd.user.services.sandbox-portals.environment;
  chooserEnvironment = fileChooser: portalEnvironment { inherit fileChooser; };
  portalDialog = "${pkgs.callPackage ../portal-chooser { }}/bin/nk-portal-chooser";
  # Whether sandbox commands get the bus the portal bridge serves.
  usesGuestBus =
    portals:
    lib.hasInfix ''export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"'' (portalHome portals)
    .programs.nook.sandboxes.dev._entry.text;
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
    portals.enable = true;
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
    portals.enable = true;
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
assert !guest.sandboxes.dev.portals.enable;
assert guest.sandboxes.dev._warnings == [ ];
assert portalMigration true;
assert portalMigration false;
assert !(chooserEnvironment "host" ? NOOK_ASK_CHOOSER);
assert !(chooserEnvironment "guest" ? NOOK_ASK_CHOOSER);
assert (chooserEnvironment "ask").NOOK_ASK_CHOOSER == portalDialog;
assert (chooserEnvironment "ask").NOOK_SANDBOX == "dev";
# Links and files have separate modes. Host mode adds nothing for either.
assert portalEnvironment { openUri = "host"; } == portalEnvironment { };
assert lib.filter (lib.hasPrefix "NOOK_") (lib.attrNames (portalEnvironment { })) == [ ];
assert
  lib.filter (lib.hasPrefix "NOOK_") (
    lib.attrNames (portalEnvironment {
      openUri = "guest";
    })
  ) == [ "NOOK_LINK_OPENER" ];
assert
  removeAttrs (portalEnvironment { openUri = "ask"; }) [ "NOOK_LINK_OPENER" ] == portalEnvironment { }
  // {
    NOOK_ASK_LINK = portalDialog;
    NOOK_SANDBOX = "dev";
  };
assert !(chooserEnvironment "ask" ? NOOK_LINK_OPENER);
# Either one needs applications on the guest's bus.
assert
  map usesGuestBus [
    { }
    { enable = true; }
    {
      enable = false;
      openUri = "ask";
    }
    {
      enable = true;
      openUri = "guest";
    }
    {
      enable = true;
      openUri = "ask";
    }
    {
      enable = true;
      fileChooser = "guest";
    }
  ] == [
    false
    false
    false
    true
    true
    true
  ];
# A definition is reported once, with its own file, however many sandboxes
# inherit it.
assert sharedPortalWarnings { } == [ (portalWarning sharedFile "true" "dev") ];
assert
  sharedPortalWarnings { sandboxes.other = { }; }
  == [ (portalWarning sharedFile "true" "dev, other") ];
assert
  sharedPortalWarnings {
    sandboxes.dev.portals = true;
    sandboxes.other = { };
  } == [
    (portalWarning sharedFile "true" "dev, other")
    (portalWarning "/sandbox.nix" "true" "dev")
  ];
assert
  sharedPortalWarnings {
    enable = lib.mkForce false;
    sandboxes.dev.portals = true;
  } == [ ];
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
# The portal frontends are masked for the bridge only. Without portals, the
# guest gets no units for them.
assert !(guest.sandboxes.dev._container.systemd.user.services ? xdg-desktop-portal);
assert !(guest.sandboxes.dev._container.systemd.user.services ? xdg-document-portal);
assert !configuredPreferences.systemd.user.services.xdg-desktop-portal.enable;
assert !configuredPreferences.systemd.user.services.xdg-document-portal.enable;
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
