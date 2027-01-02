Fixed
- The test suite no longer writes channel-taint `.seen` markers into the real `~/.trusty-tools` or pm-guard denial records into the real data directory: the test state constructor `with_session_manager` pins its user home under its temp root, and the HOME-less pm-guard test pins its data directory ([#14905](https://github.com/bobmatnyc/trusty-tools/issues/14905))
