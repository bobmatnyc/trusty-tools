Added

- `OpenAiCompatAdapter::new_without_proxy` builds the adapter on a client that
  ignores every proxy setting and follows no redirect, and `is_proxy_free` reports which one was built
  ([#14751](https://github.com/bobmatnyc/trusty-tools/issues/14751)).
  `OpenAiCompatAdapter::new` is unchanged.
