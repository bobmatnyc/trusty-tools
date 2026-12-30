Added

- `page_read` and `page_find` take `attributes: true` and then return each element's `class` and `id`, so an element without a name can be identified. Password, code and card fields get neither; a class name or id that is over 80 characters or shaped like a token is left out and marked `attributes_cut`. Reload the extension to use it (#12777).
