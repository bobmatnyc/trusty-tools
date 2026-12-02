Changed

- The `tm doctor` `summarizer` row now also runs `trusty-summarizer worker`
  and warns, with `tctl install trusty-summarizer` as the fix, when the PDF
  and Office converter `trusty-summarizer-convert` is missing or does not
  start. Before, a CLI without its converter read as present (Refs #12470).
