Fixed

- `page_screenshot` and `page_read` of a hidden tab, such as one opened with `page_open_tab`, no longer wait for a frame that a static page never draws (seen on Linux): a capture unanswered after 0.3 s is asked for once more, and Chrome then answers. The tab stays in the background, the page is not changed, and a visible tab is handled as before (Refs #14415).
