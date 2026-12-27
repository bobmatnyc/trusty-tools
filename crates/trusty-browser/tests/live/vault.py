"""An isolated secrets service for the live harness (#14102).

Why: `page_headers` takes its value from the vault. The owner's vaults are in the login Keychain, and a client that
finds no secrets service starts the installed one, which would open that Keychain.
What: [`VaultStack`] is [`Stack`] with a real `trusty-secrets` started by scripts/sandbox_secrets_console.sh, the only
sanctioned way (docs/reference/sandbox-launchers.md). The launcher sets TRUSTY_SANDBOX=1, under which the service
opens its `file` backend and no other (crates/trusty-secrets/src/server/router.rs `State::open`). [`check_vault`]
refuses a run that could reach another service.

Real: the service and its socket, the project and scope lookup, the grant the MCP server mints for the broker's pid,
the broker's one-shot read, and both binaries' own way of finding the socket, which is $HOME.
Fake, besides the list in stack.py:
- The value's storage: a 0600 file in the run's directory instead of the Keychain.
- trusty-console: the launcher demands one, so it gets a script that only sleeps. Nothing here talks to a console.
- The MCP server may not start a secrets service (TRUSTY_SECRETS_EXTERNAL=1).
The settings file with the listed sites is the one the launcher makes in its own home. `list_sites` writes it as the
user would, and the service reads it at each grant and each read. No site is listed until a test does so.
Processes: the launcher ends the service by its recorded pid. If the whole run is killed, the service exits after
IDLE seconds without a call, and the launcher with it.
Test: test_vault.py for the checks, test_page_headers_live.py for the whole.
"""

import base64
import contextlib
import hashlib
import json
import os
import socket
import ssl
import subprocess
from pathlib import Path
from urllib.parse import quote

from sandbox import SOCKET_PATH_MAX, Refused, Sandbox, bounded, until
from stack import LOOPBACK, ORIGIN, RESOLVER, Stack

LAUNCHER = Path(__file__).resolve().parents[4] / "scripts" / "sandbox_secrets_console.sh"
EXTERNAL = "TRUSTY_SECRETS_EXTERNAL"  # crates/trusty-secrets/src/server/client.rs SECRETS_EXTERNAL_ENV
SANDBOX_VARIABLES = (b"TRUSTY_SANDBOX", b"TRUSTY_DATA_DIR_OVERRIDE")
PROJECT = "trusty-sandbox/sandbox-1"  # from the origin the launcher gives its first project
VAULT = f"trusty/{PROJECT}"
IDLE = 900
STUB = "#!/bin/sh\nwhile :; do /bin/sleep 1; done\n"
RULES = "async () => (await chrome.declarativeNetRequest.getSessionRules()).length"
# The one change to Chrome's behavior in the browser (#14102 N1). The next call that adds rules is kept back and never
# answered; `lateSet` later hands that same call to Chrome. Every other call, and the kept one once it is handed over,
# is Chrome's own function.
KEEP_NEXT_SET = """() => {
  const dnr = chrome.declarativeNetRequest, own = dnr.updateSessionRules, real = own.bind(dnr);
  dnr.updateSessionRules = change => {
    if (!change.addRules) return real(change);
    dnr.updateSessionRules = own;
    globalThis.lateSet = async () => { await real(change); return Date.now(); };
    return new Promise(() => {});
  };
}"""
LATE_SET = "() => lateSet()"
HAS_LATE_SET = "() => typeof lateSet === 'function'"
ALARM = "async () => (await chrome.alarms.get('reconnect')).scheduledTime"  # extension/worker.js creates it
HELD = "async () => Object.keys((await chrome.storage.local.get('header_tabs')).header_tabs ?? {}).map(Number)"


class Hidden(str):
    """A text that a failed assertion or an error message does not show, since both print a `repr`."""

    def __repr__(self):
        return "<hidden>"


class VaultSandbox(Sandbox):
    """[`Sandbox`] whose home is the launcher's `<dir>/home`, so both binaries find the launcher's socket there."""

    build = "cargo build -p trusty-browser -p trusty-secrets --bins --features test-seams"

    def __init__(self):
        super().__init__()
        self.vault = self.root / "vault"
        self.home.rmdir()
        self.home = self.vault / "home"
        for made in (self.vault, self.home):
            made.mkdir(mode=0o700)
        self.secrets_bin = self.bin / "trusty-secrets"
        self.service = self.home / ".trusty-tools" / "trusty-secrets"
        self.secrets_socket = self.service / "secrets.sock"
        self.settings = self.home / ".trusty-tools" / "trusty-common" / "config.yaml"

    def binaries(self):
        return [*super().binaries(), self.secrets_bin]

    def paths(self):
        return [*super().paths(), self.vault, self.service, self.secrets_socket, self.settings]

    def mcp_environment(self):
        return self.environment(**{EXTERNAL: "1"})


def check_vault(box):
    """Raise [`Refused`] unless the secrets service and its clients stay inside `box`. Runs before either starts."""
    if box.mcp_environment() != box.environment(**{EXTERNAL: "1"}):
        raise Refused(f"the MCP server could start the installed secrets service: {EXTERNAL} must be 1")
    # Both binaries dial $HOME/.trusty-tools/trusty-secrets/secrets.sock. The launcher gives the broker `box.home`.
    for home in (box.mcp_environment()["HOME"], str(box.home)):
        if Path(home) / ".trusty-tools/trusty-secrets/secrets.sock" != box.secrets_socket:
            raise Refused(f"HOME is {home}, so a process would dial another secrets service")
    if os.path.lexists(box.secrets_socket):
        raise Refused(f"{box.secrets_socket} already exists: it may belong to a running service")
    if len(os.fsencode(box.secrets_socket)) > SOCKET_PATH_MAX:
        raise Refused(f"{box.secrets_socket} is longer than a Unix socket path may be")
    built = box.secrets_bin.read_bytes()
    if not all(name in built for name in SANDBOX_VARIABLES):
        raise Refused(f"{box.secrets_bin.name} has no sandbox mode and could open the login Keychain: run `{box.build}`")


def set_secret(sock, project, key, value):
    """`secrets.set` as `tm secrets set` sends it: one JSON-RPC line, then a half-close. No error shows the value."""
    params = {"project": str(project), "vault": VAULT, "key": key, "value": value}
    frame = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "secrets.set", "params": params}) + "\n"
    with socket.socket(socket.AF_UNIX) as wire:
        wire.settimeout(30)
        wire.connect(str(sock))
        wire.sendall(frame.encode())
        wire.shutdown(socket.SHUT_WR)
        answer = b""
        while not answer.endswith(b"\n"):
            part = wire.recv(65536)
            if not part:
                break
            answer += part
    reply = json.loads(answer)
    if not (reply.get("result") or {}).get("outcome"):
        raise Refused(f"the sandbox's secrets service did not store {key}: {reply.get('error')}")


def holding(paths, texts):
    """The files among `paths` that hold one of `texts`, plain, percent-encoded or in base64."""
    needles = {form for text in texts for form in (text.encode(), quote(text, safe="").encode(),
                                                   base64.b64encode(text.encode()).rstrip(b"="))}
    found = []
    for path in paths:
        with contextlib.suppress(FileNotFoundError):  # Chromium removes files while this reads
            if path.is_file() and not path.is_symlink() and any(n in path.read_bytes() for n in needles):
                found.append(str(path))
    return found


class VaultStack(Stack):
    """[`Stack`] with a secrets service that holds `secrets` ({key: value}) for the project the agent works in."""

    make_box = VaultSandbox
    # Any name under .localhost is this machine to Chromium. Only https may use one (trusty-secrets `SiteOrigin`).
    reach = [*LOOPBACK, "https://*.localhost/*"]
    resolver = RESOLVER + ", EXCLUDE *.localhost"

    def __init__(self, secrets, unsaid=()):
        """`unsaid`: texts beside the values that no output may hold."""
        super().__init__()
        self.secrets, self.unsaid, self.launcher = secrets, [*secrets.values(), *unsaid], None

    # --- the secrets service ---

    def project(self):
        return self.box.vault / "projects" / "sandbox-1"

    def _start_services(self):
        box, path = self.box, self.box.logs / "secrets.log"
        check_vault(box)
        stub = box.bin / "console-stub"
        stub.write_text(STUB)
        stub.chmod(0o700)
        with open(path, "wb") as log:
            self.launcher = subprocess.Popen(
                ["/bin/bash", str(LAUNCHER), "--secrets-bin", str(box.secrets_bin), "--console-bin", str(stub),
                 "--dir", str(box.vault), "--projects", "1", "--idle-secs", str(IDLE)],
                env=box.environment(), stdin=subprocess.DEVNULL, stdout=log, stderr=log, cwd=box.root)

        def exited():
            return self.launcher.poll() is not None and f"it exited with {self.launcher.returncode}"
        until("the launcher to start the secrets service", 30,
              lambda: "started trusty-secrets pid" in path.read_text(errors="replace"), exited)
        until("the secrets socket", 5, box.secrets_socket.is_socket, exited)
        for key, value in self.secrets.items():
            set_secret(box.secrets_socket, self.project(), key, value)
        stored = holding(self.values(), self.secrets.values())
        if len(stored) != len(self.secrets):
            raise Refused("the secrets service did not write its values into this run's directory")
        self._make_certificate()

    def list_sites(self, sites):
        """Let each key of `sites` ({key: [origin]}) go to its origins and to no other; what was listed before goes."""
        settings = self.box.settings
        if not settings.is_file():
            raise Refused(f"the launcher made no {settings}, so the service reads its sites elsewhere")
        # JSON is YAML too.
        settings.write_text(json.dumps({"secrets": {"default_backend": "file", "header_sites": {PROJECT: sites}}}))

    def _stop_services(self, attempt):
        if self.launcher is None:
            return

        def stop():
            self.launcher.terminate()  # its trap ends the service and the stub by their recorded pids
            self.launcher.wait()
            left = list(self.box.vault.glob("*.pid"))  # a pidfile goes only once its process is dead
            assert not left, f"the launcher left {left}: {(self.box.logs / 'secrets.log').read_text()[-1500:]}"
        attempt("the secrets launcher to stop its children", 45, stop)

    def values(self):
        return [p for p in (self.box.service / "values").rglob("*") if p.is_file()]

    def leaks(self):
        """Every place that shows a value: files of the run outside the vault's own, and MCP output."""
        box, stored = self.box, set(self.values())
        files = [p for top in (box.state, box.logs, box.tmp, box.profile, box.vault) for p in top.rglob("*")
                 if p not in stored]
        found = holding(files, self.unsaid)
        output = b"".join(line for agent in self.agents for line in agent.output).decode()
        return found + ["MCP output" for text in self.unsaid if text in output]

    # --- https pages ---

    def _make_certificate(self):
        """A key and certificate for this run. Chromium is told to accept this one key; no trust store changes."""
        box = self.box
        key, cert = box.root / "page-key.pem", box.root / "page-cert.pem"

        def openssl(*args):
            return subprocess.run(["/usr/bin/openssl", *args], env=box.environment(), cwd=box.root, check=True,
                                  timeout=20, stdin=subprocess.DEVNULL, capture_output=True).stdout
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=live test",
                "-keyout", str(key), "-out", str(cert))
        public = openssl("x509", "-in", str(cert), "-noout", "-pubkey").decode()
        der = base64.b64decode("".join(line for line in public.splitlines() if not line.startswith("-----")))
        self.pin = base64.b64encode(hashlib.sha256(der).digest()).decode()
        self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.tls.load_cert_chain(cert, key)

    def browser_args(self):
        return [f"--ignore-certificate-errors-spki-list={self.pin}"]

    # --- the extension's worker ---

    def worker(self):
        """The running extension worker, or None."""
        return next((w for w in self.context.service_workers if w.url == ORIGIN + "/worker.js"), None)

    def ask_worker(self, script):
        with bounded("the extension's worker to answer", 30):
            return self.worker().evaluate(script)

    def rules(self):
        """How many header rules Chromium holds; a set makes two."""
        return self.ask_worker(RULES)

    def links(self):
        """The running native hosts as {(pid, start time)}: one for each port the extension holds to the broker."""
        sock = str(self.box.state / "service.sock")
        return {key for key, command in self.processes.note().items() if " native-host " in command and sock in command}

    def reconnected(self):
        """Wait until the worker has a port to the broker again."""
        until("the worker to connect again", 60, lambda: not self.call("browser_tabs")[0])

    def restart_worker(self, page):
        """Stop the extension's worker as Chrome does, wake it with the popup's message, and return the open popup.

        Chromium's own status events show the stop and the new run. Playwright cannot: its session keeps the stopped
        worker's target, so `worker()` stays the old one and answers no more. `page`: any open page, whose events run.
        """
        script, history = ORIGIN + "/worker.js", []
        cdp = self.context.new_cdp_session(page)
        cdp.on("ServiceWorker.workerVersionUpdated",
               lambda event: history.extend(v["runningStatus"] for v in event["versions"] if v["scriptURL"] == script))

        def seen(status, after=0):
            page.wait_for_timeout(50)
            return status in history[after:]
        with bounded("the extension's worker to restart", 90):
            cdp.send("ServiceWorker.enable")
            until("the running worker", 10, lambda: seen("running"))
            cdp.send("ServiceWorker.stopAllWorkers")
            until("the extension's worker to stop", 15, lambda: seen("stopped"))
            stopped = history.index("stopped")
            popup = self.context.new_page()
            popup.goto(ORIGIN + "/setup.html")
            until("a new run of the worker", 30, lambda: seen("running", stopped))
        self.reconnected()
        print(f"live harness: the extension's worker was {', '.join(history)}")
        return popup

    def disconnect_popup(self):
        """Click Disconnect in the popup, which ends this browser's grants."""
        page = self.context.new_page()
        page.goto(ORIGIN + "/setup.html")
        page.locator("#disconnect").click()
        page.locator("#connect").wait_for(state="visible")
        page.close()
