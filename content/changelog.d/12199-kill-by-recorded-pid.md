Added
- BASE-AGENT tells an agent to stop only a process it started, by the pid it recorded, and forbids a kill by name (`pkill -x`, a bare-name `pkill -f`, `killall`) (#12199).
