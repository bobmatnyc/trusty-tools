Fixed

- `page_read` and `page_find` list an `<input type=file>` that the page does not show, with a ref for `page_upload` and `hidden` `display`, `visibility` or `size`. Before, a file input behind an upload button had no ref (#14652).
- `page_press`, `page_hover` and `page_drag` answer `Obscured` for such an input, as `page_click` does (#14652).
