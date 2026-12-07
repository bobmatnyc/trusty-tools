Fixed

- The console's mirror of the trusty-assistants ask request now carries the optional `usage_log` field added in #12624. The console never sets it and omits it from the wire, so an older ask daemon receives the same request bytes (#12633).
