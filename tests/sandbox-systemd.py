import base64
import hashlib
import re
import shlex
import textwrap
import time
from datetime import timedelta

machine.start()
machine.wait_for_unit("multi-user.target")
machine.wait_for_unit("home-manager-alice.service")
machine.wait_for_unit("unbound.service")
machine.wait_until_succeeds("test -S /run/user/1000/wayland-test")
machine.wait_until_succeeds("test -S /tmp/.X11-unix/X77")
machine.wait_until_succeeds("test -S /run/user/1000/pipewire-0")
machine.wait_until_succeeds("test -S /run/user/1000/pulse/native")


with subtest("Landlock is available, and alice requires it"):
    # alice's helpers fail without Landlock, so the checks below that sync
    # desktop entries, delete an instance and complete directories run
    # restricted.
    machine.succeed("grep -qw landlock /sys/kernel/security/lsm")
    machine.succeed("grep -qxF $'landlock\\t8\\trequired' /etc/sandbox/profiles/ualice/check/profile")
    bob_profile = "/etc/sandbox/profiles/ubob/dev/profile"
    machine.succeed(f"test -f {bob_profile}")
    machine.fail(f"grep -q '^landlock' {bob_profile}")


with subtest("NixOS and standalone host units share the supervisor contract"):
    # The standalone installer can render its unit into an offline root. This
    # compares both real generators without changing the VM's active units.
    machine.succeed(
        f"{HOST_INSTALLER} install alice {HOST_CATALOG} --root /tmp/nook-host-unit-check"
    )

    def unit_settings(path):
        settings = {}
        section = None
        for line in machine.succeed(f"cat {path}").splitlines():
            if line.startswith("["):
                section = line.strip("[]")
            elif "=" in line and not line.startswith("#"):
                key, value = line.split("=", 1)
                settings[(section, key)] = value
        return settings

    nixos = unit_settings("/etc/systemd/system/sandbox-ualice-check@.service")
    standalone = unit_settings(
        "/tmp/nook-host-unit-check/etc/systemd/system/sandbox-ualice-check@.service"
    )
    shared = [
        ("Unit", "Wants"),
        ("Unit", "After"),
        *[("Service", name) for name in (
            "Type", "NotifyAccess", "RuntimeDirectory", "RuntimeDirectoryMode",
            "StateDirectory", "PrivateMounts", "Delegate", "DelegateSubgroup",
            "KillMode", "TimeoutStartSec", "TimeoutStopSec", "Restart",
            "LimitCORE", "LimitMEMLOCK",
        )],
    ]
    for key in shared:
        left, right = nixos[key], standalone[key]
        if key[1] in ("PrivateMounts", "Delegate"):
            left = {"true": "yes", "false": "no"}.get(left.lower(), left.lower())
            right = {"true": "yes", "false": "no"}.get(right.lower(), right.lower())
        assert left == right, (key, left, right)
    for verb, setting in (("serve", "ExecStart"), ("reload", "ExecReload")):
        nixos_executable, nixos_args = nixos[("Service", setting)].split(" ", 1)
        standalone_executable, standalone_args = standalone[("Service", setting)].split(" ", 1)
        assert nixos_executable == standalone_executable
        assert nixos_args == standalone_args
        assert nixos_args.startswith(verb + " ") and nixos_args.endswith(" %i")


def as_owner(command):
    return "su - alice -c " + shlex.quote("set -e; " + command)


with subtest("desktop sync without exports only prunes existing outputs"):
    machine.succeed(
        as_owner(
            'export XDG_DATA_HOME=$(mktemp -d); cd "$XDG_DATA_HOME"; '
            "mkdir -m 0555 applications; mkdir -p nook-sandbox/icons/check; "
            "touch nook-sandbox/icons/check/stale.png; "
            "nk sync-desktop-entries check; "
            "test ! -e applications/nook-sandbox; test ! -e nook-sandbox/icons/check"
        )
    )


def completion_session(socket, questions):
    """Ask each question over one connection to the completion socket, as the
    owner, and return the records with NUL shown as `|`. Each question waits
    for its whole record (it ends with an empty field), at most a minute,
    before the next is sent: a new question cancels a listing that has not
    finished, and end of file ends the session."""
    asked = " ".join(shlex.quote(question) for question in questions)
    return machine.succeed(
        as_owner(
            textwrap.dedent(f"""
                coproc guest {{ socat - UNIX-CONNECT:{socket}; }}
                for question in {asked}; do
                    printf '%s\\0' "$question" >&"${{guest[1]}}"
                    while IFS= read -r -d '' -t 60 field <&"${{guest[0]}}"; do
                        printf '%s|' "$field"
                        [ -n "$field" ] || continue 2
                    done
                    echo "no whole answer to $question within 60 s" >&2
                    exit 1
                done
            """)
        )
    )


def launcher(args):
    # Deliberately supply host X11 variables; only Wayland should be forwarded.
    return as_owner(
        "WAYLAND_DISPLAY=wayland-test DISPLAY=:77 XDG_CURRENT_DESKTOP=GNOME "
        "TERM=xterm-256color COLORTERM=truecolor "
        f"NIX_PATH={shlex.quote('nixpkgs=' + NIXPKGS_PATH)} "
        "NOOK_TEST_HOST_ENV=forwarded XAUTHORITY=/home/alice/host.xauth nk " + args
    )


def cli(args):
    return machine.succeed(launcher(args))


def inside(script, options=""):
    command = " -- bash -euc " + shlex.quote(textwrap.dedent(script))
    return cli("launch check " + options + command)


def screen(output, rows=24, columns=100):
    """Replay cursor moves and text so diffed redraws read as the screen, as
    tests/tui-smoke.py does: a redraw writes only the cells that changed."""
    grid = [[" "] * columns for _ in range(rows)]
    row = column = 0
    for match in re.finditer(
        r"\x1b\[([0-9;?]*)([A-Za-z])|\x1b[^\[]|([^\x1b])", output
    ):
        parameters, final, character = match.groups()
        if final == "H":
            values = [int(value or 1) for value in parameters.split(";")] + [1, 1]
            row, column = values[0] - 1, values[1] - 1
        elif final == "J" and parameters == "2":
            grid = [[" "] * columns for _ in range(rows)]
        elif character == "\n":
            row += 1
        elif character == "\r":
            column = 0
        elif character is not None and 0 <= row < rows and 0 <= column < columns:
            grid[row][column] = character
            column += 1
    return "\n".join("".join(line) for line in grid)


class Terminal:
    """A command in a 24x100 terminal, as the owner. Keys go in through a
    FIFO, so each step can wait for what the previous one put on screen."""

    def __init__(self, command, log, timeout=60):
        self.log = log
        self.keys = log + ".keys"
        machine.succeed(
            f"rm -f {log} {log}.rc {self.keys} {self.keys}.pid; "
            f"mkfifo -m 0644 {self.keys}; "
            # Hold the FIFO open: the end of one send is not the end of input.
            f"{{ sleep infinity > {self.keys} 2>/dev/null & echo $! > {self.keys}.pid; }}; "
            "{ "
            + as_owner(
                f"TERM=xterm-256color timeout {timeout} script --quiet --flush --return "
                "--command "
                + shlex.quote(f"stty rows 24 cols 100; {command}")
                + f" {log}"
            )
            + f" < {self.keys}; echo $? > {log}.rc; }} > /dev/null 2>&1 &"
        )

    def output(self):
        return base64.b64decode(
            machine.succeed(f"base64 -w0 {self.log} 2>/dev/null || true")
        )

    def screen(self):
        return screen(self.output().decode(errors="replace"))

    def wait(self, text, timeout=60):
        """Wait until the screen shows text."""
        deadline = time.monotonic() + timeout
        while text not in (shown := self.screen()):
            assert time.monotonic() < deadline, f"{text!r} not on screen:\n{shown}"
            time.sleep(0.1)

    def wait_output(self, data, timeout=60):
        """Wait until the output holds data, such as an escape sequence."""
        deadline = time.monotonic() + timeout
        while data not in self.output():
            assert time.monotonic() < deadline, f"{data!r} not in {self.log}"
            time.sleep(0.1)

    def send(self, keys):
        """Type keys, given as a printf format."""
        machine.succeed(f"printf {shlex.quote(keys)} > {self.keys}")

    def close(self):
        """Wait for the command to exit; return its exit status."""
        machine.wait_until_succeeds(
            f"test -s {self.log}.rc", timeout=timedelta(seconds=120)
        )
        machine.succeed(f"kill $(cat {self.keys}.pid)")
        return int(machine.succeed(f"cat {self.log}.rc"))


def boot_machine(unit):
    return "nook-" + machine.succeed(
        f"systemctl show {unit} -p InvocationID --value"
    ).strip()


with subtest("automatically allocated host UID becomes the guest UID"):
    machine.wait_for_unit("home-manager-bob.service")
    host_uid = int(machine.succeed("id -u bob").strip())
    host_gid = int(machine.succeed("id -g bob").strip())
    assert host_uid != 1000 and host_gid != 100
    machine.wait_for_unit(f"user@{host_uid}.service")
    command = "su - bob -c " + shlex.quote(
        f"nk launch dev -- sh -ec 'test $(id -u) = {host_uid}; test $(id -g) = 100; test \"$NIX_REMOTE\" = dummy://; echo owner-check > ~/owner-check'"
    )
    machine.succeed(command)
    # Nook records Home Manager's previous-generation link under the same
    # (custom) state home that Home Manager reads it from.
    machine.succeed(
        "test -L /home/bob/.sandbox/dev/instances/main/home/.state/home-manager/gcroots/current-home"
    )
    machine.succeed(
        "test ! -e /home/bob/.sandbox/dev/instances/main/home/.local/state/home-manager/gcroots/current-home"
    )
    machine.succeed(
        f"test $(stat -c %u /home/bob/.sandbox/dev/instances/main/home/owner-check) = {host_uid}"
    )
    machine.succeed(
        f"test $(stat -c %g /home/bob/.sandbox/dev/instances/main/home/owner-check) = {host_gid}"
    )
    for key, value in {
        "gtk-theme": "Adwaita-dark",
        "icon-theme": "Adwaita",
        "color-scheme": "prefer-dark",
    }.items():
        configured = machine.succeed(
            "su - bob -c "
            + shlex.quote(
                "nk launch dev --join -- dconf read /org/gnome/desktop/interface/" + key
            )
        ).strip()
        assert configured == repr(value), (key, configured)
    machine.succeed("systemctl stop sandbox-ubob-dev@main.service")


try:
    old_shared_storage = "/home/alice/.sandbox/check/home/SharedStorage"
    # Seed after boot: Nook's desktop-entry sync also invokes nk, so a boot
    # service would migrate the fixture before this test reached it.
    machine.succeed(
        "install -d -o alice -g users -m 0700 /home/alice/.sandbox/check/home"
    )
    machine.succeed(f"mkdir -p {old_shared_storage}")
    machine.succeed(
        f"{MOUNT} -t tmpfs -o mode=0750,uid=1000,gid=100 tmpfs {old_shared_storage}"
    )
    assert (
        machine.succeed(f"findmnt -n -o FSTYPE -T {old_shared_storage}").strip()
        == "tmpfs"
    )
    machine.succeed(
        as_owner(f"echo mounted-storage > {old_shared_storage}/host-marker")
    )
    machine.succeed(as_owner("mkdir -p ~/managed-host; echo host-home > ~/managed-host/marker"))
    # One nk invocation migrates *all* stopped configured profiles, not just
    # the profile subsequently launched.
    machine.succeed(
        as_owner("mkdir -p ~/.local/state/nook/direct/home; echo direct > ~/.local/state/nook/direct/home/marker")
    )
    machine.succeed(as_owner("nk list --format=json >/tmp/nook-preflight.json"))
    machine.succeed(
        "test ! -e /home/alice/.sandbox/check/home; "
        "test ! -e /home/alice/.local/state/nook/direct/home; "
        "test $(cat /home/alice/.local/state/nook/direct/instances/main/home/marker) = direct"
    )
    # Refusing a cold start must leave the service stopped.
    machine.fail(launcher("launch check --join -- true"))
    machine.fail("systemctl is-active --quiet sandbox-ualice-check@main.service")
    # Concurrent cold starts must finish activation once and join one machine.
    first = launcher("launch check -- readlink /proc/self/ns/pid")
    machine.succeed(
        f"{first} >/tmp/ns-a & first=$!; {first} >/tmp/ns-b & second=$!; "
        'wait "$first"; wait "$second"'
    )
    machine.succeed("cmp /tmp/ns-a /tmp/ns-b")
    shared_storage = "/home/alice/.sandbox/check/instances/main/home/SharedStorage"
    machine.succeed(
        "test -d /home/alice/.sandbox/check/instances/main/home; "
        f"test $(findmnt -n -o FSTYPE -T {shared_storage}) = tmpfs"
    )
    # A running instance must prevent a later invocation from moving a
    # top-level home, even if one appears after it started.
    machine.succeed(
        as_owner("mkdir -p ~/.sandbox/check/home; echo running > ~/.sandbox/check/home/marker")
    )
    machine.succeed(as_owner("nk list --format=json >/tmp/nook-while-running.json"))
    machine.succeed("test $(cat /home/alice/.sandbox/check/home/marker) = running")
    machine.succeed(as_owner("mv ~/.sandbox/check/home ~/.sandbox/check/old-home-test"))
    inside("true", "--join")
    inside("""
        grep -Fx host-home ~/ManagedHost/marker
        echo shared-volume > /volumes/profile/marker
        echo main-volume > /volumes/instance/marker
        test "$(ulimit -c)" = 0
        test "$(ulimit -l)" = 65536
    """)
    # Exercise the kernel limit too: 16 MiB exceeds systemd's common 8 MiB
    # default, but must be lockable under this profile's configured 64 MiB.
    inside(f"""
        {DESKTOP_PYTHON} - <<'PY'
        import ctypes
        import mmap

        size = 16 * 1024 * 1024
        memory = mmap.mmap(-1, size)
        address = ctypes.addressof(ctypes.c_char.from_buffer(memory))
        libc = ctypes.CDLL(None, use_errno=True)
        libc.mlock.argtypes = [ctypes.c_void_p, ctypes.c_size_t]
        libc.mlock.restype = ctypes.c_int
        if libc.mlock(address, size) != 0:
            raise OSError(ctypes.get_errno(), "mlock failed")
        PY
    """)
    assert (
        machine.succeed(
            "systemctl show sandbox-ualice-check@main.service -p LimitCORE --value"
        ).strip()
        == "0"
    )
    assert (
        machine.succeed(
            "systemctl show sandbox-ualice-check@main.service -p LimitMEMLOCK --value"
        ).strip()
        == "67108864"
    )
    assert inside("uname -n").strip() == "check-main"
    inside("getent hosts check-main")
    # Transient services receive concrete NixOS cursor search paths, including
    # the per-home directory used by Home Manager cursor themes.
    inside("""
        case "$XCURSOR_PATH" in "$HOME/.icons:$HOME/.local/share/icons:"*) ;; *) exit 1;; esac
        case ":$XCURSOR_PATH:" in *:/run/current-system/sw/share/icons:*) ;; *) exit 1;; esac
        case "$XCURSOR_PATH" in *'$HOME'*|*'${HOME}'*|*'$USER'*|*'${XDG_STATE_HOME}'*) exit 1;; esac
    """)
    # Activation and later application writes both use the guest's dconf service.
    assert (
        inside("dconf read /org/gnome/desktop/interface/gtk-theme").strip()
        == "'Adwaita-dark'"
    )
    inside("dconf write /org/gnome/desktop/interface/cursor-size 32")
    assert inside("dconf read /org/gnome/desktop/interface/cursor-size").strip() == "32"
    # The compatibility wrapper maps the backing home even when the shell's
    # logical current directory reaches it through a host symlink.
    project_directory = (
        "/home/alice/.sandbox/check/instances/main/home/Projects/project's %h/subdir"
    )
    machine.succeed(
        as_owner(
            "mkdir -p "
            + shlex.quote(project_directory)
            + "; ln -s ~/.sandbox/check/instances/main/home/Projects ~/Projects"
        )
    )
    for directory in [
        project_directory,
        "/home/alice/Projects/project's %h/subdir",
    ]:
        assert (
            machine.succeed(
                as_owner("cd " + shlex.quote(directory) + " && nk-check -c pwd")
            ).strip()
            == "/home/alice/Projects/project's %h/subdir"
        )
    assert (
        machine.succeed(as_owner("cd /tmp && nk-check -c pwd")).strip() == "/home/alice"
    )
    # A configured entry directory replaces the fallback to the guest home for
    # shells and commands. Only a host directory inside the backing home is
    # translated: from host /etc or /tmp, the setting (or the home) applies.
    def entered(host="/tmp"):
        cd = "cd " + shlex.quote(host) + " && "
        return (
            machine.succeed(as_owner(cd + "nk-check -c pwd")).strip(),
            machine.succeed(as_owner(cd + "nk launch check -- pwd")).strip(),
        )

    def changed(now, restore, instance="main"):
        name = "" if instance == "main" else " --name " + instance.removeprefix("n-")
        return (
            f"check/{instance} {now}\n"
            "To restore the previous entry directory, run:\n"
            f"  nk cwd check{name} {restore}\n"
        )

    for host in ["/etc", "/tmp"]:
        assert entered(host) == ("/home/alice", "/home/alice"), host
    assert cli("cwd check '~/example'") == changed("starts in ~/example", "--unset")
    assert cli("cwd check") == "~/example\n"
    # Not created yet: the guest warns and starts in the home.
    missing = machine.succeed(as_owner("cd /tmp && nk-check -c pwd 2>&1"))
    assert (
        "nook: cannot enter /home/alice/example; starting in /home/alice" in missing
    ), missing
    assert entered() == ("/home/alice", "/home/alice")
    inside("mkdir ~/example")
    for host in ["/etc", "/tmp"]:
        assert entered(host) == ("/home/alice/example", "/home/alice/example"), host
    assert entered(project_directory)[0] == "/home/alice/Projects/project's %h/subdir"
    # Any guest directory can be configured; it is the guest's /etc, entered
    # because it is configured, not because of the host directory.
    assert cli("cwd check /etc") == changed("starts in /etc", "-- '~/example'")
    for host in ["/etc", "/tmp"]:
        assert entered(host) == ("/etc", "/etc"), host
    assert entered(project_directory)[1] == "/home/alice/Projects/project's %h/subdir"

    # --cwd and --no-cwd apply to one entry. --cwd wins even from inside the
    # backing home, so --cwd '~' always starts in the home; --no-cwd only
    # ignores the saved value.
    def launched(host, options):
        cd = "cd " + shlex.quote(host) + " && "
        return machine.succeed(as_owner(cd + "nk launch check " + options + " -- pwd")).strip()

    assert launched("/tmp", "--cwd '~/example'") == "/home/alice/example"
    assert launched(project_directory, "--cwd /etc") == "/etc"
    assert launched(project_directory, "--cwd '~'") == "/home/alice"
    assert launched("/tmp", "--no-cwd") == "/home/alice"
    assert (
        launched(project_directory, "--no-cwd")
        == "/home/alice/Projects/project's %h/subdir"
    )
    refused = machine.fail(as_owner("cd /tmp && nk launch check --cwd '~root' -- pwd 2>&1"))
    assert "--cwd ~root: ~user paths are not supported" in refused, refused
    # A directory name that is valid on Linux but not UTF-8 (Latin-1 é)
    # cannot reach the guest over D-Bus: entry warns and uses the setting.
    latin1 = '"$(printf \'caf\\351\')"'
    machine.succeed(
        as_owner("mkdir -p ~/.sandbox/check/instances/main/home/Projects/" + latin1)
    )
    from_latin1 = machine.succeed(
        as_owner(
            "cd ~/.sandbox/check/instances/main/home/Projects/"
            + latin1
            + " && nk launch check -- pwd 2>&1"
        )
    )
    assert "not valid UTF-8" in from_latin1, from_latin1
    assert from_latin1.rstrip().splitlines()[-1] == "/etc", from_latin1
    machine.succeed(
        as_owner("rmdir ~/.sandbox/check/instances/main/home/Projects/" + latin1)
    )

    # Only the guest can tell whether a directory outside the home exists;
    # its entry script falls back to the home.
    assert cli("cwd check /nonexistent") == changed("starts in /nonexistent", "-- /etc")
    fallback = machine.succeed(as_owner("cd /tmp && nk-check -c pwd 2>&1"))
    assert "nook: cannot enter /nonexistent; starting in /home/alice" in fallback, (
        fallback
    )
    assert entered() == ("/home/alice", "/home/alice")
    # The variable that carries it never leaks into the entered command.
    assert inside('echo "${NOOK_ENTRY_DIRECTORY-unset}"').strip() == "unset"
    assert cli("cwd check --unset") == changed("starts in its home again", "-- /nonexistent")
    machine.succeed(as_owner("test ! -e ~/.sandbox/check/instances/main/entry-directory"))
    for host in ["/etc", "/tmp"]:
        assert entered(host) == ("/home/alice", "/home/alice"), host
    # A guest's own NOOK_ENTRY_DIRECTORY or entry_directory (the pinned
    # sandbox exports both as /etc from a NixOS module) must not override
    # where the helper starts an entry: not the home, not --cwd, not a
    # translated host directory.
    def pinned(host, options=""):
        cd = "cd " + shlex.quote(host) + " && "
        return machine.succeed(
            as_owner(cd + "nk launch pinned " + options + " -- pwd")
        ).strip()

    pinned("/tmp")
    pinned_project = "/home/alice/.local/state/nook/pinned/instances/main/home/project"
    machine.succeed(as_owner("mkdir -p " + shlex.quote(pinned_project)))
    cases = [
        ("/tmp", "--cwd '~'", "/home/alice"),
        ("/tmp", "--no-cwd", "/home/alice"),
        ("/tmp", "", "/home/alice"),
        ("/tmp", "--cwd /tmp", "/tmp"),
        (pinned_project, "--no-cwd", "/home/alice/project"),
        (pinned_project, "", "/home/alice/project"),
    ]
    started = {(host, options): pinned(host, options) for host, options, _ in cases}
    expected = {(host, options): directory for host, options, directory in cases}
    assert started == expected, started
    assert (
        cli('launch pinned -- bash -c \'echo "${NOOK_ENTRY_DIRECTORY-unset}"\'').strip()
        == "unset"
    )
    # The guest's entry_directory is its own and reaches the command as is.
    assert (
        cli('launch pinned -- bash -c \'echo "${entry_directory-unset}"\'').strip()
        == "/etc"
    )
    # pinned keeps directory completion off: no shared directory, no socket.
    cli("launch pinned -- test ! -e /run/host/directory-completion")
    cli("stop pinned")
    # check has it on. Nothing runs in the guest until the selector connects.
    inside("systemctl --user is-active --quiet sandbox-directory-completion.socket")
    assert (
        inside(
            "systemctl --user list-units --no-legend 'sandbox-directory-completion@*'"
        ).strip()
        == ""
    )
    # A connection is one session as the guest user. Questions end in NUL and
    # get one record each, in order; end of file ends the session. Only
    # directories are listed, and a missing directory has nothing to list.
    socket = "/run/user/1000/sandbox/check/main/directory-completion/socket"
    session = completion_session(socket, ["/etc", "relative", "/nonexistent"])
    assert session.startswith("0|") and "|nixos|" in session, session
    assert "|static|" in session and "|machine-id|" not in session, session
    assert session.endswith("||1|invalid question||0||"), session
    machine.succeed(f"test $(stat -c %U {socket}) = alice")
    # The session ended with the connection.
    no_sessions = "test -z \"$(systemctl --user list-units --no-legend 'sandbox-directory-completion@*')\""
    machine.wait_until_succeeds(
        launcher("launch check -- bash -c " + shlex.quote(no_sessions)), timeout=30
    )
    # The guest owns its completion directory, as it owns its home: what it
    # leaves there never stops the next start. A directory it made
    # unreadable stays, a link in place of its socket is removed (never what
    # it points to), and a directory named like the socket only breaks the
    # guest's own completion.
    machine.succeed(as_owner("echo keep > /run/user/1000/keep-me"))
    inside("""
        cd /run/host/directory-completion
        mkdir trap
        touch trap/x
        chmod 000 trap
        rm socket
        ln -s /run/user/1000/keep-me socket
    """)
    cli("stop check")
    inside("systemctl --user is-active --quiet sandbox-directory-completion.socket")
    session = completion_session(socket, ["/etc"])
    assert session.startswith("0|") and "|nixos|" in session, session
    machine.succeed(as_owner("grep -Fx keep /run/user/1000/keep-me"))
    inside("""
        cd /run/host/directory-completion
        rm socket
        mkdir socket
    """)
    cli("stop check")
    inside("""
        if systemctl --user is-active --quiet sandbox-directory-completion.socket; then
            echo "the guest's socket listens in place of its directory" >&2
            exit 1
        fi
        rmdir /run/host/directory-completion/socket
        systemctl --user restart sandbox-directory-completion.socket
    """)
    session = completion_session(socket, ["/etc"])
    assert session.startswith("0|") and "|nixos|" in session, session
    # Starting another instance must not reuse this one's machine identity.
    first_machine_id = inside("cat /etc/machine-id").strip()
    inside("""
        test $(stat -c %u ~/SharedStorage) = 1000
        test $(stat -c %g ~/SharedStorage) = 100
        grep -Fx mounted-storage ~/SharedStorage/host-marker
        echo guest-output > ~/SharedStorage/guest-marker
        mkdir -p ~/build ~/.cache/sccache
        touch ~/build/main-output ~/.cache/sccache/main-cache
    """)
    machine.succeed(as_owner(f"grep -Fx guest-output {shared_storage}/guest-marker"))
    machine.succeed(
        as_owner(
            "mkdir -p ~/.sandbox/check/instances/n-collision/home; "
            "echo 'keep my edit' > ~/.sandbox/check/instances/n-collision/home/activation-check"
        )
    )
    recovery_output = machine.succeed(
        launcher("launch check --instance n-collision -- true") + " 2>&1"
    )
    assert "Home Manager activation failed; continuing in recovery mode" in recovery_output
    # The detailed activation failure lives in the still-running guest journal.
    failure_log = machine.succeed(
        "journalctl -b -u sandbox-ualice-check@n-collision.service --no-pager"
    )
    assert "Home Manager activation failed" in failure_log
    collision = boot_machine("sandbox-ualice-check@n-collision.service")
    guest_log = machine.succeed(
        f"journalctl --machine={collision} -u home-manager-alice.service --no-pager"
    )
    assert "would be clobbered" in guest_log
    assert "activation timed out" not in failure_log
    machine.succeed("systemctl is-active --quiet sandbox-ualice-check@n-collision.service")
    machine.succeed("test -f /run/nook-ualice-check-n-collision/activation-failed")
    machine.succeed(
        as_owner(
            "grep -Fx 'keep my edit' ~/.sandbox/check/instances/n-collision/home/activation-check"
        )
    )
    cli("stop check --instance n-collision")
    inside("grep -Fx nested-bind-works ~/Inbox/child/shared.txt")
    machine.succeed(
        "test $(stat -c %u /home/alice/.sandbox/check/instances/main/home/Inbox) = 1000; "
        "test $(stat -c %u /home/alice/inbox-source/child) = 1000; "
        "test $(stat -c %u /home/alice/inbox-source/child/shared.txt) = 1000"
    )
    # The guest manages its own /etc/hosts rather than inheriting the host's.
    # Verify the override reaches a listener on this instance's loopback.
    machine.fail("grep -w project.test /etc/hosts")
    inside("""
        getent ahostsv4 project.test | grep -F 127.0.0.1
        python3 - <<'PY'
        from http.server import BaseHTTPRequestHandler, HTTPServer
        from threading import Thread
        from urllib.request import ProxyHandler, build_opener

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"guest loopback works")

        with HTTPServer(("127.0.0.1", 18763), Handler) as server:
            thread = Thread(target=server.serve_forever)
            thread.start()
            try:
                opener = build_opener(ProxyHandler({}))
                with opener.open("http://project.test:18763", timeout=5) as response:
                    assert response.read() == b"guest loopback works"
            finally:
                server.shutdown()
                thread.join()
        PY
    """)
    machine.succeed(
        "test -L /run/nook-ualice-check-main/profile-root; test $(readlink -f /run/nook-ualice-check-main/profile-root) = $(readlink -f /etc/sandbox/profiles/ualice/check)"
    )
    machine.succeed(
        "install -d -m700 -o alice -g users /home/alice/host-files /home/alice/host-files/directory"
    )
    machine.succeed(
        as_owner(
            "printf 'host selection 日本語\\n' > /home/alice/host-files/日本語.txt; printf 'selected directory\\n' > /home/alice/host-files/directory/child.txt"
        )
    )
    machine.succeed(
        as_owner("printf 'host temporary file\\n' > /tmp/portal-outside-home.txt")
    )
    inside("test ! -e ~/host-files/日本語.txt; test ! -e ~/host-files/directory")
    portal_result = inside(f"python3 {PORTAL_CLIENT}")
    assert "PipeWire FD passed" in portal_result
    assert "GTK host file dialog passed" in portal_result
    selected_document = next(
        line.removeprefix("PORTAL_OPENED_PATH=")
        for line in portal_result.splitlines()
        if line.startswith("PORTAL_OPENED_PATH=")
    )
    machine.succeed(
        as_owner(
            "grep -Fx 'saved through portal' /home/alice/host-files/保存.txt; grep -Fx 'updated through portal' /home/alice/host-files/日本語.txt"
        )
    )
    machine.succeed(
        as_owner(
            "grep -Fx eu.ambiso.sandbox.profile_check.main /home/alice/portal-appids"
        )
    )
    assert "/run/user/1000/doc/" in inside("timeout 20 sandbox-qt-portal-check")
    inside(
        "notify-send 'Sandbox notification'; xdg-open https://example.invalid/xdg-open-test"
    )
    machine.wait_until_succeeds(
        as_owner(
            "grep -Fx 'Sandbox notification' ~/portal-notifications; grep -Fx https://example.invalid/portal-test ~/portal-uris; grep -Fx https://example.invalid/xdg-open-test ~/portal-uris"
        )
    )
    inside(
        "fc-match 'sans-serif:lang=ja:charset=65e5' | grep 'Noto Sans CJK JP'; grep -F 'search sandbox.test' /etc/resolv.conf; getent ahostsv4 search-check | grep -F 192.0.2.73; command -v xdg-open ps gio"
    )
    assert inside("date +%Z").strip() == machine.succeed("date +%Z").strip()
    inside("test -L /etc/localtime; readlink /etc/localtime | grep -F Europe/Berlin")
    machine.succeed("mknod -m666 /dev/sandbox-hotplug-test c 1 3")
    machine.wait_until_succeeds(
        launcher("launch check -- bash -ec 'echo hotplug >/dev/sandbox-hotplug-test'")
    )
    machine.succeed("chmod 000 /dev/sandbox-hotplug-test")
    machine.wait_until_succeeds(
        launcher("launch check -- bash -ec 'test ! -e /dev/sandbox-hotplug-test'")
    )
    machine.succeed("chmod 666 /dev/sandbox-hotplug-test")
    machine.wait_until_succeeds(
        launcher("launch check -- bash -ec 'echo hotplug >/dev/sandbox-hotplug-test'")
    )
    machine.succeed("rm /dev/sandbox-hotplug-test")
    machine.wait_until_succeeds(
        launcher("launch check -- bash -ec 'test ! -e /dev/sandbox-hotplug-test'")
    )
    machine.succeed(
        as_owner(
            'TERM_PROGRAM=sandbox-test LC_TIME=ja_JP.UTF-8 sandbox launch check -- bash -ec \'test "${TERM_PROGRAM-unset}" = unset; test "${LC_TIME-unset}" = unset\''
        )
    )
    # Both protocols are bound on the host. The guest must have an independent
    # port space, rather than pasta binding forwarding sockets on its loopback.
    inside("""
        python3 - <<'PY'
        import socket

        try:
            with socket.create_connection(("127.0.0.1", 18761), timeout=1):
                raise AssertionError("host listener was mirrored into guest loopback")
        except ConnectionRefusedError:
            pass

        for family, address in [(socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::1")]:
            with socket.socket(family, socket.SOCK_STREAM) as tcp:
                tcp.bind((address, 18761))
                tcp.listen()
            with socket.socket(family, socket.SOCK_DGRAM) as udp:
                udp.bind((address, 18761))
        PY
    """)
    machine.succeed(
        "curl --fail --max-time 5 http://127.0.0.1:18761 | grep 'host loopback works'"
    )
    # The other pasta forwarding direction is disabled too: a listener opened
    # by an untrusted guest process must not silently become a host listener.
    inside(
        "systemd-run --user --unit=sandbox-network-listener "
        "python3 -m http.server 18762 --bind 0.0.0.0"
    )
    inside(
        "python3 -c 'import socket; socket.create_connection((\"127.0.0.1\", 18762), timeout=2).close()'"
    )
    # Pasta discovers listeners periodically. Give the insecure automatic
    # publication behavior enough time to appear before checking the host.
    machine.succeed("sleep 2")
    machine.fail("curl --fail --max-time 2 http://127.0.0.1:18762")
    inside("systemctl --user stop sandbox-network-listener.service")
    machine.succeed(
        as_owner(
            "nix --extra-experimental-features nix-command store info --json "
            "| grep -Eq '\"trusted\"[[:space:]]*:[[:space:]]*true'"
        )
    )
    inside(
        "nix store info --json | grep -Eq '\"trusted\"[[:space:]]*:[[:space:]]*false'"
    )
    inside(
        f'result=$(timeout 30 nix build --option substitute false --no-link --print-out-paths --file {NIX_BUILD_CHECK}); grep daemon-proxy-works "$result"'
    )
    inside("perf stat -e task-clock -- true")
    inside(
        f'drv=$(nix-instantiate {NIX_BUILD_CHECK}); nix-log "$drv" | grep -F daemon-proxy-build-log'
    )
    # Application profiles can use the filtered host bus directly, whereas
    # dev uses the private bus and bridge exercised above. Verify both paths.
    assert "direct host portal file grant passed" in cli(
        f"launch direct -- python3 {PORTAL_CLIENT} --open-only"
    )
    machine.succeed(
        as_owner("grep -Fx eu.ambiso.sandbox.profile_direct.main ~/portal-appids")
    )
    cli("stop direct")
    for profile in ("guest", "guestbus", "ask", "askbus"):
        cli(
            f"launch {profile} -- timeout 60 python3 {GUEST_CLIENT} {profile} {PORTAL_CLIENT}"
        )
        cli(f"stop {profile}")
    for profile, daemon in (("links", "dbus-broker-lau"), ("linksbus", "dbus-daemon")):
        links = "https://example.invalid/a?b=1&c=%20#d", "mailto:token@example.invalid?subject=x"
        opened = cli(
            f"launch {profile} -- bash -euc "
            + shlex.quote(f"""
                count() {{ for _ in $(seq 200); do [ "$(wc -l < "$1")" -ge "$2" ] && return; sleep 0.1; done; exit 1; }}
                touch ~/links ~/loops
                xdg-open '{links[0]}' >&2
                count ~/links 1
                gdbus call --session --dest org.freedesktop.portal.Desktop \
                    --object-path /org/freedesktop/portal/desktop \
                    --method org.freedesktop.portal.OpenURI.OpenURI \
                    "" '{links[1]}' "{{'activation_token': <'test-token'>}}" >&2
                count ~/links 2
                cat ~/links
                # The applications run in scopes of their own.
                systemctl --user restart sandbox-portals.service
                for pid in $(pgrep -f "^sleep infinity"); do
                    grep -E '/app[.]slice/.*[.]scope$' "/proc/$pid/cgroup" | wc -l
                done
                xdg-open hostonly:{profile} >&2
                xdg-open broken:{profile} >&2
                xdg-open loop:{profile} >&2
                count ~/loops 10
                # D-Bus applications get their link, whichever bus starts them.
                cat "/proc/$(systemctl --user show -P MainPID dbus.service)/comm"
                touch ~/dbus-links
                xdg-open slow:{profile} >&2
                count ~/dbus-links 1
                xdg-open failing:{profile} >&2
                guest-running >&2 &
                gdbus wait --session --timeout 30 org.example.Running
                xdg-open running:{profile} >&2
                count ~/dbus-links 2
                cat ~/dbus-links
            """)
        )
        bus = "unix:path=/run/user/1000/bus"
        assert opened.splitlines() == [
            f"{links[0]}|{bus}|unset",
            f"{links[1]}|{bus}|test-token",
            "1",
            "1",
            daemon,
            f"org.example.Slow|slow:{profile}",
            f"org.example.Running|running:{profile}",
        ], opened
        for scheme in ("hostonly", "broken", "loop", "failing"):
            machine.wait_until_succeeds(
                as_owner(f"grep -Fx {scheme}:{profile} ~/portal-uris"), timeout=60
            )
        broken, failing, *logged = sorted(
            cli(
                f"launch {profile} --join -- bash -ec 'wc -l < ~/loops; cat ~/.local/state/nook/portals.log'"
            ).splitlines()
        )
        assert broken.endswith(
            "/guest-broken.desktop: launch failed: exit status: 1, trying host"
        ), broken
        assert failing.endswith(
            "/org.example.Failing.desktop: launch failed: exit status: 1, trying host"
        ), failing
        assert logged == [
            "10",
            "loop link: the same link came back 10 times",
            "no guest application for hostonly links",
        ], logged
        cli(f"stop {profile}")
    asked = cli(
        "launch asklinks -- bash -euc "
        + shlex.quote("""
            asked=0
            for answer in host cancel guest; do
                asked=$((asked + 1))
                echo "$answer" > ~/answer
                xdg-open "https://example.invalid/ask-$answer" >&2
                until [ "$(wc -l < ~/prompts)" -ge "$asked" ]; do sleep 0.1; done
                sleep 1
            done
            until [ -e ~/links ]; do sleep 0.1; done
            cat ~/prompts
            cut -d '|' -f 1 ~/links
        """)
    )
    assert asked.splitlines() == [
        "asklinks|link|guest|https://example.invalid/ask-host|Guest browser",
        "asklinks|link|host|https://example.invalid/ask-cancel|Guest browser",
        "asklinks|link|host|https://example.invalid/ask-guest|Guest browser",
        "https://example.invalid/ask-guest",
    ], asked
    machine.wait_until_succeeds(
        as_owner("grep -Fx https://example.invalid/ask-host ~/portal-uris"), timeout=60
    )
    cli("stop asklinks")
    # The other links never reached the host.
    machine.fail(
        as_owner(
            "grep -E '^(slow|running):|example.invalid/(a[?]|ask-cancel|ask-guest)' ~/portal-uris"
        )
    )
    cli(
        "launch no-portals -- bash -ec 'test ! -e /run/host/portal-bus; test ! -e /run/host/doc; ! systemctl --user is-active --quiet sandbox-portals.service; ! dbus-send --session --print-reply --dest=org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.DBus.Peer.Ping'"
    )
    # Appearance follows the host without granting interactive portal access.
    assert "host dark theme active" in cli(
        "launch no-portals --join -- sandbox-qt-portal-check --appearance-only"
    )
    for address in ("/run/user/1000/bus", "/run/host/session-bus"):
        assert "u 1" in cli(
            f"launch no-portals --join -- busctl --address=unix:path={address} call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.Settings ReadOne ss org.freedesktop.appearance color-scheme"
        )
        cli(
            f"launch no-portals --join -- bash -ec '! busctl --address=unix:path={address} call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.FileChooser OpenFile ssa{{sv}} empty empty 0'"
        )
    watcher = launcher(
        f"launch no-portals --join -- env DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus python3 {APPEARANCE_CLIENT}"
    )
    machine.execute(f"{watcher} >/tmp/appearance-watcher.log 2>&1 &")
    machine.wait_until_succeeds(
        "grep -q 'appearance watcher ready' /tmp/appearance-watcher.log", timeout=30
    )
    machine.succeed(
        as_owner(
            "busctl --address=unix:path=/run/user/1000/bus call org.freedesktop.impl.portal.desktop.sandboxtest /org/freedesktop/portal/desktop org.example.SandboxTest SetColorScheme u 2"
        )
    )
    machine.wait_until_succeeds(
        "grep -q 'appearance change received' /tmp/appearance-watcher.log", timeout=30
    )
    machine.succeed(
        as_owner(
            "busctl --address=unix:path=/run/user/1000/bus call org.freedesktop.impl.portal.desktop.sandboxtest /org/freedesktop/portal/desktop org.example.SandboxTest SetColorScheme u 1"
        )
    )
    cli("stop no-portals")
    cli(
        "launch no-appearance -- bash -ec 'test ! -e /run/host/appearance-bus; ! systemctl --user is-active --quiet sandbox-appearance.service; ! systemctl --system is-active --quiet sandbox-procfs.service; ! busctl --user call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.Settings ReadOne ss org.freedesktop.appearance color-scheme'"
    )
    cli("stop no-appearance")
    assert "activated" in inside("cat ~/activation-check")
    inside("test -L ~/orphan-check")
    assert inside("cat ~/module-arguments").strip() == "check alice"
    inside("systemctl --system is-active --quiet profile-module-check.service")
    machine.succeed(as_owner("test ! -x /run/nook-ualice-check-main/image"))
    machine.succeed("install -m600 /dev/null /home/alice/shared/host-root-secret")
    check_machine = boot_machine("sandbox-ualice-check@main.service")
    machine.succeed(
        f"systemd-run --machine={check_machine} --quiet --wait --pipe "
        f"--service-type=exec {COREUTILS}/bin/test ! -r /shared/host-root-secret"
    )
    # The guest user's Home Manager session variables (and PATH) stay out of
    # other accounts' login shells, notably guest root's.
    machine.succeed(
        f"systemd-run --machine={check_machine} --quiet --wait --pipe "
        "--service-type=exec /run/current-system/sw/bin/bash -lc "
        + shlex.quote(
            'test "$(id -u)" = 0; test -z "${NOOK_TEST_HOME_ENV:-}"; '
            'test -z "${DBUS_SESSION_BUS_ADDRESS:-}"; test -n "$NOOK_TEST_NIXOS_ENV"'
        )
    )
    machine.succeed("systemctl is-active --quiet sandbox-ualice-check@main.service")

    # Machined is socket-activated. Starting another sandbox after both units
    # were stopped must activate the socket first; starting the service directly
    # would make a later configuration switch fail to start its socket. The
    # daemon's lifetime must not own containers that are already running.
    invocation_before_machined_restart = machine.succeed(
        "systemctl show sandbox-ualice-check@main.service -p InvocationID --value"
    ).strip()
    machine.succeed("systemctl stop systemd-machined.socket systemd-machined.service")
    machine.succeed("systemctl is-active --quiet sandbox-ualice-check@main.service")
    cli("launch fallback -- true")
    machine.succeed("systemctl is-active --quiet systemd-machined.socket")
    machine.succeed("systemctl is-active --quiet systemd-machined.service")
    cli("stop fallback")
    assert (
        machine.succeed(
            "systemctl show sandbox-ualice-check@main.service -p InvocationID --value"
        ).strip()
        == invocation_before_machined_restart
    )
    inside("true", "--join")


    result = inside("""
        systemctl --user is-active --quiet postgres.service
        systemctl --user is-active --quiet session-environment-check.service
        test -e "$XDG_RUNTIME_DIR/nook-session-environment-ok"
        systemctl --user show-environment | grep -Fx NOOK_TEST_NIXOS_ENV=from-nixos
        systemctl --user show-environment | grep -Fx NOOK_TEST_HOME_ENV=from-home-manager
        for i in {1..100}; do
            pg_isready -q -h "$XDG_RUNTIME_DIR" && break
            sleep .1
        done
        psql -h "$XDG_RUNTIME_DIR" -d postgres -Atc 'SELECT 42'
    """)
    assert "42" in result
    # Commands reload the evaluated guest environment even if the long-lived
    # user manager no longer carries its initial values. Explicitly forwarded
    # host values then take precedence over static guest values.
    inside(
        "systemctl --user unset-environment "
        "NIXOS_OZONE_WL QT_QPA_PLATFORM MOZ_ENABLE_WAYLAND XDG_SESSION_TYPE "
        "NOOK_TEST_NIXOS_ENV NOOK_TEST_HOME_ENV"
    )
    inside("""
        touch ~/persistent
        echo shared > /shared/marker
        test ! -e /tmp/.X11-unix/X77
        test "$DISPLAY" = :0
        test -z "${XAUTHORITY:-}"
        test "$NIXOS_OZONE_WL" = 1
        test "$QT_QPA_PLATFORM" = wayland
        test "$XDG_SESSION_TYPE" = wayland
        test "$XDG_CURRENT_DESKTOP" = GNOME
        test "$TERM" = xterm-256color
        test "$COLORTERM" = truecolor
        test "$NOOK_TEST_HOST_ENV" = forwarded
        test "$NOOK_TEST_NIXOS_ENV" = from-nixos
        test "$NOOK_TEST_HOME_ENV" = from-home-manager
        case "$NIX_PATH" in nixpkgs=/nix/store/*-source) ;; *) exit 1 ;; esac
        test "$(nix eval --impure --raw --expr '(import <nixpkgs> {}).hello.pname')" = hello
        test "$MOZ_ENABLE_WAYLAND" = 1
        test "$NIX_REMOTE" = daemon
        test "$NIXPKGS_CONFIG" = /etc/nix/nixpkgs-config.nix
        test "$NIX_USER_PROFILE_DIR" = /nix/var/nix/profiles/per-user/alice
        test -n "$NIX_PROFILES"
        case $(command -v systemctl) in
          *sandbox-session-tools/bin/systemctl) ;;
          *) exit 1 ;;
        esac
        test "$SANDBOX_SHARED_MODULE" = applied
        test "$SANDBOX_PROFILE_IMPORT" = applied
        test -S /run/user/1000/bus
        test -w /dev/sandbox-test
        echo check >/dev/sandbox-test
        test ! -r /dev/kmsg
    """)
    # Interactive shell initialization must retain Nook's command wrappers and
    # the evaluated guest session values.
    inside("""
        bash -ic '
          case $(command -v systemctl) in
            *sandbox-session-tools/bin/systemctl) ;;
            *) exit 1 ;;
          esac
          test "$NOOK_TEST_NIXOS_ENV" = from-nixos
          test "$NOOK_TEST_HOME_ENV" = from-home-manager
          test "$NIX_REMOTE" = daemon
          test "$NIXPKGS_CONFIG" = /etc/nix/nixpkgs-config.nix
        '
    """)

    # Real listeners exist on the host under both X11 addressing forms. A
    # missing filesystem path alone would not prove abstract-socket isolation.
    isolation_check = """
import socket
for address in ["/tmp/.X11-unix/X77", chr(0) + "/tmp/.X11-unix/X77"]:
    with socket.socket(socket.AF_UNIX) as client:
        try:
            client.connect(address)
        except (FileNotFoundError, ConnectionRefusedError):
            pass
        else:
            raise RuntimeError("host X11 socket is reachable")
"""
    inside("python3 -c " + shlex.quote(isolation_check))

    # GNOME resolves the upstream desktop ID, not the wrapper executable's
    # name. Icon data must also be present in the host profile's search path.
    desktop = "/etc/profiles/per-user/alice/share/applications/org.example.SandboxCheck.desktop"
    machine.succeed(f"desktop-file-validate {desktop}")
    machine.succeed(f"grep -Fx 'Name=Sandbox Icon Check (sandbox)' {desktop}")
    machine.succeed(f"grep -Fx 'DBusActivatable=false' {desktop}")
    machine.fail(f"grep '^X-Flatpak=' {desktop}")
    machine.fail(
        "test -e /etc/profiles/per-user/alice/share/applications/check-gui.desktop"
    )
    machine.succeed(
        "test -f /etc/profiles/per-user/alice/share/icons/hicolor/scalable/apps/org.example.SandboxCheck.svg"
    )
    fallback_desktop = (
        "/etc/profiles/per-user/alice/share/applications/fallback-gui.desktop"
    )
    machine.succeed(f"desktop-file-validate {fallback_desktop}")
    machine.succeed(
        "test -L /home/alice/.local/share/applications/org.example.SandboxCheck.desktop; "
        "test -L /home/alice/.local/share/applications/fallback-gui.desktop; "
        "test ! -e /home/alice/.local/share/applications/no-portals.desktop"
    )
    # GNOME uses GIO's application discovery/search. A syntactically valid
    # desktop file alone does not prove it is visible or searchable.
    application_search = """
import gi
gi.require_version("Gio", "2.0")
from gi.repository import Gio
for desktop_id, query in [
    ("org.example.SandboxCheck.desktop", "Sandbox Icon Check"),
    ("fallback-gui.desktop", "fallback-gui"),
]:
    app = Gio.DesktopAppInfo.new(desktop_id)
    assert app is not None, desktop_id
    assert app.get_filename().startswith("/home/alice/.local/share/applications/"), app.get_filename()
    assert app.should_show(), desktop_id
    assert "nook-launchers/bin/" in app.get_executable(), app.get_executable()
    assert any(desktop_id in group for group in Gio.DesktopAppInfo.search(query)), query
"""
    machine.succeed(
        as_owner(
            f"XDG_CURRENT_DESKTOP=GNOME {DESKTOP_PYTHON} -c "
            + shlex.quote(application_search)
        )
    )
    # GUI launches are the generated wrappers: they exec the guest-resolved
    # desktop entry (gio against the running per-user profile) or the direct
    # per-user binary for profiles without desktop data.
    # These are the generated per-profile launch wrappers (what GNOME's
    # desktop entries exec), not nk subcommands.
    assert "fallback GUI started" in machine.succeed(as_owner("fallback-gui"))
    # Desktop launchers return once the application has started, through
    # D-Bus activation or by spawning its Exec line. Either way the
    # application must reach the compositor and keep running after the entry
    # command's unit is gone. D-Bus activation happens on the guest's bus even
    # where commands use the host's proxied bus; spawned applications keep
    # the caller's bus.
    guest_bus = "unix:path=/run/user/1000/bus"
    host_bus = "unix:path=/run/host/session-bus"
    # GLib reads "DBusActivatable=1" as true, so dbus-gui is activated too.
    # A file argument that looks like an option must not become one.
    for profile, application, bus in [
        ("check", "check-gui", guest_bus),
        ("plain-gui", "plain-gui -looks-like-an-option", host_bus),
        ("dbus-gui", "dbus-gui", guest_bus),
    ]:
        # A desktop session always provides its display; the first launch
        # starts the instance with it. The application inherits the launcher's
        # output, so do not wait for it to close.
        machine.succeed(
            as_owner(f"WAYLAND_DISPLAY=wayland-test {application} > /dev/null 2>&1")
        )
        application = application.split()[0]
        cli(
            f"launch {profile} -- bash -euc "
            + shlex.quote(
                f"""
                pid_file="$XDG_RUNTIME_DIR/{application}.pid"
                for _ in $(seq 50); do
                  test -s "$pid_file" && break
                  sleep 0.2
                done
                sleep 2
                kill -0 "$(cat "$pid_file")"
                test "$(cat "$XDG_RUNTIME_DIR/{application}.bus")" = {shlex.quote(bus)}
                kill "$(cat "$pid_file")"
                rm "$pid_file"
                """
            )
        )
    cli("stop plain-gui")
    cli("stop dbus-gui")

    with subtest("guest-created desktop entries become sanitized host launchers"):
        # The guest is untrusted: it tries to smuggle host-side behaviour through
        # its entries, to spoof the displayed name, and to make the host read host
        # files through symlinks.
        # A 1x1 RGBA PNG carrying a guest text chunk.
        png = (
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAAEnRFWHRDb21tZW50AGd1ZXN0LXRl"
            "eHRw9v+uAAAADUlEQVR4nGNgZGJmAQAAGQAL51pGpAAAAABJRU5ErkJggg=="
        )
        game = [
            "[Desktop Entry]",
            "Type=Application",
            "Name=Game\\nExec=/bin/sh\u202e",
            "Comment=Installed inside the sandbox",
            "Exec=exported-game",
            "Icon=org.example.Game",
            "Categories=Game;X-Evil;",
            "StartupWMClass=org.example.Game",
            "MimeType=x-scheme-handler/https;",
            "Actions=shell;",
            "[Desktop Action shell]",
            "Exec=/bin/sh",
        ]
        simple = lambda name, icon: [
            "[Desktop Entry]",
            "Type=Application",
            f"Name={name}",
            "Exec=exported-game",
            f"Icon={icon}",
        ]
        # Launchers such as Steam name their entries after the application.
        game_id = "Portal 2.desktop"
        steam_id = "Steam Game.desktop"
        files = {
            game_id: game,
            "org.example.Linked.desktop": simple("Linked", "org.example.Linked"),
            # Steam's shortcuts declare no window class; their games' is
            # steam_app_<id>.
            steam_id: [
                line if not line.startswith("Exec=") else "Exec=steam steam://rungameid/620"
                for line in simple("Steam Game", "x")
            ],
            # The host's own check launcher claims this class.
            "claimer.desktop": simple("Claimer", "x") + ["StartupWMClass=org.example.SandboxCheck"],
            "hidden.desktop": simple("Hidden", "x") + ["NoDisplay=true"],
            ".dotted.desktop": simple("Dotted", "x"),
        }
        script = [
            "applications=~/.local/share/applications",
            "icons=~/.local/share/icons/hicolor/64x64/apps",
            'mkdir -p "$applications" "$icons"',
            f'echo {png} | base64 -d > "$icons/org.example.Game.png"',
            'ln -s /etc/passwd "$icons/org.example.Linked.png"',
            "printf '%s\\n' " + " ".join(shlex.quote(line) for line in simple("Outside", "x"))
            + " > ~/outside.desktop",
            'ln -s ~/outside.desktop "$applications/leak.desktop"',
            'ln -s /etc/static/os-release "$applications/host.desktop"',
        ] + [
            "printf '%s\\n' "
            + " ".join(shlex.quote(line) for line in lines)
            + f" > \"$applications\"/{shlex.quote(name)}"
            for name, lines in files.items()
        ]

        def host_stem(profile, desktop_id):
            # Mirrors the host's naming: profile, "_", a readable part, and a
            # 64-bit FNV-1a hash of the guest's file name.
            digest = 0xCBF29CE484222325
            for byte in desktop_id.encode():
                digest = ((digest ^ byte) * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
            readable = ""
            for character in desktop_id.removesuffix(".desktop"):
                if (character.isascii() and character.isalnum()) or character == ".":
                    readable += character
                elif not readable.endswith("-"):
                    readable += "-"
            readable = readable.strip("-.") or "entry"
            return f"{profile}_{readable}-{digest:016x}"

        # At boot, Home Manager linked its user units after this lingering
        # user's manager had started; load and start the watch explicitly.
        user_systemctl = "XDG_RUNTIME_DIR=/run/user/$(id -u) systemctl --user"
        machine.succeed(as_owner(f"{user_systemctl} daemon-reload"))
        machine.succeed(as_owner(f"{user_systemctl} start nook-desktop-entries-exporter.path"))
        cli("launch exporter -- bash -euc " + shlex.quote("\n".join(script)))

        exported = "/home/alice/.local/share/applications/nook-sandbox"
        icons = "/home/alice/.local/share/nook-sandbox/icons/exporter"
        game_stem = host_stem("exporter", game_id)
        linked_stem = host_stem("exporter", "org.example.Linked.desktop")
        steam_stem = host_stem("exporter", steam_id)
        claimer_stem = host_stem("exporter", "claimer.desktop")
        game_entry = f"{exported}/{game_stem}.desktop"
        # The host path unit notices the guest's change and syncs.
        machine.wait_until_succeeds(as_owner(f"test -f {game_entry}"), timeout=60)
        machine.wait_until_succeeds(
            as_owner(f"test -f {exported}/{linked_stem}.desktop"), timeout=60
        )
        entry = machine.succeed(as_owner(f"cat {game_entry}"))
        lines = entry.splitlines()
        assert "Name=[exporter] Game Exec=/bin/sh" in lines, entry
        assert "Comment=Installed inside the sandbox" in lines, entry
        assert "Categories=Game;" in lines, entry
        assert "StartupWMClass=org.example.Game" in lines, entry
        assert f"Icon={icons}/{game_stem}.png" in lines, entry
        launch_command = (
            "/etc/profiles/per-user/alice/bin/nk launch-desktop exporter "
            f"--encoded-id {game_id.encode().hex()}"
        )
        exec_lines = [line for line in lines if line.startswith("Exec=")]
        assert exec_lines == [f"Exec={launch_command}"], entry
        for forbidden in ["MimeType", "Actions", "Desktop Action", "/bin/sh\n", "DBusActivatable"]:
            assert forbidden not in entry.replace("Name=[exporter] Game Exec=/bin/sh", ""), (
                forbidden,
                entry,
            )
        machine.succeed(as_owner(f"desktop-file-validate {game_entry}"))
        # The icon is a fresh encoding: a PNG, but none of the guest's bytes
        # beyond its pixels.
        icon = f"{icons}/{game_stem}.png"
        machine.succeed(as_owner(f"head -c 8 {icon} | od -An -tx1 | grep -Fq '89 50 4e 47 0d 0a 1a 0a'"))
        machine.fail(as_owner(f"grep -aq guest-text {icon}"))
        machine.fail(as_owner(f"echo {png} | base64 -d | cmp -s - {icon}"))
        # A symlinked icon is not followed; the launcher gets a generic icon.
        machine.succeed(
            as_owner(
                f"grep -Fx Icon=application-x-executable {exported}/{linked_stem}.desktop"
            )
        )
        machine.succeed(as_owner(f"test ! -e {icons}/{linked_stem}.png"))
        # Window classes let the desktop show the launcher's icon for its
        # windows, but never claim a host application's windows.
        for stem, window_class in [
            (linked_stem, "org.example.Linked"),
            (steam_stem, "steam_app_620"),
            (claimer_stem, "claimer"),
        ]:
            machine.wait_until_succeeds(
                as_owner(f"grep -Fx StartupWMClass={window_class} {exported}/{stem}.desktop"),
                timeout=60,
            )
        # Linked, hidden and dot entries are not exported.
        exported_files = machine.succeed(as_owner(f"ls -1 {exported}")).splitlines()
        assert sorted(exported_files) == sorted(
            f"{stem}.desktop" for stem in [game_stem, linked_stem, steam_stem, claimer_stem]
        ), exported_files
        # GNOME finds the launcher under a namespaced desktop ID.
        machine.succeed(
            as_owner(
                f"{DESKTOP_PYTHON} -c "
                + shlex.quote(
                    "import gi; gi.require_version('Gio', '2.0'); from gi.repository import Gio; "
                    f"assert Gio.DesktopAppInfo.new('nook-sandbox-{game_stem}.desktop')"
                )
            )
        )

        # The launcher's Exec runs the entry inside the sandbox.
        machine.succeed(
            as_owner(f"WAYLAND_DISPLAY=wayland-test {launch_command} > /dev/null 2>&1")
        )
        cli(
            "launch exporter -- bash -euc "
            + shlex.quote(
                """
                pid_file="$XDG_RUNTIME_DIR/exported-game.pid"
                for _ in $(seq 50); do
                  test -s "$pid_file" && break
                  sleep 0.2
                done
                sleep 2
                kill -0 "$(cat "$pid_file")"
                kill "$(cat "$pid_file")"
                """
            )
        )

        # Removing the guest entry removes its launcher and icon.
        cli(
            "launch exporter -- rm "
            + shlex.quote(f"/home/alice/.local/share/applications/{game_id}")
        )
        machine.wait_until_succeeds(as_owner(f"test ! -e {game_entry}"), timeout=60)
        machine.succeed(as_owner(f"test ! -e {icon}"))
        cli("stop exporter")
    cli("stop fallback")
    inside("test ! -e /.flatpak-info")

    # Exercise the actual TUI in a pseudo-terminal and quit without launching.
    tui = Terminal("nk", "/tmp/sandbox-tui.log", timeout=10)
    tui.wait("Nook")
    tui.send("q")
    assert tui.close() == 0

    # Create a named instance through the real TUI, then leave its shell. The
    # home and service must outlive the terminal, and remain selectable stopped.
    machine.succeed(
        "mkdir -p /tmp/sandbox-tui-profiles; "
        "ln -s /etc/sandbox/profiles/ualice/check /tmp/sandbox-tui-profiles/check"
    )
    tui = Terminal("nk --profiles /tmp/sandbox-tui-profiles", "/tmp/sandbox-tui-create.log")
    tui.wait("Nook")
    tui.send("nfrom-tui\\r")
    # nk clears its starting report right before it hands the terminal over.
    tui.wait_output(b"state=clear:id=nook/check/n-from-tui")
    tui.send("touch ~/tui-created; exit\\r")
    assert tui.close() == 0
    machine.succeed(
        "test -e /home/alice/.sandbox/check/instances/n-from-tui/home/tui-created"
    )
    assert "check\tn-from-tui\trunning" in cli("list")

    # With --stay, leaving the shell resets the terminal, says how it ended,
    # and Enter reopens the selector on the row just left. A search selects
    # n-from-tui the first time; the reopened selector has no search, so the
    # second Enter reaches n-from-tui only if the cursor is back on it. Ctrl+D
    # then quits with status 0. Each wait polls for a file the shell creates
    # last.
    from_tui_home = "/home/alice/.sandbox/check/instances/n-from-tui/home"

    def wait_for(name):
        return (
            "for stay_attempt in $(seq 1 200); do "
            f"test -e {from_tui_home}/{name} && break; sleep 0.1; done; sleep 1; "
        )

    machine.succeed(
        "(sleep 1; printf '/from-tui\\r'; sleep 1; printf '\\r'; sleep 2; "
        "printf 'printf \"\\\\033[31m\"; touch ~/stay-left; exit 3\\r'; "
        + wait_for("stay-left")
        + "printf '\\r'; sleep 1; printf '\\r'; sleep 2; "
        "printf 'touch ~/stay-again; exit\\r'; "
        + wait_for("stay-again")
        + "printf '\\004') | "
        + as_owner(
            "TERM=xterm-256color timeout 60 script --quiet --return --command "
            "'stty rows 24 cols 100; nk --stay --profiles /tmp/sandbox-tui-profiles' "
            "/tmp/sandbox-tui-stay.log"
        )
    )
    machine.succeed(f"test -e {from_tui_home}/stay-again")
    stay_log = machine.succeed("cat /tmp/sandbox-tui-stay.log")
    left = stay_log.index("Shell in check n-from-tui exited with status 3.")
    red = stay_log.rindex("\x1b[31m", 0, left)
    # script answers neither terminal query, so nk leaves the alternate
    # screen with 1049 after waiting.
    assert (
        "\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l"
        "\x1b[?2004l\x1b[?1l\x1b>\x1b(B\x1b[?1049$p\x1b[c\x1b[?1049l"
        in stay_log[red:left]
    ), stay_log[red:left]
    assert "Enter: back to Nook" in stay_log[left:]
    again = stay_log.index("Shell in check n-from-tui exited (status 0).", left)
    reopened = stay_log[left:again]
    assert "\x1b[?1049h" in reopened and "Nook" in reopened, "selector did not reopen"

    # NOOK_STAY, as the wrapper sets it for programs.nook.stay, gives way to
    # --no-stay: nk exits with the shell's status, without the exit screen.
    machine.succeed(
        "status=0; (sleep 1; printf '/from-tui\\r'; sleep 1; printf '\\r'; sleep 2; "
        "printf 'touch ~/stay-off; exit 4\\r'; "
        + wait_for("stay-off")
        + ") | "
        + as_owner(
            "TERM=xterm-256color NOOK_STAY=1 timeout 60 script --quiet --return "
            "--command 'stty rows 24 cols 100; "
            "nk --no-stay --profiles /tmp/sandbox-tui-profiles' "
            "/tmp/sandbox-tui-no-stay.log"
        )
        + " || status=$?; test $status = 4"
    )
    no_stay_log = machine.succeed("cat /tmp/sandbox-tui-no-stay.log")
    assert "back to Nook" not in no_stay_log
    machine.succeed(f"test -e {from_tui_home}/stay-off")

    # Tab in the entry-directory prompt completes a guest path by asking the
    # running guest: only /etc starts with "et" in the guest root.
    tui = Terminal(
        "nk --profiles /tmp/sandbox-tui-profiles", "/tmp/sandbox-tui-entry-directory.log"
    )
    tui.wait("Nook")
    tui.send("/from-tui\\rc")
    tui.wait("Entry directory · check/n-from-tui")
    # Ctrl+U clears the field; the input shows /etc/ once the guest answered.
    tui.send("\\025/et\\t")
    tui.wait("Directory: /etc/_")
    # Saving is synchronous: q reaches the selector after it.
    tui.send("\\rq")
    assert tui.close() == 0
    assert (
        machine.succeed(
            "cat /home/alice/.sandbox/check/instances/n-from-tui/entry-directory"
        )
        == "/etc/\n"
    )
    assert cli("cwd check --name from-tui --unset") == changed(
        "starts in its home again", "-- /etc/", "n-from-tui"
    )
    cli("stop check --name from-tui")
    assert "check\tn-from-tui\tstopped" in cli("list")
    inside("test -e ~/tui-created", "--name from-tui")
    machine.fail(launcher("delete check --name from-tui --yes"))
    machine.fail(
        as_owner(
            "/run/wrappers/bin/pkexec /etc/sandbox/helpers/ualice delete check n-from-tui "
            "$(readlink -f /etc/sandbox/profiles/ualice/check)"
        )
    )
    cli("stop check --name from-tui")
    machine.fail(launcher("delete check --name from-tui </dev/null"))
    # Nested rootless containers can leave directories owned by subordinate
    # host IDs. The authenticated root helper must remove those without ever
    # following links or mounts outside this instance.
    machine.succeed(
        "mkdir -p /home/alice/.sandbox/check/instances/n-from-tui/home/subuid/locked; "
        "touch /home/alice/.sandbox/check/instances/n-from-tui/home/subuid/locked/data; "
        "chown -R 200000:200000 /home/alice/.sandbox/check/instances/n-from-tui/home/subuid; "
        "chmod 0555 /home/alice/.sandbox/check/instances/n-from-tui/home/subuid/locked"
    )
    cli("delete check --name from-tui --yes")
    assert "check\tn-from-tui\t" not in cli("list")
    machine.succeed("test ! -e /home/alice/.sandbox/check/instances/n-from-tui")
    machine.succeed(f"grep -Fx guest-output {shared_storage}/guest-marker")

    # Program status (OSC 7501): nk reports while it starts an instance and
    # clears that once it runs.
    def status_reports(status_log):
        raw = base64.b64decode(machine.succeed(f"base64 -w0 {status_log}"))
        reports = []
        for body in re.findall(rb"\x1b\]7501;([^\x1b\x07]*)\x1b\\", raw):
            fields = dict(pair.split("=", 1) for pair in body.decode().split(":"))
            if "msg" in fields:
                fields["msg"] = base64.b64decode(fields["msg"]).decode()
            reports.append(fields)
        return reports

    def terminal_command(command, log, *, token=None):
        env = f"OSC7577_TOKEN={shlex.quote(token)} " if token else ""
        return (
            f"{env}TERM=xterm-256color timeout 120 script --quiet --flush --return --command "
            + shlex.quote(f"stty rows 24 cols 100; {command}")
            + f" {shlex.quote(log)}"
        )

    def in_terminal(keys, command, log, *, token=None):
        run = as_owner(terminal_command(command, log, token=token))
        return machine.execute(f"({keys}) | {run}")[0]

    def wait_in_log(log, text):
        return (
            f"for attempt in $(seq 1 600); do grep -aqF {shlex.quote(text)} {log} 2>/dev/null "
            "&& break; sleep 0.1; done"
        )

    # A guest program's own report reaches the terminal unchanged, after nk's,
    # and the command's exit status comes back.
    guest = r"printf '\033]7501;state=done:id=guest:app=probe\033\\'; exit 37"
    status_log = "/tmp/status-launch.log"
    assert (
        in_terminal(":", "nk launch status -- bash -c " + shlex.quote(guest), status_log)
        == 37
    )
    reports = status_reports(status_log)
    assert reports == [
        {
            "state": "working",
            "id": "nook/status/main",
            "app": "nook",
            "msg": "Starting status main",
        },
        {"state": "clear", "id": "nook/status/main"},
        {"state": "done", "id": "guest", "app": "probe"},
    ], reports

    # A failed entry leaves an error record behind.
    cli("stop status")
    status_log = "/tmp/status-error.log"
    assert in_terminal(":", "nk launch status --join", status_log) != 0
    assert status_reports(status_log) == [
        {
            "state": "error",
            "id": "nook/status/main",
            "app": "nook",
            "msg": "instance is not running; omit --join to start it",
        }
    ]

    # Program resume (OSC 7577): nk reports how to bring a session back,
    # signed with the terminal's token, and clears that when the user ends it.
    resume_token = "abcdefghijklmnopqrstuv"

    def resume_reports(resume_log):
        raw = base64.b64decode(machine.succeed(f"base64 -w0 {resume_log}"))
        reports = []
        for body in re.findall(rb"\x1b\]7577;([^\x1b\x07]*)\x1b\\", raw):
            body = body.decode()
            signed, mac = body.rsplit(":mac=", 1)
            assert mac == hashlib.sha256(f"{signed}:{resume_token}".encode()).hexdigest(), body
            fields = dict(pair.split("=", 1) for pair in signed.split(":"))
            if "argv" in fields:
                fields["argv"] = [
                    base64.b64decode(part).decode() for part in fields["argv"].split(",")
                ]
            reports.append(fields)
        return reports

    def resume_terminal(command, log, keys=":"):
        return in_terminal(keys, command, log, token=resume_token)

    # Commands and redirected input must not register an interactive shell.
    resume_log = "/tmp/resume-command.log"
    command = "nk launch resumable --cwd /etc -- bash -c 'pwd; echo resumed-$((6*7))'"
    assert resume_terminal(command, resume_log) == 0
    machine.succeed(f"grep -q resumed-42 {resume_log}")
    assert resume_reports(resume_log) == []

    resume_log = "/tmp/resume-stdin.log"
    assert resume_terminal("nk launch resumable < /dev/null", resume_log) == 0
    assert resume_reports(resume_log) == []

    # Replay the actual report and check both the guest directory and the
    # next report. Configured directories can fall back to home on either run.
    resume_base = ["nk", "resume", "-v1", "resumable", "main"]
    for case, command, directory, options in [
        ("home", "nk launch resumable", "/home/alice", []),
        ("cwd", "nk launch resumable --cwd /etc", "/etc", ["--prefer-cwd", "/etc"]),
        (
            "fallback",
            "nk launch resumable --cwd /nonexistent",
            "/home/alice",
            ["--prefer-cwd", "/nonexistent"],
        ),
        ("strict", "nk resume -v1 resumable main --cwd /etc", "/etc", ["--cwd", "/etc"]),
    ]:
        for phase in ["launch", "restore"]:
            resume_log = f"/tmp/resume-{case}-{phase}.log"
            marker = f"dir-{directory}-42"
            keys = (
                wait_in_log(resume_log, "]7577;")
                + "; printf 'echo dir-$PWD-$((6*7))\\r'; "
                + wait_in_log(resume_log, marker)
                + "; printf 'exit\\r'"
            )
            assert resume_terminal(command, resume_log, keys) == 0, (case, phase)
            machine.succeed(f"grep -qF {marker} {resume_log}")
            registered, cleared = resume_reports(resume_log)
            assert registered["argv"] == resume_base + options, registered
            assert cleared["clear"] == "1" and cleared["pid"] == registered["pid"]
            command = shlex.join(registered["argv"])

    # Wait until the guest actually responds before stopping it. Registration
    # alone happens before the entry helper has opened the shell.
    def stop_session(case, launch_args, stop_args):
        log = f"/tmp/resume-{case}.log"
        done = f"/tmp/resume-{case}.done"
        run = terminal_command(f"nk launch resumable {launch_args}", log, token=resume_token)
        keys = (
            wait_in_log(log, "]7577;")
            + "; printf 'echo ready-$((6*7))\\r'; "
            + f"while ! test -e {done}; do sleep 0.1; done"
        )
        machine.succeed(
            f"( ({keys}) | "
            + as_owner(f"{run} || true; touch {done}")
            + ") >/dev/null 2>&1 &"
        )
        machine.wait_until_succeeds(f"grep -aqF ready-42 {log}")
        cli(f"stop resumable {stop_args}")
        machine.wait_until_succeeds(f"test -e {done}")
        return resume_reports(log)

    # Stopped main instances can come back. Stopped ephemeral ones cannot.
    [registered] = stop_session("stopped", "", "")
    assert registered["argv"] == resume_base, registered
    registered, cleared = stop_session("ephemeral", "--ephemeral", "--all")
    assert cleared["clear"] == "1" and cleared["pid"] == registered["pid"]
    assert registered["argv"][:4] == resume_base[:4], registered
    assert len(registered["argv"]) == 5 and registered["argv"][4].startswith("e-")

    def resume_fails(command, message):
        log = "/tmp/resume-failed.log"
        assert resume_terminal(command, log) != 0, command
        machine.succeed(f"grep -aqF -- {shlex.quote(message)} {log}")

    # Resume v1 only accepts shells, including when a directory is specified.
    resume_fails("nk resume -v1 resumable main --cwd /etc -- vim", "unexpected argument")
    # A saved directory that is gone fails instead of starting elsewhere.
    resume_fails(
        "nk resume -v1 resumable main --cwd /nonexistent",
        "cannot resume in /nonexistent",
    )
    # Only sandboxes with resume on, only versions this nk knows, and only the
    # v1 grammar.
    resume_fails(
        "nk resume -v1 check main",
        "resume is turned off for check (programs.nook.sandboxes.check.resume)",
    )
    resume_fails(
        "nk resume -v2 resumable main",
        "-v2 is not supported by this nk (supported: -v1)",
    )
    resume_fails("nk resume -v1 resumable main --cwd etc", "--cwd <DIR>")
    resume_fails(
        "nk resume -v1 resumable e-0123456789abcdef",
        "ephemeral instance e-0123456789abcdef no longer exists",
    )
    # Nor does a deleted named instance: launching it would make a new one.
    resume_fails(
        "nk resume -v1 resumable n-deleted",
        "named instance n-deleted no longer exists",
    )
    # Exercise an actual shell in a profile without resume.
    resume_log = "/tmp/resume-off.log"
    keys = wait_in_log(resume_log, "state=clear:id=nook/check/main") + "; printf 'exit\\r'"
    assert resume_terminal("nk launch check", resume_log, keys) == 0
    assert resume_reports(resume_log) == []

    # The token never reaches the guest.
    resume_log = "/tmp/resume-token.log"
    command = "nk launch resumable -- bash -c 'echo token=${OSC7577_TOKEN-unset}'"
    assert resume_terminal(command, resume_log) == 0
    machine.succeed(f"grep -q token=unset {resume_log}")
    cli("stop resumable")

    # A template's non-persistent main home must not make named homes temporary.
    cli("launch fallback --name project -- bash -ec 'touch ~/saved'")
    cli("stop fallback --name project")
    cli("launch fallback --name project -- bash -ec 'test -e ~/saved'")
    cli("stop fallback --name project")

    # Another user cannot start an owner's unit or use its privileged entry.
    machine.fail(
        "su - bob -c 'systemctl --no-ask-password start sandbox-ualice-check@n-foreign.service'"
    )

    # Named homes persist independently. Ephemeral homes are clean and are
    # deleted when stopped, while explicitly shared host mounts remain shared.
    inside(
        """
        test ! -e ~/persistent
        grep -Fx host-home ~/ManagedHost/marker
        grep -Fx shared-volume /volumes/profile/marker
        test ! -e /volumes/instance/marker
        echo named-volume > /volumes/instance/marker
        test ! -e ~/build/main-output
        test ! -e ~/.cache/sccache/main-cache
        mkdir -p ~/build ~/.cache/sccache
        touch ~/named ~/build/named-output ~/.cache/sccache/named-cache
    """,
        "--name review",
    )
    inside("test ! -e ~/build/named-output; test ! -e ~/.cache/sccache/named-cache")
    assert inside("uname -n", "--name review").strip() == "check-review"
    inside("getent hosts check-review", "--name review")
    assert (
        inside("cat /etc/machine-id", "--instance n-review").strip() != first_machine_id
    )
    inside("test ! -e " + shlex.quote(selected_document), "--instance n-review")
    cli("stop check --instance n-review")
    assert "check\tn-review\tstopped" in cli("list")
    inside(
        """
        test -e ~/named
        grep -Fx named-volume /volumes/instance/marker
        grep -Fx shared-volume /volumes/profile/marker
        test ! -e ~/persistent
        test -e ~/build/named-output
        test -e ~/.cache/sccache/named-cache
        test ! -e ~/build/main-output
        test ! -e ~/.cache/sccache/main-cache
    """,
        "--instance n-review",
    )
    cli("stop check --instance n-review")
    inside("grep -Fx main-volume /volumes/instance/marker")
    inside(
        "test ! -e ~/persistent; test -e /shared/marker; "
        "test ! -e ~/build/main-output; test ! -e ~/build/named-output; "
        "test ! -e ~/.cache/sccache/main-cache; test ! -e ~/.cache/sccache/named-cache; "
        "mkdir -p ~/build ~/.cache/sccache; "
        "test ! -e /volumes/instance/marker; "
        "echo ephemeral-volume > /volumes/instance/marker; "
        "grep -Fx shared-volume /volumes/profile/marker; "
        "touch ~/temporary ~/build/temporary-output ~/.cache/sccache/temporary-cache; test ! -e "
        + shlex.quote(selected_document),
        "--ephemeral",
    )
    inside(
        "test ! -e ~/build/temporary-output; test ! -e ~/.cache/sccache/temporary-cache"
    )
    ephemeral = next(
        line.split()[1]
        for line in cli("list").splitlines()
        if line.split()[1].startswith("e-")
    )
    assert inside("uname -n", "--instance " + ephemeral).strip() == "check-" + ephemeral
    # The selector never completes in an ephemeral instance (it has no saved
    # entry directory), so check's directory completion stays off there: no
    # shared directory on the host or in the guest, and no socket listening.
    machine.fail(
        "test -e /run/user/1000/sandbox/check/" + ephemeral + "/directory-completion"
    )
    inside(
        """
        test ! -e /run/host/directory-completion
        if systemctl --user is-active --quiet sandbox-directory-completion.socket; then
            echo "directory completion listens in an ephemeral instance" >&2
            exit 1
        fi
    """,
        "--instance " + ephemeral,
    )
    cli("stop check --instance " + ephemeral)
    machine.fail("test -e /run/nook-ualice-check-" + ephemeral)
    inside(
        """
        test ! -e ~/temporary
        test ! -e /volumes/instance/marker
        grep -Fx shared-volume /volumes/profile/marker
        test ! -e ~/persistent
        test ! -e ~/build/temporary-output
        test ! -e ~/.cache/sccache/temporary-cache
    """,
        "--instance " + ephemeral,
    )
    cli("stop check --instance " + ephemeral)

    # Stopping must halt PostgreSQL cleanly, including joined clients. A later
    # boot must reactivate the same persistent home and retain its UID mapping.
    sleeper = launcher("launch check -- bash -c 'touch ~/joiner-ready; exec sleep 300'")
    machine.execute(f"{sleeper} >/tmp/joiner-log 2>&1 & echo $! >/tmp/joiner-pid")
    machine.wait_until_succeeds(
        "test -e /home/alice/.sandbox/check/instances/main/home/joiner-ready"
    )
    inside("systemctl --user start stubborn-shutdown.service")
    stop_started = time.monotonic()
    cli("stop check")
    stop_elapsed = time.monotonic() - stop_started
    assert 9 < stop_elapsed < 20
    machine.succeed("! systemctl is-failed --quiet sandbox-ualice-check@main.service")
    machine.succeed(
        "test ! -e /home/alice/.sandbox/check/instances/main/home/pgdata/postmaster.pid"
    )
    inside("""
        test -e ~/persistent
        test ! -L ~/.ssh/config
        test $(stat -c %u ~/.ssh/config) = 1000
        ssh -G example.invalid | grep -Fx 'hostname example.invalid'
        systemctl --user is-active --quiet postgres.service
        test $(wc -l < /proc/self/uid_map) = 1
        test $(awk '{print $2}' /proc/self/uid_map) -gt 0
    """)
    inside("""
        wayland-info | grep wl_compositor
        xdpyinfo >/dev/null
    """)
    inside("""
        busctl --user status >/dev/null
        dbus-send --session --type=method_call --print-reply \
            --dest=org.freedesktop.DBus /org/freedesktop/DBus \
            org.freedesktop.DBus.GetId >/dev/null
    """)

    # Steam also creates nested namespaces through its Nixpkgs FHS wrapper.
    inside("sandbox-test-fhs -ec 'test -x /bin/bash; test -r /proc/self/status'")

    # A real image with nonzero file ownership exercises more than podman info:
    # import/chown, subordinate UID/GID mappings, and an enforced memory limit.
    inside(f"""
        case $(command -v podman) in
          *sandbox-session-tools/bin/podman) ;;
          *) exit 1 ;;
        esac
        rm -rf ~/.local/share/containers/tmp
        env -u TMPDIR podman info >/dev/null
        test -d ~/.local/share/containers/tmp
        test $(stat -c %a ~/.local/share/containers/tmp) = 700
        image=$(podman import --signature-policy {POLICY} {IMAGE} sandbox-uid-check)
        podman run --signature-policy {POLICY} --rm --network=none \
            --user=123:456 --memory=64m --pids-limit=32 \
            -v /nix/store:/nix/store:ro "$image" /bin/sh -ec '
                IFS= read -r limit < /sys/fs/cgroup/memory.max
                test "$limit" = 67108864
                test $({COREUTILS}/bin/stat -c %u /bin/sh) = 123
            '
        podman info --format '{{{{.Host.CgroupManager}}}}' | grep -x systemd
        podman unshare cat /proc/self/uid_map
    """)
    inside("timeout 5 pw-cli info 0; timeout 5 pactl info")

    # A compatible host switch reloads the guest in place. The supervisor process
    # stays intact while the pinned profile advances to the new generation.
    unit = "sandbox-ualice-check@main.service"
    invocation = machine.succeed(
        f"systemctl show {unit} -p InvocationID --value"
    ).strip()
    check_machine = f"nook-{invocation}"
    old_profile = machine.succeed(
        "readlink -f /run/nook-ualice-check-main/profile-root"
    ).strip()
    old_shell = next(
        line.split("\t", 2)[2]
        for line in machine.succeed(f"cat {old_profile}/profile").splitlines()
        if line.startswith("shell\t")
    )
    cli("launch fallback -- true")
    incompatible_unit = "sandbox-ualice-fallback@main.service"
    incompatible_invocation = machine.succeed(
        f"systemctl show {incompatible_unit} -p InvocationID --value"
    ).strip()
    incompatible_profile = machine.succeed(
        "readlink -f /run/nook-ualice-fallback-main/profile-root"
    ).strip()
    cli("launch no-portals -- true")
    cli("stop no-portals")
    machine.fail("systemctl is-active --quiet sandbox-ualice-no-portals@main.service")
    bridge_mode = """
        pid=$(systemctl --user show sandbox-portals.service -p MainPID --value)
        tr '\\0' '\\n' < "/proc/$pid/environ" | grep -x NOOK_GUEST_CHOOSER=1
    """
    inside(f"! ({bridge_mode})")
    # Host mode ignores the guest's own browser.
    inside("xdg-open https://example.invalid/before-switch; test ! -e ~/links")
    machine.wait_until_succeeds(
        as_owner("grep -Fx https://example.invalid/before-switch ~/portal-uris"), timeout=60
    )
    assert "\t" in machine.succeed(f"cat {old_profile}/profile").split("activation\t", 1)[1]
    assert "\t" in machine.succeed(f"cat {old_profile}/profile").split("system\t", 1)[1]
    machine.succeed(f"{UPDATED_SYSTEM}/bin/switch-to-configuration test", timeout=120)
    installed_profile = machine.succeed(
        "readlink -f /etc/sandbox/profiles/ualice/check"
    ).strip()
    assert (
        machine.succeed(f"systemctl show {unit} -p InvocationID --value").strip()
        == invocation
    )
    assert (
        machine.succeed("readlink -f /run/nook-ualice-check-main/profile-root").strip()
        == installed_profile
    )
    assert (
        machine.succeed(
            f"systemctl show {incompatible_unit} -p InvocationID --value"
        ).strip()
        == incompatible_invocation
    )
    assert (
        machine.succeed(
            "readlink -f /run/nook-ualice-fallback-main/profile-root"
        ).strip()
        == incompatible_profile
    )
    machine.succeed(
        f"journalctl -b -u {incompatible_unit} --no-pager | "
        "grep -F 'reload skipped for main: restart required: '"
    )
    cli("stop fallback")
    assert (
        machine.succeed(
            f"systemctl --machine={check_machine} is-active --quiet "
            "sandbox-ready.service"
        ).strip()
        == ""
    )
    new_system = next(
        line.split("\t", 2)[2]
        for line in machine.succeed(f"cat {installed_profile}/profile").splitlines()
        if line.startswith("system\t")
    )
    assert machine.succeed(
        f"systemd-run --machine={check_machine} --quiet --wait --pipe "
        "/run/current-system/sw/bin/readlink -f /run/current-system"
    ).strip() == new_system
    assert inside("printf '%s' \"$NOOK_TEST_REVISION\"").strip() == "updated"
    assert inside("cat ~/reload-version").strip() == "updated"
    # Changed file chooser and link modes reach the running portal bridge.
    inside(bridge_mode)
    inside("""
        xdg-open https://example.invalid/after-switch
        for _ in $(seq 200); do [ -e ~/links ] && break; sleep 0.1; done
        grep -F 'https://example.invalid/after-switch|' ~/links
    """)
    inside("test ! -e ~/orphan-check && test ! -L ~/orphan-check")
    assert inside("hello").strip() == "Hello, world!"
    new_shell = next(
        line.split("\t", 2)[2]
        for line in machine.succeed(f"cat {installed_profile}/profile").splitlines()
        if line.startswith("shell\t")
    )
    assert (
        cli("shell check -- -c " + shlex.quote("printf '%s' \"$0\"")).strip() == new_shell
    )
    assert (
        cli("shell check -- -c " + shlex.quote("printf '%s' \"$SHELL\"")).strip() == new_shell
    )

    # An explicit stop/start picks up the newly installed profile.
    cli("stop check")
    assert inside("printf '%s' \"$NOOK_TEST_REVISION\"").strip() == "updated"
    cli("stop check")
    machine.succeed(f"{BASE_SYSTEM}/bin/switch-to-configuration test", timeout=120)
except Exception:
    machine.execute("journalctl -b --no-pager -u sandbox-ualice-check@main.service")
    raise
