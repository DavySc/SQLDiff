# Cross-dialect witnesses: assign-row and UPDATE … FROM OPENJSON

Probes behind `equiv::xwit` for `SELECT` assigning several OUT parameters and
for `UPDATE … FROM OPENJSON`, run on SQL Server 2022 (16.0.4335.5) and
PostgreSQL 18.7. `ms-*.sql` ran with `sqlcmd -I -W -s'|'`, `pg-*.sql` with
`psql -At`; `*.out` is what they printed.

- `assign-row`: with exactly one qualifying row both set the targets from it.
  With none, SQL Server leaves the caller's values, and so does a PostgreSQL
  `INOUT` parameter, but an `OUT` parameter is NULL: the search claims nothing
  from a world without exactly one row.
- `openjson`: an object that holds every property gives one source row on both
  sides, with lax and strict paths and every column type the term admits; `{}`
  gives none. One property read as two types can fail both statements. Every pairing of a WITH type and a column type
  the search admits (`xwit::takes`) updates without error. A type the column
  cannot take (`date` into `int`) fails both statements on both engines,
  whatever rows the filter keeps (Msg 206; PostgreSQL "column is of type
  integer but expression is of type date"), so the search gives up there.
