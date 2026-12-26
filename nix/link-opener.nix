# How the portal bridge finds and starts the guest's own application for a link:
#   find SCHEME      print the desktop entry and its name, NUL-terminated, if any
#   open ENTRY LINK  start that entry, passing on XDG_ACTIVATION_TOKEN
{
  pkgs,
  name,
  # The command environment and application scope that `nk launch` uses.
  entry,
  applicationScope,
}:
let
  # Ask GLib directly: the bridge serves the portal that `gio open` and
  # `xdg-open` would call. nook-desktop-launch turns links into GFiles, which
  # GVfs rewrites: "mailto:a@b" becomes "mailto:///a@b". So start the entry
  # here. The command environment already names the guest's own bus.
  application =
    pkgs.runCommandCC "nook-link-application"
      {
        nativeBuildInputs = [ pkgs.pkg-config ];
        buildInputs = [ pkgs.glib ];
      }
      ''
        mkdir -p "$out/bin"
        $CC -O2 -Wall -Werror -x c - -o "$out/bin/nook-link-application" \
          $(pkg-config --cflags --libs gio-unix-2.0) <<'EOF'
        #include <gio/gdesktopappinfo.h>
        #include <gio/gio.h>
        #include <stdio.h>
        #include <string.h>

        static int find(const char *scheme) {
          GAppInfo *info = g_app_info_get_default_for_uri_scheme(scheme);
          if (info == NULL)
            return 0;
          const char *entry = g_desktop_app_info_get_filename(G_DESKTOP_APP_INFO(info));
          if (entry == NULL)
            return 1;
          printf("%s%c%.256s%c", entry, 0, g_app_info_get_display_name(info), 0);
          g_object_unref(info);
          return 0;
        }

        struct launch {
          GMainLoop *loop;
          gboolean launched;
          GError *error;
        };

        static void on_launched(GObject *info, GAsyncResult *result, gpointer data) {
          struct launch *launch = data;
          // After a timeout the application still has the link and may open it.
          launch->launched =
              g_app_info_launch_uris_finish(G_APP_INFO(info), result, &launch->error) ||
              g_error_matches(launch->error, G_IO_ERROR, G_IO_ERROR_TIMED_OUT);
          g_main_loop_quit(launch->loop);
        }

        // Start a D-Bus activatable application without its link. A link sent
        // along is lost if we give up waiting on dbus-daemon, but still opens on
        // dbus-broker. This way it was not sent, so it can open elsewhere.
        static gboolean start(GDesktopAppInfo *info, const char *entry, GError **error) {
          if (!g_desktop_app_info_get_boolean(info, G_KEY_FILE_DESKTOP_KEY_DBUS_ACTIVATABLE))
            return TRUE;
          char *name = g_path_get_basename(entry);
          if (g_str_has_suffix(name, ".desktop"))
            name[strlen(name) - strlen(".desktop")] = 0;
          GDBusConnection *bus = g_bus_get_sync(G_BUS_TYPE_SESSION, NULL, NULL);
          gboolean started = TRUE;
          // Otherwise GLib runs the entry's command.
          if (bus != NULL && g_dbus_is_name(name)) {
            GVariant *reply = g_dbus_connection_call_sync(
                bus, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus",
                "StartServiceByName", g_variant_new("(su)", name, 0), NULL,
                G_DBUS_CALL_FLAGS_NONE, 60 * 1000, NULL, error);
            started = reply != NULL;
            g_clear_pointer(&reply, g_variant_unref);
            // It may run already without a service file. The launch will tell.
            if (g_error_matches(*error, G_DBUS_ERROR, G_DBUS_ERROR_SERVICE_UNKNOWN)) {
              g_clear_error(error);
              started = TRUE;
            }
          }
          g_clear_object(&bus);
          g_free(name);
          return started;
        }

        static int open_link(const char *entry, char *link) {
          GDesktopAppInfo *info = g_desktop_app_info_new_from_filename(entry);
          if (info == NULL) {
            g_printerr("nook: cannot load desktop entry %s\n", entry);
            return 1;
          }
          GList links = { link, NULL, NULL };
          struct launch launch = { g_main_loop_new(NULL, FALSE), FALSE, NULL };
          if (start(info, entry, &launch.error)) {
            // Unlike the synchronous call, this reports errors from D-Bus.
            g_app_info_launch_uris_async(G_APP_INFO(info), &links, NULL, NULL, on_launched, &launch);
            g_main_loop_run(launch.loop);
          }
          if (launch.error != NULL) {
            g_printerr("nook: %s: %s\n", entry, launch.error->message);
            g_error_free(launch.error);
          }
          g_main_loop_unref(launch.loop);
          g_object_unref(info);
          return launch.launched ? 0 : 1;
        }

        int main(int argc, char **argv) {
          if (argc == 3 && g_str_equal(argv[1], "find"))
            return find(argv[2]);
          if (argc == 4 && g_str_equal(argv[1], "open"))
            return open_link(argv[2], argv[3]);
          g_printerr("usage: nook-link-application find SCHEME | open DESKTOP-FILE LINK\n");
          return 2;
        }
        EOF
      '';
in
pkgs.writeShellScript "nook-link-opener-${name}" ''
  set -eu
  # Leave only what sandbox commands get as well. `entry` sets the rest.
  unset RUST_BACKTRACE NOOK_SANDBOX NOOK_GUEST_CHOOSER NOOK_ASK_CHOOSER NOOK_LINK_OPENER NOOK_ASK_LINK
  if [ -n "''${XDG_ACTIVATION_TOKEN-}" ]; then
    export DESKTOP_STARTUP_ID="$XDG_ACTIVATION_TOKEN"
  fi
  case "$1" in
    find)
      exec ${entry} ${application}/bin/nook-link-application find "$2"
      ;;
    open)
      # The bridge's own errors are copied to the host's journal. Keep what
      # applications print in the guest's.
      exec ${pkgs.systemd}/bin/systemd-cat --identifier=nook-link \
        ${entry} ${applicationScope} \
        ${application}/bin/nook-link-application open "$2" "$3"
      ;;
  esac
  exit 2
''
