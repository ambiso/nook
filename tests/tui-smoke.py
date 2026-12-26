#!/usr/bin/env python3
"""Exercise the built selector in a PTY without starting any real services."""

import fcntl
import json
import os
import pwd
from pathlib import Path
import pty
import re
import secrets
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time


def owner_key():
    return "u" + "".join(
        chr(byte) if 97 <= byte <= 122 or 48 <= byte <= 57 else f"-{byte:02x}"
        for byte in pwd.getpwuid(os.getuid()).pw_name.encode()
    )


def screen(output, rows=24, columns=100):
    """Replay cursor moves and text so diffed redraws read as the screen."""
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


def select_instance(
    binary,
    profiles,
    environment,
    actions,
    output_log=None,
    arguments=(),
    columns=100,
):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, columns, 0, 0))
    output = bytearray()
    try:
        with subprocess.Popen(
            [str(binary), "--profiles", str(profiles), *arguments],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            env=environment,
        ) as process:
            try:
                for expected, keys in actions:
                    deadline = time.monotonic() + 10
                    while not (
                        expected in output.decode(errors="replace")
                        or expected in screen(output.decode(errors="replace"))
                    ):
                        if time.monotonic() >= deadline:
                            raise AssertionError(
                                f"TUI did not display {expected!r}: {output[-2048:].decode(errors='replace')!r}"
                            )
                        if select.select([master], [], [], 0.1)[0]:
                            output.extend(os.read(master, 65536))
                    os.write(master, keys)
                code = process.wait(timeout=10)
                # Keep what was drawn after the last keys, too.
                while select.select([master], [], [], 0)[0]:
                    try:
                        drained = os.read(master, 65536)
                    except OSError:
                        break
                    if not drained:
                        break
                    output.extend(drained)
            finally:
                if process.poll() is None:
                    process.kill()
            if output_log is not None:
                output_log.extend(output)
            return code
    finally:
        os.close(master)
        os.close(slave)


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="nook-tui-") as temporary:
        root = Path(temporary)
        profiles = root / "profiles"
        mock_bin = root / "bin"
        profiles.mkdir()
        mock_bin.mkdir()
        started = root / "started.json"
        stopped = root / "stopped.json"
        token = secrets.token_hex(3)
        names = [f"smoke-{token}-{suffix}" for suffix in ["a", "b"]]
        runtime = Path(f"/run/user/{os.getuid()}/sandbox")
        assert all(not (runtime / name).exists() for name in names)

        for name in names:
            profile = profiles / name
            profile.mkdir()
            state = root / name
            (state / "instances/n-saved/home").mkdir(parents=True)
            values = {
                "name": name,
                "identityVersion": 2,
                "username": pwd.getpwuid(os.getuid()).pw_name,
                "uid": 2345,
                "gid": 2346,
                "home": str(Path.home()),
                "state": state,
                "persistent": 1,
            }
            if name == names[0]:
                values["directoryCompletion"] = 1
            (profile / "profile").write_text(
                "".join(f"{key}\t{value}\n" for key, value in values.items())
            )
            for filename in [
                "mounts",
                "environment",
                "session-rules",
                "system-rules",
                "pasta",
            ]:
                (profile / filename).write_text("")

        # List stopped instances normally, but fail start before the launcher
        # can invoke pkexec. This tests selection without touching host services.
        systemctl = mock_bin / "systemctl"
        systemctl.write_text(
            f"#!{sys.executable}\n"
            "import json, os, sys\n"
            "from pathlib import Path\n"
            # The selector starts instances with --no-ask-password.
            "sys.argv[1:] = [arg for arg in sys.argv[1:] if arg != '--no-ask-password']\n"
            "if sys.argv[1] == 'list-units':\n"
            "    active = os.environ.get('NOOK_SMOKE_STATE', 'inactive')\n"
            "    units = [{'unit': unit, 'active': active} for unit in json.loads(os.environ['NOOK_SMOKE_UNITS'])]\n"
            "    log = Path(os.environ['NOOK_SMOKE_STOP_LOG'])\n"
            "    if os.environ.get('NOOK_SMOKE_STOP_TRANSITION') and log.exists():\n"
            "        unit = json.loads(log.read_text().splitlines()[0])[-1]\n"
            "        row = next(row for row in units if row['unit'] == unit)\n"
            "        samples = log.with_suffix('.samples')\n"
            "        count = int(samples.read_text()) if samples.exists() else 0\n"
            "        samples.write_text(str(count + 1))\n"
            "        if count == 0:\n"
            "            row['job'] = 'stop'\n"
            "        else:\n"
            "            row['active'] = 'deactivating' if count == 1 else 'inactive'\n"
            "    print(json.dumps(units))\n"
            "    sys.exit(0)\n"
            "if sys.argv[1] == 'is-active':\n"
            "    sys.exit(0 if os.environ.get('NOOK_SMOKE_STATE') == 'active' else 1)\n"
            "if sys.argv[1] == 'show':\n"
            "    print(os.environ.get('NOOK_SMOKE_STATE', 'inactive'))\n"
            "    sys.exit(1 if os.environ.get('NOOK_SMOKE_QUERY_FAIL') else 0)\n"
            "if sys.argv[1] == 'start':\n"
            "    Path(os.environ['NOOK_SMOKE_LOG']).write_text(json.dumps(sys.argv[2:]))\n"
            "if sys.argv[1] == 'stop':\n"
            "    with open(os.environ['NOOK_SMOKE_STOP_LOG'], 'a') as log:\n"
            "        log.write(json.dumps(sys.argv[2:]) + '\\n')\n"
            "sys.exit(0 if sys.argv[1] == 'stop' else 1)\n"
        )
        systemctl.chmod(0o700)
        environment = os.environ | {
            "TERM": "xterm-256color",
            "PATH": str(mock_bin) + os.pathsep + os.environ["PATH"],
            "NOOK_SMOKE_LOG": str(started),
            "NOOK_SMOKE_STOP_LOG": str(stopped),
            "NOOK_SMOKE_STATE": "inactive",
            "NOOK_SMOKE_UNITS": json.dumps(
                [
                    f"sandbox-{owner_key()}-{name}@{instance}.service"
                    for name in names
                    for instance in ("main", "n-saved")
                ]
            ),
        }
        # Test the default behavior and ANSI colors regardless of the host shell.
        environment.pop("NOOK_STAY", None)
        environment.pop("NO_COLOR", None)
        # Color replies share stdin with real keys. A leaked "c" opens the
        # directory prompt and "/" starts search. Only j and Enter should act.
        osc = "\x1b]11;?\x07"
        color = b"\x1b]11;rgb:1c1c/cccc/0000\x1b\\"
        cases = [
            ([("Nook", b" "), ("Enter/s: expand", b"\r\r")], names[0], "main"),
            ([("Nook", b" "), ("Enter/s: expand", b"\rj\r")], names[0], "n-saved"),
            ([(osc, b"j" + color + b"\r")], names[0], "n-saved"),
            ([("Nook", color + b"j\r")], names[0], "n-saved"),
            ([(osc, color[:3]), ("Nook", color[3:] + b"j\r")], names[0], "n-saved"),
            ([("Nook", b"n"), ("template:", b"project\r")], names[0], "n-project"),
            ([("Nook", b"j\r")], names[0], "n-saved"),
            (
                [("└─", f"/{names[0]} n-saved\r\r".encode())],
                names[0],
                "n-saved",
            ),
            ([("Nook", b"jjn"), ("template:", b"other\r")], names[1], "n-other"),
            ([("Nook", b"e")], names[0], r"e-[a-f0-9]{16}"),
        ]
        try:
            # --join must fail before creating runtime state or issuing a
            # start request, for both the main instance and a saved named one.
            for selection in [[], ["--name", "saved"]]:
                result = subprocess.run(
                    [
                        str(binary),
                        "--profiles",
                        str(profiles),
                        "launch",
                        names[0],
                        "--join",
                        *selection,
                        "--",
                        "true",
                    ],
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                assert result.returncode == 1, result.stderr
                assert "omit --join" in result.stderr, result.stderr
                assert not started.exists()
                assert not (runtime / names[0]).exists()
            missing = subprocess.run(
                [
                    str(binary),
                    "--profiles",
                    str(profiles),
                    "launch",
                    names[0],
                    "--",
                    "true",
                ],
                env=environment | {"NOOK_SMOKE_STATE": "not-found"},
                capture_output=True,
                text=True,
                timeout=10,
            )
            assert (
                missing.returncode == 1
                and "nook.nixosModules.default" in missing.stderr
            ), missing.stderr
            for actions, name, instance in cases:
                started.unlink(missing_ok=True)
                assert select_instance(binary, profiles, environment, actions) == 1
                unit = json.loads(started.read_text())[0]
                assert re.fullmatch(
                    rf"sandbox-{owner_key()}-{re.escape(name)}@{instance}\.service",
                    unit,
                ), unit
            assert select_instance(binary, profiles, environment, [("Nook", b"q")]) == 0
            # The key help must stay complete when it wraps on a narrow terminal.
            assert (
                select_instance(
                    binary, profiles, environment, [("q: quit", b"q")], columns=60
                )
                == 0
            )
            # With --stay, the fake systemctl's failed start shows on the exit
            # screen, after the terminal reset, in red. nk asks whether the
            # alternate screen is on (DECRQM, then DA1). Answered off, as tmux
            # does on the normal screen, nk doesn't leave it: tmux would restore
            # the cursor the selector saved. Enter reopens the selector, where q
            # quits; Ctrl+D quits from the exit screen. Both exit with status 0.
            # NOOK_STAY gives way to --no-stay, which exits with the launch's
            # status and no exit screen.
            query = "\x1b[?1049$p\x1b[c"
            # End the reply exactly at the query reader's byte limit. The last
            # read must still be parsed, even with earlier input in the queue.
            normal_screen = b"\x1b[?1049;2$y\x1b[?62;22c".rjust(256, b"x")
            stay_output = bytearray()
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [
                        ("Nook", b"\r"),
                        (query, normal_screen),
                        ("back to Nook", b"\rq"),
                    ],
                    stay_output,
                    ["--stay"],
                )
                == 0
            )
            stay_text = stay_output.decode(errors="replace")
            left = stay_text.index("Could not enter ")
            reset = "\x1b[0m\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[?1l\x1b>\x1b(B"
            assert re.search(
                re.escape(reset + query) + r"\r\n\x1b\[38;5;9mCould not enter ",
                stay_text,
            ), stay_text
            hint = stay_text.index("Enter: back to Nook", left)
            reopened = stay_text[hint + len("Enter: back to Nook") :]
            assert "\x1b[?1049h" in reopened and "Nook" in reopened, reopened
            # Groups stay collapsed on return. The child launched through search
            # is hidden, so its group is selected: Enter expands it, s stops main.
            fold_output = bytearray()
            stopped.unlink(missing_ok=True)
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [
                        ("Nook", b" "),
                        ("Enter/s: expand", f"/{names[1]} n-saved\r\r".encode()),
                        (query, normal_screen),
                        ("back to Nook", b"\r\rsq"),
                    ],
                    fold_output,
                    ["--stay"],
                )
                == 0
            )
            fold_text = fold_output.decode(errors="replace")
            reopened = fold_text[fold_text.rindex("\x1b[?1049h") :]
            assert all(f"▸ {name}" in reopened for name in names), reopened
            assert json.loads(started.read_text())[0].endswith("@n-saved.service")
            assert [json.loads(line) for line in stopped.read_text().splitlines()] == [
                ["--no-block", f"sandbox-{owner_key()}-{names[1]}@main.service"]
            ]
            stopped.unlink()
            # Answered with DA1 only, as zellij does, nk leaves the alternate
            # screen with 1049, which zellij needs after a crashed program.
            unknown_output = bytearray()
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment | {"NOOK_STAY": "1"},
                    [
                        ("Nook", b"\r"),
                        (query, b"\x1b[?62c"),
                        ("back to Nook", b"\x04"),
                    ],
                    unknown_output,
                )
                == 0
            )
            unknown_text = unknown_output.decode(errors="replace")
            assert re.search(
                re.escape(reset + query + "\x1b[?1049l")
                + r"\r\n\x1b\[38;5;9mCould not enter ",
                unknown_text,
            ), unknown_text
            no_stay_output = bytearray()
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment | {"NOOK_STAY": "1"},
                    [("Nook", b"\r")],
                    no_stay_output,
                    ["--no-stay"],
                )
                == 1
            )
            assert "back to Nook" not in no_stay_output.decode(errors="replace")
            # A match should be underlined, and Backspace on an empty search
            # should make the next q quit instead of inserting it in the query.
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [("└─", b"/sav"), ("\x1b[4m", b"\x7f\x7f\x7f\x7fq")],
                )
                == 0
            )
            indicator_output = bytearray()
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment | {"NOOK_SMOKE_STATE": "active"},
                    [("Nook", b"q")],
                    indicator_output,
                )
                == 0
            )
            assert "●" in indicator_output.decode(errors="replace"), indicator_output
            stopped.unlink(missing_ok=True)
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment
                    | {"NOOK_SMOKE_STATE": "active", "NOOK_SMOKE_STOP_TRANSITION": "1"},
                    [("Nook", b"s"), ("stopping…", b""), ("○ stopped", b"q")],
                )
                == 0
            )
            stop_arguments = json.loads(stopped.read_text())
            assert stop_arguments[0] == "--no-block", stop_arguments
            assert re.fullmatch(
                rf"sandbox-{owner_key()}-{re.escape(names[0])}@main\.service",
                stop_arguments[1],
            ), stop_arguments
            stopped.unlink()
            # On a collapsed group the first s only expands it. The next one
            # stops the selected instance, here the child.
            stopped.with_suffix(".samples").unlink()
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment
                    | {"NOOK_SMOKE_STATE": "active", "NOOK_SMOKE_STOP_TRANSITION": "1"},
                    [
                        ("Nook", b" "),
                        ("Enter/s: expand", b"sjs"),
                        ("stopping…", b"q"),
                    ],
                )
                == 0
            )
            assert [json.loads(line) for line in stopped.read_text().splitlines()] == [
                ["--no-block", f"sandbox-{owner_key()}-{names[0]}@n-saved.service"]
            ]
            stopped.unlink()
            result = subprocess.run(
                [
                    str(binary),
                    "--profiles",
                    str(profiles),
                    "stop",
                    "--all",
                ],
                env=environment | {"NOOK_SMOKE_STATE": "active"},
                capture_output=True,
                text=True,
                timeout=10,
            )
            assert result.returncode == 0, result.stderr
            assert "Stopped " in result.stdout, (result.stdout, result.stderr)
            units = [json.loads(line)[0] for line in stopped.read_text().splitlines()]
            assert len(units) == 4, units
            assert all(
                unit
                == f"sandbox-{owner_key()}-{names[int(index / 2)]}@{instance}.service"
                for index, (unit, instance) in enumerate(
                    zip(units, ["main", "n-saved", "main", "n-saved"])
                )
            ), units

            stopped.unlink()
            result = subprocess.run(
                [
                    str(binary),
                    "--profiles",
                    str(profiles),
                    "stop",
                    names[0],
                    "--all",
                ],
                env=environment | {"NOOK_SMOKE_STATE": "active"},
                capture_output=True,
                text=True,
                timeout=10,
            )
            assert result.returncode == 0, result.stderr
            units = [json.loads(line)[0] for line in stopped.read_text().splitlines()]
            assert len(units) == 2, units
            assert all(
                unit == f"sandbox-{owner_key()}-{names[0]}@{instance}.service"
                for unit, instance in zip(units, ["main", "n-saved"])
            ), units

            # The entry-directory prompt starts at ~, previews both paths,
            # and saves invalid values as typed while warning about them.
            setting = root / names[0] / "instances/n-saved/entry-directory"
            backing = root / names[0] / "instances/n-saved/home"
            prompt_output = bytearray()
            started.unlink(missing_ok=True)
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [
                        ("Nook", b"jc"),
                        ("Directory: ~_", b""),
                        (f"guest: {Path.home()} ", b""),
                        (
                            f"host:  {backing} ",
                            b"\x15" + f"{backing}/nixos".encode(),
                        ),
                        # A pasted host path into the backing home: Tab uses it as ~/….
                        ("As a guest path: ~/nixos", b"\t"),
                        (f"guest: {Path.home()}/nixos ", b"\r"),
                        ("starts in ~/nixos", b"c"),
                        # Tab asks the guest, which a stopped instance cannot
                        # answer: the second Tab starts it, and this fake
                        # start fails.
                        ("Directory: ~/nixos_", b"\x15/etc/\t"),
                        (
                            "The instance is stopped. Tab again: start it and complete.",
                            b"",
                        ),
                        ("Tab: complete   Enter: save   Esc: cancel", b"\t"),
                        (
                            "Could not start the instance: sandbox startup failed",
                            b"nixos",
                        ),
                        ("only inside the guest", b""),
                        ("guest: /etc/nixos ", b"\r"),
                        ("starts in /etc/nixos", b"c\x15~root"),
                        ("~user paths are not supported", b"\r"),
                        ("it is ignored", b"q"),
                    ],
                    prompt_output,
                )
                == 0
            )
            assert "n-saved" in screen(prompt_output.decode(errors="replace"))
            assert json.loads(started.read_text())[0].endswith("@n-saved.service")
            assert setting.read_text() == "~root\n"

            # A failed completion leaves the prompt usable: Esc still cancels
            # without saving what was typed.
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [
                        ("Nook", b"jc"),
                        ("Directory: ~root_", b"\x15/etc/\t"),
                        ("The instance is stopped. Tab again", b"\x1b"),
                        ("Entry directory of", b"q"),
                    ],
                )
                == 0
            )
            assert setting.read_text() == "~root\n"

            def cwd(*arguments, check=True):
                result = subprocess.run(
                    [str(binary), "--profiles", str(profiles), "cwd", names[0], *arguments],
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=10,
                )
                assert (result.returncode == 0) == check, result.stderr
                return result

            def changed(now, restore):
                return (
                    f"{names[0]}/n-saved {now}\n"
                    "To restore the previous entry directory, run:\n"
                    f"  nk cwd {names[0]} --name saved {restore}\n"
                )

            assert cwd("--name", "saved").stdout == "~root\n"
            result = cwd("--name", "saved", "~/my dir")
            assert result.stdout == changed("starts in ~/my dir", "-- '~root'"), result.stdout
            assert "does not exist" not in result.stderr
            result = cwd("--name", "saved", "/etc")
            assert result.stdout == changed("starts in /etc", "-- '~/my dir'"), result.stdout
            # Any guest directory is a valid entry directory.
            assert result.stderr == "", result.stderr
            assert setting.read_text() == "/etc\n"
            result = cwd("--name", "saved", "~root")
            assert result.stdout == changed("starts in ~root", "-- /etc"), result.stdout
            assert "~user" in result.stderr, result.stderr
            assert cwd("--name", "saved", "--unset").stdout == changed(
                "starts in its home again", "-- '~root'"
            )
            assert not setting.exists()
            assert cwd("--name", "saved", "--unset").stdout == changed(
                "starts in its home again", "--unset"
            )
            # The printed restore command works when pasted back, `--` included.
            result = cwd("--name", "saved", "--", "-odd")
            assert result.stdout == changed("starts in -odd", "--unset"), result.stdout
            assert cwd("--name", "saved").stdout == "-odd\n"
            assert cwd("--name", "saved", "src").stdout == changed("starts in src", "-- -odd")
            assert "does not exist" in cwd("--name", "missing", "src", check=False).stderr
            assert "ephemeral" in cwd(
                "--instance", "e-0123456789abcdef", "src", check=False
            ).stderr
            listed = json.loads(
                subprocess.run(
                    [str(binary), "--profiles", str(profiles), "list", "--format=json"],
                    env=environment,
                    capture_output=True,
                    text=True,
                    timeout=10,
                    check=True,
                ).stdout
            )
            assert [
                row["entry_directory"]
                for row in listed
                if row["profile"] == names[0] and row["instance"] == "n-saved"
            ] == ["src"], listed
            cwd("--name", "saved", "--unset")

            stopped.unlink()
            saved = root / names[0] / "instances/n-saved"
            other = root / names[1] / "instances/n-saved"
            delete = [
                str(binary),
                "--profiles",
                str(profiles),
                "delete",
                names[0],
                "--name",
                "saved",
            ]
            # A script must explicitly opt into irreversible deletion.
            result = subprocess.run(
                delete, env=environment, capture_output=True, text=True
            )
            assert result.returncode == 1 and "confirmation" in result.stderr, (
                result.stderr
            )
            assert saved.is_dir()
            for extra in [
                {"NOOK_SMOKE_STATE": "active"},
                {"NOOK_SMOKE_STATE": "activating"},
                {"NOOK_SMOKE_QUERY_FAIL": "1"},
            ]:
                result = subprocess.run(
                    delete + ["--yes"],
                    env=environment | extra,
                    capture_output=True,
                    text=True,
                )
                assert result.returncode == 1, result.stderr
                assert saved.is_dir()

            # Cancelling the dialog keeps all data. The VM suite exercises
            # confirmed deletion with the real, registered host helper.
            (saved / "home/keep").write_text("saved data")
            assert (
                select_instance(
                    binary,
                    profiles,
                    environment,
                    [("Nook", b"jd"), ("instance?", b"\x19nq")],
                )
                == 0
            )
            assert (saved / "home/keep").read_text() == "saved data"
            assert other.is_dir()
        finally:
            for name in names:
                shutil.rmtree(runtime / name, ignore_errors=True)
        print(
            "CLI/TUI checks passed: --join, naming, tree search, stop, --stay, entry directories, deletion guards and cancellation"
        )


if __name__ == "__main__":
    main()
