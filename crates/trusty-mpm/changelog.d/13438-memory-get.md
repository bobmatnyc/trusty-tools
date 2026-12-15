Added

- `tm memory get <drawer-id> [--palace <p>] [--json] [--memory-socket <path>]` reads one drawer by id over the trusty-memory socket and prints its content and fields. It exits 4 when the palace holds no drawer with that id, for example after `tm memory forget`, and exits 1 on an unparsable id, a palace that cannot be opened, a daemon that does not answer, or an answer it cannot read (Refs #13438).
