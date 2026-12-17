Fixed

- An MCP version probe that could not be waited on (`Wait`) or whose output pipe stayed held open (`PipeHeldOpen`) now raises a could-not-verify finding, naming the failed arm, in the prompt-hook notice and the `tm doctor` row. It was read as an unreadable version and passed in silence; at launch the server was dropped from the record ([#13377](https://github.com/bobmatnyc/trusty-tools/issues/13377)).
