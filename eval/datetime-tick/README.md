# T-SQL datetime against PostgreSQL timestamp(3)

Probes behind `ASM-DATETIME-TICK` (a `datetime` column converted to
`timestamp(3)` is equal in a conversion check under that assumption) and behind
"`PRINT` of a string constant cannot fail". Run on SQL Server 2022
(16.0.4335.5) and PostgreSQL 18.7, 2026-12-21:

```sh
sqlcmd -S localhost -U sa -C -I -W -s'|' < probe-tsql.sql > probe-tsql.out
psql -U postgres -At < probe-pg.sql > probe-pg.out
sqlcmd -S localhost -U sa -C -I -W < print-tsql.sql > print-tsql.out
```

What they show:

- T-SQL rounds what a `datetime` stores to 1/300 s and shows it in whole
  milliseconds ending in 0, 3 or 7 (`.001` is stored as `.000`, `.002` to
  `.004` as `.003`, `.005` to `.008` as `.007`, `.009` as `.010`;
  `23:59:59.999` becomes the next day). `timestamp(3)` keeps every
  millisecond.
- A shown value is not the stored one: `.003` is 3 1/3 ms and `.007` is
  6 2/3 ms. `DATEDIFF(ms, .003, .007)` is 3 (PostgreSQL: 4 ms),
  `DATEPART(ms, .007)` is 6 (PostgreSQL: 7), and a `datetime` `.003` is not
  equal to a `datetime2(3)` `.003`. The assumption names these.
- Whole-second arithmetic keeps the tick (`DATEADD(second, 1, .007)` shows
  `.007`), as it keeps the milliseconds in PostgreSQL.
- `datetime` starts at 1753-01-01 (Msg 242 below it); `timestamp(3)` stores
  earlier dates (`ASM-COLUMN-RANGE`).
- A string with more than three fraction digits does not convert to
  `datetime` (Msg 241); PostgreSQL rounds it to milliseconds.
- `PRINT` of a string constant raises nothing; `PRINT 'a' + 1` fails with
  Msg 245.
