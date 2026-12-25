SET NOCOUNT ON;
-- One row per case: the column type, the stored value, the literal, and what
-- `col = lit` and `col <> lit` are (T, F or U).
CREATE TABLE #r (ord int IDENTITY, case_ varchar(40), stored varchar(30), eq char(1), ne char(1));
CREATE TABLE #a (d2 datetime2(7), d date, t time(7), dt datetime, sd smalldatetime, d20 datetime2(0));
INSERT #a (d2, d, t) VALUES ('9999-12-31 23:59:59.999999', '2020-02-29', '23:59:59.999999');
INSERT #r SELECT 'datetime2(7) stored literal', CONVERT(varchar(30), d2, 121), CASE WHEN d2 = '9999-12-31 23:59:59.999999' THEN 'T' WHEN NOT d2 = '9999-12-31 23:59:59.999999' THEN 'F' ELSE 'U' END, CASE WHEN d2 <> '9999-12-31 23:59:59.999999' THEN 'T' WHEN NOT d2 <> '9999-12-31 23:59:59.999999' THEN 'F' ELSE 'U' END FROM #a;
INSERT #r SELECT 'date stored literal', CONVERT(varchar(30), d), CASE WHEN d = '2020-02-29' THEN 'T' ELSE 'F' END, CASE WHEN d <> '2020-02-29' THEN 'T' ELSE 'F' END FROM #a;
INSERT #r SELECT 'time(7) stored literal', CONVERT(varchar(30), t), CASE WHEN t = '23:59:59.999999' THEN 'T' ELSE 'F' END, CASE WHEN t <> '23:59:59.999999' THEN 'T' ELSE 'F' END FROM #a;
UPDATE #a SET d2 = '2020-01-01', d = '2020-03-01', t = '00:00:00';
INSERT #r SELECT 'datetime2(7) stored other', CONVERT(varchar(30), d2, 121), CASE WHEN d2 = '9999-12-31 23:59:59.999999' THEN 'T' ELSE 'F' END, CASE WHEN d2 <> '9999-12-31 23:59:59.999999' THEN 'T' ELSE 'F' END FROM #a;
INSERT #r SELECT 'date stored other', CONVERT(varchar(30), d), CASE WHEN d = '2020-02-29' THEN 'T' ELSE 'F' END, CASE WHEN d <> '2020-02-29' THEN 'T' ELSE 'F' END FROM #a;
INSERT #r SELECT 'time(7) stored other', CONVERT(varchar(30), t), CASE WHEN t = '23:59:59.999999' THEN 'T' ELSE 'F' END, CASE WHEN t <> '23:59:59.999999' THEN 'T' ELSE 'F' END FROM #a;
UPDATE #a SET d2 = NULL, d = NULL, t = NULL;
INSERT #r SELECT 'datetime2(7) stored NULL', 'NULL', CASE WHEN d2 = '9999-12-31 23:59:59.999999' THEN 'T' WHEN NOT d2 = '9999-12-31 23:59:59.999999' THEN 'F' ELSE 'U' END, CASE WHEN d2 <> '9999-12-31 23:59:59.999999' THEN 'T' WHEN NOT d2 <> '9999-12-31 23:59:59.999999' THEN 'F' ELSE 'U' END FROM #a;
-- Admitted for datetime and smalldatetime: multiples of 10 ms, whole minutes.
-- In the datetime row the second T/F is `col = CAST(lit AS datetime2(7))`,
-- not `<>`.
UPDATE #a SET dt = '2020-01-01 10:00:00.010', sd = '2020-01-01 10:01:00';
INSERT #r SELECT 'datetime stored .01', CONVERT(varchar(30), dt, 121), CASE WHEN dt = '2020-01-01 10:00:00.01' THEN 'T' ELSE 'F' END, CASE WHEN dt = CAST('2020-01-01 10:00:00.01' AS datetime2(7)) THEN 'T' ELSE 'F' END FROM #a;
INSERT #r SELECT 'smalldatetime stored minute', CONVERT(varchar(30), sd, 121), CASE WHEN sd = '2020-01-01 10:01:00' THEN 'T' ELSE 'F' END, CASE WHEN sd <> '2020-01-01 10:01:00' THEN 'T' ELSE 'F' END FROM #a;
-- Refused: the column cannot hold the literal's value (the value stored from
-- it is another one). Here `eq` compares the stored value with the value at
-- full precision.
UPDATE #a SET dt = CAST('2020-01-01 10:00:00.999999' AS datetime2(7)), sd = CAST('2020-01-01 10:00:29' AS datetime2(7)), d20 = CAST('2020-01-01 10:00:00.4' AS datetime2(7));
INSERT #r SELECT 'datetime given .999999', CONVERT(varchar(30), dt, 121), CASE WHEN dt = CAST('2020-01-01 10:00:00.999999' AS datetime2(7)) THEN 'T' ELSE 'F' END, '-' FROM #a;
INSERT #r SELECT 'smalldatetime given :29', CONVERT(varchar(30), sd, 121), CASE WHEN sd = CAST('2020-01-01 10:00:29' AS datetime2(7)) THEN 'T' ELSE 'F' END, '-' FROM #a;
INSERT #r SELECT 'datetime2(0) given .4', CONVERT(varchar(30), d20, 121), CASE WHEN d20 = '2020-01-01 10:00:00.4' THEN 'T' ELSE 'F' END, '-' FROM #a;
SELECT case_, stored, eq, ne FROM #r ORDER BY ord;
