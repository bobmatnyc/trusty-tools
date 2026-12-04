Fixed
- The PM ledger (`tm dbatg`) `add` allocates from the `next` counter `datg.py` writes: a counter of `0g` issues `0g`, `1a` advances to `1b` instead of reading as hex, `zz` wraps to `01`, and `00` reads as `01` (#12693).
- The PM ledger `add T` stamps `created` (`YYYY-MM-DDTHH:MMZ`, the commit's minute) right after `outcome`, as `datg.py` has since #11101. The writer parity corpus is a full `regen_writer.py` output again (#12693).
