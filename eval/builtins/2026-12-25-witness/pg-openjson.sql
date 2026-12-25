CREATE TEMP TABLE item (item_id int PRIMARY KEY, name varchar(100), qty int);
INSERT INTO item VALUES (0, 'z', 1);
CREATE PROCEDURE pg_temp.u(p_doc text, p_id integer, p_qty integer, ne boolean) LANGUAGE plpgsql AS $$
BEGIN
  IF ne THEN
    UPDATE item SET name = j.name, qty = p_qty FROM (SELECT CAST(e ->> 'name' AS varchar(50)) AS name FROM jsonb_array_elements(CASE jsonb_typeof(CAST(p_doc AS jsonb)) WHEN 'object' THEN CASE CAST(p_doc AS jsonb) WHEN '{}' THEN '[]' ELSE jsonb_build_array(CAST(p_doc AS jsonb)) END ELSE CAST(p_doc AS jsonb) END) AS e) AS j WHERE item.item_id <> p_id;
  ELSE
    UPDATE item SET name = j.name, qty = p_qty FROM (SELECT CAST(e ->> 'name' AS varchar(50)) AS name FROM jsonb_array_elements(CASE jsonb_typeof(CAST(p_doc AS jsonb)) WHEN 'object' THEN CASE CAST(p_doc AS jsonb) WHEN '{}' THEN '[]' ELSE jsonb_build_array(CAST(p_doc AS jsonb)) END ELSE CAST(p_doc AS jsonb) END) AS e) AS j WHERE item.item_id = p_id;
  END IF;
END; $$;
CALL pg_temp.u('{"name":"a"}', 0, 2, false);
SELECT 'eq', * FROM item;
UPDATE item SET name = 'z', qty = 1;
CALL pg_temp.u('{"name":"a"}', 0, 2, true);
SELECT 'ne', * FROM item;
SELECT 'lax', count(*), min(CAST(e ->> 's' AS varchar(1))), min(CAST(e ->> 'm' AS text)), min(CAST(e ->> 'i' AS integer)), min(CAST(e ->> 'b' AS bigint)), min(CAST(e ->> 'd' AS decimal(3,3))), min(CAST(e ->> 'dt' AS date)), bool_and(CAST(e ->> 't' AS boolean))
FROM jsonb_array_elements(jsonb_build_array(CAST('{"s":"a","m":"a","i":0,"b":0,"d":0,"dt":"2020-01-01","t":true}' AS jsonb))) AS e;
SELECT 'strict', count(*), min(CAST(jsonb_path_query_first(e, 'strict $."s"') #>> '{}' AS varchar(1))), min(CAST(jsonb_path_query_first(e, 'strict $."i"') #>> '{}' AS integer)), min(CAST(jsonb_path_query_first(e, 'strict $."dt"') #>> '{}' AS date))
FROM jsonb_array_elements(jsonb_build_array(CAST('{"s":"a","i":0,"dt":"2020-01-01"}' AS jsonb))) AS e;
SELECT 'two types', CAST(e ->> 'a' AS varchar(5)), CAST(e ->> 'a' AS integer) FROM jsonb_array_elements(jsonb_build_array(CAST('{"a":"x"}' AS jsonb))) AS e;
CREATE TEMP TABLE takes (c char(5), v varchar(1), nv text, si smallint, i integer, bi bigint, b boolean, d decimal(2,2), f double precision, r real, dt date);
INSERT INTO takes DEFAULT VALUES;
UPDATE takes SET c = j.s, v = j.s, nv = j.s, si = j.i, i = j.l, bi = j.l, b = j.t, d = j.n, f = j.i, r = j.n, dt = j.dt
FROM (SELECT CAST(e ->> 's' AS varchar(50)) AS s, CAST(e ->> 'i' AS integer) AS i, CAST(e ->> 'l' AS bigint) AS l, CAST(e ->> 'n' AS decimal(12,2)) AS n, CAST(e ->> 'dt' AS date) AS dt, CAST(e ->> 't' AS boolean) AS t
      FROM jsonb_array_elements(jsonb_build_array(CAST('{"s":"a","i":0,"l":0,"n":0,"dt":"2020-01-01","t":false}' AS jsonb))) AS e) AS j;
SELECT 'takes', * FROM takes;
UPDATE takes SET d = j.i, f = j.n FROM (SELECT CAST('0' AS integer) AS i, CAST('0' AS decimal(12,2)) AS n) AS j;
SELECT 'takes more', d, f FROM takes;
UPDATE takes SET i = j.dt FROM (SELECT CAST('2020-01-01' AS date) AS dt) AS j WHERE true;
UPDATE takes SET i = j.dt FROM (SELECT CAST('2020-01-01' AS date) AS dt) AS j WHERE false;
-- a document value wrapped in a conversion or a null replacement
CREATE TEMP TABLE w (id integer, v varchar(20) NOT NULL, cs varchar(20) COLLATE "C", c char(3), n integer, m decimal(38,38), f double precision, b boolean, dt date);
INSERT INTO w VALUES (0, 'z', 'z', 'z', 1, 0.5, 1, true, '2001-02-03'), (1, 'y', NULL, NULL, NULL, NULL, NULL, NULL, NULL);
UPDATE w SET v = j.s, cs = j.s, c = j.s FROM (SELECT CAST(e ->> 's' AS varchar(50)) AS s FROM jsonb_array_elements(jsonb_build_array(CAST('{"s":"a"}' AS jsonb))) AS e) AS j;
SELECT 'converted', id, v, cs, c FROM w ORDER BY id;
UPDATE w SET v = COALESCE(j.s, w.v), cs = COALESCE(j.s, w.cs), c = COALESCE(j.s, w.c), n = COALESCE(j.i, w.n), m = COALESCE(j.n, w.m), f = COALESCE(j.i, w.f), b = COALESCE(j.t, w.b), dt = COALESCE(j.dt, w.dt)
FROM (SELECT CAST(e ->> 's' AS varchar(50)) AS s, CAST(e ->> 'i' AS integer) AS i, CAST(e ->> 'n' AS decimal(2,2)) AS n, CAST(e ->> 'dt' AS date) AS dt, CAST(e ->> 't' AS boolean) AS t
      FROM jsonb_array_elements(jsonb_build_array(CAST('{"s":"a","i":0,"n":0,"dt":"2020-01-01","t":false}' AS jsonb))) AS e) AS j;
SELECT 'coalesce', * FROM w ORDER BY id;
UPDATE w SET v = COALESCE(j.s, NULL), n = COALESCE(j.i, NULL) FROM (SELECT CAST('a' AS varchar(50)) AS s, CAST('0' AS integer) AS i) AS j;
SELECT 'null replacement', id, v, n FROM w ORDER BY id;
-- refused replacements that fail although the document value is not null
CREATE TEMP TABLE r (v varchar(20), n integer);
INSERT INTO r VALUES ('z', 1);
UPDATE r SET v = COALESCE(j.s, r.n) FROM (SELECT CAST('a' AS varchar(50)) AS s) AS j;
UPDATE r SET v = COALESCE(j.s, 0) FROM (SELECT CAST('a' AS varchar(50)) AS s) AS j;
UPDATE r SET n = COALESCE(j.i, 'x') FROM (SELECT CAST('0' AS integer) AS i) AS j;
UPDATE r SET n = 100 / j.i FROM (SELECT CAST('0' AS integer) AS i) AS j;
UPDATE r SET v = j.s FROM (SELECT CAST('abcdefghijklmnopqrstu' AS varchar(50)) AS s) AS j;
