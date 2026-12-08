// flow v4 运行期预算实测（#747）。
//
// 每个场景起一个全新的 release daemon（自己的 data_dir 与端口），用
// `POST /api/v1/runs` 起 run，靠 journal 文件判断终态，再读进程峰值工作集。
// 不读 run 视图：视图在输出较大时可能超过本机管理帧（1 MiB），那是被测对象
// 之一，不能让测量本身依赖它。
//
// 用法：
//   cargo build --release
//   node tools/perf/flow_bench.mjs --out tmp/flow-bench.json
//   node tools/perf/flow_bench.mjs --only nodes,inline --out tmp/flow-bench.json
//
// 输出：JSON `{ host, results: [...] }`，每行一条场景记录。字段见 docs/perf/
// 对应日期文档的「数据」一节。

import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const EXE = path.join(ROOT, 'target', 'release', process.platform === 'win32' ? 'svcd.exe' : 'svcd');
const WORK = path.join(ROOT, 'tmp', 'flow-bench');
const MIB = 1024 * 1024;

const argv = process.argv.slice(2);
function arg(name, fallback) {
  const at = argv.indexOf(`--${name}`);
  if (at >= 0 && argv[at + 1]) return argv[at + 1];
  const inline = argv.find((value) => value.startsWith(`--${name}=`));
  return inline ? inline.slice(name.length + 3) : fallback;
}
const ONLY = new Set((arg('only', '') || '').split(',').filter(Boolean));
const OUT = path.resolve(ROOT, arg('out', 'tmp/flow-bench.json'));

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function chainFlow(n, padBytes) {
  const pad = 'x'.repeat(padBytes);
  const nodes = [];
  const edges = [];
  for (let i = 0; i < n; i += 1) {
    nodes.push({ id: `n${i}`, kind: 'value', out: { i, pad } });
    if (i > 0) edges.push({ from: `n${i - 1}`, to: `n${i}` });
  }
  return { ir: 'flow/2.0', id: 'chain', version: '1.0.0', contract: {}, interface: {}, graph: { nodes, edges } };
}

function recursionFlow(depth) {
  return {
    ir: 'flow/2.0',
    id: 'rec',
    version: '1.0.0',
    contract: {},
    interface: {},
    graph: {
      nodes: [{
        id: 'sum',
        kind: 'recursion',
        mode: 'recurse',
        in: { n: { $from: '/input/n' } },
        base: { $le: [{ $from: '/frame/input/n' }, 0] },
        base_out: { $from: '/frame/input/n' },
        next: { n: { $add: [{ $from: '/frame/input/n' }, -1] } },
        combine: { $add: [{ $from: '/frame/input/n' }, { $from: '/child/out' }] },
        measure: { $from: '/frame/input/n' },
        max_depth: depth,
        max_calls: 100000,
        body: { nodes: [{ id: 'hold', kind: 'value', out: { n: { $from: '/frame/input/n' } } }], edges: [] },
      }],
      edges: [{ from: 'sum', to: 'sum' }],
    },
  };
}

function peakMB(pid) {
  if (process.platform === 'win32') {
    const out = spawnSync('powershell', ['-NoProfile', '-Command', `(Get-Process -Id ${pid}).PeakWorkingSet64`], { encoding: 'utf8' });
    return Number(out.stdout.trim()) / MIB;
  }
  const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
  return Number(/VmHWM:\s+(\d+) kB/.exec(status)?.[1] ?? 0) / 1024;
}

function wsMB(pid) {
  if (process.platform === 'win32') {
    const out = spawnSync('powershell', ['-NoProfile', '-Command', `(Get-Process -Id ${pid}).WorkingSet64`], { encoding: 'utf8' });
    return Number(out.stdout.trim()) / MIB;
  }
  const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
  return Number(/VmRSS:\s+(\d+) kB/.exec(status)?.[1] ?? 0) / 1024;
}

function stop(pid) {
  if (process.platform === 'win32') {
    spawnSync('powershell', ['-NoProfile', '-Command', `Stop-Process -Id ${pid} -Force -ErrorAction SilentlyContinue`]);
  } else {
    try { process.kill(pid, 'SIGKILL'); } catch {}
  }
}

async function startDaemon(name, port, profile, confLines) {
  const dir = path.join(WORK, name);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(path.join(dir, 'data', 'flows'), { recursive: true });
  const conf = [
    `bind = 127.0.0.1:${port}`,
    `data_dir = ${path.join(dir, 'data')}`,
    `profile = ${profile}`,
    ...confLines,
  ].join('\n');
  fs.writeFileSync(path.join(dir, 'svcd.conf'), `${conf}\n`);
  const child = spawn(EXE, ['run', '--foreground', '--config', path.join(dir, 'svcd.conf')], { stdio: ['ignore', 'ignore', 'ignore'] });
  const base = `http://127.0.0.1:${port}`;
  for (let i = 0; i < 200; i += 1) {
    try {
      const reply = await fetch(`${base}/api/v1/flows`);
      if (reply.ok) break;
    } catch {}
    if (i === 199) throw new Error(`daemon ${name} 没起来`);
    await sleep(50);
  }
  return { dir, base, pid: child.pid };
}

function writeFlow(daemon, doc) {
  fs.writeFileSync(path.join(daemon.dir, 'data', 'flows', `${doc.id}.json`), JSON.stringify(doc));
}

function journalFiles(daemon) {
  const jdir = path.join(daemon.dir, 'data', 'flow-runs-v4');
  if (!fs.existsSync(jdir)) return [];
  return fs.readdirSync(jdir).filter((name) => name.endsWith('.journal.1.jsonl')).map((name) => path.join(jdir, name));
}

function terminalStatus(daemon) {
  const statuses = [];
  for (const file of journalFiles(daemon)) {
    const text = fs.readFileSync(file, 'utf8');
    const last = text.trimEnd().split('\n').pop() ?? '';
    const kind = /"(run\.[a-z]+)"/.exec(last)?.[1] ?? '';
    statuses.push(kind.replace('run.', '') || 'running');
  }
  return statuses;
}

async function startRun(daemon, body) {
  const reply = await fetch(`${daemon.base}/api/v1/runs`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (!reply.ok) return { error: reply.status, text: await reply.text() };
  return await reply.json();
}

async function waitTerminal(daemon, count, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const statuses = terminalStatus(daemon);
    const done = statuses.filter((value) => ['succeeded', 'failed', 'cancelled', 'paused'].includes(value)).length;
    if (done >= count && statuses.length >= count) return statuses;
    await sleep(10);
  }
  return terminalStatus(daemon);
}

function journalBytes(daemon) {
  let bytes = 0;
  let events = 0;
  for (const file of journalFiles(daemon)) {
    const text = fs.readFileSync(file, 'utf8');
    events += text.split('\n').filter(Boolean).length;
    bytes += fs.statSync(file).size;
  }
  return { bytes, events };
}

async function viewSize(daemon, runId) {
  const reply = await fetch(`${daemon.base}/api/v1/runs/${runId}`);
  const body = await reply.text();
  return { http: reply.status, bytes: body.length };
}

async function scenario(record) {
  const { name, port, profile, docs, runs, confLines = [] } = record;
  const daemon = await startDaemon(name, port, profile, confLines);
  try {
    for (const doc of docs) writeFlow(daemon, doc);
    if (!runs || runs.length === 0) {
      await (await fetch(`${daemon.base}/api/v1/flows`)).text();
      return { ...record.meta, docPeakMB: +peakMB(daemon.pid).toFixed(1) };
    }
    const started = Date.now();
    const ids = [];
    for (const body of runs) {
      const reply = await startRun(daemon, body);
      if (reply.error) return { ...record.meta, startError: reply.error, startBody: reply.text };
      ids.push(reply.run_id);
    }
    const statuses = await waitTerminal(daemon, runs.length, record.timeoutMs ?? 300000);
    const ms = Date.now() - started;
    const peak = +peakMB(daemon.pid).toFixed(1);
    const ws = +wsMB(daemon.pid).toFixed(1);
    const journal = journalBytes(daemon);
    const view = ids.length === 1 ? await viewSize(daemon, ids[0]) : { http: 0, bytes: 0 };
    return { ...record.meta, ms, peakMB: peak, wsMB: ws, statuses, journalBytes: journal.bytes, events: journal.events, viewHttp: view.http, viewBytes: view.bytes };
  } finally {
    stop(daemon.pid);
  }
}

const results = [];
let port = 18800;
function nextPort() { port += 1; return port; }

const nodeSizes = [64, 512, 2048, 4096, 8192];
const scenarios = [
  { key: 'idle', name: 'idle', profile: 'pc', docs: [], runs: [], meta: { scenario: 'idle' } },
  ...nodeSizes.map((n) => ({
    key: 'nodes', name: `nodes-${n}`, profile: 'pc',
    docs: [chainFlow(n, 0)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'nodes', n, pad: 0, profile: 'pc' },
  })),
  ...[4096, 8192].map((n) => ({
    key: 'doc', name: `doc-${n}`, profile: 'pc',
    docs: [chainFlow(n, 0)], runs: [],
    meta: { scenario: 'doc-parse', n, pad: 0, profile: 'pc' },
  })),
  ...[512, 1024].flatMap((n) => [
    {
      key: 'inline', name: `inline-${n}`, profile: 'pc',
      docs: [chainFlow(n, 7000)], runs: [{ flow: 'chain', bindings: {} }],
      meta: { scenario: 'inline', n, pad: 7000, profile: 'pc', inlineBytes: 8192 },
    },
    {
      key: 'inline', name: `blob-${n}`, profile: 'pc', confLines: ['flow_output_inline_bytes = 0'],
      docs: [chainFlow(n, 7000)], runs: [{ flow: 'chain', bindings: {} }],
      meta: { scenario: 'inline', n, pad: 7000, profile: 'pc', inlineBytes: 0 },
    },
  ]),
  {
    key: 'doc', name: 'doc-1024x7000', profile: 'pc',
    docs: [chainFlow(1024, 7000)], runs: [],
    meta: { scenario: 'doc-parse', n: 1024, pad: 7000, profile: 'pc' },
  },
  ...[8, 32, 64].map((depth) => ({
    key: 'recursion', name: `rec-${depth}`, profile: 'pc',
    docs: [recursionFlow(depth)], runs: [{ flow: 'rec', bindings: {}, input: { n: depth } }],
    meta: { scenario: 'recursion', depth, profile: 'pc' },
  })),
  {
    key: 'recursion', name: 'rec-32-edge', profile: 'edge',
    docs: [recursionFlow(32)], runs: [{ flow: 'rec', bindings: {}, input: { n: 32 } }],
    meta: { scenario: 'recursion', depth: 32, profile: 'edge' },
  },
  ...[1, 2, 4].map((k) => ({
    key: 'concurrency', name: `concurrency-${k}`, profile: 'pc',
    docs: [chainFlow(256, 0)],
    runs: Array.from({ length: k }, () => ({ flow: 'chain', bindings: {} })),
    meta: { scenario: 'concurrency', runs: k, n: 256, profile: 'pc' },
  })),
  {
    key: 'journal', name: 'journal-pause-edge', profile: 'edge',
    docs: [chainFlow(4096, 0)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'journal-pause', n: 4096, profile: 'edge' },
  },
  ...[128, 192, 256].map((n) => ({
    key: 'frame', name: `frame-${n}`, profile: 'pc',
    docs: [chainFlow(n, 4096)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'frame', n, pad: 4096, profile: 'pc' },
  })),
  {
    key: 'frame', name: 'frame-cap-128', profile: 'pc', confLines: ['flow_output_inline_bytes = 16384'],
    docs: [chainFlow(128, 15360)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'frame', n: 128, pad: 15360, profile: 'pc', inlineBytes: 16384 },
  },
  {
    key: 'frame', name: 'frame-default-128', profile: 'pc',
    docs: [chainFlow(128, 7900)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'frame', n: 128, pad: 7900, profile: 'pc', inlineBytes: 8192 },
  },
  {
    key: 'frame', name: 'frame-edge-64', profile: 'edge',
    docs: [chainFlow(64, 3900)], runs: [{ flow: 'chain', bindings: {} }],
    meta: { scenario: 'frame', n: 64, pad: 3900, profile: 'edge', inlineBytes: 4096 },
  },
];

for (const entry of scenarios) {
  if (ONLY.size > 0 && !ONLY.has(entry.key)) continue;
  const record = { ...entry, port: nextPort() };
  process.stderr.write(`[flow-bench] ${record.name} ... `);
  try {
    const result = await scenario(record);
    results.push(result);
    process.stderr.write(`${result.peakMB ?? result.docPeakMB ?? '-'} MB\n`);
  } catch (error) {
    results.push({ ...record.meta, error: String(error) });
    process.stderr.write(`失败：${error}\n`);
  }
}

const payload = {
  host: { platform: process.platform, arch: process.arch, date: new Date().toISOString() },
  results,
};
fs.mkdirSync(path.dirname(OUT), { recursive: true });
fs.writeFileSync(OUT, `${JSON.stringify(payload, null, 2)}\n`);
console.log(JSON.stringify({ out: OUT, results: results.length }));
