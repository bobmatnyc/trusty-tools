#!/usr/bin/env python3
"""architect-mcp.py: a stub that execs the Rust MCP bridge, trusty-architect-mcp (#12300 W4c AC3).

Why: MCP clients spawn `architect-mcp.py serve` by path, and 30+ running server processes keep the
Python code they loaded until each outside session restarts. Replacing the script body with this stub
moves every new spawn to the Rust port without changing the path a client config names.
What: finds the binary (ARCHITECT_MCP_BIN when set and not empty, else `trusty-architect-mcp` on PATH),
sets ARCHITECT_PROJECT_DIR to this checkout (the directory above scripts/, the script's ROOT), and
os.execv's the binary with this script's argv. stdin, stdout, stderr and the exit code are the binary's
own: nothing is wrapped or buffered. A missing binary, or an exec that fails, prints one line on stderr
and exits 127, before anything reaches stdout.
Install: this file replaces <checkout>/scripts/architect-mcp.py at the cutover flip.
Test: crates/trusty-architect/tests/mcp_stub.rs.
"""
import os
import shutil
import sys

NAME = "trusty-architect-mcp"


def main(argv):
    binary = os.environ.get("ARCHITECT_MCP_BIN") or shutil.which(NAME)
    if not binary:
        print(f"architect-mcp.py: {NAME} not found (set ARCHITECT_MCP_BIN or put it on PATH); "
              "nothing was run", file=sys.stderr)
        return 127
    os.environ["ARCHITECT_PROJECT_DIR"] = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    try:
        os.execv(binary, [binary] + argv)
    except OSError as e:
        print(f"architect-mcp.py: cannot exec {binary}: {type(e).__name__}: {e}", file=sys.stderr)
        return 127


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
