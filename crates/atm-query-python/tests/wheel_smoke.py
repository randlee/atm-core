"""Exercise an installed production atm-query wheel against a real SQLite view."""
import json
import sqlite3
import tempfile
from pathlib import Path

import atm_query

assert hasattr(atm_query, "ScError")
assert not hasattr(atm_query, "AtmQueryError")
assert not hasattr(atm_query, "assert_sc_error")

with tempfile.TemporaryDirectory() as directory:
    path = Path(directory) / "mail.db"
    with sqlite3.connect(path) as connection:
        connection.execute("CREATE VIEW decomposed_messages AS SELECT 'fixture' AS value")
    connection.close()
    database = atm_query.open_readonly(str(path))
    assert not isinstance(database, atm_query.ScError), database
    assert database.query("SELECT value FROM decomposed_messages") == [{"value": "fixture"}]
    assert database.query("SELECT ? AS value", ("bound",)) == [{"value": "bound"}]

    failure = database.query("SELECT 1; SELECT 2")
    assert isinstance(failure, atm_query.ScError)
    assert (failure.code, failure.class_) == ("ATM_MESSAGE_VALIDATION_FAILED", "ARGUMENT")
    assert json.loads(failure.to_json())["code"] == failure.code

    failure = database.query("SELECT ?", ({},))
    assert isinstance(failure, atm_query.ScError)
    assert (failure.code, failure.class_) == ("ATM_MESSAGE_VALIDATION_FAILED", "ARGUMENT")

    missing = atm_query.open_readonly(str(Path(directory) / "missing.db"))
    failure = missing.query("SELECT 1")
    assert isinstance(failure, atm_query.ScError)
    assert (failure.code, failure.class_) == ("ATM_MAILBOX_READ_FAILED", "STORE")
    del database, missing
