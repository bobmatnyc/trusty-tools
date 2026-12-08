Added

- Izzie's agent package ships a `metro-north` skill unit,
  `agents/trusty-agents/agents/izzie/skills/metro-north/` (`skill.toml` and
  `instructions.md`), to be installed into Izzie's instance home as
  `skills/metro-north/` ([#12981](https://github.com/bobmatnyc/trusty-tools/issues/12981)).
  Its instructions tell the assistant to say whether each quoted time is live
  or scheduled, and to report a feed failure as a failure, never as "no
  trains".
