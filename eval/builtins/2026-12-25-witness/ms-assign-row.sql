SET NOCOUNT ON;
CREATE TABLE #item (item_id int PRIMARY KEY, qty int, flag int);
INSERT #item VALUES (1, 1, 1), (0, 0, 0);
GO
CREATE PROCEDURE #eq @Id int, @a int OUTPUT, @b int OUTPUT AS
  SELECT TOP 1 @a = item_id, @b = qty FROM #item WHERE flag = @Id ORDER BY qty;
GO
CREATE PROCEDURE #ne @Id int, @a int OUTPUT, @b int OUTPUT AS
  SELECT TOP 1 @a = item_id, @b = qty FROM #item WHERE flag <> @Id ORDER BY qty;
GO
DECLARE @a int = 7, @b int = 8;
EXEC #eq 0, @a OUTPUT, @b OUTPUT; SELECT 'eq one row', @a, @b;
SET @a = 7; SET @b = 8;
EXEC #ne 0, @a OUTPUT, @b OUTPUT; SELECT 'ne one row', @a, @b;
SET @a = 7; SET @b = 8;
EXEC #eq 5, @a OUTPUT, @b OUTPUT; SELECT 'eq no row (caller 7, 8)', @a, @b;
