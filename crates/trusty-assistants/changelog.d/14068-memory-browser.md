Added

- `ta settings memory list --assistant <id>` and `ta settings memory get --assistant <id> --drawer <drawer id>` print the drawers of the assistant's own memory palace as JSON, without the `prompts` room and drawers tagged `prompt-capture`, and write nothing. A palace bound to the supervisor or to another assistant is refused ([#14068](https://github.com/bobmatnyc/trusty-tools/issues/14068)).
