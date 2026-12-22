-- The PostgreSQL forms: SELECT v op (agg) INTO v over zero rows and several.
CREATE TEMP TABLE t (id int, s varchar(10), n int);
DO $$ DECLARE v_a varchar(100) := 'A'; v_i int := 100; BEGIN
  SELECT v_a || (' WITH ' || string_agg(s, ', ' ORDER BY id)) INTO v_a FROM t;
  SELECT v_i - (count(*) + 1) INTO v_i FROM t;
  RAISE NOTICE 'rows 0: % %', coalesce(v_a,'<null>'), v_i;
END $$;
INSERT INTO t VALUES (1,'x',5), (2,'y',7), (3,NULL,NULL);
DO $$ DECLARE v_a varchar(100) := 'A'; v_i int := 100; BEGIN
  SELECT v_a || (' WITH ' || string_agg(s, ', ' ORDER BY id)) INTO v_a FROM t;
  SELECT v_i - (count(*) + 1) INTO v_i FROM t;
  RAISE NOTICE 'rows 3: % %', coalesce(v_a,'<null>'), v_i;
END $$;
SELECT 'xor', 6 # 3, 'power', 6 ^ 3;
