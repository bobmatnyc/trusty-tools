Fixed

- `ta ask` keeps the reply paragraph that cites an existing file when the turn's `save_markdown` call was refused as a duplicate of that file. The paragraph is kept only when it names the path the refused call's result gives and claims no other file; a claim of a new save to any other path is still replaced by "No file was saved this turn." Each replaced paragraph is now logged at debug level, up to 500 characters ([#13345](https://github.com/bobmatnyc/trusty-tools/issues/13345)).
