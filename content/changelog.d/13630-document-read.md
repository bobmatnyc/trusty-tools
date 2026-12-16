Changed
- BASE-AGENT and both research agents, "Read Long Documents": read a document with `trusty-summarizer open`, which returns the full text at or under the summarizer's one limit (`[read] full_max_tokens`, 15,000) and a summary plus outline over it; the "about 2,000 tokens" rule is gone ([#13630](https://github.com/bobmatnyc/trusty-tools/issues/13630)).
