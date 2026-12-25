SET NOCOUNT ON;
SELECT CAST(SERVERPROPERTY('ProductVersion') AS varchar(20)) AS version;
CREATE TABLE #t (id int, b bit NULL);
INSERT #t VALUES (1, 0), (2, 1), (3, NULL);
SELECT 'b = 0' AS probe, id FROM #t WHERE b = 0;
SELECT 'b <> 0', id FROM #t WHERE b <> 0;
SELECT 'b = 1', id FROM #t WHERE b = 1;
SELECT 'b <> 1', id FROM #t WHERE b <> 1;
SELECT 'NOT b = 0', id FROM #t WHERE NOT b = 0;
SELECT 'b IS NULL', id FROM #t WHERE b IS NULL;
-- Why other numbers are refused: the bit is compared as int.
SELECT 'b = 2', id FROM #t WHERE b = 2;
