Fixed
- The chat page never shows a reply's `thread-name:` line: a reopened thread, a branch of it and a mock table takeaway now strip it as the stream and history already did, and the page's reply renderer drops one a reply still holds. The name shows only in the thread list and the header (#12453).
- A long thread scrolls inside its message pane while the page, the header and the composer stay in place, and the message pane and the threads list draw a thin scroll bar whenever they overflow, also where macOS would hide an overlay bar (#12453).
