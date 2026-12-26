# Run this check inside the existing dev sandbox: nix build .#checks.x86_64-linux.integration
{
  pkgs,
  home-manager,
  benchmark ? false,
  diagnostics ? false,
}:
let
  portalPython = pkgs.python3.withPackages (p: [
    p.dbus-python
    p.pygobject3
  ]);
  testPortal = pkgs.runCommand "sandbox-test-portal" { } ''
    mkdir -p "$out/share/xdg-desktop-portal/portals"
    cat > "$out/share/xdg-desktop-portal/portals/sandboxtest.portal" <<'PORTAL'
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.sandboxtest
    Interfaces=org.freedesktop.impl.portal.FileChooser;org.freedesktop.impl.portal.Settings;org.freedesktop.impl.portal.ScreenCast;org.freedesktop.impl.portal.AppChooser;org.freedesktop.impl.portal.Notification;
    PORTAL
  '';
  guestPortal = pkgs.writeTextDir "share/xdg-desktop-portal/portals/guesttest.portal" ''
    [portal]
    DBusName=org.freedesktop.impl.portal.desktop.guesttest
    Interfaces=org.freedesktop.impl.portal.FileChooser;
  '';
  guestChooser = fileChooser: hostSessionBus: {
    inherit hostSessionBus;
    audio = false;
    network = false;
    packages = [ portalPython ];
    portals = {
      enable = true;
      inherit fileChooser;
    };
    nixosModules = [
      {
        xdg.portal = {
          enable = true;
          extraPortals = [ guestPortal ];
          config.common.default = [ "guesttest" ];
        };
        systemd.user.services.guest-test-portal = {
          wantedBy = [ "default.target" ];
          serviceConfig = {
            Type = "dbus";
            BusName = "org.freedesktop.impl.portal.desktop.guesttest";
            ExecStart = "${portalPython}/bin/python3 ${./sandbox-guest-backend.py}";
          };
        };
      }
      (
        { lib, ... }:
        lib.mkIf (fileChooser == "ask") {
          systemd.user.services.sandbox-portals.environment.NOOK_ASK_CHOOSER = lib.mkForce (
            toString (
              pkgs.writeShellScript "answer-guest" ''
                echo "$@" >> "$HOME/prompts"
                echo guest
              ''
            )
          );
        }
      )
    ];
  };
  # The guest's own handlers: one that works, one that hands links straight
  # back to xdg-open, and one that can't start.
  guestLinkHandler =
    name: scheme: exec: terminal:
    pkgs.makeDesktopItem {
      inherit terminal;
      name = "guest-${name}";
      desktopName = "Guest ${name}";
      noDisplay = true;
      exec = "${exec} %u";
      mimeTypes = [ "x-scheme-handler/${scheme}" ];
    };
  # A relative Exec only starts with the PATH of sandbox commands.
  guestBrowser = pkgs.writeShellScriptBin "guest-browser" ''
    # Nothing of the bridge's own environment may reach it.
    ! env | grep -E '^(NOOK_(LINK|ASK|SANDBOX|GUEST)|RUST_BACKTRACE)' || exit 1
    printf '%s|%s|%s\n' "$1" "$DBUS_SESSION_BUS_ADDRESS" "''${XDG_ACTIVATION_TOKEN-unset}" >> "$HOME/links"
    # Stay, as a browser does, to show that the bridge doesn't stop it.
    exec sleep infinity
  '';
  guestLoop = pkgs.writeShellScript "guest-loop" ''
    echo "$1" >> "$HOME/loops"
    exec xdg-open "$1"
  '';
  dbusLinkApp = "${portalPython}/bin/python3 ${./sandbox-dbus-link-app.py}";
  # GLib only calls the entry's name on the bus and never runs its command.
  guestDbusHandler =
    name: scheme:
    pkgs.makeDesktopItem {
      name = "org.example.${name}";
      desktopName = name;
      noDisplay = true;
      exec = "false";
      dbusActivatable = true;
      mimeTypes = [ "x-scheme-handler/${scheme}" ];
    };
  guestDbusService =
    name: exec:
    pkgs.writeTextDir "share/dbus-1/services/org.example.${name}.service" ''
      [D-BUS Service]
      Name=org.example.${name}
      Exec=${exec}
    '';
  linkHandlers = [
    guestBrowser
    (guestLinkHandler "browser" "https" "guest-browser" false)
    (guestLinkHandler "mail" "mailto" "guest-browser" false)
    # Only the configured default may open links.
    (guestLinkHandler "another" "https" "false" false)
    (guestLinkHandler "loop" "loop" "${guestLoop}" false)
    # There is no terminal to start it in.
    (guestLinkHandler "broken" "broken" "guest-browser" true)
    (guestDbusHandler "Slow" "slow")
    (guestDbusService "Slow" "${dbusLinkApp} org.example.Slow")
    (guestDbusHandler "Failing" "failing")
    (guestDbusService "Failing" "${pkgs.coreutils}/bin/false")
    # Without a service file it has to run already.
    (guestDbusHandler "Running" "running")
    (pkgs.writeShellScriptBin "guest-running" "exec ${dbusLinkApp} org.example.Running")
  ];
  linkGuest = openUri: hostSessionBus: dbus: {
    inherit hostSessionBus;
    audio = false;
    network = false;
    packages = [ portalPython ] ++ linkHandlers;
    portals = {
      enable = true;
      inherit openUri;
    };
    nixosModules = [
      {
        xdg.mime.defaultApplications."x-scheme-handler/https" = "guest-browser.desktop";
        # GVfs rewrites links that pass through a GFile.
        environment.sessionVariables.GIO_EXTRA_MODULES = [ "${pkgs.gvfs}/lib/gio/modules" ];
        services.dbus.packages = [ pkgs.gvfs ];
        services.dbus.implementation = dbus;
      }
      (
        { lib, ... }:
        lib.mkIf (openUri == "ask") {
          systemd.user.services.sandbox-portals.environment.NOOK_ASK_LINK = lib.mkForce (
            toString (
              pkgs.writeShellScript "answer-link" ''
                (IFS='|'; echo "$*") >> "$HOME/prompts"
                cat "$HOME/answer"
              ''
            )
          );
        }
      )
    ];
  };
  urlHandler = pkgs.makeDesktopItem {
    name = "sandbox-url-test";
    desktopName = "Sandbox URL test";
    noDisplay = true;
    exec = "${pkgs.writeShellScript "sandbox-record-uri" ''
      printf '%s\n' "$@" >> "$HOME/portal-uris"
    ''} %u";
    mimeTypes = [
      "x-scheme-handler/https"
      "x-scheme-handler/http"
      "x-scheme-handler/hostonly"
      "x-scheme-handler/loop"
      "x-scheme-handler/broken"
      "x-scheme-handler/slow"
      "x-scheme-handler/failing"
      "x-scheme-handler/running"
    ];
  };
  qtPortalCheck =
    pkgs.runCommand "sandbox-qt-portal-check"
      {
        nativeBuildInputs = [
          pkgs.pkg-config
          pkgs.qt6.wrapQtAppsHook
        ];
        buildInputs = [
          pkgs.qt6.qtbase
          pkgs.qt6.qtwayland
        ];
      }
      ''
        mkdir -p "$out/bin"
        ${pkgs.stdenv.cc}/bin/c++ -std=c++17 ${pkgs.writeText "sandbox-qt-portal-check.cpp" ''
          #include <QApplication>
          #include <QFile>
          #include <QFileDialog>
          #include <QStyleHints>
          #include <QTimer>
          #include <iostream>
          int main(int argc, char **argv) {
              QApplication app(argc, argv);
              if (app.arguments().contains("--appearance-only")) {
                  if (app.styleHints()->colorScheme() != Qt::ColorScheme::Dark)
                      return 3;
                  std::cout << "host dark theme active" << std::endl;
                  return 0;
              }
              // The theme queries portal capabilities asynchronously. Model
              // a user opening a dialog after the application's event loop starts.
              QTimer::singleShot(500, [&app] {
                  QFile file(QFileDialog::getOpenFileName(nullptr, "qt-open"));
                  if (!file.open(QIODevice::ReadOnly)) { app.exit(1); return; }
                  if (file.readAll() != "updated through portal\n") { app.exit(2); return; }
                  std::cout << file.fileName().toStdString() << std::endl;
                  app.quit();
              });
              return app.exec();
          }
        ''} $(pkg-config --cflags --libs Qt6Widgets) -o "$out/bin/sandbox-qt-portal-check"
        wrapQtApp "$out/bin/sandbox-qt-portal-check"
      '';
  fhsRuntime = pkgs.buildFHSEnv {
    name = "sandbox-test-fhs";
    targetPkgs = packages: [
      packages.bash
      packages.coreutils
    ];
    runScript = "bash";
  };
  # A long-running GUI application. Desktop launchers return once it has
  # started, and it must outlive the entry command that launched it. It
  # records the session bus it was given and, once it has reached the
  # compositor, its PID.
  longRunningGui =
    name:
    pkgs.writeShellScript name ''
      set -eu
      printf '%s\n' "''${DBUS_SESSION_BUS_ADDRESS-}" > "$XDG_RUNTIME_DIR/${name}.bus"
      ${pkgs.wayland-utils}/bin/wayland-info > /dev/null
      echo $$ > "$XDG_RUNTIME_DIR/${name}.pid"
      exec ${pkgs.coreutils}/bin/sleep 300
    '';
  # Launched through D-Bus activation: its desktop entry is DBusActivatable
  # and it ships the matching session service.
  desktopApp = pkgs.runCommand "sandbox-desktop-test" { } ''
    mkdir -p "$out/bin" "$out/share/applications" "$out/share/icons/hicolor/scalable/apps" \
      "$out/share/dbus-1/services"
    ln -s ${longRunningGui "check-gui"} "$out/bin/check-gui"
    cat > "$out/share/dbus-1/services/org.example.SandboxCheck.service" <<SERVICE
    [D-BUS Service]
    Name=org.example.SandboxCheck
    Exec=$out/bin/check-gui
    SERVICE
    cat > "$out/share/applications/org.example.SandboxCheck.desktop" <<'DESKTOP'
    [Desktop Entry]
    Type=Application
    Name=Sandbox Icon Check
    Exec=check-gui %U
    TryExec=check-gui
    Icon=org.example.SandboxCheck
    StartupWMClass=org.example.SandboxCheck
    DBusActivatable=true
    X-Flatpak=old.wrong.Identity
    Hidden=true
    NoDisplay=true
    OnlyShowIn=KDE;
    NotShowIn=GNOME;
    DESKTOP
    echo '<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect width="48" height="48" fill="blue"/></svg>' > "$out/share/icons/hicolor/scalable/apps/org.example.SandboxCheck.svg"
  '';
  # D-Bus activated in a profile whose commands use the host's proxied bus.
  dbusGuiApp = pkgs.runCommand "sandbox-dbus-gui-test" { } ''
    mkdir -p "$out/bin" "$out/share/applications" "$out/share/dbus-1/services"
    ln -s ${longRunningGui "dbus-gui"} "$out/bin/dbus-gui"
    cat > "$out/share/dbus-1/services/org.example.DbusGui.service" <<SERVICE
    [D-BUS Service]
    Name=org.example.DbusGui
    Exec=$out/bin/dbus-gui
    SERVICE
    cat > "$out/share/applications/org.example.DbusGui.desktop" <<'DESKTOP'
    [Desktop Entry]
    Type=Application
    Name=D-Bus GUI Check
    Exec=false
    DBusActivatable=1
    DESKTOP
  '';
  # Installed into the guest's packages; its desktop entry is created at
  # runtime inside the guest, as a game launcher would.
  exportedGame = pkgs.runCommand "sandbox-exported-game" { } ''
    mkdir -p "$out/bin"
    ln -s ${longRunningGui "exported-game"} "$out/bin/exported-game"
  '';
  # Launched by spawning its Exec line, like most applications.
  plainGuiApp = pkgs.runCommand "sandbox-plain-gui-test" { } ''
    mkdir -p "$out/bin" "$out/share/applications"
    ln -s ${longRunningGui "plain-gui"} "$out/bin/plain-gui"
    cat > "$out/share/applications/org.example.PlainGui.desktop" <<'DESKTOP'
    [Desktop Entry]
    Type=Application
    Name=Plain GUI Check
    Exec=plain-gui %U
    DESKTOP
  '';
  image = pkgs.runCommand "sandbox-podman-test.tar" { nativeBuildInputs = [ pkgs.gnutar ]; } ''
    mkdir -p root/bin
    cp ${pkgs.bash}/bin/bash root/bin/sh
    tar --owner=123 --group=456 -C root -cf "$out" .
  '';
  policy = pkgs.writeText "sandbox-test-image-policy.json" ''{"default":[{"type":"insecureAcceptAnything"}]}'';
in
pkgs.testers.runNixOSTest {
  name = "sandbox-nspawn";
  nodes.machine = { ... }: {
    imports = [
      (import ../nix/nixos.nix { inherit home-manager; })
    ];
    nixpkgs.pkgs = pkgs.lib.mkForce pkgs;
    # The guest Nix broker must remove this authority before exposing the
    # daemon socket, even when the sandbox owner is trusted on the host.
    nix.settings.trusted-users = [
      "root"
      "alice"
    ];
    specialisation = pkgs.lib.optionalAttrs (!benchmark && !diagnostics) {
      updated.configuration.home-manager.users.alice.programs.nook.sandboxes = {
        check = {
          environment.NOOK_TEST_REVISION = pkgs.lib.mkForce "updated";
          portals.fileChooser = "guest";
          portals.openUri = "guest";
          homeManagerModules = [
            {
              home.file.reload-version.text = "updated\n";
              # A file dropped from the configuration must lose its link.
              home.file.orphan-check.enable = false;
              home.packages = [ pkgs.hello ];
            }
          ];
        };
        # Exercise the restart-required path while check exercises a compatible
        # live reload during the same host switch.
        fallback.network = pkgs.lib.mkForce true;
        # A changed profile whose instance was stopped before the switch must
        # not leave a stale reload job that fails the host activation.
        no-portals.environment.NOOK_STOPPED_REVISION = "updated";
      };
    };
    services.pipewire.enable = true;
    services.pipewire.pulse.enable = true;
    services.pipewire.extraConfig.pipewire."90-sandbox-test"."context.objects" = [
      {
        factory = "adapter";
        args = {
          "factory.name" = "support.null-audio-sink";
          "node.name" = "portal-test-source";
          "media.class" = "Audio/Sink";
          "audio.position" = [
            "FL"
            "FR"
          ];
        };
      }
    ];
    # Keep the fixture independent of the developer host's timezone. The
    # integration assertion below verifies that this NixOS value reaches the
    # guest unchanged.
    time.timeZone = "Europe/Berlin";
    services.unbound = {
      enable = true;
      settings.server = {
        local-zone = ''"sandbox.test." static'';
        local-data = ''"search-check.sandbox.test. IN A 192.0.2.73"'';
      };
    };
    xdg.portal.extraPortals = [ testPortal ];
    xdg.portal.config.common.default = [ "sandboxtest" ];
    systemd.user.services.sandbox-test-portal = {
      wantedBy = [ "default.target" ];
      path = [ pkgs.pipewire ];
      serviceConfig = {
        Type = "dbus";
        BusName = "org.freedesktop.impl.portal.desktop.sandboxtest";
        ExecStart = "${portalPython}/bin/python3 ${./sandbox-portal-backend.py}";
      };
      unitConfig.ConditionUser = "alice";
    };
    virtualisation.memorySize = 4096;
    virtualisation.cores = 4;
    users.users.alice = {
      isNormalUser = true;
      uid = 1000;
      linger = true;
      extraGroups = pkgs.lib.optional benchmark "systemd-journal";
    };
    # Exercise account allocation at activation: neither ID exists in the Nix
    # configuration, and this owner's IDs differ from the guest's 1000/100.
    users.groups.bob = { };
    users.users.bob = {
      isNormalUser = true;
      group = "bob";
      linger = true;
    };
    home-manager.users.bob = {
      home.stateVersion = "26.05";
      programs.nook = {
        enable = true;
        sandboxes.dev = {
          shell = pkgs.bashInteractive;
          gpu = false;
          audio = false;
          network = false;
          stateDirectory = ".sandbox/dev";
          hostSessionBus = false;
          inheritAppearance = false;
          homeManagerModules = [
            (
              { config, ... }:
              {
                dconf.settings."org/gnome/desktop/interface" = {
                  gtk-theme = "Adwaita-dark";
                  icon-theme = "Adwaita";
                  color-scheme = "prefer-dark";
                };
                # Home Manager must find its previous generation under a
                # custom state home as well.
                xdg.enable = true;
                xdg.stateHome = "${config.home.homeDirectory}/.state";
              }
            )
          ];
        };
      };
    };
    systemd.services.test-device = {
      wantedBy = [ "multi-user.target" ];
      serviceConfig.Type = "oneshot";
      script = ''
        if [ ! -e /dev/sandbox-test ]; then
          mknod -m666 /dev/sandbox-test c 1 3
        fi
        test -c /dev/sandbox-test
        test "$(stat -c '%t:%T' /dev/sandbox-test)" = "1:3"
      '';
    };
    systemd.user.services.test-x11-sockets = {
      wantedBy = [ "default.target" ];
      unitConfig.ConditionUser = "alice";
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${pkgs.writeText "host-x11-test.py" ''
        import socket
        import time
        sockets = []
        for address in ["/tmp/.X11-unix/X77", chr(0) + "/tmp/.X11-unix/X77"]:
            listener = socket.socket(socket.AF_UNIX)
            listener.bind(address)
            listener.listen()
            sockets.append(listener)
        time.sleep(100000)
      ''}";
    };
    systemd.user.services.test-compositor = {
      wantedBy = [ "default.target" ];
      bindsTo = [ "graphical-session.target" ];
      after = [ "graphical-session.target" ];
      serviceConfig.ExecStart = "${pkgs.weston}/bin/weston --backend=headless --renderer=pixman --socket=wayland-test --idle-time=0 --no-config";
      unitConfig.ConditionUser = "alice";
    };
    systemd.user.services.xdg-desktop-portal-gtk.environment.WAYLAND_DISPLAY = "wayland-test";
    systemd.user.services.xdg-desktop-portal.environment.XDG_DATA_DIRS =
      "/run/current-system/sw/share:/etc/profiles/per-user/alice/share";
    systemd.user.services.sandbox-network-test = {
      # Use a non-ephemeral port so pasta's default auto-mirroring would
      # occupy it in the guest and make the independent-bind test fail.
      wantedBy = [ "default.target" ];
      unitConfig.ConditionUser = "alice";
      serviceConfig.ExecStart = "${pkgs.python3}/bin/python3 ${pkgs.writeText "sandbox-host-network.py" ''
        from http.server import BaseHTTPRequestHandler, HTTPServer
        import socket

        udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        udp.bind(("127.0.0.1", 18761))

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"host loopback works")
        HTTPServer(("127.0.0.1", 18761), Handler).serve_forever()
      ''}";
    };
    home-manager.useGlobalPkgs = true;
    home-manager.useUserPackages = true;
    home-manager.users.alice = {
      home.username = "alice";
      home.homeDirectory = "/home/alice";
      home.stateVersion = "26.05";
      xdg.mimeApps = {
        enable = true;
        defaultApplications."x-scheme-handler/https" = [ "sandbox-url-test.desktop" ];
      };
      programs.nook.enable = true;
      # The helpers that handle guest data fail instead of running without
      # Landlock; bob keeps the default.
      programs.nook.landlock = "required";
      programs.nook.defaults = { lib, ... }: {
        shell = lib.mkDefault pkgs.bashInteractive;
        gpu = lib.mkDefault false;
        environment.SANDBOX_SHARED_MODULE = "applied";
      };
      programs.nook.sandboxes.check = {
        stateDirectory = ".sandbox/check";
        # Off by default; this test covers it. `pinned` keeps it off.
        directoryCompletion = true;
        hostEnvironment = [ "NOOK_TEST_HOST_ENV" ];
        environment.NOOK_TEST_REVISION = "original";
        environment.NOOK_TEST_HOST_ENV = "static";
        imports = [
          { environment.SANDBOX_PROFILE_IMPORT = "applied"; }
        ];
        environment.GI_TYPELIB_PATH = pkgs.lib.makeSearchPath "lib/girepository-1.0" [
          pkgs.gtk4
          pkgs.pango.out
          pkgs.gdk-pixbuf
          pkgs.graphene
          pkgs.harfbuzz
          pkgs.gobject-introspection
        ];
        audio = true;
        devices = [
          "/dev/sandbox-test"
          "/dev/kmsg"
        ];
        devicePatterns = [ "/dev/sandbox-hotplug*" ];
        hostSessionBus = false;
        portals.enable = true;
        # Extra application permissions must not replace portal access.
        sessionBusPolicies."org.freedesktop.secrets" = "talk";
        dnsSearch = [ "sandbox.test" ];
        startX = true;
        extraSystemCalls = [ "perf_event_open" ];
        resourceLimits = {
          CORE = 0;
          MEMLOCK = "64M";
        };
        systemBusPolicies."org.freedesktop.hostname1" = "talk";
        podman = true;
        nix = true;
        nixosModules = [
          {
            environment.variables.NOOK_TEST_NIXOS_ENV = "from-nixos";
            networking.hosts = {
              "127.0.0.1" = [ "project.test" ];
              "::1" = [ "project.test" ];
            };
            systemd.services.profile-module-check = {
              wantedBy = [ "multi-user.target" ];
              serviceConfig = {
                Type = "oneshot";
                RemainAfterExit = true;
                ExecStart = "${pkgs.coreutils}/bin/true";
              };
            };
          }
        ];
        guiEntryPoint = "/bin/check-gui";
        desktopFile = "org.example.SandboxCheck.desktop";
        desktopNameSuffix = " (sandbox)";
        packages = with pkgs; [
          desktopApp
          fhsRuntime
          bashInteractive
          wayland-utils
          portalPython
          guestBrowser
          (guestLinkHandler "browser" "https" "guest-browser" false)
          fontconfig
          xdpyinfo
          postgresql
          openssh
          pipewire
          pulseaudio
          util-linux
          gnugrep
          curl
          libnotify
          perf
          qtPortalCheck
        ];
        bindMounts = [
          {
            source = "/home/alice/.sandbox/check/instances/main/home/SharedStorage";
            target = "/home/alice/SharedStorage";
          }
          # Deliberately declare the child first. Both mountpoints are absent
          # initially, and preparation must use the nearest enclosing source.
          {
            source = "/home/alice/nested-share.txt";
            target = "/home/alice/Inbox/child/shared.txt";
          }
          {
            source = "/home/alice/inbox-source";
            target = "/home/alice/Inbox";
          }
          {
            source = "/home/alice/shared";
            target = "/shared";
          }
        ];
        mounts = {
          host-home = {
            source = {
              scope = "hostHome";
              path = "managed-host";
            };
            target = {
              scope = "sandboxHome";
              path = "ManagedHost";
            };
          };
          profile-shared = {
            source.scope = "profile";
            target = "/volumes/profile";
          };
          instance-private = {
            # Instance scope is the default. It follows the home lifecycle:
            # persistent for main/named homes and temporary for ephemeral ones.
            target = "/volumes/instance";
          };
        };
        homeManagerModules = [
          (
            { name, profileName, ... }:
            {
              home.file.module-arguments.text = "${profileName} ${name}\n";
            }
          )
          {
            home.sessionVariables.NOOK_TEST_HOME_ENV = "from-home-manager";
            programs.ssh = {
              enable = true;
              enableDefaultConfig = false;
              settings."example.invalid".hostname = "example.invalid";
            };
            dconf.settings."org/gnome/desktop/interface" = {
              gtk-theme = "Adwaita-dark";
              icon-theme = "Adwaita";
              color-scheme = "prefer-dark";
            };
            home.file.activation-check.text = "activated\n";
            home.file.orphan-check.text = "removed by the update\n";
            home.file.legacy-edit.text = "new managed configuration\n";
            home.file.legacy-directory.source = pkgs.writeTextDir "managed" "managed directory\n";
            systemd.user.services.postgres = {
              Unit.Description = "Sandbox test PostgreSQL";
              Service = {
                ExecStartPre = pkgs.writeShellScript "init-test-db" ''
                  if [ ! -d "$HOME/pgdata" ]; then
                    ${pkgs.postgresql}/bin/initdb -D "$HOME/pgdata" --no-locale --auth=trust
                  fi
                '';
                ExecStart = "${pkgs.postgresql}/bin/postgres -D %h/pgdata -k %t -c listen_addresses=''";
                KillSignal = "SIGINT";
              };
              Install.WantedBy = [ "default.target" ];
            };
            systemd.user.services.session-environment-check = {
              Unit.Description = "Check generated sandbox session environment";
              Service = {
                Type = "oneshot";
                RemainAfterExit = true;
                ExecStart = pkgs.writeShellScript "check-session-environment" ''
                  set -eu
                  test "$NOOK_TEST_NIXOS_ENV" = from-nixos
                  test "$NOOK_TEST_HOME_ENV" = from-home-manager
                  touch "$XDG_RUNTIME_DIR/nook-session-environment-ok"
                '';
              };
              Install.WantedBy = [ "default.target" ];
            };
            systemd.user.services.stubborn-shutdown = {
              Unit.Description = "Fixture that ignores graceful shutdown";
              Service.ExecStart = pkgs.writeShellScript "stubborn-shutdown" ''
                trap "" TERM
                while true; do sleep 1; done
              '';
            };
          }
        ];
      };
      programs.nook.sandboxes.links = linkGuest "guest" false "broker";
      programs.nook.sandboxes.linksbus = linkGuest "guest" true "dbus";
      programs.nook.sandboxes.asklinks = linkGuest "ask" false "broker";
      programs.nook.sandboxes.guest = guestChooser "guest" false;
      programs.nook.sandboxes.guestbus = guestChooser "guest" true;
      programs.nook.sandboxes.ask = guestChooser "ask" false;
      programs.nook.sandboxes.askbus = guestChooser "ask" true;
      programs.nook.sandboxes.direct = {
        portals.enable = true;
        hostSessionBus = true;
        gpu = false;
        audio = false;
        packages = [ portalPython ];
      };
      # A guest module exports NOOK_ENTRY_DIRECTORY itself, and entry_directory
      # for an application of its own. Only the value the privileged helper
      # passes may decide where an entry starts.
      programs.nook.sandboxes.pinned = {
        gpu = false;
        audio = false;
        network = false;
        nixosModules = [
          {
            environment.variables = {
              NOOK_ENTRY_DIRECTORY = "/etc";
              entry_directory = "/etc";
            };
          }
        ];
      };
      programs.nook.sandboxes.fallback = {
        persistent = false;
        gpu = false;
        audio = false;
        network = false;
        guiEntryPoint = "/bin/fallback-gui";
        packages = [ (pkgs.writeShellScriptBin "fallback-gui" "echo 'fallback GUI started'") ];
      };
      programs.nook.sandboxes.plain-gui = {
        persistent = false;
        gpu = false;
        audio = false;
        network = false;
        guiEntryPoint = "/bin/plain-gui";
        desktopFile = "org.example.PlainGui.desktop";
        packages = [ plainGuiApp ];
      };
      programs.nook.sandboxes.exporter = {
        gpu = false;
        audio = false;
        network = false;
        exportDesktopEntries = true;
        packages = [ exportedGame ];
      };
      programs.nook.sandboxes.dbus-gui = {
        persistent = false;
        gpu = false;
        audio = false;
        network = false;
        guiEntryPoint = "/bin/dbus-gui";
        desktopFile = "org.example.DbusGui.desktop";
        packages = [ dbusGuiApp ];
      };
      programs.nook.sandboxes.no-portals = {
        hostSessionBus = true;
        network = false;
        audio = false;
        packages = [
          portalPython
          qtPortalCheck
        ];
      };
      # Program status: nk reports while it starts an instance.
      programs.nook.sandboxes.status = {
        gpu = false;
        audio = false;
        network = false;
      };
      # Program resume: nk reports these sessions and `nk resume` accepts them.
      programs.nook.sandboxes.resumable = {
        gpu = false;
        audio = false;
        network = false;
        resume = true;
      };
      programs.nook.sandboxes.no-appearance = {
        hostSessionBus = false;
        inheritAppearance = false;
        remountProcfs = false;
        network = false;
        audio = false;
      };
    };
    environment.systemPackages = [
      pkgs.socat
      pkgs.desktop-file-utils
      urlHandler
    ]
    ++ pkgs.lib.optional diagnostics pkgs.trace-cmd;
    systemd.tmpfiles.rules = [
      "d /home/alice/.sandbox 0700 alice users -"
      "d /home/alice/.sandbox/check 0700 alice users -"
      "d /home/alice/shared 0700 alice users -"
      "d /home/alice/inbox-source 0700 alice users -"
      "f /home/alice/nested-share.txt 0600 alice users - nested-bind-works"
      "d /tmp/.X11-unix 1777 root root -"
    ];
  };
  testScript =
    { nodes, ... }:
    ''
      IMAGE = "${image}"
      POLICY = "${policy}"
      COREUTILS = "${pkgs.coreutils}"
      MOUNT = "${pkgs.util-linux}/bin/mount"
      PORTAL_CLIENT = "${./sandbox-portal-client.py}"
      GUEST_CLIENT = "${./sandbox-guest-client.py}"
      APPEARANCE_CLIENT = "${./sandbox-appearance-client.py}"
      DESKTOP_PYTHON = "${portalPython}/bin/python3"
      BENCHMARK_SCRIPT = "${./benchmark-sandbox.py}"
      PROFILE_SCRIPT = "${./profile-sandbox-startup.py}"
      NIXPKGS_PATH = "${pkgs.path}"
      NIX_BUILD_CHECK = "${pkgs.writeText "sandbox-nix-build-check.nix" ''
        builtins.derivation {
          name = "sandbox-daemon-proxy-check";
          system = "${pkgs.stdenv.hostPlatform.system}";
          # Reattach dependency context when the guest evaluates this file, so
          # the host daemon includes Bash's closure in the build sandbox.
          builder = (builtins.storePath "${pkgs.bash}") + "/bin/bash";
          args = [ "-c" "echo daemon-proxy-build-log >&2; echo daemon-proxy-works > $out" ];
        }
      ''}"
    ''
    + pkgs.lib.optionalString (!benchmark && !diagnostics) ''
      BASE_SYSTEM = "${nodes.machine.system.build.toplevel}"
      UPDATED_SYSTEM = "${nodes.machine.specialisation.updated.configuration.system.build.toplevel}"
      HOST_INSTALLER = "${nodes.machine.home-manager.users.alice.programs.nook.package}/bin/nook-host-install"
      HOST_CATALOG = "${nodes.machine.home-manager.users.alice.programs.nook.profiles}"
    ''
    + builtins.readFile (
      if diagnostics then
        ./profile-sandbox-startup-vm.py
      else if benchmark then
        ./benchmark-sandbox-vm.py
      else
        ./sandbox-systemd.py
    );
}
