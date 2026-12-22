-- The converted forms (sqldiff convert of the statements in mssql-cte.sql), PostgreSQL 18.
CREATE TEMP TABLE d (id int);
CREATE TEMP TABLE log (n int, m int);
CREATE OR REPLACE PROCEDURE pg_temp.p() LANGUAGE plpgsql AS $$
DECLARE v_n int := -1; v_m int := -1;
BEGIN
  DECLARE sqldiff_r record;
  BEGIN
    FOR sqldiff_r IN WITH c AS (SELECT id FROM d) SELECT id AS sqldiff_c1 FROM c LOOP v_n := sqldiff_r.sqldiff_c1; END LOOP;
  END;
  RAISE NOTICE 'no rows %', v_n;
  WITH c AS (SELECT id FROM d) SELECT COUNT(*) INTO v_n FROM c;
  RAISE NOTICE 'count of no rows %', v_n;
  INSERT INTO d VALUES (1),(2),(3);
  DECLARE sqldiff_r record;
  BEGIN
    FOR sqldiff_r IN WITH c AS (SELECT id FROM d) SELECT id AS sqldiff_c1 FROM c ORDER BY id NULLS FIRST LOOP v_n := sqldiff_r.sqldiff_c1; END LOOP;
  END;
  RAISE NOTICE 'rows, last wins %', v_n;
  v_n := 100;
  WITH c AS (SELECT id FROM d) SELECT v_n + (COUNT(*)) INTO v_n FROM c a JOIN c b ON a.id = b.id;
  RAISE NOTICE '+= count, cte twice %', v_n;
  DECLARE sqldiff_r record;
  BEGIN
    FOR sqldiff_r IN WITH RECURSIVE r AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM r WHERE i < 4) SELECT i AS sqldiff_c1 FROM r LOOP v_m := sqldiff_r.sqldiff_c1; END LOOP;
  END;
  RAISE NOTICE 'recursive rows %', v_m;
END $$;
CALL pg_temp.p();
