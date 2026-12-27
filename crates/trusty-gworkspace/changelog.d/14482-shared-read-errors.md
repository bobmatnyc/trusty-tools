Changed

- The wait on rate limits and `ReadError` of `api::sent_mail` stand in `api::read_only` and serve both readers; `ReadError` has the new variant `TooLarge` (refs [#14482](https://github.com/bobmatnyc/trusty-tools/issues/14482)).
