#!/usr/bin/env node
// #723（P2-A）：flow/2.0 编辑器模型层与参数映射数据层的回归测试。
//
// 四个模块都不碰 DOM，直接在 vm 里按 manifest 顺序执行：
//   schema.js → mapping.js → model.js → validate.js
//
// 覆盖票面三条验收：不手写 JSON 配完线性图；映射错误定位到字段；保存/校验/
// 加载往返不丢字段。另覆盖 layout 不进内容视图、remote 适配、9 种节点默认值。
//
//   node tools/check-flow-editor-v4.mjs
//   node tools/check-flow-editor-v4.mjs --self-test   # 注入坏校验，证明会红
import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { spawnSync } from "node:child_process";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");

// #866：表达式补全面板必须能收起（点面板外 / 输入框失焦 / 整页重绘 / Esc），
// 否则面板会一直飘在页面上。这里做源码级断言：编辑器渲染层没有 DOM 测试脚手架。
// 比较前把空白归一化（#875）：缩进/换行变了不该让这条门自己变红或假绿。
function squashed(text) {
  return String(text).replace(/\s+/g, " ").trim();
}

const editorPath =
  process.env.FLOW_V4_EDITOR_PATH || join(ROOT, "src/assets/console/modules/editor-v4/editor.js");
const editorSource = squashed(readFileSync(editorPath, "utf8"));
for (const needle of [
  "function hideExprSuggest()",
  "!event.target.closest('.fv4-expr-suggest')",
  "global.setTimeout(hideExprSuggest, 120)",
  "if (openSuggest && !openSuggest.hidden) {",
  "hideExprSuggest(); canvasRectCache = null;",
]) {
  assert.ok(editorSource.includes(squashed(needle)), "#866 补全面板收不起来: " + needle);
}

const FILES = {
  util: process.env.FLOW_V4_UTIL_PATH || join(ROOT, "src/assets/console/modules/editor-v4/util.js"),
  schema: process.env.FLOW_V4_SCHEMA_PATH || join(ROOT, "src/assets/console/modules/editor-v4/schema.js"),
  mapping: process.env.FLOW_V4_MAPPING_PATH || join(ROOT, "src/assets/console/modules/editor-v4/mapping.js"),
  model: process.env.FLOW_V4_MODEL_PATH || join(ROOT, "src/assets/console/modules/editor-v4/model.js"),
  validate: process.env.FLOW_V4_VALIDATE_PATH || join(ROOT, "src/assets/console/modules/editor-v4/validate.js")
};

const context = vm.createContext({ console, Promise, Object, Array, JSON, Number, String, Math });
for (const name of ["util", "schema", "mapping", "model", "validate"]) {
  vm.runInContext(readFileSync(FILES[name], "utf8"), context, { filename: FILES[name] });
}
const Schema = context.FlowV4Schema;
const Mapping = context.FlowV4Mapping;
const Model = context.FlowV4Model;
const Validate = context.FlowV4Validate;

const CATALOG = [
  {
    uses: "http.get@1",
    inputSchema: {
      type: "object",
      properties: {
        url: { type: "string" },
        timeout: { type: "integer" },
        headers: { type: "object", additionalProperties: { type: "string" } }
      },
      required: ["url"]
    },
    outputSchema: {
      type: "object",
      properties: { title: { type: "string" }, body: { type: "string" } }
    }
  },
  {
    uses: "notify@1",
    inputSchema: {
      type: "object",
      properties: { text: { type: "string" }, level: { type: "string", enum: ["info", "warn"] } },
      required: ["text"]
    },
    outputSchema: { type: "object", properties: { ok: { type: "boolean" } } }
  }
];

function newDoc() {
  const doc = new Model.FlowV4Doc();
  doc.setDocPath(["id"], "demo");
  doc.setDocPath(["version"], "1.0.0");
  doc.setDocPath(["contract", "input"], {
    type: "object",
    properties: { url: { type: "string" } },
    required: ["url"]
  });
  doc.setDocPath(["interface", "capability"], { name: "run", entry: "fetch" });
  return doc;
}

// vm 里创建的数组/对象来自另一个 realm，深比较前先过一遍 JSON。
function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function codes(issues) {
  return plain(issues).map((issue) => issue.code + " @" + issue.path);
}

function linearDoc() {
  const doc = newDoc();
  const fetch = doc.addNode("task", { id: "fetch", uses: "http.get@1" });
  doc.setNodePath(fetch.id, ["in"], { url: Mapping.field("/input/url") });
  const summary = doc.addNode("value", { id: "summary" });
  doc.setNodePath(summary.id, ["out"], {
    title: Mapping.field("/nodes/fetch/out/title"),
    note: Mapping.withDefault(Mapping.field("/input/url"), Mapping.constant("n/a"))
  });
  doc.addEdge({ from: "fetch", to: "summary" });
  doc.setDocPath(["interface", "capability", "output"], "summary");
  return { doc, fetch, summary };
}

async function run() {
  // ---- 1. 不手写 JSON 配完一条线性图 --------------------------------------
  {
    const { doc } = linearDoc();
    assert.equal(doc.dirty, true);
    const issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), [], "linear graph validates: " + codes(issues));
    // 保存 → 加载：整份文档与 graph.lines 都不丢。
    const text = doc.toText();
    const loaded = Model.FlowV4Doc.fromJSON(text);
    assert.deepEqual(plain(loaded.toJSON()), plain(doc.toJSON()), "round-trip keeps every field");
    assert.deepEqual(plain(Validate.local(loaded, { catalog: CATALOG })), []);
    // 加载后可移动节点，内容视图不变。
    const before = loaded.contentText();
    loaded.moveNode("fetch", 42, 24);
    loaded.setDocPath(["meta", "title"], "演示");
    loaded.setDocPath(["extensions", "note"], "x");
    loaded.setNodePath("fetch", ["desc"], "读输入");
    assert.equal(loaded.contentText(), before, "layout/meta/extensions/node desc do not change content");
    assert.equal(loaded.position("fetch").x, 42);
  }

  // ---- 1b. 跨语言 fixture：JS 保存的文档，Rust 侧也必须接受 --------------
  {
    const fixturePath = join(ROOT, "tests/fixtures/editor-v4-linear.json");
    const fixture = JSON.parse(readFileSync(fixturePath, "utf8"));
    const { doc } = linearDoc();
    assert.deepEqual(
      plain(doc.toJSON()),
      plain(fixture),
      "editor fixture matches the API-built linear doc"
    );
    const loaded = Model.FlowV4Doc.fromJSON(readFileSync(fixturePath, "utf8"));
    assert.deepEqual(plain(loaded.toJSON()), plain(fixture));
    assert.deepEqual(plain(Validate.local(loaded, { catalog: CATALOG })), []);
    // 仓库样例能正常跑；编辑器校验也必须同口径（recursion frame + human reply）。
    const sample = JSON.parse(readFileSync(join(ROOT, "samples/flows/aggregate.flow.json"), "utf8"));
    assert.deepEqual(plain(Validate.local(sample, { catalog: CATALOG })), []);
    // 子流样例显式 layout:null；缺省布局不是校验错误。
    const childSample = JSON.parse(
      readFileSync(join(ROOT, "samples/flows/aggregate-part.flow.json"), "utf8")
    );
    assert.deepEqual(plain(Validate.local(childSample, { catalog: CATALOG })), []);
    // 加载持久化 layout 后位置可读；读 layout 不应把文档标脏。
    const layoutDoc = linearDoc().doc;
    layoutDoc.setDocPath(["layout"], { schema: 1, positions: { fetch: { x: 7, y: 8 } } });
    const reloaded = Model.FlowV4Doc.fromJSON(layoutDoc.toText());
    assert.deepEqual(plain(reloaded.position("fetch")), { x: 7, y: 8 });
    assert.equal(reloaded.dirty, false);
    assert.equal(reloaded.contentText(), layoutDoc.contentText());
    const legacy = linearDoc().doc;
    legacy.setDocPath(["layout"], { nodes: { fetch: { x: 1, y: 2 } } });
    const migrated = Model.FlowV4Doc.fromJSON(legacy.toText());
    assert.deepEqual(plain(migrated.toJSON().layout), {
      schema: 1,
      positions: { fetch: { x: 1, y: 2 } }
    });
  }

  // ---- 1c. 共享夹具：本地规则与后端同源（#873） -------------------------
  // 同一份文档，后端 `validate_with_catalog` 与这里必须产出同一组 `code @path`；
  // 顺序无关，排序后比较。Rust 侧 `flow::validate::mapping::tests` 读同一份。
  {
    const aligned = JSON.parse(
      readFileSync(
        process.env.FLOW_V4_FIXTURE_PATH ||
          join(ROOT, "tests/fixtures/validation-aligned.json"),
        "utf8"
      )
    );
    assert.ok(Array.isArray(aligned) && aligned.length, "validation-aligned.json 不能为空");
    for (const item of aligned) {
      const actual = codes(Validate.local(item.doc, { catalog: [] })).slice().sort();
      assert.deepEqual(
        actual,
        item.expect.slice().sort(),
        "本地口径漂了：" + item.name
      );
    }
  }

  // ---- 2. 映射错误定位到字段 --------------------------------------------
  {
    const { doc } = linearDoc();
    doc.setNodePath("fetch", ["in"], { url: 42 });
    let issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.mapping.type @/graph/nodes/fetch/in/url"]);

    doc.setNodePath("fetch", ["in"], {});
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.mapping.required @/graph/nodes/fetch/in/url"]);
    assert.equal(Validate.locate(doc, issues[0].path).nodeId, "fetch");
    assert.equal(Validate.locate(doc, issues[0].path).field, "in/url");

    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/missing/url") });
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.mapping.pointer @/graph/nodes/fetch/in/url/$from"]);

    // 算术结果参与目标 schema 检查（数字塞不进 string 字段）；操作数自身的
    // 动态类型归运行期，不在这里报。
    doc.setNodePath("fetch", ["in"], { url: { $add: [1, 2] } });
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.mapping.type @/graph/nodes/fetch/in/url"]);

    // 未知/非单键算子。
    doc.setNodePath("fetch", ["in"], { url: { $nope: 1 } });
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.equal(issues[0].code, "flow.mapping.operator");

    // 类型正确、enum 正确。
    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/input/url") });
    doc.addNode("task", { id: "notify", uses: "notify@1", in: { text: "hi", level: "warn" } });
    assert.deepEqual(plain(Validate.local(doc, { catalog: CATALOG })), []);

    // $from 的终点类型参与校验：整数塞进 string 字段要报。
    doc.setDocPath(["const", "port"], 8080);
    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/const/port") });
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.mapping.type @/graph/nodes/fetch/in/url"]);
    doc.setDocPath(["const"], undefined);

    // /reply 只在输出映射的作用域里；输入映射里出现要报。
    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/reply/title") });
    issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), [
      "flow.mapping.pointer @/graph/nodes/fetch/in/url/$from"
    ]);
    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/input/url") });

    // policy.stream 是开放对象（形状归后端），不能被当成未知字段。
    doc.setNodePath("fetch", ["policy", "stream"], { mode: "collect", max_events: 10 });
    doc.setNodePath("fetch", ["policy", "timeout_secs"], 5);
    assert.deepEqual(plain(Validate.local(doc, { catalog: CATALOG })), []);

    // 与后端同 code 的 policy 组合/stream 形状。
    doc.setNodePath("fetch", ["policy"], { gate: true, stream: { mode: "collect" } });
    assert.ok(codes(Validate.local(doc, { catalog: CATALOG })).includes(
      "flow.policy.gate_stream @/graph/nodes/fetch/policy"
    ));
    doc.setNodePath("fetch", ["policy"], { cache: {}, stream: { mode: "collect" } });
    assert.ok(codes(Validate.local(doc, { catalog: CATALOG })).includes(
      "flow.policy.cache_stream @/graph/nodes/fetch/policy"
    ));
    doc.setNodePath("fetch", ["policy"], { stream: { mode: "collect", drop: 1 } });
    assert.ok(codes(Validate.local(doc, { catalog: CATALOG })).includes(
      "flow.policy.stream @/graph/nodes/fetch/policy/stream"
    ));
    doc.setNodePath("fetch", ["policy"], { stream: { mode: "fold", max_events: 2, fold: { acc: 1 } } });
    const streamCodes = codes(Validate.local(doc, { catalog: CATALOG }));
    assert.ok(streamCodes.includes("flow.policy.stream @/graph/nodes/fetch/policy/stream"));
    assert.ok(streamCodes.includes("flow.policy.stream @/graph/nodes/fetch/policy/stream/fold"));
    doc.setNodePath("fetch", ["policy"], undefined);

    // $default 的每个分支都要过类型检查，不能只看联合类型。
    doc.setNodePath("fetch", ["in"], { url: Mapping.withDefault(42, "x") });
    assert.deepEqual(codes(Validate.local(doc, { catalog: CATALOG })), [
      "flow.mapping.type @/graph/nodes/fetch/in/url/$default/0"
    ]);

    // 非 task 的 out 映射没有 /reply 作用域。
    const valueDoc = linearDoc();
    valueDoc.doc.setNodePath("summary", ["out"], { x: Mapping.field("/reply/title") });
    assert.deepEqual(codes(Validate.local(valueDoc.doc, { catalog: CATALOG })), [
      "flow.mapping.pointer @/graph/nodes/summary/out/x/$from"
    ]);

    // /frame 只在 recursion body 里有作用域。
    doc.setNodePath("fetch", ["in"], { url: Mapping.field("/input/url") });
    doc.setNodePath("fetch", ["out"], { x: Mapping.field("/frame/input/n") });
    assert.deepEqual(codes(Validate.local(doc, { catalog: CATALOG })), [
      "flow.mapping.pointer @/graph/nodes/fetch/out/x/$from"
    ]);
    doc.setNodePath("fetch", ["out"], undefined);

    // 边的 on 枚举与 interface 为空对象/空值都不该静默通过或抛异常。
    const edgeDoc = linearDoc();
    edgeDoc.doc.edges()[0].on = "banana";
    assert.ok(
      codes(Validate.local(edgeDoc.doc, { catalog: CATALOG })).includes(
        "flow.schema @/graph/edges"
      )
    );
    const nullDoc = linearDoc();
    nullDoc.doc.setDocPath(["interface"], null);
    assert.ok(
      codes(Validate.local(nullDoc.doc, { catalog: CATALOG })).includes(
        "flow.schema @/interface"
      )
    );
  }

  // ---- 3. 9 种节点默认值、schema 与图规则 --------------------------------
  {
    for (const kind of Schema.NODE_KINDS) {
      const node = Schema.defaultFor(kind, "n-" + kind);
      assert.equal(node.kind, kind);
      assert.equal(node.id, "n-" + kind);
      assert.ok(Schema.fieldsOf(kind).length >= Schema.COMMON_FIELDS.length);
      for (const field of Schema.fieldsOf(kind)) {
        assert.ok(field.label, kind + "." + field.key + " needs a label");
        assert.ok(field.type, kind + "." + field.key + " needs a type");
        if (!field.required) continue;
        assert.ok(
          node[field.key] !== undefined || field.type === "mapping",
          kind + "." + field.key + " 是必填但默认值里没有"
        );
      }
    }

    // 合法表达式（$if/$exists/$len）不被误报，且 enum 会报。
    const expr = linearDoc();
    expr.doc.setNodePath("fetch", ["in"], {
      url: { $if: [{ $exists: "/input/url" }, { $from: "/input/url" }, "https://fallback.test"] },
      timeout: { $len: { $from: "/input/url" } }
    });
    expr.doc.addNode("task", { id: "notify", uses: "notify@1" });
    expr.doc.setNodePath("notify", ["in"], { text: "hi", level: "info" });
    assert.deepEqual(plain(Validate.local(expr.doc, { catalog: CATALOG })), []);
    expr.doc.setNodePath("notify", ["in"], { text: "hi", level: "trace" });
    assert.deepEqual(codes(Validate.local(expr.doc, { catalog: CATALOG })), [
      "flow.mapping.enum @/graph/nodes/notify/in/level"
    ]);

    assert.ok(Schema.COMMON_FIELDS.some((field) => field.key === "desc" && field.type === "string"));
    assert.ok(
      Schema.fieldsOf("human").some(
        (field) => field.key === "display" && field.type === "mapping"
      )
    );
    // human.display：每项是独立表达式，能看到上游输出，但不能读 /reply。
    const displayDoc = newDoc();
    displayDoc.addNode("value", { id: "up", out: { order: "A-1" } });
    displayDoc.addNode("human", {
      id: "ask",
      form: { schema: { type: "object", properties: {} } },
      display: { order: { $from: "/nodes/up/out/order" } }
    });
    displayDoc.addEdge({ from: "up", to: "ask" });
    displayDoc.setDocPath(["interface", "capability", "entry"], "up");
    assert.deepEqual(plain(Validate.local(displayDoc, { catalog: CATALOG })), []);
    displayDoc.setNodePath("ask", ["display", "who"], { $from: "/reply/name" });
    assert.ok(
      codes(Validate.local(displayDoc, { catalog: CATALOG })).some((code) =>
        code.startsWith("flow.mapping.pointer @/graph/nodes/ask/display/who")
      ),
      "display cannot read /reply"
    );

    // 显式重复 id 不能被静默改名。
    let duplicate = null;
    try {
      expr.doc.addNode("value", { id: "fetch", out: {} });
    } catch (error) {
      duplicate = error;
    }
    assert.ok(duplicate && /已存在/.test(duplicate.message));

    // 边的未知字段。
    const badEdge = linearDoc();
    badEdge.doc.edges()[0].nope = 1;
    assert.deepEqual(codes(Validate.local(badEdge.doc, { catalog: CATALOG })), [
      "flow.schema @/graph/edges"
    ]);

    // graph.nodes 不是数组时不能静默通过。
    const brokenGraph = linearDoc();
    brokenGraph.doc.setDocPath(["graph", "nodes"], {});
    assert.ok(
      codes(Validate.local(brokenGraph.doc, { catalog: CATALOG })).includes(
        "flow.schema @/graph"
      )
    );

    const doc = newDoc();
    doc.addNode("value", { id: "v", out: { ok: true } });
    doc.addNode("task", { id: "t", uses: "http.get@1", in: { url: "https://example.test" } });
    doc.addNode("region", { id: "r", mode: "sequence", body: { nodes: [{ id: "rb", kind: "value", out: {} }], edges: [] } });
    doc.addNode("subflow", { id: "s", flow: "child" });
    const recursion = doc.addNode("recursion", {
      id: "rec",
      mode: "iterate",
      max: 3,
      body: { nodes: [{ id: "rb2", kind: "value", out: {} }], edges: [] }
    });
    doc.addNode("human", { id: "h", form: { schema: { type: "object", properties: {} } } });
    doc.addNode("wait", { id: "w", for: { duration_ms: 1 } });
    doc.addNode("opaque", { id: "o", origin: { format: "n8n", type: "if" } });
    doc.addNode("activity", {
      id: "a",
      uses: "http.get@1",
      in: { url: { $from: "/input/url" } },
      out: { result: { $from: "/reply/body" } },
      policy: { timeout_secs: 30, retry: { attempts: 2, backoff_ms: 100 } }
    });
    doc.addEdge({ from: "rec", to: "rec" });
    doc.setDocPath(["interface", "capability", "entry"], "v");
    const issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), [], "all 9 kinds validate: " + codes(issues));
    assert.equal(recursion.body.nodes.length, 1);

    // activity：编辑器表单只开放 uses/in/out 与超时、重试；检查器可新建并往返。
    const activityFields = Schema.fieldsOf("activity");
    const activityPolicy = activityFields.filter((field) => field.key === "policy")[0];
    assert.ok(activityPolicy, "activity has a policy field");
    assert.deepEqual(
      plain(activityPolicy.fields.map((field) => field.key)),
      ["timeout_secs", "retry"],
      "activity policy only exposes timeout_secs and retry"
    );
    const activity = Schema.defaultFor("activity", "act");
    assert.equal(activity.uses, "");
    assert.deepEqual(plain(activity.in), {});
    const activityRound = Model.FlowV4Doc.fromJSON(doc.toText());
    assert.deepEqual(
      plain(activityRound.node("a")),
      plain(doc.node("a")),
      "activity fields survive save and load"
    );

    // activity 的 in/out 与 task 同用 provider catalog 的 schema，out 能读 /reply。
    const activityDoc = newDoc();
    activityDoc.addNode("activity", {
      id: "act",
      uses: "http.get@1",
      in: { url: "https://example.test" },
      out: { result: { $from: "/reply/title" } }
    });
    activityDoc.setDocPath(["interface", "capability", "entry"], "act");
    assert.deepEqual(
      plain(Validate.local(activityDoc, { catalog: CATALOG })),
      [],
      "valid activity validates against the catalog"
    );
    activityDoc.setNodePath("act", ["in"], {});
    assert.deepEqual(codes(Validate.local(activityDoc, { catalog: CATALOG })), [
      "flow.mapping.required @/graph/nodes/act/in/url"
    ]);
    activityDoc.setNodePath("act", ["in"], { url: "https://example.test" });
    activityDoc.setNodePath("act", ["out"], { result: { $from: "/reply/missing" } });
    assert.ok(
      codes(Validate.local(activityDoc, { catalog: CATALOG })).some((code) =>
        code.startsWith("flow.mapping.pointer @/graph/nodes/act/out/result")
      ),
      "activity out reads the provider reply schema"
    );
    activityDoc.setNodePath("act", ["out"], { result: { $from: "/reply/body" } });
    activityDoc.setNodePath("act", ["policy"], { cache: { ttl_ms: 1 } });
    assert.ok(
      codes(Validate.local(activityDoc, { catalog: CATALOG })).includes(
        "flow.activity.policy @/graph/nodes/act/policy/cache"
      ),
      "activity rejects cache with the backend code"
    );

    // 与后端同码拒绝 region body 内的 activity（含更深的嵌套）。
    const regionActivity = newDoc();
    regionActivity.addNode("value", { id: "v", out: {} });
    regionActivity.addNode("region", {
      id: "r",
      mode: "sequence",
      body: {
        nodes: [
          {
            id: "inner",
            kind: "region",
            mode: "sequence",
            body: {
              nodes: [{ id: "nested-act", kind: "activity", uses: "http.get@1" }],
              edges: []
            }
          }
        ],
        edges: []
      }
    });
    regionActivity.setDocPath(["interface", "capability", "entry"], "v");
    assert.ok(
      codes(Validate.local(regionActivity, { catalog: CATALOG })).includes(
        "flow.activity.region @/graph/nodes/r/body"
      ),
      "activity inside a region body is rejected with the backend code"
    );

    // 嵌套图里的 id 与顶层重复也要报（id 全定义唯一）。
    const nested = newDoc();
    nested.addNode("value", { id: "same", out: {} });
    nested.addNode("region", {
      id: "region",
      mode: "sequence",
      body: { nodes: [{ id: "same", kind: "value", out: {} }], edges: [] }
    });
    nested.setDocPath(["interface", "capability", "entry"], "same");
    assert.ok(
      codes(Validate.local(nested, { catalog: CATALOG })).some(function (item) {
        return item.indexOf("flow.node.duplicate @/graph/nodes/region/body/nodes/same") === 0;
      })
    );

    // self-edge 只允许 recursion。
    const bad = newDoc();
    bad.addNode("value", { id: "a", out: {} });
    bad.addEdge({ from: "a", to: "a" });
    bad.setDocPath(["interface", "capability", "entry"], "a");
    assert.ok(codes(Validate.local(bad, { catalog: CATALOG })).includes("flow.edge.self @/graph/nodes/a"));

    // 非 recursion 的环。
    const cycle = newDoc();
    cycle.addNode("value", { id: "a", out: {} });
    cycle.addNode("value", { id: "b", out: {} });
    cycle.addEdge({ from: "a", to: "b" });
    cycle.addEdge({ from: "b", to: "a" });
    cycle.setDocPath(["interface", "capability", "entry"], "a");
    assert.ok(codes(Validate.local(cycle, { catalog: CATALOG })).includes("flow.edge.cycle @/graph/edges"));
  }

  // ---- 4. 映射构造器与分类 ----------------------------------------------
  {
    assert.deepEqual(plain(Mapping.field("/input/url")), { $from: "/input/url" });
    assert.deepEqual(plain(Mapping.exists("/input/url")), { $exists: "/input/url" });
    assert.deepEqual(plain(Mapping.withDefault(1, 0)), { $default: [1, 0] });
    assert.equal(Mapping.classify(Mapping.field("/x")).kind, "field");
    assert.equal(Mapping.classify({ $exists: "/x" }).kind, "exists");
    assert.equal(Mapping.classify({ $add: [1, 2] }).kind, "expression");
    assert.equal(Mapping.classify(3).kind, "constant");
    assert.equal(Mapping.classify({ $from: "/x", extra: 1 }).invalid, true);
  }

  // ---- 5. 编辑操作：删节点清边与布局 --------------------------------------
  {
    const { doc } = linearDoc();
    doc.moveNode("fetch", 1, 2);
    assert.equal(doc.removeNode("fetch"), true);
    assert.equal(doc.node("fetch"), null);
    assert.deepEqual(plain(doc.edges()), []);
    assert.equal(doc.position("fetch"), null);
    assert.equal(doc.removeNode("fetch"), false);
  }

  // ---- 5b. 其余 P2-B 会用的模型 API ---------------------------------------
  {
    const doc = new Model.FlowV4Doc();
    doc.setDocPath(["id"], "api");
    doc.setDocPath(["version"], "1.0.0");
    doc.setDocField("requires", ["shell"]);
    doc.setDocField("requires", undefined);
    const a = doc.addNode("value", { id: "a" });
    doc.setNodePath(a.id, ["out"], { n: 1 });
    const b = doc.addNode("value", {});
    assert.ok(/^value(-\d+)?$/.test(b.id), "auto id");
    doc.setNodeField(b.id, "out", { n: 2 });
    assert.deepEqual(plain(doc.graph().nodes), plain(doc.nodes()));
    assert.equal(doc.nodes().length, 2);
    // 嵌套节点也能删，且只动它所在 body 的边。
    doc.addNode("region", {
      id: "r",
      mode: "sequence",
      body: { nodes: [{ id: "inner", kind: "value", out: {} }], edges: [] }
    });
    assert.equal(doc.graphOf("inner").nodes[0].id, "inner");
    assert.equal(doc.removeNode("inner"), true);
    assert.equal(doc.graphOf("inner"), null);
    doc.addEdge({ from: "a", to: "b" });
    assert.equal(doc.removeEdge("a", "b"), true);
    assert.equal(doc.removeEdge("a", "b"), false);
    doc.markSaved("sha256:rev");
    assert.equal(doc.dirty, false);
    assert.equal(doc.revision, "sha256:rev");
    assert.equal(Schema.fieldOf("task", "uses").required, true);
    assert.equal(Schema.KIND_LABELS.wait, "等待");
  }

  // ---- 6. 后端 validate 适配 --------------------------------------------
  {
    const { doc } = linearDoc();
    let seen = null;
    const issues = await Validate.remote(doc, (payload) => {
      seen = payload;
      return { issues: [{ path: "/graph/nodes/fetch/uses", code: "flow.uses", detail: "bad" }] };
    });
    assert.equal(seen.ir, "flow/2.0");
    assert.equal(issues.length, 1);
    assert.equal(issues[0].path, "/graph/nodes/fetch/uses");
    const located = Validate.locate(doc, issues[0].path);
    assert.equal(located.kind, "node");
    assert.equal(located.nodeId, "fetch");
    assert.equal(located.field, "uses");
    assert.deepEqual(plain(Validate.normalizeRemote([{ path: "/x", message: "m" }])), [
      { path: "/x", code: "flow.remote", detail: "m" }
    ]);
  }

  // ---- 7. 未识别节点字段被拒绝（与后端 flow.schema 对齐） ----------------
  {
    const { doc } = linearDoc();
    doc.node("fetch").nope = 1;
    const issues = Validate.local(doc, { catalog: CATALOG });
    assert.deepEqual(codes(issues), ["flow.schema @/graph/nodes/fetch"]);
  }
}


// #871：改节点 id —— 唯一性、非法字符、边引用与 layout 一起搬。
{
  const doc = newDoc();
  const fetch = doc.addNode("task", { id: "fetch", uses: "http.get@1" });
  const summary = doc.addNode("value", { id: "summary", out: {} });
  doc.addEdge({ from: fetch.id, to: summary.id });
  doc.moveNode("fetch", 10, 20);
  assert.equal(doc.nodeIdProblem("fetch", "fetch"), "");
  assert.match(doc.nodeIdProblem("summary", "fetch"), /已有节点/);
  assert.match(doc.nodeIdProblem("", "fetch"), /不能为空/);
  assert.match(doc.nodeIdProblem("a/b", "fetch"), /不能包含/);
  assert.throws(() => doc.renameNode("fetch", "summary"), /已有节点/);
  assert.equal(doc.renameNode("fetch", "load").id, "load");
  assert.equal(doc.node("fetch"), null);
  assert.equal(doc.doc.graph.edges[0].from, "load");
  assert.deepEqual({ ...doc.position("load") }, { x: 10, y: 20 });
  assert.equal(doc.position("fetch"), null);

  // #872：改名要把表达式指针一起搬；残留指针必须被校验器抓住。
  const user = doc.addNode("value", { id: "user", out: {} });
  doc.setNodeField(user.id, "out", { title: { $from: "/nodes/load/out" } });
  doc.renameNode("load", "load2");
  assert.equal(
    JSON.stringify(doc.node("user").out),
    JSON.stringify({ title: { $from: "/nodes/load2/out" } }),
    "#872 改名搬指针"
  );
  assert.ok(doc.renameNode("load2", "load"));
  doc.setNodeField(user.id, "out", { title: { $from: "/nodes/gate/out" } });
  const pointed = Validate.local(doc, { catalog: CATALOG });
  assert.ok(
    codes(pointed).some(function (code) { return code === "flow.pointer @/graph/nodes/user"; }),
    JSON.stringify(codes(pointed))
  );

  // #875：指针可见域只含本图 + 祖先图 + 自己 body。兄弟分支 body 里的节点
  // 不算可见——之前共享「已见过的全部 id」，跨分支指针会漏过去。
  const scoped = newDoc();
  scoped.addNode("value", { id: "top", out: {} });
  scoped.addNode("region", {
    id: "left",
    mode: "sequence",
    body: {
      nodes: [{ id: "inner", kind: "value", out: { from: Mapping.field("/nodes/top/out") } }],
      edges: []
    }
  });
  scoped.addNode("region", {
    id: "right",
    mode: "sequence",
    body: {
      nodes: [{ id: "uses", kind: "value", out: { from: Mapping.field("/nodes/inner/out") } }],
      edges: []
    }
  });
  scoped.setDocPath(["interface", "capability", "entry"], "top");
  const scopedCodes = codes(Validate.local(scoped, { catalog: CATALOG }));
  assert.ok(
    scopedCodes.includes("flow.pointer @/graph/nodes/right/body/nodes/uses"),
    "跨分支指针必须报错: " + JSON.stringify(scopedCodes)
  );
  assert.ok(
    !scopedCodes.some(function (code) { return code.indexOf("flow.pointer @/graph/nodes/left") === 0; }),
    "祖先图的节点对 body 可见: " + JSON.stringify(scopedCodes)
  );

  // #871 剩项：重名检查覆盖嵌套 body（id 全定义唯一），不是只看顶层。
  const nestedDup = newDoc();
  nestedDup.addNode("value", { id: "dup", out: {} });
  nestedDup.addNode("region", {
    id: "wrap",
    mode: "sequence",
    body: { nodes: [{ id: "hidden", kind: "value", out: {} }], edges: [] }
  });
  nestedDup.setDocPath(["interface", "capability", "entry"], "dup");
  assert.throws(function () { nestedDup.renameNode("dup", "hidden"); }, /已有节点叫 hidden/);
  assert.match(nestedDup.nodeIdProblem("a/b"), /不能包含/);

  // #876：导入定义里边上 `when`/`port` 是 JSON `null`——后端 IR 的 Option 把它
  // 当未设置，编辑器加载时要一并归一，文档里不留 null。
  const nulled = new Model.FlowV4Doc({
    ir: "flow/2.0",
    id: "nulled",
    version: "1.0.0",
    contract: { input: { type: "object" } },
    graph: {
      nodes: [
        { id: "a", kind: "value", out: {} },
        { id: "b", kind: "value", out: {} },
        {
          id: "wrap",
          kind: "region",
          mode: "sequence",
          body: {
            nodes: [{ id: "inner", kind: "value", out: {} }],
            edges: [{ from: "inner", to: "inner", when: null, port: null }]
          }
        }
      ],
      edges: [{ from: "a", to: "b", when: null, port: null }]
    },
    interface: { capability: { name: "nulled", entry: "a" } }
  });
  assert.equal("when" in nulled.edges()[0], false, "null when is unset");
  assert.equal("port" in nulled.edges()[0], false, "null port is unset");
  const nestedEdge = nulled.graphAt(["wrap"]).edges[0];
  assert.equal("when" in nestedEdge, false, "nested null when is unset");

  // #879：字段改名搬引用——`out` 段改名要把 `/nodes/<id>/out/<旧名>` 指针一起改。
  const mapDoc = newDoc();
  mapDoc.addNode("value", { id: "producer", out: { bonus: "x", other: "y" } });
  mapDoc.addNode("value", { id: "consumer", out: { copy: { $from: "/nodes/producer/out/bonus" } } });
  mapDoc.setDocPath(["interface", "capability", "entry"], "producer");
  mapDoc.renameMappingKey("producer", "out", "bonus", "bounty");
  // #881：原名占原位——`{a,b,c}` 中的 b 改名后键序还是 a、新名、c。
  assert.deepEqual(plain(mapDoc.node("producer").out), { bounty: "x", other: "y" }, "rename keeps the position");
  assert.deepEqual(
    Object.keys(plain(mapDoc.node("producer").out)),
    ["bounty", "other"],
    "rename does not move the key to the end"
  );
  assert.equal(
    JSON.stringify(mapDoc.node("consumer").out.copy),
    JSON.stringify({ $from: "/nodes/producer/out/bounty" }),
    "rename rewrites pointers"
  );
  assert.throws(function () { mapDoc.renameMappingKey("producer", "out", "bounty", "other"); }, /已存在/);
  assert.throws(function () { mapDoc.renameMappingKey("producer", "out", "bounty", "  "); }, /不能为空/);
  assert.throws(function () { mapDoc.renameMappingKey("producer", "out", "bounty", "$x"); }, /不能以/);
  assert.throws(function () { mapDoc.renameMappingKey("producer", "out", "nope", "z"); }, /不存在/);

  const { doc: nullDoc } = linearDoc();
  nullDoc.edges()[0].when = null;
  nullDoc.edges()[0].port = null;
  assert.deepEqual(
    codes(Validate.local(nullDoc, { catalog: CATALOG })),
    [],
    "null when/port validate as unset"
  );
}

await run();
console.log("flow-editor-v4: ok");

if (process.argv.includes("--self-test")) {
  // 注入测试：改坏一份模块或共享夹具，子进程必须红，而且红要来自目标断言
  // （不是别的检查先炸）。临时目录放仓库内（AGENTS「落盘边界」），用完即删。
  const scratch = join(ROOT, ".scratch");
  mkdirSync(scratch, { recursive: true });
  const spawnWith = function (env) {
    return spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
      env: Object.assign({}, process.env, env),
      encoding: "utf8"
    });
  };
  const spawnBroken = function (envKey, fileName, text) {
    const dir = mkdtempSync(join(scratch, "check-flow-editor-v4-"));
    const brokenPath = join(dir, fileName);
    writeFileSync(brokenPath, text);
    const child = spawnWith({ [envKey]: brokenPath });
    rmSync(dir, { recursive: true, force: true });
    return child;
  };
  const mutate = function (file, from, to) {
    const source = readFileSync(file, "utf8");
    const broken = source.replace(from, to);
    if (broken === source) throw new Error("self-test: " + file + " 的注入没有命中: " + from);
    return broken;
  };
  const injections = [];
  const expectRed = function (label, child, marker) {
    const output = String(child.stdout || "") + String(child.stderr || "");
    if (child.status === 0) {
      throw new Error("self-test: " + label + " 仍然通过（注入没生效或被绕过）");
    }
    if (marker && !output.includes(marker)) {
      throw new Error(
        "self-test: " + label + " 红了，但不是目标断言（缺 " + marker + "）：" + output.slice(-300)
      );
    }
    injections.push(label);
  };

  // 注入 1：把「必填字段」检查关掉。
  expectRed(
    "mapping.js 关掉必填字段",
    spawnBroken(
      "FLOW_V4_MAPPING_PATH",
      "mapping.js",
      mutate(
        FILES.mapping,
        "if (!Object.prototype.hasOwnProperty.call(value, key)) {",
        "if (false) {"
      )
    ),
    "flow.mapping.required"
  );

  // 注入 2（#866）：删掉收起补全面板的函数，源码断言必须跟着红。
  expectRed(
    "editor.js 删掉收起补全面板",
    spawnBroken(
      "FLOW_V4_EDITOR_PATH",
      "editor.js",
      mutate(editorPath, "function hideExprSuggest()", "function hideExprSuggestGone()")
    ),
    "#866 补全面板收不起来"
  );

  // 注入 3（#873）：关掉「when 必须是布尔表达式」这一条。共享夹具里的
  // when-not-boolean 案例必须因此变红，而且红要来自夹具断言本身。
  expectRed(
    "validate.js 关掉 when 布尔规则",
    spawnBroken(
      "FLOW_V4_VALIDATE_PATH",
      "validate.js",
      mutate(
        FILES.validate,
        "if (!mapping().compatible(inferred.type, 'boolean')) {",
        "if (false) {"
      )
    ),
    "when-not-boolean"
  );

  // 注入 4（#872）：关掉 renameNode 的指针重写——表达式指针不跟着改，
  // 「改名搬指针」断言必须红。
  expectRed(
    "model.js 关掉 renameNode 指针重写",
    spawnBroken(
      "FLOW_V4_MODEL_PATH",
      "model.js",
      mutate(FILES.model, "rewriteIdRefs(this.doc.graph, id, next);", "void 0;")
    ),
    "#872 改名搬指针"
  );

  // 注入 5（#875）：把指针可见域退回「已见过的全部 id」——兄弟分支 body 里的
  // 节点会误通过校验，跨分支指针的断言必须红。
  expectRed(
    "validate.js 关掉 pointerIssues 作用域",
    spawnBroken(
      "FLOW_V4_VALIDATE_PATH",
      "validate.js",
      mutate(
        FILES.validate,
        "var scope = Object.assign({}, options.scope || {}, byId);",
        "var scope = Object.assign({}, options.scope || {}, byId, options.ids || {});"
      )
    ),
    "跨分支指针必须报错"
  );

  // 注入 6（#876）：关掉边上 null 的 when/port 归一——加载后字段还在，
  // 「null when is unset」断言必须红。
  expectRed(
    "model.js 关掉 null 归一",
    spawnBroken(
      "FLOW_V4_MODEL_PATH",
      "model.js",
      mutate(FILES.model, "if (edge[key] === null) delete edge[key];", "if (false) {}")
    ),
    "null when is unset"
  );

  // 注入 7（#881）：把原位重建换回 delete + 追加——名字对了但键序挪到末尾，
  // 「rename does not move the key to the end」断言必须红。
  expectRed(
    "model.js 关掉 renameMappingKey 原位重建",
    spawnBroken(
      "FLOW_V4_MODEL_PATH",
      "model.js",
      mutate(
        FILES.model,
        "node[section] = rebuilt;",
        "node[section] = mapping;\n    node[section][next] = mapping[from];\n    delete node[section][from];"
      )
    ),
    "rename does not move the key to the end"
  );

  // 注入 8（#873）：从 mapping.js 的根集合里拿掉 map 的作用域根（/item）——
  // 合法文档会被误报，共享夹具比较必须红。
  expectRed(
    "mapping.js 关掉作用域根",
    spawnBroken(
      "FLOW_V4_MAPPING_PATH",
      "mapping.js",
      mutate(FILES.mapping, "    'item',", "")
    ),
    "本地口径漂了：valid-scopes"
  );

  // 注入 9（#873）：把夹具的期望改坏——比较本身必须红，证明夹具不是摆设。
  {
    const fixture = JSON.parse(
      readFileSync(join(ROOT, "tests/fixtures/validation-aligned.json"), "utf8")
    );
    fixture[0].expect.push("flow.fixture.selftest");
    const dir = mkdtempSync(join(scratch, "check-flow-editor-v4-"));
    const brokenPath = join(dir, "validation-aligned.json");
    writeFileSync(brokenPath, JSON.stringify(fixture));
    const child = spawnWith({ FLOW_V4_FIXTURE_PATH: brokenPath });
    rmSync(dir, { recursive: true, force: true });
    expectRed(
      "validation-aligned.json 关掉夹具比较",
      child,
      "本地口径漂了：valid-aggregate"
    );
  }

  // 注入 10（#1192）：关掉 region body 的 activity 规则——共享夹具里的
  // activity-inside-region 案例必须因此变红。
  expectRed(
    "validate.js 关掉 activity region 规则",
    spawnBroken(
      "FLOW_V4_VALIDATE_PATH",
      "validate.js",
      mutate(
        FILES.validate,
        "var nestedActivity = firstActivity(node.body);",
        "var nestedActivity = null;"
      )
    ),
    "activity-inside-region"
  );

  // 注入 11（#1192）：关掉 activity policy 的语义拒绝——共享夹具里的
  // activity-policy-rejections 案例必须因此变红。
  expectRed(
    "validate.js 关掉 activity policy 规则",
    spawnBroken(
      "FLOW_V4_VALIDATE_PATH",
      "validate.js",
      mutate(
        FILES.validate,
        "if (node.kind === 'activity') activityPolicyIssues(node.policy, at + '/policy', issues);",
        "if (false) activityPolicyIssues(node.policy, at + '/policy', issues);"
      )
    ),
    "activity-policy-rejections"
  );

  console.log(
    "flow-editor-v4: selftest ok（" + injections.length + " 条注入：" + injections.join("；") + "）"
  );
}
