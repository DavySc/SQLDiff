# Checks DATEPART(millisecond|microsecond, x) on SQL Server 2022 against the
# PostgreSQL 18 expression the converter writes, over x of each T-SQL type
# cast to its PostgreSQL type. An error on the SQL Server side reads as ERR.
# Run: python3 datepart.py  (needs docker containers `mssql` and `pg`)
import subprocess
VALUES = ['2024-03-05 07:08:09', '2024-03-05 07:08:00', '2024-03-05 07:08:09.003', '2024-03-05 07:08:09.007', '2024-03-05 07:08:09.997', '2024-03-05 07:08:09.1', '2024-03-05 07:08:09.123', '2024-03-05 07:08:09.123456', '2024-03-05 07:08:09.999999', '2024-03-05 07:08:09.0005', '2024-03-05 07:08:09.000001', '2024-03-05 07:08:59.999999', '2024-03-05 00:00:00', '2000-01-01 00:00:00', '1999-12-31 23:59:59.999999', '1969-12-31 23:59:59.5', '1969-12-31 23:59:59.997', '1900-01-01 00:00:00.007', '1753-01-01 00:00:00.003', '0001-01-01 00:00:00', '0001-01-01 00:00:00.000001', '9999-12-31 23:59:59.999999', '9999-12-31 23:59:59.997', '9999-12-31 23:59:59']
# every millisecond of one second: each of datetime's 1/300 s ticks
TICKS = [f'2024-03-05 07:08:09.{i:03d}' for i in range(1000) if i % 10 in (0, 3, 7)]
# T-SQL type -> PostgreSQL type
TYPES = {'date': 'date', 'datetime': 'timestamp(3)', 'smalldatetime': 'timestamp(0)', 'datetime2(0)': 'timestamp(0)', 'datetime2(3)': 'timestamp(3)', 'datetime2(6)': 'timestamp(6)', 'datetime2(7)': 'timestamp(6)'}
def holds(ty, v):
    frac = v.split('.')[1] if '.' in v else ''
    if ty == 'datetime': return v >= '1753' and (not frac or (len(frac) == 3 and frac[-1] in '037'))
    if ty == 'smalldatetime': return '1900' <= v < '2079' and v.endswith(':00')
    if ty == 'date': return v.endswith(' 00:00:00')
    if ty == 'datetime2(3)': return len(frac) <= 3
    if ty == 'datetime2(0)': return not frac
    return True
CANDIDATES = {
    'millisecond': lambda x: f"(CAST(floor(EXTRACT(MILLISECONDS FROM {x})) AS integer) % 1000)",
    'microsecond': lambda x: f"(CAST(EXTRACT(MICROSECONDS FROM {x}) AS integer) % 1000000)",
}
# (label, T-SQL operand, PostgreSQL operand, values it takes)
OPERANDS = [(t, lambda v, t=t: f"CAST('{v}' AS {t})", lambda v, p=p: f"CAST('{v}' AS {p})", [v for v in VALUES + (TICKS if t == 'datetime' else []) if holds(t, v)]) for t, p in TYPES.items()]
# a date made a timestamp first (SQL Server still refuses the date)
OPERANDS.append(('date, PostgreSQL CAST(x AS timestamp)', OPERANDS[0][1], lambda v: f"CAST(CAST('{v}' AS date) AS timestamp)", OPERANDS[0][3]))
# datetime's ticks carried into a datetime2
OPERANDS.append(('CAST(datetime AS datetime2)', lambda v: f"CAST(CAST('{v}' AS datetime) AS datetime2)", lambda v: f"CAST(CAST('{v}' AS timestamp(3)) AS timestamp)", OPERANDS[1][3]))
# values with a 7th digit, outside ASM-FRACTIONAL-SECONDS
OPERANDS.append(('datetime2(7) with a 7th digit', lambda v: f"CAST('{v}' AS datetime2(7))", lambda v: f"CAST('{v}' AS timestamp(6))", ['2024-03-05 07:08:09.1234567', '2024-03-05 07:08:09.9999999']))
PRE = "CREATE OR REPLACE FUNCTION pg_temp.f(q text) RETURNS text LANGUAGE plpgsql AS $$ DECLARE r text; BEGIN EXECUTE q INTO r; RETURN r; EXCEPTION WHEN feature_not_supported THEN RETURN 'ERR'; END $$;\n"
ms, pg, keys = [], [], []
for label, t, p, values in OPERANDS:
    for part, cand in CANDIDATES.items():
        for v in values:
            keys.append((part, label, v))
            # dynamic SQL: "datepart not supported" is a compile error
            q = f"SELECT CAST(DATEPART({part}, {t(v)}) AS varchar(20))".replace("'", "''")
            ms.append(f"BEGIN TRY EXEC('{q}'); END TRY BEGIN CATCH SELECT 'ERR'; END CATCH")
            pg.append(f"SELECT pg_temp.f($q$SELECT {cand(p(v))}$q$);")
run = lambda cmd, sql: [x for x in subprocess.run(cmd, input=sql, capture_output=True, text=True).stdout.split('\n') if x.strip()]
a = run(['docker','exec','-i','mssql','/opt/mssql-tools18/bin/sqlcmd','-S','localhost','-U','sa','-P','Corpus_Passw0rd!','-C','-I','-W','-h-1'], 'SET NOCOUNT ON;\n' + '\n'.join(ms))
b = run(['docker','exec','-i','pg','psql','-U','postgres','-At'], PRE + '\n'.join(pg))
b = [x for x in b if x != 'CREATE FUNCTION']
assert len(a) == len(b) == len(keys), (len(a), len(b), len(keys))
for label, *_ in OPERANDS:
    for part in CANDIDATES:
        rows = [(k[2], x, y) for k, x, y in zip(keys, a, b) if k[0] == part and k[1] == label]
        bad = [r for r in rows if r[1] != r[2]]
        print(f'{part} of {label}: {len(rows)} values, {len(bad)} differ' + (f', {sum(x == "ERR" for _, x, y in rows if x == y)} of them an error on both sides' if any(x == y == 'ERR' for _, x, y in rows) else '') + ''.join(f'\n    {v}: SQL Server {x}, PostgreSQL {y}' for v, x, y in bad[:4]))
