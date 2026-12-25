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
GO
-- a document value wrapped in a conversion or a null replacement: every value
-- the search picks (a one-letter string, 0, a date, false) is non-null, so
-- ISNULL and COALESCE return it
CREATE TABLE #w (id int, v varchar(20) NOT NULL, cs nvarchar(20) COLLATE Latin1_General_CS_AS, c char(3), n int, ti tinyint, m decimal(38,38), f float, sm smallmoney, b bit, dt date);
INSERT #w VALUES (0, 'z', 'z', 'z', 1, 1, 0.5, 1, 1, 1, '2001-02-03'), (1, 'y', NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
DECLARE @D nvarchar(max) = N'{"s":"a","i":0,"n":0,"dt":"2020-01-01","t":false}';
UPDATE #w SET v = j.s, cs = j.s, c = j.s FROM OPENJSON(@D) WITH (s nvarchar(50)) AS j;
SELECT 'converted', id, v, cs, c FROM #w ORDER BY id;
UPDATE #w SET v = ISNULL(j.s, #w.v), cs = ISNULL(j.s, #w.cs), c = ISNULL(j.s, #w.c), n = ISNULL(j.i, #w.n), ti = ISNULL(j.i, #w.ti), m = ISNULL(j.n, #w.m), f = ISNULL(j.i, #w.f), sm = ISNULL(j.i, #w.sm), b = ISNULL(j.t, #w.b), dt = ISNULL(j.dt, #w.dt)
FROM OPENJSON(@D) WITH (s nvarchar(50), i int, n decimal(2,2), dt date, t bit) AS j;
SELECT 'isnull', id, v, cs, c, n, ti, m, f, sm, b, dt FROM #w ORDER BY id;
UPDATE #w SET v = COALESCE(j.s, #w.v), cs = COALESCE(j.s, #w.cs), c = COALESCE(j.s, #w.c), n = COALESCE(j.i, #w.n), ti = COALESCE(j.i, #w.ti), m = COALESCE(j.n, #w.m), f = COALESCE(j.i, #w.f), sm = COALESCE(j.i, #w.sm), b = COALESCE(j.t, #w.b), dt = COALESCE(j.dt, #w.dt)
FROM OPENJSON(@D) WITH (s nvarchar(50), i int, n decimal(2,2), dt date, t bit) AS j;
SELECT 'coalesce', id, v, cs, c, n, ti, m, f, sm, b, dt FROM #w ORDER BY id;
UPDATE #w SET v = COALESCE(j.s, NULL), n = ISNULL(j.i, NULL) FROM OPENJSON(@D) WITH (s nvarchar(50), i int) AS j;
SELECT 'null replacement', id, v, n FROM #w ORDER BY id;
GO
-- refused replacements that fail although the document value is not null
CREATE TABLE #r (v varchar(20), n int);
INSERT #r VALUES ('z', 1);
GO
UPDATE #r SET v = COALESCE(j.s, #r.n) FROM OPENJSON(N'{"s":"a"}') WITH (s nvarchar(50)) AS j;
GO
UPDATE #r SET v = COALESCE(j.s, 0) FROM OPENJSON(N'{"s":"a"}') WITH (s nvarchar(50)) AS j;
GO
UPDATE #r SET n = COALESCE(j.i, 'x') FROM OPENJSON(N'{"i":0}') WITH (i int) AS j;
SELECT 'literal of another family', v, n FROM #r;
GO
UPDATE #r SET n = 100 / j.i FROM OPENJSON(N'{"i":0}') WITH (i int) AS j;
GO
UPDATE #r SET v = j.s FROM OPENJSON(N'{"s":"abcdefghijklmnopqrstu"}') WITH (s nvarchar(50)) AS j;
GO
