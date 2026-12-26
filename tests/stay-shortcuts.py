"""Exercise the shells `nk --stay` opens, each in a real pseudo-terminal."""

import fcntl
import os
from pathlib import Path
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time

HINT = "(To quit Nook, press Ctrl+C again. Ctrl+D returns to the selector.)"
PROMPT = "READY> "
CTRL_C = b"\x03"
CTRL_D = b"\x04"
BACKSPACE = b"\x7f"
LEFT = b"\x1b[D"

CACHE = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)

STARTUP_FILES = {
    "bash": ".bashrc",
    "zsh": ".zshrc",
    "fish": ".config/fish/config.fish",
}
STARTUP = {
    "bash": f"PS1='{PROMPT}'\n",
    # Without the mark for output that lacks a newline.
    "zsh": f"PS1='{PROMPT}'\nunsetopt prompt_sp\n",
    "fish": f"set -g fish_greeting\nfunction fish_prompt; echo -n '{PROMPT}'; end\n",
}


# What the user's ~/.bashrc loads, by the path in $BLESH or $BASH_PREEXEC.
LIBRARIES = {"bash-blesh": "BLESH", "bash-preexec": "BASH_PREEXEC"}


class Session:
    """One shell opened by the stay entry, and what it asked for.

    `kind` is the shell, with the library it uses. `offers` says whether Ctrl+C
    offers to quit; without, every Ctrl+C is the shell's own.
    """

    def __init__(
        self,
        kind,
        command,
        startup="",
        files=(),
        environment=(),
        plain=False,
        load=None,
        offers=None,
    ):
        self.kind = kind
        self.offers = kind not in ("bash", "bash-preexec") if offers is None else offers
        # ble.sh ends with 0 for `exit` and Ctrl+D, whatever ran before.
        self.last_status = 0 if kind == "bash-blesh" else 1
        shell = kind.split("-")[0]
        if kind in LIBRARIES:
            library = os.environ[LIBRARIES[kind]]
            load = load or ". {library}\n"
            startup = load.format(library=library) + startup
        self.directory = tempfile.TemporaryDirectory(
            # Fish may still write completions in the background.
            ignore_cleanup_errors=True
        )
        root = Path(self.directory.name)
        self.home = root / "home"
        runtime = root / "runtime"
        runtime.mkdir()
        if kind == "bash-blesh":
            # Its tables for the terminal take seconds to generate.
            self.home.mkdir()
            (self.home / ".cache").symlink_to(CACHE.name)
            environment = {"LANG": "C.UTF-8", **dict(environment)}
        contents = {STARTUP_FILES[shell]: STARTUP[shell] + startup, **dict(files)}
        for name, text in contents.items():
            path = self.home / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text)
        # Nothing from the caller, whose own settings would change the shell.
        self.environment = {
            "HOME": str(self.home),
            "USER": "test",
            "PATH": os.environ["PATH"],
            "TERM": "xterm-256color",
            "XDG_RUNTIME_DIR": str(runtime),
            "INVOCATION_ID": "0123456789abcdef0123456789abcdef",
            **dict(environment),
        }
        self.command = command
        self.output = b""
        self.seen = 0
        self.requests, writer = os.pipe()
        self.pid, self.terminal = pty.fork()
        if self.pid == 0:
            # A background job of a script ignores SIGINT; a unit does not.
            signal.signal(signal.SIGINT, signal.SIG_DFL)
            if not plain:
                os.dup2(writer, 1)
            os.closerange(3, 256)
            os.chdir(self.home)
            os.execve(command, [command], self.environment)
        self.writer = writer
        fcntl.ioctl(
            self.terminal, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 100, 0, 0)
        )
        self.expect(PROMPT)

    def read(self, timeout):
        if not select.select([self.terminal], [], [], timeout)[0]:
            return False
        try:
            data = os.read(self.terminal, 65536)
        except OSError:
            return False
        self.output += data
        # Fish waits for this answer.
        if re.search(rb"\x1b\[0?c", data):
            os.write(self.terminal, b"\x1b[?62;22c")
        return True

    def text(self):
        """The output so far, without escape sequences."""
        text = self.output.decode(errors="replace")
        text = re.sub(r"\x1b\][^\x07\x1b]*(\x07|\x1b\\)", "", text)
        text = re.sub(r"\x1bP.*?\x1b\\", "", text)
        return re.sub(r"\x1b(\[[0-9;?<=>]*[A-Za-z]|[=>(][B0]?|.)", "", text)

    def expect(self, expected):
        """Wait until `expected` follows what was seen before."""
        deadline = time.monotonic() + 30
        while (found := self.text().find(expected, self.seen)) < 0:
            assert time.monotonic() < deadline, (self.kind, expected, self.text())
            self.read(0.1)
        self.settle()
        return found

    def settle(self):
        while self.read(0.3):
            pass
        self.seen = len(self.text())

    def send(self, keys, expected=None):
        before = self.seen
        os.write(self.terminal, keys)
        if expected is None:
            time.sleep(0.3)
            self.settle()
        else:
            self.expect(expected)
        return self.text()[before:]

    def run(self, line):
        return self.send(line.encode() + b"\r", PROMPT)

    def hint(self):
        """The first Ctrl+C at an empty prompt."""
        if self.offers:
            self.send(CTRL_C, HINT)
        else:
            self.cancel()

    def quit(self):
        """The second, which quits or, without the offer, leaves nothing."""
        if self.offers:
            assert self.leave(CTRL_C)[1] == "quit", self.kind
        else:
            self.cancel()
            self.run("true")
            assert self.leave(CTRL_D)[1] == "return", self.kind

    def cancel(self):
        """Ctrl+C that must not offer to quit."""
        shown = self.send(CTRL_C)
        assert HINT not in shown, (self.kind, shown)

    def leave(self, keys=b"", keep=(), report=True):
        """How the shell ended after `keys`, and its request."""
        if keys:
            os.write(self.terminal, keys)
        deadline = time.monotonic() + 30
        while True:
            pid, status = os.waitpid(self.pid, os.WNOHANG)
            if pid:
                break
            assert time.monotonic() < deadline, (self.kind, keys, self.text())
            self.read(0.05)
        while self.read(0):
            pass
        code = os.waitstatus_to_exitcode(status)
        ended = "exited" if code >= 0 else "killed"
        if report:
            subprocess.run(
                [self.command, "report"],
                env={
                    **self.environment,
                    "EXIT_CODE": ended,
                    "EXIT_STATUS": str(abs(code)),
                },
                stdout=self.writer,
                check=True,
            )
        os.close(self.writer)
        request = b""
        while data := os.read(self.requests, 1024):
            request += data
        os.close(self.requests)
        os.close(self.terminal)
        assert not list(Path(self.environment["XDG_RUNTIME_DIR"]).glob("nook-*"))
        self.kept = {name: (self.home / name).read_text() for name in keep}
        self.directory.cleanup()
        return code, request.decode()


def check_table(kind, start):
    """Every row of the shortcuts' table."""
    # Ctrl+D at an empty prompt, with and without the hint.
    session = start()
    ended = session.leave(CTRL_D)
    assert ended[1] == "return", (kind, ended, session.text())
    session = start()
    session.hint()
    assert session.leave(CTRL_D)[1] == "return"
    session = start()
    session.run("false")
    assert session.leave(CTRL_D)[1] == "return"

    # Ctrl+C twice at an empty prompt.
    session = start()
    session.hint()
    session.quit()

    # Any other input cancels the confirmation, also if it leaves no text.
    for keys in ([b"abc", BACKSPACE * 3], [LEFT], [b"\r"], [b"true\r"]):
        session = start()
        session.hint()
        for key in keys:
            session.send(key)
        session.hint()
        session.quit()

    # Ctrl+C on a typed line only cancels it, before and after the hint.
    session = start()
    session.send(b"echo cancelled")
    session.cancel()
    session.hint()
    session.send(b"echo cancelled")
    session.cancel()
    session.hint()
    session.send(b"echo kept", "echo kept")
    # Ctrl+D edits a line that is not empty.
    session.send(CTRL_D)
    session.send(b"\r", "kept")
    assert session.leave(CTRL_D)[1] == "return"

    # Ctrl+C interrupts a running command, and does not count. `env`, as ble.sh
    # has a function for sleep.
    session = start()
    os.write(session.terminal, b"echo start; env sleep 1000\r")
    session.expect("start\r\n")
    session.cancel()
    session.hint()
    os.write(session.terminal, b"echo start; env sleep 1000\r")
    session.expect("start\r\n")
    session.cancel()
    session.hint()
    session.quit()

    # An unfinished command is not an empty prompt, on none of its lines.
    session = start()
    session.send(b"echo 'a\r")
    session.cancel()
    session.hint()
    assert session.leave(CTRL_D)[1] == "return"

    # `exit` as typed at the prompt, without a status or with 0.
    assert start().leave(b"exit\r") == (0, "return")
    assert start().leave(b"exit 0\r") == (0, "return")
    assert start().leave(b"true; exit\r") == (0, "return")
    session = start()
    session.run("false")
    assert session.leave(b"exit\r") == (session.last_status, "return")
    session = start()
    session.run("false")
    assert session.leave(b"exit 0\r") == (0, "return")

    # Everything else keeps the exit screen.
    assert start().leave(b"exit 42\r") == (42, "")
    assert start().leave(b"exec sh -c 'exit 0'\r") == (0, "")
    session = start(files=[("script", "false\nexit\n"), ("script0", "exit 5\n")])
    session.run("true")
    if kind != "fish":  # whose `exit` in a sourced file only ends that file
        assert session.leave(b". ~/script\r") == (session.last_status, "")
    else:
        assert session.leave(b"exit 5\r") == (5, "")
    pid = "$fish_pid" if kind == "fish" else "$$"
    assert start().leave(f"kill -KILL {pid}\r".encode()) == (-signal.SIGKILL, "")
    # At the prompt, where only Ctrl+D would end the shell without a command.
    session = start()
    os.kill(session.pid, signal.SIGHUP)
    assert session.leave()[1] == "", kind


def state(session):
    """What a command run from the shell inherits."""
    session.run("env -0 > ~/environment; readlink /proc/self/fd/* > ~/files")
    environment = dict(
        item.split("=", 1)
        for item in (session.home / "environment").read_text().split("\0")
        if item
    )
    # Differs between any two sessions, or names the last command. ble.sh's own
    # state is exported under `set -a`.
    root = session.directory.name
    return {
        *(
            (name, value.replace(root, "ROOT"))
            for name, value in environment.items()
            if name != "_" and not name.lower().startswith(("ble_", "_ble_"))
        ),
        *(
            ("open file", re.sub(r"\d+", "N", name.replace(root, "ROOT")))
            for name in (session.home / "files").read_text().splitlines()
        ),
    }


def check_isolation(kind, shell, start, startup="", **options):
    """Commands and nested shells find nothing of the shortcuts."""
    session = start(startup, **options)
    plain = Session(kind, shell, startup, plain=True, **options)
    ours, theirs = state(session), state(plain)
    assert ours == theirs, (kind, startup, ours - theirs, theirs - ours)
    plain.leave(b"exit\r", report=False)

    # A nested shell reads the user's files, not Nook's.
    name = kind.split("-")[0]
    session.run(name)
    session.cancel()
    session.cancel()
    session.send(CTRL_D, PROMPT)
    session.run(f"{name} -c 'exit 0'")
    session.hint()
    session.quit()


def check_bash(start, shell, kind="bash"):
    """What holds for every Bash, with a library or without."""
    # The user's traps see what they see without Nook, and run once.
    traps = (
        "trap 'echo \"exit=$?\" >> ~/trap; false; echo more >> ~/trap' EXIT\n"
        "trap 'echo err >> ~/trap' ERR\n"
    )
    for keys, request in (
        (b"exit\r", "return"),
        (b"exit 42\r", ""),
        (CTRL_D, "return"),
    ):
        session = start(traps)
        plain = Session(kind, shell, traps, plain=True)
        for each in (session, plain):
            each.run("false")
        status, requested = session.leave(keys, keep=["trap"])
        assert requested == request, (kind, keys, session.kept)
        assert plain.leave(keys, keep=["trap"], report=False)[0] == status
        # The trap's own failure is not reported a second time.
        ours, theirs = (each.kept["trap"].splitlines() for each in (session, plain))
        assert [line for line in ours if line != "err"] == [
            line for line in theirs if line != "err"
        ], (kind, keys, ours, theirs)
        assert ours.count("err") <= theirs.count("err"), (kind, keys, ours, theirs)

    # Exported settings, as in many configurations, reach nested shells.
    check_isolation(
        kind,
        shell,
        start,
        "set -a\nexport PROMPT_COMMAND='history -a'\n",
    )

    # The first prompt has the status that ~/.bashrc left, or ble.sh's 0.
    session = start("(exit 7)\n")
    left = 0 if kind == "bash-blesh" else 7
    session.send(b"echo status=$?\r", f"status={left}")

    # `exit` by another name, and in a function.
    assert start("alias q=exit\n").leave(b"q\r") == (0, "return")
    assert start("q() { exit; }\n").leave(b"q\r")[1] == ""
    assert start().leave(b"if true; then exit; fi\r") == (0, "return")
    # A failure that ends the shell.
    # ble.sh does not attach under `set -u`.
    options = "" if kind == "bash-blesh" else "set -u\n"
    assert start(options).leave(b"set -e; false\r") == (1, "")

    # A limit on Ctrl+D.
    session = start("IGNOREEOF=1\n")
    session.hint()
    session.send(CTRL_D, "to leave the shell.")
    session.hint()
    if session.offers:
        session.quit()
    else:
        assert session.leave(b"exit\r")[1] == "return"

    # Ctrl+C in a builtin that reads a line belongs to that command.
    session = start()
    os.write(session.terminal, b"read -e -p 'ask: ' line\r")
    session.expect("ask: ")
    session.cancel()
    session.hint()
    assert session.leave(CTRL_D)[1] == "return"

    # Both libraries know how the shell ended. Without, a timeout and a failed
    # last command under `set -e` look like something else.
    session = start("TMOUT=2\n")
    assert session.leave()[1] == ("return" if kind == "bash" else "")
    session = start()
    session.run("set -e")
    if kind == "bash-preexec":  # whose own hook fails then
        assert session.leave(b"! true\r")[1] == ""
    else:
        session.run("! true")
        assert session.leave(CTRL_D)[1] == ("" if kind == "bash" else "return")


def check_plain_bash(start, shell):
    check_bash(start, shell)
    check_isolation("bash", shell, start, "PS0='$(true)'\nset -o vi\n")
    # A user's trap for Ctrl+C keeps running.
    session = start("trap 'echo mine' INT\n")
    session.send(CTRL_C, "mine")
    assert session.leave(CTRL_D)[1] == "return"


def check_blesh(start, shell):
    check_bash(start, shell, "bash-blesh")

    # Attached by the user, at the end of the startup files.
    session = start(load=". {library} --attach=none\n", startup="ble-attach\n")
    session.hint()
    session.quit()
    # Loaded only: the line is Bash's, and so is Ctrl+C.
    unattached = {"load": ". {library} --attach=none\n", "offers": False}
    session = start(**unattached)
    session.hint()
    session.quit()
    for keys, request in (
        (b"exit\r", "return"),
        (b"exit 42\r", ""),
        (b"exit 0\r", "return"),
        (CTRL_D, "return"),
    ):
        session = start(**unattached)
        session.run("false")
        assert session.leave(keys)[1] == request, keys

    # The user's settings, and widgets bound to Ctrl+C.
    widget = (
        'ble/widget/my/discard() { echo "$1" >> ~/mine; ble/widget/discard-line; }\n'
    )
    bind = "ble-bind -m emacs -f C-c 'my/discard \"a b\"'\n"
    later = f"my/load() {{\n{bind}}}\nblehook/eval-after-load keymap_emacs my/load\n"
    for startup, files in (
        (widget + bind, []),
        ("", [(".blerc", widget + later)]),
    ):
        session = start(startup, files=files)
        session.send(b"abc")
        session.cancel()
        session.hint()
        assert (session.home / "mine").read_text() == "a b\na b\n"
        session.quit()

    # Vi mode, and changing to it.
    for startup, before in (("set -o vi\n", None), ("", "set -o vi")):
        session = start(startup)
        if before:
            session.run(before)
        session.hint()
        session.send(b"iecho typed\r", "typed")
        session.hint()
        session.quit()

    # The implementation of bash-preexec that comes with ble.sh, for a user who
    # loads that as well, in either order.
    preexec = f". {os.environ['BASH_PREEXEC']}\n"
    hooks = 'precmd_functions+=(mine)\nmine() { echo "$?" >> ~/mine; }\n'
    for load in (preexec + ". {library}\n", ". {library}\n" + preexec):
        session = start(hooks, load=load)
        session.run("(exit 3)")
        session.hint()
        assert "3" in (session.home / "mine").read_text().split()
        session.quit()


def check_preexec(start, shell):
    check_bash(start, shell, "bash-preexec")

    # The user's own functions see what they see without Nook.
    hooks = (
        'log() { echo "$*" >> ~/mine; }\n'
        'before() { log before "$?" "$_" "$1"; }\n'
        'after() { log after "$?" "$_"; return 9; }\n'
        "preexec_functions+=(before)\nprecmd_functions+=(after)\n"
        'precmd() { log precmd "$?"; }\n'
    )
    library = os.environ["BASH_PREEXEC"]
    delayed = "__bp_delay_install=1\n. {library}\n"
    install = "__bp_install_after_session_init\n"
    for load, last in (
        (None, ""),
        # More than once, and installed by hand.
        (". {library}\n. {library}\n", f". {library}\n"),
        (delayed, install),
    ):
        logs = []
        for plain in (False, True):
            if plain:
                session = Session(
                    "bash-preexec", shell, hooks + last, load=load, plain=True
                )
            else:
                session = start(hooks + last, load=load)
            session.run("echo one two")
            session.run("echo from here on >> ~/mine")
            session.run("(exit 3)")
            session.run("true")
            status, request = session.leave(CTRL_D, keep=["mine"], report=not plain)
            # The first prompt's $_ is the name of a startup file.
            logs.append((status, session.kept["mine"].partition("from here on\n")[2]))
            if not plain:
                assert request == "return", (load, request)
        assert logs[0] == logs[1], (load, logs)

    # Loaded at the prompt, too late for its hooks.
    session = start(load="# {library}\n")
    session.run(f". {library}")
    session.run("false")
    assert session.leave(CTRL_D) == (1, "return")


def check_zsh(start, shell):
    for keys, status, request in (
        (b"exit\r", 1, "return"),
        (b"exit 42\r", 42, ""),
        (CTRL_D, 1, "return"),
    ):
        # zsh may call it earlier too, with or without Nook.
        session = start("TRAPEXIT() { print trap=$? >> ~/trap }\n")
        session.run("false")
        ended = session.leave(keys, keep=["trap"])
        assert ended == (status, request), (keys, ended, session.kept)
        assert session.kept["trap"].endswith(f"trap={status}\n"), session.kept

    options = "setopt all_export ksh_arrays sh_word_split no_unset warn_create_global\n"
    check_isolation("zsh", shell, start, options)
    # The user's ZDOTDIR, from the environment or from ~/.zshenv.
    moved = STARTUP["zsh"] + "print -r moved=$ZDOTDIR\n"
    for files, environment in (
        ([("a b/.zshrc", moved), ("a b/.zshenv", "")], {"ZDOTDIR": "a b"}),
        ([("a b/.zshrc", moved), (".zshenv", "ZDOTDIR='a b'\n")], {}),
    ):
        session = start(files=files, environment=environment)
        assert "moved=a b" in session.text(), session.text()
        check_isolation("zsh", shell, start, files=files, environment=environment)

    # The user's widgets and traps run as well, also when set after Nook's.
    session = start(
        "zle-line-init() { print -n 'init ' }\n"
        "zle -N zle-line-init\n"
        "TRAPINT() { print mine; return $(( 128 + $1 )) }\n"
        "bindkey -v\n"
    )
    assert "init " in session.text(), session.text()
    session.send(CTRL_C, "mine")
    assert HINT in session.text(), session.text()
    assert session.leave(CTRL_C)[1] == "quit"

    assert start("TMOUT=1\n").leave()[1] == ""


def check_fish(start, shell):
    for keys, status, request in (
        (b"exit\r", 1, "return"),
        (b"exit 42\r", 42, ""),
    ):
        session = start(
            "function mine --on-event fish_exit; echo trap=$status >> ~/trap; end\n"
        )
        session.run("false")
        ended = session.leave(keys, keep=["trap"])
        assert ended == (status, request), (keys, ended, session.kept)
        assert session.kept["trap"] == f"trap={status}\n", session.kept

    check_isolation("fish", shell, start)

    # Vi mode returns to the mode the hint was shown in.
    session = start("fish_vi_key_bindings\nfunction fish_mode_prompt; end\n")
    session.hint()
    session.send(b"\x1b")
    # There, fish's own Ctrl+C returns to insert mode.
    session.hint()
    session.send(b"\x1b")
    session.send(b"i")
    session.send(b"echo in insert\r", "in insert\r\n")
    session.hint()
    assert session.leave(CTRL_C)[1] == "quit"

    # The user's own binding still runs.
    session = start("bind ctrl-c 'echo mine >> ~/mine' clear-commandline\n")
    session.send(b"abc")
    session.cancel()
    assert (session.home / "mine").read_text() == "mine\n"
    session.hint()
    assert session.leave(CTRL_C)[1] == "quit"


def check_jobs(kind, start):
    """A job keeps the shell open, which then goes on as before."""
    session = start()
    os.write(session.terminal, b"echo start; env sleep 1000\r")
    session.expect("start\r\n")
    session.send(b"\x1a", PROMPT)
    session.hint()
    session.send(CTRL_C if session.offers else CTRL_D, "jobs")
    session.run("true")
    session.hint()
    session.run("true")
    session.send(b"exit\r", "jobs")
    if kind == "bash-blesh":  # which asks
        session.run("no")
        session.send(b"exit 3\r", "jobs")
        assert session.leave(b"yes\r") == (3, "")
    else:
        assert session.leave(b"exit 3\r") == (3, "")


def main():
    arguments = sys.argv[1:]
    # Nested shells are started by name.
    directories = [str(Path(shell).parent) for shell in arguments[1::3]]
    os.environ["PATH"] = ":".join([*directories, os.environ["PATH"]])
    checks = {
        "bash": check_plain_bash,
        "bash-blesh": check_blesh,
        "bash-preexec": check_preexec,
        "zsh": check_zsh,
        "fish": check_fish,
    }
    for kind, shell, command in zip(*[iter(arguments)] * 3):

        def start(startup="", **options):
            return Session(kind, command, startup, **options)

        check_table(kind, start)
        check_jobs(kind, start)
        checks[kind](start, shell)
        print(f"{kind}: ok", flush=True)


main()
