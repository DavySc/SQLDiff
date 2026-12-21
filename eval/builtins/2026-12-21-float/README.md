# Float multiply and divide, SQL Server 2022 against PostgreSQL 18 (2026-12-21)

Runs behind `double_times_int` and `whole_float` in `sqldiff-equiv/src/equiv/canon.rs`.

- float * int, float * decimal, float / int are all float (double precision) on both sides, with the same IEEE value.
- Overflow is an error on both (Msg 8115; `value out of range: overflow`). Division by zero is an error on both.
- Underflow differs: `1e-200 * 1e-200` and `5e-324 / 3` are 0 in SQL Server and `value out of range: underflow` in PostgreSQL. So only float * integer is taken as equal: a nonzero integer is at least 1 in size and its product with a float cannot underflow.
- float % int is refused by both.
- A whole float (CEILING, FLOOR, sums and integer multiples) stored in an integer gives the same integer on both; a float with a fraction is truncated by SQL Server and rounded by PostgreSQL.
