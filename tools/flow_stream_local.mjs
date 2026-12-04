#!/usr/bin/env node
// Generate a runnable copy of samples/flows/sample-stream-two-ways.json whose
// url.sse / url.ws targets are the running svcd's stream-panel plugin UI.
//
// The tracked sample keeps its example.com placeholders: a plugin UI token is
// bound to one plugin, expires after an hour, and must not live in git. This
// tool mints a fresh token, rewrites the two `flow.const` URLs, and writes the
// result to <config>/services.d/<id>.json (or --out). `--upsert` then hands it
// to `flow upsert`, which reloads the daemon.
//
// Only the Node standard library is used, like the other tools here.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = dirname(HERE);
const SAMPLE = join(ROOT, "samples", "flows", "sample-stream-two-ways.json");
const DEFAULT_ID = "stream-panel-flow";
const DEFAULT_PLUGIN = "stream-panel";

const USAGE = `用法: node tools/flow_stream_local.mjs [选项]

把 samples/flows/sample-stream-two-ways.json 的 SSE/WS 占位地址替换成
运行中 svcd 上 <plugin> 的插件 UI 地址（每次现签 ui-token），写到
<config>/services.d/<id>.json。仓库里的样例保持占位地址，不写 token。

  --address <host:port>   直连一个已装 stream-panel 的 svcd（可带 http(s)://）；
                          缺省按 --data-dir / SVCD_DATA_DIR / \`svcd status\` 的
                          data 目录读 run/http.port
  --data-dir <dir>        svcd 的 data 目录（含 run/http.port）
  --config-dir <dir>      svcd 的 config 目录（决定缺省输出位置）
  --plugin <id>           插件 id，缺省 ${DEFAULT_PLUGIN}
  --id <flow-id>          生成的 flow id，缺省 ${DEFAULT_ID}
  --out <file>            输出文件；缺省 <config>/services.d/<id>.json
  --sample <file>         源样例；缺省 ${SAMPLE}
  --password <pw>         LAN 开启时用 Bearer 鉴权（也可用 SVCD_PASSWORD）
  --upsert                写完后执行 \`flow upsert <out>\`（热加载）
  --json                  输出生成的 JSON 文档，而不是摘要
  --selftest              用本地 stub server + 临时目录跑注入测试，不碰仓库
  -h, --help              打印本帮助
`;

function parseArgs(argv) {
  const options = {
    address: "",
    dataDir: "",
    configDir: "",
    plugin: DEFAULT_PLUGIN,
    id: DEFAULT_ID,
    out: "",
    sample: SAMPLE,
    password: process.env.SVCD_PASSWORD || "",
    upsert: false,
    json: false,
    help: false,
    selftest: false,
  };
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const value = () => {
      index += 1;
      if (index >= argv.length) throw new Error(`${arg} 缺少参数`);
      return argv[index];
    };
    switch (arg) {
      case "--address": options.address = value(); break;
      case "--data-dir": options.dataDir = value(); break;
      case "--config-dir": options.configDir = value(); break;
      case "--plugin": options.plugin = value(); break;
      case "--id": options.id = value(); break;
      case "--out": options.out = value(); break;
      case "--sample": options.sample = value(); break;
      case "--password": options.password = value(); break;
      case "--upsert": options.upsert = true; break;
      case "--json": options.json = true; break;
      case "--selftest": options.selftest = true; break;
      case "-h":
      case "--help": options.help = true; break;
      default: throw new Error(`未知参数 ${arg}\n\n${USAGE}`);
    }
  }
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(options.id)) {
    throw new Error(`flow id 非法: ${options.id}`);
  }
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(options.plugin)) {
    throw new Error(`plugin id 非法: ${options.plugin}`);
  }
  return options;
}

/** The `data:` / `config:` lines of `svcd status`, or {} when it is not running. */
function readStatus() {
  try {
    const output = execFileSync("svcd", ["status"], { encoding: "utf8", timeout: 10_000 });
    return {
      data: /^data:\s+(.+)$/m.exec(output)?.[1]?.trim() || "",
      config: /^config:\s+(.+)$/m.exec(output)?.[1]?.trim() || "",
    };
  } catch {
    return { data: "", config: "" };
  }
}

function discoverAddress(options, status) {
  if (options.address) return options.address;
  const data = options.dataDir || process.env.SVCD_DATA_DIR || status.data;
  if (data) {
    const file = join(data, "run", "http.port");
    if (existsSync(file)) {
      const value = readFileSync(file, "utf8").trim();
      if (value) return value;
    }
  }
  throw new Error(
    "找不到运行中的 svcd：传 --address <host:port> 或 --data-dir <data>（含 run/http.port）",
  );
}

/** Normalize `host:port` / `http://…` into the two scheme bases. */
export function normalizeBase(raw) {
  const withScheme = /^[a-z]+:\/\//i.test(raw) ? raw : `http://${raw}`;
  let url;
  try {
    url = new URL(withScheme);
  } catch {
    throw new Error(`地址无法解析: ${raw}`);
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") {
    throw new Error(`只支持 http(s)://，收到 ${raw}`);
  }
  if (url.pathname !== "/" || url.search || url.hash) {
    throw new Error(`--address 只能是 origin，不带路径: ${raw}`);
  }
  return { httpBase: url.origin, wsBase: `${url.protocol === "https:" ? "wss" : "ws"}://${url.host}` };
}

function postJson(url, headers = {}) {
  return new Promise((resolve, reject) => {
    const target = new URL(url);
    const send = target.protocol === "https:" ? httpsRequest : httpRequest;
    const request = send(target, { method: "POST", headers }, (response) => {
      let body = "";
      response.setEncoding("utf8");
      response.on("data", (chunk) => {
        body += chunk;
      });
      response.on("end", () => {
        let parsed = null;
        try {
          parsed = body ? JSON.parse(body) : null;
        } catch {
          parsed = null;
        }
        resolve({ status: response.statusCode || 0, body, parsed });
      });
    });
    request.setTimeout(10_000, () => request.destroy(new Error("ui-token 请求超时")));
    request.on("error", reject);
    request.end();
  });
}

/** `POST /api/v1/plugins/{id}/ui-token`; returns {token, path, expiresIn}. */
export async function mintToken(httpBase, plugin, password) {
  const headers = {};
  if (password) headers.Authorization = `Bearer ${password}`;
  const url = `${httpBase}/api/v1/plugins/${encodeURIComponent(plugin)}/ui-token`;
  const { status, body, parsed } = await postJson(url, headers);
  if (status !== 200) {
    const hint =
      status === 404
        ? `：daemon 上没有 ${plugin}，先 plugin install 并 svc start ${plugin}`
        : status === 401 || status === 403
          ? "：LAN 已开启，用 --password 提供密码"
          : "";
    throw new Error(`POST ${url} -> ${status}${hint} ${body.slice(0, 200)}`);
  }
  if (!parsed || typeof parsed.token !== "string" || !parsed.token) {
    throw new Error(`ui-token 响应没有 token: ${body.slice(0, 200)}`);
  }
  const path = typeof parsed.url === "string" && parsed.url.startsWith("/")
    ? parsed.url
    : `/plugin-ui/${plugin}/${parsed.token}/`;
  return {
    token: parsed.token,
    path: path.endsWith("/") ? path : `${path}/`,
    expiresIn: Number(parsed.expiresIn) || 0,
  };
}

/** The two URLs a url.sse / url.ws step should target. */
export function streamUrls(httpBase, wsBase, path) {
  return {
    sse: `${httpBase}${path}events`,
    ws: `${wsBase}${path}ws`,
  };
}

/** Load the sample, point its two consts at `sse`/`ws`, and set the flow id. */
export function generate(samplePath, sse, ws, id) {
  const document = JSON.parse(readFileSync(samplePath, "utf8"));
  if (!document.flow || typeof document.flow !== "object") {
    throw new Error(`${samplePath} 没有 flow 对象`);
  }
  if (!document.flow.const || typeof document.flow.const !== "object") {
    document.flow.const = {};
  }
  document.id = id;
  document.flow.const.sse_url = sse;
  document.flow.const.ws_url = ws;
  return document;
}

function defaultOut(options, status) {
  if (options.out) return options.out;
  const config = options.configDir || process.env.SVCD_CONFIG_DIR || status.config;
  if (!config) {
    throw new Error("没有 config 目录可写：传 --out <file> 或 --config-dir <dir>");
  }
  return join(config, "services.d", `${options.id}.json`);
}

function writeDocument(path, document) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, `${JSON.stringify(document, null, 2)}\n`, "utf8");
}

function runFlowUpsert(path) {
  try {
    execFileSync("flow", ["upsert", path], { stdio: "inherit" });
  } catch (error) {
    if (error && error.code === "ENOENT") {
      throw new Error(`没有 flow 入口；手动执行: flow upsert ${path}`);
    }
    throw error;
  }
}

/** One run: discover, mint, generate, write, optionally upsert. */
export async function run(options, status = readStatus()) {
  const address = discoverAddress(options, status);
  const { httpBase, wsBase } = normalizeBase(address);
  const minted = await mintToken(httpBase, options.plugin, options.password);
  const { sse, ws } = streamUrls(httpBase, wsBase, minted.path);
  const document = generate(options.sample, sse, ws, options.id);
  const out = defaultOut(options, status);
  writeDocument(out, document);
  if (options.upsert) runFlowUpsert(out);
  return { out, sse, ws, expiresIn: minted.expiresIn, token: minted.token, document };
}

// ------------------------------------------------------------------ selftest

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

/** A local token endpoint plus a temp data/config tree; no repo files change. */
export async function selftest() {
  const { createServer } = await import("node:http");
  const { mkdirSync: mkdir } = await import("node:fs");
  const root = mkdtempSync(join(tmpdir(), "flow-stream-local-"));
  const checks = [];
  const server = createServer((request, response) => {
    if (request.method === "POST" && request.url === "/api/v1/plugins/stream-panel/ui-token") {
      response.writeHead(200, { "content-type": "application/json" });
      response.end(JSON.stringify({ token: "test-token", url: "/plugin-ui/stream-panel/test-token/", expiresIn: 3600 }));
      return;
    }
    response.writeHead(404, { "content-type": "application/json" });
    response.end(JSON.stringify({ error: "no such plugin" }));
  });
  try {
    mkdir(join(root, "data", "run"), { recursive: true });
    mkdir(join(root, "config", "services.d"), { recursive: true });
    await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
    const port = server.address().port;
    writeFileSync(join(root, "data", "run", "http.port"), `127.0.0.1:${port}\n`);
    const before = readFileSync(SAMPLE, "utf8");

    // 1) explicit address, default out under config
    const first = await run({
      address: `127.0.0.1:${port}`,
      dataDir: "",
      configDir: join(root, "config"),
      plugin: "stream-panel",
      id: "stream-panel-flow",
      out: "",
      sample: SAMPLE,
      password: "",
      upsert: false,
    });
    const expected = `http://127.0.0.1:${port}/plugin-ui/stream-panel/test-token/`;
    assert(first.sse === `${expected}events`, `sse=${first.sse}`);
    assert(first.ws === `ws://127.0.0.1:${port}/plugin-ui/stream-panel/test-token/ws`, `ws=${first.ws}`);
    assert(first.out === join(root, "config", "services.d", "stream-panel-flow.json"), `out=${first.out}`);
    const written = JSON.parse(readFileSync(first.out, "utf8"));
    assert(written.id === "stream-panel-flow", `id=${written.id}`);
    assert(written.flow.const.sse_url === first.sse, "written sse_url");
    assert(written.flow.const.ws_url === first.ws, "written ws_url");
    checks.push("explicit address + services.d default out");

    // 2) discovery through <data>/run/http.port
    const second = await run({
      address: "",
      dataDir: join(root, "data"),
      configDir: join(root, "config"),
      plugin: "stream-panel",
      id: "stream-panel-flow",
      out: join(root, "second.json"),
      sample: SAMPLE,
      password: "",
      upsert: false,
    });
    assert(second.sse === first.sse, "discovered address differs");
    checks.push("http.port discovery");

    // 3) an unknown plugin is a clear 404, not a silent success
    let failed = "";
    try {
      await run({
        address: `127.0.0.1:${port}`,
        dataDir: "",
        configDir: join(root, "config"),
        plugin: "missing",
        id: "stream-panel-flow",
        out: join(root, "missing.json"),
        sample: SAMPLE,
        password: "",
        upsert: false,
      });
    } catch (error) {
      failed = error.message;
    }
    assert(failed.includes("404"), `missing plugin error: ${failed}`);
    checks.push("404 names the plugin");

    // 4) the tracked sample is untouched (no token leaks into git)
    assert(readFileSync(SAMPLE, "utf8") === before, "the sample changed");
    checks.push("source sample untouched");

    for (const check of checks) console.log(`ok - ${check}`);
    console.log(`flow_stream_local selftest: ${checks.length} checks passed`);
  } finally {
    await new Promise((resolve) => server.close(resolve));
    rmSync(root, { recursive: true, force: true });
  }
}

// ---------------------------------------------------------------------- main

async function main(argv) {
  const options = parseArgs(argv);
  if (options.help) {
    console.log(USAGE);
    return;
  }
  if (options.selftest) {
    await selftest();
    return;
  }
  const result = await run(options);
  if (options.json) {
    console.log(JSON.stringify(result.document, null, 2));
    return;
  }
  console.log(`flow:   ${result.document.id}`);
  console.log(`file:   ${result.out}`);
  console.log(`sse:    ${result.sse}`);
  console.log(`ws:     ${result.ws}`);
  console.log(`token:  ${result.expiresIn ? `有效 ${result.expiresIn}s` : "已签发"}（过期后重跑本命令）`);
  if (!options.upsert) {
    console.log(`装入:   flow upsert ${result.out}`);
  } else {
    console.log("已交给 flow upsert 热加载");
  }
}

const entry = process.argv[1] ? pathToFileURL(process.argv[1]).href : "";
if (entry === import.meta.url) {
  try {
    await main(process.argv.slice(2));
  } catch (error) {
    console.error(`flow_stream_local: ${error.message}`);
    process.exitCode = 1;
  }
}
