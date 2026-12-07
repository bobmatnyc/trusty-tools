Added
- `tcode tui` accepts `--pm-model`, `--engineer-model`, `--pm-provider` and `--engineer-provider`, with the same `TCODE_PM_MODEL` / `TCODE_ENGINEER_MODEL` fallback as `run-task`, and sends them on every `task.run` ([#12707](https://github.com/bobmatnyc/trusty-tools/issues/12707))
- `tcode run-task` (daemon path) now honours `TCODE_ENGINEER_MODEL`, as its `--engineer-model` help already said ([#12707](https://github.com/bobmatnyc/trusty-tools/issues/12707))
