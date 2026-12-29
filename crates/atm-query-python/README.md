# atm-query

Local, read-only Python access to the ATM ([atm-core](https://github.com/randlee/atm-core/blob/develop/README.md)) message
store for analysis.

`atm_query` opens the current OS account's `~/.atm/db/mail.db` and runs one
parameterized, read-only SQL statement at a time against the versioned
`decomposed_messages` view. It is not a network client: nothing here reaches
the daemon, a peer, or another host.

```python
from atm_query import ScError, open_readonly

database = open_readonly()
if isinstance(database, ScError):
    raise RuntimeError(database.message)
rows = database.query(
    "SELECT team, agent, template_type FROM decomposed_messages WHERE template_type = ?",
    ("qa-report",),
)
if isinstance(rows, ScError):
    raise RuntimeError(rows.message)
```

- `open_readonly(database_path=None)` returns a read-only database handle. With
  no path it opens `~/.atm/db/mail.db`; `ATM_HOME` never selects the database.
- `ReadonlyDatabase.query(sql, parameters=None)` returns a list of
  column-labelled dict rows.
- Library failures return an `ScError` value instead of raising `AtmQueryError`.
  Its `code`, `class_`, `message`, `details`, and `hints` expose the structured
  error; `to_json()` includes the full error document and any cause. Python
  argument-conversion and object-construction errors can still raise exceptions.

The connection uses `query_only`, SQLite defensive settings, an authorizer that
allows only the `decomposed_messages` view, and fixed execution, row and
result-size budgets. Base tables are not a contract.

The query surface is documented in
[docs/atm-query-surface.md](https://github.com/randlee/atm-core/blob/develop/docs/atm-query-surface.md).

License: MIT OR Apache-2.0.
