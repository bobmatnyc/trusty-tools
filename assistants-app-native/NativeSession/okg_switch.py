"""The switch that lets one paired device read the knowledge trees (#14392).

Why: a tree holds text from the owner's messages and files, so pairing alone does not open it.
What: off until ``turn`` puts it on at the Mac; a new approval of the same device starts off
again, because a row counts only for the approval it was made for. The rows are in their own
table of ``devices.sqlite3``: a gateway from before this file opens the database and ignores it.
To take the switch out: delete this file and every line that names ``okg_switch``, ``okg_off``
or the pairing operation ``okg`` in this folder.
Test: ``test_okg_switch``.
"""

TABLE = "CREATE TABLE IF NOT EXISTS okg_access (device TEXT PRIMARY KEY, approval TEXT NOT NULL)"


def turn(store, device, on):
    """Set the switch of one enrolled device; ValueError when it is not enrolled."""
    with store.db() as db:
        db.execute(TABLE)
        row = db.execute("SELECT approval FROM devices WHERE id=?", (device,)).fetchone()
        if not row:
            raise ValueError("Device is not enrolled")
        # Rows of devices revoked since are dropped here, so Store.revoke needs no change.
        db.execute("DELETE FROM okg_access WHERE device=? OR device NOT IN (SELECT id FROM devices)", (device,))
        if on:
            db.execute("INSERT INTO okg_access VALUES(?,?)", (device, row["approval"]))


def _on(store):
    """The enrolled devices whose switch is on: id to public key."""
    with store.db() as db:
        db.execute(TABLE)
        return {row["id"]: row["key"] for row in db.execute(
            "SELECT d.id,d.key FROM devices d JOIN okg_access o ON o.device=d.id AND o.approval=d.approval")}


def allowed(store, key):
    """True when the device with this public key is enrolled and its switch is on."""
    return key in _on(store).values()


def mark(store, devices):
    """``Store.devices()`` with ``okg``, the state of the switch, in each row."""
    on = _on(store)
    return [{**row, "okg": row["id"] in on} for row in devices]
