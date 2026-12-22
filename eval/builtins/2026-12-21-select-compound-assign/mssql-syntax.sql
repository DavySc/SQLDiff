-- Which spellings are assignments at all, SQL Server 2022.
SET NOCOUNT ON;
DECLARE @a int = 5; SELECT @a >= 1;
GO
DECLARE @a int = 5; SELECT @a <= 1;
GO
DECLARE @a int = 5; SELECT @a != 1;
GO
DECLARE @a int = 5; SELECT @a <> 1;
GO
DECLARE @a int = 5; SELECT @a !< 1;
GO
DECLARE @a int = 5; SELECT @a + = 1; SELECT 'spaced += gives', @a;
GO
DECLARE @a int = 5, @b int = 1; SELECT @a += 1, @b += @a; SELECT 'left to right', @a, @b;
GO
CREATE TABLE #u (x int); INSERT #u VALUES (1),(2);
DECLARE @a int = 0; SELECT @a += x * 10 FROM #u; SELECT 'accumulates', @a;
GO
