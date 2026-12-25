-- As ms-temporal.sql: column type and stored value, then `col = lit` and
-- `col <> lit` (T, F or U).
CREATE TEMP TABLE r (ord serial, case_ text, stored text, eq text, ne text);
CREATE TEMP TABLE a (ts6 timestamp(6), d date, t time(6), ts3 timestamp(3), ts0 timestamp(0));
CREATE FUNCTION pg_temp.v(b boolean) RETURNS text LANGUAGE sql AS $$ SELECT coalesce(CASE WHEN b THEN 'T' WHEN NOT b THEN 'F' END, 'U') $$;
INSERT INTO a (ts6, d, t) VALUES ('9999-12-31 23:59:59.999999', '2020-02-29', '23:59:59.999999');
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(6) stored literal', ts6::text, pg_temp.v(ts6 = '9999-12-31 23:59:59.999999'), pg_temp.v(ts6 <> '9999-12-31 23:59:59.999999') FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'date stored literal', d::text, pg_temp.v(d = '2020-02-29'), pg_temp.v(d <> '2020-02-29') FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'time(6) stored literal', t::text, pg_temp.v(t = '23:59:59.999999'), pg_temp.v(t <> '23:59:59.999999') FROM a;
UPDATE a SET ts6 = '2020-01-01', d = '2020-03-01', t = '00:00:00';
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(6) stored other', ts6::text, pg_temp.v(ts6 = '9999-12-31 23:59:59.999999'), pg_temp.v(ts6 <> '9999-12-31 23:59:59.999999') FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'date stored other', d::text, pg_temp.v(d = '2020-02-29'), pg_temp.v(d <> '2020-02-29') FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'time(6) stored other', t::text, pg_temp.v(t = '23:59:59.999999'), pg_temp.v(t <> '23:59:59.999999') FROM a;
UPDATE a SET ts6 = NULL, d = NULL, t = NULL;
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(6) stored NULL', 'NULL', pg_temp.v(ts6 = '9999-12-31 23:59:59.999999'), pg_temp.v(ts6 <> '9999-12-31 23:59:59.999999') FROM a;
-- The other side of T-SQL datetime and smalldatetime columns.
UPDATE a SET ts3 = '2020-01-01 10:00:00.01', ts0 = '2020-01-01 10:01:00';
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(3) stored .01', ts3::text, pg_temp.v(ts3 = '2020-01-01 10:00:00.01'), pg_temp.v(ts3 <> '2020-01-01 10:00:00.01') FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(0) stored minute', ts0::text, pg_temp.v(ts0 = '2020-01-01 10:01:00'), pg_temp.v(ts0 <> '2020-01-01 10:01:00') FROM a;
-- Refused: the column cannot hold the literal's value.
UPDATE a SET ts0 = '2020-01-01 10:00:00.4', ts3 = '2020-01-01 10:00:00.999999';
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(0) given .4', ts0::text, pg_temp.v(ts0 = '2020-01-01 10:00:00.4'), '-' FROM a;
INSERT INTO r (case_, stored, eq, ne) SELECT 'timestamp(3) given .999999', ts3::text, pg_temp.v(ts3 = '2020-01-01 10:00:00.999999'), '-' FROM a;
SELECT case_, stored, eq, ne FROM r ORDER BY ord;
