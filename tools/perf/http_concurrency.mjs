// HTTP 并发基准（ADR-0066 的验收口径）：固定内存预算下，daemon 能同时保持
// 多少条连接 / 流，峰值 RSS 是多少，触顶的是 4096 天花板、每连接预留还是内存。
//
// 每个 level 起一个全新的 release daemon（独立 data_dir 与端口），把 N 条连接
// （keep-alive）或 N 条 SSE 流握在手里，再量：
//   - accepted / refused：N 条里有几条真的被服务端收下；
//   - peakMB：这个 daemon 的峰值工作集；
//   - p50 / p99：握满 N 条时，新开连接做一次 `GET /api/v1/version` 的延迟；
//   - limits：`GET /api/v1/settings` 报出来的生效值（max_connections、每连接预留等）。
//
// 用法：
//   cargo build --release
//   node tools/perf/http_concurrency.mjs --out tmp/http-concurrency.json
//   node tools/perf/http_concurrency.mjs --budget 536870912 --levels 128,512,1024
//   node tools/perf/http_concurrency.mjs --kind streams --levels 16,32,64,96
//
// 输出：JSON `{ host, results: [...] }`；数字解释见 docs/perf/ 对应日期文档。
// 这个脚本只做测量，不设通过线：通过线由 ADR-0066 在拿到基线后写死。

import { spawn, spawnSync } from 'node:child_process';
import fs from 'node:fs';
import net from 'node:net';
import path from 'node:path';
import { performance } from 'node:perf_hooks';

const ROOT = path.resolve(import.meta.dirname, '..', '..');
const EXE = path.join(ROOT, 'target', 'release', process.platform === 'win32' ? 'svcd.exe' : 'svcd');
const WORK = path.join(ROOT, 'tmp', 'http-concurrency');
const MIB = 1024 * 1024;

const argv = process.argv.slice(2);
function arg(name, fallback) {
  const inline = argv.find((value) => value.startsWith(`--${name}=`));
  if (inline) return inline.slice(name.length + 3);
  const at = argv.indexOf(`--${name}`);
  return at >= 0 && argv[at + 1] ? argv[at + 1] : fallback;
}
const OUT = path.resolve(ROOT, arg('out', 'tmp/http-concurrency.json'));
const BUDGET = Number(arg('budget', String(512 * MIB)));
const PROFILE = arg('profile', 'auto');
const WORKLOAD = arg('workload', 'auto');
const KIND = arg('kind', 'connections');
const LEVELS = (arg('levels', '') || '128,512,1024,2048,4096')
  .split(',')
  .map(Number)
  .filter((n) => Number.isFinite(n) && n > 0);
const TIMEOUT_MS = Number(arg('timeout', '20000'));

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

function peakMB(pid) {
  if (process.platform === 'win32') {
    const out = spawnSync('powershell', ['-NoProfile', '-Command', `(Get-Process -Id ${pid}).PeakWorkingSet64`], { encoding: 'utf8' });
    return Number(out.stdout.trim()) / MIB;
  }
  const status = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
  return Number(/VmHWM:\s+(\d+) kB/.exec(status)?.[1] ?? 0) / 1024;
}

function stop(pid) {
  if (process.platform === 'win32') {
    spawnSync('powershell', ['-NoProfile', '-Command', `Stop-Process -Id ${pid} -Force -ErrorAction SilentlyContinue`]);
  } else {
    try { process.kill(pid, 'SIGKILL'); } catch {}
  }
}

let nextPort = Number(arg('port', '18900'));
function port() {
  const value = nextPort;
  nextPort += 1;
  return value;
}

function hostFacts() {
  const cpus = (() => {
    try { return Number(spawnSync('powershell', ['-NoProfile', '-Command', '(Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors'], { encoding: 'utf8' }).stdout.trim()); } catch {}
    return 16;
  })();
  return { platform: process.platform, cpus, node: process.version };
}

async function startDaemon(name, budget, profile, workload) {
  const dir = path.join(WORK, name);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(path.join(dir, 'data'), { recursive: true });
  const lines = [
    `bind = 127.0.0.1:${port()}`,
    `data_dir = ${path.join(dir, 'data')}`,
    `mem_budget_bytes = ${budget}`,
  ];
  if (profile !== 'auto') lines.push(`profile = ${profile}`);
  if (workload !== 'auto') lines.push(`workload = ${workload}`);
  fs.writeFileSync(path.join(dir, 'svcd.conf'), `${lines.join('\n')}\n`);
  const child = spawn(EXE, ['run', '--foreground', '--config', path.join(dir, 'svcd.conf')], {
    stdio: ['ignore', 'ignore', 'ignore'],
    env: { ...process.env, SVCD_BOOT_SCAN_WAIT_MS: '0' },
  });
  const base = `http://127.0.0.1:${lines[0].slice('bind = 127.0.0.1:'.length)}`;
  for (let i = 0; i < 300; i += 1) {
    try {
      const reply = await fetch(`${base}/api/v1/version`);
      if (reply.ok) return { base, pid: child.pid };
    } catch {}
    await sleep(50);
  }
  stop(child.pid);
  throw new Error(`daemon ${name} 没起来`);
}

/// 打开一条连接并确认服务端回了状态行；body 留在 socket 里不读（keep-alive
/// 下这不影响连接计数，也不占工作线程）。返回 `{ok, status}`。
function openConnection(base, request, timeoutMs) {
  return new Promise((resolve) => {
    const { hostname, port } = new URL(base);
    const socket = net.connect({ host: hostname, port: Number(port) });
    let settled = false;
    const done = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (!result.ok) socket.destroy();
      resolve({ socket, ...result });
    };
    const timer = setTimeout(() => done({ ok: false, status: 'timeout' }), timeoutMs);
    socket.setNoDelay(true);
    socket.on('error', (error) => done({ ok: false, status: error.code ?? 'error' }));
    socket.on('close', () => done({ ok: false, status: 'closed' }));
    socket.on('connect', () => socket.write(request));
    socket.on('data', (chunk) => {
      const text = chunk.toString('latin1');
      const status = /^HTTP\/1\.1 (\d{3})/.exec(text)?.[1];
      if (status) done({ ok: status === '200', status });
    });
  });
}

function connectionRequest(base) {
  return `GET /api/v1/version HTTP/1.1\r\nHost: ${new URL(base).host}\r\nConnection: keep-alive\r\n\r\n`;
}

function streamRequest(base) {
  return `GET /api/v1/flows/events HTTP/1.1\r\nHost: ${new URL(base).host}\r\nAccept: text/event-stream\r\nConnection: keep-alive\r\n\r\n`;
}

async function openLevel(base, kind, level) {
  const sockets = [];
  let accepted = 0;
  let refused = 0;
  const failure = {};
  const request = kind === 'streams' ? streamRequest(base) : connectionRequest(base);
  const batch = 64;
  for (let start = 0; start < level; start += batch) {
    const end = Math.min(level, start + batch);
    const opened = await Promise.all(
      Array.from({ length: end - start }, () => openConnection(base, request, TIMEOUT_MS)),
    );
    for (const item of opened) {
      if (item.ok) {
        accepted += 1;
        // SSE 要持续读，否则服务端的写会被 TCP 背压顶住，测出来的不是上限。
        if (kind === 'streams') item.socket.on('data', () => {});
        sockets.push(item.socket);
      } else {
        refused += 1;
        failure[item.status] = (failure[item.status] ?? 0) + 1;
      }
    }
  }
  return { sockets, accepted, refused, failure };
}

async function probe(base, samples) {
  const times = [];
  for (let i = 0; i < samples; i += 1) {
    const started = performance.now();
    try {
      const reply = await fetch(`${base}/api/v1/version`);
      await reply.text();
    } catch {}
    times.push(performance.now() - started);
  }
  times.sort((a, b) => a - b);
  const at = (q) => times[Math.min(times.length - 1, Math.floor(q * times.length))] ?? 0;
  return { p50: +at(0.5).toFixed(2), p99: +at(0.99).toFixed(2), max: +Math.max(...times).toFixed(2) };
}

async function readLimits(base) {
  try {
    const reply = await fetch(`${base}/api/v1/settings`);
    if (!reply.ok) return {};
    const body = await reply.json();
    const wanted = [
      'max_connections',
      'max_streams',
      'max_complete_body_bytes',
      'stream_buffer_bytes',
      'max_body_bytes',
      'workload',
      'profile',
      'mem_budget_bytes',
    ];
    const out = {};
    for (const key of new Set(wanted)) {
      const row = (body.keys ?? []).find((entry) => entry.key === key);
      if (row) out[key] = row.effective;
    }
    return out;
  } catch {
    return {};
  }
}

async function runLevel(level) {
  const name = `${KIND}-${level}`;
  const daemon = await startDaemon(name, BUDGET, PROFILE, WORKLOAD);
  try {
    const limits = await readLimits(daemon.base);
    const held = await openLevel(daemon.base, KIND, level);
    const latency = held.accepted > 0 ? await probe(daemon.base, 20) : null;
    // RSS 在握满之后取；先让分配器把连接结构稳定下来。
    await sleep(200);
    const page = { kind: KIND, level, accepted: held.accepted, refused: held.refused, failure: held.failure, peakMB: +peakMB(daemon.pid).toFixed(1), latency, limits };
    for (const socket of held.sockets) socket.destroy();
    return page;
  } finally {
    stop(daemon.pid);
  }
}

async function main() {
  fs.mkdirSync(WORK, { recursive: true });
  const results = [];
  for (const level of LEVELS) {
    try {
      const page = await runLevel(level);
      results.push(page);
      console.error(`${KIND} ${level}: accepted ${page.accepted}, refused ${page.refused}, peak ${page.peakMB} MiB`);
      // 被拒就说明这一档已经过头了，再往上只会量到同一个上限。
      if (page.refused > 0) break;
    } catch (error) {
      results.push({ kind: KIND, level, error: String(error) });
      console.error(`${KIND} ${level}: ${error}`);
      break;
    }
  }
  const out = {
    host: hostFacts(),
    budget: BUDGET,
    profile: PROFILE,
    workload: WORKLOAD,
    kind: KIND,
    results,
  };
  fs.writeFileSync(OUT, `${JSON.stringify(out, null, 2)}\n`);
  console.error(`wrote ${OUT}`);
}

main().catch((error) => {
  console.error(error);
  process.exit(1);
});
