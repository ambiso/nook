#!/usr/bin/env python3
"""Refuse a bind mount without deleting either the instance or mounted data.

Deletion runs in the privileged helper (`nook-root delete`), which takes a
root-managed lock and drops to the owner's credentials to open the instance.
This test runs that helper as root of a disposable user/mount namespace with
two UID mappings: namespace root is the invoking user, and a fake owner
account is the first subordinate UID (newuidmap and an /etc/subuid entry are
required). Installed profiles, /etc, /run, /var/lib and systemctl are fixtures;
no host service or real root is used.
"""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

OWNER = 1000


def owner_key(username):
    return "u" + "".join(
        chr(byte) if 97 <= byte <= 122 or 48 <= byte <= 57 else f"-{byte:02x}"
        for byte in username.encode()
    )


def subordinate_range(path, user):
    for line in Path(path).read_text().splitlines():
        name, start, count = line.split(":")
        if name in (user, str(os.getuid())) and int(count) > OWNER:
            return int(start), int(count)
    raise SystemExit(f"{path} has no range of more than {OWNER} IDs for {user}")


def chown_tree(root, uid):
    for directory, names, files in os.walk(root):
        os.chown(directory, uid, uid, follow_symlinks=False)
        for name in names + files:
            os.chown(Path(directory, name), uid, uid, follow_symlinks=False)


def inside(plan):
    """Runs as namespace root: arrange fixtures, then invoke the helper."""
    mount = plan["mount"]
    state = Path(plan["state"])
    chown_tree(state, OWNER)
    try:
        binds = [
            (plan["outside"], str(state / "instances/n-project/home/shared")),
            (plan["etc"], "/etc"),
            (plan["profile"], plan["profile_store"]),
            (plan["helper_dir"], plan["helper_store"]),
        ]
        for source, target in binds:
            subprocess.run([mount, "--bind", source, target], check=True)
        subprocess.run([mount, "-t", "tmpfs", "tmpfs", "/var/lib"], check=True)
        # Last: this hides the mount command's own /run/current-system path.
        subprocess.run([mount, "--bind", plan["run"], "/run"], check=True)
        results = {}
        for instance in ["n-project", "n-plain"]:
            result = subprocess.run(
                [
                    f"{plan['helper_store']}/nook-root",
                    "delete",
                    "test",
                    instance,
                    plan["profile_store"],
                ],
                env={"PKEXEC_UID": str(OWNER), "PATH": "/nonexistent"},
                capture_output=True,
                text=True,
                timeout=15,
            )
            results[instance] = [result.returncode, result.stderr]
        Path(plan["results"]).write_text(json.dumps(results))
    finally:
        # Hand everything back to the invoking user so cleanup can remove it.
        chown_tree(state, 0)


def main():
    helper = Path(sys.argv[1]).resolve(strict=True)
    user = os.environ.get("USER") or os.getlogin()
    uid_start, uid_count = subordinate_range("/etc/subuid", user)
    gid_start, gid_count = subordinate_range("/etc/subgid", user)
    # Mount fixtures over existing source directories, leaving the real store
    # untouched while every executable and library closure stays visible.
    store_paths = sorted(Path("/nix/store").glob("*-source"))[:2]
    assert len(store_paths) == 2
    profile_store, helper_store = map(str, store_paths)
    with tempfile.TemporaryDirectory(prefix="nook-delete-mount-", dir="/tmp") as temporary:
        root = Path(temporary)
        # The owner traverses to its state directory with its own credentials.
        root.chmod(0o755)
        state = root / "state"
        home = state / "instances/n-project/home"
        (home / "shared").mkdir(parents=True)
        (home / "keep").write_text("instance data")
        plain = state / "instances/n-plain/home"
        (plain / "nested").mkdir(parents=True)
        (plain / "nested/data").write_text("disposable")
        outside = root / "outside"
        outside.mkdir()
        (outside / "keep").write_text("host data")

        profile = root / "profile"
        profile.mkdir()
        values = {
            "name": "test",
            "identityVersion": 2,
            "username": "owner",
            "uid": 2345,
            "gid": 2346,
            "state": state,
            "supervisorContract": 2,
            "supervisorExecutable": f"{helper_store}/nook-root",
        }
        (profile / "profile").write_text(
            "".join(f"{key}\t{value}\n" for key, value in values.items())
        )
        for name in ["mounts", "environment", "session-rules", "system-rules", "pasta"]:
            (profile / name).write_text("")
        helper_dir = root / "helper"
        helper_dir.mkdir()
        shutil.copy2(helper, helper_dir / "nook-root")

        etc = root / "etc"
        registry = etc / f"sandbox/profiles/{owner_key('owner')}"
        registry.mkdir(parents=True)
        (registry / "test").symlink_to(profile_store)
        (etc / "passwd").write_text(
            f"root:x:0:0:root:/root:/bin/sh\nowner:x:{OWNER}:{OWNER}::/home/owner:/bin/sh\n"
        )
        (etc / "group").write_text(f"root:x:0:\nowner:x:{OWNER}:\n")
        (etc / "nsswitch.conf").write_text("passwd: files\ngroup: files\n")

        run = root / "run"
        mock = run / "current-system/sw/bin"
        mock.mkdir(parents=True)
        systemctl = mock / "systemctl"
        systemctl.write_text(
            f"#!{Path(sys.executable).resolve()}\n"
            "import sys\n"
            "assert sys.argv[1] == 'show', sys.argv\n"
            "print('inactive')\n"
        )
        systemctl.chmod(0o755)

        results = root / "results.json"
        plan = {
            "mount": shutil.which("mount"),
            "state": str(state),
            "outside": str(outside),
            "etc": str(etc),
            "run": str(run),
            "profile": str(profile),
            "profile_store": profile_store,
            "helper_dir": str(helper_dir),
            "helper_store": helper_store,
            "results": str(results),
        }
        subprocess.run(
            [
                "unshare",
                "--user",
                "--mount",
                f"--map-users=0:{os.getuid()}:1",
                f"--map-users=1:{uid_start}:{OWNER}",
                f"--map-groups=0:{os.getgid()}:1",
                f"--map-groups=1:{gid_start}:{OWNER}",
                "--setuid",
                "0",
                "--setgid",
                "0",
                "--",
                str(Path(sys.executable).resolve()),
                "-I",
                str(Path(__file__).resolve()),
                "--inside",
                json.dumps(plan),
            ],
            check=True,
            timeout=60,
        )
        outcome = json.loads(results.read_text())

        code, stderr = outcome["n-project"]
        assert code == 1, stderr
        assert "mount points are refused" in stderr, stderr
        assert (home / "keep").read_text() == "instance data"
        assert (outside / "keep").read_text() == "host data"
        # The same helper deletes an instance that has no mount inside it.
        code, stderr = outcome["n-plain"]
        assert code == 0, stderr
        assert not plain.parent.exists()
    print(
        "Deletion refused a same-filesystem bind mount, preserved all fixture data,"
        " and deleted an unmounted instance"
    )


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--inside":
        inside(json.loads(sys.argv[2]))
    else:
        main()
