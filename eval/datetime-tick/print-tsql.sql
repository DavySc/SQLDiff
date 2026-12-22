SET NOCOUNT ON;
PRINT '';
PRINT N'unicode ☃';
PRINT 'a' + 'b';
SELECT 'after literal prints';
GO
PRINT 'a' + 1;
SELECT 'runs after failed PRINT (XACT_ABORT OFF)';
GO
DECLARE @s varchar(10) = REPLICATE('x', 9000);
PRINT REPLICATE(CAST('x' AS varchar(max)), 9000);
SELECT 'long print ok';
GO
