CREATE TEMP TABLE t (id int NOT NULL PRIMARY KEY);
INSERT INTO t SELECT generate_series(1, 200);
CREATE TEMP TABLE r (id int);
DO $$ BEGIN FOR i IN 1..20 LOOP INSERT INTO r SELECT id FROM t ORDER BY gen_random_uuid() LIMIT 1; END LOOP; END $$;
SELECT 'Q1 distinct first ids of 20 runs', COUNT(DISTINCT id) FROM r;
SELECT 'Q2 rows in place of 200', COUNT(*) FILTER (WHERE pos = id) FROM (SELECT id, ROW_NUMBER() OVER () AS pos FROM (SELECT id FROM t ORDER BY gen_random_uuid()) s) x;
SELECT 'Q3 distinct keys of 200', COUNT(DISTINCT k), COUNT(*) FILTER (WHERE k IS NULL) FROM (SELECT gen_random_uuid() AS k FROM t) x;
SELECT 'Q4 order', v FROM (VALUES ('00000000-0000-0000-0000-010000000000'::uuid), ('01000000-0000-0000-0000-000000000000'::uuid)) x(v) ORDER BY v;
