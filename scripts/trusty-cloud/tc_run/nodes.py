"""How the driver reaches a node: the remote node (`evo`), AWS (seam only), or local (#14140).

Why: the verbs are the same for every node; only the commands that start
`tcode serve --stdio`, run a shell in the coding container, sample its
resources, remove it and look for leftovers differ.
What: `EvoNode` runs every command as `ssh $TC_NODE_HOST docker --context rootless
...` (the variable is required; there is no default), each argv quoted with `shlex.join` because ssh hands the remote shell
one string. `AwsNode` raises `NotImplementedError` (Terraform plan/apply/
destroy goes there). `LocalNode` (`local_node.py`) runs a local serve command from
`$TC_RUN_LOCAL_SERVE` (a JSON argv list) in a local work directory; it is the
tests' fake node and needs no container.
Mock mode also sets `TCODE_MOCK_RECORD` to `mock_record_path` (on the node
`/home/agent/mock-requests.jsonl`, outside `/work`), and starts tcode with an
empty credential chain (`guard.NO_CREDENTIAL_ENV`; locally also only
`guard.PASS_ENV` from the driver's env and an empty `HOME` as the cwd).
`tcode_version` reads the node's `tcode --version` with no session: locally
the serve argv with `serve --stdio` replaced by `--version`, on the node a
throwaway `--network none` container of the image.
The driver never handles a credential: live mode passes only the signer URL
and the literal dummy keys `tc-dummy`; the signer outside the container signs.
#14140: the coding container and the sidecar run under a hard limit set here
(`TC_DEADLINE_S`, `timeout -k`), so they end and `--rm` removes them with no
Studio action when the Studio loses the node; the driver's own stop comes
`driver_lead_s` earlier so the patch is saved first. `--model fake-upstream`
opens the same link as `live` (the signer forwards to a loopback fake).
Live on the remote node (#14140) `EvoNode` also owns the signer link: a per-run directory
`$HOME/tc-runs/<run-id>/` on the node, the Studio-side `ssh -N -R` tunnel to its
`signer.sock`, and a forwarder sidecar (`uds_forward.py` as container root,
`--network container:tc-<run-id>`, only that directory mounted). Every ssh
carries `host_key_opts()`: an unknown or changed host key is refused, and the
only key trusted is the pinned file `$TC_KNOWN_HOSTS`; with that file missing or
empty no ssh starts (fail closed).
Test: `tests.test_nodes`, `tests.test_flow.FlowTest.test_full_rehearsal_flow`,
`tests.test_nodes.LinkTest`, `tests.test_live_fixes.HostKeyTests`.
"""
# #14140: node transports.

from __future__ import annotations

import datetime
import json
import os
import re
import shlex
import subprocess
from pathlib import Path
from typing import Any

from . import gate
from .guard import NO_CREDENTIAL_ENV
from .rundir import RunDir, remaining_s

RUN_LABEL = "trusty-cloud.run"
LINK_MODELS = ("live", "fake-upstream")   # #14140: both open the tunnel and the forwarder sidecar
NODE_CMD_TIMEOUT_S = 60.0                 # one short node command (rm, ls, patch) over ssh
KILL_GRACE_S = 10                         # `timeout -k`: SIGKILL this long after the SIGTERM at the deadline
DRIVER_LEAD_S = 60                        # the driver stops this long before the container's own limit
DEADLINE_ENV, GRACE_ENV = "TC_DEADLINE_S", "TC_KILL_GRACE_S"
DUMMY_KEY = "tc-dummy"
UDS_FORWARD = Path(__file__).resolve().parent.parent / "signer" / "uds_forward.py"
SIGNER_MOUNT = "/run/tc-signer"       # the sidecar's view of the run's node directory
# #14140: mock runs log every model request here; outside /work, so the patch never holds it.
MOCK_RECORD_ENV = "TCODE_MOCK_RECORD"
MOCK_RECORD_PATH = "/home/agent/mock-requests.jsonl"
SAFE_PATH = re.compile(r"/[A-Za-z0-9._/-]+")
SAFE_ID = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
SAFE_HOST = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._@-]*")   # #14140: no leading `-`, no whitespace
# #14140: an unknown or changed node host key is refused on every ssh, whatever ~/.ssh/config says (a command-line
# -o wins over the config file); the key in known_hosts is never replaced.
HOST_KEY_OPTS = ["-o", "StrictHostKeyChecking=yes", "-o", "UpdateHostKeys=no"]
NODE_HOST_ENV = "TC_NODE_HOST"   # #14140: the ssh host name of the node, set by the operator
# #14140: the one file of trusted node keys; the operator writes it from the key read at the node's console.
KNOWN_HOSTS_ENV = "TC_KNOWN_HOSTS"
KNOWN_HOSTS_DEFAULT = "~/.config/trusty-cloud/known_hosts.evo"
# #14140: ExitOnForwardFailure makes a failed -R bind exit ssh at once; ServerAlive ends it 15 s into a partition.
TUNNEL_OPTS = ["-N", "-T", "-o", "BatchMode=yes", "-o", "ExitOnForwardFailure=yes",
               "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"]

# Checkout: a binary diff from the empty tree to the pinned SHA arrives on
# stdin; `git apply` needs only git (the image has no tar). The base commit
# gives the patch something to diff against. Prints the base tree id.
CHECKOUT_SCRIPT = (
    "set -e; cd {w}; git init -q; git apply --index --whitespace=nowarn; "
    "git -c user.name=tc-run -c user.email=tc-run@invalid -c commit.gpgsign=false "
    "commit -q --no-verify -m 'tc-run base'; git write-tree"
)
# The coder's change, untracked files included, against the base commit.
PATCH_SCRIPT = "set -e; cd {w}; git add -A; git diff --cached --binary HEAD"
# The tree id of base plus that change.
TREE_SCRIPT = "set -e; cd {w}; git add -A; git write-tree"
# The separate test step: stdin is a tar of `src/` (the pinned SHA) and
# `patch.diff`. It rebuilds the tree, prints both tree ids, runs $TC_TEST.
# #14139: `-f`, since a tracked file that matches .gitignore is in the pinned tree.
TEST_SCRIPT = (
    'set -e; d=$(mktemp -d); cd "$d"; tar -x; cd src; git init -q; git add -A -f; '
    "git -c user.name=tc-run -c user.email=tc-run@invalid -c commit.gpgsign=false "
    "commit -q --no-verify -m base; "
    'echo "TC_BASE_TREE=$(git write-tree)"; '
    "if [ -s ../patch.diff ]; then git apply --index ../patch.diff; fi; "
    'echo "TC_TESTED_TREE=$(git write-tree)"; '
    'set +e; sh -c "$TC_TEST" 2>&1; rc=$?; echo "TC_TEST_EXIT=$rc"; '
    'cd /; rm -rf "$d"; exit 0'
)


class NodeError(Exception):
    """A node command that failed."""


def node_host() -> str:
    """The ssh host name of the node: `$TC_NODE_HOST`, required.

    Raises `NodeError` when unset, empty, or not a plain `[user@]host`: ssh would read a leading `-` as an option.
    Test: `tests.test_live_fixes.HostKeyTests.test_an_unset_node_host_refuses_every_ssh_and_the_start`,
    `tests.test_live_fixes.HostKeyTests.test_a_node_host_ssh_would_read_as_an_option_or_two_words_starts_no_process`.
    """
    host = os.environ.get(NODE_HOST_ENV)
    if not host:
        raise NodeError(f"refusing ssh: set {NODE_HOST_ENV} to the ssh host name of the node; see README.md")
    if not SAFE_HOST.fullmatch(host):
        raise NodeError(f"refusing ssh: {NODE_HOST_ENV} {host!r} is not a plain ssh host name; see README.md")
    return host


def known_hosts_path() -> str:
    """The pinned node host-key file: `$TC_KNOWN_HOSTS`, else `~/.config/trusty-cloud/known_hosts.evo`."""
    return os.path.expanduser(os.environ.get(KNOWN_HOSTS_ENV) or KNOWN_HOSTS_DEFAULT)


def host_key_opts() -> list[str]:
    """Why: ssh to the node must trust only the key the operator read at the node's console (#14140).
    What: `HOST_KEY_OPTS` plus `UserKnownHostsFile=<pinned>`, `GlobalKnownHostsFile=/dev/null` and
    `KnownHostsCommand=none`. Raises `NodeError`, before any process starts, when the pinned file is
    missing, holds no key line, or its path has whitespace (ssh would read that as two files).
    Test: `tests.test_live_fixes.HostKeyTests`.
    """
    path = known_hosts_path()
    fix = (f"set {KNOWN_HOSTS_ENV} to the pinned node host-key file (default {KNOWN_HOSTS_DEFAULT}); "
           "see README.md, 'Pinned node host key'")
    if any(ch.isspace() for ch in path):
        raise NodeError(f"refusing ssh: the pinned host-key path {path!r} has whitespace; {fix}")
    try:
        with open(path, encoding="utf-8") as f:
            keys = [ln for ln in f if ln.strip() and not ln.lstrip().startswith("#")]
    except OSError as exc:
        raise NodeError(f"refusing ssh: no pinned node host key ({exc.strerror}: {path}); {fix}") from None
    if not keys:
        raise NodeError(f"refusing ssh: the pinned node host-key file {path} is empty; {fix}")
    return [*HOST_KEY_OPTS, "-o", f"UserKnownHostsFile={path}", "-o", "GlobalKnownHostsFile=/dev/null",
            "-o", "KnownHostsCommand=none"]


def container_deadline_s(state: dict[str, Any]) -> int:
    """#14140: the container's own hard limit, in seconds from now: the run deadline, never later."""
    return remaining_s(state)


def driver_lead_s(state: dict[str, Any]) -> int:
    """How long before the container limit the driver stops the run itself (cancel, save the patch)."""
    return min(DRIVER_LEAD_S, int(state["deadline_s"]) // 10)


def make_node(state: dict[str, Any], run_dir: RunDir) -> "Node":
    """The node `state['node']` names."""
    kind = state["node"]
    if kind == "evo":
        return EvoNode(state, run_dir)
    if kind == "local":
        from .local_node import LocalNode   # #14140: split out for the 500-SLOC cap; it imports Node from here

        return LocalNode(state, run_dir)
    if kind == "aws":
        return AwsNode(state, run_dir)
    raise NodeError(f"unknown node kind {kind!r}")


class Node:
    """The commands one node kind answers. Subclasses fill in the argv."""

    kind = "base"
    provider = "unknown"
    instance_type = "unknown"
    region = "unknown"

    def __init__(self, state: dict[str, Any], run_dir: RunDir) -> None:
        self.state = state
        self.run_dir = run_dir
        self.run_id = state["run_id"]
        self.container = f"tc-{self.run_id}"
        self.gate = gate.Gate()                 # #14192: every process of this run on the node starts through it

    @property
    def workdir(self) -> str:
        return "/work"

    @property
    def mock_record_path(self) -> str:
        """Where tcode's `TCODE_MOCK_RECORD` file lives on the node (mock runs only)."""
        return MOCK_RECORD_PATH

    def serve_argv(self) -> list[str]:
        raise NotImplementedError

    def serve_env(self) -> dict[str, str] | None:
        """The local environment of the serve process; `None` inherits the driver's."""
        return None

    def serve_cwd(self) -> str | None:
        """The local cwd of the serve process; `None` inherits the driver's."""
        return None

    def tcode_version(self) -> str:
        """What the node's tcode prints for `--version`; starts no session (#14140)."""
        raise NotImplementedError

    def exec_argv(self, script: str) -> list[str]:
        raise NotImplementedError

    def test_argv(self) -> tuple[list[str], dict[str, str]]:
        raise NotImplementedError

    def spawn_serve(self) -> subprocess.Popen[bytes]:
        """Start `tcode serve --stdio` on the node; stderr goes to `node.stderr`."""
        argv = self.serve_argv()
        self.log_start(argv)
        err = open(self.run_dir.node_stderr, "ab")  # noqa: SIM115 - the child owns it
        return gate.start(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=err,
                          env=self.serve_env(), cwd=self.serve_cwd())

    def run(self, argv: list[str], stdin: bytes | None = None, timeout: float = 600,
            env: dict[str, str] | None = None, check: bool = True) -> subprocess.CompletedProcess[bytes]:
        """Run one node command to completion."""
        full_env = None if env is None else {**os.environ, **env}
        proc = self.gate.run(argv, stdin, timeout, full_env)
        if check and proc.returncode != 0:
            tail = proc.stderr.decode(errors="replace")[-400:].strip()
            raise NodeError(f"{argv[0]} exited {proc.returncode}: {tail}")
        return proc

    def shell(self, script: str, stdin: bytes | None = None, timeout: float = 600) -> bytes:
        """Run `script` in the coding container's work directory; return stdout."""
        return self.run(self.exec_argv(script.format(w=shlex.quote(self.workdir))), stdin, timeout).stdout

    def run_test(self, test_input: bytes, command: str, timeout: float) -> subprocess.CompletedProcess[bytes]:
        """Run the separate test step; its stdout is the test log."""
        argv, env = self.test_argv()
        self.log_start(argv)
        return self.run(argv, test_input, timeout, env={**env, "TC_TEST": command}, check=False)

    def log_start(self, argv: list[str]) -> None:
        """Record a container start; a node with no containers records nothing."""

    def sample(self) -> dict[str, Any] | None:
        """One resource sample of the coding container, or `None` if not measured."""
        return None

    def end_serve(self) -> None:
        """#14192: end tcode while the work directory stays; a container node cannot, so there it does nothing."""

    def remove(self) -> None:
        """Stop and remove the coding container (and a test container)."""

    def leftovers(self) -> list[str]:
        """Everything that still carries this run's label."""
        return []

    def labelled(self, run_id: str | None) -> list[str]:
        """What carries the label of `run_id` (None: of any run). Only the remote node has labels; others: `leftovers`."""
        return self.leftovers()

    def remove_labelled(self, run_id: str | None) -> list[str]:
        """Remove what carries the label; returns what was removed (`tc-run cleanup`)."""
        found = self.leftovers()
        self.remove()
        return found

    def compute_usd(self) -> float | None:
        """Compute cost of the node, `None` when not known."""
        return None

    # -- signer link (live on the node); other nodes have none ---------------------
    def has_link(self) -> bool:
        return False

    def prepare_link(self) -> None:
        raise NotImplementedError

    def spawn_tunnel(self) -> subprocess.Popen[bytes]:
        raise NotImplementedError

    def wait_socket(self, tunnel: subprocess.Popen[bytes], limit_s: float = 15.0) -> None:
        raise NotImplementedError

    def spawn_forwarder(self) -> subprocess.Popen[bytes]:
        raise NotImplementedError

    def clear_link(self) -> None:
        """Remove this run's socket path and directory on the node, nothing else."""


class EvoNode(Node):
    """A container on the node under `docker --context rootless`, reached by ssh."""

    kind = "evo"
    provider = "evo"
    instance_type = "container"
    region = "local"

    @property
    def host(self) -> str:
        return node_host()

    def _docker(self, *args: str) -> list[str]:
        return ["docker", "--context", "rootless", *args]

    def _ssh(self, remote: list[str] | str) -> list[str]:
        text = remote if isinstance(remote, str) else shlex.join(remote)
        return ["ssh", "-T", "-o", "BatchMode=yes", *host_key_opts(), "-o", "ConnectTimeout=10",
                "-o", "ServerAliveInterval=15", "-o", "ServerAliveCountMax=4", "--", self.host, text]

    def _limits(self) -> list[str]:
        out = []
        if self.state.get("cpus"):
            out += ["--cpus", str(self.state["cpus"])]
        if self.state.get("memory"):
            out += ["--memory", str(self.state["memory"])]
        return out

    def log_start(self, argv: list[str]) -> None:
        """Append the remote `docker run` argv of `argv` to `node.argv.log`, one JSON list per line.

        #14140: only the words from `docker` on are kept, and every `-e` value is
        cut to its name, so no env value can reach the file.
        """
        words = shlex.split(argv[-1])
        if "docker" not in words:
            return  # the scratch-checkout test step starts no container
        docker = words[words.index("docker"):]
        safe = [w.split("=", 1)[0] if prev == "-e" else w for prev, w in zip(["", *docker], docker)]
        with open(self.run_dir.node_argv_log, "a", encoding="utf-8") as log:
            log.write(json.dumps(safe) + "\n")

    # -- signer link ---------------------------------------------------------
    def has_link(self) -> bool:
        return self.state["model"] in LINK_MODELS

    def evo_dir(self) -> str:
        """`<node home>/tc-runs/<run-id>`, resolved once and kept in run.json."""
        if not self.state.get("evo_dir"):
            home = self.run(self._ssh('printf %s "$HOME"'), timeout=NODE_CMD_TIMEOUT_S).stdout.decode().strip()
            self.state["evo_dir"] = f"{home}/tc-runs/{self.run_id}"
        return check_dir(self.state["evo_dir"], self.run_id)

    def socket_path(self) -> str:
        return f"{self.evo_dir()}/signer.sock"

    def clear_socket_argv(self) -> list[str]:
        """#14140: StreamLocalBindUnlink is no on the node, so a stale path blocks -R. Only this run's exact path."""
        return self._ssh(["rm", "-f", "--", self.socket_path()])

    def prepare_link(self) -> None:
        """Make the run's 0700 directory, put uds_forward.py in it, clear a stale socket."""
        d = self.evo_dir()
        self.run(self._ssh(["install", "-d", "-m", "700", d.rsplit("/", 1)[0], d]), timeout=60)
        self.run(self._ssh(f"cat > {shlex.quote(d + '/uds_forward.py')}"), stdin=UDS_FORWARD.read_bytes(),
                 timeout=60)
        self.run(self.clear_socket_argv(), timeout=60)

    def tunnel_argv(self) -> list[str]:
        port = int(self.state.get("signer_port") or 8711)
        opts = host_key_opts()                      # #14140: refuse before the $HOME lookup in socket_path
        return ["ssh", *TUNNEL_OPTS, *opts, "-R", f"{self.socket_path()}:127.0.0.1:{port}", "--", self.host]

    def spawn_tunnel(self) -> subprocess.Popen[bytes]:
        err = open(self.run_dir.path / "tunnel.log", "ab")  # noqa: SIM115 - the child owns it
        return gate.start(self.tunnel_argv(), stdin=subprocess.DEVNULL, stdout=err, stderr=err)

    def wait_socket(self, tunnel: subprocess.Popen[bytes], limit_s: float = 15.0) -> None:
        """Wait until sshd on the node has bound the socket; fail if ssh exits first."""
        probe = self._ssh(f"for i in $(seq {int(limit_s * 5)}); do test -S {shlex.quote(self.socket_path())} "
                          "&& exit 0; sleep 0.2; done; exit 1")
        proc = self.run(probe, timeout=limit_s + 30, check=False)
        if tunnel.poll() is not None or proc.returncode != 0:
            raise NodeError(f"the -R socket was not bound (tunnel exit {tunnel.poll()}); see tunnel.log")

    def forwarder_argv(self) -> list[str]:
        port = forward_port(self.state["signer_url"])
        return self._ssh(self._docker(
            "run", "--rm", "--name", f"{self.container}-fwd", "--label", f"{RUN_LABEL}={self.run_id}",
            "--network", f"container:{self.container}", "--user", "0:0", "--read-only", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--memory", "64m", "--pids-limit", "32",
            "-v", f"{self.evo_dir()}:{SIGNER_MOUNT}", self.state["fwd_image"],
            "timeout", "-k", str(KILL_GRACE_S), str(container_deadline_s(self.state)),  # #14140: own limit
            "python3", "-I", f"{SIGNER_MOUNT}/uds_forward.py", "--socket", f"{SIGNER_MOUNT}/signer.sock",
            "--port", str(port), "--idle-timeout", str(self.state.get("fwd_idle_s") or 300)))

    def spawn_forwarder(self) -> subprocess.Popen[bytes]:
        argv = self.forwarder_argv()
        self.log_start(argv)
        err = open(self.run_dir.path / "forwarder.stderr", "ab")  # noqa: SIM115 - the child owns it
        return gate.start(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=err)

    def clear_link(self) -> None:
        if not self.state.get("evo_dir"):
            return
        d = self.evo_dir()
        self.run(self._ssh(["rm", "-f", "--", f"{d}/signer.sock", f"{d}/uds_forward.py"]),
                 timeout=NODE_CMD_TIMEOUT_S, check=False)
        self.run(self._ssh(["rmdir", "--", d]), timeout=NODE_CMD_TIMEOUT_S, check=False)

    def model_env(self) -> list[str]:
        """The `-e` flags that pick the model path. No credential is ever passed."""
        if self.state["model"] in LINK_MODELS:
            return ["-e", f"AWS_ENDPOINT_URL_BEDROCK_RUNTIME={self.state['signer_url']}",
                    "-e", f"AWS_ACCESS_KEY_ID={DUMMY_KEY}", "-e", f"AWS_SECRET_ACCESS_KEY={DUMMY_KEY}",
                    "-e", f"AWS_REGION={self.state['region']}"]
        return ["-e", f"TCODE_MOCK_LLM={self.state['mock_mode']}", "-e", f"{MOCK_RECORD_ENV}={MOCK_RECORD_PATH}",
                *(w for k, v in NO_CREDENTIAL_ENV.items() for w in ("-e", f"{k}={v}"))]   # #14140: empty chain

    def tcode_version(self) -> str:
        """#14140: the image's `tcode --version`, in a throwaway container with no network, before any session."""
        argv = self._ssh(self._docker(
            "run", "--rm", "--name", f"{self.container}-probe", "--label", f"{RUN_LABEL}={self.run_id}",
            "--network", "none", *self.model_env(), self.state["image"], "tcode", "--version"))
        self.log_start(argv)
        return self.run(argv, timeout=120).stdout.decode(errors="replace")

    def serve_argv(self) -> list[str]:
        return self._ssh(self._docker(
            "run", "-i", "--rm", "--name", self.container, "--label", f"{RUN_LABEL}={self.run_id}",
            *self._limits(), *self.model_env(),
            "-e", f"{DEADLINE_ENV}={container_deadline_s(self.state)}", "-e", f"{GRACE_ENV}={KILL_GRACE_S}",
            self.state["image"]))

    def exec_argv(self, script: str) -> list[str]:
        return self._ssh(self._docker("exec", "-i", self.container, "sh", "-c", script))

    def test_argv(self) -> tuple[list[str], dict[str, str]]:
        # The command reaches the remote side as an env assignment; ssh does
        # not forward local env, so it is part of the quoted remote string.
        cmd = shlex.quote(self.state["test"])
        image = self.state.get("test_image")
        if image:
            remote = shlex.join(self._docker(
                "run", "-i", "--rm", "--name", f"{self.container}-test",
                "--label", f"{RUN_LABEL}={self.run_id}",
                *self._limits(),  # #14140: the test container ran unlimited without them
                "-e", "TC_TEST", image, "sh", "-c", TEST_SCRIPT))
            return self._ssh(f"TC_TEST={cmd} {remote}"), {}
        return self._ssh(f"TC_TEST={cmd} sh -c {shlex.quote(TEST_SCRIPT)}"), {}

    def sample(self) -> dict[str, Any] | None:
        fmt = "{{.CPUPerc}}|{{.MemUsage}}"
        cgroup = "cat /sys/fs/cgroup/cpu.stat; echo memory_peak $(cat /sys/fs/cgroup/memory.peak)"
        remote = (shlex.join(self._docker("stats", "--no-stream", "--format", fmt, self.container))
                  + "; echo ---; "
                  + shlex.join(self._docker("exec", self.container, "sh", "-c", cgroup)))
        try:
            proc = self.run(self._ssh(remote), timeout=20, check=False)
        except subprocess.TimeoutExpired:
            return None
        return parse_sample(proc.stdout.decode(errors="replace"))

    def remove(self) -> None:
        """Remove the three containers by name. A TimeoutExpired propagates: the caller marks cleanup unproven."""
        for name in (self.container, f"{self.container}-fwd", f"{self.container}-test"):
            self.run(self._ssh(self._docker("rm", "-f", name)), timeout=NODE_CMD_TIMEOUT_S, check=False)

    def leftovers(self) -> list[str]:
        return self.labelled(self.run_id)

    def labelled(self, run_id: str | None) -> list[str]:
        """`container <name>` / `volume <name>` for each object with the run label (any run's when None)."""
        label = f"label={RUN_LABEL}" if run_id is None else f"label={RUN_LABEL}={run_id}"
        ps = self.run(self._ssh(self._docker("ps", "-a", "--filter", label, "--format", "container {{.Names}}")),
                      timeout=NODE_CMD_TIMEOUT_S).stdout.decode()
        vols = self.run(self._ssh(self._docker("volume", "ls", "--filter", label, "--format", "volume {{.Name}}")),
                        timeout=NODE_CMD_TIMEOUT_S).stdout.decode()
        return [line.strip() for line in (ps + vols).splitlines() if line.strip()]

    def remove_labelled(self, run_id: str | None) -> list[str]:
        """#14140: `tc-run cleanup`: remove by the label, not by name, so a leftover of any shape goes."""
        found = self.labelled(run_id)
        for kind, cmd in (("container", ["rm", "-f"]), ("volume", ["volume", "rm", "-f"])):
            names = [f.split(" ", 1)[1] for f in found if f.startswith(kind + " ")]
            if names:
                self.run(self._ssh(self._docker(*cmd, *names)), timeout=NODE_CMD_TIMEOUT_S)
        return found

    def compute_usd(self) -> float | None:
        return 0.0  # the node is an owned host: no per-second charge for the run


class AwsNode(Node):
    """Seam for an EC2 node from Terraform plan/apply/destroy. Not built."""

    kind = "aws"

    def __init__(self, state: dict[str, Any], run_dir: RunDir) -> None:
        raise NotImplementedError(
            "--node aws is not implemented: it will provision through Terraform "
            "plan/apply/destroy with the same image and verbs (#14140)")


def _ps(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["ps", "-ww", *args], capture_output=True, text=True, timeout=10)


def not_this_runs_tunnel(pid: int, evo_dir: str | None) -> str | None:
    """Why `pid` is not this run's tunnel ssh, or `None` when its command forwards `<evo_dir>/signer.sock`."""
    if not evo_dir:
        return "the run recorded no node directory, so its tunnel cannot be told apart"
    try:
        proc = _ps("-o", "command=", "-p", str(pid))
    except (OSError, subprocess.TimeoutExpired) as exc:
        return f"ps failed: {exc}"
    words = proc.stdout.split()
    if proc.returncode != 0 or not words:
        return "ps shows no command for it"
    if os.path.basename(words[0]) != "ssh":
        return f"it is not an ssh ({words[0]})"
    if not any(w.startswith(f"{evo_dir}/signer.sock:") for w in words):
        return f"it is an ssh, but not the one forwarding {evo_dir}/signer.sock"
    return None


def last_start(path: str, before: str = "Z") -> dict[str, Any] | None:
    """The last `start` line of a signer's log, not later than `before` (ISO, UTC, milliseconds)."""
    start = None
    with open(path, encoding="utf-8") as f:
        for line in f:
            try:
                rec = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(rec, dict) and rec.get("event") == "start" and rec.get("time", "") <= before:
                start = rec
    return start


def signer_state(state: dict[str, Any]) -> str | None:
    """#14192: `ended`, `alive (...)` or `unknown (...)`, from the signer's log and `ps`; `None` for a run without one.

    tc-run never ends the signer: it is the operator's. A live pid may be another process by now, so its command counts.
    Test: `tests.test_signer_state`.
    """
    if state.get("model") not in LINK_MODELS:
        return None
    try:
        until = (state.get("stop") or {}).get("at") or "Z"          # a later signer is another run's
        start = last_start(state["signer_log"], until) or {}
        rows = _ps("-ax", "-o", "pid=,command=").stdout.splitlines()
        commands = {int(pid): cmd for pid, cmd in (row.split(None, 1) for row in rows)}
        if os.getpid() not in commands:
            raise ValueError("ps does not even list this process")
        pid, target = int(start["pid"]), f":127.0.0.1:{int(start['port'])}"
        end = datetime.datetime.fromisoformat(start["time"]) + datetime.timedelta(seconds=start["deadline_s"])
    except Exception as exc:  # noqa: BLE001 - a stop must go on, and what cannot be read is never `ended`
        return f"unknown ({type(exc).__name__}: {exc})"
    if "tc_signer.py" not in commands.get(pid, ""):
        return "ended"
    tunnels = [p for p, cmd in commands.items() if any(word.endswith(target) for word in cmd.split())]
    late = ", which has passed" if end < datetime.datetime.now(datetime.timezone.utc) else ""
    return (f"alive (pid {pid}, deadline {end.isoformat(timespec='seconds')}{late}; "
            + (f"tunnel pid {tunnels[0]} still reaches it)" if tunnels else "no tunnel on this host reaches it)"))


def check_dir(path: str, run_id: str) -> str:
    """The run's node directory, refused unless it is an absolute plain path ending in `/tc-runs/<run-id>`."""
    if not SAFE_ID.fullmatch(run_id) or not SAFE_PATH.fullmatch(path) or ".." in path.split("/") \
            or not path.endswith(f"/tc-runs/{run_id}"):
        raise NodeError(f"refusing node run directory {path!r} for run {run_id!r}")
    return path


def forward_port(url: str) -> int:
    """The port of the coder's signer URL, where the sidecar listens."""
    from urllib.parse import urlsplit

    parts = urlsplit(url)
    if parts.hostname != "127.0.0.1":
        raise NodeError(f"live on the node needs --signer-url http://127.0.0.1:<port> (the coder's loopback), not {url}")
    return parts.port or 80


def parse_size(text: str) -> int | None:
    """`45.6MiB` -> bytes; `None` when it does not parse."""
    units = {"b": 1, "kb": 1000, "kib": 1024, "mb": 1000**2, "mib": 1024**2,
             "gb": 1000**3, "gib": 1024**3, "tb": 1000**4, "tib": 1024**4}
    text = text.strip()
    num = "".join(ch for ch in text if ch.isdigit() or ch == ".")
    unit = text[len(num):].strip().lower()
    if not num or unit not in units:
        return None
    return int(float(num) * units[unit])


def parse_sample(text: str) -> dict[str, Any] | None:
    """Parse `CPU%|used / limit`, `---`, then cgroup `cpu.stat` lines."""
    head, _, stat = text.partition("---")
    out: dict[str, Any] = {}
    line = head.strip().splitlines()[-1] if head.strip() else ""
    if "|" in line:
        cpu, _, mem = line.partition("|")
        try:
            out["cpu_pct"] = float(cpu.strip().rstrip("%"))
        except ValueError:
            pass
        used, _, limit = mem.partition("/")
        if parse_size(used) is not None:
            out["mem_bytes"] = parse_size(used)
        if parse_size(limit) is not None:
            out["mem_limit_bytes"] = parse_size(limit)
    for row in stat.splitlines():
        parts = row.split()
        if len(parts) == 2 and parts[0] in ("nr_periods", "nr_throttled", "throttled_usec", "memory_peak") \
                and parts[1].isdigit():
            out[parts[0]] = int(parts[1])
    return out or None
