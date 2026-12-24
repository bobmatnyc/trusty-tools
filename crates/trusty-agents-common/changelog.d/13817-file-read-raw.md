Fixed
- Output of a file read (`cat`, `head`, `tail` and the other read verbs) comes back byte for byte, whatever the path. Over 200 lines it lost blank lines and lines starting with `#` or `//`, and so did any tool name that only contains `cat` or `read` ([#13817](https://github.com/bobmatnyc/trusty-tools/issues/13817))
