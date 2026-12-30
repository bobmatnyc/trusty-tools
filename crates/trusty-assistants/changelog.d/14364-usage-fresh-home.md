Fixed

- The first ask on an assistant home without a `stores/` folder records every model request in `stores/ask-usage.jsonl`; the folder is now created before the first row. Before, those rows were lost with only a warning in the log. A usage write that still fails never stops the answer: it is logged, and the next good write records how many rows were lost ([#14364](https://github.com/bobmatnyc/trusty-tools/issues/14364))
