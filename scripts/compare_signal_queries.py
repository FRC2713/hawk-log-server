"""Compare equivalent signal projections on a disposable native database.

Run one case at a time under an OS memory cap. See docs/signal-query-comparison.md.
The database must have one robot, with unique raw names and stable types per file.
"""
import argparse
from contextlib import closing
import json
from pathlib import Path
from statistics import median
import tempfile
from time import perf_counter

import duckdb


CURRENT = "/SystemStats/BatteryCurrent"
VOLTAGE = "/SystemStats/BatteryVoltage"
TYPES = {"boolean": "boolean", "int64": "bigint", "double": "double", "float": "float",
         "string": "varchar", "json": "varchar"}


def literal(value):
    return "'" + value.replace("'", "''") + "'"


def ident(value):
    return '"' + value.replace('"', '""') + '"'


def payload(kind):
    if kind.endswith("[]") and kind[:-2] in TYPES and kind != "json[]":
        return "value_" + TYPES[kind[:-2]] + "_list"
    return "value_" + TYPES.get(kind, "blob")


def project(fields, where):
    """Tie-break at each source timestamp, then carry only inside that file."""
    sparse, filled = [], []
    for name, kind in fields:
        col, origin = ident(name), ident(name + "_origin_time_us")
        sparse.append(f"arg_max({payload(kind)}, CASE WHEN name={literal(name)} "
                      f"THEN source_sequence END) AS {col}")
        filled.extend([f"last_value({col} IGNORE NULLS) OVER w AS {col}",
                       f"last_value(CASE WHEN {col} IS NOT NULL THEN source_time_us END "
                       f"IGNORE NULLS) OVER w AS {origin}"])
    epochs = ("SELECT source_id, source_time_us,\n  " + ",\n  ".join(sparse) +
              "\nFROM records WHERE " + where + "\nGROUP BY source_id, source_time_us")
    signals = ("SELECT source_id, source_time_us,\n  " + ",\n  ".join(filled) +
               "\nFROM epochs\nWINDOW w AS (PARTITION BY source_id ORDER BY source_time_us "
               "ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)")
    return epochs, signals


def scoped_cte(fields, scope):
    names = ", ".join(literal(name) for name, _ in fields)
    epochs, signals = project(fields, f"{scope} AND name IN ({names})")
    return f"WITH epochs AS (\n{epochs}\n), signals AS (\n{signals}\n)"


def anchored_cte(scope, anchor, companion):
    """One row per anchor timestamp. Both inputs must be unique double fields."""
    return f"""WITH ticks AS (
  SELECT source_id, source_time_us AS t,
         arg_max(value_double, CASE WHEN name={literal(anchor)} THEN source_sequence END) AS x,
         arg_max(value_double, CASE WHEN name={literal(companion)} THEN source_sequence END) AS y
  FROM records
  WHERE {scope}
    AND name IN ({literal(anchor)}, {literal(companion)}) AND declared_type='double'
  GROUP BY source_id, source_time_us
), readings AS (
  SELECT source_id, t, x AS amps,
         last_value(y IGNORE NULLS) OVER w AS volts,
         last_value(CASE WHEN y IS NOT NULL THEN t END IGNORE NULLS) OVER w AS voltage_t
  FROM ticks
  WINDOW w AS (PARTITION BY source_id ORDER BY t)
  QUALIFY x IS NOT NULL
)"""


def pairs(scope):
    return f"""SELECT source_id, source_time_us AS t,
  {ident(CURRENT)} AS amps, {ident(VOLTAGE)} AS volts,
  {ident(VOLTAGE + '_origin_time_us')} AS voltage_t
FROM signals
WHERE {scope} AND {ident(CURRENT + '_origin_time_us')} = source_time_us"""


def asof_cte(scope, ids=None):
    def series(name):
        if ids:
            source = "telemetry.samples"
            match = "field_id IN (" + ", ".join(map(literal, ids[name])) + ")"
        else:
            source = "records"
            match = f"name={literal(name)} AND declared_type='double'"
        return f"""SELECT source_id, source_time_us AS t, arg_max(value_double, source_sequence) AS v
FROM {source}
WHERE {scope} AND {match}
GROUP BY source_id, source_time_us"""
    return f"""WITH amps AS (
{series(CURRENT)}
), volts AS (
{series(VOLTAGE)}
), readings AS (
SELECT a.source_id, a.t, a.v AS amps, v.v AS volts, v.t AS voltage_t
FROM amps a ASOF LEFT JOIN volts v ON a.source_id=v.source_id AND a.t>=v.t
)"""


def summary(cte):
    return cte + """
SELECT source_id, count(*) AS ticks, count(volts) AS paired,
       avg(amps * volts) AS mean_watts, max(amps * volts) AS peak_watts
FROM readings GROUP BY source_id ORDER BY source_id"""


def benchmark(db, args):
    sources = db.execute("SELECT source_id, robot_id FROM sources ORDER BY source_id").fetchall()
    if not sources or len({robot for _, robot in sources}) != 1:
        raise ValueError("Use one robot in an isolated copy")
    ids = [s for s, _ in sources]
    focus = ids if args.source is None else [args.source]
    if not set(focus) <= set(ids):
        raise ValueError("Unknown source")
    scope = "source_id IN (" + ", ".join(map(literal, focus)) + ")"
    catalog = db.execute("SELECT source_id, name, declared_type, field_id FROM fields ORDER BY name").fetchall()
    kinds, declarations, seen = {}, {CURRENT: [], VOLTAGE: []}, set()
    for source, name, kind, field in catalog:
        if kinds.setdefault(name, kind) != kind or (source, name) in seen:
            raise ValueError(f"Ambiguous declaration: {name}. Resolve before benchmarking.")
        seen.add((source, name))
        if name in declarations and source in focus:
            declarations[name].append(field)
    if not all(kinds.get(n) == "double" and len(v) == len(focus) for n, v in declarations.items()):
        raise ValueError("Each selected file needs both battery fields as doubles")
    selected = [(CURRENT, "double"), (VOLTAGE, "double")]
    available = selected + [(n, k) for n, k in kinds.items() if n not in declarations]
    if not 2 <= args.width <= len(available):
        raise ValueError(f"Choose a width from 2 to {len(available)}")
    fields = available[:args.width]
    cols = [n.lower() + suffix for n, _ in fields for suffix in ("", "_origin_time_us")]
    if len(cols) != len(set(cols)) or {"source_id", "source_time_us"}.intersection(cols):
        raise ValueError("Ambiguous generated column names")
    ddl_ms = 0
    if args.case == "wide":
        epochs, signals = project(fields, "robot_id=" + literal(sources[0][1]))
        start = perf_counter()
        db.execute("CREATE TEMP VIEW epochs AS " + epochs)
        db.execute("CREATE TEMP VIEW signals AS " + signals)
        ddl_ms = 1000 * (perf_counter() - start)
        cte = "WITH readings AS (\n" + pairs(scope) + "\n)"
    elif args.case == "scoped":
        cte = scoped_cte(selected, scope) + ", readings AS (\n" + pairs("true") + "\n)"
    elif args.case == "anchor":
        cte = anchored_cte(scope, CURRENT, VOLTAGE)
    elif args.case == "macro":
        ddl = Path(__file__).with_name("paired_doubles.sql").read_text(encoding="utf8")
        start = perf_counter()
        db.execute(ddl)
        ddl_ms = 1000 * (perf_counter() - start)
        files = ", ".join(map(literal, focus))
        cte = f"""WITH readings AS (
  SELECT source_id, t, x AS amps, y AS volts, y_time_us AS voltage_t
  FROM paired_doubles([{files}], {literal(CURRENT)}, {literal(VOLTAGE)})
)"""
    else:
        cte = asof_cte(scope, declarations if args.case == "ids" else None)
    sql = summary(cte)
    if args.sql:
        args.sql.write_text(sql + "\n", encoding="utf8")
    times, plans = [], []
    for _ in range(8):
        start = perf_counter()
        rows = db.execute(sql).fetchall()
        times.append(1000 * (perf_counter() - start))
    for _ in range(8):
        start = perf_counter()
        db.execute("PREPARE probe AS " + sql)
        plans.append(1000 * (perf_counter() - start))
        db.execute("DEALLOCATE probe")
    # An independent event walk handles late arrival, ties and missing predecessors.
    events = db.execute(f"""SELECT source_id, source_time_us, name, value_double
        FROM records WHERE {scope} AND name IN ({literal(CURRENT)}, {literal(VOLTAGE)})
        ORDER BY source_id, source_time_us, source_sequence""").fetchall()
    ticks = {}
    for source, t, name, v in events:
        ticks.setdefault((source, t), {})[name] = v
    held, expected = {}, []
    for (source, t), values in ticks.items():
        if VOLTAGE in values:
            held[source] = (values[VOLTAGE], t)
        if CURRENT in values:
            expected.append((source, t, values[CURRENT], *held.get(source, (None, None))))
    actual = db.execute(cte + "\nSELECT * FROM readings ORDER BY source_id, t").fetchall()
    assert actual == expected and expected, (len(actual), len(expected))
    result = dict(case=args.case, files=len(focus), available=len(available),
                  width=len(fields) if args.case == "wide" else 2,
                  create_ms=ddl_ms, prepare_ms=median(plans[1:]),
                  first_ms=times[0], median_ms=median(times[1:]), times_ms=times,
                  sql_bytes=len(sql.encode()), verified=len(expected), summary=rows)
    if args.case == "wide" and args.bias:
        result["all_ticks"] = db.execute(
            f"SELECT source_id, count(*), avg({ident(CURRENT)} * {ident(VOLTAGE)}) "
            f"FROM signals WHERE {scope} GROUP BY source_id ORDER BY source_id").fetchall()
    print(json.dumps(result))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("copy", type=Path)
    parser.add_argument("case", choices=["wide", "scoped", "anchor", "macro", "asof", "ids"])
    parser.add_argument("--width", type=int, default=10)
    parser.add_argument("--source")
    parser.add_argument("--sql", type=Path)
    parser.add_argument("--bias", action="store_true")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as spill, closing(duckdb.connect(
            str(args.copy), read_only=True,
            config={"threads": 4, "memory_limit": "512MiB", "temp_directory": spill,
                    "max_temp_directory_size": "256MiB", "autoload_known_extensions": False,
                    "autoinstall_known_extensions": False})) as db:
        benchmark(db, args)
