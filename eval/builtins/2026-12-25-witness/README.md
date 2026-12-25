# Cross-dialect witnesses: assign-row, UPDATE … FROM OPENJSON, date and time literals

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

  A document value wrapped as `xwit::passed_on` admits updates without error:
  converted by the store (`nvarchar(50)` into `varchar(20)`, `char(3)` and a
  column of another collation), or with `ISNULL` / `COALESCE` replacing NULL by
  the target column or by NULL, for every column type above, NULL or not.
  Refused wrappings that fail although the property is not NULL: `COALESCE`
  with a number column or literal next to a string (both engines; SQL Server
  Msg 245), `COALESCE(j.i, 'x')` into an `int` column (PostgreSQL only: SQL
  Server updates), and `100 / j.i` for 0.

## Date and time literals (`temporal`)

`equiv::xwit` treats a column that both statements only compare for equality
with date or time literals as an abstract value: one of the literals, another
value, or NULL. Same servers as above.

- On a `datetime2(7)` / `timestamp(6)`, `date` and `time` column, `col = lit`
  is true exactly for the stored literal's value, false for another value and
  unknown for NULL; `<>` is its negation. Both engines agree.
- A T-SQL `datetime` column holds a multiple of 10 ms, `smalldatetime` a
  whole minute: the literal compares equal to it.
- Refused, because the column stores another value than the literal's, so
  `col = lit` is never true: `.999999` in `datetime` and `timestamp(3)`, a
  seconds part in `smalldatetime`, a fraction in `datetime2(0)` and
  `timestamp(0)`.

## Bit and boolean columns (`bit`)

`equiv::xwit` gives a T-SQL `bit` column that is a PostgreSQL `boolean` the
values 0 / false, 1 / true and, when nullable, NULL, where both statements only
compare it with 0 or 1 or test it for NULL. Same servers as above.

- `b = 0`, `b <> 0`, `b = 1`, `b <> 1` and `NOT b = 0` on the bit select the
  rows that `b = FALSE`, `b <> FALSE`, `b = TRUE`, `b <> TRUE` (or `NOT b`,
  `b`, `NOT b = FALSE`) select on the boolean, and none of them selects the
  NULL row.
- Refused: another number. `b = 2` selects no row on SQL Server (the bit is
  compared as int) and is an error in PostgreSQL.

## The period end of a current row (`period`)

`equiv::xwit` puts only current rows into a system-versioned table whose
period end both statements only compare with `=` to end of time. Same servers
as above.

- SQL Server: after INSERT, and after UPDATE and DELETE, every row of the table
  has `vt = '9999-12-31 23:59:59.9999999'`, `=` with that literal selects all
  of them and `<>` none; the rows that ended are in the history table.
- PostgreSQL: a `timestamp` or `timestamp(6)` column holds
  `9999-12-31 23:59:59.999999` and `=` with that literal selects it. The
  7-digit literal reads as `10000-01-01 00:00:00`, and `timestamp(3)` rounds
  the 6-digit one up the same way.
