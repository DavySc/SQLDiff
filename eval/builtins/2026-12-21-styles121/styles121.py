# Checks CONVERT styles 21 and 121 (ODBC canonical with fraction) per type on
# SQL Server 2022 against to_char on PostgreSQL 18.
# Run: python3 styles121.py  (needs docker containers `mssql` and `pg`)
import subprocess
VALUES = ['0001-01-01 00:00:00', '1753-01-01 00:00:00', '2024-02-29 23:59:59.997', '1999-12-31 00:00:01.003', '9999-12-31 23:59:59.997', '2024-03-05 07:08:09', '0999-07-04 12:00:00', '2024-03-05 07:08:09.1', '2024-03-05 07:08:09.123456', '2024-03-05 07:08:00', '2024-03-05 00:00:00', '2024-03-05 07:08:09.050', '2024-03-05 07:08:09.000001']
FRAC = lambda v: len(v.split('.')[1]) if '.' in v else 0
# type -> (PostgreSQL type, format, digits the type keeps)
TYPES = {'date': ('date', 'YYYY-MM-DD', 0), 'datetime': ('timestamp(3)', 'YYYY-MM-DD HH24:MI:SS.MS', 3), 'smalldatetime': ('timestamp(0)', 'YYYY-MM-DD HH24:MI:SS.MS', 0), 'datetime2(0)': ('timestamp(0)', 'YYYY-MM-DD HH24:MI:SS', 0)}
for p in range(1, 7): TYPES[f'datetime2({p})'] = (f'timestamp({p})', f'YYYY-MM-DD HH24:MI:SS.FF{p}', p)
ms, pg, keys = [], [], []
for v in VALUES:
    for ty, (pty, f, digits) in TYPES.items():
        if ty in ('datetime', 'smalldatetime') and v < '1900': continue
        if ty == 'smalldatetime' and (v > '2079' or not v.endswith(':00')): continue  # whole minutes only
        if ty == 'datetime' and FRAC(v) and v[-1] not in '037': continue  # values on datetime's ticks
        if ty == 'date' and not v.endswith(' 00:00:00'): continue
        if FRAC(v) > digits: continue  # only values the type holds exactly
        for st in (21, 121):
            for tgt in ('varchar(30)', 'nvarchar(40)', 'varchar(max)'):
                keys.append((v, ty, st, tgt))
                ms.append(f"SELECT CONVERT({tgt}, CAST('{v}' AS {ty}), {st});")
                pg.append(f"SELECT to_char(CAST('{v}' AS {pty}), '{f}');")
run = lambda cmd, sql: subprocess.run(cmd, input=sql, capture_output=True, text=True).stdout.split('\n')
a = [x for x in run(['docker','exec','-i','mssql','/opt/mssql-tools18/bin/sqlcmd','-S','localhost','-U','sa','-P','Corpus_Passw0rd!','-C','-I','-W','-h-1'], 'SET NOCOUNT ON;\n' + '\n'.join(ms)) if x.strip()]
b = [x for x in run(['docker','exec','-i','pg','psql','-U','postgres','-At'], '\n'.join(pg)) if x.strip()]
assert len(a) == len(b) == len(keys), (len(a), len(b), len(keys))
bad = [(k, x, y) for k, x, y in zip(keys, a, b) if x != y]
for k, x, y in bad: print('DIFF', k, repr(x), repr(y))
widths = {}
for k, x in zip(keys, a): widths.setdefault(k[1], set()).add(len(x))
print('text lengths per type:', {k: sorted(v) for k, v in widths.items()})
print(f'{len(keys)} pairs, {len(bad)} differ')
