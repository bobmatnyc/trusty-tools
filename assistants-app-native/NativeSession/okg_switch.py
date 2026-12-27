"""The switch that lets one paired device read one assistant's knowledge tree (#14392, #14438).

Why: a tree holds text from the owner's messages and files, so pairing alone does not open it,
and opening one assistant must not open another.
What: off until ``turn`` puts it on at the Mac for one device and one assistant; a new approval
of the same device starts off again, because a row counts only for the approval it was made for.
The rows are in their own table of ``devices.sqlite3``: a gateway from before this file ignores it.
``okg_access``, the table of the one switch for all assistants, is never read; the first
look at the switches removes it, so that an older gateway does not open every tree again.
To take the switch out: delete this file and every line that names ``okg_switch``, ``okg_off``,
``okg_assistants`` or the pairing operation ``okg`` in this folder.
Test: ``test_okg_switch``.
"""

import re

import gateway

TABLE = ("CREATE TABLE IF NOT EXISTS okg_assistants "
         "(device TEXT, assistant TEXT, approval TEXT NOT NULL, PRIMARY KEY (device, assistant))")


def _tables(db):
    db.execute(TABLE)
    db.execute("DROP TABLE IF EXISTS okg_access")


def turn(store, device, assistant, on):
    """Set the switch of one enrolled device for one assistant; ValueError for an unknown device or a bad name.

    An assistant that does not exist is not refused: only the owner can name it here, and the Mac
    lists every name that is on, also one without an assistant.
    """
    if not re.fullmatch(gateway.config_instance, assistant):
        raise ValueError("Invalid assistant name")
    with store.db() as db:
        _tables(db)
        row = db.execute("SELECT approval FROM devices WHERE id=?", (device,)).fetchone()
        if not row:
            raise ValueError("Device is not enrolled")
        # Rows of devices revoked since are dropped here, so Store.revoke needs no change.
        db.execute("DELETE FROM okg_assistants WHERE (device=? AND assistant=?) "
                   "OR device NOT IN (SELECT id FROM devices)", (device, assistant))
        if on:
            db.execute("INSERT INTO okg_assistants VALUES(?,?,?)", (device, assistant, row["approval"]))


def _on(store):
    """(device id, public key, assistant) of each switch that is on, for enrolled devices."""
    with store.db() as db:
        _tables(db)
        return [tuple(row) for row in db.execute(
            "SELECT d.id,d.key,o.assistant FROM devices d "
            "JOIN okg_assistants o ON o.device=d.id AND o.approval=d.approval ORDER BY o.assistant")]


def allowed(store, key, assistant):
    """True when the device with this public key is enrolled and its switch for this assistant is on."""
    return any(row[1:] == (key, assistant) for row in _on(store))


def mark(store, devices):
    """``Store.devices()`` with ``okg_assistants``, the assistants each device may read.

    Not named ``okg``: an older Mac app reads that as one switch for all assistants.
    """
    on = _on(store)
    return [{**row, "okg_assistants": [name for device, _, name in on if device == row["id"]]} for row in devices]
