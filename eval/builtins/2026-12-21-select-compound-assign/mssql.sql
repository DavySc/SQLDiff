-- SELECT @v op= expr vs SELECT @v = @v op (expr), SQL Server 2022.
SET NOCOUNT ON;
SELECT @@VERSION;
CREATE TABLE #t (id int, s varchar(10), n int);
DECLARE @a varchar(100), @b varchar(100), @i int, @j int;
DECLARE @case int = 0;
WHILE @case < 3
BEGIN
  DELETE FROM #t;
  IF @case >= 1 INSERT #t VALUES (1,'x',5);
  IF @case >= 2 INSERT #t VALUES (2,'y',7), (3,NULL,NULL);
  SELECT CONCAT('--- rows: ', (SELECT COUNT(*) FROM #t));
  SELECT @a = 'A', @b = 'A';
  SELECT @a += ' WITH ' + STRING_AGG(s, ', ') WITHIN GROUP (ORDER BY id) FROM #t;
  SELECT @b = @b + (' WITH ' + STRING_AGG(s, ', ') WITHIN GROUP (ORDER BY id)) FROM #t;
  SELECT 'string_agg', ISNULL(@a,'<null>'), ISNULL(@b,'<null>');
  SELECT @i = 100, @j = 100; SELECT @i += SUM(n) FROM #t; SELECT @j = @j + (SUM(n)) FROM #t;
  SELECT 'sum', ISNULL(CAST(@i AS varchar),'<null>'), ISNULL(CAST(@j AS varchar),'<null>');
  SELECT @i = 100, @j = 100; SELECT @i += COUNT(*) FROM #t; SELECT @j = @j + (COUNT(*)) FROM #t;
  SELECT 'count', @i, @j;
  SELECT @i = NULL, @j = NULL; SELECT @i += COUNT(*) FROM #t; SELECT @j = @j + (COUNT(*)) FROM #t;
  SELECT 'null @v', ISNULL(CAST(@i AS varchar),'<null>'), ISNULL(CAST(@j AS varchar),'<null>');
  SELECT @a = NULL, @b = NULL; SELECT @a += MAX(s) FROM #t; SELECT @b = @b + (MAX(s)) FROM #t;
  SELECT 'null @v str', ISNULL(@a,'<null>'), ISNULL(@b,'<null>');
  SELECT @i = 100, @j = 100; SELECT @i -= COUNT(*) + 1 FROM #t; SELECT @j = @j - (COUNT(*) + 1) FROM #t;
  SELECT '-= a+b', @i, @j;
  SELECT @i = 100, @j = 100; SELECT @i *= COUNT(*) + 2 FROM #t; SELECT @j = @j * (COUNT(*) + 2) FROM #t;
  SELECT '*= a+b', @i, @j;
  SELECT @i = 100, @j = 100; SELECT @i /= COUNT(*) + 2 FROM #t; SELECT @j = @j / (COUNT(*) + 2) FROM #t;
  SELECT '/= a+b', @i, @j;
  SELECT @i = 100, @j = 100; SELECT @i %= COUNT(*) + 6 FROM #t; SELECT @j = @j % (COUNT(*) + 6) FROM #t;
  SELECT '%= a+b', @i, @j;
  SELECT @i = 6, @j = 6; SELECT @i &= COUNT(*) | 1 FROM #t; SELECT @j = @j & (COUNT(*) | 1) FROM #t;
  SELECT '&=', @i, @j;
  SELECT @i = 6, @j = 6; SELECT @i |= COUNT(*) & 1 FROM #t; SELECT @j = @j | (COUNT(*) & 1) FROM #t;
  SELECT '|=', @i, @j;
  SELECT @i = 6, @j = 6; SELECT @i ^= COUNT(*) & 3 FROM #t; SELECT @j = @j ^ (COUNT(*) & 3) FROM #t;
  SELECT '^=', @i, @j;
  -- mixed list
  SELECT @i = 100, @a = 'old'; SELECT @i += SUM(n), @a = MAX(s) FROM #t;
  SELECT 'mixed agg', ISNULL(CAST(@i AS varchar),'<null>'), ISNULL(@a,'<null>');
  SELECT @i = 100, @a = 'old'; SELECT @i += n, @a = s FROM #t;
  SELECT 'mixed rows', ISNULL(CAST(@i AS varchar),'<null>'), ISNULL(@a,'<null>');
  -- non-aggregate over several rows
  SELECT @a = 'S', @b = 'S';
  SELECT @a += ISNULL(s,'-') FROM #t; SELECT @b = @b + ISNULL(s,'-') FROM #t;
  SELECT 'rows +=', @a, @b;
  SELECT @i = 0, @j = 0; SELECT @i += 1 FROM #t; SELECT @j = @j + 1 FROM #t;
  SELECT 'rows += 1', @i, @j;
  SET @case += 1;
END
-- no FROM
DECLARE @k int = 10; SELECT @k -= 2 + 3; SELECT 'no from', @k;
