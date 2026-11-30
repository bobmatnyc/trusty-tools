Fixed

- The `tm tui` Agents tile now looks for the `ta` binary on `PATH` instead of the uninstalled `tagent` alias, so it no longer reads "absent" while trusty-assistants is installed; the tile id stays `trusty-agents` (refs [#12330](https://github.com/bobmatnyc/trusty-tools/issues/12330))
