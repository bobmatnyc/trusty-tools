Security

- A Bash call that ends the shared tmux server is refused also when a script it runs does it, through nested scripts and in functions and traps, and also with `[pm_guard] enabled = false`, where `tm hook --egress-guard` holds this one rule. Private test servers stay allowed. With the setting off, session kills and every other pm-guard rule stay off. A script the rule cannot read or judge runs and leaves a would-refuse line ([#14510](https://github.com/bobmatnyc/trusty-tools/issues/14510))
