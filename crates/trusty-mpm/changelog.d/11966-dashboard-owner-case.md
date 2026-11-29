Fixed

- The Architect dashboard's Projects view groups projects by GitHub owner without regard to letter case, so `Travel-BTA` and `travel-bta` show as one owner group named with the first spelling seen. An owner filter link now reads `owner:<lowercased owner>`, and an older mixed-case link still selects the same group (Refs #11966).
