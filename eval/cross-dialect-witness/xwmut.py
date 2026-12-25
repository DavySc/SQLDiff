# Cross-dialect mutation check for expression-level verdicts.
#
# Takes a `sqldiff convert` output tree, mutates the converted side of every
# routine inside WHERE clauses (code tokens only, via eval/mutation/sqltok.py)
# and diffs the T-SQL source against each mutant.
# - Behaviour-changing mutants must never come back equal.
# - Meaning-preserving edits must never get an equiv.witness finding.
#
# Usage: xwmut.py SRC_ROOT CONV_DIR DIALECT_B SQLDIFF_BIN [PER_FILE [DETAIL_JSON]]
#
# Every diff gets the tree's table definitions as catalogs, as a user with the
# tree would pass them: each file of the conversion report whose path matches
# the regex in XWMUT_CATALOG (default "/Tables/"), the source file for side A
# and the converted file for side B. XWMUT_CATALOG= (empty) passes none.
# The selection belongs to this harness; the engine knows nothing of it.
#
# DETAIL_JSON, when given, gets one record per mutant (file, edit, verdict
# before and after, rule ids of the findings), for ranking what is missed.
import sys, os, re, json, subprocess, tempfile, collections, concurrent.futures

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "mutation"))
import sqltok  # noqa: E402

src, conv, db, S = sys.argv[1:5]
PER_FILE = int(sys.argv[5]) if len(sys.argv) > 5 else 3
DETAIL = sys.argv[6] if len(sys.argv) > 6 else None
detail = []
rep = json.load(open(os.path.join(conv, "conversion-report.json")))["files"]


def where_regions(toks):
    """(first, last) code-token index ranges of WHERE clauses that end the
    statement at parenthesis depth 0, with the statement's first word."""
    code = [t for t in toks if t.code]
    out = []
    for i, t in enumerate(code):
        if t.kind != "word" or t.up != "WHERE":
            continue
        depth = 0
        j = i + 1
        while j < len(code):
            u = code[j]
            if u.text == "(":
                depth += 1
            elif u.text == ")":
                depth -= 1
                if depth < 0:
                    break
            elif depth == 0 and (u.text == ";" or (u.kind == "word" and u.up in (
                    "ORDER", "GROUP", "RETURNING", "OPTION", "END", "UNION", "FOR", "LIMIT",
                    "FETCH", "OFFSET", "HAVING", "INTO"))):
                break
            j += 1
        # statement verb: nearest DELETE/UPDATE/SELECT before the WHERE at depth 0
        verb = None
        d = 0
        for k in range(i - 1, -1, -1):
            if code[k].text == ")":
                d += 1
            elif code[k].text == "(":
                d -= 1
                if d < 0:
                    break
            elif d == 0 and code[k].kind == "word" and code[k].up in ("DELETE", "UPDATE", "SELECT"):
                verb = code[k].up
                break
        out.append((code, i, j, verb, depth == 0 and j < len(code) and code[j].text == ";"))
    return out


def mutants(text, dialect):
    toks = sqltok.tokenize(text, "postgres" if dialect == "postgres" else dialect)
    for code, i, j, verb, ends in where_regions(toks):
        region = code[i + 1:j]

        def edit(a, b, rep):
            return text[:a] + rep + text[b:]

        for k, t in enumerate(region):
            prev = region[k - 1] if k else None
            nxt = region[k + 1] if k + 1 < len(region) else None
            if t.kind == "op" and t.text == "=":
                yield "change", "eq-to-ne", edit(t.start, t.end, "<>")
                if prev and nxt and prev.kind in ("word", "var", "num") and nxt.kind in ("word", "var", "num") \
                        and (k + 2 >= len(region) or region[k + 2].kind == "word" and region[k + 2].up in ("AND", "OR")) \
                        and (k < 2 or region[k - 2].kind == "word" and region[k - 2].up in ("AND", "OR")):
                    yield "same", "swap-eq", text[:prev.start] + nxt.text + text[prev.end:t.start] + t.text + \
                        text[t.end:nxt.start] + prev.text + text[nxt.end:]
                    yield "same", "not-ne", text[:prev.start] + f"NOT ({prev.text} <> {nxt.text})" + text[nxt.end:]
            elif t.kind == "op" and t.text == "<>":
                yield "change", "ne-to-eq", edit(t.start, t.end, "=")
            elif t.kind == "op" and t.text == ">":
                yield "change", "gt-to-ge", edit(t.start, t.end, ">=")
            elif t.kind == "op" and t.text == "<":
                yield "change", "lt-to-le", edit(t.start, t.end, "<=")
            elif t.kind == "word" and t.up == "AND":
                yield "change", "and-to-or", edit(t.start, t.end, "OR")
            elif t.kind == "num" and t.text.isdigit():
                yield "change", "literal+1", edit(t.start, t.end, str(int(t.text) + 1))
            elif t.kind == "word" and t.up == "IS" and nxt and nxt.up == "NULL":
                yield "change", "is-not-null", edit(t.start, nxt.end, "IS NOT NULL")
        if region and ends:
            first, last = region[0], region[-1]
            yield "same", "paren-where", text[:first.start] + "(" + text[first.start:last.end] + ")" + text[last.end:]
            if verb in ("DELETE", "UPDATE"):
                w = code[i]
                yield "change", "drop-where", text[:w.start] + text[last.end:]


CATALOG = os.environ.get("XWMUT_CATALOG", "/Tables/")
catalogs = []
for p in sorted(f["path"] for f in rep):
    if CATALOG and re.search(CATALOG, p):
        for flag, root in (("--catalog-a", src), ("--catalog-b", conv)):
            path = os.path.join(root, p)
            if os.path.isfile(path):
                catalogs += [flag, path]


def diff(a, b):
    r = subprocess.run([S, "diff", a, b, "--dialect-a", "tsql", "--dialect-b", db, "-f", "json", *catalogs],
                       capture_output=True, text=True)
    try:
        return json.loads(r.stdout)
    except Exception:
        return None


tmp = tempfile.mkdtemp()
res = collections.Counter()
bad_equal, bad_witness, witnessed = [], [], collections.Counter()
n = 0


def one_file(k, f):
    """The unmutated verdict of a routine and, per mutant, its verdict."""
    p = f["path"]
    a, b = os.path.join(src, p), os.path.join(conv, p)
    base = diff(a, b)
    if base is None:
        return []
    bv = base["verdict"]
    text = open(b).read()
    per = collections.Counter()
    out = []
    for group, name, new in mutants(text, db):
        if new == text or per[name] >= PER_FILE:
            continue
        per[name] += 1
        mp = os.path.join(tmp, f"m{k}.sql")
        open(mp, "w").write(new)
        out.append((p, bv, group, name, per[name], diff(a, mp)))
    return out


routines = [f for f in rep if re.search(r"/(Stored Procedures|Functions)/", f["path"])]
# Files in parallel, results read in report order: the output does not depend
# on which diff ends first.
with concurrent.futures.ThreadPoolExecutor(max_workers=os.cpu_count() or 1) as ex:
    rows = [r for out in ex.map(one_file, range(len(routines)), routines) for r in out]
for p, bv, group, name, nth, j in rows:
    if j is None:
        res[(group, name, bv, "error")] += 1
        continue
    v = j["verdict"]
    res[(group, name, bv, v)] += 1
    detail.append(dict(path=p, group=group, edit=name, nth=nth, unmutated=bv, verdict=v,
                       rules=sorted({x["rule"] for x in j["findings"]})))
    wit = [x for x in j["findings"] if x["rule"] == "equiv.witness"]
    if wit:
        witnessed[(group, name)] += 1
    if group == "change" and v.startswith("equal"):
        bad_equal.append((p, name))
    if group == "same" and (wit or (v == "different" and bv != "different")):
        bad_witness.append((p, name, v, wit[0]["witness"][:300] if wit else ""))
    n += 1

summary = collections.defaultdict(collections.Counter)
for (g, name, bv, v), c in res.items():
    summary[f"{g}:{name} (unmutated {bv})"][v] += c
print(json.dumps(dict(
    mutations=n,
    by_op={k: dict(v) for k, v in sorted(summary.items())},
    witnessed={f"{g}:{k}": c for (g, k), c in sorted(witnessed.items())},
    false_equal=bad_equal,
    same_meaning_different=bad_witness), indent=1))
if DETAIL:
    json.dump(detail, open(DETAIL, "w"), indent=1)
