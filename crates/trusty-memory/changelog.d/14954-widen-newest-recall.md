Fixed

- The recall widen now follows a session's newest-started recall, not its last-completed one. A slow recall that started first and finished after a newer hit, a newer timeout or a newer abandoned recall no longer opens `memory_recall_all` with its late miss. A miss by the newest recall still opens it (Refs #14699, #14954).
