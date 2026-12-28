Fixed

- HTML nested deeper than the converter's 1,024 levels, also in an HTML or EPUB attachment of an EML file and in PDF text that contains tags, is refused with the new error kind `depth_limit`, which names the limit. It was a success with the deep text missing, or `no_text_extracted` when all text was deep (#14378)
  - The worker protocol is 2 and the converter name `xberg-1.3.10+w2`: host and `trusty-summarizer-convert` must be upgraded together, an older worker is refused with `worker_protocol`, and each document is converted again once, so text cached with parts missing is not served
