Added
- `page_read` and `page_find` list elements with an `onclick` attribute, a `tabindex` of 0 or more, or a `cursor:pointer` they set themselves, marked `hint: "clickable"`. Entries report `hidden` (`aria-hidden`, `inert`, `opacity` or `clipped`) and `covered: true` when `elementFromPoint` at the element's centre answers another element (#11359)
