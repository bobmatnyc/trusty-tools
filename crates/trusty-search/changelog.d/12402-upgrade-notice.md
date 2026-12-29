Changed

- Upgrade notice: the first start after the upgrade answers slowly once, for up to six minutes, while the index migrates to store schema 6 and removes duplicate chunk rows. Later starts are normal (Refs #12402).
- Copy the index data before you upgrade. The upgrade makes no backup.
- Do not go back to an older version while that first migration runs. After it finishes, 1.2.4 and 1.2.3 can still open the index.
