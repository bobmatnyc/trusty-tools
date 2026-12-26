Fixed

- An assistant whose memory also holds thousands of captured prompts gets its other drawers from `memory_list` again, and `memory_forget` refuses every captured prompt: the prompts-room lookup now reads the whole room instead of the first 48 KiB of the reply, and a reply trusty-memory cut short is an error instead of an empty list ([#14051](https://github.com/bobmatnyc/trusty-tools/issues/14051)).
