Changed

- Question ids in the Architect operating rules and the supervisor decisions file are now two base-34 digits (0-9 and a-z without `o` and `l`): the next id after `cf` is `cg`, after `zz` it is `01`, 1155 ids in all, and the optional check is a base-34 one-liner. A hex question id already issued stays valid. DOC-89's `il` block id is base 34 as well ([#11135](https://github.com/bobmatnyc/trusty-tools/issues/11135)).
