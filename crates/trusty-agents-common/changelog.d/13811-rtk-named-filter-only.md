Fixed
- `rtk` never runs without a named filter. It guessed one from the content and could return one line of a whole file; output of a tool with no named filter now stays raw while `rtk` is installed ([#13811](https://github.com/bobmatnyc/trusty-tools/issues/13811))
