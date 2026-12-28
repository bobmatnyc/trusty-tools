Fixed

- Claude cost estimates use the published price of each model version instead of one old price per family. `inference::pricing` returns `None` for a Claude version that is not listed, and for Haiku 5.5, whose price depends on the prompt size of each request. New: `inference::pricing_for_prompt` prices one request of known prompt size, and `inference::cache_write_1h_rate` gives the 1-hour cache-write price (refs [#13818](https://github.com/bobmatnyc/trusty-tools/issues/13818))
