SET NOCOUNT ON;
DECLARE @a float = 1e-200, @b float = 1e200, @t float = 2.2250738585072014E-308, @z float;
SELECT 'underflow mul', @a*@a;
SELECT 'sub', CAST(@t AS float)/4;
SELECT 'subx3', (@t/4)*3;
GO
DECLARE @b float = 1e200; SELECT 'overflow mul', @b*@b;
GO
DECLARE @b float = 1e200; SELECT 'overflow add', (@b*1e108)+(@b*1e108);
GO
DECLARE @b float = 1; SELECT 'div0', @b/0;
GO
DECLARE @b float = 1e200; SELECT 'div overflow', @b/1e-200;
GO
DECLARE @b float = 0.1; SELECT 'types', SQL_VARIANT_PROPERTY(CAST(@b*8 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(@b*0.25 AS sql_variant),'BaseType'),SQL_VARIANT_PROPERTY(CAST(@b/3 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(RAND()*8 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(CEILING(RAND()*8) AS sql_variant),'BaseType');
SELECT 'vals', CONVERT(varchar(40), @b*8, 3), CONVERT(varchar(40), @b*3, 3), CONVERT(varchar(40), @b/3, 3), CONVERT(varchar(40), @b*0.3, 3), CONVERT(varchar(40), @b*CAST(12345678901234567890.123456789 AS decimal(38,9)), 3), CONVERT(varchar(40), @b*9007199254740993, 3), CONVERT(varchar(40), @b % 1,3);
GO
DECLARE @b float = 0.1; SELECT 'mod', @b % 3;
GO
DECLARE @b float = 5e-324; SELECT 'denorm', CONVERT(varchar(40), @b, 3), CONVERT(varchar(40), @b*8, 3), CONVERT(varchar(40), @b/3, 3);
GO
SET NOCOUNT ON;
DECLARE @b float = 0.1;
SELECT 'vals', CONVERT(varchar(40), @b*8, 3), CONVERT(varchar(40), @b*3, 3), CONVERT(varchar(40), @b/3, 3), CONVERT(varchar(40), @b*0.3, 3), CONVERT(varchar(40), @b*CAST(12345678901234567890.123456789 AS decimal(38,9)), 3), CONVERT(varchar(40), @b*9007199254740993, 3);
SELECT 'types', SQL_VARIANT_PROPERTY(CAST(@b*8 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(@b*0.25 AS sql_variant),'BaseType'),SQL_VARIANT_PROPERTY(CAST(@b/3 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(RAND()*8 AS sql_variant),'BaseType'), SQL_VARIANT_PROPERTY(CAST(CEILING(RAND()*8) AS sql_variant),'BaseType');
DECLARE @t float = 2.2250738585072014E-308;
SELECT 'tiny/3', CONVERT(varchar(40), @t/3, 3), CONVERT(varchar(40), (@t/4503599627370496), 3), CONVERT(varchar(40), (@t/4503599627370496)/3, 3), CONVERT(varchar(40), (@t/4503599627370496)*0.3, 3);
GO
-- whole floats into an integer
DECLARE @n int, @h float = 0.5, @q float = 0.95, @r float = 0.25, @b bigint = 9007199254740993, @one float = 1;
SET @n = CEILING(@h * 30) * 100 + 1000; SELECT 'a', @n;
SET @n = 5 - CEILING(@q * 10); SELECT 'b', @n;
SET @n = 7 * (1 + FLOOR(@r * 10)); SELECT 'c', @n;
SET @n = CAST(2.5 AS float); SELECT 'trunc', @n;
SELECT 'big', CAST(@b * @one AS bigint);
GO
-- bigint to float rounds to nearest (2^53 + 3 gives ...996), and CASE / COALESCE with a fraction in one branch
DECLARE @b bigint = 9007199254740995, @one float = 1, @q int = 2, @f float = 1.5, @n int, @nf float = NULL, @r real = 3.5;
SELECT 'big3', CAST(@b * @one AS bigint);
SET @n = CASE WHEN @q = 1 THEN FLOOR(@f) ELSE @f END; SELECT 'case', @n;
SET @n = COALESCE(FLOOR(@nf), @r); SELECT 'coalesce', @n;
SET @n = CASE WHEN @q = 1 THEN @q ELSE @f END; SELECT 'case int first', @n;
GO
