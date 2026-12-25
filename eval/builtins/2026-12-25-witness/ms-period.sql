SET NOCOUNT ON;
SELECT CAST(SERVERPROPERTY('ProductVersion') AS varchar(20)) AS version;
IF DB_ID('xw') IS NULL CREATE DATABASE xw;
GO
USE xw;
GO
CREATE TABLE dbo.item (item_id int PRIMARY KEY, qty int,
    vf datetime2(7) GENERATED ALWAYS AS ROW START NOT NULL,
    vt datetime2(7) GENERATED ALWAYS AS ROW END NOT NULL,
    PERIOD FOR SYSTEM_TIME (vf, vt))
    WITH (SYSTEM_VERSIONING = ON (HISTORY_TABLE = dbo.item_history));
GO
INSERT dbo.item (item_id, qty) VALUES (1, 10), (2, 20), (3, 30);
SELECT 'after insert' AS probe, item_id, CONVERT(varchar(30), vt, 121) AS vt FROM dbo.item ORDER BY item_id;
UPDATE dbo.item SET qty = 11 WHERE item_id = 1;
DELETE FROM dbo.item WHERE item_id = 3;
SELECT 'after update and delete', item_id, CONVERT(varchar(30), vt, 121) FROM dbo.item ORDER BY item_id;
SELECT 'vt = end', item_id FROM dbo.item WHERE vt = '9999-12-31 23:59:59.9999999' ORDER BY item_id;
SELECT 'vt <> end', COUNT(*) FROM dbo.item WHERE vt <> '9999-12-31 23:59:59.9999999';
-- The rows that ended are in the history table, not in the table.
SELECT 'history', item_id, CASE WHEN vt = '9999-12-31 23:59:59.9999999' THEN 'end' ELSE 'earlier' END FROM dbo.item_history ORDER BY item_id;
GO
ALTER TABLE dbo.item SET (SYSTEM_VERSIONING = OFF);
DROP TABLE dbo.item;
DROP TABLE dbo.item_history;
