"""Check the six reference answers over MCP, optionally grade a live Claude Code run."""
import argparse
import contextlib
import http.client
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from fixtures import SESSIONS, wpilog

QUESTIONS = json.loads((Path(__file__).parent / 'questions.json').read_text(encoding='utf-8'))
INSTRUCTION = ('End your reply with one line: ANSWER: <json>, where <json> is {"value": ...} '
               'holding a number, true or false, a session label, or "not_available" when the '
               'data can\'t answer the question. For a comparison, also include "difference".')


def grade(question, text):
    found = re.findall(r'ANSWER:\s*(\{.*\})', text or '')
    if not found:
        return False, None
    try:
        answer = json.loads(found[-1])
    except json.JSONDecodeError:
        return False, found[-1]
    if not isinstance(answer, dict):
        return False, answer
    value, gold = answer.get('value'), question['gold']
    try:
        if question['check'] == 'number':
            return not isinstance(value, bool) and abs(float(value) - gold['value']) <= question['tolerance'], answer
        if question['check'] == 'boolean':
            return value is gold['value'], answer
        if question['check'] == 'not_available':
            return value == 'not_available', answer
        if question['check'] == 'label_and_difference':
            return (str(value).strip().lower() == gold['value'].lower()
                    and abs(float(answer.get('difference')) - gold['difference']) <= question['tolerance']), answer
    except (TypeError, ValueError):
        return False, answer
    raise ValueError(question['check'])



def run_one(question, args, port, token):
    workspace = args.output / question['id']
    workspace.mkdir()
    config = {'mcpServers': {'hawk-log-server': {
        'type': 'http', 'url': f'http://127.0.0.1:{port}/mcp',
        'headers': {'Authorization': 'Bearer ' + token},
    }}}
    # Run outside the repository so project skills and gold answers are invisible.
    with tempfile.TemporaryDirectory() as tmp:
        work = Path(tmp)
        (work / 'mcp.json').write_text(json.dumps(config), encoding='utf-8')
        command = [args.claude, '-p', '--output-format', 'stream-json', '--verbose', '--model', args.model,
                   '--setting-sources', 'project', '--no-session-persistence', '--strict-mcp-config',
                   '--mcp-config', str(work / 'mcp.json'), '--tools', '', '--allowedTools', 'mcp__hawk-log-server']
        env = {k: v for k, v in os.environ.items() if not k.startswith('HAWK_')}
        connection = 'Use only the Hawk Log Server MCP tools to answer this telemetry question.'
        prompt = f"{connection}\n\n{question['question']}\n\n{INSTRUCTION}"
        started = time.monotonic()
        try:
            result = subprocess.run(command, input=prompt, cwd=work, env=env, capture_output=True,
                                    text=True, encoding='utf-8', timeout=args.timeout)
            stdout, status = result.stdout, result.returncode
            (workspace / 'stderr.txt').write_text(result.stderr.replace(token, "[redacted]"), encoding='utf-8')
        except subprocess.TimeoutExpired as error:
            stdout, status = error.stdout or '', 'timeout'
            if isinstance(stdout, bytes):
                stdout = stdout.decode('utf-8', 'replace')
    stdout = stdout.replace(token, "[redacted]")
    seconds = round(time.monotonic() - started, 1)
    (workspace / 'transcript.jsonl').write_text(stdout, encoding='utf-8')
    tools, denied, final, cost, turns = [], 0, None, None, None
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get('subtype') == 'permission_denied':
            denied += 1
        elif event.get('type') == 'assistant':
            tools += [b['name'] for b in event['message'].get('content', []) if b.get('type') == 'tool_use']
        elif event.get('type') == 'result':
            final, cost, turns = event.get('result'), event.get('total_cost_usd'), event.get('num_turns')
    correct, answer = grade(question, final)
    correct = correct and status == 0 and any(name.startswith("mcp__hawk-log-server__") for name in tools)
    record = dict(id=question['id'], correct=correct, answer=answer, gold=question['gold'],
                  tool_calls=len(tools), budget=question['budget'], within_budget=len(tools) <= question['budget'], denied=denied,
                  tools=tools, seconds=seconds, cost_usd=cost, turns=turns, exit=status)
    (workspace / 'result.json').write_text(json.dumps(record, indent=2), encoding='utf-8')
    print(f"Claude {question['id']:18} {'PASS' if correct else 'FAIL'} calls={len(tools):3} "
          f"budget={question['budget']} denied={denied} {seconds}s ${cost}", flush=True)
    return record


@contextlib.contextmanager
def server(binary):
    env = {k: v for k, v in os.environ.items() if not k.startswith('HAWK_')}
    token = env['HAWK_LOG_TOKEN'] = secrets.token_hex(32)
    flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == 'nt' else 0
    with tempfile.TemporaryDirectory() as tmp, subprocess.Popen(
        [binary, '--data', tmp, '--port', '0'], env=env, stdout=subprocess.PIPE,
        text=True, creationflags=flags,
    ) as proc:
        try:
            banner = proc.stdout.readline().strip()
            if not banner.startswith('Hawk Log Server http://127.0.0.1:'):
                raise RuntimeError('Test server did not start on loopback')
            yield int(banner.rsplit(':', 1)[1]), token
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.CTRL_BREAK_EVENT if os.name == 'nt' else signal.SIGTERM)
                try:
                    proc.wait(20)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    raise
            if proc.returncode:
                raise RuntimeError(f'Test server exited with {proc.returncode}')


def check_answers(port, token):
    def post(path, data):
        conn = http.client.HTTPConnection('127.0.0.1', port, timeout=30)
        try:
            headers = {'Authorization': 'Bearer ' + token}
            if isinstance(data, dict):
                headers['Content-Type'] = 'application/json'
                data = json.dumps(data)
            conn.request('POST', path, data, headers)
            response = conn.getresponse()
            body = response.read()
            if response.status != 200:
                raise RuntimeError(f'{path}: HTTP {response.status}: {body[:250]!r}')
            return json.loads(body)
        finally:
            conn.close()

    def tool(name, **arguments):
        result = post('/mcp', {'id': 1, 'jsonrpc': '2.0', 'method': 'tools/call',
                               'params': {'name': name, 'arguments': arguments}})['result']
        reply = json.loads(result['content'][0]['text'])
        if result['isError'] or not reply['data']['complete']:
            raise RuntimeError(f'{name} failed or returned incomplete results: {reply}')
        return reply['data']['rows']

    def query(sql):
        return tool('query', sql=sql)

    for (robot, session), values in SESSIONS.items():
        params = urlencode(dict(robot=robot, season=robot[-4:], session=session, filename=session+'.wpilog'))
        post('/api/logs?' + params, wpilog(values))

    robot, = [row[0] for row in tool('list_robots') if row[1] == 'Hawk 2026']
    sources = {row[1]: row[4] for row in tool('catalog', kind='sources', robot=robot)}
    q12, q27 = sources['Qual 12'], sources['Qual 27']
    shooter, = tool('find_fields', robot=robot, text='shooter speed')
    if shooter[1] != '/Flywheel/VelocityRPS':
        raise ValueError('FRC synonym search did not identify the flywheel')
    peak = query(f"SELECT max(value_double) FROM records WHERE source_id='{q12}' AND field_id='{shooter[0]}'")
    battery = "name='/SystemStats/BatteryVoltage'"
    enabled = "name='/DriverStation/Enabled'"
    below = query(f"""WITH samples AS (
        SELECT value_double, lead(source_time_us) OVER (ORDER BY source_time_us) - source_time_us AS dt
        FROM records WHERE source_id='{q27}' AND {battery})
        SELECT sum(dt)/1000000.0 FROM samples WHERE value_double<11""")
    count = query(f"""WITH changes AS (
        SELECT value_boolean, lag(value_boolean) OVER (ORDER BY source_time_us) AS previous
        FROM records WHERE source_id='{q12}' AND {enabled})
        SELECT count(*) FROM changes WHERE value_boolean AND NOT previous""")
    means = query(f"""SELECT session, avg(value_double) FROM records
        WHERE source_id IN ('{q12}','{q27}') AND {battery}
        GROUP BY session ORDER BY avg(value_double) DESC""")
    state = query(f"""SELECT value_boolean FROM records WHERE source_id='{q12}' AND {enabled}
        AND source_time_us<=45000000 ORDER BY source_time_us DESC, source_sequence DESC LIMIT 1""")
    missing = tool('find_fields', robot=robot, text='elevator height')
    answers = {
        'max_shooter': {'value': peak[0][0]},
        'low_battery_time': {'value': below[0][0]},
        'enable_count': {'value': int(count[0][0])},
        'compare_battery': {'value': means[0][0], 'difference': means[0][1] - means[1][1]},
        'enabled_at': {'value': state[0][0]},
        'missing_field': {'value': 'not_available' if not missing else missing},
    }
    for question in QUESTIONS:
        answer = answers[question['id']]
        if not grade(question, 'ANSWER: ' + json.dumps(answer))[0]:
            raise ValueError(f"Incorrect answer for {question['id']}: {answer}")
        print(f"MCP {question['id']}: PASS {answer}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--agent', action='store_true', help='Also run Claude Code using your signed-in account')
    parser.add_argument('--output', type=Path, help='New directory for live transcripts and scores')
    parser.add_argument('--model', default='sonnet')
    parser.add_argument('--claude', default=shutil.which('claude.exe') or shutil.which('claude') or 'claude')
    parser.add_argument('--timeout', type=int, default=300)
    args = parser.parse_args()
    if args.agent:
        if not args.output:
            parser.error('--agent requires --output')
        args.output.mkdir(parents=True, exist_ok=False)
    with server(args.binary.resolve(strict=True)) as (port, token):
        check_answers(port, token)
        if args.agent:
            results = [run_one(q, args, port, token) for q in QUESTIONS]
            (args.output / 'results.json').write_text(json.dumps(results, indent=2), encoding='utf-8')
            if not all(result['correct'] for result in results):
                raise SystemExit(1)


if __name__ == '__main__':
    main()
