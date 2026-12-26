"""D-Bus application that needs a moment to start and records its links."""

import sys
import time
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

name = sys.argv[1]
DBusGMainLoop(set_as_default=True)


class Application(dbus.service.Object):
    @dbus.service.method("org.freedesktop.Application", in_signature="asa{sv}")
    def Open(self, links, platform_data):
        with (Path.home() / "dbus-links").open("a") as file:
            file.writelines(f"{name}|{link}\n" for link in links)


time.sleep(2)
owned = dbus.service.BusName(name, dbus.SessionBus())
application = Application(owned, "/" + name.replace(".", "/"))
GLib.MainLoop().run()
