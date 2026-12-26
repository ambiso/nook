{ home-manager }:
{
  pkgs,
  lib,
  config,
  osConfig ? null,
  ...
}:
let
  inherit (lib) types;
  homeConfig = config;
  outer = config.programs.nook;
  declaredHostUid =
    if osConfig == null then
      null
    else
      lib.attrByPath [ "users" "users" homeConfig.home.username "uid" ] null osConfig;
  hostTimeZone = outer.host.timeZone;
  launcher = outer.package;
  # Interface numbers identify a single HID interface, never a whole USB device.
  devicePaths = {
    input = "/dev/input";
    hidraw = "/dev/hidraw*";
    usb = "/dev/bus/usb";
  };
  deviceRuleType = types.submodule {
    options = {
      subsystem = lib.mkOption {
        type = types.enum (builtins.attrNames devicePaths);
        description = "Forward gamepad input nodes, raw HID interfaces or whole USB devices.";
      };
      properties = lib.mkOption {
        type = types.attrsOf types.str;
        default = { };
        description = "Exact udev property matches, all required.";
      };
      vendor = lib.mkOption {
        type = types.nullOr (types.strMatching "[0-9a-fA-F]{4}");
        default = null;
        description = "USB vendor ID in hexadecimal.";
      };
      product = lib.mkOption {
        type = types.nullOr (types.strMatching "[0-9a-fA-F]{4}");
        default = null;
        description = "USB product ID in hexadecimal.";
      };
      interface = lib.mkOption {
        type = types.nullOr (types.strMatching "[0-9a-fA-F]{2}");
        default = null;
        description = "USB interface number in hexadecimal for an input or hidraw node.";
      };
      access = lib.mkOption {
        type = types.enum [
          "read"
          "read-write"
        ];
        default = "read";
        description = "Allow reads only or also writes, subject to the host owner's permissions.";
      };
    };
  };
  desktopEnvironmentVariables = [
    "XDG_CURRENT_DESKTOP"
    "XDG_SESSION_DESKTOP"
    "DESKTOP_SESSION"
    "XDG_MENU_PREFIX"
    "GDMSESSION"
    "GNOME_DESKTOP_SESSION_ID"
    "KDE_FULL_SESSION"
    "KDE_SESSION_VERSION"
  ];
  terminalEnvironmentVariables = [
    "TERM"
    "COLORTERM"
  ];
  runtimeEnvironmentVariables = [
    "HOME"
    "USER"
    "LOGNAME"
    "XDG_RUNTIME_DIR"
    "PATH"
    "SHELL"
    "WAYLAND_DISPLAY"
    "DISPLAY"
    "XAUTHORITY"
    "DBUS_SESSION_BUS_ADDRESS"
    "DBUS_SYSTEM_BUS_ADDRESS"
    "NOOK_FORWARDED_ENVIRONMENT"
    "NOOK_ENTRY_DIRECTORY"
    # The program resume token belongs to the host terminal: whoever holds it
    # can register commands that run as the owner on the host.
    "OSC7577_TOKEN"
  ];
  resourceLimitNames = [
    "CPU"
    "FSIZE"
    "DATA"
    "STACK"
    "CORE"
    "RSS"
    "NOFILE"
    "AS"
    "NPROC"
    "MEMLOCK"
    "LOCKS"
    "SIGPENDING"
    "MSGQUEUE"
    "NICE"
    "RTPRIO"
    "RTTIME"
  ];
  resourceLimitsType = types.submodule {
    options = lib.genAttrs resourceLimitNames (
      name:
      lib.mkOption {
        type = types.nullOr (types.either types.int types.str);
        default = null;
        description = "Value for systemd's Limit${name} and DefaultLimit${name} settings.";
      }
    );
  };
  mountType = types.submodule {
    options = {
      source = lib.mkOption {
        type = types.str;
        description = "Absolute host path; @host-runtime@/ expands to the owner's runtime directory at launch.";
      };
      target = lib.mkOption { type = types.str; };
      readOnly = lib.mkOption {
        type = types.bool;
        default = false;
      };
    };
  };
  managedMountSourceType = types.submodule {
    options = {
      scope = lib.mkOption {
        type = types.enum [
          "host"
          "hostHome"
          "profile"
          "instance"
        ];
        default = "instance";
        description = ''
          Namespace used to resolve the source at launch. Profile volumes are
          deliberately shared by every instance; instance volumes follow the
          selected instance's persistence lifetime.
        '';
      };
      path = lib.mkOption {
        type = types.nullOr types.str;
        default = null;
        description = ''
          Absolute path for host sources or a path relative to the host home
          for hostHome sources. Managed profile and instance volumes use the
          mount attribute name and do not accept a path.
        '';
      };
    };
  };
  managedMountTargetType = types.submodule {
    options = {
      scope = lib.mkOption {
        type = types.enum [ "sandboxHome" ];
        default = "sandboxHome";
      };
      path = lib.mkOption {
        type = types.str;
        description = "Path below the sandbox user's home.";
      };
    };
  };
  managedMountType = types.submodule {
    options = {
      source = lib.mkOption {
        type = managedMountSourceType;
        default = { };
      };
      target = lib.mkOption {
        type = types.oneOf [
          types.str
          managedMountTargetType
        ];
      };
      readOnly = lib.mkOption {
        type = types.bool;
        default = false;
      };
    };
  };
  profileType = types.submoduleWith {
    # `pkgs` is the owner's pkgs and stays a special argument, so a sandbox's
    # `imports` may depend on it. The sandbox's own `pkgs` option can't take
    # part in import resolution (it belongs to the configuration being
    # assembled); it reaches `shell` and `packages`, whose definitions may be
    # functions of it.
    specialArgs = { inherit pkgs; };
    # Apply shared modules within each profile's module evaluation, so defaults,
    # imports and overrides have the same semantics as other NixOS/HM options.
    modules = [
      outer.defaults
      profileModule
    ];
  };
  profileModule =
    {
      name,
      config,
      options,
      ...
    }:
    let
      cfg = config;
      # `shell` and `packages` take functions of the sandbox's package set,
      # which their `apply` calls once the configuration is complete: the
      # sandbox's `pkgs` is only known then, so it can't reach the module
      # arguments `imports` sees. Their values are the package and the list,
      # as always.
      shellPackage = cfg.shell;
      packages = cfg.packages;
      # Plain values are fully supported, but in a sandbox with a `pkgs` of
      # its own they keep the owner's packages: name each such definition.
      plainDefinitions =
        option: isEmpty:
        map (def: def.file) (
          builtins.filter (
            def: !(builtins.isFunction def.value) && !(isEmpty def.value)
          ) options.${option}.definitionsWithLocations
        );
      plainWarnings =
        option: example:
        map (
          file:
          "programs.nook.sandboxes.${name}.${option} is set to a plain value${
            lib.optionalString (file != "<unknown-file>") " in ${file}"
          }; write `${option} = ${example}` so it comes from the sandbox's `pkgs`."
        );
      home = homeConfig.home.homeDirectory;
      username = homeConfig.home.username;
      stateRoot =
        if lib.hasPrefix "/" cfg.stateDirectory then
          cfg.stateDirectory
        else
          "${home}/${cfg.stateDirectory}";
      resourceLimits = lib.filterAttrs (_: value: value != null) cfg.resourceLimits;
      validRelativePath =
        path:
        path != ""
        && !(lib.hasPrefix "/" path)
        && !(lib.hasInfix "\\" path)
        && !(lib.hasInfix ":" path)
        && lib.all (component: component != "" && component != "." && component != "..") (
          lib.splitString "/" path
        );
      typedMounts = lib.mapAttrsToList (
        volumeName: mount:
        let
          scope = mount.source.scope;
          suppliedPath = mount.source.path;
          source =
            if scope == "host" then
              if suppliedPath != null && lib.hasPrefix "/" suppliedPath then
                suppliedPath
              else
                throw "programs.nook.sandboxes.${name}.mounts.${volumeName}: host sources require an absolute path"
            else if scope == "hostHome" then
              if suppliedPath != null && validRelativePath suppliedPath then
                suppliedPath
              else
                throw "programs.nook.sandboxes.${name}.mounts.${volumeName}: hostHome sources require a safe relative path"
            else if suppliedPath != null then
              throw "programs.nook.sandboxes.${name}.mounts.${volumeName}: ${scope} volumes use their attribute name and do not accept source.path"
            else if builtins.match "[a-z0-9][a-z0-9-]{0,63}" volumeName == null then
              throw "programs.nook.sandboxes.${name}.mounts.${volumeName}: managed volume names must be at most 64 lowercase letters, digits, or hyphens"
            else
              "volumes/${volumeName}";
          target =
            if builtins.isString mount.target then
              mount.target
            else if validRelativePath mount.target.path then
              "${home}/${mount.target.path}"
            else
              throw "programs.nook.sandboxes.${name}.mounts.${volumeName}: sandboxHome targets require a safe relative path";
        in
        {
          inherit source target;
          sourceScope =
            {
              host = "host";
              hostHome = "host-home";
              profile = "profile";
              instance = "instance";
            }
            .${scope};
          inherit (mount) readOnly;
        }
      ) cfg.mounts;
      # A configured host UID can be folded into the guest closure. If NixOS
      # allocates the host UID at activation, the supervisor seeds that UID in
      # the fresh guest /etc/passwd before the guest's own activation runs.
      uid = outer.guest.uid;
      gid = outer.guest.gid;
      defaultNetworkArgs = [
        "--no-map-gw"
        "--dns-forward"
        "169.254.1.1"
        # Pasta defaults every forwarding direction to "auto". Always pass
        # these before the profile's arguments so specifying one mapping does
        # not accidentally enable automatic forwarding in the other three.
        "--tcp-ports"
        "none"
        "--udp-ports"
        "none"
        "--tcp-ns"
        "none"
        "--udp-ns"
        "none"
      ];
      homeManagerEnabled = cfg.homeManager;
      # The sandbox's package set, for the guest system (and its Home
      # Manager), `shell` and `packages`: the owner's pkgs unless the sandbox
      # sets its own. nook's own helpers keep using the owner's pkgs.
      sandboxPkgs = cfg.pkgs;
      # Whether `pkgs` is set (in the sandbox or in defaults), not left at the
      # owner's.
      ownPkgs = options.pkgs.highestPrio < (lib.mkOptionDefault null).priority;
      nixEnabled = cfg.nix || cfg.nixBuildLogs;

      guestUtils = import "${sandboxPkgs.path}/nixos/lib/utils.nix" {
        lib = sandboxPkgs.lib;
        pkgs = container.pkgs;
        config = container;
      };

      homeManagerServiceName =
        if homeManagerEnabled then "home-manager-${guestUtils.escapeSystemdPath username}.service" else "";

      # Home Manager is folded into the guest's own NixOS configuration: the
      # guest imports home-manager's NixOS module (guestHomeManagerModule), so
      # guest boots and compatible in-place guest switches apply the user
      # configuration through NixOS' own activation path, and NixOS builds
      # the per-user profile (/etc/profiles) from the merged package set. Nook
      # keeps no separate activation pipeline and no merged app package.
      guestHomeManagerModule =
        {
          config,
          lib,
          pkgs,
          ...
        }:
        let
          # OpenSSH refuses to include files it does not own, and the guest's
          # store mount is not ID-translated, so store symlinks must never
          # reach ~/.ssh/config. Materialize the managed file instead, but
          # replace an earlier materialization only when it still matches the
          # previous generation, so user edits stay protected.
          managesSshConfig = lib.any (file: file.enable && file.target == ".ssh/config") (
            builtins.attrValues guestHome.home.file
          );
          guestHome = config.home-manager.users.${username};
          # HM finds the previous generation through this link. With its GC
          # roots disabled, HM no longer writes it, which would silently stop
          # orphan-link cleanup and the systemd and dconf diffs between
          # generations. Record it after a successful activation, as HM does,
          # but as a plain link: the system closure already pins it.
          #
          # HM resolves XDG_STATE_HOME in a login shell, from the evaluated
          # session environment (including its own session variables), so a
          # custom state home must be resolved the same way. Source it in a
          # subshell: its PATH starts with user-writable profiles, which must
          # not choose the commands these scripts run.
          resolveCurrentGeneration = ''
            stateHome=$(. /etc/set-environment >/dev/null 2>&1; printf '%s' "''${XDG_STATE_HOME:-$HOME/.local/state}")
            currentGeneration="$stateHome/home-manager/gcroots/current-home"
          '';
        in
        {
          imports = [ home-manager.nixosModules.home-manager ];

          home-manager = {
            useGlobalPkgs = true;
            useUserPackages = true;
            # HM's NixOS module binds `name` to the users.<name> key, i.e. the
            # username, and reads it itself to resolve home.username. The
            # profile name therefore travels under its own argument.
            extraSpecialArgs.profileName = name;
            users.${username} = {
              imports = cfg.homeManagerModules;
              home.stateVersion = lib.mkDefault homeConfig.home.stateVersion;
              # The generation is pinned via the guest system closure (the
              # home-manager service ExecStart), which the host pins in turn
              # through the profile; HM's own GC roots would be redundant
              # store writes requiring daemon access in the guest. The unit
              # still records the generation link HM reads (currentGeneration).
              home.activationGenerateGcRoot = lib.mkDefault false;
              systemd.user.startServices = lib.mkDefault true;
            };
          };
          systemd.services."home-manager-${guestUtils.escapeSystemdPath username}" =
            let
              # Wait for the user manager to finish its own startup: user@
              # merely signals readiness while default.target units are still
              # queuing, and HM's reloadSystemd must act on a running manager
              # or user services never start.
              waitUserManager = pkgs.writeShellScript "nook-wait-user-manager-${name}" ''
                export XDG_RUNTIME_DIR=/run/user/$EUID
                for _ in $(seq 1 300); do
                  status=$(${pkgs.systemd}/bin/systemctl --user is-system-running 2>/dev/null || true)
                  case "$status" in
                    running | degraded) exit 0 ;;
                  esac
                  sleep 0.5
                done
                echo "Guest user manager did not become ready" >&2
                exit 1
              '';
            in
            {
              # The upstream ordering (before user sessions) races the user
              # manager this activation writes through. Run behind it instead;
              # sandbox-ready waits for this unit, so entry stays closed until
              # the activation settles.
              before = lib.mkForce [ ];
              requires = [
                (if uid == null then "sandbox-user-manager.service" else "user@${toString uid}.service")
              ];
              after = [
                (if uid == null then "sandbox-user-manager.service" else "user@${toString uid}.service")
              ];
              serviceConfig = {
                ExecStartPre = [
                  waitUserManager
                ]
                ++ lib.optional managesSshConfig (
                  pkgs.writeShellScript "nook-ssh-config-pre-${name}" ''
                    ${resolveCurrentGeneration}
                    previous="$currentGeneration/home-files/.ssh/config"
                    if [ -f "$HOME/.ssh/config" ] && [ ! -L "$HOME/.ssh/config" ] \
                      && [ -f "$previous" ] \
                      && ${pkgs.uutils-diffutils}/bin/cmp -s \
                        "$HOME/.ssh/config" "$previous"; then
                      rm "$HOME/.ssh/config"
                    fi
                  ''
                );
                ExecStartPost = [
                  (pkgs.writeShellScript "nook-hm-current-generation-${name}" ''
                    ${resolveCurrentGeneration}
                    mkdir -p "$(dirname "$currentGeneration")"
                    ln -sfnT ${guestHome.home.activationPackage} "$currentGeneration"
                  '')
                ]
                ++ lib.optional managesSshConfig (
                  pkgs.writeShellScript "nook-ssh-config-post-${name}" ''
                    if [ -L "$HOME/.ssh/config" ]; then
                      target=$(readlink -f "$HOME/.ssh/config")
                      temporary=$(mktemp "$HOME/.ssh/config.XXXXXX")
                      cp "$target" "$temporary"
                      chmod 600 "$temporary"
                      mv -T "$temporary" "$HOME/.ssh/config"
                    fi
                  ''
                );
              };
            };
        };

      # The bridge answers these requests itself, and only on the private bus.
      # A host session bus would take applications past it.
      guestPortals =
        cfg.portals.enable && (cfg.portals.fileChooser != "host" || cfg.portals.openUri != "host");
      linkOpener = import ./link-opener.nix {
        inherit
          pkgs
          name
          entry
          applicationScope
          ;
      };

      activation = pkgs.writeShellScript "sandbox-activate-${name}" ''
        set -eu
        export XDG_RUNTIME_DIR=/run/user/$EUID
        export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
        status=$(${pkgs.systemd}/bin/systemctl --user is-system-running --wait || true)
        case "$status" in
          running | degraded) ;;
          *) echo "User manager failed: $status" >&2; exit 1 ;;
        esac
        ${lib.optionalString cfg.portals.enable "${pkgs.systemd}/bin/systemctl --user start sandbox-portals.service"}
        ${lib.optionalString (
          cfg.inheritAppearance && !cfg.portals.enable
        ) "${pkgs.systemd}/bin/systemctl --user start sandbox-appearance.service"}
      '';

      # Home Manager activation no longer has a recovery command: the guest's
      # own home-manager service re-runs on the next switch, and colliding
      # files fail activation (fail closed) until resolved by hand.
      nixLog = pkgs.writeShellScriptBin "nix-log" ''
        exec ${pkgs.nix}/bin/nix \
          --extra-experimental-features 'nix-command read-only-local-store' \
          --offline \
          log --store 'local?read-only=true' "$@"
      '';
      entry = pkgs.writeShellScript "sandbox-command-${name}" ''
        set -eu

        # Preserve only values explicitly forwarded by the trusted entry
        # helper. Static guest values load next, forwarded caller values
        # override them, and Nook's runtime invariants win last.
        forwarded_names=()
        forwarded_values=()
        IFS=: read -r -a requested_names <<< "''${NOOK_FORWARDED_ENVIRONMENT:-}"
        for variable in "''${requested_names[@]}"; do
          case "$variable" in
            ""|*[!A-Za-z0-9_]*) continue ;;
          esac
          if [[ -v $variable ]]; then
            forwarded_names+=("$variable")
            forwarded_values+=("''${!variable}")
          fi
        done

        # Identity first: profile-relative exports in the evaluated guest
        # environment expand $HOME and $USER at source time.
        export HOME=${lib.escapeShellArg home}
        export USER=${lib.escapeShellArg username}
        export LOGNAME=${lib.escapeShellArg username}
        export XDG_RUNTIME_DIR=/run/user/$EUID

        # The helper names the instance's entry directory. Enter it before
        # the guest's own environment loads, which must not decide it, and
        # keep it in no shell variable a guest value could replace. The
        # helper starts every entry in the home, so a missing entry
        # directory falls back instead of failing.
        if [[ -n "''${NOOK_ENTRY_DIRECTORY:-}" ]]; then
          if ! cd -- "$NOOK_ENTRY_DIRECTORY" 2>/dev/null; then
            echo "nook: cannot enter $NOOK_ENTRY_DIRECTORY; starting in $HOME" >&2
          fi
        fi

        # Static guest session values: NixOS generates them (system and
        # folded Home Manager) in /etc/set-environment.
        . /etc/set-environment

        for ((index = 0; index < ''${#forwarded_names[@]}; index++)); do
          export "''${forwarded_names[index]}=''${forwarded_values[index]}"
        done
        unset NOOK_FORWARDED_ENVIRONMENT
        export XDG_RUNTIME_DIR=/run/user/$EUID

        # Nook's wired session tools stay ahead of the profile PATH; the
        # boundary never forwards a host display or system bus.
        export PATH=${sessionTools}/bin:/run/wrappers/bin:$PATH
        unset DBUS_SYSTEM_BUS_ADDRESS DISPLAY XAUTHORITY
        ${lib.optionalString cfg.startX "export DISPLAY=:0"}
        ${
          if guestPortals then
            ''export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"''
          else
            lib.optionalString cfg.hostSessionBus "export DBUS_SESSION_BUS_ADDRESS=unix:path=/run/host/session-bus"
        }
        ${lib.optionalString (
          cfg.systemBusPolicies != { }
        ) "export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/host/system-bus"}

        # Neither the helper's value nor one a guest module exports reaches
        # commands.
        unset NOOK_ENTRY_DIRECTORY
        exec "$@"
      '';

      # Entry commands run as the main process of a transient user unit, and
      # systemd stops everything left in that unit's cgroup once the main
      # process exits. Desktop launchers such as `gio launch` return as soon
      # as the application has started, so start applications in their own
      # scope under app.slice, as desktop shells do. systemd-run --scope moves
      # itself into the scope and then execs the command, keeping output and
      # exit status. It reaches the user manager through its private socket,
      # so the plain binary is used rather than the session tool wrapper,
      # which would replace the caller's (possibly host-proxied) session bus
      # in the application's environment. Arguments may carry host-supplied
      # URLs and file names and must not be expanded.
      applicationScope = pkgs.writeShellScript "nook-application-scope-${name}" ''
        exec ${pkgs.systemd}/bin/systemd-run --user --scope --quiet --collect \
          --slice=app.slice --expand-environment=no -- "$@"
      '';
      # The entry script already handled --prefer-cwd with its usual fallback.
      # Only a strict --cwd reaches this launcher as a nonempty directory.
      resumeLauncher = pkgs.writeShellScript "nook-resume-${name}" ''
        set -u
        directory=$1
        if [[ -n $directory ]] && ! cd -- "$directory" 2>/dev/null; then
          echo "nook: cannot resume in $directory: it does not exist or cannot be entered" >&2
          exit 1
        fi
        exec ${lib.getExe shellPackage}
      '';

      # Launch a desktop entry by its ID, resolved inside the guest like any
      # XDG launcher would: the user's data home first, then the data dirs,
      # which include the running generation's per-user profile. Only the ID
      # crosses the boundary; what the entry runs is the guest's business.
      #
      # D-Bus activatable entries are activated on the guest's own session
      # bus, where their services are installed, even when commands otherwise
      # use the host's proxied bus. The bus starts them in their own unit.
      # The launch runs inside its own scope either way, so whatever it
      # spawns outlives the entry command.
      desktopLauncher = pkgs.writeShellScript "nook-launch-desktop-${name}" ''
        set -eu
        id=''${1-}
        case "$id" in
          *.desktop) ;;
          *) echo "nook: not a desktop entry ID: $id" >&2; exit 2 ;;
        esac
        # A single visible file name, as nk validates it; spaces are fine.
        case "$id" in
          .* | */* | *[[:cntrl:]]*)
            echo "nook: invalid desktop entry ID: $id" >&2
            exit 2
            ;;
        esac
        shift
        entry=
        IFS=:
        for directory in "''${XDG_DATA_HOME:-$HOME/.local/share}" ''${XDG_DATA_DIRS:-/usr/local/share:/usr/share}; do
          # The XDG specification ignores relative directories.
          case "$directory" in
            /*) ;;
            *) continue ;;
          esac
          if [ -f "$directory/applications/$id" ]; then
            entry=$directory/applications/$id
            break
          fi
        done
        unset IFS
        if [ -z "$entry" ]; then
          echo "nook: no desktop entry $id" >&2
          exit 1
        fi
        exec ${applicationScope} ${desktopLaunch}/bin/nook-desktop-launch "$entry" "$@"
      '';
      # Launch a desktop entry file the way `gio launch` does, with three
      # differences. The entry is loaded once, and its own DBusActivatable
      # value (GLib's parse and boolean) selects the guest's bus before any
      # bus is used, so Nook and GLib cannot disagree about it. The session
      # bus is flushed before exiting: GLib queues D-Bus activation and its
      # flush asynchronously, and `gio launch` can exit before either is
      # sent. And arguments are only ever files or URIs, never options.
      desktopLaunch =
        pkgs.runCommandCC "nook-desktop-launch"
          {
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.glib ];
          }
          ''
            mkdir -p "$out/bin"
            $CC -O2 -Wall -Werror -x c - -o "$out/bin/nook-desktop-launch" \
              $(pkg-config --cflags --libs gio-unix-2.0) <<'EOF'
            #include <gio/gdesktopappinfo.h>
            #include <gio/gio.h>

            int main(int argc, char **argv) {
              if (argc < 2) {
                g_printerr("usage: nook-desktop-launch DESKTOP-FILE [FILE-OR-URI...]\n");
                return 2;
              }
              GDesktopAppInfo *info = g_desktop_app_info_new_from_filename(argv[1]);
              if (info == NULL) {
                g_printerr("nook: cannot load desktop entry %s\n", argv[1]);
                return 1;
              }
              if (g_desktop_app_info_get_boolean(info, G_KEY_FILE_DESKTOP_KEY_DBUS_ACTIVATABLE)) {
                const char *runtime = g_getenv("XDG_RUNTIME_DIR");
                if (runtime == NULL) {
                  g_printerr("nook: XDG_RUNTIME_DIR is not set\n");
                  return 1;
                }
                char *address = g_strdup_printf("unix:path=%s/bus", runtime);
                g_setenv("DBUS_SESSION_BUS_ADDRESS", address, TRUE);
                g_free(address);
              }
              GList *files = NULL;
              for (int index = argc - 1; index >= 2; index--)
                files = g_list_prepend(files, g_file_new_for_commandline_arg(argv[index]));
              GAppLaunchContext *context = g_app_launch_context_new();
              GError *error = NULL;
              gboolean launched = g_app_info_launch(G_APP_INFO(info), files, context, &error);
              if (!launched) {
                g_printerr("nook: cannot launch %s: %s\n", argv[1], error->message);
                g_error_free(error);
              }
              GDBusConnection *bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, NULL);
              if (bus != NULL) {
                g_dbus_connection_flush_sync(bus, NULL, NULL);
                g_object_unref(bus);
              }
              g_list_free_full(files, g_object_unref);
              g_object_unref(context);
              g_object_unref(info);
              return launched ? 0 : 1;
            }
            EOF
          '';
      sessionTools =
        pkgs.runCommand "sandbox-session-tools" { nativeBuildInputs = [ pkgs.makeWrapper ]; }
          ''
            mkdir -p "$out/bin"
            for tool in systemctl systemd-run busctl systemd-analyze; do
              makeWrapper "${pkgs.systemd}/bin/$tool" "$out/bin/$tool" \
                --run 'export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"; unset DBUS_SYSTEM_BUS_ADDRESS'
            done
            ${lib.optionalString cfg.podman ''
              makeWrapper "${pkgs.podman}/bin/podman" "$out/bin/podman" \
                --run 'export DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"; unset DBUS_SYSTEM_BUS_ADDRESS' \
                --run 'if [ -z "''${TMPDIR:-}" ]; then export TMPDIR="$HOME/.local/share/containers/tmp"; install -d -m 0700 -- "$TMPDIR"; fi'
            ''}
            ${lib.optionalString cfg.nixBuildLogs ''
              ln -s ${nixLog}/bin/nix-log "$out/bin/nix-log"
            ''}
          '';
      # The guest is evaluated with the NixOS modules and platform of its
      # package set, which may come from another nixpkgs than the owner's.
      container =
        (import "${sandboxPkgs.path}/nixos/lib/eval-config.nix" {
          pkgs = sandboxPkgs;
          system = sandboxPkgs.stdenv.hostPlatform.system;
          specialArgs = {
            inherit
              username
              uid
              gid
              home
              packages
              sessionTools
              homeManagerServiceName
              nixEnabled
              activation
              ;
            inherit shellPackage;
            inherit (cfg)
              environment
              startX
              podman
              inheritAppearance
              remountProcfs
              nixBuildLogs
              dnsSearch
              ;
            portals = cfg.portals.enable;
            inherit (cfg.portals) fileChooser openUri;
            inherit linkOpener;
            sandboxName = name;
            devicePatterns =
              cfg.devicePatterns ++ lib.optional (lib.elem "hidraw" ruleSubsystems) devicePaths.hidraw;
            inherit resourceLimits;
            inherit hostTimeZone;
            inherit launcher;
          };
          modules = [
            ./container.nix
          ]
          ++ lib.optionals homeManagerEnabled [ guestHomeManagerModule ]
          ++ lib.optional cfg.directoryCompletion ./directory-completion.nix
          ++ cfg.nixosModules;
        }).config;
      # Everything the guest's per-user profile exposes from share/ mirrors
      # this package; the host only needs application metadata (icons,
      # desktop entries) from it.
      appData = pkgs.buildEnv {
        name = "sandbox-app-data-${name}";
        paths = container.users.users.${username}.packages;
        pathsToLink = [ "/share" ];
        ignoreCollisions = true;
      };

      rules = policies: lib.mapAttrsToList (n: action: "--${action}=${n}") policies;
      # An application's extra policy (for example Signal's secrets access)
      # replaces an option default. Required portal rules must be added here,
      # otherwise that extra policy silently disables the selected portals.
      sessionRules =
        rules cfg.sessionBusPolicies
        ++ lib.optional cfg.portals.enable "--talk=org.freedesktop.portal.*"
        ++ lib.optionals (cfg.inheritAppearance && !cfg.portals.enable) [
          "--call=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.*"
          "--broadcast=org.freedesktop.portal.Desktop=org.freedesktop.portal.Settings.SettingChanged"
        ];
      # Byte lengths delimit values, including embedded newlines and tabs.
      # A version header distinguishes this format from legacy line records.
      textPairs =
        attrs:
        "nook-pairs-v1\n"
        + lib.concatStrings (
          lib.mapAttrsToList (
            k: v: "${k}\t${toString (builtins.stringLength (toString v))}\t${toString v}\n"
          ) attrs
        );
      mounts = [
        {
          source = "home";
          sourceScope = "instance";
          target = home;
          readOnly = false;
        }
      ]
      ++ (map (mount: mount // { sourceScope = "host"; }) cfg.bindMounts)
      ++ typedMounts
      ++ lib.optionals cfg.nixBuildLogs [
        {
          source = "/nix/var/log/nix";
          sourceScope = "host";
          target = "/nix/var/log/nix";
          readOnly = true;
        }
        {
          source = "/nix/var/nix/db";
          sourceScope = "host";
          target = "/nix/var/nix/db";
          readOnly = true;
        }
      ]
      ++ lib.optionals cfg.gpu [
        {
          source = "${pkgs.mesa}";
          sourceScope = "host";
          target = "/run/opengl-driver";
          readOnly = true;
        }
      ]
      ++ lib.optionals (cfg.gpu && pkgs.stdenv.hostPlatform.system == "x86_64-linux") [
        {
          source = "${pkgs.pkgsi686Linux.mesa}";
          sourceScope = "host";
          target = "/run/opengl-driver-32";
          readOnly = true;
        }
      ];
      manifest = pkgs.writeText "sandbox-profile-${name}" (
        textPairs (
          {
            inherit
              name
              username
              home
              gid
              ;
            uid = if uid == null then "host" else uid;
            identityVersion = 2;
            supervisorContract = 2;
            supervisorExecutable = "${launcher}/bin/.nook-root-wrapped";
            shell = "${lib.getExe shellPackage}";
            entry = entry;
            # The entry script changes to NOOK_ENTRY_DIRECTORY itself and falls
            # back to the home, so the helper may pass any guest directory.
            entryDirectoryFallback = 1;
            homeManagerService = homeManagerServiceName;
            desktopLauncher = desktopLauncher;
            exportDesktopEntries = if cfg.exportDesktopEntries then 1 else 0;
            # Exported launchers outlive this generation: name the launcher by
            # its stable profile path rather than a store path.
            desktopExec = "${homeConfig.home.profileDirectory}/bin/nk";
            init = "${container.system.build.toplevel}/init";
            activation = activation;
            system = "${container.system.build.toplevel}";
            hostname = container.networking.hostName;
            state = stateRoot;
            persistent = if cfg.persistent then 1 else 0;
            network = if cfg.network then 1 else 0;
            podman = if cfg.podman then 1 else 0;
            audio = if cfg.audio then 1 else 0;
            nix = if nixEnabled then 1 else 0;
            nixBuildLogs = if cfg.nixBuildLogs then 1 else 0;
            hostSessionBus = if cfg.hostSessionBus then 1 else 0;
            portals = if cfg.portals.enable then 1 else 0;
            inheritAppearance = if cfg.inheritAppearance then 1 else 0;
            extraSystemCalls = lib.concatStringsSep " " cfg.extraSystemCalls;
            resourceLimits = lib.concatStringsSep "\n" (
              lib.mapAttrsToList (limit: value: "${limit}=${toString value}") resourceLimits
            );
            portalAppId = "eu.ambiso.sandbox.profile_${lib.replaceStrings [ "-" ] [ "_" ] name}";
          }
          // lib.optionalAttrs (cfg.deviceRules != [ ]) {
            deviceRules = builtins.toJSON cfg.deviceRules;
          }
          // lib.optionalAttrs cfg.resume {
            # Only then: a sandbox without it keeps its manifest unchanged.
            resume = 1;
            resumeLauncher = resumeLauncher;
          }
          // lib.optionalAttrs cfg.directoryCompletion {
            # Only then: a sandbox without it keeps its manifest unchanged.
            directoryCompletion = 1;
          }
          // lib.optionalAttrs (outer.landlock == "required") {
            # Only then: the default keeps every manifest unchanged.
            landlock = "required";
          }
          // lib.optionalAttrs outer.hostIntegration.enable {
            # These values are only used by the standalone host install preview.
            # Keep NixOS's established guest manifest unchanged.
            gpu = if cfg.gpu then 1 else 0;
            startX = if cfg.startX then 1 else 0;
          }
        )
      );
      ruleSubsystems = lib.unique (
        map (
          rule:
          if rule.subsystem == "usb" && rule.interface != null then
            throw "nook: ${name}: a USB device node grants all interfaces, use hidraw for an interface"
          else if
            rule.subsystem != "input" && rule.properties == { } && (rule.vendor == null || rule.product == null)
          then
            throw "nook: ${name}: deviceRules require USB vendor and product or udev properties"
          else if lib.elem devicePaths.${rule.subsystem} (cfg.devices ++ cfg.devicePatterns) then
            throw "nook: ${name}: remove the broad ${devicePaths.${rule.subsystem}} grant before using deviceRules"
          else
            rule.subsystem
        ) cfg.deviceRules
      );
      mountFile = pkgs.writeText "sandbox-mounts-${name}" (
        "nook-mounts-v2\n"
        + lib.concatMapStrings (
          m: "${if m.readOnly then "ro" else "rw"}\t${m.sourceScope}\t${m.source}\t${m.target}\n"
        ) mounts
        + lib.concatMapStrings (path: "device\t${path}\t${path}\n") (
          lib.unique (lib.optionals cfg.gpu [ "/dev/dri" ] ++ cfg.devices)
        )
        + lib.concatMapStrings (
          subsystem:
          let
            path = devicePaths.${subsystem};
          in
          "device-rule\t${path}\t${path}\n"
        ) ruleSubsystems
        + lib.concatMapStrings (pattern: "device-pattern\t${pattern}\t${pattern}\n") cfg.devicePatterns
      );
      profile = pkgs.runCommand "sandbox-profile-${name}" { } ''
        mkdir -p "$out/root/etc" "$out/root/usr" "$out/root/tmp" "$out/root/var"
        # nspawn refuses to boot a tree without /usr. Keep it empty: before boot,
        # nspawn links /lib, /bin, /sbin and /lib64 to each usr/ subdirectory it
        # finds, and a NixOS guest wants none of them (activation creates its own
        # /bin/sh and /usr/bin/env).
        echo 'ID=nixos' > "$out/root/etc/os-release"
        # An initialized image with an empty ID gets an instance-specific ID
        # without rerunning first-boot presets. NixOS supplies the unit links.
        touch "$out/root/etc/machine-id"
        ln -s ${manifest} "$out/profile"
        ln -s ${mountFile} "$out/mounts"
        # Older launchers read this file. Current commands get the same values
        # through NixOS's evaluated /etc/set-environment instead.
        ln -s ${pkgs.writeText "sandbox-environment" (textPairs cfg.environment)} "$out/environment"
        ln -s ${pkgs.writeText "sandbox-host-environment" (lib.concatStringsSep "\n" (lib.unique cfg.hostEnvironment))} "$out/host-environment"
        ln -s ${pkgs.writeText "session-bus-rules" (lib.concatStringsSep "\n" (lib.unique sessionRules))} "$out/session-rules"
        ln -s ${pkgs.writeText "system-bus-rules" (lib.concatStringsSep "\n" (rules cfg.systemBusPolicies))} "$out/system-rules"
        ln -s ${
          pkgs.writeText "pasta-options" (lib.concatStringsSep "\n" (defaultNetworkArgs ++ cfg.networkArgs))
        } "$out/pasta"
      '';
    in
    {
      imports = [ (lib.mkRenamedOptionModule [ "desktopFileSuffix" ] [ "desktopNameSuffix" ]) ];
      options = {
        shell = lib.mkOption {
          # Definitions are functions of the sandbox's package set; a plain
          # package becomes one, which keeps the owner's packages (and warns
          # when the sandbox sets `pkgs`). The value is the package.
          type = types.coercedTo types.package (package: _: package) (types.functionTo types.package);
          apply = select: select sandboxPkgs;
          default = pkgs: pkgs.fish;
          defaultText = lib.literalMD "`fish` from the sandbox's package set";
          example = lib.literalExpression "pkgs: pkgs.bashInteractive";
          description = ''
            Shell package for this sandbox; its main executable is used for
            interactive entry. Define it as a function of the sandbox's
            package set (its `pkgs`), or as a package; its value is the
            package.
          '';
        };
        packages = lib.mkOption {
          # Definitions are functions of the sandbox's package set; a plain list
          # becomes one, which keeps the owner's packages (and warns when the
          # sandbox sets `pkgs`). They merge into one list, which is the value.
          type = types.coercedTo (types.listOf types.package) (packages: _: packages) (
            types.functionTo (types.listOf types.package)
          );
          apply = select: select sandboxPkgs;
          default = _: [ ];
          defaultText = lib.literalExpression "[ ]";
          example = lib.literalExpression "pkgs: [ pkgs.git pkgs.ripgrep ]";
          description = ''
            Packages for the sandbox user. Define them as a function of the
            sandbox's package set (its `pkgs`), or as a list; definitions
            merge, and the value is the list of packages.
          '';
        };
        pkgs = lib.mkOption {
          type = types.pkgs;
          default = pkgs;
          defaultText = lib.literalMD "the owner's `pkgs`";
          example = lib.literalExpression ''
            import inputs.nixpkgs {
              system = "x86_64-linux";
              config.allowUnfree = true;
              overlays = [ (final: prev: { my-tool = prev.callPackage ./my-tool.nix { }; }) ];
            }
          '';
          description = ''
            The sandbox's package set: the guest system (and its Home
            Manager) is built from it, and `shell` and `packages` definitions
            written as functions get it (`packages = pkgs: [ pkgs.my-tool ]`).
            nook uses it as given; its platform, config and overlays are
            yours to choose, and the guest system is evaluated with the NixOS
            modules of its nixpkgs (`pkgs.path`) for its platform. Set it in
            `programs.nook.defaults` with `lib.mkDefault` for a sandbox's own
            value to replace it as a whole. The
            `pkgs` argument of this sandbox's modules stays the owner's, so
            `imports` may depend on it.
          '';
        };
        nixosModules = lib.mkOption {
          type = types.listOf types.deferredModule;
          default = [ ];
          description = "Additional NixOS modules for the sandbox's native system manager.";
        };
        homeManagerModules = lib.mkOption {
          type = types.listOf types.deferredModule;
          default = [ ];
          description = ''
            Home Manager configuration activated once per successful generation
            in each instance home. Use systemd user services for work needed on
            every boot.
          '';
        };
        homeManager = lib.mkOption {
          type = types.bool;
          default = config.homeManagerModules != [ ];
          defaultText = lib.literalExpression "config.homeManagerModules != [ ]";
          description = ''
            Fold Home Manager into the guest system and run its activation
            behind the guest user manager. On by default when
            homeManagerModules is set. Integrations that configure
            `home-manager.users.<user>` through nixosModules (such as the den
            module) turn it on themselves.
          '';
        };
        persistent = lib.mkOption {
          type = types.bool;
          default = true;
          description = "Persist the main instance's home. Explicitly named instances always persist; ephemeral instances never do.";
        };
        stateDirectory = lib.mkOption {
          type = types.str;
          default = "${homeConfig.xdg.stateHome}/nook/${name}";
          defaultText = lib.literalExpression ''config.xdg.stateHome + "/nook/${name}"'';
          description = ''
            Absolute host directory for this profile's persistent state. The
            default follows Home Manager's configured xdg.stateHome. Relative
            values remain supported and are resolved under the home directory.
          '';
        };
        guiEntryPoint = lib.mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "Default GUI executable in the sandbox; also exports a host application launcher.";
        };
        guiName = lib.mkOption {
          type = types.nullOr types.str;
          default = null;
        };
        desktopFile = lib.mkOption {
          type = types.nullOr types.str;
          default = null;
          description = "Upstream desktop filename to preserve for window matching; a basic entry is generated if unavailable.";
        };
        desktopNameSuffix = lib.mkOption {
          type = types.str;
          default = "";
          description = "Append to the displayed application name while preserving its desktop ID.";
        };
        resume = lib.mkOption {
          type = types.bool;
          default = false;
          description = ''
            Let terminals that implement the program resume protocol
            (OSC 7577) restore interactive shells after a restart. Both the
            current and running profiles must enable resume for `nk` to
            register a shell. `nk resume` accepts no commands. When disabled,
            this sandbox refuses restore requests and sends no new reports.
          '';
        };
        exportDesktopEntries = lib.mkOption {
          type = types.bool;
          default = false;
          description = ''
            Export application entries that programs inside the main instance
            create in their ~/.local/share/applications (for example games a
            launcher installs) as host launchers, kept in sync while it runs.
            The guest is untrusted: host launchers are generated from scratch
            and only ask Nook to launch the entry's ID inside the sandbox. Only
            sanitized names, registered categories, the window class and PNG
            icons are taken from the guest. Requires a persistent main home.
          '';
        };
        startX = lib.mkOption {
          type = types.bool;
          default = false;
          description = "Run sandbox-local Xwayland over the forwarded Wayland connection.";
        };
        remountProcfs = lib.mkOption {
          type = types.bool;
          default = true;
          description = ''
            Mount a fresh procfs over nspawn's masked /proc so nested Podman
            and bubblewrap workloads can mount procfs. This exposes procfs
            entries that nspawn masks by default. Disable it for profiles
            that do not need nested container or FHS runtimes.
          '';
        };
        gpu = lib.mkOption {
          type = types.bool;
          default = true;
        };
        audio = lib.mkOption {
          type = types.bool;
          default = true;
        };
        network = lib.mkOption {
          type = types.bool;
          default = true;
        };
        networkArgs = lib.mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [
            "--udp-ports"
            "192.0.2.10%eth0/8080"
          ];
          description = ''
            Additional arguments for pasta, applied after Nook disables
            automatic forwarding in both directions. Later pasta port options
            replace the corresponding `none` default, so a profile can publish
            an explicit mapping without enabling unrelated forwarding.
          '';
        };
        extraSystemCalls = lib.mkOption {
          type = types.listOf (types.strMatching "[@A-Za-z0-9_-]+");
          default = [ ];
          example = [ "perf_event_open" ];
          description = "System calls or systemd syscall groups to add to systemd-nspawn's default allowlist.";
        };
        resourceLimits = lib.mkOption {
          type = resourceLimitsType;
          default = { };
          example = {
            MEMLOCK = "1G";
            NOFILE = 1048576;
          };
          description = ''
            POSIX resource limits inherited by sandbox commands and services.
            Each non-null value configures both the host supervisor's Limit*
            setting and the corresponding guest systemd DefaultLimit* setting.
            Values use systemd syntax, including "infinity" and soft:hard pairs.
          '';
        };
        dnsSearch = lib.mkOption {
          type = types.listOf types.str;
          default = [ ];
          description = "DNS search domains inside the sandbox.";
        };
        portals = lib.mkOption {
          type = types.coercedTo types.bool (enable: { inherit enable; }) (
            types.submodule {
              options.fileChooser = lib.mkOption {
                type = types.enum [
                  "host"
                  "guest"
                  "ask"
                ];
                default = "host";
                description = ''
                  With portals enabled, use the host picker or try the guest's
                  configured FileChooser backends first. In ask mode a dialog
                  offers Guest, Host and Cancel. It remembers the last explicit
                  choice for this instance's session. Guest and ask modes use the
                  guest session bus even with hostSessionBus enabled. Failures
                  are logged inside the guest at $XDG_STATE_HOME/nook/portals.log
                  (normally ~/.local/state/nook/portals.log) before host fallback.
                  Cancelling a dialog ends the request.
                '';
              };
              options.openUri = lib.mkOption {
                type = types.enum [
                  "host"
                  "guest"
                  "ask"
                ];
                default = "host";
                description = ''
                  With portals enabled, open links in the host's applications
                  or in the guest's default application for their scheme. In
                  ask mode a dialog shows each link and offers Guest, Host and
                  Cancel. It remembers the last explicit choice for each guest
                  application for this instance's session. Guest and ask modes
                  use the guest session bus even with hostSessionBus enabled.
                  If the guest has no application for a link or it can't be
                  started, the link opens on the host and the reason is logged
                  like fileChooser's. Local files and directories opened
                  through the portal always go to the host.
                '';
              };
              options.enable = lib.mkOption {
                type = types.bool;
                default = false;
                description = "Allow desktop portals, including user-approved access to host files and screen capture.";
              };
            }
          );
          default = { };
          description = "Desktop portal settings.";
        };
        inheritAppearance = lib.mkOption {
          type = types.bool;
          default = true;
          description = "Read host appearance settings and follow changes through the Settings portal. This does not enable file selection, screen capture, or other desktop portals.";
        };
        directoryCompletion = lib.mkOption {
          type = types.bool;
          default = false;
          description = ''
            Let Tab in the selector's entry-directory prompt complete directory
            names inside the running instance. The guest gets a socket unit at
            `/run/host/directory-completion`, a directory the host shares with
            it; nothing runs until the selector connects, and each connection
            starts `nk` as the guest user to list one directory at a time.
            Ephemeral instances never get it, by design: they have no saved
            entry directory, so the host shares nothing with them for it.

            Risks: the selector, running as you on the host, connects to a
            socket the guest controls and reads its answers, so a compromised
            guest can send it anything. The selector accepts only the expected
            record shape, bounds every name and record, shows nothing that
            could disguise text (control characters, bidi overrides,
            zero-width and other invisible characters), cuts a long error with
            "… (trimmed)", and opens the socket without following links the
            guest may put in that directory. The guest can write to that
            directory, in your runtime directory, as it can to its home; nothing
            it leaves there stops the instance from starting. A compromised
            guest can still word an error to mislead
            you; no key does more than the prompt's own key line says, and that
            line always keeps its place. The guest also learns when you press Tab
            and which directories you ask about. Turning it on changes the guest
            system, so running instances need a restart; turning it off stops
            the selector asking them at once.
          '';
        };
        nix = lib.mkOption {
          type = types.bool;
          default = false;
          description = "Broker untrusted-client access to the host Nix daemon.";
        };
        nixBuildLogs = lib.mkOption {
          type = types.bool;
          default = cfg.nix;
          defaultText = lib.literalExpression "config.nix";
          description = ''
            Expose the host's retained Nix build logs and store database
            read-only, and install nix-log for querying them. This defaults to
            the value of nix, can be disabled independently, and implies Nix
            daemon access when enabled explicitly. It reveals logs from builds
            requested by other host users and sandboxes.
          '';
        };
        podman = lib.mkOption {
          type = types.bool;
          default = false;
        };
        devices = lib.mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [ "/dev/kvm" ];
          description = "Host character devices or device directories to forward when accessible to the owner. Add /dev/kvm to allow hardware-accelerated virtual machines.";
        };
        deviceRules = lib.mkOption {
          type = types.listOf deviceRuleType;
          default = [ ];
          description = ''
            Select hotplug devices by udev properties or USB identity. Input rules
            require ID_INPUT_JOYSTICK=1 and exclude keyboards and pointers.
            Rules are additive. Remove broader grants from devices and devicePatterns.
          '';
        };
        devicePatterns = lib.mkOption {
          type = types.listOf types.str;
          default = [ ];
          example = [ "/dev/hidraw*" ];
          description = "Patterns for top-level host character devices; only devices accessible to the owner are forwarded, including after hotplug.";
        };
        bindMounts = lib.mkOption {
          type = types.listOf mountType;
          default = [ ];
          description = "Low-level absolute host bind mounts. Prefer mounts for managed and home-relative storage.";
        };
        mounts = lib.mkOption {
          type = types.attrsOf managedMountType;
          default = { };
          example = lib.literalExpression ''
            {
              projects = {
                source = { scope = "hostHome"; path = "Projects"; };
                target = { scope = "sandboxHome"; path = "Projects"; };
              };
              build-store = {
                source.scope = "instance";
                target = "/build-store";
              };
            }
          '';
          description = ''
            Typed host and managed-volume mounts. Instance volumes are private
            to the selected main, named, or ephemeral instance. Profile
            volumes are explicitly shared by every instance of this sandbox.
          '';
        };
        environment = lib.mkOption {
          type = types.attrsOf types.str;
          default = { };
          description = "Environment variables embedded in the world-readable Nix store profile. Do not put secrets here.";
        };
        hostEnvironment = lib.mkOption {
          type = types.listOf (types.strMatching "[A-Za-z_][A-Za-z0-9_]*");
          default = [ ];
          example = [ "MY_EDITOR_INTEGRATION" ];
          description = "Host environment variable names whose current values may be forwarded when entering this sandbox. Values are not stored in the Nix store.";
        };
        hostSessionBus = lib.mkOption {
          type = types.bool;
          default = true;
        };
        sessionBusPolicies = lib.mkOption {
          type = types.attrsOf (
            types.enum [
              "see"
              "talk"
              "own"
            ]
          );
          default = {
            "org.freedesktop.DBus" = "talk";
            "eu.ambiso.sandbox.${name}" = "own";
            "eu.ambiso.sandbox.${name}.*" = "own";
          };
        };
        systemBusPolicies = lib.mkOption {
          type = types.attrsOf (
            types.enum [
              "see"
              "talk"
              "own"
            ]
          );
          default = { };
        };
        _warnings = lib.mkOption {
          type = types.listOf types.str;
          readOnly = true;
          internal = true;
        };
        _booleanPortals = lib.mkOption {
          type = types.listOf types.raw;
          readOnly = true;
          internal = true;
        };
        _profile = lib.mkOption {
          type = types.package;
          readOnly = true;
          internal = true;
        };
        _container = lib.mkOption {
          type = types.unspecified;
          readOnly = true;
          internal = true;
        };
        _appData = lib.mkOption {
          type = types.package;
          readOnly = true;
          internal = true;
        };
        _applicationScope = lib.mkOption {
          type = types.package;
          readOnly = true;
          internal = true;
        };
        _entry = lib.mkOption {
          type = types.package;
          readOnly = true;
          internal = true;
        };
        _desktopLauncher = lib.mkOption {
          type = types.package;
          readOnly = true;
          internal = true;
        };
        _guestApplications = lib.mkOption {
          type = types.str;
          readOnly = true;
          internal = true;
        };
      };
      config = {
        hostEnvironment = lib.mkBefore (
          desktopEnvironmentVariables
          ++ terminalEnvironmentVariables
          # Preserve the caller's flake- or channel-provided search path when
          # the guest can use Nix. Store paths remain usable through the
          # guest's read-only host store mount.
          ++ lib.optional nixEnabled "NIX_PATH"
        );
        _warnings = lib.optionals ownPkgs (
          plainWarnings "shell" "pkgs: pkgs.<shell>" (plainDefinitions "shell" (_: false))
          ++ plainWarnings "packages" "pkgs: [ ... ]" (plainDefinitions "packages" (value: value == [ ]))
        );
        # Every sandbox sees the definitions it inherits from `defaults`, so
        # the owner's configuration turns these into warnings, not the sandbox.
        _booleanPortals = map (def: {
          inherit name;
          inherit (def) file;
          value = lib.boolToString def.value;
        }) (builtins.filter (def: builtins.isBool def.value) options.portals.definitionsWithLocations);
        _profile = profile;
        _container = container;
        _appData = appData;
        _applicationScope = applicationScope;
        _entry = entry;
        _desktopLauncher = desktopLauncher;
        _guestApplications = "${stateRoot}/instances/main/home/.local/share/applications";
      };
    };
  cfg = outer.sandboxes;
  # One warning for each file and value, however many sandboxes it reaches.
  booleanPortalWarnings =
    lib.mapAttrsToList
      (
        _: definitions:
        let
          inherit (lib.head definitions) file value;
          names = lib.unique (map (def: def.name) definitions);
        in
        "programs.nook: `portals = ${value};`${
          lib.optionalString (file != "<unknown-file>") " in ${file}"
        } is deprecated; write `portals.enable = ${value};` instead. Affected sandboxes: ${lib.concatStringsSep ", " names}."
      )
      (
        # A module imported from a store path has a file with string context, which
        # attribute names can't have.
        lib.groupBy (def: builtins.unsafeDiscardStringContext "${def.file} ${def.value}") (
          lib.concatMap (sandbox: sandbox._booleanPortals) (lib.attrValues cfg)
        )
      );
  guiNameFor =
    name: c:
    if c.guiName != null then
      c.guiName
    else
      builtins.baseNameOf (if c.guiEntryPoint == null then name else c.guiEntryPoint);
  desktopFileFor =
    name: c: if c.desktopFile != null then c.desktopFile else "${guiNameFor name c}.desktop";
  catalog = pkgs.linkFarm "sandbox-profiles" (
    lib.mapAttrsToList (name: c: {
      inherit name;
      path = c._profile;
    }) cfg
  );
  # Disabling Nook with host integration still publishes an empty catalog so
  # activation removes the owner's previously installed host profiles.
  hostCatalog = if outer.enable then catalog else pkgs.linkFarm "sandbox-profiles-empty" [ ];
  # The launcher is installed on the host, while application packages live in
  # the guest. Export their icon data explicitly so GNOME can resolve Icon=.
  icons = pkgs.buildEnv {
    name = "sandbox-icons";
    paths = lib.mapAttrsToList (_: profile: profile._appData) cfg;
    pathsToLink = [
      "/share/icons"
      "/share/pixmaps"
    ];
    ignoreCollisions = true;
  };
  wrapper =
    pkgs.runCommand "nook-launchers"
      {
        nativeBuildInputs = [
          pkgs.makeWrapper
          pkgs.desktop-file-utils
          pkgs.gawk
        ];
      }
      ''
        mkdir -p "$out/bin" "$out/share/applications"
        for directory in icons pixmaps; do
          if [ -d "${icons}/share/$directory" ]; then
            ln -s "${icons}/share/$directory" "$out/share/$directory"
          fi
        done
        makeWrapper ${launcher}/bin/nk "$out/bin/nk" --set NOOK_PROFILES ${catalog}${lib.optionalString outer.stay " --set-default NOOK_STAY 1"}
        ln -s nk "$out/bin/sandbox"
        for completion in bash-completion zsh fish; do
          if [ -d "${launcher}/share/$completion" ]; then
            ln -s "${launcher}/share/$completion" "$out/share/$completion"
          fi
        done
        ${lib.concatStringsSep "\n" (
          lib.mapAttrsToList (
            name: c:
            let
              guiName = guiNameFor name c;
              desktop = desktopFileFor name c;
              fallbackDesktop = pkgs.makeDesktopItem {
                name = lib.removeSuffix ".desktop" desktop;
                desktopName = guiName;
                exec = "${guiName} %U";
                icon = "application-x-executable";
                categories = [ "Utility" ];
                terminal = false;
              };
            in
            ''
              makeWrapper ${launcher}/bin/nk "$out/bin/nk-${name}" --set NOOK_PROFILES ${catalog} --add-flags "shell ${name} --"
              ln -s nk-${name} "$out/bin/sandbox-${name}"
              ${lib.optionalString (c.guiEntryPoint != null) ''
                # The application executes inside the guest, against the running
                # generation's per-user profile: upstream desktop entries launch
                # by ID through the guest's desktop launcher (resolved by the
                # guest's XDG data dirs; arguments substitute per the
                # desktop-entry spec), profiles without desktop data run the
                # resolved per-user binary directly. Either way the application
                # outlives the entry command that started it. The host copy keeps
                # the upstream desktop ID for window matching; its Exec becomes
                # the single sandbox launch command, and upstream desktop actions
                # are dropped (their nested Exec lines would bypass the
                # sandbox).
                destination="$out/share/applications/${desktop}"
                if [ -f "${c._appData}/share/applications/${desktop}" ]; then
                  guestCommand="${c._desktopLauncher} ${desktop}"
                  cp "${c._appData}/share/applications/${desktop}" "$destination"
                else
                  guestCommand="${c._applicationScope} /etc/profiles/per-user/${homeConfig.home.username}/bin/${baseNameOf c.guiEntryPoint}"
                  cp "${fallbackDesktop}/share/applications/${desktop}" "$destination"
                fi
                chmod u+w "$destination"
                awk -v exec="Exec=$out/bin/${guiName} %U" '
                  /^[ \t]*\[/ { skip = ($0 ~ /^\[Desktop Action/); if (!skip) print; next }
                  skip { next }
                  /^(Actions|X-Flatpak)[ \t]*=/ { next }
                  /^Exec[ \t]*=/ { print exec; next }
                  { print }
                ' "$destination" > "$destination.tmp"
                mv -T "$destination.tmp" "$destination"
                # Selecting a GUI entrypoint opts into application search.
                # Upstream visibility flags must not hide this launcher from
                # GNOME.
                desktop-file-edit --set-key=TryExec --set-value="$out/bin/${guiName}" \
                  --set-key=DBusActivatable --set-value=false \
                  --remove-key=Hidden --remove-key=NoDisplay \
                  --remove-key=OnlyShowIn --remove-key=NotShowIn "$destination"
                ${lib.optionalString (c.desktopNameSuffix != "") ''
                  original_name=$(sed -n "s/^Name=//p" "$destination" | head -n1)
                  desktop-file-edit --set-name="$original_name"${lib.escapeShellArg c.desktopNameSuffix} "$destination"
                ''}
                  makeWrapper ${launcher}/bin/nk "$out/bin/${guiName}" \
                    --set NOOK_PROFILES ${catalog} \
                    --add-flags "launch ${name} --" \
                    --add-flags "$guestCommand"
              ''}
            ''
          ) cfg
        )}
      '';
in
{
  imports =
    map
      (
        id:
        lib.mkRemovedOptionModule [ "programs" "nook" "host" id ] ''
          Host account IDs are now resolved at launch. Remove this setting, including
          mkForce overrides. To change IDs inside the guest, use programs.nook.guest.${id}.
        ''
      )
      [
        "uid"
        "gid"
      ];
  options.programs.nook = {
    enable = lib.mkEnableOption "Nook sandbox profiles and launchers";
    package = lib.mkOption {
      type = types.package;
      # Keep generated profile formats and their parser on the same revision.
      # An unrelated pkgs.nook overlay may refer to an older module API.
      default = pkgs.callPackage ../. { };
      defaultText = lib.literalExpression "pkgs.callPackage <nook> { }";
      description = "Nook launcher package, shared by this user's host services and guest helpers.";
    };
    hostIntegration.enable = lib.mkEnableOption ''
      authenticated installation of Nook host units from standalone Home Manager
    '';
    landlock = lib.mkOption {
      type = types.enum [
        "best-effort"
        "required"
      ];
      default = "best-effort";
      description = ''
        Whether the host helpers that handle guest data must run under
        Landlock. These are the desktop entry sync, instance deletion, the
        entry terminal forwarder and the selector's directory completion
        reader. Each gives up all other file, network and IPC access before
        it touches guest data, as far as the running kernel's Landlock ABI
        allows: TCP needs ABI 4 (Linux 6.7), abstract UNIX sockets ABI 6
        (Linux 6.12), pathname UNIX sockets ABI 9 (Linux 7.1) and UDP ABI 10
        (Linux 7.2).

        With `"best-effort"`, a helper runs without the restriction when the
        kernel lacks Landlock or has it disabled, and says so on standard
        error. With `"required"`, it fails instead. `"required"` does not
        require a newer ABI: on an older kernel, the helper runs with the
        denials that kernel knows. Check that
        {file}`/sys/kernel/security/lsm` lists `landlock` before choosing
        `"required"`.
      '';
    };
    sandboxes = lib.mkOption {
      type = types.attrsOf profileType;
      default = { };
      description = "Named systemd-nspawn sandboxes, each configured as a module.";
    };
    defaults = lib.mkOption {
      type = types.deferredModule;
      default = { };
      description = "Module applied to every sandbox. Use mkDefault for scalar defaults that individual profiles may override.";
    };
    guest.uid = lib.mkOption {
      type = types.nullOr (types.ints.between 1 99999);
      default = declaredHostUid;
      defaultText = lib.literalExpression "osConfig.users.users.\${config.home.username}.uid or null";
      description = ''
        User ID inside the guest. Defaults to the host account's UID. When the
        host assigns that UID at activation, null tells Nook to resolve it at
        launch. Set a number explicitly only to use a different guest UID.
      '';
    };
    guest.gid = lib.mkOption {
      type = types.ints.between 1 99999;
      default = 100;
      description = "Primary group ID inside the guest, independent of the host account.";
    };
    host.timeZone = lib.mkOption {
      type = types.nullOr types.str;
      default = if osConfig == null then null else osConfig.time.timeZone;
      defaultText = lib.literalExpression "osConfig.time.timeZone";
      description = "Host timezone inherited by sandbox NixOS systems; set this when evaluating Home Manager outside NixOS.";
    };
    stay = lib.mkOption {
      type = types.bool;
      default = false;
      description = ''
        After leaving an instance entered from the `nk` selector, offer to
        return to the selector instead of exiting. Sets `NOOK_STAY=1` in the
        `nk` wrapper unless the environment already sets it; `nk --stay` and
        `nk --no-stay` override it.
      '';
    };
    profiles = lib.mkOption {
      type = types.package;
      readOnly = true;
      internal = true;
    };
  };
  config = lib.mkMerge [
    { programs.nook.profiles = catalog; }
    (lib.mkIf outer.hostIntegration.enable {
      assertions = [
        {
          assertion = osConfig == null;
          message = "programs.nook.hostIntegration is for standalone Home Manager; NixOS installs the host units through nook.nixosModules.default.";
        }
      ];
      # The `current` check avoids a privilege prompt for unrelated switches.
      # The root installer builds units from the immutable catalog rather than
      # accepting user-supplied unit text. pkexec remains an admin decision.
      home.activation.installNookHost = lib.hm.dag.entryAfter [ "linkGeneration" "installPackages" ] ''
        if ! ${launcher}/bin/nook-host-install current \
          ${lib.escapeShellArg homeConfig.home.username} ${hostCatalog}; then
          ${launcher}/bin/nook-host-install plan \
            ${lib.escapeShellArg homeConfig.home.username} ${hostCatalog}
          run /usr/bin/pkexec ${launcher}/bin/nook-host-install install \
            ${lib.escapeShellArg homeConfig.home.username} ${hostCatalog}
        fi
      '';
    })
    (lib.mkIf outer.enable {
      warnings = booleanPortalWarnings ++ lib.concatMap (sandbox: sandbox._warnings) (lib.attrValues cfg);
      assertions = lib.concatLists (
        lib.mapAttrsToList (
          name: sandbox:
          let
            staticConflicts = lib.intersectLists runtimeEnvironmentVariables (
              builtins.attrNames sandbox.environment
            );
            forwardedConflicts = lib.intersectLists runtimeEnvironmentVariables sandbox.hostEnvironment;
          in
          [
            {
              assertion = builtins.match "[a-z0-9][a-z0-9-]{0,23}" name != null;
              message = "Sandbox names must be at most 24 lowercase letters, digits, or hyphens.";
            }
            {
              assertion = staticConflicts == [ ];
              message = "programs.nook.sandboxes.${name}.environment cannot set Nook runtime variables: ${lib.concatStringsSep ", " staticConflicts}";
            }
            {
              assertion = forwardedConflicts == [ ];
              message = "programs.nook.sandboxes.${name}.hostEnvironment cannot forward Nook runtime variables: ${lib.concatStringsSep ", " forwardedConflicts}";
            }
            {
              assertion = sandbox.exportDesktopEntries -> sandbox.persistent;
              message = "programs.nook.sandboxes.${name}.exportDesktopEntries requires a persistent main home.";
            }
          ]
        ) cfg
      );
      home.packages = lib.mkIf (cfg != { }) [ wrapper ];
      # Keep host launchers for guest-created desktop entries in sync: on
      # login and after each switch (which also removes launchers of profiles
      # that stopped exporting), and whenever an exporting guest changes its
      # applications directory. The sync reads guest files as untrusted data.
      systemd.user.services.nook-desktop-entries = lib.mkIf (cfg != { }) {
        Unit = {
          Description = "Export desktop entries created inside Nook sandboxes";
          X-Restart-Triggers = [ "${catalog}" ];
          # Guests decide how often their directories change. Instead of
          # systemd's start limit, which would stop syncing until the next
          # login, debounce: changes during the pause merge into one sync.
          StartLimitIntervalSec = 0;
        };
        Service = {
          Type = "oneshot";
          ExecStartPre = "${pkgs.coreutils}/bin/sleep 1";
          ExecStart = "${wrapper}/bin/nk sync-desktop-entries";
        };
        Install.WantedBy = [ "default.target" ];
      };
      systemd.user.paths = lib.mapAttrs' (
        name: c:
        lib.nameValuePair "nook-desktop-entries-${name}" {
          Unit.Description = "Watch desktop entries created inside the ${name} sandbox";
          Path = {
            PathChanged = c._guestApplications;
            Unit = "nook-desktop-entries.service";
          };
          Install.WantedBy = [ "paths.target" ];
        }
      ) (lib.filterAttrs (_: c: c.exportDesktopEntries) cfg);
      # GNOME watches the user applications directory. Link each entry there
      # through Home Manager so activating a new Nix profile also produces a
      # file change in that directory, rather than only swapping a profile link.
      xdg.dataFile = lib.mapAttrs' (
        name: c:
        lib.nameValuePair "applications/${desktopFileFor name c}" {
          source = "${wrapper}/share/applications/${desktopFileFor name c}";
        }
      ) (lib.filterAttrs (_: c: c.guiEntryPoint != null) cfg);
    })
    # Removing the final profile (or disabling Nook) also removes the sync
    # service. Clean up its generated files during this Home Manager switch.
    (lib.mkIf (!outer.enable || cfg == { }) {
      home.activation.removeNookDesktopEntries = lib.hm.dag.entryAfter [ "reloadSystemd" ] ''
        run ${pkgs.coreutils}/bin/rm -rf -- \
          ${lib.escapeShellArg "${homeConfig.xdg.dataHome}/applications/nook-sandbox"} \
          ${lib.escapeShellArg "${homeConfig.xdg.dataHome}/nook-sandbox/icons"}
      '';
    })
  ];
}
