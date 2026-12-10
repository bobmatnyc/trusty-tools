Fixed

- A binary Pascal-family file (`.pas`, `.dpr`, `.dpk`, `.inc`, `.dfm`) or a
  UTF-16 one with no byte-order mark is no longer decoded as Windows-1252 and
  indexed as garbage text. A file where more than one byte in eight is NUL now
  yields no chunks, for every Pascal extension; a source with a stray NUL
  still keeps its text (Refs #13095).
