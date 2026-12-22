# ORDER BY NEWID() against ORDER BY gen_random_uuid()

SQL Server 2022 (16.0, docker `mcr.microsoft.com/mssql/server:2022-latest`) and
PostgreSQL 18 (docker `postgres:18`), 2026-12-22. `probe-tsql.sql` and
`probe-pg.sql` are the inputs, the `.out` files what the engines printed
(the counts of Q1 and Q2 are random and change per run).

- Q1: the row that comes first changes from run to run (19 different rows
  in 20 runs of 200 rows on both).
- Q2: one run is a shuffle, not the key order (0 and 1 of 200 rows in place).
- Q3: the key is drawn once per row, never NULL and never repeated.
- Q4: the two engines order the same value differently (SQL Server orders a
  uniqueidentifier by its last group first, PostgreSQL a uuid by its bytes),
  which is why a sort by a uuid column stays per dialect. For a fresh value
  per row it does not matter: both orders are uniformly random.

Used by `ASM-RANDOM-FRESH` (widened 2026-12-22 with the owner's OK).
