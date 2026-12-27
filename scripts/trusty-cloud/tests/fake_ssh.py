"""A stand-in for `ssh ... node.example.invalid <remote>` in tests; it opens no connection (#14140).

Why: the unreachable-node stop and `tc-run cleanup` must run their real
command paths offline.
What: `FAKE_SSH_MODE=hang` sleeps (a node that never answers); `down` exits
255 at once, as ssh does when it cannot connect; `evo` (default) applies the
remote `docker --context rootless ...` command to the JSON file
`$FAKE_NODE_STATE` (`{"containers": [{"name", "run"}], "volumes": [...]}`):
`ps -a`, `rm -f`, `volume ls` and `volume rm -f`, filtered by the
`trusty-cloud.run` label (an item with `"run": null` carries no label).
`printf %s "$HOME"` prints `$FAKE_NODE_HOME` (default `/home/agent`). Other
remote commands succeed and do nothing. The state file is locked for each
command, so concurrent runs see one node. Every remote command is appended to
`$FAKE_SSH_LOG` when set.
Test: `tests.test_live_fixes`.
"""
# #14140: fake ssh for the cleanup tests.

import fcntl
import json
import os
import shlex
import sys
import time

LABEL = "trusty-cloud.run"


def matches(item: dict, filt: str) -> bool:
    want = filt.removeprefix("label=")
    if item.get("run") is None:
        return False
    if want == LABEL:
        return True
    return want == f"{LABEL}={item['run']}"


def listing(items: list, args: list[str]) -> int:
    filt = args[args.index("--filter") + 1]
    fmt = args[args.index("--format") + 1]
    for item in items:
        if matches(item, filt):
            print(fmt.replace("{{.Names}}", item["name"]).replace("{{.Name}}", item["name"]))
    return 0


def remove(state: dict, kind: str, names: list[str]) -> int:
    present = {i["name"] for i in state[kind]}
    state[kind] = [i for i in state[kind] if i["name"] not in names]
    for name in names:
        print(name) if name in present else print(f"Error: No such object: {name}", file=sys.stderr)
    return 0 if set(names) <= present else 1


def main(argv: list[str]) -> int:
    mode = os.environ.get("FAKE_SSH_MODE", "evo")
    remote = argv[-1]
    if os.environ.get("FAKE_SSH_LOG"):
        with open(os.environ["FAKE_SSH_LOG"], "a", encoding="utf-8") as log:
            log.write(remote + "\n")
    if mode == "hang":
        time.sleep(float(os.environ.get("FAKE_SSH_HANG_S", "70")))
        return 255
    if mode == "down":
        print("ssh: connect to host node.example.invalid port 22: Operation timed out", file=sys.stderr)
        return 255
    if remote == 'printf %s "$HOME"':
        print(os.environ.get("FAKE_NODE_HOME", "/home/agent"), end="")
        return 0
    words = shlex.split(remote)
    if words[:3] != ["docker", "--context", "rootless"]:
        return 0
    path = os.environ["FAKE_NODE_STATE"]
    with open(path + ".lock", "a", encoding="utf-8") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        return apply(path, words[3:])


def apply(path: str, cmd: list[str]) -> int:
    with open(path, encoding="utf-8") as f:
        state = json.load(f)
    if cmd[:2] == ["ps", "-a"]:
        rc = listing(state["containers"], cmd)
    elif cmd[:2] == ["rm", "-f"]:
        rc = remove(state, "containers", cmd[2:])
    elif cmd[:2] == ["volume", "ls"]:
        rc = listing(state["volumes"], cmd)
    elif cmd[:3] == ["volume", "rm", "-f"]:
        rc = remove(state, "volumes", cmd[3:])
    else:
        rc = 0
    with open(path, "w", encoding="utf-8") as f:
        json.dump(state, f)
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
