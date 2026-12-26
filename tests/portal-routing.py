"""Run with python3 tests/portal-routing.py [--ask] [path/to/nk].

Requires dbus-run-session, dbus-python and PyGObject. No desktop required.
"""

import argparse
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--ask", action="store_true")
parser.add_argument("nk", nargs="?", default="target/debug/nk")
parser.add_argument("--host-bus", help=argparse.SUPPRESS)
args = parser.parse_args()
if args.host_bus is None:
    with tempfile.TemporaryDirectory() as tmp:
        # Start clean: the caller's session must not reach the bridge.
        env = {"PATH": os.environ["PATH"], "HOME": tmp, "XDG_RUNTIME_DIR": tmp}
        # Nix builds have no /etc/dbus-1/session.conf. Exclude activation
        # directories so only the test's own services can answer.
        config = Path(tmp) / "session.conf"
        config.write_text(
            "<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen>"
            '<auth>EXTERNAL</auth><policy context="default">'
            '<allow send_destination="*"/><allow receive_sender="*"/>'
            '<allow own="*"/></policy></busconfig>'
        )
        for key in (
            "CONFIG_HOME",
            "DATA_HOME",
            "STATE_HOME",
            "CONFIG_DIRS",
            "DATA_DIRS",
        ):
            env["XDG_" + key] = str(Path(tmp) / key)
        result = subprocess.run(
            [
                "dbus-run-session",
                "--config-file",
                str(config),
                "--",
                "sh",
                "-c",
                'exec dbus-run-session --config-file "$HOME/session.conf" -- "$@" --host-bus "$DBUS_SESSION_BUS_ADDRESS"',
                "sh",
                sys.executable,
                *sys.argv,
            ],
            env=env,
            check=False,
        )
        sys.exit(result.returncode)

DBusGMainLoop(set_as_default=True)
host = dbus.bus.BusConnection(args.host_bus)
guest = dbus.SessionBus()
client = dbus.SessionBus(private=True)
other = dbus.SessionBus(private=True)
root = Path.home()
desktop = "org.freedesktop.portal.Desktop"
portal = "/org/freedesktop/portal/desktop"
request = "org.freedesktop.portal.Request"
frontend = "org.freedesktop.portal.FileChooser"
backend = "org.freedesktop.impl.portal.FileChooser"
prefix = "org.freedesktop.impl.portal.desktop."
dialogs = {}
closed = []
calls = []
responses = []


class Dialog(dbus.service.Object):
    @dbus.service.method("org.freedesktop.impl.portal.Request")
    def Close(self):
        closed.append(self.__dbus_object_path__)
        self.remove_from_connection()


def selection(side, title):
    return {"uris": dbus.Array([f"file:///{side}/{title}"], signature="s")}


def guest_method(method):
    def invoke(self, path, app, parent, title, options, reply, error):
        calls.append(("guest", method, path, app, parent, title, options))
        if title == "hold":
            dialogs[path] = Dialog(guest, path)
        elif title == "cancel":
            reply(1, {})
        elif title in ("fail", "exit"):
            reply(2, {})
        else:
            reply(0, selection("guest", title))

    invoke.__name__ = method
    return dbus.service.method(
        backend,
        in_signature="osssa{sv}",
        out_signature="ua{sv}",
        async_callbacks=("reply", "error"),
        byte_arrays=True,
    )(invoke)


class Backend(dbus.service.Object):
    OpenFile = guest_method("OpenFile")
    SaveFile = guest_method("SaveFile")
    SaveFiles = guest_method("SaveFiles")


class Host(dbus.service.Object):
    @dbus.service.method(
        frontend, in_signature="ssa{sv}", out_signature="o", sender_keyword="sender"
    )
    def OpenFile(self, parent, title, options, sender=None):
        calls.append(("host", "OpenFile", parent, title, options))
        path = portal + "/request/host/" + options["handle_token"]

        def respond():
            msg = dbus.lowlevel.SignalMessage(path, request, "Response")
            msg.set_destination(sender)
            msg.append(0, selection("host", title), signature="ua{sv}")
            host.send_message(msg)

        if title == "exit":
            GLib.idle_add(host.close)
        elif title == "fail":
            respond()  # A fast backend can beat the method reply.
        else:
            GLib.idle_add(respond)
        return path


def wait(predicate):
    deadline = time.monotonic() + 4
    while not predicate():
        assert time.monotonic() < deadline, (calls, responses, closed)
        GLib.MainContext.default().iteration(False)
        time.sleep(0.002)


def receive(code, results, path=None):
    responses.append((path, code, results))


def check():
    wait(lambda: client.name_has_owner(desktop))
    owner = client.get_name_owner(desktop)
    prompts = root / "prompts"
    focus = "guest"
    expected_prompts = ""

    def choose(title, method="OpenFile", action="open", choice="guest", **options):
        nonlocal focus, expected_prompts
        (root / "choice").write_text(choice + "\n")
        token = "token_" + title
        path = (
            portal
            + "/request/"
            + client.get_unique_name()[1:].replace(".", "_")
            + "/"
            + token
        )
        start = len(calls)
        public = dict(options, handle_token=token)
        assert (
            client.call_blocking(
                desktop,
                portal,
                frontend,
                method,
                "ssa{sv}",
                ("wayland:test", title, public),
                timeout=2,
            )
            == path
        )
        if args.ask:
            expected_prompts += f"dev {action} {focus}\n"
            if choice in ("guest", "host"):
                focus = choice
        # Without a usable answer the request goes to the host.
        side = "host" if title in ("fail", "exit") or choice == "broken" else choice
        if title == "hold":
            wait(lambda: path in dialogs)
        else:
            wait(lambda: len(responses) > 0)
            cancelled = title == "cancel" or choice == "cancel"
            expected = (1, {}) if cancelled else (0, selection(side, title))
            if title == "exit":
                expected = (2, {})
            assert responses == [(path, *expected)], responses
            responses.clear()
        expected_calls = []
        if choice == "guest":
            expected_calls.append(
                ("guest", method, path, "", "wayland:test", title, options)
            )
        if side == "host":
            expected_calls.append(("host", method, "wayland:test", title, public))
        assert calls[start:] == expected_calls, calls
        if args.ask:
            assert prompts.read_text() == expected_prompts, prompts.read_text()
        return path

    handle = choose("hold")
    try:
        other.call_blocking(owner, handle, request, "Close", "", (), timeout=2)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == "org.freedesktop.DBus.Error.Failed", error
    else:
        raise AssertionError("another peer closed the request")
    choose("multiple", action="files", multiple=True)
    assert not closed
    client.call_blocking(owner, handle, request, "Close", "", (), timeout=2)
    wait(lambda: closed == [handle])
    choose("directory", action="directory", directory=True)
    choose("directories", action="directories", directory=True, multiple=True)
    choose("save", "SaveFile", "save", current_name="日本語.txt")
    choose(
        "many",
        "SaveFiles",
        "save-files",
        files=dbus.Array([dbus.ByteArray(b"a\0")], signature="ay"),
    )
    choose("cancel")
    if args.ask:
        choose("explicit", choice="host")
        choose("dismiss", choice="cancel")
        choose("again")
        choose("broken", choice="broken")
    # Both fall back to the host, which answers "fail" before its method reply
    # and leaves the bus with "exit" pending.
    choose("fail")
    choose("exit")
    log = (root / "STATE_HOME/nook/portals.log").read_text()
    assert (
        prefix + "missing" in log and prefix + "test" in log and "trying host" in log
    ), log
    assert ("could not ask where to pick files" in log) == args.ask, log


services = [
    Host(dbus.service.BusName(desktop, host), portal),
    Backend(dbus.service.BusName(prefix + "test", guest), portal),
]
client.add_signal_receiver(receive, "Response", request, path_keyword="path")
config = root / "CONFIG_HOME/xdg-desktop-portal"
config.mkdir(parents=True)
(config / "portals.conf").write_text("[preferred]\ndefault=missing;test\n")
data = root / "DATA_HOME/xdg-desktop-portal/portals"
data.mkdir(parents=True)
for name in ("missing", "test"):
    (data / (name + ".portal")).write_text(
        f"[portal]\nDBusName={prefix}{name}\nInterfaces={backend};\n"
    )
os.environ.update(NOOK_GUEST_CHOOSER="1", NOOK_SANDBOX="dev")
if args.ask:
    helper = root / "ask"
    helper.write_text('#!/bin/sh\necho "$@" >> "$HOME/prompts"\ncat "$HOME/choice"\n')
    helper.chmod(0o700)
    os.environ["NOOK_ASK_CHOOSER"] = str(helper)
with subprocess.Popen([args.nk, "--portal-bridge", args.host_bus]) as bridge:
    try:
        check()
    finally:
        bridge.terminate()
