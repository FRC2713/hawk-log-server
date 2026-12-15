"""Pinned offline read-only DuckDB client. No Hawk Scope imports or registration."""
import argparse
import base64
import decimal
import hashlib
import json
import math
from pathlib import Path

PINS = {
    "_duckdb": "d76f91a658596313787fc4e6cdfb8b6d1889f9ecc695f3e6d456db1b98f6ff15",
    "ducklake": "7911b129dc10b725c7d8ba59b840f5dadf64622f751ebed250aa9d28242b1bbf",
    "sqlite_scanner": "21767701412cf4be828ddc8c2ae6c07f122024b4c31616d8ee79c19852748be9",
}

def literal(value):
    return "'" + str(value).replace("'", "''") + "'"

def exact(value):
    if isinstance(value, bool) or value is None:
        return value
    if isinstance(value, (int, decimal.Decimal)):
        return str(value)
    if isinstance(value, float) and not math.isfinite(value):
        return "NaN" if math.isnan(value) else "Infinity" if value > 0 else "-Infinity"
    if isinstance(value, bytes):
        return {"base64": base64.b64encode(value).decode()}
    if isinstance(value, (list, tuple)):
        return [exact(v) for v in value]
    if isinstance(value, dict):
        return {k: exact(v) for k, v in value.items()}
    return value

def run(args):
    import duckdb
    import _duckdb
    library = args.library.resolve(strict=True)
    runtime = args.runtime.resolve(strict=True)
    if not (library / 'catalog.sqlite').is_file() or not (library / 'data').is_dir():
        raise ValueError('Supply an existing catalog.sqlite and data directory; no library is created')
    paths = {'_duckdb': Path(_duckdb.__file__), **{name: runtime / (name + '.duckdb_extension') for name in ('sqlite_scanner', 'ducklake')}}
    hashes = {name: hashlib.sha256(path.read_bytes()).hexdigest() for name, path in paths.items()}
    if duckdb.__version__ != '2.0.0' or hashes != PINS:
        raise ValueError('Unsupported native runtime: supply the pinned Windows DuckDB 2.0.0 and extension files; no download or migration attempted')
    if not 1 <= args.max_rows <= 1000000:
        raise ValueError('max-rows must be 1..1000000')
    with duckdb.connect(config={'allow_unsigned_extensions': 'true'}) as conn:
        conn.execute('SET autoinstall_known_extensions=false; SET autoload_known_extensions=false')
        for name in ('sqlite_scanner', 'ducklake'):
            conn.execute('LOAD ' + literal(paths[name].as_posix()))
        conn.execute('ATTACH ' + literal('ducklake:sqlite:' + (library / 'catalog.sqlite').as_posix()) +
                     ' AS analysis (DATA_PATH ' + literal((library / 'data').as_posix()) + ', AUTOMATIC_MIGRATION false, READ_ONLY)')
        conn.execute('USE analysis; BEGIN')
        if conn.execute('SELECT schema_version FROM analysis.catalog.library').fetchall() != [(18,)]:
            raise ValueError('Unsupported metadata schema; require 18')
        if conn.execute('SELECT contract_version,generator_version,metadata_version FROM analysis.discovery.contract').fetchall() != [(4, 4, 18)]:
            raise ValueError('Unsupported public contract; require contract/generator 4 and metadata 18')
        if conn.execute('SELECT version FROM analysis.catalog.storage_layout').fetchall() != [(1,)]:
            raise ValueError('Unsupported typed payload layout; require 1')
        def table(sql):
            result = conn.execute(sql)
            columns = [{'name': c[0], 'type': str(c[1])} for c in result.description]
            rows = result.fetchmany(args.max_rows + 1)
            return {'columns': columns, 'rows': exact(rows[:args.max_rows]), 'complete': len(rows) <= args.max_rows}
        result = {'runtime_hashes': hashes, 'discovery': {name: table('SELECT * FROM analysis.discovery.' + name) for name in ('contract', 'identities', 'columns', 'sessions', 'sources', 'signal_fields', 'signal_declarations')}}
        if args.file:
            sql = args.file.read_text(encoding='utf-8')
            statements = conn.extract_statements(sql)
            if len(statements) != 1 or statements[0].type != duckdb.StatementType.SELECT:
                raise ValueError('Supply one read-only SELECT or WITH query')
            result['sql'] = sql
            result['result'] = table(sql)
        conn.execute('COMMIT')
        return result

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--library', type=Path, required=True)
    parser.add_argument('--runtime', type=Path, required=True)
    parser.add_argument('--file', type=Path)
    parser.add_argument('--max-rows', type=int, default=1000)
    args = parser.parse_args()
    try:
        print(json.dumps(run(args), indent=2, allow_nan=False))
        return 0
    except Exception as error:
        print(json.dumps({'error': str(error)}, allow_nan=False))
        return 1

if __name__ == '__main__':
    raise SystemExit(main())
