Fixed

- A map-reduce review no longer counts a file as reviewed when its reply was cut off at the output cap, did not parse, or carried no usable verdict. The review is `degraded`, its coverage notice and `error` name every file not reviewed in full, and an APPROVE is capped at APPROVE*. When no file was reviewed the verdict is UNKNOWN and no synthesis call is made. Tokens and cost still count those replies, and findings that could be read are kept (refs [#14133](https://github.com/bobmatnyc/trusty-tools/issues/14133))
