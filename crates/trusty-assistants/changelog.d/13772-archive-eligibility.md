Fixed

- An archive or label proposal now passes one archive-eligibility rule before
  it reaches the owner-approval step
  ([#13772](https://github.com/bobmatnyc/trusty-tools/issues/13772)). A
  message is eligible only when it asks for no action, carries no important
  information, was read in full, and has evidence beyond a model or keyword
  guess. A message that fails is neither run nor proposed; the call answers
  `keep` or `review` with a short reason for the owner. The Gmail label tool
  is now a gated write, so it goes through this check and the approval step.
