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
