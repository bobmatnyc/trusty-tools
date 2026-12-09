"""Writes src/relay/casefold.tsv: every code point whose str.casefold() differs from str.lower() (#12298).

Run: python3 -I gen_casefold.py > ../../../src/relay/casefold.tsv
The port folds with char::to_lowercase and this table on top, which together give Python's casefold().
"""
import sys

print(f"# str.casefold() where it differs from str.lower(), Python {sys.version.split()[0]}; gen_casefold.py")
for cp in range(0x110000):
    if 0xD800 <= cp <= 0xDFFF:
        continue
    c = chr(cp)
    if c.casefold() != c.lower():
        print(f"{cp:04x}\t" + " ".join(f"{ord(x):04x}" for x in c.casefold()))
