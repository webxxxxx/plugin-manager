// 本地预览用的 mock：只在 file:// 或 ?preview=1 下生效。
// 生产页不会加载这个文件，所以这里可以返回任意示例数据。
(function () {
  const params = new URLSearchParams(location.search);
  const preview = location.protocol === "file:" || params.has("preview");
  if (!preview) return;

  // 某些浏览器在 file:// 下访问 sessionStorage 会抛错，而 core.js 第一行就会
  // 用到它；这里换成一个内存实现，避免预览页在第一步就停住。
  try {
    window.sessionStorage.getItem("__preview__");
  } catch (_) {
    const memory = new Map();
    try {
      Object.defineProperty(window, "sessionStorage", {
        configurable: true,
        value: {
          getItem: (key) => (memory.has(String(key)) ? memory.get(String(key)) : null),
          setItem: (key, value) => memory.set(String(key), String(value)),
          removeItem: (key) => memory.delete(String(key)),
          clear: () => memory.clear(),
        },
      });
    } catch (_) {}
  }

  const now = Date.now();
  const iso = (offset) => new Date(now + offset).toISOString();

  // The console's catalog source is the host-managed core, and the store page
  // is a normal plugin row (#646). `?nostore=1` / `?noui=1` preview the two
  // missing-component states.
  const coreStore = {
    id: "store",
    kind: "core",
    displayName: "store",
    version: "0.2.0",
    size: 1783000,
    state: "running",
    hostManaged: true,
    hasConfig: true,
  };
  const storeUi = {
    id: "store-ui",
    kind: "plugin",
    displayName: "插件商店",
    version: "0.1.0",
    state: "running",
    enabled: true,
    hasUI: true,
    hasConfig: false,
    installRootIndex: 1,
    installDir: "C:\\Users\\demo\\plugins\\store-ui",
  };

  const services = [
    {
      id: "hello-world",
      kind: "plugin",
      displayName: "Hello World",
      version: "0.3.0",
      state: "running",
      enabled: true,
      hasUI: true,
      hasConfig: true,
      installRootIndex: 1,
      installDir: "C:\\Users\\demo\\plugins\\hello-world",
    },
    {
      id: "log-tail",
      kind: "plugin",
      displayName: "日志尾巴",
      version: "1.0.1",
      state: "stopped",
      enabled: false,
      hasUI: false,
      hasConfig: false,
      installRootIndex: 1,
      installDir: "C:\\Users\\demo\\plugins\\log-tail",
    },
    {
      id: "echo-tool",
      kind: "plugin",
      displayName: "Echo Tool",
      version: "2.1.0",
      state: "running",
      enabled: true,
      hasUI: false,
      hasConfig: true,
      installRootIndex: 2,
      installDir: "D:\\plugins\\echo-tool",
    },
    ...(params.has("nostore") ? [] : [coreStore]),
    ...(params.has("noui") ? [] : [storeUi]),
  ];

  const flows = [
    {
      id: "daily-report",
      desc: "每天汇总插件日志并生成报告",
      state: "running",
      enabled: true,
      declared_triggers: [{ id: "every-morning", kind: "cron", expr: "0 0 8 * * *" }],
      triggers: [{ id: "every-morning", kind: "cron", next_at: iso(3600 * 1000) }],
    },
    {
      id: "health-check",
      desc: "每 5 分钟探测插件健康状态",
      state: "stopped",
      enabled: false,
      declared_triggers: [{ id: "every-5m", kind: "interval", every_secs: 300 }],
      triggers: [],
    },
    {
      id: "mcp-demo",
      desc: "MCP 工具目录与工具 schema 表单（#616）",
      state: "stopped",
      enabled: false,
      declared_triggers: [],
      triggers: [],
    },
  ];

  const runs = [
    {
      id: "run-20261204-090000",
      flow: "daily-report",
      state: "running",
      queued_at: iso(-60000),
      started_at: iso(-59000),
      trigger: { kind: "manual" },
      steps: [{ id: "main", state: "running", started_at: iso(-59000) }],
    },
    {
      id: "run-20261204-081500",
      flow: "daily-report",
      state: "succeeded",
      queued_at: iso(-180000),
      started_at: iso(-179000),
      finished_at: iso(-176000),
      trigger: { kind: "cron", id: "every-morning" },
      steps: [
        { id: "main", state: "succeeded", started_at: iso(-179000), finished_at: iso(-176000) },
      ],
    },
    {
      id: "run-20261204-080000",
      flow: "daily-report",
      state: "failed",
      queued_at: iso(-3600000),
      started_at: iso(-3595000),
      finished_at: iso(-3590000),
      trigger: { kind: "cron", id: "every-morning" },
        retry: {
        eligible: true,
        reason: null,
        steps: [{ id: "main", rerun: ["main"], force: [], reason: null }],
      },
      steps: [{ id: "main", state: "failed", error: "上游插件超时" }],
    },
  ];

  const resumedRun = {
    id: "run-preview-resume",
    flow: "daily-report",
    state: "running",
    resumed_from: "run-20261204-080000",
    queued_at: iso(-1000),
    started_at: iso(-900),
    trigger: { kind: "manual", source: "resume:run-20261204-080000" },
    steps: [{ id: "main", state: "pending" }],
  };

  const definition = (id, desc, triggers) => ({
    definition: {
      schema: 1,
      id,
      version: "1.0.0",
      desc,
      flow: {
        steps: [{ id: "main", target: "svc.health", timeout: 10 }],
        triggers,
      },
    },
    file: "flows/" + id + ".json",
  });

  // 节点编辑器（#608）要的两条接口：能力目录与 dry-run 校验。能力行照
  // flow.targets 的真实形状写，编辑器只从 schema 生成表单与端口。
  const targets = [
    {
      service: "svc", capability: "health", desc: "svcd health", effect: "read",
      idempotent: true, stream: false, state: "running", kind: "core", category: "builtin",
      inputSchema: { type: "object", properties: {} },
      outputSchema: { type: "object", properties: { state: { type: "string" } } },
    },
    {
      service: "file", capability: "read", desc: "读一个 UTF-8 文件", effect: "read",
      idempotent: true, stream: false, state: "running", kind: "core", category: "builtin",
      inputSchema: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
      outputSchema: { type: "object", properties: { path: { type: "string" }, text: { type: "string" }, bytes: { type: "integer" } } },
    },
    {
      service: "url", capability: "sse", desc: "SSE 订阅", effect: "read",
      idempotent: true, stream: true, state: "running", kind: "core", category: "builtin",
      inputSchema: { type: "object", properties: { url: { type: "string" }, timeout_ms: { type: "integer" } }, required: ["url"] },
      outputSchema: { type: "object", properties: { events: { type: "integer" }, closed: { type: "string" } } },
    },
    {
      service: "hello-world", capability: "greet", desc: "打招呼", effect: "write",
      idempotent: false, stream: false, state: "running", kind: "plugin", category: "greeting",
      inputSchema: { type: "object", properties: { name: { type: "string" } }, required: ["name"] },
      outputSchema: { type: "object", properties: { message: { type: "string" } } },
    },
    {
      service: "hello-flow", capability: "run", desc: "预置子流：探测后读一份文件", effect: "read",
      idempotent: true, stream: false, state: "running", kind: "flow", category: "demo",
      inputSchema: { type: "object", properties: { path: { type: "string" } }, required: ["path"] },
      outputSchema: { type: "object", properties: { text: { type: "string" }, bytes: { type: "integer" } } },
    },
    {
      service: "mcp", capability: "tools", desc: "读取 MCP server 的工具清单", effect: "write",
      idempotent: false, stream: false, state: "running", kind: "core", category: "mcp", hostManaged: true,
      inputSchema: {
        type: "object",
        properties: { server: { type: "string" }, refresh: { type: "boolean" } },
        required: ["server"],
      },
      outputSchema: { type: "object", properties: { tools: { type: "array" } } },
    },
    {
      service: "mcp", capability: "call", desc: "调用 MCP server 的工具", effect: "write",
      idempotent: false, stream: false, state: "running", kind: "core", category: "mcp", hostManaged: true,
      inputSchema: {
        type: "object",
        properties: {
          server: { type: "string" },
          tool: { type: "string" },
          arguments: { type: "object" },
          timeout_ms: { type: "integer" },
        },
        required: ["server", "tool", "arguments"],
      },
      outputSchema: { type: "object" },
    },
  ];

  // #616：MCP server 与工具目录的本地夹具。真实宿主的形状是
  // `{ servers: [{name, transport}] }` 与 `{ tools: [{name, desc?, inputSchema?}] }`。
  const mcpServers = [
    { name: "github", transport: "http" },
    { name: "local", transport: "stdio" },
    { name: "raw-only", transport: "stdio" },
  ];
  const mcpTools = {
    github: [
      {
        name: "search_issues",
        desc: "按关键字搜索 issue",
        inputSchema: {
          type: "object",
          properties: {
            query: { type: "string", description: "搜索关键字" },
            limit: { type: "integer", description: "最多返回几条" },
            includeClosed: { type: "boolean" },
          },
          required: ["query"],
        },
      },
      {
        name: "create_issue",
        desc: "创建 issue",
        inputSchema: {
          type: "object",
          properties: {
            title: { type: "string" },
            body: { type: "string" },
            labels: { type: "array" },
          },
          required: ["title"],
        },
      },
    ],
    local: [],
    "raw-only": [{ name: "dump", desc: "没有 inputSchema 的工具" }],
  };

  const definitions = {
    "/api/v1/flows/daily-report/definition": {
      definition: {
        schema: 1,
        id: "daily-report",
        version: "1.0.0",
        desc: "每天汇总插件日志并生成报告",
        flow: {
          const: { path: "daily-report.txt" },
          steps: [
            { id: "scan", target: "svc.health", timeout: 10 },
            {
              id: "fetch",
              target: "file.read",
              needs: ["scan"],
              input: { path: { $from: "/const/path" } },
              output: { path: { $from: "/reply/path" }, text: { $from: "/reply/text" } },
            },
            {
              id: "report",
              target: "hello-world.greet",
              needs: ["fetch"],
              input: { name: { $from: "/steps/fetch/output/path" } },
            },
            { id: "notify", target: "svc.health", needs: ["scan"], timeout: 5 },
          ],
          capability: { name: "daily", desc: "每天生成一份报告", output: "notify", effect: "write", idempotent: false },
          triggers: [{ id: "every-morning", kind: "cron", expr: "0 0 8 * * *" }],
        },
      },
      file: "flows/daily-report.json",
    },
    "/api/v1/flows/hello-flow/definition": {
      definition: {
        schema: 1,
        id: "hello-flow",
        version: "1.0.0",
        desc: "子流示例：先探测，再读文件",
        flow: {
          steps: [
            { id: "ping", target: "svc.health", timeout: 5 },
            {
              id: "read",
              target: "file.read",
              needs: ["ping"],
              input: { path: "hello-flow.txt" },
              output: { text: { $from: "/reply/text" } },
            },
          ],
          capability: { name: "run", desc: "探测后读文件", output: "read", effect: "read", idempotent: true },
        },
      },
      file: "flows/hello-flow.json",
    },
    "/api/v1/flows/health-check/definition": definition(
      "health-check",
      "每 5 分钟探测插件健康状态",
      [{ id: "every-5m", kind: "interval", every_secs: 300 }],
    ),
    "/api/v1/flows/mcp-demo/definition": {
      definition: {
        schema: 1,
        id: "mcp-demo",
        version: "1.0.0",
        desc: "MCP 工具节点：server + 工具 schema 表单",
        flow: {
          steps: [
            {
              id: "search",
              target: "mcp.call",
              input: {
                server: "github",
                tool: "search_issues",
                arguments: { query: { $from: "/input/query" } },
              },
            },
            {
              id: "report",
              target: "file.read",
              needs: ["search"],
              input: { path: "mcp-demo.txt" },
              output: { text: { $from: "/reply/text" } },
            },
          ],
          capability: { name: "run", desc: "搜索后读报告", output: "report", effect: "read", idempotent: true },
        },
      },
      file: "flows/mcp-demo.json",
    },
  };

  const json = (body, status) =>
    Promise.resolve(
      new Response(JSON.stringify(body), {
        status: status || 200,
        headers: { "Content-Type": "application/json" },
      }),
    );

  const pathOf = (input) => {
    const raw = typeof input === "string" ? input : (input && input.url) || String(input);
    const cut = raw.split(/[?#]/)[0];
    // file:// 下以 /api/... 开头的相对路径交给浏览器会被解析成 /D:/api/...，
    // 这里直接保留代码里写的路径。
    if (/^\/[A-Za-z]:\//.test(cut)) return cut.slice(2);
    if (cut.startsWith("/")) return cut;
    try {
      return new URL(cut, location.href).pathname;
    } catch (_) {
      return cut;
    }
  };

  window.fetch = function (input, init) {
    const path = pathOf(input);
    if (path === "/api/v1/services") return json({ services });
    if (path === "/api/v1/settings") return json({ keys: [] });
    if (path === "/api/v1/compat") return json({ platform: "windows", device: "desktop" });
    if (path === "/api/v1/flows") return json({ flows });
    if (path === "/api/v1/flows/targets") return json({ targets });
    if (path === "/api/v1/flows/validate") return json({ ok: true, issues: [] });
    if (path === "/api/v1/mcp/servers") return json({ servers: mcpServers });
    if (path === "/api/v1/mcp/tools") {
      let body = {};
      try {
        body = init && init.body ? JSON.parse(init.body) : {};
      } catch (_) {}
      if (!body.server || !Object.prototype.hasOwnProperty.call(mcpTools, body.server)) {
        return json({ error: { code: "bad_gateway", message: "未知 MCP server：" + body.server } }, 502);
      }
      return json({ tools: mcpTools[body.server] });
    }
    if (path === "/api/v1/runs") return json({ runs });
    if (path === "/api/v1/installs") return json({ jobs: [] });
    if (path === "/api/v1/call") {
      let body = {};
      try {
        body = init && init.body ? JSON.parse(init.body) : {};
      } catch (_) {}
      if (body.name === "store.search") return json({ items: [], pages: 1 });
      if (body.name === "store.changelog") return json({ releases: [] });
      if (body.name === "store.detail") return json({ markdown: "", warning: "本地预览没有详情" });
      return json({ error: { code: "not_found", message: "本地预览没有 mock " + body.name } }, 404);
    }
    const resumeMatch = path.match(/^\/api\/v1\/runs\/([^/]+)\/resume$/);
    if (resumeMatch) {
      return json({
        run_id: resumedRun.id,
        resumed_from: decodeURIComponent(resumeMatch[1]),
      });
    }
    const runMatch = path.match(/^\/api\/v1\/runs\/([^/]+)$/);
    if (runMatch) {
      const id = decodeURIComponent(runMatch[1]);
      const run = id === resumedRun.id ? resumedRun : runs.find((item) => item.id === id);
      return run
        ? json(run)
        : json({ error: { code: "not_found", message: "本地预览没有这条 run：" + id } }, 404);
    }
    if (definitions[path]) return json(definitions[path]);
    const putDefinition = path.match(/^\/api\/v1\/flows\/([^/]+)\/definition$/);
    if (putDefinition) {
      return json({ id: decodeURIComponent(putDefinition[1]), replaced: true, path: "flows/" + decodeURIComponent(putDefinition[1]) + ".json" });
    }
    return json({ error: { code: "not_found", message: "本地预览没有 mock 这个接口：" + path } }, 404);
  };

  const badge = document.createElement("div");
  badge.textContent = "本地预览 · 示例数据";
  badge.style.cssText =
    "position:fixed;right:12px;bottom:12px;z-index:1400;padding:5px 10px;border-radius:999px;" +
    "background:#1f2d4d;color:#eef4ff;font:12px/1.5 system-ui,sans-serif;opacity:.88;pointer-events:none;";
  document.body.appendChild(badge);

  window.addEventListener("error", function (event) {
    badge.textContent = "预览脚本错误：" + (event.message || "未知");
    badge.style.background = "#b23434";
  });
  window.addEventListener("unhandledrejection", function (event) {
    badge.textContent = "预览脚本错误：" + String((event.reason && event.reason.message) || event.reason);
    badge.style.background = "#b23434";
  });
})();
