Fixed

- `tm mcp add ta -e TAGENT_API_TOKEN=…` (and `trusty-assistants`) now moves the credential into tm's credential store instead of refusing it, and `tm doctor`'s `.claude.json` secrets check treats those servers as store-reading (refs [#11669](https://github.com/bobmatnyc/trusty-tools/issues/11669))
