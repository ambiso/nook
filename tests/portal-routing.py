"""Run with python3 tests/portal-routing.py [--ask | --links MODE] [path/to/nk].

Requires dbus-run-session, dbus-python and PyGObject. No desktop required.
"""

import argparse
import itertools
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
parser.add_argument("--links", choices=["guest", "ask"])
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
opener = "org.freedesktop.portal.OpenURI"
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


class HostLinks(dbus.service.Object):
    @dbus.service.method(
        opener, in_signature="ssa{sv}", out_signature="o", sender_keyword="sender"
    )
    def OpenURI(self, parent, uri, options, sender=None):
        calls.append(("host", "OpenURI", parent, uri, options))
        if uri.startswith("file:"):
            raise dbus.DBusException("no files here", name="org.example.Refused")
        path = portal + "/request/host/" + options.get("handle_token", "none")

        def respond():
            msg = dbus.lowlevel.SignalMessage(path, request, "Response")
            msg.set_destination(sender)
            msg.append(0, {}, signature="ua{sv}")
            host.send_message(msg)

        GLib.idle_add(respond)
        return path

    @dbus.service.method(opener, in_signature="sha{sv}", out_signature="o")
    def OpenFile(self, parent, file, options):
        with os.fdopen(file.take()) as opened:
            calls.append(("host", "OpenFile", opened.read()))
        return portal + "/request/host/file"

    @dbus.service.method(opener, in_signature="sa{sv}", out_signature="b")
    def SchemeSupported(self, scheme, options):
        calls.append(("host", "SchemeSupported", scheme))
        return scheme == "hostonly"

    @dbus.service.method(
        "org.freedesktop.DBus.Properties", in_signature="ss", out_signature="v"
    )
    def Get(self, interface, name):
        calls.append(("host", "Get", interface, name))
        return dbus.UInt32(5)


class Host(HostLinks):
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


def call_portal(connection, interface, method, signature, *arguments):
    """Call the bridge while this process serves the host's side too."""
    results = []
    connection.call_async(
        desktop,
        portal,
        interface,
        method,
        signature,
        arguments,
        lambda *values: results.append(values),
        results.append,
    )
    wait(lambda: results)
    if isinstance(results[0], Exception):
        raise results[0]
    return results[0][0]


tokens = itertools.count()


def open_uri(uri, connection=client, **options):
    token = f"link_{next(tokens)}"
    options = dict(options, handle_token=token)
    path = (
        portal
        + "/request/"
        + connection.get_unique_name()[1:].replace(".", "_")
        + "/"
        + token
    )
    arguments = ("wayland:test", uri, dbus.Dictionary(options, signature="sv"))
    handle = call_portal(connection, opener, "OpenURI", "ssa{sv}", *arguments)
    return handle, path, ("host", "OpenURI", *arguments)


def launches():
    log = root / "launches"
    return log.read_text().split("\0")[:-1] if log.exists() else []


def host_links():
    """Without the option, links reach the host unchanged."""
    wait(lambda: client.name_has_owner(desktop))
    start = len(calls)
    handle, path, call = open_uri("https://host.example/", activation_token="token")
    assert handle == portal + "/request/host/" + path.rsplit("/", 1)[1], handle
    wait(lambda: responses == [(handle, 0, {})])
    responses.clear()
    assert calls[start:] == [call], calls


def check_links():
    wait(lambda: client.name_has_owner(desktop))
    owner = client.get_name_owner(desktop)
    asked = args.links == "ask"
    prompts = root / "prompts"
    # The remembered choice for each desktop file name.
    focus = {}
    log = root / "STATE_HOME/nook/portals.log"

    def logged(text):
        return log.exists() and text in log.read_text()

    def answer(choice):
        (root / "choice").write_text(choice + "\n")

    def opens(
        uri,
        side="guest",
        choice="guest",
        shown=None,
        app="Browser",
        entry="/apps/browser.desktop",
        started=(),
        **options,
    ):
        """Open one link. `started` are failed launches before the host."""
        answer(choice)
        start = len(calls)
        launched = len(launches())
        asks = prompts.read_text() if prompts.exists() else ""
        handle, path, call = open_uri(uri, **options)
        assert handle == path, (handle, path)
        wait(lambda: len(responses) > 0)
        code = 1 if side is None else 0
        assert responses == [(path, code, {})], responses
        responses.clear()
        assert calls[start:] == ([call] if side == "host" else []), calls
        expected = list(started)
        if side == "guest":
            token = options.get("activation_token", "unset")
            expected = [f"{entry} {token} {uri}"]
        assert launches()[launched:] == expected, launches()
        if asked:
            application = Path(entry).name
            initial = focus.get(application, "guest") if app else "host"
            asks += f"dev|link|{initial}|{shown or uri}|{app}\n"
            assert prompts.read_text() == asks, prompts.read_text()
            if choice in ("guest", "host") and app:
                focus[application] = choice

    opens("https://guest.example/a?b=c#d", activation_token="token")
    opens("https://guest.example/")
    # The link stays one argument, and the dialog shows it as plain text.
    opens(
        "HTTPS://guest.example/$(touch pwned);`id` --help <b>\n\u202egpj",
        shown="HTTPS://guest.example/$(touch%20pwned);`id`%20--help%20<b>%0A%E2%80%AEgpj",
    )
    opens("ftp://host.example/", side="host", app="")
    assert logged("no guest application for ftp links"), log.read_text()
    opens(
        "mailto:a@host.example",
        side="host",
        app="Broken",
        entry="/apps/broken.desktop",
        started=["/apps/broken.desktop unset mailto:a@host.example"],
    )
    assert logged("/apps/broken.desktop: launch failed"), log.read_text()
    opens("badlookup:x", side="host", app="")
    assert logged("badlookup link: lookup failed"), log.read_text()

    # What is not a link, and what the host alone decides, still reaches it.
    start = len(calls)
    for uri in ("file:///etc/passwd", "--help"):
        try:
            handle, _, _ = open_uri(uri)
        except dbus.DBusException as error:
            assert uri.startswith("file:"), error
            assert error.get_dbus_name() == "org.example.Refused", error
        else:
            assert uri == "--help" and "/request/host/" in handle, handle
            wait(lambda: len(responses) > 0)
            assert responses == [(handle, 0, {})], responses
            responses.clear()
    assert [call[3] for call in calls[start:]] == ["file:///etc/passwd", "--help"]
    start = len(calls)
    with open("/proc/self/comm") as file:
        content = Path("/proc/self/comm").read_text()
        descriptor = dbus.types.UnixFd(file)
        call_portal(client, opener, "OpenFile", "sha{sv}", "", descriptor, {})
    for scheme, supported in (("HTTPS", True), ("hostonly", True), ("neither", False)):
        assert supported == call_portal(
            client, opener, "SchemeSupported", "sa{sv}", scheme, {}
        ), scheme
    properties = "org.freedesktop.DBus.Properties"
    assert 5 == call_portal(client, properties, "Get", "ss", opener, "version")
    assert calls[start:] == [
        ("host", "OpenFile", content),
        ("host", "SchemeSupported", "hostonly"),
        ("host", "SchemeSupported", "neither"),
        ("host", "Get", opener, "version"),
    ], calls

    # Files follow their own option and remember their own choice.
    if asked:
        opens("https://host.example/", side="host", choice="host")
        # Two schemes of one application share a choice, even if its entry
        # moves. Others keep their own, even with the same display name.
        opens("tel:1", entry="/apps/phone.desktop")
        browser = {"entry": "/moved/browser.desktop"}
        opens("http://guest.example/", **browser)
        long = f"/apps/{'l' * 247}.desktop"
        opens("tel:2", side="host", choice="host", entry="/apps/phone.desktop")
        opens("long:1", side="host", choice="host", entry=long)
        opens("https://guest.example/")
        opens("tel:3", entry="/apps/phone.desktop")
        opens("long:2", entry=long)
        opens("http://host.example/", side="host", choice="host", **browser)
        answer("guest")
    start = len(calls)
    options = {"handle_token": "file"}
    call_portal(client, frontend, "OpenFile", "ssa{sv}", "", "title", options)
    side = "guest" if asked else "host"
    wait(lambda: len(responses) == 1)
    assert responses[0][1:] == (0, selection(side, "title")), responses
    responses.clear()
    assert [call[:2] for call in calls[start:]] == [(side, "OpenFile")], calls
    if asked:
        assert prompts.read_text().endswith("dev|open|guest\n"), prompts.read_text()

    # Only the caller may close a request. Closing stops the launch or dialog.
    start = len(calls)
    answer("hold" if asked else "guest")
    handle, _, _ = open_uri("https://guest.example/hold")
    held = root / ("dialog-pid" if asked else "launch-pid")
    wait(lambda: held.exists() and held.read_text().endswith("\n"))
    try:
        other.call_blocking(owner, handle, request, "Close", "", (), timeout=2)
    except dbus.DBusException as error:
        assert error.get_dbus_name() == "org.freedesktop.DBus.Error.Failed", error
    else:
        raise AssertionError("another peer closed the request")
    process = Path("/proc", held.read_text().strip())
    if not asked:
        # An application that is slow to start doesn't hold up other links.
        opens("https://guest.example/meanwhile")
    assert process.exists()
    client.call_blocking(owner, handle, request, "Close", "", (), timeout=2)
    wait(lambda: not process.exists())
    held.unlink()

    # xdg-open leaves without waiting for the response. The link still opens.
    launched = len(launches())
    leaving = dbus.SessionBus(private=True)
    leaving.set_exit_on_disconnect(False)
    name = leaving.get_unique_name()
    open_uri("https://guest.example/left", leaving)
    leaving.close()
    wait(lambda: not client.name_has_owner(name))
    if asked:
        wait(lambda: held.exists())
        (root / "release").touch()
        focus["browser.desktop"] = "guest"
    wait(lambda: len(launches()) > launched)
    assert launches()[launched:] == [
        "/apps/browser.desktop unset https://guest.example/left"
    ]

    if asked:
        opens("https://guest.example/", side=None, choice="cancel")
        opens("https://guest.example/", choice="guest")
        opens("https://host.example/", side="host", choice="broken")
        assert logged("could not ask where to open a link"), log.read_text()
        # Only a dialog that ignores its disabled button says guest here.
        opens("ftp://host.example/", side="host", choice="guest", app="")
        long = "a" * 1000
        opens(
            f"https://bank.example{long}@guest.example/{long}",
            shown=f"https://bank.example{'a' * 8}…@guest.example/{'a' * 194}…",
        )
        assert calls[start:] and all(call[0] == "host" for call in calls[start:])
    else:
        assert calls[start:] == [], calls
        # An application that hands its link back must not run forever.
        launched = len(launches())
        open_uri("https://guest.example/loop")
        wait(lambda: len(calls) > start)
        assert calls[start][:4] == ("host", "OpenURI", "", "https://guest.example/loop")
        time.sleep(0.5)
        assert len(launches()) == launched + 10, launches()
        assert logged("came back 10 times"), log.read_text()
    assert not (root / "pwned").exists()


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
os.environ["NOOK_SANDBOX"] = "dev"
if args.links != "guest":
    os.environ["NOOK_GUEST_CHOOSER"] = "1"
if args.links:
    script = root / "opener"
    again = root / "again.py"
    again.write_text(
        "import dbus, sys\n"
        f"dbus.SessionBus().call_blocking({desktop!r}, {portal!r}, {opener!r},"
        " 'OpenURI', 'ssa{sv}', ('', sys.argv[1], {}))\n"
    )
    script.write_text(f"""#!/bin/sh
case "$1 $2" in
    "find https") printf '/apps/browser.desktop\\0Browser\\0' ;;
    "find http") printf '/moved/browser.desktop\\0Browser\\0' ;;
    "find tel") printf '/apps/phone.desktop\\0Browser\\0' ;;
    "find long") printf '/apps/{"l" * 247}.desktop\\0Browser\\0' ;;
    "find mailto") printf '/apps/broken.desktop\\0Broken\\0' ;;
    "find badlookup") exit 3 ;;
    "find "*) ;;
    *)
        case "$3" in
            */hold) echo $$ > "$HOME/launch-pid"; exec sleep 60 ;;
        esac
        printf '%s %s %s\\0' "$2" "${{XDG_ACTIVATION_TOKEN-unset}}" "$3" >> "$HOME/launches"
        case "$2 $3" in
            /apps/broken*) exit 1 ;;
            */loop) exec "{sys.executable}" "{again}" "$3" ;;
        esac
        ;;
esac
""")
    script.chmod(0o700)
    os.environ["NOOK_LINK_OPENER"] = str(script)
if args.links == "ask":
    helper = root / "ask-link"
    helper.write_text("""#!/bin/sh
(IFS='|'; echo "$*") >> "$HOME/prompts"
if [ "$(cat "$HOME/choice")" = hold ]; then
    echo $$ > "$HOME/dialog-pid"
    while [ ! -e "$HOME/release" ]; do sleep 0.02; done
    echo guest
else
    cat "$HOME/choice"
fi
""")
    helper.chmod(0o700)
    os.environ.update(NOOK_ASK_LINK=str(helper), NOOK_ASK_CHOOSER=str(helper))
if args.ask:
    helper = root / "ask"
    helper.write_text('#!/bin/sh\necho "$@" >> "$HOME/prompts"\ncat "$HOME/choice"\n')
    helper.chmod(0o700)
    os.environ["NOOK_ASK_CHOOSER"] = str(helper)
with subprocess.Popen([args.nk, "--portal-bridge", args.host_bus]) as bridge:
    try:
        if args.links:
            check_links()
        else:
            host_links()
            check()
    finally:
        bridge.terminate()
