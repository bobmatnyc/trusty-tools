"""#14005: il_check.py, the poller's daily check: every live session has a readable Intent Ledger, and the shown goals equal it.

Every test builds its own Architect directory and gives the clock and the tmux answer; none reaches a real tmux server,
home folder or ledger.
"""
import importlib.util
import json
import os
import shutil
import subprocess
import threading

import pytest

import dashboard_harness_base as base
import dashboard_il as dil
import il_check as ic

SCRIPTS = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "scripts")
NOON = 1792584000          # 12:00 of a UTC day
DAY = 86400
LEDGER = {"schema": 1, "code": "al", "v": 0, "config": {}, "goals": [], "items": [], "tasks": [], "next": {}}


def _load(name, file):
    spec = importlib.util.spec_from_file_location(name, os.path.join(SCRIPTS, file))
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


@pytest.fixture(autouse=True)
def _on_with_one_fake_server(monkeypatch, tmp_path):
    monkeypatch.delenv("IL_CHECK", raising=False)
    monkeypatch.setenv("TMUX_SOCKET", str(tmp_path / "no.sock"))   # pins one server: no socket directory is listed


@pytest.fixture
def root(tmp_path):
    """An Architect directory with one known project, alpha, whose sessions tm-alpha and tm-beta have ledgers."""
    d = tmp_path / "architect"
    alpha = tmp_path / "alpha"
    (d / "local" / "projects").mkdir(parents=True)
    (d / "local" / "projects" / "roots.json").write_text(json.dumps({"alpha": str(alpha)}))
    put(alpha, "tm-alpha", "dbatg")
    put(alpha, "tm-beta", "datg")
    return str(d)


def put(project, session, store, text=None):
    p = os.path.join(str(project), ".trusty-mpm", store, session)
    os.makedirs(p, exist_ok=True)
    with open(os.path.join(p, "state.json"), "w") as f:
        f.write(json.dumps(LEDGER) if text is None else text)


def tmux(*names, rc=0, err=""):
    """A tmux whose sessions are `names`, each at a shell in a directory outside every known project."""
    def run(argv, **kw):
        row = "{}\t11\t/nowhere\n" if "path" in argv[-1] else "{}\tzsh\n" if "list-panes" in argv else "{}\n"
        return subprocess.CompletedProcess(argv, rc, "".join(row.format(n) for n in names), err)
    return run


def go(root, now=NOON, run=None, **kw):
    run = run or tmux("tm-alpha", "tm-beta")
    return ic.step(root, now=now, checks=lambda r, t: ic.run_checks(r, t, run), **kw)


def path(root):
    return os.path.join(root, "local", "il-check.json")


def shown(root, now=NOON):
    """`daily_check` as GET /api/il returns it."""
    return dil.aggregate({}, os.path.join(root, "local", "il-schedule.json"), os.path.join(root, "local", "il"), now)["daily_check"]


def test_every_live_session_with_a_ledger_is_ok(root):
    assert shown(root)["status"] == "never"
    go(root)
    got = shown(root, NOON + 60)
    assert (got["status"], got["at"], got["age_s"], got["sessions"], got["findings"]) == (
        "ok", ic._utc(NOON).strftime(ic.TIME), 60, 2, [])
    assert os.listdir(os.path.join(root, "local")).count("il-check.json") == 1
    assert not [n for n in os.listdir(os.path.join(root, "local")) if ".tmp" in n]


def test_a_live_session_without_a_readable_ledger_fails(root, tmp_path):
    put(tmp_path / "alpha", "tm-beta", "datg", json.dumps(LEDGER)[:30])
    put(tmp_path / "alpha", "tm-not-running", "dbatg", "{cut")            # not live: no finding
    go(root, run=tmux("tm-alpha", "tm-beta", "tm-lost", "tm-architect-poll", "other"))
    got = shown(root)
    assert got["status"] == "failed"
    assert [(f["check"], f["session"]) for f in got["findings"]] == [("ledgers", "tm-beta"), ("ledgers", "tm-lost")]
    assert "unreadable" in got["findings"][0]["problem"] and "no ledger" in got["findings"][1]["problem"]


def test_a_tmux_server_that_cannot_be_read_is_unknown(root, monkeypatch):
    def absent(argv, **kw):
        raise FileNotFoundError("tmux")
    for i, run in enumerate((absent, tmux(rc=1, err="permission denied"))):
        go(root, NOON + i * DAY, run)
        got = shown(root, NOON + i * DAY)
        assert (got["status"], bool(got["error"])) == ("unknown", True)
    # one of two servers: what the readable one shows is still checked, and the result stays unknown
    monkeypatch.delenv("TMUX_SOCKET")
    monkeypatch.setattr(base.fleet_poll_io, "socket_dir", lambda: "/nonexistent")
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", lambda d, unread: ["tm-ws-a"])
    def one_down(argv, **kw):
        return tmux(rc=1, err="permission denied")(argv) if "-L" in argv else tmux("tm-alpha", "tm-lost")(argv)
    go(root, NOON + 2 * DAY, one_down)
    got = shown(root, NOON + 2 * DAY)
    assert (got["status"], [f["session"] for f in got["findings"]]) == ("unknown", ["tm-lost"])


def test_a_result_older_than_a_day_and_the_margin_is_missed(root):
    go(root)
    assert shown(root, NOON + DAY + ic.MARGIN_S)["status"] == "ok"
    late = shown(root, NOON + DAY + ic.MARGIN_S + 1)
    assert (late["status"], late["result"], late["age_s"]) == ("missed", "ok", DAY + ic.MARGIN_S + 1)


def test_a_restarted_poller_neither_repeats_nor_skips_a_day(root):
    def poller(now):
        """One cycle of a poller process started just now: nothing is kept in memory."""
        fresh, ran = _load("il_check_restarted", "il_check.py"), []
        fresh.step(root, now=now, checks=lambda r, t: ran.append(t) or fresh._doc(t, "ok", "", 0, []))
        return len(ran)
    midnight = NOON + DAY // 2
    assert [poller(t) for t in (NOON, NOON + 60, midnight - 1)] == [1, 0, 0]
    assert [poller(t) for t in (midnight, midnight + 60, midnight + DAY - 1)] == [1, 0, 0]
    assert [poller(t) for t in (midnight + 3 * DAY, midnight + 3 * DAY + 60)] == [1, 0]    # after days switched off


def test_a_check_that_raises_is_recorded_as_failed(root):
    def broken(r, t):
        raise RuntimeError("boom")
    lines = []
    assert ic.step(root, now=NOON, log=lines.append, checks=broken)["result"] == "failed"
    got = shown(root)
    assert got["status"] == "failed" and "RuntimeError: boom" in got["error"]
    assert "il-check failed" in lines[0]
    assert ic.step(root, now=NOON + 60, checks=broken) is None               # recorded: not run again that day


def test_a_result_that_cannot_be_saved_keeps_the_old_one_and_is_tried_again(root, monkeypatch):
    go(root)
    def full(*a):
        raise OSError("no space left")
    lines = []
    with monkeypatch.context() as m:
        m.setattr(ic.os, "replace", full)
        assert go(root, NOON + DAY, log=lines.append) is None
        go(root, NOON + DAY, log=full)                                       # a log that fails too stops nothing
    assert "no result saved" in lines[0]
    assert shown(root, NOON + DAY)["at"] == ic._utc(NOON).strftime(ic.TIME)
    assert not [n for n in os.listdir(os.path.join(root, "local")) if ".tmp" in n]
    assert go(root, NOON + DAY + 60)["result"] == "ok"


def fleet(*sessions, created=NOON - DAY):
    """A tmux whose sessions are (name, directory) pairs, all running claude; `created` is when they started."""
    def run(argv, **kw):
        rows = [f"{n}\t11\t{d}\n" if "path" in argv[-1] else f"{n}\tclaude\n" for n, d in sessions] if "list-panes" in argv else [f"{created} {n}\n" for n, _ in sessions]
        return subprocess.CompletedProcess(argv, 0, "".join(rows), "")
    return run


def problems(root, now=NOON):
    return [(f["check"], f["session"]) for f in shown(root, now)["findings"]]


def test_a_check_that_is_not_ok_is_repeated_the_same_day_after_an_hour(root, tmp_path):
    def unread(argv, **kw):
        raise FileNotFoundError("tmux")
    assert go(root, run=unread)["result"] == "unknown"                      # a short tmux fault
    assert go(root, NOON + ic.RETRY_S - 1) is None
    assert go(root, NOON + ic.RETRY_S)["result"] == "ok"
    assert go(root, NOON + 3 * ic.RETRY_S) is None                          # ok is final for the day
    (tmp_path / "alpha" / ".trusty-mpm" / "datg" / "tm-beta" / "state.json").write_text("{cut")
    assert go(root, NOON + DAY)["result"] == "failed"
    put(tmp_path / "alpha", "tm-beta", "datg")
    assert go(root, NOON + DAY + ic.RETRY_S)["result"] == "ok"


def test_a_new_session_has_a_grace_time_and_is_judged_after_it(root, tmp_path):
    live = fleet(("tm-alpha", tmp_path / "alpha"), ("tm-new", tmp_path / "alpha"), created=NOON - 60)
    go(root, run=live)
    got = shown(root)
    assert (got["status"], got["findings"], got["pending"]) == ("ok", [], ["tm-new"])
    assert ic.GRACE_S < ic.RETRY_S
    go(root, NOON + ic.RETRY_S, live)                                        # not left for the next day
    assert (shown(root, NOON + ic.RETRY_S)["status"], problems(root, NOON + ic.RETRY_S)) == ("failed", [("ledgers", "tm-new")])


def test_a_new_session_with_a_damaged_ledger_gets_no_grace(root, tmp_path):
    put(tmp_path / "alpha", "tm-new", "dbatg", "{cut")
    go(root, run=fleet(("tm-new", tmp_path / "alpha"), created=NOON - 60))
    assert (shown(root)["status"], problems(root)) == ("failed", [("ledgers", "tm-new")])


@pytest.mark.parametrize("answer", ["timeout", "refused", "no tabs", "no directory", "session not listed"])
def test_a_directory_answer_that_cannot_be_read_is_unknown(root, tmp_path, answer):
    """#14005: the sessions are listed, then their directories are not. By its name alone tm-x would pass with alpha's ledger."""
    beta = tmp_path / "beta"
    put(tmp_path / "alpha", "tm-x", "dbatg")
    put(beta, UUID, "dbatg")                                                 # tm-y's ledger, found only by its directory
    (tmp_path / "architect" / "local" / "projects" / "roots.json").write_text(json.dumps({"alpha": str(tmp_path / "alpha"), "beta": str(beta)}))
    listed = fleet(("tm-x", beta), ("tm-y", beta))

    def run(argv, **kw):
        if "path" not in argv[-1]:
            return listed(argv)
        if answer == "timeout":
            raise subprocess.TimeoutExpired(argv, 3)
        rows = {"refused": "", "no tabs": f"tm-x_11_{beta}\ntm-y_11_{beta}\n", "no directory": "tm-x\t11\t\ntm-y\t11\t\n", "session not listed": ""}[answer]
        return subprocess.CompletedProcess(argv, int(answer == "refused"), rows, "permission denied" if answer == "refused" else "")
    go(root, run=run)
    got = shown(root)
    assert (got["status"], got["findings"], "directory" in got["error"]) == ("unknown", [], True)
    assert go(root, NOON + ic.RETRY_S, listed)["result"] == "ok"             # tried again within the hour, not left for the day


@pytest.mark.parametrize("answer", ["no directory", "session not listed", "refused"])
def test_one_name_on_two_servers_with_one_unread_is_not_judged_and_not_ok(root, tmp_path, monkeypatch, answer):
    """#14244: tm-alpha runs on two servers. The default one gives its directory; the workspace one does not."""
    monkeypatch.delenv("TMUX_SOCKET")
    monkeypatch.setattr(base.fleet_poll_io, "socket_dir", lambda: "/nonexistent")
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", lambda d, unread: ["tm-ws-a"])
    alpha = tmp_path / "alpha"
    both = fleet(("tm-alpha", alpha), ("tm-beta", alpha))

    def run(argv, **kw):
        if "-L" not in argv or "path" not in argv[-1]:
            return both(argv)
        rows = {"no directory": f"tm-alpha\t11\t\ntm-beta\t11\t{alpha}\n", "session not listed": f"tm-beta\t11\t{alpha}\n", "refused": ""}[answer]
        return subprocess.CompletedProcess(argv, int(answer == "refused"), rows, "permission denied" if answer == "refused" else "")
    go(root, run=run)
    got = shown(root)
    assert (got["status"], got["findings"]) == ("unknown", [])
    named = got["error"].partition("not judged: ")[2]
    assert named == "tm-alpha" + (", tm-beta" if answer == "refused" else "")
    go(root, NOON + ic.RETRY_S, both)                                        # both servers read: as before
    got = shown(root, NOON + ic.RETRY_S)
    assert (got["status"], got["error"], got["sessions"]) == ("ok", "", 2)


@pytest.fixture
def two_servers(monkeypatch):
    """A tmux of two servers, the default and tm-ws-a. Each is (session list, programs, directories): the text it answers, None for a refusal,
    TIMEOUT for none in time. Programs may be a pair: the answers to the first and to the second time this server is asked for them."""
    monkeypatch.delenv("TMUX_SOCKET")
    monkeypatch.setattr(base.fleet_poll_io, "socket_dir", lambda: "/nonexistent")
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", lambda d, unread: ["tm-ws-a"])

    def build(default, workspace):
        left = [list(s[1]) if isinstance(s[1], tuple) else None for s in (default, workspace)]

        def run(argv, **kw):
            here = "-L" in argv
            kind = 0 if "list-sessions" in argv else 2 if "path" in argv[-1] else 1
            text = left[here].pop(0) if kind == 1 and left[here] is not None else (workspace if here else default)[kind]
            if text == TIMEOUT:
                raise subprocess.TimeoutExpired(argv, 3)
            return subprocess.CompletedProcess(argv, int(text is None), text or "", "permission denied" if text is None else "")
        return run
    return build


TIMEOUT = "timeout"
SILENT = (None, None, None)
READ = "tm-alpha\t11\t{alpha}\n"


@pytest.mark.parametrize("default, workspace, sessions, named", [
    # the session list is refused, the pane list still shows the session: without a directory it is named, whatever another server says
    ((None, "tm-alpha\tclaude\n", "tm-alpha\t11\t\n"), ("", "", ""), 1, "tm-alpha"),
    ((None, "tm-alpha\tclaude\n", "tm-alpha\t11\t\n"), SILENT, 1, "tm-alpha"),
    (("tm-alpha\n", "tm-alpha\tclaude\n", READ), (None, "tm-alpha\tclaude\n", "tm-alpha\t11\t\n"), 1, "tm-alpha"),
    (("tm-alpha\n", "tm-alpha\tclaude\n", "tm-alpha\t11\t\n"), (None, "tm-alpha\tclaude\n", READ), 1, "tm-alpha"),
    ((None, None, None), (None, "tm-alpha\tclaude\n", None), 1, "tm-alpha"),
    (("tm-alpha\n", "tm-alpha\tclaude\n", READ), (None, "tm-alpha\tclaude\n", None), 1, "tm-alpha"),
    # with its directory it is judged, so it is not named
    ((None, "tm-alpha\tclaude\n", READ), ("", "", ""), 1, ""),
    # without the prefix: an agent program makes it a session, a shell or no program does not
    ((None, "review\tclaude\nscratch\tzsh\ndead\t\n", "review\t11\t\nscratch\t11\t\ndead\t11\t\n"), ("", "", ""), 1, "review"),
    # the program was not read: it may be an agent, so it is named; a session tm made needs no program
    (("review\ntm-alpha\n", None, "review\t11\t{alpha}\n" + READ), ("", "", ""), 2, "review"),
    (("review\n", "review_claude\n", "review\t11\t{alpha}\n"), ("scratch\n", "scratch\tzsh\n", "scratch\t11\t/x\n"), 1, "review"),
    # the Architect's poller is no session to judge; a server that answers nothing shows no name
    ((None, "tm-architect-poll\tbash\n", "tm-architect-poll\t11\t\n"), ("", "", ""), 0, ""),
    (SILENT, SILENT, 0, ""),
    (("tm-alpha\nscratch\n", "tm-alpha\tclaude\nscratch\tzsh\n", READ), SILENT, 1, "")])
def test_each_session_an_answer_shows_and_that_was_not_read_is_named(root, tmp_path, two_servers, default, workspace, sessions, named):
    """#14244: a server may refuse one question and answer another; what any answer shows counts."""
    fill = [tuple(t and t.replace("{alpha}", str(tmp_path / "alpha")) for t in s) for s in (default, workspace)]
    go(root, run=two_servers(*fill))
    got = shown(root)
    assert (got["status"], got["findings"], got["sessions"]) == ("unknown", [], sessions)
    assert "a tmux server" in got["error"] and got["error"].partition("not judged: ")[2] == named


@pytest.mark.parametrize("lost", [None, TIMEOUT])
@pytest.mark.parametrize("listed, first, second, named", [
    ("lost", "tm-x\tclaude\n", "lost", "tm-x"),
    ("lost", "review\tclaude\n", "lost", "review"),
    ("lost", "review\tzsh\n", "lost", ""),                                    # the one answer says a plain shell
    ("lost", "review\tzsh\nreview\tclaude\n", "lost", "review"),
    ("review\n", "review\tzsh\n", "lost", ""),
    ("lost", "review\tclaude\n", "review\tzsh\n", "review"),                 # the two differ: either answer makes it an agent's
    ("lost", "review\tzsh\n", "review\tclaude\n", "review"),
    ("lost", "tm-x\tclaude\n", "", "tm-x"),
    ("", "tm-x\tclaude\n", "lost", "tm-x")])                                 # started after the list; only its directory was lost
def test_a_session_only_the_first_program_answer_shows_is_named(root, tmp_path, two_servers, lost, listed, first, second, named):
    """#14244: tm-ws-a answers the first program question and loses its directories. The healthy server's `scratch` makes that question asked."""
    healthy = ("tm-alpha\nscratch\n", "tm-alpha\tclaude\nscratch\tzsh\n", f"tm-alpha\t11\t{tmp_path / 'alpha'}\nscratch\t11\t/x\n")
    listed, second = (lost if t == "lost" else t for t in (listed, second))
    go(root, run=two_servers(healthy, (listed, (first, second), lost)))
    got = shown(root)
    assert (got["status"], got["findings"], got["sessions"]) == ("unknown", [], 2 if named else 1)
    assert got["error"].partition("not judged: ")[2] == named


@pytest.mark.parametrize("later, named", [("refuses", "review"), ("gone", "")])
def test_a_server_that_is_lost_between_two_questions(root, tmp_path, monkeypatch, two_servers, later, named):
    """#14244: tm-ws-a lists review, then refuses its socket (review may be an agent) or has ended (review ended with it)."""
    run, asked = two_servers((None, "", ""), ("review\n", "", "")), []

    def servers(directory, unread):
        asked.append(1)
        if len(asked) == 1:
            return ["tm-ws-a"]
        unread += ["tm-ws-a"] if later == "refuses" else []
        return []
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", servers)
    go(root, run=run)
    got = shown(root)
    assert (got["status"], got["error"].partition("not judged: ")[2]) == ("unknown", named)


def test_plain_shells_on_servers_that_are_read_are_neither_named_nor_unknown(root, tmp_path, two_servers):
    shells = ("scratch\ndead\n", "scratch\tzsh\ndead\t\n", "scratch\t11\t\ndead\t11\t\n")
    go(root, run=two_servers(shells, ("tm-alpha\n", "tm-alpha\tclaude\n", f"tm-alpha\t11\t{tmp_path / 'alpha'}\n")))
    got = shown(root)
    assert (got["status"], got["error"], got["sessions"]) == ("ok", "", 1)


def test_a_missing_ledger_beside_an_unread_session_of_the_same_name_keeps_the_finding(root, tmp_path, two_servers):
    shutil.rmtree(tmp_path / "alpha" / ".trusty-mpm" / "dbatg" / "tm-alpha")
    go(root, run=two_servers(("tm-alpha\n", "", f"tm-alpha\t11\t{tmp_path / 'alpha'}\n"), ("tm-alpha\n", "", "tm-alpha\t11\t\n")))
    got = shown(root)
    assert (got["status"], problems(root)) == ("unknown", [("ledgers", "tm-alpha")])
    assert "no ledger" in got["findings"][0]["problem"] and got["error"].endswith("not judged: tm-alpha")


def test_a_session_whose_age_no_server_gave_is_pending_without_a_ledger(root, tmp_path, two_servers):
    go(root, run=two_servers((None, None, f"tm-new\t11\t{tmp_path / 'alpha'}\n"), ("", "", "")))
    got = shown(root)
    assert (got["status"], got["findings"], got["pending"]) == ("unknown", [], ["tm-new"])


UUID = "0a1b2c3d-1111-4222-8333-0123456789ab"


@pytest.mark.parametrize("folder, store, text, want", [
    (UUID, "dbatg", None, []), ("", "datg", None, []),
    (UUID, "dbatg", "{cut", ["unreadable"]), ("", "datg", "{cut", ["unreadable"]),
    ("tm-somebody-else", "dbatg", None, ["no ledger"])])
def test_a_uuid_folder_or_an_old_single_file_is_not_no_ledger(root, tmp_path, folder, store, text, want):
    gamma = tmp_path / "gamma"
    put(gamma, folder, store, text)
    (tmp_path / "architect" / "local" / "projects" / "roots.json").write_text(json.dumps({"gamma": str(gamma)}))
    go(root, run=fleet(("tm-gamma-1", gamma / "src")))
    got = [f["problem"] for f in shown(root)["findings"]]
    assert len(got) == len(want) and all(w in g for w, g in zip(want, got)), got


def test_one_session_name_in_two_projects_is_judged_in_each(root, tmp_path):
    beta = tmp_path / "beta"
    put(beta, "tm-alpha", "dbatg", "{cut")
    (tmp_path / "architect" / "local" / "projects" / "roots.json").write_text(json.dumps({"alpha": str(tmp_path / "alpha"), "beta": str(beta)}))
    go(root, run=fleet(("tm-alpha", tmp_path / "alpha")))
    assert shown(root)["status"] == "ok"                                     # beta's damaged ledger is not this session's
    go(root, NOON + DAY, fleet(("tm-alpha", beta)))
    assert problems(root, NOON + DAY) == [("ledgers", "tm-alpha")]           # and alpha's good one does not hide it
    shutil.rmtree(beta / ".trusty-mpm")
    go(root, NOON + 2 * DAY, fleet(("tm-alpha", beta)))
    assert "no ledger" in shown(root, NOON + 2 * DAY)["findings"][0]["problem"]


def test_one_name_on_two_tmux_servers_keeps_both_projects(monkeypatch, tmp_path):
    monkeypatch.delenv("TMUX_SOCKET")
    monkeypatch.setattr(base.fleet_poll_io, "socket_dir", lambda: "/nonexistent")
    monkeypatch.setattr(base.fleet_poll_io, "workspace_servers", lambda d, unread: ["tm-ws-a"])
    live, all_read = ic.live_sessions(NOON, lambda argv, **kw: fleet(("tm-x", "/work/b" if "-L" in argv else "/work/a"))(argv))
    assert (live, all_read) == ({"tm-x": {"young": False, "cwds": ["/work/a", "/work/b"]}}, True)


def architect_ledger(root, *goals, **kw):
    put(os.path.join(root, "local", "il"), "tm-architect", "dbatg", json.dumps(dict(LEDGER, goals=list(goals), **kw)))


GOAL = {"id": "al-G01", "rank": 1, "title": "ship", "finish": "it is out", "status": "active", "maps": ""}


def test_the_shown_goals_are_compared_with_the_ledger_file(root):
    architect_ledger(root, GOAL, dict(GOAL, id="al-G02", rank=2, status="done"))
    go(root)
    assert (shown(root)["status"], problems(root)) == ("ok", [])
    architect_ledger(root, GOAL, dict(GOAL, id="al-G02", rank="2"))          # a rank the page cannot show
    go(root, NOON + DAY)
    got = shown(root, NOON + DAY)
    assert (got["status"], [(f["check"], f["problem"]) for f in got["findings"]]) == ("failed", [("goals", "goal al-G02 is not shown as the ledger has it")])


def test_shown_goals_that_differ_from_the_ledger_file_are_found(root, monkeypatch):
    architect_ledger(root, GOAL)
    real = ic.shown_goals
    for change, want in ((lambda g: [dict(g[0], rank=7)], ["al-G01"]), (lambda g: [], ["al-G01"]), (lambda g: g + [dict(g[0], id="al-G09")], ["al-G09"])):
        monkeypatch.setattr(ic, "shown_goals", lambda view, change=change: dict(real(view), goals=change(real(view)["goals"])))
        doc = ic.run_checks(root, NOON, tmux("tm-alpha"))
        assert [f["problem"].split()[1] for f in doc["findings"]] == want


def test_an_unreadable_architect_ledger_fails_the_goals_check_and_none_does_not(root):
    go(root)
    assert shown(root)["status"] == "ok"                                     # no Architect ledger: an empty Goals section is right
    put(os.path.join(root, "local", "il"), "tm-architect", "dbatg", "{cut")
    go(root, NOON + DAY)
    assert problems(root, NOON + DAY) == [("goals", "tm-architect")]


@pytest.mark.parametrize("project, session, check", [("alpha", "tm-alpha", "ledgers"), (os.path.join("architect", "local", "il"), "tm-architect", "goals")])
def test_a_named_pipe_in_a_ledger_s_place_is_a_finding_and_blocks_nothing(root, tmp_path, project, session, check):
    put(tmp_path / project, session, "dbatg")
    pipe = tmp_path / project / ".trusty-mpm" / "dbatg" / session / "state.json"
    pipe.unlink()
    os.mkfifo(pipe)
    run = threading.Thread(target=go, args=(root,), daemon=True)
    run.start()
    run.join(20)
    blocked = run.is_alive()
    while run.is_alive():                                                    # end its open(), so that a failing test leaves no thread behind
        os.close(os.open(pipe, os.O_RDWR | os.O_NONBLOCK))
        run.join(0.1)
    assert not blocked
    assert problems(root) == [(check, session)]


GOOD = {"schema": 1, "at": "2026-10-21T12:00:00Z", "result": "ok", "error": "", "sessions": 0, "findings": [], "findings_total": 0}


@pytest.mark.parametrize("text", [
    "", json.dumps(GOOD)[:40], "[]", "\x00", " " * (ic.MAX_RESULT + 1),
    json.dumps(dict(GOOD, result="fine")), json.dumps(dict(GOOD, at="yesterday")), json.dumps(dict(GOOD, at=None)),
    json.dumps(dict(GOOD, at="2126-10-21T12:00:00Z")), json.dumps(dict(GOOD, schema=2)), json.dumps(dict(GOOD, findings=None)),
    json.dumps(dict(GOOD, findings=[{"session": "tm-x", "problem": "p"}])),
])
def test_a_corrupt_result_reads_as_failed_and_is_run_again(root, text):
    with open(path(root), "w") as f:
        f.write(text)
    got = shown(root)
    assert (got["status"], got["result"], bool(got["error"])) == ("failed", None, True)
    assert go(root)["result"] == "ok"
    assert shown(root)["status"] == "ok"


@pytest.fixture
def fp(root, tmp_path, monkeypatch):
    """fleet-poll.py on `root`, with its cycle replaced: no pane, alert or key is touched."""
    mod = _load("fleet_poll_il_check", "fleet-poll.py")
    for name, value in (("ROOT", root), ("INBOX", str(tmp_path)), ("LOG", str(tmp_path / "poll.log")),
                        ("STATE", str(tmp_path / "poll-state.json")), ("LOCK", str(tmp_path / "poll.lock"))):
        monkeypatch.setattr(mod, name, value)
    monkeypatch.setattr(mod, "cycle", lambda state, dry_run: None)
    yield mod
    while mod._HELD_LOCK:
        os.close(mod._HELD_LOCK.pop())


def test_the_poller_runs_the_check_even_when_its_cycle_fails(fp, root, monkeypatch, tmp_path):
    def bad_cycle(state, dry_run):
        raise fp.TmuxError("list-panes")
    monkeypatch.setattr(fp, "cycle", bad_cycle)
    monkeypatch.setattr(fp.il_check, "live_sessions", lambda now, run=None: ({"tm-alpha": {"cwds": ["/nowhere"]}}, True))
    assert fp.main(["--once", "--interval", "60"]) == 0
    with open(path(root)) as f:
        assert json.load(f)["result"] == "ok"
    assert "il-check ok" in (tmp_path / "poll.log").read_text()


def test_a_failing_check_does_not_stop_the_poller(fp, root, monkeypatch):
    def broken(now, run=None):
        raise RuntimeError("boom")
    monkeypatch.setattr(fp.il_check, "live_sessions", broken)
    assert fp.main(["--once", "--interval", "60"]) == 0
    with open(path(root)) as f:
        assert json.load(f)["result"] == "failed"


def test_a_dry_run_checks_and_writes_nothing(fp, root, monkeypatch):
    monkeypatch.setattr(fp.il_check, "live_sessions", lambda now, run=None: pytest.fail("a dry run ran the check"))
    assert fp.main(["--dry-run", "--interval", "60"]) == 0
    assert not os.path.exists(path(root))


def test_the_poller_s_helper_row_is_not_judged_for_a_ledger():
    import dashboard_fleet

    def run(argv, **kw):
        out = f"1800000000 {dashboard_fleet.POLLER}\n" if "list-sessions" in argv else ""
        return subprocess.CompletedProcess(argv, 0, out, "")

    assert ic.live_sessions(1_800_000_000, run)[0] == {}
