"""Corrects the bootstrap goldens for the guard lift (#13749, owner ruling Dca A: default off).

Why: the frozen init.sh and doctor.sh that gen.py records came from an installation that lifts the
PM guard by default: init.sh writes env.TRUSTY_MPM_PM_UNRESTRICTED=1 on every run and doctor.sh
fails without it. The product default is Dca A: init lifts the guard only on `--guard-lift` or
ARCHITECT_GUARD_LIFT=1, and doctor reports the lift as an INFO line that never fails
(python/trusty-architect/scripts/init.sh and doctor.sh at e67be70476). The frozen copy is not in this
repository, so the recording cannot be redone; this rewrites it for that one point.
What: for every recorded run of init.sh or doctor.sh, with no opt-in in its argv or environment:
init's settings merge no longer adds or changes the key (the settings file keeps the key it had, or
init leaves the file as it was when nothing else changed), and doctor's
`settings env.TRUSTY_MPM_PM_UNRESTRICTED` check becomes `INFO     guard lift: lifted (...)` or
`INFO     guard lift: off` after the statusLine check, as the bundled doctor.sh prints it; a doctor.sh
run then exits 1 only on a remaining FAIL. Nothing else in the golden changes.
Test: `bootstrap_goldens_replay_against_the_port`.
Run: python3 -I dca_a.py golden.json   (rewrites the file in place; a second run changes nothing)
"""
import json
import sys

KEY = "TRUSTY_MPM_PM_UNRESTRICTED"
OLD_CHECK = f"settings env.{KEY}"
LIFTED_PART = f"{KEY}=1"
SETTINGS = ".claude/settings.json"
STATUS_CHECK = "settings statusLine -> statusline-tee.sh"
LIFTED = "INFO     guard lift: lifted (owner choice; scripts/init.sh --guard-lift)"
OFF = "INFO     guard lift: off"


def lifted(text):
    """doctor.sh's `d.get('env',{}).get(KEY)=='1'`; any raise is off."""
    try:
        return json.loads(text).get("env", {}).get(KEY) == "1"
    except Exception:  # noqa: BLE001 - the shell test treats every failure as false
        return False


def settings_after(start_text, recorded_text):
    """The settings file init leaves without the lift: the recorded file minus what the lift added."""
    if recorded_text is None or recorded_text == start_text:
        return recorded_text
    after = json.loads(recorded_text)
    before = {}
    if start_text is not None and start_text.strip():
        before = json.loads(start_text)
    env_before = before.get("env")
    if env_before is None:
        after.pop("env", None)
    elif KEY in env_before:
        after["env"][KEY] = env_before[KEY]
    else:
        after["env"].pop(KEY, None)
    if after == before:
        return start_text  # nothing else changed: init leaves the file as it was
    return json.dumps(after, indent=2, ensure_ascii=False) + "\n"


def fix_stdout(stdout, settings_text):
    """The settings line of init's merge and doctor's guard-lift line, without the lift."""
    out = []
    lift = lifted(settings_text) if settings_text is not None else False
    for line in stdout.split("\n"):
        if line.startswith("updated  " + SETTINGS + " (") and LIFTED_PART in line:
            parts = [p for p in line[len("updated  " + SETTINGS + " ("):-1].split(", ") if p != LIFTED_PART]
            line = f"updated  {SETTINGS} ({', '.join(parts)})" if parts else f"kept     {SETTINGS}"
        if (line.endswith(OLD_CHECK) and line[:9] in ("OK       ", "FAIL     ")) or line in (LIFTED, OFF):
            continue
        out.append(line)
        if line.endswith(STATUS_CHECK) and line[:9] in ("OK       ", "FAIL     "):
            out.append(LIFTED if lift else OFF)
    return "\n".join(out)


def correct(case):
    """Rewrites one recorded case in place; the opt-in cases (none recorded) are left alone."""
    if case.get("env", {}).get("ARCHITECT_GUARD_LIFT") == "1":
        return
    start_text = case["start"]["files"].get(SETTINGS)
    prev = start_text
    for run in case["runs"]:
        if run["script"] not in ("init.sh", "doctor.sh") or "--guard-lift" in run["args"]:
            prev = run["tree"]["files"].get(SETTINGS, prev)
            continue
        files = run["tree"]["files"]
        if SETTINGS in files and run["script"] == "init.sh":
            files[SETTINGS] = settings_after(prev, files[SETTINGS])
        run["stdout"] = fix_stdout(run["stdout"], files.get(SETTINGS))
        if run["script"] == "doctor.sh":
            run["code"] = 1 if any(l.startswith("FAIL     ") for l in run["stdout"].split("\n")) else 0
        prev = files.get(SETTINGS)


def main(path):
    with open(path, encoding="utf-8") as f:
        golden = json.load(f)
    for case in golden["cases"]:
        correct(case)
    with open(path, "w", encoding="utf-8") as f:
        json.dump(golden, f, indent=1, ensure_ascii=False)
        f.write("\n")


if __name__ == "__main__":
    main(sys.argv[1])
