Fixed

- An assistant's memory list and forget no longer read the whole `prompts` room when trusty-memory can leave it out (`memory_list` with `exclude_room`), so they keep working once that room passes the reply limit, and the room is left out in every wing. With an older trusty-memory both work as before (Refs [#14324](https://github.com/bobmatnyc/trusty-tools/issues/14324)).
