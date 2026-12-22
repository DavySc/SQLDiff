select version();
create temp table t(id int, d timestamp(3));
insert into t values (1,'2024-01-01 00:00:00.000'),(2,'2024-01-01 00:00:00.001'),(4,'2024-01-01 00:00:00.003'),(8,'2024-01-01 00:00:00.007'),(12,'2024-01-01 23:59:59.999'),(98,'2024-01-01 00:00:00.0001'),(97,'2024-01-01 00:00:00.0049999'),(96,'2024-01-01 00:00:00.0005'),(95,'2024-01-01 00:00:00.0015'),(94,'2024-01-01 00:00:00.0025'),(93,'1752-12-31');
select id, d, d::text from t order by id;
select 'diff ms', extract(epoch from (timestamp(3) '2024-01-01 00:00:00.007' - timestamp(3) '2024-01-01 00:00:00.003'))*1000;
select 'part ms', extract(milliseconds from timestamp(3) '2024-01-01 00:00:00.007'), extract(microseconds from timestamp(3) '2024-01-01 00:00:00.007');
select 'add', timestamp(3) '2024-01-01 00:00:00.007' + interval '1 second';
select 'eq', timestamp(3) '2024-01-01 00:00:00.003' = timestamp(6) '2024-01-01 00:00:00.003';
