"""study_config.py — per-cell configuration for the tool-loading study (#13697).

Why: the two arms of a cell must differ only in tool loading (four servers
  direct versus the proxy). Building every file and the launch line from one
  function per runner keeps everything else byte-equal.
What: `parse_cell` validates a runner, arm and workflow. `build(spec)` returns
  a `Plan`: the files to write (path relative to the cell directory, text),
  the runner argv, its fixed environment, the names passed through from the
  stager's environment (values never stored) and the gap reason, if any.
  Paths in the plan are absolute and lie under the run root, except the
  executables (`/usr/bin/env`, the runner and server binaries, python and the
  proxy script), which `Spec.executables()` lists.
Test: scripts/tool_study/tests/test_launcher.py (`LauncherTests`).
"""

from __future__ import annotations

import json
import re
from dataclasses import dataclass, field
from pathlib import Path

import study_tasks

RUNNERS = ("c2", "tc", "tm")
ARMS = ("a", "b")
WORKFLOWS = ("w1", "w2", "w3", "w4")
SERVERS = {  # launch lines tm uses (builtin_server_entry, crates/trusty-mpm/src/core/mcp_config.rs)
    "trusty-memory": ["serve", "--stdio"],
    "trusty-mpm": ["serve", "--stdio"],
    "trusty-search": ["serve"],
    "trusty-review": ["serve", "--stdio"],
}
CLAUDE_DENIED = "mcp__trusty-review__review_pr"
SOCKET_MAX = 100  # sun_path is 104 bytes on macOS, 108 on Linux
TM_CONFIG_UNDER_HOME = ".trusty-tools/trusty-mpm/claude-config"  # path-literal: allow (sandbox home of a study cell, not this host's install)
TM_CONFIG = f"home/{TM_CONFIG_UNDER_HOME}"
TM_CONFIG_FILES = (".claude.json", "settings.json")
TC_SERVERS = "home/.trusty-tools/mcp/servers.toml"
# #13697: Architect ruling — the deny is one mechanism per arm. Arm A uses Claude Code's
# permissions.deny; Trusty Code has no such per-tool deny, so its Arm A w4 cell is a gap.
TC_W4A_GAP = (
    "gap: Trusty Code has no per-tool deny of the mechanism Arm A uses (Claude Code permissions.deny); "
    "no mechanism invented (Architect ruling on #13697)"
)
# #13697: the only fields the two arms' generated configuration may differ in (diff_proof.py). A field
# is a dotted key path inside the file; the whole subtree under it may differ. Everything else must match.
TOOL_LOADING_FIELDS = {
    "c2": {"cfg/mcp.json": ("mcpServers",)},
    "tc": {TC_SERVERS: ("servers",)},
    "tm": {f"{TM_CONFIG}/.claude.json": ("mcpServers",), f"{TM_CONFIG}/settings.json": ("deniedMcpServers",)},
}
ARM_B_ONLY_FILES = {"cfg/servers.json", "cfg/policy.toml"}  # the proxy's own inputs
# #13697: the Claude Code body capture as an earlier trial ran it. The switch takes `file:<dir>` (a bare path is not a
# documented value) and needs telemetry on; the two exporters are off, so nothing is sent.
CAPTURE_SWITCH = "OTEL_LOG_RAW_API_BODIES"
CAPTURE_ENV = {"CLAUDE_CODE_ENABLE_TELEMETRY": "1", "OTEL_LOGS_EXPORTER": "none", "OTEL_METRICS_EXPORTER": "none"}
TM_MODEL = "not passed: tm prompt has no model flag"


class SpecError(ValueError):
    """A cell or path argument is unusable; nothing has been written."""


def parse_cell(runner: str, arm: str, workflow: str) -> str:
    """Return the cell id `<runner><workflow><arm>`; raise SpecError on an unknown part."""
    for value, allowed, what in ((runner, RUNNERS, "runner"), (arm, ARMS, "arm"), (workflow, WORKFLOWS, "workflow")):
        if value not in allowed:
            raise SpecError(f"unknown {what} {value!r}; expected one of {', '.join(allowed)}")
    return f"{runner}{workflow}{arm}"


def split_cell_id(cell_id: str) -> tuple[str, str, str]:
    """Inverse of parse_cell: (runner, arm, workflow)."""
    m = re.fullmatch(r"(c2|tc|tm)(w[1-4])([ab])", cell_id)
    if not m:
        raise SpecError(f"not a cell id: {cell_id!r}")
    return m.group(1), m.group(3), m.group(2)


@dataclass(frozen=True)
class Spec:
    """Everything one cell's configuration depends on. All paths absolute."""

    runner: str
    arm: str
    workflow: str
    cell_id: str
    cell_dir: Path
    run_root: Path
    sandbox: Path
    repo: Path
    bin_dir: Path
    python: Path
    model: str
    tc_agent: str | None = None
    capture_env: str | None = None
    pass_env: tuple[str, ...] = ()
    task: str | None = None  # step 0 overrides the workflow text
    tm_timeout: int = 600

    def executables(self) -> set[str]:
        """Paths outside the run root the plan may name: binaries and the proxy script, read-only."""
        bins = {str(self.bin_dir / n) for n in (*SERVERS, "claude", "tcode", "tm")}
        return bins | {"/usr/bin/env", str(self.python), str(self.repo / "scripts/tool_proxy/tool_proxy.py")}


@dataclass
class Plan:
    files: dict[str, str] = field(default_factory=dict)
    argv: list[str] = field(default_factory=list)
    env: dict[str, str] = field(default_factory=dict)
    gap: str | None = None
    model: str = ""  # the model the runner was told to use, or why none could be passed


def _dumps(obj: object) -> str:
    return json.dumps(obj, indent=2, sort_keys=True) + "\n"


def _server_env(s: Spec) -> list[str]:
    sb = s.sandbox
    return [
        "-i",
        f"HOME={sb}/home",
        "PATH=/usr/bin:/bin",
        "TRUSTY_SANDBOX=1",
        f"TRUSTY_DATA_DIR_OVERRIDE={sb}/data",
        f"TRUSTY_MPM_SOCKET={sb}/data/trusty-mpm/trusty-mpm.sock",
    ]


def server_entries(s: Spec) -> dict[str, dict]:
    """The four servers, each wrapped in `env -i` so it gets the sandbox environment only."""
    return {
        name: {"type": "stdio", "command": "/usr/bin/env", "args": [*_server_env(s), str(s.bin_dir / name), *a]}
        for name, a in SERVERS.items()
    }


def proxy_entry(s: Spec) -> dict:
    c = s.cell_dir
    args = [
        *_server_env(s),
        str(s.python),
        str(s.repo / "scripts/tool_proxy/tool_proxy.py"),
        *("--servers", f"{c}/cfg/servers.json", "--policy", f"{c}/cfg/policy.toml"),
        *("--metrics-dir", f"{c}/metrics", "--run-label", s.cell_id),
    ]
    return {"type": "stdio", "command": "/usr/bin/env", "args": args}


def mcp_servers(s: Spec) -> dict[str, dict]:
    """Arm A: four servers direct; Arm B: the proxy only. `alwaysLoad` in both so no arm defers schemas."""
    entries = server_entries(s) if s.arm == "a" else {"tool-proxy": proxy_entry(s)}
    return {k: {**v, "alwaysLoad": True} for k, v in entries.items()}


def tm_launch_home(env: dict[str, str]) -> Path:
    """The home `tm` writes and reads its launch files under, for the environment it is started with."""
    # #13697: mirrors resolve_launch_home, crates/trusty-mpm/src/core/launch_home.rs; tm refuses where this raises.
    if env.get("TRUSTY_SANDBOX") != "1":
        return Path(env["HOME"])
    data = Path(env.get("TRUSTY_DATA_DIR_OVERRIDE", ""))
    if not data.is_absolute() or len(data.parts) < 3:
        raise SpecError(f"TRUSTY_SANDBOX=1 needs an absolute TRUSTY_DATA_DIR_OVERRIDE below a sandbox dir: {data}")
    return data.parent / "home"


def _toml_list(items: list[str]) -> str:
    return "[" + ", ".join(json.dumps(i) for i in items) + "]"


def tc_servers_toml(s: Spec) -> str:
    out = []
    for name, e in mcp_servers(s).items():
        out += ["[[servers]]", f"name = {json.dumps(name)}", "[servers.transport]", 'type = "stdio"']
        out += [f"command = {json.dumps(e['command'])}", f"args = {_toml_list(e['args'])}", ""]
    return "\n".join(out)


def claude_settings(s: Spec) -> dict:
    """Claude Code settings shared by c2 and tm: allow the study servers, deny review_pr (same in both arms)."""
    allow = ["mcp__trusty-memory", "mcp__trusty-search", "mcp__trusty-review", "mcp__tool-proxy"]
    settings: dict = {"permissions": {"allow": allow, "deny": [CLAUDE_DENIED]}}
    if s.runner == "tm" and s.arm == "b":
        settings["deniedMcpServers"] = [{"serverName": n} for n in SERVERS]
    return settings


POLICY_TOML = (
    "[tools]\n"
    'allow = ["trusty-memory__*", "trusty-search__*", "trusty-review__*"]\n'
    f'deny  = ["{study_tasks.DENIED_TOOL}"]\n'
)


def build(s: Spec) -> Plan:
    """The whole configuration set of one cell. Pure: reads nothing, writes nothing."""
    c = s.cell_dir
    task = s.task if s.task is not None else study_tasks.task_text(s.workflow, s.cell_id)
    p = Plan(model=TM_MODEL if s.runner == "tm" else s.model)
    p.files["out/task.txt"] = task + "\n"
    if s.arm == "b":
        p.files["cfg/servers.json"] = _dumps({"mcpServers": {k: v for k, v in server_entries(s).items()}})
        p.files["cfg/policy.toml"] = POLICY_TOML
    sb = s.sandbox
    p.env = {
        "HOME": f"{c}/home",
        "PATH": f"{s.bin_dir}:/usr/bin:/bin",
        "TRUSTY_SANDBOX": "1",
        "TRUSTY_DATA_DIR_OVERRIDE": f"{sb}/data",
        "TRUSTY_MPM_SOCKET": f"{sb}/data/trusty-mpm/trusty-mpm.sock",
    }
    if s.runner in ("c2", "tm"):
        if s.capture_env not in (None, CAPTURE_SWITCH):
            raise SpecError(f"--capture-env must be {CAPTURE_SWITCH} for {s.runner}, got {s.capture_env!r}")
        p.env.update({CAPTURE_SWITCH: f"file:{c}/capture", **CAPTURE_ENV})
    elif s.capture_env:
        p.env[s.capture_env] = f"{c}/capture"
    if s.runner == "c2":
        p.files["cfg/mcp.json"] = _dumps({"mcpServers": mcp_servers(s)})
        p.files["cfg/settings.json"] = _dumps(claude_settings(s))
        p.argv = [str(s.bin_dir / "claude"), "-p", task, "--mcp-config", f"{c}/cfg/mcp.json", "--strict-mcp-config"]
        p.argv += ["--settings", f"{c}/cfg/settings.json", "--model", s.model, "--output-format", "json"]
    elif s.runner == "tc":
        p.files[TC_SERVERS] = tc_servers_toml(s)
        p.env["TCODE_DEBUG_TRANSCRIPT"] = f"{c}/capture"
        p.env["TCODE_PERMISSION_MODE"] = "allow-asks"
        p.argv = [str(s.bin_dir / "tcode"), "run-task", str(s.tc_agent), task, "-p", f"{c}/proj", "--no-delegate"]
        # #13697: --pm-model sets the top-level agent's model (ModelSelection, crates/trusty-code/src/provider).
        p.argv += ["--json", "--max-turns", "40", "--timeout-seconds", "600", "--pm-model", s.model]
        if s.arm == "a" and s.workflow == "w4":
            p.gap = TC_W4A_GAP
    else:
        p.files[f"{TM_CONFIG}/settings.json"] = _dumps(claude_settings(s))
        servers = {"mcpServers": mcp_servers(s)} if s.arm == "b" else {}
        p.files[f"{TM_CONFIG}/.claude.json"] = _dumps(servers)
        p.argv = [str(s.bin_dir / "tm"), "prompt", f"{c}/proj", task, "--json", "--timeout-secs", str(s.tm_timeout)]
    # #13697: `exec` lays the passed values over this environment, so a shared name would replace a study value.
    if clash := sorted(set(s.pass_env) & set(p.env)):
        raise SpecError(f"--pass-env names a variable the study sets: {', '.join(clash)}")
    p.files["proj/README.md"] = "Study project for the tool-loading study. The fixture lives elsewhere.\n"
    return p
