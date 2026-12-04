Fixed
- The PM ledger (`tm dbatg`) `add` reads and writes the `next` counter in base 34, as `datg.py` does: a counter of `0g` issues `0g`, `1a` is base-34 44 and advances to `1b`, `zz` wraps to `01`, and `00` reads as `01` (#12622, #12693).
- The PM ledger `add T` stamps `created` (`YYYY-MM-DDTHH:MMZ`, the commit's minute) right after `outcome`, as `datg.py` has since #11101. The writer parity corpus is a full `regen_writer.py` output again (#12693).
