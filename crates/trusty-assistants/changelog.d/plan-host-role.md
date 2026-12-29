Added

- `ta plan run` and `ta plan tick` fire plans only on a host whose plan role
  is `prod`, so a dev host and the prod host, each with its own copy of the
  plan stores, never both schedule. The role is one word in `plan-host-role`
  in the ta data directory (`TRUSTY_DATA_DIR_OVERRIDE` honoured). On a host
  whose role is `dev`, unknown, unreadable or unset, both print one line,
  claim no slot, write nothing and exit 0, so the plan LaunchAgent (restarted
  on a failed exit only) stays down. `ta plan run` reads the role again
  before every pass, so `ta plan role set dev` stops a running runner before
  its next claim. `ta plan install-agent`, which every install runs before it
  loads the runner, writes `prod` when no role is set and never replaces one,
  so a host that fires plans today keeps firing through the upgrade with no
  manual step. A dev host that already runs the plan runner must get `dev`
  (`ta plan role set dev`) BEFORE its first install of this `ta`; otherwise
  that install writes `prod`. `ta plan role [--json]` shows the role and
  `ta plan role set prod|dev` sets it; no assistant tool reaches either.
