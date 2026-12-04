Fixed
- The by-name kill rule (GP-055) no longer refuses a command whose here-document body only quotes a `pkill` or `killall`, such as a note written with `cat > notes.md <<'EOF'`. A body a shell runs, and a `$(…)` or backtick in an unquoted body, are still read, and a by-name kill on the command's own lines is still refused with the pid form named (#12199).
