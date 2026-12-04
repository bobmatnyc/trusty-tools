Fixed
- The PM ledger (`tm dbatg`) `add` reads and writes the `next` counter in base 34, as `datg.py` does: a counter of `0g` issues `0g`, `1a` is base-34 44 and advances to `1b`, `zz` wraps to `01`, and `00` reads as `01` (#12622).
