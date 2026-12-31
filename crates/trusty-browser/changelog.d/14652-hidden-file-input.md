Fixed

- `page_read` and `page_find` list an `<input type=file>` that the page does not show, with a ref for `page_upload` and `hidden` `display`, `visibility` or `size`; `page_find` finds it by `role` `file`, with or without a label. Before, a file input behind an upload button had no ref (#14652).
- A file input with no area was listed before; its `hidden` is now `size`, also where it was `aria-hidden`, `inert`, `opacity` or `clipped`, and it no longer carries `covered` (#14652).
- `page_press`, `page_hover` and `page_drag` answer `Obscured` for a file input with one of these three reasons, as `page_click` does (#14652).
