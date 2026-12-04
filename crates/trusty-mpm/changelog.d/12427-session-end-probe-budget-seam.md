Fixed
- The `SessionEnd` gate's workspace-server test no longer fails on a loaded host: the gate's listing budget is now an internal parameter, which production always sets to the 2 s probe budget and the routing test sets to a generous one. Production behaviour is unchanged (#12427).
