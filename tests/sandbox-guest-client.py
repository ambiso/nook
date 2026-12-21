"""Exercise the guest chooser on the application's default bus."""

import os
import subprocess
import sys
import time
from pathlib import Path
from urllib.parse import unquote, urlparse

import dbus
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

_, profile, host_client = sys.argv
assert os.environ["DBUS_SESSION_BUS_ADDRESS"] == "unix:path=/run/user/1000/bus"
assert Path("/run/host/session-bus").is_socket() == profile.endswith("bus")
subprocess.run(
    ["systemctl", "--user", "start", "guest-test-portal.service"], check=True
)
DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
service = "org.freedesktop.portal.Desktop"
root = "/org/freedesktop/portal/desktop"
chooser = dbus.Interface(
    bus.get_object(service, root), "org.freedesktop.portal.FileChooser"
)
request = "org.freedesktop.portal.Request"
peer = bus.get_unique_name()[1:].replace(".", "_")
loop = GLib.MainLoop()
responses = {}


def receive(code, results, path):
    responses[path] = (code, results)
    loop.quit()


bus.add_signal_receiver(receive, "Response", request, service, path_keyword="path")


def start(title, method=chooser.OpenFile, peer=peer, **options):
    expected = f"{root}/request/{peer}/{title}"
    options["handle_token"] = title
    handle = method("", title, dbus.Dictionary(options, signature="sv"))
    assert handle == expected, (handle, expected)
    return handle


def result(handle):
    if handle not in responses:
        loop.run()
    assert handle in responses, (handle, responses)
    return responses[handle]


def chosen(handle, expected):
    code, files = result(handle)
    assert code == 0 and files["uris"] == [expected.as_uri()], files
    return Path(unquote(urlparse(str(files["uris"][0])).path))


def wait_marker(name, expected):
    marker = Path.home() / name
    for _ in range(200):
        if marker.exists() and marker.read_text() == expected:
            return
        time.sleep(0.05)
    raise AssertionError(name)


home = Path.home()
directory = home / "guest folder"
directory.mkdir()
selected = directory / "日本語.txt"
selected.write_text("guest only")
saved = home / "saved.txt"

# A second request from this same connection must complete before Close.
held = start("hold")
wait_marker("dialog-open", held)
assert chosen(start("open"), selected).read_text() == "guest only"
folder = chosen(start("directory", directory=dbus.Boolean(True)), directory)
assert (folder / selected.name).read_text() == "guest only"
save = start("save", chooser.SaveFile, current_name=saved.name)
chosen(save, saved).write_text("guest save")
assert saved.read_text() == "guest save"
assert result(start("cancel")) == (1, {})
dialog = bus.get_object(service, held, introspect=False)
dbus.Interface(dialog, request).Close()
wait_marker("dialog-closed", held)
assert result(start("after_close"))[0] == 0
assert held not in responses

other = dbus.SessionBus(private=True)
other_chooser = dbus.Interface(
    other.get_object(service, root), "org.freedesktop.portal.FileChooser"
)
abandoned = start(
    "hold", other_chooser.OpenFile, other.get_unique_name()[1:].replace(".", "_")
)
wait_marker("dialog-open", abandoned)
other.close()
wait_marker("dialog-closed", abandoned)

# The existing host client verifies Settings forwarding and reads a real
# document grant. Cancellation above must never have opened the host picker.
state = Path(os.environ.get("XDG_STATE_HOME", home / ".local/state"))
log = state / "nook/portals.log"
fallback = "no available guest file chooser, trying host"
assert not log.exists() or fallback not in log.read_text()
command = [sys.executable, host_client, "--open-only"]
subprocess.run(command, check=True)
lines = log.read_text().splitlines()
assert any("guest chooser start failed" in line for line in lines), lines
assert lines[-1] == fallback, lines

config = Path(os.environ.get("XDG_CONFIG_HOME", home / ".config"))
preferences = config / "xdg-desktop-portal/portals.conf"
preferences.parent.mkdir(parents=True, exist_ok=True)
preferences.write_text("[preferred]\ndefault=missing\n")
subprocess.run(command, check=True)
assert log.read_text().splitlines() == [*lines, fallback]
if profile.startswith("ask"):
    assert (home / "prompts").read_text().splitlines() == [
        f"{profile} {operation} guest"
        for operation in ["open", "open", "directory", "save"] + ["open"] * 5
    ]
