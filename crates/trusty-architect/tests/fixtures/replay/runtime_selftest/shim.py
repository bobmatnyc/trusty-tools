"""Runs one child script of a runtime_selftest recording on the frozen clock (#12087).

Why: the replay probe freezes the recorded process only; the script's children stamp the stores they write.
What: `shim.py [-I] SCRIPT [ARGS...]` freezes the clock at $SELFTEST_AT (the replay tool's own clock.py), keeps
`shim.sh` as sys.executable for the child's children, and runs SCRIPT as __main__. Run through `shim.sh`.
made_up(mod) gives il_dashboard_sync's functions the made-up ledger code PREFIX as their default, as the ilsync golden's
gen.py does, so no recording holds an id shaped like a real one; the port takes it as `Options::prefix`.
"""
import os
import runpy
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PREFIX = "zq-"


def made_up(mod):
    for f in vars(mod).values():
        if getattr(f, "__module__", None) == mod.__name__ and getattr(f, "__defaults__", None):
            f.__defaults__ = tuple(PREFIX if d == "ar-" else d for d in f.__defaults__)


def main():
    import clock
    clock.freeze(os.environ["SELFTEST_AT"])
    sys.executable = os.path.join(HERE, "shim.sh")
    sys.argv = [a for a in sys.argv[1:] if a != "-I"]
    sys.path[0] = os.path.dirname(os.path.abspath(sys.argv[0]))
    if os.path.basename(sys.argv[0]) == "il_dashboard_sync.py":
        import il_dashboard_sync
        made_up(il_dashboard_sync)
        sys.exit(il_dashboard_sync.main())
    runpy.run_path(sys.argv[0], run_name="__main__")


if __name__ == "__main__":
    main()
