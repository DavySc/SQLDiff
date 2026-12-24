CREATE TEMP TABLE item (item_id int PRIMARY KEY, qty int, flag int);
INSERT INTO item VALUES (1, 1, 1), (0, 0, 0);
CREATE PROCEDURE pg_temp.eq(p_id integer, INOUT p_a integer, INOUT p_b integer) LANGUAGE plpgsql AS $$
BEGIN DECLARE r record; BEGIN FOR r IN SELECT item_id AS c1, qty AS c2 FROM item WHERE flag = p_id ORDER BY qty NULLS FIRST LIMIT 1 LOOP p_a := r.c1; p_b := r.c2; END LOOP; END; END; $$;
CREATE PROCEDURE pg_temp.ne(p_id integer, INOUT p_a integer, INOUT p_b integer) LANGUAGE plpgsql AS $$
BEGIN DECLARE r record; BEGIN FOR r IN SELECT item_id AS c1, qty AS c2 FROM item WHERE flag <> p_id ORDER BY qty NULLS FIRST LIMIT 1 LOOP p_a := r.c1; p_b := r.c2; END LOOP; END; END; $$;
CREATE PROCEDURE pg_temp.outonly(p_id integer, OUT p_a integer) LANGUAGE plpgsql AS $$
BEGIN DECLARE r record; BEGIN FOR r IN SELECT item_id AS c1 FROM item WHERE flag = p_id LIMIT 1 LOOP p_a := r.c1; END LOOP; END; END; $$;
\echo eq one row
CALL pg_temp.eq(0, 7, 8);
\echo ne one row
CALL pg_temp.ne(0, 7, 8);
\echo eq no row (INOUT, caller 7, 8)
CALL pg_temp.eq(5, 7, 8);
\echo eq no row (OUT mode)
CALL pg_temp.outonly(5, NULL);
