SET NOCOUNT ON;
CREATE TABLE #item (item_id int PRIMARY KEY, name varchar(100), qty int);
INSERT #item VALUES (0, 'z', 1);
DECLARE @Doc nvarchar(max) = N'{"name":"a"}', @Id int = 0, @Qty int = 2;
UPDATE #item SET name = j.name, qty = @Qty FROM OPENJSON(@Doc) WITH (name nvarchar(50)) AS j WHERE #item.item_id = @Id;
SELECT 'eq', item_id, name, qty FROM #item;
UPDATE #item SET name = 'z', qty = 1;
UPDATE #item SET name = j.name, qty = @Qty FROM OPENJSON(@Doc) WITH (name nvarchar(50)) AS j WHERE #item.item_id <> @Id;
SELECT 'ne', item_id, name, qty FROM #item;
-- every type the term admits, lax and strict, one object holding every property
SELECT 'lax', COUNT(*), MIN(s), MIN(m), MIN(i), MIN(b), MIN(d), MIN(dt), MIN(CAST(t AS int))
FROM OPENJSON(N'{"s":"a","m":"a","i":0,"b":0,"d":0,"dt":"2020-01-01","t":true}')
WITH (s nvarchar(1), m nvarchar(max), i int, b bigint, d decimal(3,3), dt date, t bit);
SELECT 'strict', COUNT(*), MIN(s), MIN(i), MIN(dt)
FROM OPENJSON(N'{"s":"a","i":0,"dt":"2020-01-01"}')
WITH (s nvarchar(1) 'strict $.s', i int 'strict $.i', dt date 'strict $.dt');
SELECT 'empty object', COUNT(*) FROM OPENJSON(N'{}') WITH (s nvarchar(1));
GO
-- one property read as two types: no value of it suits both
SELECT 'two types', * FROM OPENJSON(N'{"a":"x"}') WITH (s nvarchar(5) '$.a', i int '$.a');
GO
-- every pairing of a WITH type and a column type the search admits (`takes`)
CREATE TABLE #takes (c char(5), v varchar(1), nv nvarchar(max), ti tinyint, si smallint, i int, bi bigint, b bit, d decimal(2,2), f float, r real, dt date);
INSERT #takes DEFAULT VALUES;
UPDATE #takes SET c = j.s, v = j.s, nv = j.s, ti = j.i, si = j.i, i = j.l, bi = j.l, b = j.t, d = j.n, f = j.i, r = j.n, dt = j.dt
FROM OPENJSON(N'{"s":"a","i":0,"l":0,"n":0,"dt":"2020-01-01","t":false}') WITH (s nvarchar(50), i int, l bigint, n decimal(12,2), dt date, t bit) AS j;
SELECT 'takes', * FROM #takes;
-- the other numeric pairings
UPDATE #takes SET d = j.i, b = j.i, f = j.n FROM OPENJSON(N'{"i":0,"n":0}') WITH (i int, n decimal(12,2)) AS j;
SELECT 'takes more', d, b, f FROM #takes;
GO
-- a type the column cannot take: the statement fails whatever rows the filter keeps
UPDATE #takes SET i = j.dt FROM OPENJSON(N'{"dt":"2020-01-01"}') WITH (dt date) AS j WHERE 1 = 1;
GO
UPDATE #takes SET i = j.dt FROM OPENJSON(N'{"dt":"2020-01-01"}') WITH (dt date) AS j WHERE 1 = 0;
