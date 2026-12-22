SET NOCOUNT ON;
CREATE TABLE #t (id int NOT NULL PRIMARY KEY);
INSERT INTO #t SELECT TOP 200 ROW_NUMBER() OVER (ORDER BY (SELECT 1)) FROM sys.all_objects;
-- Q1: is NEWID() in ORDER BY drawn once per row? 20 runs of TOP 1: how many different ids come first.
DECLARE @r TABLE (id int); DECLARE @i int = 0;
WHILE @i < 20 BEGIN INSERT INTO @r SELECT TOP 1 id FROM #t ORDER BY NEWID(); SET @i += 1; END;
SELECT 'Q1 distinct first ids of 20 runs' AS q, COUNT(DISTINCT id) AS n FROM @r;
-- Q2: one run, is the order a shuffle (not the key order, not its reverse)?
DECLARE @o TABLE (pos int IDENTITY(1,1), id int);
INSERT INTO @o (id) SELECT id FROM #t ORDER BY NEWID();
SELECT 'Q2 rows in place of 200' AS q, SUM(CASE WHEN pos = id THEN 1 ELSE 0 END) AS n FROM @o;
-- Q3: the key is never NULL and never repeats.
SELECT 'Q3 distinct keys of 200' AS q, COUNT(DISTINCT k) AS n, SUM(CASE WHEN k IS NULL THEN 1 ELSE 0 END) AS nulls FROM (SELECT NEWID() AS k FROM #t) x;
-- Q4: uniqueidentifier and uuid order the same value differently.
SELECT 'Q4 order' AS q, v FROM (VALUES (CAST('00000000-0000-0000-0000-010000000000' AS uniqueidentifier)), (CAST('01000000-0000-0000-0000-000000000000' AS uniqueidentifier))) x(v) ORDER BY v;
