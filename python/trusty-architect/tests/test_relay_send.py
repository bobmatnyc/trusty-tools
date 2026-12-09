"""Tests for relay.sh's send mechanics (#13061): the opt-in stamp (--stamp,
--task), both target forms, the busy wait (--no-wait, --wait-max, its own
give-up exit code), the over-length brief file and the --check dry run.

Stubs only: `tmux` from test_relay.Stub, plus `sleep` (logs, returns at once)
and `date` (a fixed clock) first on PATH. No tmux server, no daemon, no real
wait. The owner name comes from a stub ARCHITECT_CONFIG file and brief files
go to a tmp RELAY_BRIEF_DIR, so nothing touches the operator's instance."""
import json
import os
import re

import pytest

from test_relay import MARK, RELAY, TEXT, Stub, box

HERE = os.path.dirname(os.path.abspath(__file__))
BUSY = open(os.path.join(HERE, "fixtures", "input_state_busy", "spinner-empty-box.txt"),
            encoding="utf-8").read()
ROOT = os.path.dirname(HERE)   # the Architect root: the parent of scripts/

GAVE_UP = 4          # relay.sh's own exit code: the box stayed busy for the whole wait
POLL_S = 15
DEFAULT_WAIT_S = 105
LIMIT = 600

BODY = "Architect answer: merge on green (basis: CI green)"
STAMP = "[Ada Architect 08:41Z]"
STAMPED = f"{STAMP} {BODY}"
SUPERVISOR = "[Ada supervisor 13:18Z] the old marker"

SLEEP_STUB = '#!/bin/sh\necho "$*" >> "{dir}/sleep.log"\nexit 0\n'
DATE_STUB = """#!/bin/sh
case "$*" in
  *%Y-%m-%d*) echo 2026-12-09 ;;
  *%H:%M:%SZ*) echo 08:41:30Z ;;
  *%H:%MZ*) echo 08:41Z ;;
  *) exec /bin/date "$@" ;;
esac
"""


class SendStub(Stub):
    """test_relay.Stub plus a stub sleep, a fixed date, an owner name and a brief dir."""

    def __init__(self, tmp_path, captures, owner="Ada"):
        super().__init__(tmp_path, captures)
        for name, body in (("sleep", SLEEP_STUB.format(dir=self.dir)), ("date", DATE_STUB)):
            path = self.dir / "bin" / name
            path.write_text(body)
            path.chmod(0o755)
        self.config = tmp_path / "architect.json"
        self.config.write_text(json.dumps({"owner_name": owner}))
        self.briefs = tmp_path / "instance" / "local" / "briefs"   # created on demand

    def send(self, *args, env_extra=None):
        env = {"ARCHITECT_CONFIG": str(self.config), "RELAY_BRIEF_DIR": str(self.briefs)}
        env.update(env_extra or {})
        return self.run(RELAY, *args, env_extra=env)

    def poll_sleeps(self):
        log = self.dir / "sleep.log"
        lines = log.read_text().splitlines() if log.exists() else []
        return [int(x) for x in lines if x != "1"]   # `sleep 1` is the wait after typing

    def captures(self):
        return [c for c in self.calls() if c.startswith("capture-pane")]


def sent(text, target="tm-api"):
    return [f"send-keys -t ={target}: -l {text}", f"send-keys -t ={target}: Enter"]


# --- the stamp is opt-in ---------------------------------------------------------

def test_no_flag_keeps_refusing_a_markerless_body(tmp_path):
    stub = SendStub(tmp_path, [box(), box(STAMPED)])
    out = stub.send("tm-api", BODY)
    assert out.returncode == 1 and "NO-MARKER" in out.stdout, out
    assert stub.calls() == []


@pytest.mark.parametrize("owner,stamp", [("Ada", STAMP), ("", "[Architect 08:41Z]")])
def test_stamp_prepends_the_owner_marker_and_the_send_time(tmp_path, owner, stamp):
    stub = SendStub(tmp_path, [box(), box(f"{stamp} {BODY}")], owner=owner)
    out = stub.send("--stamp", "tm-api", BODY)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.sends() == sent(f"{stamp} {BODY}")


def test_task_stamps_and_appends_the_task_id(tmp_path):
    text = f"{STAMPED} Task: zz-T0x"
    stub = SendStub(tmp_path, [box(), box(text)])
    stub.task_ref_mode("refuse")   # the NO-TASK check reads the final text, Task line included
    out = stub.send("--task", "zz-T0x", "tm-api", BODY)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.sends() == sent(text)


def test_stamp_without_a_task_still_meets_the_no_task_check(tmp_path):
    stub = SendStub(tmp_path, [box(), box(STAMPED)])
    stub.task_ref_mode("refuse")
    out = stub.send("--stamp", "tm-api", BODY)
    assert out.returncode == 1 and "tm-api NO-TASK" in out.stdout, out
    assert stub.calls() == []


@pytest.mark.parametrize("flags,suffix", [([], ""), (["--stamp"], ""), (["--task", "zz-T0x"], " Task: zz-T0x")])
def test_a_body_with_a_valid_marker_passes_with_no_second_stamp(tmp_path, flags, suffix):
    stub = SendStub(tmp_path, [box(), box(TEXT + suffix)])
    out = stub.send(*flags, "tm-api", TEXT)
    assert out.returncode == 0, out
    assert stub.sends() == sent(TEXT + suffix)   # exactly TEXT: no second marker in front


@pytest.mark.parametrize("flags", [[], ["--stamp"], ["--task", "zz-T0x"]])
def test_a_supervisor_marker_is_refused_in_every_mode(tmp_path, flags):
    stub = SendStub(tmp_path, [box(), box(SUPERVISOR)])
    out = stub.send(*flags, "tm-api", SUPERVISOR)
    assert out.returncode == 1 and "NO-MARKER" in out.stdout, out
    assert stub.calls() == []


@pytest.mark.parametrize("target", ["tm-api", "=tm-api:"])
def test_a_bare_name_and_the_exact_target_reach_the_same_pane(tmp_path, target):
    stub = SendStub(tmp_path, [box(), box(TEXT)])
    out = stub.send(target, TEXT)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.sends() == sent(TEXT)
    assert all("-t =tm-api:" in c for c in stub.captures())


# --- the busy wait ---------------------------------------------------------------

def test_a_busy_box_is_polled_every_15s_then_sent(tmp_path):
    stub = SendStub(tmp_path, [BUSY, BUSY, box(), box(TEXT)])
    out = stub.send("tm-api", TEXT)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    assert stub.poll_sleeps() == [POLL_S, POLL_S]
    assert stub.sends() == sent(TEXT)


def test_no_wait_makes_exactly_one_attempt(tmp_path):
    stub = SendStub(tmp_path, [BUSY, box(), box(TEXT)])
    out = stub.send("--no-wait", "tm-api", TEXT)
    assert out.returncode == GAVE_UP and "tm-api BUSY" in out.stdout, out
    assert len(stub.captures()) == 1 and stub.poll_sleeps() == []
    assert stub.sends() == []


def test_the_default_wait_gives_up_inside_a_120s_timeout_with_its_own_code(tmp_path):
    stub = SendStub(tmp_path, [BUSY])
    out = stub.send("tm-api", TEXT)
    assert out.returncode == GAVE_UP and out.returncode not in (0, 1, 2, 3), out
    assert "tm-api BUSY" in out.stdout and "nothing typed" in out.stdout, out
    assert sum(stub.poll_sleeps()) == DEFAULT_WAIT_S < 120
    assert len(stub.captures()) == DEFAULT_WAIT_S // POLL_S + 1
    assert stub.sends() == []


def test_wait_max_raises_the_budget(tmp_path):
    stub = SendStub(tmp_path, [BUSY])
    out = stub.send("--wait-max", "300", "tm-api", TEXT)
    assert out.returncode == GAVE_UP, out
    assert sum(stub.poll_sleeps()) == 300 and len(stub.captures()) == 21


@pytest.mark.parametrize("value", ["abc", "-1", "1.5"])
def test_a_bad_wait_max_is_a_usage_error(tmp_path, value):
    stub = SendStub(tmp_path, [box()])
    out = stub.send("--wait-max", value, "tm-api", TEXT)
    assert out.returncode == 2, out
    assert stub.calls() == []


def test_a_typed_box_is_still_refused_at_once(tmp_path):
    stub = SendStub(tmp_path, [box("a draft the owner typed")])
    out = stub.send("tm-api", TEXT)
    assert out.returncode == 1 and out.stdout.startswith("tm-api SKIP input=typed"), out
    assert stub.poll_sleeps() == [] and stub.sends() == []


# --- over the length limit -------------------------------------------------------

def long_text(n):
    """A marked relay exactly `n` characters long."""
    head = f"{MARK} Architect answer: ship the relay brief "
    return head + "x" * (n - len(head))


def test_a_body_at_the_limit_is_typed_inline(tmp_path):
    text = long_text(LIMIT)
    stub = SendStub(tmp_path, [box(), box(text)])
    out = stub.send("tm-api", text)
    assert out.returncode == 0, out
    assert stub.sends() == sent(text)
    assert not stub.briefs.exists()


@pytest.mark.parametrize("flags,suffix", [([], ""), (["--task", "zz-T0x"], " Task: zz-T0x")])
def test_a_body_over_the_limit_is_sent_as_a_brief_path(tmp_path, flags, suffix):
    text = long_text(LIMIT + 1)
    stub = SendStub(tmp_path, [box(), box(f"{MARK} brief path")])
    out = stub.send(*flags, "tm-api", text)
    assert out.returncode == 0 and out.stdout.startswith("tm-api sent "), out
    typed = stub.sends()[0]
    m = re.fullmatch(rf"send-keys -t =tm-api: -l {re.escape(MARK)} (\S+){re.escape(suffix)}", typed)
    assert m, typed
    path = m.group(1)
    assert os.path.isabs(path) and os.path.dirname(path) == str(stub.briefs), path
    assert os.path.basename(path).startswith("2026-12-09-") and path.endswith(".md"), path
    with open(path, encoding="utf-8") as f:
        assert f.read() == text + suffix + "\n"


# --- --check ---------------------------------------------------------------------

def test_check_reports_the_stamped_text_and_types_nothing(tmp_path):
    stub = SendStub(tmp_path, [box()])
    out = stub.send("--check", "--stamp", "tm-api", BODY)
    assert out.returncode == 0, out
    assert out.stdout.startswith("tm-api CHECK ") and STAMPED in out.stdout, out
    assert stub.sends() == []


@pytest.mark.parametrize("body,code,word", [(BODY, 1, "NO-MARKER"), (TEXT, GAVE_UP, "BUSY")])
def test_check_reports_a_refusal_with_the_same_code_and_never_waits(tmp_path, body, code, word):
    stub = SendStub(tmp_path, [BUSY])
    out = stub.send("--check", "tm-api", body)
    assert out.returncode == code and word in out.stdout, out
    assert stub.sends() == [] and stub.poll_sleeps() == []


def test_check_names_the_default_brief_path_and_writes_nothing(tmp_path):
    stub = SendStub(tmp_path, [box()])
    briefs = os.path.join(ROOT, "local", "briefs")
    before = sorted(os.listdir(briefs)) if os.path.isdir(briefs) else None
    out = stub.send("--check", "tm-api", long_text(LIMIT + 1), env_extra={"RELAY_BRIEF_DIR": ""})
    assert out.returncode == 0, out
    assert f"{MARK} {briefs}/2026-12-09-" in out.stdout, out
    assert stub.sends() == []
    assert (sorted(os.listdir(briefs)) if os.path.isdir(briefs) else None) == before


# --- error arms (#13061 critic round) ----------------------------------------------

# A `date` that fails for the marker time only; every other format runs the real one.
DATE_FAILS_STUB = """#!/bin/sh
case "$*" in
  *%H:%MZ*) exit 1 ;;
  *) exec /bin/date "$@" ;;
esac
"""


def test_a_failing_date_never_types_a_timeless_marker(tmp_path):
    stub = SendStub(tmp_path, [box(), box(f"[Ada Architect ] {BODY}")])
    (stub.dir / "bin" / "date").write_text(DATE_FAILS_STUB)
    out = stub.send("--stamp", "tm-api", BODY)
    assert out.returncode == 1 and "tm-api STAMP date failed; nothing typed" in out.stdout, out
    assert stub.sends() == []


@pytest.mark.parametrize("config,why", [
    ("{not json", "owner-name"),               # architect_config.py owner-name exits 2
    (json.dumps({"owner_name": "Ada3"}), "not a marker name"),
])
def test_an_unusable_owner_name_refuses_the_stamp(tmp_path, config, why):
    stub = SendStub(tmp_path, [box(), box(STAMPED)])
    stub.config.write_text(config)
    out = stub.send("--stamp", "tm-api", BODY)
    assert out.returncode == 1 and "tm-api STAMP" in out.stdout and why in out.stdout, out
    assert stub.sends() == []


def test_an_unwritable_brief_dir_types_nothing(tmp_path):
    blocker = tmp_path / "a-file"
    blocker.write_text("")
    stub = SendStub(tmp_path, [box(), box(f"{MARK} brief path")])
    out = stub.send("tm-api", long_text(LIMIT + 1), env_extra={"RELAY_BRIEF_DIR": str(blocker / "briefs")})
    assert out.returncode == 1 and "tm-api BRIEF-WRITE-FAILED" in out.stdout, out
    assert stub.sends() == []


# Runs the base stub after creating, on the first capture only, the file named in "{dir}/race".
RACE_TMUX = """#!/bin/sh
if [ "$1" = capture-pane ] && [ -f "{dir}/race" ]; then
  target=$(cat "{dir}/race"); rm -f "{dir}/race"; echo "another relay's brief" > "$target"
fi
exec "{dir}/tmux-base" "$@"
"""


def test_a_brief_name_taken_during_the_wait_is_never_overwritten(tmp_path):
    text = long_text(LIMIT + 1)
    stub = SendStub(tmp_path, [box(), box(f"{MARK} brief path")])
    probe = stub.send("--check", "tm-api", text)   # learn the name the relay will pick
    first = re.search(r"would write (\S+\.md)", probe.stdout).group(1)
    stub.briefs.mkdir(parents=True)
    (stub.dir / "n").unlink()                      # restart the capture sequence
    (stub.dir / "bin" / "tmux").rename(stub.dir / "tmux-base")
    race = stub.dir / "bin" / "tmux"
    race.write_text(RACE_TMUX.format(dir=stub.dir))
    race.chmod(0o755)
    (stub.dir / "race").write_text(first)          # a concurrent relay takes it mid-wait
    out = stub.send("tm-api", text)
    assert out.returncode == 0, out
    with open(first, encoding="utf-8") as f:
        assert f.read() == "another relay's brief\n"
    path = re.search(r" -l \S+ \S+ \S+ (\S+\.md)", stub.sends()[0]).group(1)
    assert path == first[:-len(".md")] + "-2.md", stub.sends()
    with open(path, encoding="utf-8") as f:
        assert f.read() == text + "\n"
