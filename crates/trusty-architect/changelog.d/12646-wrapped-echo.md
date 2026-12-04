Fixed
- `box_holds_text` reads the whole input box, the `❯` row and its wrapped rows, with whitespace removed. Before, it read the `❯` row alone, so text that Claude Code word-wrapped before the 60th character read as not echoed (#12646).
