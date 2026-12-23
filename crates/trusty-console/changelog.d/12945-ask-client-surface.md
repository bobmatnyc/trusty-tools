Added

- `POST /api/console/assistants/{id}/ask` accepts an optional `client_surface` and forwards it to the ask daemon as display-only metadata; a value over 32 bytes or outside lower-case ASCII letters, digits, `_` and `-` is refused with `400` before any dial ([#12945](https://github.com/bobmatnyc/trusty-tools/issues/12945)).
