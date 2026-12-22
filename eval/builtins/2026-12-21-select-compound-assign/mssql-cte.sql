-- WITH ... SELECT @v = ... FROM cte, SQL Server 2022: the SELECT assigns as one without WITH.
SET NOCOUNT ON;
CREATE TABLE #d (id int);
DECLARE @n int = -1, @m int = -1;
WITH c AS (SELECT id FROM #d) SELECT @n = id FROM c; SELECT 'no rows', @n;
WITH c AS (SELECT id FROM #d) SELECT @n = COUNT(*) FROM c; SELECT 'count of no rows', @n;
INSERT #d VALUES (1),(2),(3);
WITH c AS (SELECT id FROM #d) SELECT @n = id FROM c ORDER BY id; SELECT 'rows, last wins', @n;
SET @n = 100; WITH c AS (SELECT id FROM #d) SELECT @n += COUNT(*) FROM c a JOIN c b ON a.id = b.id; SELECT '+= count, cte twice', @n;
WITH r AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM r WHERE i < 4) SELECT @m = i FROM r; SELECT 'recursive rows', @m;
