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
