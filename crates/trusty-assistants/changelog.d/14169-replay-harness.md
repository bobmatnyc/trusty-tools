Added

- Offline replay harness for shadowing (`ask::replay::ReplayHarness`): replays one recorded ask through the ask engine in a sandbox copy inside the assistant home, with only the earlier turns as context, every tool refused, and the recorded answer withheld until the proposed actions are stored; a case needing mail, calendar or memory state is reported context-unavailable and unscored (refs [#14169](https://github.com/bobmatnyc/trusty-tools/issues/14169))
