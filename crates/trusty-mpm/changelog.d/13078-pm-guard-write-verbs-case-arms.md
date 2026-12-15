Fixed
- The pm-guard write boundary now reads the files `touch`, `tar -x -C`/`--directory`, `curl -o`/`--output`/`-O` and a `find -exec` command write, and finds a copy or write verb after a `case` arm pattern or a `then`, `else` or `do` head, so a source write into a main checkout there is refused. The trust-anchor rule reads a `case` arm the same way (#13078).
