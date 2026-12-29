Changed

- Upgrade notice: the first load of each index after the upgrade answers slowly once, for up to six minutes, while it migrates to store schema 6. Later loads are normal (Refs #12402).
- Copy the index data before you upgrade. The upgrade makes no backup.
- Do not go back to an older version while that first migration runs. After it finishes, 1.2.4 and 1.2.3 can still open the index.
