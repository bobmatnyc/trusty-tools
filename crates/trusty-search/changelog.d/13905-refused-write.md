Fixed

- A write that the index's on-disk store refused is now reported as an error. Migrations M001 and M005 stop with the error and are run again at the next start; M005 keeps its resume plan, so the next start re-chunks every file. A single-file index request answers an error instead of `indexed: true`, and the boot reconcile does not record the new HEAD over it. A watched save whose write was refused is sent again by a rescan ([#13905](https://github.com/bobmatnyc/trusty-tools/issues/13905))
