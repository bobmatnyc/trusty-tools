Added

- The Architect and its poller restart by themselves after their tmux server is lost, when auto-resume is on. The daemon runs `tm fleet relaunch` once per lost server. It starts nothing when an Architect still runs or a person stopped the Architect. A failed attempt keeps the saved conversation and shows its reason in `tm session ls`, also when only the poller stays down. An Architect that was stopped before this version first runs stays stopped ([#14511](https://github.com/bobmatnyc/trusty-tools/issues/14511))
