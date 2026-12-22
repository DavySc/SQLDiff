# Checks DATEDIFF(hour|minute|second|millisecond, x, y) on SQL Server 2022
# against the PostgreSQL 18 expression the converter writes: the difference
# of the two values truncated to the unit (boundaries crossed), as an int,
# an error on both sides when it does not fit int.
# Run: python3 datediff.py  (needs docker containers `mssql` and `pg`)
import subprocess, itertools
VALUES = ['2024-02-29 23:59:59.997', '2024-03-01 00:00:00', '1999-12-31 23:59:59.999999', '2000-01-01 00:00:00', '2024-03-05 07:08:09.123456', '2024-03-05 07:08:09.123999', '2024-03-05 07:08:10', '2024-03-05 07:59:59.9', '2024-03-05 08:00:00', '1969-12-31 23:59:59.5', '1970-01-01 00:00:00.5', '0001-01-01 00:00:00', '9999-12-31 23:59:59.999999', '1900-01-01 00:00:00', '2024-03-30 01:30:00', '2024-03-31 03:30:00', '2024-10-27 02:30:00', '2024-03-05 07:08:09.0005', '2024-03-05 07:08:09.0015', '2024-03-29 20:31:23', '2024-03-05 00:00:00', '2024-03-06 00:00:00']
UNITS = {'hour': ('hour', '/ 3600'), 'minute': ('minute', '/ 60'), 'second': ('second', ''), 'millisecond': ('milliseconds', '* 1000')}
# T-SQL type -> PostgreSQL type; values are cast into the type on each side
TYPES = {'datetime2(6)': 'timestamp(6)', 'datetime2(3)': 'timestamp(3)', 'datetime2(0)': 'timestamp(0)', 'datetime': 'timestamp(3)', 'date': 'date', 'smalldatetime': 'timestamp(0)'}
def holds(ty, v):
    frac = v.split('.')[1] if '.' in v else ''
    if ty == 'datetime': return v >= '1753' and (not frac or (len(frac) == 3 and frac[-1] in '037'))
    if ty == 'smalldatetime': return '1900' <= v < '2079' and v.endswith(':00')
    if ty == 'date': return v.endswith(' 00:00:00')
    if ty == 'datetime2(3)': return len(frac) <= 3
    if ty == 'datetime2(0)': return not frac
    return True
def expr(unit, x, y):
    tr, scale = UNITS[unit]
    e = lambda v: f"EXTRACT(EPOCH FROM date_trunc('{tr}', CAST({v} AS timestamp)))"
    d = f"({e(y)} - {e(x)})"
    return f"CAST({d} {scale} AS integer)" if scale else f"CAST({d} AS integer)"
ms, pg, keys = [], [], []
for ta, tb in itertools.product(TYPES, TYPES):
    for x, y in itertools.product(VALUES, VALUES):
        if not (holds(ta, x) and holds(tb, y)): continue
        for unit in UNITS:
            keys.append((unit, ta, x, tb, y))
            ms.append(f"BEGIN TRY SELECT CAST(DATEDIFF({unit}, CAST('{x}' AS {ta}), CAST('{y}' AS {tb})) AS varchar(20)); END TRY BEGIN CATCH SELECT 'ERR'; END CATCH")
            pg.append(f"SELECT f($q$SELECT {expr(unit, f'CAST({chr(39)}{x}{chr(39)} AS {TYPES[ta]})', f'CAST({chr(39)}{y}{chr(39)} AS {TYPES[tb]})')}$q$);")
PRE = "SET timezone = 'Europe/Amsterdam'; CREATE OR REPLACE FUNCTION pg_temp.f(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN EXECUTE q INTO r; RETURN r; EXCEPTION WHEN numeric_value_out_of_range THEN RETURN 'ERR'; END $$;\n"
run = lambda cmd, sql: subprocess.run(cmd, input=sql, capture_output=True, text=True).stdout.split('\n')
a = [x for x in run(['docker','exec','-i','mssql','/opt/mssql-tools18/bin/sqlcmd','-S','localhost','-U','sa','-P','Corpus_Passw0rd!','-C','-I','-W','-h-1'], 'SET NOCOUNT ON;\n' + '\n'.join(ms)) if x.strip()]
b = [x for x in run(['docker','exec','-i','pg','psql','-U','postgres','-At'], PRE + '\n'.join(pg).replace('SELECT f(', 'SELECT pg_temp.f(')) if x.strip() and x not in ('SET', 'CREATE FUNCTION')]
assert len(a) == len(b) == len(keys), (len(a), len(b), len(keys))
# Not converted: milliseconds with a datetime operand. datetime counts 1/300 s
# (.997 is .99666…), and DATEDIFF reads those ticks, so the count is off by
# one against the value PostgreSQL holds.
skip = lambda k: k[0] == 'millisecond' and 'datetime' in (k[1], k[3])
bad = [(k, x, y) for k, x, y in zip(keys, a, b) if x != y]
for k, x, y in bad:
    if not skip(k): print('DIFF', k, repr(x), repr(y))
kept = [k for k in keys if not skip(k)]
print(f'{len(kept)} pairs converted, {sum(x == "ERR" for k, x in zip(keys, a) if not skip(k))} overflow errors on both sides, {sum(not skip(k) for k, _, _ in bad)} differ')
print(f'{len(keys) - len(kept)} pairs not converted (millisecond with a datetime operand), {sum(skip(k) for k, _, _ in bad)} of them differ')
