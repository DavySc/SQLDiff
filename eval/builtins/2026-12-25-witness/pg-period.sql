SELECT current_setting('server_version');
CREATE TEMP TABLE item (item_id integer PRIMARY KEY, ts timestamp NOT NULL, ts6 timestamp(6) NOT NULL);
INSERT INTO item VALUES (1, '9999-12-31 23:59:59.999999', '9999-12-31 23:59:59.999999');
SELECT 'stored', ts, ts6 FROM item;
SELECT 'ts = end', item_id FROM item WHERE ts = '9999-12-31 23:59:59.999999';
SELECT 'ts6 = end', item_id FROM item WHERE ts6 = '9999-12-31 23:59:59.999999';
SELECT 'ts <> end', count(*) FROM item WHERE ts <> '9999-12-31 23:59:59.999999';
-- Why the other side's literal is refused: PostgreSQL rounds the 7th digit up.
SELECT '7 digits', '9999-12-31 23:59:59.9999999'::timestamp;
-- And a column with fewer fraction digits does not hold the value.
SELECT 'timestamp(3)', '9999-12-31 23:59:59.999999'::timestamp(3);
