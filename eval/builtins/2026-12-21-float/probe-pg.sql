select 'underflow mul', 1e-200::float8*1e-200::float8;
select 'sub', 2.2250738585072014E-308::float8/4, (2.2250738585072014E-308::float8/4)*3;
select 'overflow mul', 1e200::float8*1e200::float8;
select 'div0', 1::float8/0;
select 'div overflow', 1e200::float8/1e-200;
select pg_typeof(0.1::float8*8), pg_typeof(0.1::float8*0.25), pg_typeof(0.1::float8/3), pg_typeof(random()*8), pg_typeof(ceiling(random()*8));
select 0.1::float8*8, 0.1::float8*3, 0.1::float8/3, 0.1::float8*0.3, 0.1::float8*12345678901234567890.123456789::numeric(38,9), 0.1::float8*9007199254740993;
select 5e-324::float8, 5e-324::float8*8;
select 5e-324::float8/3;
select 2.2250738585072014E-308::float8/3, 2.2250738585072014E-308::float8/4503599627370496;
select (2.2250738585072014E-308::float8/4503599627370496)/3;
-- whole floats into an integer
do $$ declare n integer; b bigint := 9007199254740993; begin
 n := ceiling(0.5::float8 * 30) * 100 + 1000; raise notice 'a %', n;
 n := 5 - ceiling(0.95::float8 * 10); raise notice 'b %', n;
 n := 7 * (1 + floor(0.25::float8 * 10)); raise notice 'c %', n;
 n := 2.5::float8; raise notice 'round %', n;
 raise notice 'big %', (b * 1::float8)::bigint;
end $$;
do $$ declare b bigint := 9007199254740995; q integer := 2; f float8 := 1.5; n integer; nf float8; r real := 3.5; begin
 raise notice 'big3 %', (b * 1::float8)::bigint;
 n := CASE WHEN q = 1 THEN floor(f) ELSE f END; raise notice 'case %', n;
 n := COALESCE(floor(nf), r); raise notice 'coalesce %', n;
 n := CASE WHEN q = 1 THEN q ELSE f END; raise notice 'case int first %', n;
end $$;
