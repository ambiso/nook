"""Guest FileChooser backend. Keep one dialog open until explicitly closed."""

from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
home = Path.home()
chooser = "org.freedesktop.impl.portal.FileChooser"
empty = dbus.Dictionary({}, signature="sv")


class Dialog(dbus.service.Object):
    def __init__(self, handle, reply):
        super().__init__(bus, handle)
        self.reply = reply
        (home / "dialog-open").write_text(str(handle))

    @dbus.service.method("org.freedesktop.impl.portal.Request")
    def Close(self):
        (home / "dialog-closed").write_text(self.__dbus_object_path__)
        self.reply(1, empty)
        self.remove_from_connection()


def selection(path):
    return {"uris": dbus.Array([path.as_uri()], signature="s")}


class Backend(dbus.service.Object):
    @dbus.service.method(
        chooser,
        in_signature="osssa{sv}",
        out_signature="ua{sv}",
        async_callbacks=("reply", "error"),
    )
    def OpenFile(self, handle, app_id, parent, title, options, reply, error):
        if title == "hold":
            self.dialog = Dialog(handle, reply)
        elif title == "cancel":
            reply(1, empty)
        elif title == "temporary":
            error(dbus.DBusException("guest chooser start failed"))
        elif options.get("directory"):
            reply(0, selection(home / "guest folder"))
        else:
            reply(0, selection(home / "guest folder/日本語.txt"))

    @dbus.service.method(chooser, in_signature="osssa{sv}", out_signature="ua{sv}")
    def SaveFile(self, handle, app_id, parent, title, options):
        return 0, selection(home / options["current_name"])


backend = Backend(bus, "/org/freedesktop/portal/desktop")
name = dbus.service.BusName("org.freedesktop.impl.portal.desktop.guesttest", bus)
GLib.MainLoop().run()
