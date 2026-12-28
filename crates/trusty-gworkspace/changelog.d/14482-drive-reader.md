Added

- `api::drive_reader` reads the own documents of one named account's Drive: the address behind the sign-in, the top folder, pages of own files and folders in a time slice, what one file is now, and one file's content up to 10 MiB. Every request is a GET, and an item of another owner or of a shared drive is an error (refs [#14482](https://github.com/bobmatnyc/trusty-tools/issues/14482)).
