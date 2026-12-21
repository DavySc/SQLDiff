# Proof coverage

Generated from `crates/sqldiff-core/profiles/rule-proofs.toml`; do not edit. After changing the registry run `SQLDIFF_BLESS=1 cargo test -p sqldiff-core --test rule_proofs`.

Every conversion rule id the converter's notes and trace steps can carry (`tsql.*`, `pg.*`, `idiom.*`, `db2.*`) and every rule-file head (`translate`, `idiom`, `lint`), with what backs it (docs/verified-conversion.md, C0.9). The test that regenerates this file also scans the sources and fails when an id is used but not registered, registered but not used, or used in a file its entry does not list.

The Lean checker (`formal/lean/Sqldiff/Mirror/Lower.lean`) does not read rule ids: it re-lowers the output on disk, and `Sqldiff.Mirror.check_sound` (or `check_sound_c2a`) is about that lowering. A rule is **lemma**-backed when the construct it rewrites, in the form the converter writes it, is inside the lowering's spec; its citation names the section of `Lower.lean` whose rule reads that form, and the note says where the coverage is partial. **axiom** rests on a vendor fact of docs/vendor-facts-verification.md with no lemma. **engine** is backed only by the Rust engine comparison, the tests and the probes.

A lemma backs a rule, not a unit: a unit is confirmed only when the checker accepts its whole routine pair, and the conversion report's `proof` field says so per unit.

## Summary

| Kind | Rules | Lemma | Axiom | Engine |
|---|---|---|---|---|
| `converter` | 203 | 35 (17%) | 6 (3%) | 162 (80%) |
| `translate` | 15 | 3 (20%) | 1 (7%) | 11 (73%) |
| `idiom` | 10 | 0 (0%) | 1 (10%) | 9 (90%) |
| `lint` | 4 | 0 (0%) | 0 (0%) | 4 (100%) |
| **All** | 232 | 38 (16%) | 8 (3%) | 186 (80%) |

A family (`tsql.func.*`) counts as one rule; the members registered on their own count on their own.

## Registry

| Id | Kind | Proof | Note | Used in |
|---|---|---|---|---|
| `advisory-lock/applock` | `idiom` | axiom: V21 | sp_getapplock against pg_advisory_xact_lock (ASM-APPLOCK-CHECK-RAISES) | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `cardinality/correlated-update-unrestricted` | `lint` | engine | a lint changes no output | `sqldiff-equiv/profiles/rules/lints.rules` |
| `charindex/strpos` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `concurrency/insert-if-absent-race` | `lint` | engine | a lint changes no output | `sqldiff-equiv/profiles/rules/lints.rules` |
| `concurrency/upsert-race` | `lint` | engine | a lint changes no output | `sqldiff-equiv/profiles/rules/lints.rules` |
| `datediff-day/date-minus` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `db2.lob` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `db2.merge` | `converter` | axiom: V2 | MERGE kept in a procedure compiled with *CS; in a script ASM-FACT-V2 | `sqldiff-draft/src/tsql.rs` |
| `db2.print` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `db2.proc-transaction` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `db2.sqlcode` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `db2.xact-abort` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `dbo-schema` | `translate` | engine | C3a maps a table's `dbo.t` through the deployment under ASM-DBO-SCHEMA | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `delete-orphans/anti-join` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `idiom.rollback-rethrow` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/The rollback-and-rethrow idiom` | PostgreSQL target, at the routine's top level around one transaction bracket (ASM-NO-CALLER-TXN); the Db2 for i `ROLLBACK; RESIGNAL` form engine | `sqldiff-draft/src/tsql.rs` |
| `iif/case` | `translate` | engine | T-SQL IIF is outside the slice; the searched CASE it becomes is in it | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `insert-identity/lastval` | `idiom` | engine | ASM-LASTVAL-SAME-INSERT | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `insert-identity/returning` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `insert-if-absent/if-not-exists` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `insert-if-absent/on-conflict` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `isnull/coalesce` | `translate` | lemma: `Sqldiff.Mirror/C2a operators/ISNULL` | int arguments (C2a), or a string variable or parameter with a fallback that fits it (C2b strings/ISNULL); other types engine (ASM-ISNULL-TYPE) | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `len/length` | `translate` | lemma: `Sqldiff.Mirror/C2b strings/LEN` | `LEN(x)` against `length(rtrim(x))` on a string of the slice (ASM-TSQL-LEN-BMP) | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `newid/gen-random-uuid` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `nolock/plain-read` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `pg.bit-number` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `pg.lastval` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `pg.name-collision` | `converter` | engine |  | `sqldiff-convert/src/instances.rs` |
| `pg.param-default-order` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `pg.reserved-name` | `converter` | engine |  | `sqldiff-convert/src/names.rs` |
| `pg.security-definer-transaction` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `pg.sqlstate` | `converter` | engine | ERROR_NUMBER() and SQLSTATE are outside the C4 spec wherever they stand ('Error functions') | `sqldiff-draft/src/tsql.rs` |
| `pg.table-variable-rollback` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `pg.trigger-per-event` | `converter` | engine |  | `sqldiff-draft/src/tsql/trigger.rs` |
| `plus/concat` | `translate` | lemma: `Sqldiff.Mirror/C2b strings/Concatenation` | both operands strings of the slice (ASM-TSQL-PLUS-IS-CONCAT) | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `select-assign/into` | `translate` | engine | `SELECT e INTO v FROM ...` is outside C3b except `COUNT(*)` into an int variable (ASM-EXACTLY-ONE-ROW) | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `select-assign2/into` | `translate` | engine | as select-assign/into | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `semantic/top-without-order` | `lint` | engine | a lint changes no output | `sqldiff-equiv/profiles/rules/lints.rules` |
| `string-agg/within-group` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `sysdatetime/statement-timestamp` | `translate` | axiom: V20 | once per statement on both sides (ASM-TSQL-SYSDATETIME-PER-STATEMENT); the T-SQL part of V20 is partial | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `top-distinct/limit` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `top/limit` | `translate` | engine |  | `sqldiff-equiv/profiles/rules/tsql-pg.rules` |
| `tsql.*` | `converter` | engine | T-SQL global variables (`@@ROWCOUNT` is `tsql.rowcount`) and built-ins without a rule (`OBJECT_ID()` is `tsql.object_id`), both refused with the reason | `sqldiff-draft/src/tsql.rs` |
| `tsql.assign.int-trunc` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.bit.arithmetic` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.between` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.bitwise` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.boolean-default` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.bit.case-result` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.coalesce` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.compare` | `converter` | lemma: `Sqldiff.Mirror/C2c typed values/bit against boolean` | a bit variable or column against the literals 0/1 (TRUE/FALSE); comparisons with other numbers, strings or lists, BETWEEN and IN stay on the engine | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.concat` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.in` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.not` | `converter` | engine |  | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.bit.store` | `converter` | lemma: `Sqldiff.Mirror/C2c typed values/bit against boolean` | the literals 0/1 (FALSE/TRUE) and NULL stored into a bit variable or column; a number or expression stored as (v <> 0), and CASE results, stay on the engine | `sqldiff-draft/src/tsql/bits.rs` |
| `tsql.builtin` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.catalog.exists` | `converter` | engine | a catalog existence test; `IF EXISTS (SELECT 1 FROM t ...)` on a plain table is C3b rule 3 and leaves no step | `sqldiff-draft/src/tsql.rs` |
| `tsql.charindex` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.convert-style` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cte.recursive` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.ctl.goto-block` | `converter` | engine | a forward GOTO's region (first unit holding a jump to the label .. the label) as a labelled `<<goto_l>> BEGIN … END` block; the engine follows the jump on the T-SQL side and the exit on the PostgreSQL side | `sqldiff-draft/src/tsql.rs` |
| `tsql.ctl.goto-exit` | `converter` | engine | GOTO l inside such a block as `EXIT goto_l` | `sqldiff-draft/src/tsql.rs` |
| `tsql.ctl.if` | `converter` | lemma: `Sqldiff.Mirror/C2a operators/IF and WHILE` | a condition of the slice; `IF [NOT] EXISTS (...)` as the whole condition is C3b rule 3; other conditions are C1 | `sqldiff-draft/src/tsql.rs` |
| `tsql.ctl.try-catch` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/TRY-CATCH against EXCEPTION WHEN OTHERS` | the `exception-block` form in a procedure, under ASM-TRY-SUBTRANSACTION and ASM-CATCH-CORE-ERRORS; the Db2 for i handler forms engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.ctl.while` | `converter` | lemma: `Sqldiff.Mirror/C2a operators/IF and WHILE` | a condition of the slice; other conditions are C1 | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.close` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.deallocate` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.declare` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.fetch` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.open` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.cursor.while` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.database.filegroup` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.datalength` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.dateadd` | `converter` | lemma: `Sqldiff.Mirror/C2c typed values/DATEADD` | day, month and year on a date or datetime2(p), p at most 6, with an int number (ASM-DATEADD-RANGE, ASM-DATEADD-YEAR-END); other dateparts, types and numbers stay on the engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.datediff` | `converter` | lemma: `Sqldiff.Mirror/C2c typed values/DATEDIFF` | day only, on dates and datetime2(p), p at most 6; month and year stay on the engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.decl.hoist` | `converter` | lemma: `Sqldiff.Mirror/Blocks/declTys` | the lowering gathers T-SQL DECLAREs where they stand and PL/pgSQL ones from the block header, so the move changes nothing it reads | `sqldiff-draft/src/tsql.rs` |
| `tsql.decl.init` | `converter` | lemma: `Sqldiff.Mirror/Statements` | `DECLARE @x t = e` as the assignment `x := e` after the declaration, `e` in the slice | `sqldiff-draft/src/tsql.rs` |
| `tsql.decl.table-variable` | `converter` | engine | PostgreSQL TEMP table engine; the Db2 for i NOT LOGGED table rests on V16 (ASM-TABLE-VARIABLE) | `sqldiff-draft/src/tsql.rs` |
| `tsql.decl.variable` | `converter` | lemma: `Sqldiff.Mirror/Blocks/declTys` | locals of a slice type (int, varchar(n), nvarchar(n)); other types are C1 (uninterpreted values) | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.delete-from` | `converter` | lemma: `Sqldiff.Mirror/C3a data statements/DELETE` | `DELETE t [WHERE p]` on a plain table (the step is the added FROM); joins (tsql.dml.delete-join) engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.delete-join` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.insert-into` | `converter` | lemma: `Sqldiff.Mirror/C3a data statements/INSERT` | `INSERT t (cols) VALUES (...)` on a plain table (the step is the added INTO); INSERT ... SELECT, OUTPUT and other forms engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.output-into` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.update-cte` | `converter` | engine | WITH c AS (SELECT … FROM t) UPDATE c SET col = computed: updated by row identity (ctid) from the CTE's query as a derived table | `sqldiff-draft/src/tsql.rs` |
| `tsql.dml.update-from` | `converter` | engine | UPDATE ... FROM with a join; a plain `UPDATE t SET` leaves no step and is C3a | `sqldiff-draft/src/tsql.rs` |
| `tsql.end-of-time-literal` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.exec.named-argument` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.binary-concat` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.binary-literal` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.concat` | `converter` | lemma: `Sqldiff.Mirror/C2b strings/Concatenation` | both operands strings of the slice, `+` against `\|\|` (ASM-CONCAT-NULL); a string literal next to a number engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.datetime-literal` | `converter` | axiom: V33 | Db2 for i only (ASM-FACT-V33) | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.dbo-schema` | `converter` | engine | C3a maps a table's `dbo.t` through the deployment under ASM-DBO-SCHEMA; the step itself is not read | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.end-of-time-literal` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.like-pattern` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.literal-fraction` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.module-setting` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.next-value` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.plus-mixed` | `converter` | engine | `+` kept and the unit refused when an operand column is CHAR (PostgreSQL), TEXT, a date or time, uniqueidentifier or binary | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.plus-numeric` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.quoted-ident` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.string-compare` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.table-variable` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.temp-table` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.undeclared-variable` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.unicode-literal` | `converter` | lemma: `Sqldiff.Mirror/C2b strings/Literals` | `N'...'` of printable ASCII without a backslash reads as the same literal as `'...'` | `sqldiff-draft/src/tsql.rs` |
| `tsql.expr.variable` | `converter` | lemma: `Sqldiff.Mirror/Expressions` | a variable read; the rename (`p_`/`v_` prefix) is the certificate's renaming, checked injective | `sqldiff-draft/src/tsql.rs` |
| `tsql.from.apply` | `converter` | engine | CROSS APPLY (q or f(x)) to CROSS JOIN LATERAL; OUTER APPLY to LEFT JOIN LATERAL … ON TRUE (PostgreSQL). The engine does not model LATERAL yet, so the unit stays not proven (equiv.unsupported) | `sqldiff-draft/src/tsql.rs` |
| `tsql.from.apply-refused` | `converter` | engine | an APPLY with no LATERAL rewrite (any on Db2 for i, which has no APPLY; a shape other than a subquery or function call on PostgreSQL) is refused, the original kept as a comment | `sqldiff-draft/src/tsql.rs` |
| `tsql.from.openjson` | `converter` | engine | OPENJSON ... WITH in FROM → a jsonb_array_elements derived table; the engine compares the column list (key, strict or lax, type) under ASM-OPENJSON-VALUES | `sqldiff-draft/src/tsql.rs` |
| `tsql.from.table-function` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.from.table-hint` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.func.*` | `converter` | engine | Every rewritten built-in call, named after the function (`tsql.func.getdate`); the members with a lemma are listed on their own | `sqldiff-draft/src/tsql.rs` |
| `tsql.func.current_timestamp` | `converter` | engine | a time source; Db2 for i rests on V20 (ASM-TIME-SOURCE) | `sqldiff-draft/src/tsql.rs` |
| `tsql.func.isnull` | `converter` | lemma: `Sqldiff.Mirror/C2a operators/ISNULL` | int arguments (C2a), or a string variable or parameter with a fallback that fits it (C2b strings/ISNULL); other types engine (ASM-ISNULL-TYPE) | `sqldiff-draft/src/tsql.rs` |
| `tsql.func.len` | `converter` | lemma: `Sqldiff.Mirror/C2b strings/LEN` | `LEN(x)` against `length(rtrim(x))` on a string variable, parameter or literal of the slice (ASM-TSQL-LEN-BMP) | `sqldiff-draft/src/tsql.rs` |
| `tsql.func.string_agg` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.geography.from-wkb` | `converter` | engine | geography::STGeomFromWKB(wkb, 4326) to ST_GeomFromWKB(wkb, 4326)::geography; the engine shows it equal for a constant WKB both engines read alike (equiv/geography.rs, eval/geography/2026-11-02) | `sqldiff-draft/src/tsql/geography.rs` |
| `tsql.geography.point` | `converter` | engine | geography::Point(lat, lon, 4326) to ST_SetSRID(ST_MakePoint(lon, lat), 4326)::geography for decimal literal coordinates inside ±90 / ±180 | `sqldiff-draft/src/tsql/geography.rs` |
| `tsql.geography.point-constant` | `converter` | engine | SQL Server point bytes to PostGIS EWKB; eval/geography shows the doubles bit-identical | `sqldiff-draft/src/tsql/geography.rs` |
| `tsql.geography.static-method` | `converter` | engine | a CLR static method with no checked rule (and any on Db2 for i) is refused with the method named; no type::Method text reaches the output | `sqldiff-draft/src/tsql/geography.rs` |
| `tsql.global-temp` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.index.clustered` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.index.nulls-not-distinct` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.index.qualify` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.key-order` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.lock-hint` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.merge` | `converter` | engine | PostgreSQL MERGE needs 15 or later (V12); Db2 for i has no WHEN NOT MATCHED BY SOURCE (V1) | `sqldiff-draft/src/tsql.rs` |
| `tsql.merge.by-target` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.merge.into` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.nchar` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.openjson` | `converter` | engine | the note on an OPENJSON form that is not converted; it rewrites nothing | `sqldiff-draft/src/tsql.rs` |
| `tsql.order.nulls` | `converter` | axiom: V19 | NULLS FIRST/LAST after T-SQL's placement (ASM-FACT-V19); the Db2 for i part of V19 is unverified | `sqldiff-draft/src/tsql/paging.rs` |
| `tsql.parsename` | `converter` | engine | a refusal: PARSENAME the pattern form would read more than once is not converted | `sqldiff-draft/src/tsql.rs` |
| `tsql.partition-scheme` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.plan-hint` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.query-hints` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.right` | `converter` | engine | a refusal: RIGHT of a computed string or count is not converted | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine-options` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs`<br>`sqldiff-draft/src/tsql/trigger.rs` |
| `tsql.routine-options-dropped` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs`<br>`sqldiff-draft/src/tsql/trigger.rs` |
| `tsql.routine.alter` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.execute-as` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.function` | `converter` | lemma: `Sqldiff.Mirror/Routines` | scalar functions; TRY/CATCH, THROW, transactions, data statements and queries are procedure-only in the spec | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.param` | `converter` | lemma: `Sqldiff.Mirror/Routines/lowerParam` | name, mode and a NULL or slice default; the types under 'Parameter and return types' | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.procedure` | `converter` | lemma: `Sqldiff.Mirror/Routines` | CREATE [OR ALTER] PROCEDURE against CREATE OR REPLACE PROCEDURE ... LANGUAGE plpgsql; the body is checked statement by statement | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.result-set` | `converter` | engine | the casts of a result set's columns to their declared types (RETURN QUERY needs exact types, checked on PostgreSQL 18.6) | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.result-set-cursors` | `converter` | engine | a procedure's result sets as INOUT refcursor parameters (result_set_1, …) under ASM-RESULTSET-REFCURSOR | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.result-set-function` | `converter` | engine | a procedure's one result set as a function RETURNS TABLE under ASM-RESULT-SET-FUNCTION | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.return-code` | `converter` | lemma: `Sqldiff.Mirror/T-SQL return status` | `INOUT return_code integer DEFAULT NULL` as the last parameter, the status set to 0 first | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.returns` | `converter` | lemma: `Sqldiff.Mirror/Parameter and return types` | int and slice string return types; others engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.routine.view` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.rowcount.found` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.schema.authorization-dbo` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.select.assign` | `converter` | engine | `SELECT @x = e` without FROM as `x := e`; not read as an assignment by the Lean lowering | `sqldiff-draft/src/tsql.rs` |
| `tsql.select.assign-into` | `converter` | lemma: `Sqldiff.Mirror/C3b queries/rule 4` | `SELECT @x = COUNT(*) FROM ... [WHERE c]` over a table or (C3d) a block of tables, into an int variable only (`SELECT COUNT(*) INTO x`); every other SELECT ... INTO engine (ASM-SELECT-ASSIGN-CARDINALITY) | `sqldiff-draft/src/tsql.rs` |
| `tsql.select.assign-loop` | `converter` | lemma: `Sqldiff.Mirror/C3b queries/rule 1` | one plain table or (C3d) a block of them (inner and cross joins, comma lists, aliases, qualified names) whose every table the key closure determines, int or fitting string targets, procedures only; other queries engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.select.dummy-from` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.select.top` | `converter` | engine | PostgreSQL LIMIT engine; Db2 for i FETCH FIRST below the outer query rests on V32 (ASM-FACT-V32) | `sqldiff-draft/src/tsql/paging.rs` |
| `tsql.sequence` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.sequence-cache` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.server-metadata` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.sqlcmd-include` | `converter` | engine |  | `sqldiff-convert/src/check.rs`<br>`sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.break` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.continue` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.create-role` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.drop-trigger` | `converter` | engine |  | `sqldiff-draft/src/tsql/trigger.rs` |
| `tsql.stmt.dynamic-known-text` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.dynamic-parameters` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.exec` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.extended-property` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.grant` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.print` | `converter` | engine | a message is outside the spec (`Message`) | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.raiserror` | `converter` | engine | RAISERROR is outside the C4 spec (V10: it does not honour XACT_ABORT) | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.result-set` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.result-set-cursor` | `converter` | engine | a result set's SELECT opened as OPEN result_set_N FOR …, its name = expr items written expr AS name | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.return` | `converter` | lemma: `Sqldiff.Mirror/T-SQL return status` | the `return-code` form in a procedure (`return_code := COALESCE(e, 0); RETURN;`); the trigger form (`RETURN NULL`) engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.set-option` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.set-variable` | `converter` | lemma: `Sqldiff.Mirror/Statements` | `SET @x = e` with `e` in the slice (`x := e`), and `SET @x = (SELECT e FROM ...)` over a table or (C3d) a block of tables, more than one row the cardinality error (C3b rule 2); compound operators (`+=`) engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.sqlcmd-include` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.throw` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/THROW and RAISE EXCEPTION` | a literal number from 50000, a literal message and state (`raise`), and `THROW;` directly in a handler (`rethrow`, 'Re-raising'); variables as arguments engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.stmt.truncate` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.storage-options` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table-builtin` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.add-column` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.add-default` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.alias-not-null` | `converter` | engine | A column of an alias type that spells no nullability gets the type's NOT NULL; not compared by the engine yet | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.check-constraint` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.collate-database-default` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.column-default` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.column-option-dropped` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.columnstore` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.computed-arith` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.computed-column` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.computed-concat` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.computed-iso126` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.computed-json` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.identity` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.inline-index` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.primary-key-not-null` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.sequence-default-trigger` | `converter` | axiom: V34 | Db2 for i only (ASM-FACT-V34); the fact is unverified | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.temp` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.table.with-check` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.temporal-history-created` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.historyless` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.period` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.period-column` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.switch` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.table` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.temporal.versioning-option` | `converter` | engine |  | `sqldiff-draft/src/tsql/temporal.rs` |
| `tsql.trigger` | `converter` | engine |  | `sqldiff-draft/src/tsql/trigger.rs` |
| `tsql.trigger.missing-image` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.trigger.rowcount-guard` | `converter` | engine |  | `sqldiff-draft/src/tsql/trigger.rs` |
| `tsql.txn.autocommit` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/Transactions, PL/pgSQL` | the COMMIT added after a statement T-SQL commits on its own (ASM-NO-CALLER-TXN); the Lean rule names this id | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.begin` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/Transactions, T-SQL` | as a bracket with its COMMIT in a procedure under SET XACT_ABORT ON, outside TRY, IF, WHILE and nested blocks (ASM-NO-CALLER-TXN, ASM-TSQL-DOOMED-TXN); elsewhere engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.commit` | `converter` | lemma: `Sqldiff.Mirror/C4 errors and transactions/Transactions, T-SQL` | as the end of a bracket (see tsql.txn.begin), the PL/pgSQL COMMIT under 'Transactions, PL/pgSQL'; elsewhere engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.continue` | `converter` | engine | an exception block per statement that can fail plus the autocommit COMMIT, for a body that goes on after an error (no XACT_ABORT ON); the behaviour model compares the error path per failing statement (ASM-ERROR-CONTINUES-WARNING, ASM-NO-CALLER-TXN) | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.rollback` | `converter` | engine | a ROLLBACK is outside the C4 spec except inside idiom.rollback-rethrow | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.rollback-savepoint` | `converter` | axiom: V14 | the note names V14 (ASM-FACT-V14) on every target; the fact is about Db2 for i commitment control | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.save` | `converter` | axiom: V14 | the note names V14 (ASM-FACT-V14) on every target; the fact is about Db2 for i commitment control | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.trancount-guard` | `converter` | engine | the `IF @@TRANCOUNT > 0` guard outside idiom.rollback-rethrow | `sqldiff-draft/src/tsql.rs` |
| `tsql.txn.wrapper` | `converter` | engine | the call is one transaction: outside the C4 bracket shape | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.*` | `converter` | engine | The type mapping, named after the T-SQL type (`tsql.type.bigint`); the members with a lemma are listed on their own | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.alias-domain` | `converter` | engine | `CREATE TYPE n FROM base` becomes `CREATE DOMAIN n AS base`; the engine does not compare the pair yet (a unit stays not proven) | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.int` | `converter` | lemma: `Sqldiff.Mirror/C2a types` | `int` against PostgreSQL `integer` (also 'Parameter and return types') | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.integer` | `converter` | lemma: `Sqldiff.Mirror/C2a types` | `integer` against PostgreSQL `integer` (also 'Parameter and return types') | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.nvarchar` | `converter` | lemma: `Sqldiff.Mirror/C2b strings/Types` | `nvarchar(n)` with 1 <= n <= 4000 against `varchar(n)` (read with the `wide` bound); `max` and `nchar(n)` engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.user-defined` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.type.varchar` | `converter` | lemma: `Sqldiff.Mirror/C2b strings/Types` | `varchar(n)` with 1 <= n <= 4000 against `varchar(n)`; `max`, no length and `char(n)` engine | `sqldiff-draft/src/tsql.rs` |
| `tsql.unique-nulls` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `tsql.view-options` | `converter` | engine |  | `sqldiff-draft/src/tsql.rs` |
| `upsert/if-exists` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `upsert/if-exists-locked` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `upsert/merge` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |
| `upsert/on-conflict` | `idiom` | engine |  | `sqldiff-equiv/profiles/rules/idioms.rules` |

## Checker refusal reasons

A lemma-backed rule does not make a unit confirmed: the checker takes the whole routine pair and refuses it when any construct of either side is outside the slice, with one reason of the fixed taxonomy in [formal/lean/README.md](../formal/lean/README.md). The conversion report's per-unit `proof` field carries that reason, and the per-corpus histogram of reasons says which gaps of the slice matter most. The registry above answers the other question: for a rule the converter applied, whether the checker could read its output at all.
