Added

- `[ask] local_only = true` makes an assistant answer only from a model
  runtime on the same machine
  ([#14751](https://github.com/bobmatnyc/trusty-tools/issues/14751)).
  `model`, and `brief_model` when set, must be `lemonade/<id>`, and
  `base_url` must name a loopback host (`localhost`, `127.0.0.0/8` or
  `::1`). A missing model is refused rather than replaced by the default.
  The ask is offered only `save_markdown`, `read_saved_markdown` and
  `time_overlap`. No MCP server is started, and the local request ignores
  `HTTP_PROXY`, `HTTPS_PROXY` and `ALL_PROXY` and follows no redirect. A running daemon reads the key
  on each ask, so switching it on or off needs no restart. A failed local
  request fails the ask and no other provider is tried. The key is off by
  default; without it, asks behave as before.
