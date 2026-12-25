SELECT current_setting('server_version');
CREATE TEMP TABLE t (id int, b boolean);
INSERT INTO t VALUES (1, FALSE), (2, TRUE), (3, NULL);
SELECT 'b = FALSE' AS probe, id FROM t WHERE b = FALSE ORDER BY id;
SELECT 'b <> FALSE', id FROM t WHERE b <> FALSE ORDER BY id;
SELECT 'b = TRUE', id FROM t WHERE b = TRUE ORDER BY id;
SELECT 'b <> TRUE', id FROM t WHERE b <> TRUE ORDER BY id;
SELECT 'NOT b', id FROM t WHERE NOT b ORDER BY id;
SELECT 'b', id FROM t WHERE b ORDER BY id;
SELECT 'NOT b = FALSE', id FROM t WHERE NOT b = FALSE ORDER BY id;
SELECT 'b IS NULL', id FROM t WHERE b IS NULL ORDER BY id;
-- Why other numbers are refused: there is no boolean = integer.
SELECT 'b = 2', id FROM t WHERE b = 2;
