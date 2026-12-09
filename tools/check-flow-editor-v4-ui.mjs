#!/usr/bin/env node
// #724（P2-B）：flow/2.0 编辑器画布/交互/映射/试运行的回归测试（UI 轴）。
//
// 视图与状态机都是纯 JS（view.js / interaction.js），不依赖浏览器；这里按
// manifest 顺序在 vm 里加载，覆盖票面三条验收：
//   从空白画出分支+汇合图并试运行 / 布局移动不改内容 / 校验错误跳到节点。
//
//   node tools/check-flow-editor-v4-ui.mjs
//   node tools/check-flow-editor-v4-ui.mjs --self-test   # 注入坏转义，证明会红
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";
import { spawnSync } from "node:child_process";
import { tmpdir } from "node:os";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const DIR = join(ROOT, "src/assets/console/modules/editor-v4");
const FILES = {
  util: join(DIR, "util.js"),
  schema: process.env.FLOW_V4_SCHEMA_PATH || join(DIR, "schema.js"),
  mapping: join(DIR, "mapping.js"),
  model: join(DIR, "model.js"),
  validate: join(DIR, "validate.js"),
  view: process.env.FLOW_V4_VIEW_PATH || join(DIR, "view.js"),
  interaction: process.env.FLOW_V4_INTERACTION_PATH || join(DIR, "interaction.js")
};
const context = vm.createContext({ console, Promise, Object, Array, JSON, Number, String, Math });
for (const name of ["util", "schema", "mapping", "model", "validate", "view", "interaction"]) {
  vm.runInContext(readFileSync(FILES[name], "utf8"), context, { filename: FILES[name] });
}
const Model = context.FlowV4Model;
const Interaction = context.FlowV4Interaction;

const CATALOG = [
  {
    uses: "http.get@1",
    inputSchema: {
      type: "object",
      properties: { url: { type: "string" } },
      required: ["url"]
    },
    outputSchema: {
      type: "object",
      properties: { title: { type: "string" } }
    }
  }
];

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function countOf(text, needle) {
  return String(text === undefined || text === null ? "" : text).split(needle).length - 1;
}

function newState() {
  const doc = new Model.FlowV4Doc();
  doc.setDocPath(["id"], "demo");
  doc.setDocPath(["version"], "1.0.0");
  doc.setDocPath(["contract", "input"], {
    type: "object",
    properties: { url: { type: "string" } },
    required: ["url"]
  });
  const state = new Interaction.FlowV4EditorState(doc, { catalog: CATALOG });
  return state;
}

function connect(state, from, to) {
  state.beginConnect(from, 0, 0);
  assert.equal(state.connectTo(to), true, "connect " + from + " -> " + to);
}

function branchGraph(state) {
  const fetch = state.addNode("task");
  state.doc.setNodeField(fetch.id, "uses", "http.get@1");
  state.doc.setNodePath(fetch.id, ["in"], { url: { $from: "/input/url" } });
  const left = state.addNode("value");
  state.doc.setNodePath(left.id, ["out"], { branch: "left" });
  const right = state.addNode("value");
  state.doc.setNodePath(right.id, ["out"], { branch: "right" });
  const join = state.addNode("value");
  state.doc.setNodePath(join.id, ["out"], { merged: true });
  state.setNodeValue(join.id, ["join"], "join", "any");
  connect(state, fetch.id, left.id);
  connect(state, fetch.id, right.id);
  connect(state, left.id, join.id);
  connect(state, right.id, join.id);
  return { fetch, left, right, join };
}

function run() {
  // ---- 画布快照：编辑器只重建必要的 DOM（拖动/平移不再整块重画） --------
  {
    const state = newState();
    const left = state.addNode("value", 0, 0);
    state.addNode("value", 240, 0);
    assert.equal(
      typeof context.FlowV4View.canvas,
      "function",
      "canvas fast-path export exists"
    );
    assert.equal(
      state.render().canvas,
      context.FlowV4View.canvas(state),
      "canvas fast path matches the full render"
    );
    state.clearSelection();
    let html = state.render();
    assert.equal(
      countOf(html.canvas, "fv4-node-tools"),
      2,
      "every node carries its toolbar so selection is a class toggle, not a re-render"
    );
    assert.ok(!html.canvas.includes("fv4-selected"), "no node is selected yet");
    state.selectNode(left.id);
    html = state.render();
    assert.ok(html.canvas.includes("fv4-node fv4-selected"), "selected node gets the class");
    assert.ok(html.canvas.includes('data-action="duplicate-node"'), "toolbar rendered for the node");
    assert.ok(!html.canvas.includes("fv4-connect-line on"), "connect preview is hidden before dragging");
    state.beginConnect(left.id, 10, 20);
    assert.ok(
      state.render().canvas.includes("fv4-connect-line on"),
      "connect preview is shown with a class during the drag"
    );
    state.cancelConnect();
    assert.ok(
      !state.render().canvas.includes("fv4-connect-line on"),
      "cancelled connect hides the preview line again"
    );
  }

  // ---- 保存令牌：打开时的 revision 必须随文档进入编辑器 ------------------
  {
    const seeded = new Model.FlowV4Doc();
    seeded.setDocPath(["id"], "rev-demo");
    const fromDoc = new Interaction.FlowV4EditorState(seeded, { revision: "rev-1" });
    assert.equal(fromDoc.doc.revision, "rev-1", "an existing FlowV4Doc keeps the opened revision");
    seeded.revision = "stale";
    const cleared = new Interaction.FlowV4EditorState(seeded, {});
    assert.equal(
      cleared.doc.revision,
      null,
      "opening without a revision clears the stale token"
    );
    const fromValue = new Interaction.FlowV4EditorState(
      {
        ir: "flow/2.0",
        id: "rev-demo",
        version: "1.0.0",
        contract: {},
        interface: {},
        graph: { nodes: [], edges: [] }
      },
      { revision: "rev-2" }
    );
    assert.equal(fromValue.doc.revision, "rev-2", "a plain document is seeded with the revision");
  }

  // ---- 验收 1：从空白画出分支+汇合图并试运行 ----------------------------
  {
    const state = newState();
    assert.equal(state.nodes().length, 0);
    const nodes = branchGraph(state);
    assert.equal(state.nodes().length, 4);
    assert.equal(state.edges().length, 4);
    assert.deepEqual(plain(state.validate()), [], "branch graph validates: " + JSON.stringify(plain(state.validate())));
    assert.deepEqual(plain(state.validate()), []);

    // 画布与检查器都从同一状态渲染；映射 UI 有字段选择器。
    state.selectNode(nodes.fetch.id);
    let html = state.render();
    assert.ok(html.canvas.includes('data-node="' + nodes.fetch.id + '"'));
    assert.ok(html.canvas.includes('data-edge="0"'));
    assert.ok(html.inspector.includes("map-mode"), "mapping mode control");
    assert.ok(html.inspector.includes("/input/url"), "field picker offers /input/url");

    // 布局移动不改内容视图（内容哈希的 JS 侧等价断言）。
    const before = state.doc.contentText();
    state.moveNode(nodes.fetch.id, 360, 240);
    assert.equal(state.doc.contentText(), before);
    assert.deepEqual(plain(state.doc.position(nodes.fetch.id)), { x: 360, y: 240 });

    // 试运行：transport 推事件，失败节点被选中；P4 接真实 API。
    const events = [
      { type: "run.started" },
      { type: "node.started", payload: { node: nodes.fetch.id } },
      { type: "node.failed", payload: { node: nodes.fetch.id, error: { class: "boom", detail: "x" } } },
      { type: "run.failed", payload: { error: { class: "boom", detail: "x" } } }
    ];
    let startedWith = null;
    state.startRun({
      start: function (doc, sink) {
        startedWith = doc;
        events.forEach(sink.onEvent);
      }
    });
    assert.equal(startedWith.ir, "flow/2.0");
    assert.equal(state.run.status, "failed");
    assert.equal(state.run.failedNode, nodes.fetch.id);
    assert.deepEqual(plain(state.selection), { kind: "node", id: nodes.fetch.id });
    assert.ok(state.render().run.includes("node.failed"));
    assert.ok(state.render().run.includes(nodes.fetch.id));
  }

  // ---- P3：human/wait/gate 暂停、提交、恢复与取消 ------------------------
  {
    const state = newState();
    const human = state.addNode("human");
    const wait = state.addNode("wait");
    const calls = [];
    state.startRun({
      start: function (doc, sink) {
        sink.onEvent({ type: "run.started" });
        sink.onEvent({
          type: "run.paused",
          payload: {
            reason: "wait_input",
            node: human.id,
            wait_id: human.id + "#1",
            form: { type: "object", required: ["ok"], properties: { ok: { type: "boolean" } } }
          }
        });
      },
      submit: function (waitId, values) {
        calls.push(["submit", waitId, values]);
      },
      approve: function (waitId) {
        calls.push(["approve", waitId]);
      },
      signal: function (waitId, payload) {
        calls.push(["signal", waitId, payload]);
      },
      recover: function (node, action, output) {
        calls.push(["recover", node, action, output]);
      },
      cancel: function () {
        calls.push(["cancel"]);
      }
    });
    assert.equal(state.run.status, "paused");
    assert.equal(state.run.pause.reason, "wait_input");
    const humanHtml = state.render().run;
    assert.ok(humanHtml.includes('data-action="submit-wait"'), "human form submit");
    assert.ok(humanHtml.includes('data-field="ok"'), "human form field");

    // 缺必填与类型不对都不投递。
    assert.equal(state.submitRun({}), false);
    assert.equal(state.submitRun({ ok: "yes" }), false);
    assert.equal(calls.length, 0);
    assert.equal(state.submitRun({ ok: true }), true);
    assert.deepEqual(plain(calls[0]), ["submit", human.id + "#1", { ok: true }]);

    function pause(reason, extra) {
      state.run = {
        status: "paused",
        events: [],
        activeNode: null,
        failedNode: null,
        pause: Object.assign({ reason: reason }, extra || {})
      };
      return state.render().run;
    }

    // gate 批准。
    let html = pause("gate", { node: wait.id, wait_id: wait.id + "#gate" });
    assert.ok(html.includes('data-action="approve-wait"'));
    assert.equal(state.approveRun(), true);
    assert.deepEqual(plain(calls[1]), ["approve", wait.id + "#gate"]);

    // wait 信号；时长等待没有信号输入。
    html = pause("wait", { node: wait.id, wait_id: wait.id + "#1", signal: "go" });
    assert.ok(html.includes("go"));
    assert.equal(state.signalRun({ value: 1 }), true);
    assert.deepEqual(plain(calls[2]), ["signal", wait.id + "#1", { value: 1 }]);
    html = pause("wait", { node: wait.id, wait_id: wait.id + "#2", deadline_ms: 0 });
    assert.ok(!html.includes('data-role="signal-payload"'));
    assert.ok(html.includes("1970-01-01T00:00:00.000Z"));

    // subflow 子 run 的暂停：父面板显示子 run 与令牌，动作仍走父 transport。
    html = pause("wait_input", {
      node: "s",
      wait_id: "r-1.s.1.demo#ask#1",
      child_run: "r-1.s.1.demo",
      child_wait_id: "ask#1",
      form: { type: "object", properties: { ok: { type: "boolean" } } }
    });
    assert.ok(html.includes("子 run"), "child run hint");
    assert.ok(html.includes("r-1.s.1.demo"), "child run id");
    assert.ok(html.includes('data-action="submit-wait"'));

    // interrupted：success 必须带 output；retry/fail 不带。
    html = pause("interrupted", { node: human.id });
    assert.ok(html.includes('data-action="recover-wait"'));
    assert.ok(html.includes('data-role="recover-node"'), "recover picker");
    assert.equal(state.recoverRun(human.id, "success", undefined), false);
    assert.equal(state.recoverRun(human.id, "retry"), true);
    assert.deepEqual(plain(calls[3]), ["recover", human.id, "retry", null]);

    // 未裁决节点从事件流推导；暂停事件没带 node 时也能选。
    state.run.events = [
      { type: "node.started", payload: { node: "a" } },
      { type: "node.started", payload: { node: "b" } },
      { type: "node.succeeded", payload: { node: "a" } }
    ];
    assert.deepEqual(plain(state.pendingNodes()), ["b"]);

    // 表单子集与引擎一致：const / minimum / minItems 也拦。
    const subset = newState();
    const subsetCalls = [];
    subset.startRun({
      start: function () {},
      submit: function (waitId, values) {
        subsetCalls.push(values);
      }
    });
    subset.run = {
      status: "paused",
      events: [],
      activeNode: null,
      failedNode: null,
      pause: {
        reason: "wait_input",
        wait_id: "w",
        form: {
          type: "object",
          properties: {
            n: { type: "integer", minimum: 2 },
            tag: { const: "x" },
            list: { type: "array", minItems: 1 }
          }
        }
      }
    };
    assert.equal(subset.submitRun({ n: 1 }), false);
    assert.equal(subset.submitRun({ n: 2, tag: "x", list: [] }), false);
    assert.equal(subset.submitRun({ n: 2, tag: "y", list: [1] }), false);
    assert.equal(subset.submitRun({ n: 2, tag: "x", list: [1] }), true);

    // 取消。
    assert.equal(state.cancelRun(), true);
    assert.deepEqual(plain(calls[4]), ["cancel"]);

    // 表单字段名进 HTML 前必须转义。
    html = pause("wait_input", {
      wait_id: "w",
      form: { type: "object", properties: { "<img>": { type: "string" } } }
    });
    assert.ok(!html.includes("<img&gt;"), "form field label is escaped");
    assert.ok(html.includes("&lt;img&gt;"));

    // 没有 transport 时给出明确提示，不伪造动作。
    const bare = newState();
    bare.run = {
      status: "paused",
      events: [],
      activeNode: null,
      failedNode: null,
      pause: { reason: "gate", node: "t", wait_id: "t#gate" }
    };
    assert.equal(bare.approveRun(), false);
    assert.ok(bare.message.includes("approve transport"), bare.message);
  }

  // ---- 验收 2：校验错误跳到具体节点 --------------------------------------
  {
    const state = newState();
    const nodes = branchGraph(state);
    state.doc.setNodePath(nodes.fetch.id, ["in"], { url: 42 });
    const issues = state.validate();
    assert.ok(issues.length > 0);
    const issue = issues.filter(function (item) {
      return item.code === "flow.mapping.type";
    })[0];
    assert.ok(issue, "mapping type issue");
    assert.ok(issue.path.endsWith("/in/url"));
    const index = issues.indexOf(issue);
    assert.equal(state.jumpToIssue(index), true);
    assert.deepEqual(plain(state.selection), { kind: "node", id: nodes.fetch.id });
    assert.equal(state.highlightField, "in/url");
    // 问题列表可点击（data-action=issue + index）。
    assert.ok(state.render().issues.includes('data-action="issue"'));
  }

  // ---- 后端校验为准：同一份内容用后端 issues，改动后回退本地 ------------
  {
    const state = newState();
    const nodes = branchGraph(state);
    state.doc.setNodePath(nodes.fetch.id, ["in"], { url: 42 });
    assert.ok(state.validate().length > 0, "local validation reports the bad field");
    state.setRemoteIssues([]);
    assert.deepEqual(plain(state.issues), [], "backend valid clears local false positives");
    state.doc.setNodePath(nodes.fetch.id, ["in"], { url: 43 });
    assert.ok(state.validate().length > 0, "edited doc falls back to local validation");
    state.setRemoteIssues([{ path: "/graph/nodes/x", code: "flow.remote", detail: "x" }]);
    assert.deepEqual(plain(state.issues), [
      { path: "/graph/nodes/x", code: "flow.remote", detail: "x" }
    ], "backend issues replace local ones");
    // #873：后端不可达时保留本地结果，并在问题面板注明「离线：本地规则」；
    // 不把本地 issue 伪造成后端结论。
    state.setValidationOffline();
    assert.equal(state.validationSource, "offline");
    assert.deepEqual(
      plain(state.issues).map(function (item) { return item.code; }),
      ["flow.mapping.type"],
      "offline falls back to local rules"
    );
    assert.ok(
      state.render().issues.includes("离线：本地规则"),
      "offline hint is shown above the issue list"
    );
  }

  // ---- 映射指针不把 out 里的算子键当字段 --------------------------------
  {
    const state = newState();
    const sum = state.addNode("value");
    state.doc.setNodeField(sum.id, "out", { $reduce: [] });
    const total = state.addNode("value");
    state.beginConnect(sum.id, 0, 0);
    state.connectTo(total.id);
    state.openMapDialog(total.id, "out");
    const dialog = state.render().mapDialog;
    assert.ok(dialog.includes("/nodes/" + sum.id + "/out"), "operator out still offers the whole value");
    assert.ok(!dialog.includes("$reduce"), "operator key is not listed as an output field");
    state.closeMapDialog();
    state.openMapDialog(sum.id, "out");
    assert.ok(!state.render().mapDialog.includes('data-key="$reduce"'), "operator key is not a target field");
  }

  // ---- 验收 3：布局持久化 / 嵌套 body ------------------------------------
  {
    const state = newState();
    const region = state.addNode("region");
    assert.equal(state.enterGraph(region.id), true);
    const inner = state.addNode("value");
    assert.equal(state.nodes().length, 1);
    assert.ok(state.render().canvas.includes("根图"));
    assert.ok(state.render().canvas.includes('data-action="show-catalog"'), "empty canvas add entry");
    assert.ok(state.render().canvas.includes("从节点列表添加节点"), "empty canvas hint");
    assert.ok(state.render().canvas.includes(region.id));
    state.leaveGraph(0);
    assert.equal(state.nodes().length, 1, "back to root");
    assert.equal(state.doc.node(inner.id).id, inner.id);
    assert.equal(state.doc.graphAt([region.id]).nodes.length, 1);
  }

  // ---- 默认位置不落盘；「整理」按 DAG 分层 ------------------------------
  {
    const state = newState();
    const nodes = branchGraph(state);
    // 模拟 aggregate：只有个别节点有 layout，其余走默认位置。
    state.doc.setDocPath(["layout"], null);
    assert.deepEqual(plain(state.nodePosition(nodes.fetch.id)), { x: 40, y: 40 });
    assert.equal(state.doc.position(nodes.fetch.id), null, "default position is not persisted");
    assert.ok(
      state.render().canvas.includes('data-action="arrange-graph"'),
      "canvas has the arrange button"
    );

    state.arrangeGraph();
    const fetch = plain(state.nodePosition(nodes.fetch.id));
    const left = plain(state.nodePosition(nodes.left.id));
    const right = plain(state.nodePosition(nodes.right.id));
    const join = plain(state.nodePosition(nodes.join.id));
    assert.ok(fetch.x < left.x, "dependency is left of its branches");
    assert.equal(left.x, right.x, "parallel branches share a column");
    assert.notEqual(left.y, right.y, "parallel branches do not overlap");
    assert.ok(join.x > left.x, "join is after both branches");
    assert.equal(join.y, fetch.y, "single-node layers are vertically centred");
    assert.ok(state.render().canvas.includes('data-action="center-graph"'), "canvas has 定位");
    assert.ok(state.render().canvas.includes('data-action="reload-flow"'), "canvas has 刷新");

    // 长链按视口宽度换行，不拉成一条屏幕外的直线。
    const chain = newState();
    let previous = null;
    for (let index = 0; index < 9; index += 1) {
      const node = chain.addNode("value");
      if (previous) {
        chain.beginConnect(previous, 0, 0);
        chain.connectTo(node.id);
      }
      previous = node.id;
    }
    chain.arrangeGraph({ width: 900, height: 600 });
    const chainPositions = chain.nodes().map(function (node) {
      return plain(chain.nodePosition(node.id));
    });
    assert.ok(
      new Set(chainPositions.map(function (position) { return position.y; })).size > 1,
      "a long chain wraps to multiple rows"
    );
    assert.ok(
      Math.max.apply(null, chainPositions.map(function (position) { return position.x; })) <= 40 + 2 * 260,
      "arranged columns fit the viewport width"
    );
    chain.fitViewport(900, 600);
    const viewport = chain.viewport;
    chainPositions.forEach(function (position) {
      const screenX = position.x * viewport.zoom + viewport.x;
      const screenY = position.y * viewport.zoom + viewport.y;
      assert.ok(screenX >= 0 && screenX <= 900, "fitted node x inside viewport");
      assert.ok(screenY >= 0 && screenY <= 600, "fitted node y inside viewport");
    });
  }

  // ---- 8 种节点表单 / wait / 表达式模式 / 输出字段选择 --------------------
  {
    const kinds = ["task", "value", "region", "subflow", "recursion", "human", "wait", "opaque"];
    kinds.forEach(function (kind) {
      const state = newState();
      const node = state.addNode(kind);
      state.selectNode(node.id);
      const html = state.render();
      assert.ok(html.inspector.includes("fv4-field"), kind + " 属性表单");
      assert.ok(html.inspector.includes('data-action="set-node-id"'), kind + " id 可编辑");
      if (kind === "region") {
        assert.ok(html.inspector.includes("并发数"), "region parallel field");
      }
      if (kind === "wait") {
        assert.ok(html.inspector.includes('data-action="set-wait-kind"'), "wait kind select");
        assert.equal(state.setNodeValue(node.id, ["for"], "json", { signal: "go" }), true);
        assert.deepEqual(plain(state.doc.node(node.id)["for"]), { signal: "go" });
      }
    });

    // 人工节点的表单 schema 用结构化表单，不再是一整块 JSON textarea。
    {
      const humanState = newState();
      const human = humanState.addNode("human");
      humanState.selectNode(human.id);
      const empty = humanState.render().inspector;
      assert.ok(empty.includes('data-action="human-schema-add"'), "human schema add field");
      assert.ok(
        !empty.includes('data-path="[&quot;form&quot;'),
        "human schema is not a raw JSON textarea"
      );
      humanState.updateHumanSchema(human.id, function (schema) {
        schema.properties.approved = { type: "boolean", title: "审批" };
        schema.required.push("approved");
        schema.additionalProperties = true;
      });
      const html = humanState.render().inspector;
      for (const needle of [
        'data-action="human-schema-key"',
        'data-action="human-schema-type"',
        'data-action="human-schema-title"',
        'data-action="human-schema-required"',
        'data-action="human-schema-remove"',
        'data-action="human-schema-additional"',
      ]) {
        assert.ok(html.includes(needle), "human schema form has " + needle);
      }
      assert.ok(html.includes('value="approved"'), "human schema field name");
      assert.ok(html.includes("checked"), "required/additional checked");
      assert.deepEqual(
        plain(humanState.doc.node(human.id).form.schema.required),
        ["approved"]
      );
    }

    // human out 的 /reply 与 recursion body 的 /frame/input 作用域。
    {
      const humanState = newState();
      const human = humanState.addNode("human");
      humanState.doc.setNodePath(human.id, ["form", "schema"], {
        type: "object",
        properties: { approved: { type: "boolean" } }
      });
      humanState.doc.setNodePath(human.id, ["out"], {
        approved: { $from: "/reply/approved" }
      });
      humanState.selectNode(human.id);
      assert.ok(
        humanState.render().inspector.includes("/reply/approved"),
        "human out offers reply pointer"
      );

      const recState = newState();
      const rec = recState.addNode("recursion");
      recState.doc.setNodePath(rec.id, ["in"], { n: 0 });
      recState.doc.setNodePath(rec.id, ["next"], { n: 0 });
      assert.equal(recState.enterGraph(rec.id), true, "enter recursion body");
      const inner = recState.addNode("value");
      recState.doc.setNodePath(inner.id, ["out"], { x: { $from: "/frame/input/n" } });
      recState.selectNode(inner.id);
      assert.ok(
        recState.render().inspector.includes("/frame/input/n"),
        "recursion body offers frame pointer"
      );
    }

    const state = newState();
    const nodes = branchGraph(state);
    // 表达式模式：从字段切过去要变成操作数，并保持 expression 模式。
    state.setMappingMode(nodes.fetch.id, "in", "url", "expression");
    const expression = state.doc.node(nodes.fetch.id).in.url;
    assert.ok(expression.$if, "expression template is an operator");
    state.selectNode(nodes.fetch.id);
    assert.ok(state.render().inspector.includes('data-mode="expression"'), "expression textarea");
    // 输出字段选择器展开 catalog 子字段。
    state.doc.setNodePath(nodes.fetch.id, ["out"], { title: { $from: "/reply/title" } });
    state.selectNode(nodes.fetch.id);
    const outHtml = state.render().inspector;
    assert.ok(outHtml.includes("/reply/title"), "reply child pointer offered");
    assert.ok(
      !outHtml.includes("/nodes/" + nodes.left.id + "/out/branch"),
      "downstream output hidden"
    );
    state.selectNode(nodes.left.id);
    state.openMapDialog(nodes.left.id, "out");
    assert.ok(
      state.render().mapDialog.includes("/nodes/" + nodes.fetch.id + "/out"),
      "ancestor output offered"
    );
    state.closeMapDialog();

    // 平行边：同一对节点允许不同 on，但同 on 拒绝。
    state.selectEdge(0);
    state.setEdgeField(0, "on", "string", "failure");
    state.beginConnect(nodes.fetch.id, 10, 20);
    assert.equal(state.connect.x1, 10);
    assert.equal(state.connect.y1, 20);
    assert.equal(state.connectTo(nodes.left.id), true);
    assert.equal(state.edges().length, 5);
    state.beginConnect(nodes.fetch.id, 0, 0);
    assert.equal(state.connectTo(nodes.left.id), false, "same on duplicate rejected");

    // port 清空删除字段，而不是写空字符串。
    state.selectEdge(0);
    state.setEdgeField(0, "port", "string", "body");
    state.setEdgeField(0, "port", "string", "");
    assert.equal(state.edges()[0].port, undefined);

    // 没有 transport 时明确失败；stop 会转给 transport。
    const noTransport = newState();
    assert.equal(noTransport.startRun(null), false);
    assert.ok(noTransport.message.includes("P4"));
    let stopped = false;
    const runState = newState();
    assert.equal(
      runState.startRun({
        start: function () {},
        stop: function () {
          stopped = true;
        }
      }),
      true
    );
    runState.stopRun();
    assert.equal(stopped, true);
  }

  // ---- 边属性 / 映射编辑 / 非法组合 --------------------------------------
  {
    const state = newState();
    const nodes = branchGraph(state);
    state.doc.setNodeField(nodes.left.id, "join", "all");
    state.selectEdge(0);
    assert.ok(state.render().inspector.includes('data-action="edge-when"'), "edge when editor");
    // #867：when 只要 textarea，不再有上面的「（不设置）/引用」下拉框。
    assert.ok(
      !state.render().inspector.includes("edge-when-field"),
      "edge when must not offer a pointer dropdown"
    );
    assert.ok(
      !state.render().inspector.includes('value="/input"'),
      "edge when must not offer non-upstream input"
    );
    state.setEdgeField(0, "on", "string", "failure");
    const joinIssues = state.validate().filter(function (issue) {
      return issue.code === "flow.join.edge";
    });
    assert.ok(joinIssues.length > 0, "join=all cannot take failure edge");
    state.setEdgeMapping(0, "when", { $exists: "/input/url" });
    assert.deepEqual(plain(state.edges()[0].when), { $exists: "/input/url" });
    assert.equal(state.edges()[0].on, "failure");

    // 映射编辑：模式切换 / 取值 / 默认值 / 增删键。
    state.selectNode(nodes.fetch.id);
    assert.equal(state.setMappingMode(nodes.fetch.id, "in", "url", "default"), true);
    assert.deepEqual(plain(state.doc.node(nodes.fetch.id).in.url), { $default: [{ $from: "/input/url" }, ""] });
    state.selectNode(nodes.fetch.id);
    assert.ok(state.render().inspector.includes('data-action="map-fallback"'), "default mode UI");
    state.setMappingValue(nodes.fetch.id, "in", "url", "x");
    state.setMappingFallback(nodes.fetch.id, "in", "url", "fallback");
    assert.deepEqual(plain(state.doc.node(nodes.fetch.id).in.url), { $default: ["x", "fallback"] });
    assert.equal(state.addMappingKey(nodes.fetch.id, "in", "extra"), true);
    assert.ok(state.doc.node(nodes.fetch.id).in.extra);
    assert.equal(state.removeMappingKey(nodes.fetch.id, "in", "extra"), true);
    assert.equal(state.doc.node(nodes.fetch.id).in.extra, undefined);

    // 删除节点会清掉它所在的边与选中。
    state.selectNode(nodes.left.id);
    assert.equal(state.removeSelection(), true);
    assert.equal(state.doc.node(nodes.left.id), null);
    assert.equal(state.edges().length, 2);
  }

  // ---- HTML 转义 ---------------------------------------------------------
  {
    const state = newState();
    const node = state.addNode("value", 0, 0);
    node.id = 'x"><script>alert(1)</script>';
    const html = state.render();
    assert.ok(!html.canvas.includes("<script>"), "node id must be escaped");
    assert.ok(html.canvas.includes("&lt;script&gt;"));
  }

  // ---- 视口 --------------------------------------------------------------
  {
    const state = newState();
    state.zoomAt(100, { x: 0, y: 0 });
    assert.equal(state.viewport.zoom, 2);
    state.zoomAt(0.01, { x: 0, y: 0 });
    assert.equal(state.viewport.zoom, 0.4);
    state.viewport = { x: 0, y: 0, zoom: 1 };
    state.panBy(10, -5);
    assert.deepEqual(plain({ x: state.viewport.x, y: state.viewport.y }), { x: 10, y: -5 });
  }

  // ---- 文档接口 ----------------------------------------------------------
  {
    const state = newState();
    state.clearSelection();
    const html = state.render().inspector;
    assert.ok(html.includes("入口能力"), "interface capability field");
    assert.ok(html.includes("触发器"), "interface triggers field");
    assert.ok(html.includes("添加触发器"), "trigger add button");
    assert.ok(html.includes("常量 const（JSON 对象）"), "global const field");
    assert.ok(html.includes("部署参数 contract.params（JSON 对象）"), "global params field");
    assert.ok(html.includes("最大节点数 max_nodes"), "limits max_nodes field");
    assert.ok(html.includes("最大深度 max_depth"), "limits max_depth field");
    assert.equal(state.setDocValue(["contract", "limits", "max_nodes"], "integer", "128"), true);
    assert.equal(plain(state.doc.doc.contract.limits.max_nodes), 128);
    assert.equal(state.setDocValue(["contract", "limits", "max_nodes"], "integer", ""), true);
    assert.equal(state.doc.doc.contract.limits.max_nodes, undefined);
    assert.ok(html.includes("效果 effect"), "contract effect field");
    assert.ok(html.includes("运行要求"), "contract requirements section");
    assert.ok(html.includes("事件入口"), "contract event ingress field");
    state.doc.setDocPath(["interface", "capability", "name"], "run");
    assert.equal(plain(state.doc.doc.interface.capability.name), "run");
    state.addTrigger();
    assert.equal(state.doc.doc.interface.triggers.length, 1);
    state.doc.setDocPath(["interface", "triggers", "0", "id"], "daily");
    assert.equal(state.doc.doc.interface.triggers[0].id, "daily");
    const triggerHtml = state.render().inspector;
    assert.ok(triggerHtml.includes('<option value="interval"'), "trigger kind select");
    assert.ok(triggerHtml.includes('<option value="schedule"'), "schedule is a trigger kind");
    assert.ok(!triggerHtml.includes('<option value="cron"'), "cron is not offered as a kind");
    assert.ok(triggerHtml.includes("间隔秒数"), "interval trigger field");
    state.doc.setDocPath(["interface", "triggers", "0", "kind"], "cron");
    const legacyHtml = state.render().inspector;
    assert.ok(legacyHtml.includes("cron（不支持）"), "legacy cron is marked unsupported");
    assert.ok(legacyHtml.includes("cron 表达式"), "legacy cron shows schedule fields");
    state.doc.setDocPath(["interface", "triggers", "0", "kind"], "schedule");
    assert.ok(state.render().inspector.includes("cron 表达式"), "schedule trigger field");
    state.removeTrigger(0);
    assert.equal(state.doc.doc.interface.triggers.length, 0);
    assert.equal(state.setDocValue(["contract", "effect"], "string", "write"), true);
    assert.equal(state.doc.doc.contract.effect, "write");
    state.doc.setDocPath(["const"], { apiBase: "https://example.test" });
    assert.equal(plain(state.doc.doc.const.apiBase), "https://example.test");
  }

  // ---- 属性面板表单/代码双模式 ------------------------------------------
  {
    const state = newState();
    state.clearSelection();
    assert.ok(
      state.render().inspector.includes('onclick="FlowV4EditorToggleCode()"'),
      "code mode toggle"
    );
    state.toggleCode();
    assert.ok(
      state.render().inspector.includes("fv4-code-editor"),
      "code editor renders"
    );
    assert.ok(state.codeJSON().includes('"ir": "flow/2.0"'), "document code");
    const parsed = JSON.parse(state.codeJSON());
    parsed.version = "9.9.9";
    assert.equal(state.applyCode(JSON.stringify(parsed)), true);
    assert.equal(state.doc.doc.version, "9.9.9");
    state.toggleCode();
    assert.ok(state.render().inspector.includes('value="9.9.9"'), "form sees code edit");

    const nodeState = newState();
    const node = nodeState.addNode("value");
    nodeState.selectNode(node.id);
    nodeState.toggleCode();
    assert.ok(nodeState.codeJSON().includes('"kind": "value"'), "node code");
    const nodeCode = JSON.parse(nodeState.codeJSON());
    nodeCode.join = "any";
    assert.equal(nodeState.applyCode(JSON.stringify(nodeCode)), true);
    nodeState.toggleCode();
    assert.equal(nodeState.doc.node(node.id).join, "any");
    assert.ok(nodeState.render().inspector.includes('data-path="[&quot;join&quot;]"'), "node form back");
  }

  // ---- 问题定位 ----------------------------------------------------------
  {
    const state = newState();
    state.issues = [{ code: "definition", path: "", detail: "invalid definition: missing field schema" }];
    state.clearSelection();
    assert.equal(state.jumpToIssue(0), true);
    assert.equal(state.selection, null, "doc issue keeps selection clear");
    const html = state.render().inspector;
    assert.ok(html.includes("fv4-issue-banner"), "doc issue banner");
    assert.ok(html.includes("missing field"), "doc issue detail");
    assert.ok(html.includes("fv4-doc-flagged"), "doc title flagged");

    const nodeState = newState();
    const node = nodeState.addNode("value");
    nodeState.issues = [
      { code: "flow.test", path: "/graph/nodes/" + node.id + "/join", detail: "bad join" }
    ];
    assert.equal(nodeState.jumpToIssue(0), true);
    assert.equal(nodeState.selection.id, node.id, "issue selects node");
    assert.ok(nodeState.render().inspector.includes("fv4-flagged"), "node field flagged");
    assert.ok(nodeState.render().canvas.includes("fv4-has-issue"), "node issue class");
    nodeState.issues = [];
    nodeState.highlightField = "join";
    nodeState.validate();
    assert.equal(nodeState.highlightField, "", "highlight clears after pass");
    assert.ok(!nodeState.render().inspector.includes("fv4-flagged"), "node field restored");
  }

  // ---- 左侧目录：节点 / 能力 / MCP 页签，分组默认折叠 ---------------------
  {
    const state = newState();
    let html = state.render();
    assert.ok(html.catalog.includes('data-kind="node"'), "node chip");
    assert.ok(html.catalog.includes('data-kind="capability"'), "capability chip");
    assert.ok(html.catalog.includes('data-kind="flow"'), "flow chip");
    assert.ok(html.catalog.includes('data-kind="mcp"'), "mcp chip");
    assert.ok(
      html.catalog.includes('fv4-chip on" data-action="set-kind" data-kind="node"'),
      "node chip is selected by default"
    );
    state.setKind("capability");
    html = state.render();
    assert.ok(!html.catalog.includes(">全部<"), "all chip removed");
    assert.ok(html.catalog.includes('aria-expanded="false"'), "groups start collapsed");
    assert.ok(!html.catalog.includes('data-uses="http.get@1"'), "collapsed group hides rows");
    state.toggleGroup("临时组");
    state.toggleGroup("能力");
    assert.equal(state.leftGroups["临时组"], undefined, "only one group expanded");
    assert.equal(state.leftGroups["能力"], true, "new group expanded");
    assert.ok(state.render().catalog.includes('data-uses="http.get@1"'), "expanded group shows uses");
    assert.ok(state.render().catalog.includes('data-action="add-row"'), "explicit add button");
    assert.ok(!state.render().catalog.includes('data-action="add-node"'), "row click no longer adds");
    state.setFlows([{ id: "child", desc: "子流示例", state: "running" }]);
    state.setKind("flow");
    assert.ok(
      state.render().catalog.includes('data-add-subflow="child"'),
      "defined flows are listed for subflow"
    );
    assert.ok(
      state.render().catalog.includes('data-row="flow"') &&
        state.render().catalog.includes('draggable="true"'),
      "flow rows are draggable"
    );
    assert.ok(!state.render().catalog.includes("running"), "flow rows hide runtime state");
    state.selectRow("flow", "child");
    assert.ok(state.render().catalog.includes("fv4-row-selected"), "flow row selects");
    const blankSubflow = state.addNode("subflow");
    state.selectNode(blankSubflow.id);
    assert.ok(
      state.render().inspector.includes("（选择子流）"),
      "subflow flow is a select"
    );
    assert.ok(
      !state.render().inspector.includes('data-action="enter-subflow"'),
      "blank subflow has no expand"
    );
    const subflowNode = state.addSubflowNode("child");
    assert.equal(subflowNode.kind, "subflow");
    assert.equal(subflowNode.flow, "child");
    state.setKind("capability");
    state.selectRow("capability", "http.get@1");
    assert.ok(state.render().catalog.includes("fv4-row-selected"), "row click selects only");
    state.setQuery("zzz");
    assert.ok(!state.render().catalog.includes("http.get@1"), "search hides non-matches");
    state.setQuery("");
    state.setKind("node");
    assert.ok(!state.render().catalog.includes("http.get@1"), "node chip hides capabilities");
    assert.ok(state.render().catalog.includes('data-kind="value"'), "node chip lists kinds");
    assert.ok(state.render().catalog.includes("占位"), "opaque row is marked placeholder");
    assert.ok(state.render().catalog.includes('data-row="node"'), "node rows selectable");
    state.setKind("capability");
    assert.ok(!state.render().catalog.includes('data-kind="value"'), "capability chip hides kinds");
    const node = state.addFromRow({ uses: "http.get@1" });
    assert.equal(node.kind, "task");
    assert.equal(node.uses, "http.get@1");
    assert.equal(state.selection.kind, "node");
  }

  // ---- 选中操作条 / 复制节点 / 删除连线 / 子流展开 ------------------------
  {
    const state = newState();
    const left = state.addNode("value", 0, 0);
    const right = state.addNode("value", 240, 0);
    connect(state, left.id, right.id);
    state.selectNode(right.id);
    let html = state.render();
    assert.ok(html.inspector.includes("复制节点"), "node inspector has duplicate");
    assert.ok(html.inspector.includes("删除节点"), "node inspector has delete");
    assert.ok(html.canvas.includes("fv4-node-tools"), "node tools on the canvas");
    assert.ok(html.canvas.includes('data-action="duplicate-node"'), "canvas copy button");
    assert.ok(html.canvas.includes('data-action="delete-selection"'), "canvas delete button");
    const before = state.nodes().length;
    const copy = state.duplicateSelection();
    assert.ok(copy, "duplicate returns the new node");
    assert.equal(state.nodes().length, before + 1);
    assert.notEqual(copy.id, right.id);
    state.selectEdge(0);
    html = state.render();
    assert.ok(html.inspector.includes("删除连线"), "edge inspector has delete");
    assert.ok(html.canvas.includes("fv4-edge-hit"), "edge has a wide hit area");
    assert.ok(html.canvas.includes('data-action="delete-edge"'), "edge middle delete button");
    state.removeEdge(0);
    assert.equal(state.edges().length, 0, "edge deleted");
    assert.ok(state.render().canvas.includes("fv4-port-hit"), "port hit areas");

    const rec = state.addNode("recursion");
    state.beginConnect(rec.id, 0, 0);
    assert.equal(state.connectTo(rec.id), true, "recursion self loop allowed");
    assert.ok(state.render().canvas.includes('data-self="1"'), "self loop renders");
    const val = state.addNode("value");
    state.beginConnect(val.id, 0, 0);
    assert.equal(state.connectTo(val.id), false, "non-recursion self loop rejected");

    const subflow = state.addNode("subflow");
    state.doc.setNodeField(subflow.id, "flow", "child");
    state.selectNode(subflow.id);
    assert.ok(state.render().inspector.includes("展开子流"), "subflow inspector enters the child");
    assert.ok(state.render().canvas.includes('data-action="enter-subflow"'), "subflow canvas tool");
    const parentId = state.doc.doc.id;
    const parentDirty = state.doc.dirty;
    state.doc.revision = "parent-rev";
    state.enterSubflowDoc("child", {
      ir: "flow/2.0",
      id: "child",
      version: "1.0.0",
      layout: null,
      contract: {},
      interface: {},
      graph: { nodes: [{ id: "inner", kind: "value" }], edges: [] }
    }, "child-rev");
    assert.equal(state.doc.doc.id, "child", "active doc switched to the subflow");
    assert.equal(state.doc.revision, "child-rev", "the subflow keeps its own revision");
    assert.equal(state.nodes().length, 1);
    assert.equal(state.doc.dirty, false, "the subflow doc starts clean");
    assert.ok(
      !state.validate().some(function (item) { return item.code === "editor.layout"; }),
      "layout:null is not an editor.layout error"
    );
    assert.ok(state.render().canvas.includes('data-node="inner"'), "child graph is editable");
    assert.ok(state.render().canvas.includes("子流 child"), "breadcrumb shows the subflow");
    assert.ok(state.render().canvas.includes('data-action="back"'), "back entry while nested");
    assert.ok(state.render().canvas.includes("← 返回"), "back entry label");
    state.addNode("value");
    assert.equal(state.nodes().length, 2);
    assert.equal(state.leaveSubflow(), true);
    assert.equal(state.doc.doc.id, parentId, "parent doc restored");
    assert.equal(state.doc.revision, "parent-rev", "parent revision restored with the parent doc");
    assert.equal(state.doc.dirty, parentDirty, "entering/leaving does not dirty the parent");
    assert.ok(!state.render().canvas.includes('data-action="back"'), "no back entry at root");
  }

  // ---- 映射只列已连上游；单行映射 + 图标 --------------------------------
  {
    const state = newState();
    const src = state.addNode("value");
    state.doc.setNodePath(src.id, ["out"], { v: 1 });
    const other = state.addNode("value");
    state.doc.setNodePath(other.id, ["out"], { v: 2 });
    const node = state.addNode("task");
    state.doc.setNodeField(node.id, "uses", "http.get@1");
    connect(state, src.id, node.id);
    state.selectNode(node.id);
    state.openMapDialog(node.id, "in");
    const dialog = state.render().mapDialog;
    assert.ok(dialog.includes("/nodes/" + src.id + "/out"), "ancestor output listed");
    assert.ok(!dialog.includes("/nodes/" + other.id + "/out"), "unconnected node hidden");
    assert.ok(!dialog.includes('data-pointer="/input"'), "connected node hides input params");
    state.closeMapDialog();
    const loose = state.addNode("task");
    state.doc.setNodeField(loose.id, "uses", "http.get@1");
    state.openMapDialog(loose.id, "in");
    assert.ok(
      state.render().mapDialog.includes('data-pointer="/input"'),
      "unconnected node keeps input params"
    );
    state.closeMapDialog();
    state.selectNode(node.id);
    state.doc.setNodePath(node.id, ["in", "url"], { $from: "/input" });
    const html = state.render().inspector;
    assert.ok(html.includes("fv4-map-slot"), "mapping value slot");
    assert.ok(html.includes("fv4-icon-btn"), "icon buttons");
    assert.ok(html.includes("fv4-label-icon"), "mapping label icon");
    assert.ok(html.includes("fv4-field-complex"), "complex field wraps");
    assert.ok(html.includes('title="可视化映射"'), "mapping icon tooltip");
    assert.ok(!html.includes("fv4-map-visual"), "no text visual button");
    assert.ok(html.includes('data-action="open-map-dialog"'), "reference icon");
    assert.ok(html.includes('data-action="map-remove"'), "delete icon");
    assert.ok(html.includes('data-action="map-add"'), "add icon");
  }

  // ---- MCP 目录 -----------------------------------------------------------
  {
    const state = newState();
    state.setCatalog(
      CATALOG.concat([{ service: "mcp", capability: "call", major: 2, desc: "MCP call" }])
    );
    state.setMcpServers([{ name: "shell" }]);
    state.setKind("mcp");
    assert.ok(!state.render().catalog.includes('data-row="mcp"'), "no tools before open");
    state.setMcpTools("shell", [{ name: "run", description: "run a command" }]);
    state.toggleMcpServer("shell");
    const html = state.render().catalog;
    assert.ok(html.includes('data-row="mcp"'), "mcp tool row");
    assert.ok(html.includes('data-add-mcp="1"'), "mcp add button");
    assert.ok(html.includes("shell") && html.includes("run"));
    assert.ok(!html.includes('data-uses="mcp.call@2"'), "mcp.call is not duplicated in capabilities");
    state.setKind("capability");
    assert.ok(!state.render().catalog.includes('data-row="mcp"'), "mcp section only under its tab");
    const node = state.addMcpTool("shell", "run");
    assert.equal(node.uses, "mcp.call@2");
    assert.deepEqual(plain(node.in), { server: "shell", tool: "run", arguments: {} });
  }

  // ---- 表单字段与下拉选项（ED-2/ED-3） ----------------------------------
  {
    const state = newState();
    const cases = {
      task: ["能力需求", "输入映射", "调用策略"],
      value: ["输出映射"],
      region: ["模式", "下一轮输入", "循环条件"],
      subflow: ["子流 id", "调用策略", "超时（秒）"],
      recursion: ["首轮状态", "最大深度（recurse）", "总调用上限", "合并结果"],
      human: ["表单", "超时处理"],
      wait: ["等待"],
      opaque: ["来源", "格式"]
    };
    for (const [kind, labels] of Object.entries(cases)) {
      const node = state.addNode(kind);
      state.selectNode(node.id);
      const html = state.render().inspector;
      for (const label of labels) {
        assert.ok(html.includes(label), kind + " form has " + label);
      }
      assert.ok((html.match(/<select/g) || []).length > 0, kind + " has a select");
      assert.ok(!/<select[^>]*><\/select>/.test(html), kind + " has no empty select");
    }
    const task = state.addNode("task");
    state.selectNode(task.id);
    const usesHtml = state.render().inspector;
    assert.ok(usesHtml.includes('data-type="string"'), "uses is a select");
    assert.ok(usesHtml.includes("http.get@1"), "uses options come from the catalog");
    state.doc.setNodePath(task.id, ["in", "url"], { $from: "/input" });
    const mapHtml = state.render().inspector;
    assert.ok(!mapHtml.includes("fv4-map-chip"), "field chips removed");
    assert.ok(
      mapHtml.includes('data-action="open-map-dialog"'),
      "reference entry remains"
    );
    assert.ok(mapHtml.includes('data-map-target="1"'), "mapping row is a drop target");
    state.doc.setNodePath(task.id, ["in", "note"], "hello");
    assert.ok(
      state.render().inspector.includes('data-mode="constant"'),
      "constant is a plain input"
    );

    const left = state.addNode("value");
    const right = state.addNode("value");
    state.beginConnect(left.id, 0, 0);
    state.connectTo(right.id);
    state.selectEdge(0);
    const edgeHtml = state.render().inspector;
    for (const option of ["success", "failure", "skipped", "settled"]) {
      assert.ok(edgeHtml.includes(">" + option + "<"), "edge on option " + option);
    }
  }

  // ---- 表达式参考 / 提示 / 插入算子 --------------------------------------
  {
    const ops = context.FlowV4Schema.EXPRESSIONS;
    assert.ok(ops.length >= 15, "expression reference is complete");
    for (const op of [
      "$from",
      "$exists",
      "$len",
      "$if",
      "$default",
      "$eq",
      "$and",
      "$add",
      "$map",
      "$filter",
      "$reduce",
      "$flatten",
      "$join",
      "$concat"
    ]) {
      assert.ok(
        ops.some((item) => item.op === op),
        "expression reference has " + op
      );
    }
    for (const item of ops) {
      assert.ok(item.op && item.label && item.detail && item.example, "reference row is full");
    }
    const state = newState();
    const node = state.addNode("task");
    state.selectNode(node.id);
    state.doc.setNodePath(node.id, ["in", "y"], { $eq: [1, 1] });
    const html = state.render().inspector;
    assert.ok(html.includes('data-action="open-expr-dialog"'), "expression view button");
    assert.ok(
      !/textarea[^>]*data-mode="expression"/.test(html),
      "expression row is a single-line input"
    );
    assert.ok(html.includes('data-mode="expression"'), "expression input mode");
    state.openExprDialog(node.id, "in", "y");
    const exprDialog = state.render().exprDialog;
    assert.ok(exprDialog.includes('data-action="insert-expr"'), "insert-operator select");
    assert.ok(exprDialog.includes('data-role="expr-text"'), "expr dialog textarea");
    assert.equal(state.saveExprDialog("{bad"), false, "broken JSON is rejected");
    assert.ok(state.exprDialog && state.exprDialog.error.includes("JSON"), "dialog error");
    assert.equal(state.saveExprDialog('{"$eq": [1, 2]}'), true, "dialog saves JSON");
    assert.deepEqual(plain(state.doc.node(node.id).in.y), { $eq: [1, 2] });
    state.doc.setNodePath(node.id, ["in"], null);
    state.selectNode(node.id);
    const nullHtml = state.render().inspector;
    assert.ok(!nullHtml.includes("映射不是对象"), "null mapping is not an error");
    assert.ok(nullHtml.includes("字段名"), "empty mapping still offers a new key");
    assert.ok(html.includes("placeholder="), "expression placeholder");
    const left = state.addNode("value");
    const right = state.addNode("value");
    state.beginConnect(left.id, 0, 0);
    state.connectTo(right.id);
    state.selectEdge(0);
    assert.ok(
      state.render().inspector.includes('data-action="insert-expr"'),
      "edge when has insert-operator select"
    );
    // #876：导入的定义里 on/when/port 可能是 JSON null；渲染按未设置，不许出现
    // 字面量 null，清空（含输入 null）也只是删字段。
    state.doc.edges()[0].when = null;
    assert.ok(
      !/>null</.test(state.render().inspector),
      "a null when must not render the literal null"
    );
    assert.equal(state.setEdgeMapping(0, "when", null), true, "null clears the when field");
    assert.equal("when" in state.doc.edges()[0], false, "clearing removes when");
    assert.equal(
      state.applyCode(JSON.stringify({ from: left.id, to: right.id, when: null, port: null })),
      true,
      "edge code accepts JSON null"
    );
    assert.equal("when" in state.doc.edges()[0], false, "code-mode null is normalized");
    assert.equal("port" in state.doc.edges()[0], false, "code-mode null port is normalized");
    // #871：节点检查器顶部能改 id。
    const idState = newState();
    const idNode = idState.addNode("task");
    idState.selectNode(idNode.id);
    assert.ok(
      idState.render().inspector.includes('data-action="set-node-id"'),
      "node inspector offers an editable id"
    );
    // #875：被拒的 id 把字段标红，成功后清除。
    assert.equal(idState.renameNode(idNode.id, "bad/id"), false, "invalid id is rejected");
    assert.ok(idState.error, "rejected id reports an error");
    assert.ok(
      idState.render().inspector.includes('class="fv4-field fv4-flagged"'),
      "rejected id flags the field"
    );
    assert.equal(idState.renameNode(idNode.id, "renamed"), true, "valid id renames the node");
    assert.ok(
      !idState.render().inspector.includes("fv4-flagged"),
      "a successful rename clears the flag"
    );
  }

  // ---- 整个 out 是表达式 / field 手填任意指针 --------------------------
  {
    const state = newState();
    const node = state.addNode("value");
    state.doc.setNodeField(node.id, "out", { $from: "/nodes/bump/out/n" });
    state.selectNode(node.id);
    const html = state.render().inspector;
    assert.ok(html.includes('<code class="fv4-map-key">表达式</code>'), "expression out row");
    assert.ok(!html.includes('<code class="fv4-map-key">$from</code>'), "operator key is not a field");
    assert.ok(html.includes('data-mode="expression"'), "expression out input");
    state.openExprDialog(node.id, "out", "");
    assert.ok(state.render().exprDialog.includes("表达式 · out"), "section expression dialog");
    assert.equal(state.saveExprDialog('{"$add": [1, 2]}'), true);
    assert.deepEqual(plain(state.doc.node(node.id).out), { $add: [1, 2] });

    const task = state.addNode("task");
    state.doc.setNodeField(task.id, "uses", "http.get@1");
    state.doc.setNodePath(task.id, ["in"], { url: { $from: "/input/url" } });
    state.selectNode(task.id);
    const taskHtml = state.render().inspector;
    assert.ok(taskHtml.includes('data-action="map-field"'), "field pointer control");
    assert.ok(
      !/<select[^>]*data-action="map-field"/.test(taskHtml),
      "field pointer is a plain input, not a select"
    );
  }

  // ---- 参数引用入口与可视化映射弹框 --------------------------------------
  {
    const state = newState();
    const node = state.addNode("task");
    state.doc.setNodeField(node.id, "uses", "http.get@1");
    state.doc.setNodePath(node.id, ["in", "url"], { $from: "/input/url" });
    state.selectNode(node.id);
    assert.ok(
      state.render().inspector.includes('data-action="open-map-dialog"'),
      "reference entry on mapping row"
    );
    state.openMapDialog(node.id, "in");
    let dialog = state.render().mapDialog;
    // #877：来源不再用「上游参数 / 全局变量」表头，改成每行图标 + title。
    assert.ok(!dialog.includes("上游参数"), "no upstream section header");
    assert.ok(!dialog.includes(">全局变量<"), "no global vars section header");
    assert.ok(dialog.includes('title="输入参数"'), "input source icon carries a tip");
    assert.ok(dialog.includes('data-kind="input"'), "input source row is typed");
    assert.ok(dialog.includes("fv4-map-icon"), "source rows carry an icon");
    assert.ok(dialog.includes("fv4-modal"), "unified modal shell");
    assert.ok(dialog.includes("fv4-dialog"), "unified dialog structure");
    assert.ok(dialog.includes('data-role="map-columns"'), "two-column layout");
    assert.ok(dialog.includes('data-side="left"'), "left column");
    assert.ok(dialog.includes('data-side="right"'), "right column");
    assert.ok(dialog.includes('data-role="wires"'), "wire overlay");
    assert.ok(dialog.includes('data-role="cuts"'), "cut overlay");
    // #878：弹框行自成一类，别和属性表单的字段行串样式。
    assert.ok(dialog.includes("fv4-map-item fv4-map-item-source"), "dialog rows use their own class");
    assert.ok(dialog.includes("fv4-map-item fv4-map-item-target"), "target rows use their own class");
    assert.ok(!dialog.includes('class="fv4-map-row'), "dialog rows never reuse the form row class");
    assert.ok(dialog.includes('data-action="map-source"'), "source items");
    assert.ok(dialog.includes('data-action="map-target"'), "target fields");
    assert.ok(dialog.includes('data-wire="/input/url"'), "existing mapping wire");
    // 拖放接线复用既有路径：右列行带 data-map-target 与 data-node/section/key。
    assert.ok(dialog.includes('data-map-target="1"'), "target rows are drop targets");
    assert.ok(dialog.includes('data-action="map-field-add"'), "right column offers add");
    assert.ok(dialog.includes('data-action="map-field-from"'), "source rows offer +");
    state.pickMapSource("/input/url");
    assert.equal(state.mapPending, "/input/url");
    state.connectMap("token", "/input/url");
    assert.equal(state.doc.node(node.id).in.token.$from, "/input/url");
    assert.ok(state.render().mapDialog.includes('data-wire'), "new wire");
    // #879：断开连线只清引用，字段保留为空常量，由删除按钮负责删字段。
    state.disconnectMap("token");
    assert.equal(
      JSON.stringify(state.doc.node(node.id).in.token),
      JSON.stringify(""),
      "disconnect keeps the field as an empty constant"
    );
    assert.ok(
      state.render().mapDialog.includes('data-key="token"'),
      "the field row survives a disconnect"
    );

    // #877：弹框里直接新增字段——空白新增走草稿行，成功后属性表单同时出现。
    state.beginMapField("");
    let drafted = state.render().mapDialog;
    assert.ok(drafted.includes('data-role="map-draft"'), "draft row has a name input");
    assert.ok(drafted.includes('data-action="map-field-commit"'), "draft can be committed");
    assert.equal(state.commitMapField(""), false, "empty name is rejected");
    assert.equal(state.commitMapField("$eq"), false, "$ names are rejected");
    assert.equal(state.commitMapField("token2"), true, "draft commits");
    assert.equal(JSON.stringify(state.doc.node(node.id).in.token2), JSON.stringify({ $from: "/input" }));
    assert.equal(state.mapDraft, null, "draft closes after commit");
    assert.ok(
      state.render().inspector.includes('data-key="token2"'),
      "new field shows up in the property form"
    );
    state.beginMapField("");
    state.setMapDraftName("token2");
    assert.equal(state.commitMapField("token2"), false, "duplicate name is rejected");
    assert.ok(
      state.render().mapDialog.includes('value="token2"'),
      "a rejected name stays in the draft"
    );
    state.setMapDraftName("telegram");
    assert.equal(state.commitMapField(), true, "commit falls back to the draft name");
    assert.equal(
      state.doc.node(node.id).in.telegram.$from,
      "/input",
      "the drafted field is added"
    );

    // 基于某个上游字段新增：确认后直接写成 {$from: 该字段}。
    state.beginMapField("/input/url");
    assert.ok(state.render().mapDialog.includes("引用 /input/url"), "draft shows its source");
    assert.equal(state.commitMapField("mirror"), true, "source-bound field commits");
    assert.equal(
      state.doc.node(node.id).in.mirror.$from,
      "/input/url",
      "source-bound field points at the picked source"
    );

    state.openMapDialog(node.id, "in", "url");
    state.pickMapSource("/input/url");
    assert.equal(state.mapDialog, null, "target entry closes after pick");

    // #879：字段行可删（仅文档里有的）、点字段名可改名、推导字段点击预填草稿。
    const editState = newState();
    const editNode = editState.addNode("task");
    editState.doc.setNodeField(editNode.id, "uses", "http.get@1");
    editState.doc.setNodePath(editNode.id, ["in", "url"], { $from: "/input/url" });
    editState.openMapDialog(editNode.id, "in");
    const deletable = editState.render().mapDialog;
    assert.equal(
      (deletable.match(/data-action="map-remove"/g) || []).length,
      1,
      "only the field that exists in the document gets a delete icon"
    );
    // 没选源字段时点击字段 = 改名；编辑行里出现输入框且不再是拖放目标。
    editState.doc.setNodePath(editNode.id, ["in", "other"], { $from: "/input" });
    editState.editMapKey(editNode.id, "in", "url");
    const renaming = editState.render().mapDialog;
    assert.ok(renaming.includes('data-role="map-key-edit"'), "clicking a field starts a rename");
    const editRow = renaming
      .split('<div class="fv4-map-item fv4-map-item-target fv4-map-key-edit">')[1]
      .split("</div>")[0];
    assert.ok(editRow.includes('data-role="map-key-edit"'), "the editing row holds the name input");
    assert.equal(editRow.includes('data-action="map-target"'), false, "an editing row is not a drop target");
    // #890：改名行原地一行，字段图标还在，两个小按钮跟字段行的 × 同尺寸。
    assert.ok(editRow.includes('class="fv4-map-icon"'), "the rename row keeps the field icon");
    assert.ok(editRow.includes("fv4-map-btn ok"), "the commit icon is a small button");
    assert.ok(editRow.includes("fv4-map-btn danger"), "the cancel icon is a small button");
    assert.equal(editState.commitKeyEdit(""), false, "empty name is rejected");
    assert.equal(editState.commitKeyEdit("$bad"), false, "$ names are rejected");
    assert.equal(editState.commitKeyEdit("other"), false, "a duplicate document field is rejected");
    assert.equal(JSON.stringify(editState.keyEdit.from), JSON.stringify("url"), "a rejected rename keeps editing");
    editState.setKeyEditName("url2");
    assert.ok(
      editState.render().mapDialog.includes('value="url2"'),
      "the typed name survives a rejection"
    );
    assert.equal(editState.commitKeyEdit(), true, "the draft name commits the rename");
    assert.equal(JSON.stringify(editState.doc.node(editNode.id).in.url2), JSON.stringify({ $from: "/input/url" }));
    assert.equal(editState.doc.node(editNode.id).in.url, undefined, "the old key is gone");
    assert.equal(editState.keyEdit, null, "editing closes");
    const renamedDialog = editState.render().mapDialog;
    assert.ok(renamedDialog.includes('data-key="url2"'), "the dialog shows the new name");
    // #881：原位换名——改名后的行仍排在原来那个邻居前面，不跳到末尾。
    assert.ok(
      renamedDialog.indexOf('data-key="url2"') < renamedDialog.indexOf('data-key="other"'),
      "rename keeps the row in place"
    );
    // #880：改名只在发起的那一面渲染输入框——两边同时渲染时，提交会读到
    // 背后表单里的同名旧值（DOM 里 #fv4Inspector 在 #fv4MapDialog 之前）。
    editState.selectNode(editNode.id);
    editState.editMapKey(editNode.id, "in", "url2");
    const both = editState.render();
    assert.ok(both.mapDialog.includes('data-role="map-key-edit"'), "the dialog shows the rename input");
    assert.equal(
      both.inspector.includes('data-role="map-key-edit"'),
      false,
      "the form does not mirror the dialog's rename row"
    );
    assert.ok(
      both.inspector.includes('data-role="map-key-name"'),
      "the form key is always a text box (#889)"
    );
    editState.cancelKeyEdit();
    // #889：属性表单的字段名是常驻文本框，回车/失焦提交；被拒时标红并还原。
    editState.closeMapDialog();
    const formRow = editState.render().inspector;
    assert.ok(formRow.includes('data-action="map-key-name"'), "the form key commits from its text box");
    assert.ok(
      formRow.includes('<option value="expression">表达式</option>'),
      "the mode box shows short Chinese labels"
    );
    assert.equal(editState.renameMapKey(editNode.id, "in", "url2", ""), false, "empty name is rejected");
    assert.ok(editState.error, "a rejected form rename reports an error");
    assert.ok(
      editState.render().inspector.includes("fv4-flagged"),
      "a rejected form rename flags the row"
    );
    assert.equal(editState.renameMapKey(editNode.id, "in", "url2", "url3"), true, "valid name renames");
    assert.equal(editState.doc.node(editNode.id).in.url3.$from, "/input/url");
    assert.equal(editState.doc.node(editNode.id).in.url2, undefined, "the old key is gone");
    const formRenamed = editState.render().inspector;
    assert.ok(formRenamed.includes('value="url3"'), "the text box shows the new name");
    assert.ok(
      formRenamed.indexOf('data-key="url3"') < formRenamed.indexOf('data-key="other"'),
      "the form keeps the row in place"
    );
    // 文档里还没有的 schema 字段点一下按名字预填「新增字段」草稿。
    editState.openMapDialog(editNode.id, "in");
    editState.editMapKey(editNode.id, "in", "timeout");
    assert.ok(
      editState.render().mapDialog.includes('value="timeout"'),
      "a derived field prefills the draft"
    );
    assert.equal(editState.commitMapField(), true, "the prefilled draft creates the field");
    assert.equal(JSON.stringify(editState.doc.node(editNode.id).in.timeout), JSON.stringify({ $from: "/input" }));
    // 删除只删那个字段。
    editState.removeMappingKey(editNode.id, "in", "timeout");
    assert.equal(editState.doc.node(editNode.id).in.timeout, undefined, "delete removes the field");
  }
}

await run();
checkEditorPaintPath();

// ---- 编辑器重绘路径：指针事件不得整页重建 DOM ------------------------------
function checkEditorPaintPath() {
  const editorPath = process.env.FLOW_V4_EDITOR_PATH || join(DIR, "editor.js");
  const source = readFileSync(editorPath, "utf8");
  assert.ok(
    source.includes("view.canvas(state())"),
    "editor repaints the canvas through the per-pane view"
  );
  assert.ok(
    source.includes("schedulePaint('canvas')"),
    "node drags repaint the canvas at most once per frame"
  );
  assert.ok(
    source.includes("schedulePaint('viewport')"),
    "pan and zoom touch only the viewport transform"
  );
  assert.ok(
    source.includes(".fv4-canvas-head, button, .fv4-tool"),
    "canvas toolbar clicks no longer start a pan drag"
  );
  const start = source.indexOf("function refresh()");
  const body = source.slice(start, source.indexOf("\n  }", start));
  assert.ok(body.includes("schedulePaint('full')"), "change handlers defer the repaint");
  assert.ok(!body.includes("render();"), "change handlers do not re-render synchronously");
  assert.ok(
    !source.includes("innerHTML = state().render().canvas"),
    "pointer moves no longer rebuild every pane"
  );
}

// ---- DOM 冒烟：用最小 fake DOM 跑 open/render/close，抓 editor.js 的运行时错误 ----
await (async () => {
  function fakeElement(id) {
    return {
      id: id,
      children: [],
      listeners: {},
      attrs: {},
      classList: {
        set: {},
        add: function (name) {
          this.set[name] = true;
        },
        remove: function (name) {
          delete this.set[name];
        },
        toggle: function (name) {
          this.set[name] = !this.set[name];
        },
        contains: function (name) {
          return !!this.set[name];
        }
      },
      hidden: false,
      innerHTML: "",
      textContent: "",
      value: "",
      files: null,
      addEventListener: function (type, handler) {
        this.listeners[type] = handler;
      },
      getAttribute: function (name) {
        return Object.prototype.hasOwnProperty.call(this.attrs, name) ? this.attrs[name] : null;
      },
      setAttribute: function (name, value) {
        this.attrs[name] = String(value);
      },
      querySelector: function () {
        return null;
      },
      querySelectorAll: function () {
        return [];
      },
      appendChild: function (child) {
        this.children.push(child);
      },
      removeChild: function (child) {
        this.children = this.children.filter(function (item) {
          return item !== child;
        });
      },
      closest: function () {
        return null;
      },
      click: function () {},
      getBoundingClientRect: function () {
        return { left: 0, top: 0, width: 900, height: 640 };
      }
    };
  }
  const ids = ["fv4Editor", "fv4Head", "fv4Catalog", "fv4Canvas", "fv4Inspector", "fv4Issues", "fv4Run", "fv4Stop", "fv4Error", "fv4File", "fv4ExprHelp", "fv4ExprBody", "fv4ExprSuggest"];
  const elements = {};
  ids.forEach(function (id) {
    elements[id] = fakeElement(id);
  });
  const documentElement = fakeElement("html");
  const document = {
    documentElement: documentElement,
    getElementById: function (id) {
      return elements[id] || null;
    },
    addEventListener: function () {},
    querySelector: function () {
      return null;
    },
    querySelectorAll: function () {
      return [];
    },
    createElement: function () {
      return fakeElement("created");
    },
    body: fakeElement("body")
  };
  const domContext = vm.createContext({
    console,
    Promise,
    Object,
    Array,
    JSON,
    Number,
    String,
    Math,
    document,
    confirm: function () {
      return true;
    },
    Blob: function () {},
    URL: { createObjectURL: function () { return "blob:"; }, revokeObjectURL: function () {} },
    FileReader: function () {}
  });
  for (const name of ["util", "schema", "mapping", "model", "validate", "view", "interaction"]) {
    vm.runInContext(readFileSync(FILES[name], "utf8"), domContext, { filename: FILES[name] });
  }
  const editorPath = process.env.FLOW_V4_EDITOR_PATH || join(DIR, "editor.js");
  vm.runInContext(readFileSync(editorPath, "utf8"), domContext, { filename: editorPath });
  // /api/v1/flows 返回裸数组；编辑器左侧「流」必须能显示。
  domContext.api = function (path) {
    if (path === "/api/v1/flows") {
      return Promise.resolve([
        { id: "alpha", version: "1.0.0" },
        { id: "beta", version: "1.0.0" }
      ]);
    }
    if (path === "/api/v1/flows/targets") return Promise.resolve({ targets: [] });
    if (path === "/api/v1/mcp/servers") return Promise.resolve({ servers: [] });
    return Promise.resolve({});
  };
  const apiCalls = [];
  const rawApi = domContext.api;
  domContext.api = function (path, options) {
    apiCalls.push({ path: path, options: options || null });
    return rawApi(path, options);
  };
  const instance = domContext.FlowV4Editor.open(undefined, { revision: "rev-smoke" });
  assert.ok(instance, "editor opens");
  assert.equal(instance.doc.revision, "rev-smoke", "open() seeds the revision from options");
  await new Promise(function (resolve) { setTimeout(resolve, 0); });
  instance.setKind("flow");
  assert.ok(
    instance.render().catalog.includes("alpha"),
    "a bare /api/v1/flows array reaches the left flow catalog"
  );
  assert.ok(elements.fv4Head.innerHTML.includes("demo"), "head rendered");
  assert.ok(elements.fv4Canvas.innerHTML.includes("fv4-canvas"), "canvas rendered");
  assert.ok(elements.fv4Catalog.innerHTML.includes("data-kind"), "left catalog rendered");
  assert.ok(elements.fv4Inspector.innerHTML.includes("文档"), "inspector rendered");
  assert.equal(elements.fv4Editor.classList.contains("hidden"), false, "open removed hidden");
  instance.addNode("value");
  instance.validate();
  elements.fv4Canvas.innerHTML = "";
  // 直接调用公开 validate 走一遍渲染路径。
  domContext.FlowV4EditorValidate();
  assert.ok(elements.fv4Canvas.innerHTML.includes("fv4-canvas"), "canvas re-rendered");

  // ---- 保存：带 revision 时必须发 If-Match，导入/新建不带 -----------------
  await domContext.FlowV4EditorSaveToServer();
  const savedPut = apiCalls
    .filter(function (call) {
      return call.options && call.options.method === "PUT";
    })
    .pop();
  assert.ok(savedPut, "save issues a PUT");
  assert.equal(
    savedPut.options.headers["if-match"],
    "rev-smoke",
    "save sends the opened revision as If-Match"
  );
  apiCalls.length = 0;
  instance.doc.revision = null;
  await domContext.FlowV4EditorSaveToServer();
  const plainPut = apiCalls
    .filter(function (call) {
      return call.options && call.options.method === "PUT";
    })
    .pop();
  assert.ok(plainPut, "save without a revision still issues a PUT");
  assert.ok(
    !("if-match" in plainPut.options.headers),
    "no revision means no If-Match (the backend then refuses to replace)"
  );

  // ---- 行为：滚轮 / 点选 / 失焦 change 都按帧合并，不整页重建 ------------
  const frames = [];
  domContext.requestAnimationFrame = function (callback) {
    frames.push(callback);
    return frames.length;
  };

  // 滚轮：连续两个事件只排一帧，画布 DOM 原地不动。
  const canvasHtml = elements.fv4Canvas.innerHTML;
  const wheelEvent = {
    preventDefault: function () {},
    deltaX: 0,
    deltaY: -1,
    ctrlKey: false,
    shiftKey: false,
    clientX: 10,
    clientY: 10
  };
  elements.fv4Canvas.listeners.wheel(wheelEvent);
  elements.fv4Canvas.listeners.wheel(wheelEvent);
  assert.equal(frames.length, 1, "wheel events coalesce into one frame");
  assert.equal(
    elements.fv4Canvas.innerHTML,
    canvasHtml,
    "wheel does not rebuild the canvas synchronously"
  );
  frames.shift()();
  assert.equal(
    elements.fv4Canvas.innerHTML,
    canvasHtml,
    "the viewport frame leaves the canvas DOM alone"
  );

  // 点选节点：只切类名 + 更新检查器，不重画布。
  const clicked = instance.addNode("value");
  instance.clearSelection();
  domContext.FlowV4EditorValidate();
  frames.length = 0;
  const beforeClickCanvas = elements.fv4Canvas.innerHTML;
  const beforeClickHead = elements.fv4Head.innerHTML;
  elements.fv4Editor.listeners.click({
    target: {
      getAttribute: function (name) {
        if (name === "data-action") return "node";
        if (name === "data-node") return clicked.id;
        return null;
      },
      closest: function (selector) {
        return selector === "[data-action]" ? this : null;
      }
    }
  });
  assert.equal(frames.length, 1, "selecting a node schedules one frame");
  assert.equal(
    elements.fv4Canvas.innerHTML,
    beforeClickCanvas,
    "selecting a node does not rebuild the canvas synchronously"
  );
  assert.equal(elements.fv4Head.innerHTML, beforeClickHead, "selecting a node does not repaint the head");
  frames.shift()();
  assert.equal(
    elements.fv4Canvas.innerHTML,
    beforeClickCanvas,
    "the selection frame leaves the canvas DOM alone"
  );
  assert.ok(
    elements.fv4Inspector.innerHTML.includes("复制节点"),
    "the selection frame updates the inspector"
  );

  // 失焦 change：先不重绘，下一帧才应用，点击不会因为按钮被换掉而丢失。
  frames.length = 0;
  const beforeChangeHead = elements.fv4Head.innerHTML;
  elements.fv4Editor.listeners.change({
    target: {
      getAttribute: function (name) {
        if (name === "data-action") return "set-doc";
        if (name === "data-path") return '["version"]';
        if (name === "data-type") return "string";
        return null;
      },
      type: "text",
      value: "9.9.9"
    }
  });
  assert.equal(frames.length, 1, "a blur change schedules one frame");
  assert.equal(
    elements.fv4Head.innerHTML,
    beforeChangeHead,
    "change does not repaint synchronously"
  );
  frames.shift()();
  assert.ok(elements.fv4Head.innerHTML.includes("9.9.9"), "the deferred frame applies the change");

  const reopened = domContext.FlowV4Editor.open();
  assert.ok(reopened, "editor reopens");
  assert.equal(
    reopened.doc.revision,
    null,
    "open() does not inherit the previous revision"
  );

  domContext.FlowV4EditorClose();
  assert.equal(elements.fv4Editor.classList.contains("hidden"), true, "close hid the shell");
  domContext.FlowV4EditorExpressionHelp(true);
  assert.equal(elements.fv4ExprHelp.hidden, false, "expression help opened");
  assert.ok(elements.fv4ExprBody.innerHTML.includes("$from"), "reference panel rendered");
  domContext.FlowV4EditorExpressionHelp(false);
  assert.equal(elements.fv4ExprHelp.hidden, true, "expression help closed");
})();

console.log("flow-v4-editor: ok");

if (process.argv.includes("--self-test")) {
  // 注入测试 1：把 HTML 转义里的 `<` 换回原字符，子进程必须在转义断言上红。
  const source = readFileSync(FILES.view, "utf8");
  const broken = source.replace(".replace(/</g, '&lt;')", ".replace(/</g, '<')");
  if (broken === source) throw new Error("self-test mutation did not apply");
  // 注入测试 2：把子 run 暂停提示整段关掉，子进程必须在 child run 断言上红。
  const childBroken = source.replace("if (pause.child_run) {", "if (false) {");
  if (childBroken === source) throw new Error("child-run mutation did not apply");
  const dir = mkdtempSync(join(tmpdir(), "flow-v4-editor-"));
  const brokenPath = join(dir, "view.js");
  const childPath = join(dir, "view-child.js");
  writeFileSync(brokenPath, broken);
  writeFileSync(childPath, childBroken);
  const child = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: brokenPath }),
    encoding: "utf8"
  });
  const childRuns = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: childPath }),
    encoding: "utf8"
  });
  rmSync(dir, { recursive: true, force: true });
  const stderr = String(child.stderr);
  const red = stderr.includes("html.canvas") || stderr.includes("form field label is escaped");
  if (child.status === 0 || !red) {
    throw new Error("self-test: a broken escaper still passed");
  }
  if (childRuns.status === 0 || !String(childRuns.stderr).includes("child run hint")) {
    throw new Error("self-test: a missing child-run hint still passed");
  }
  // 注入测试 3：子流返回不恢复父文档，子进程必须在「parent doc restored」红。
  const interactionSource = readFileSync(FILES.interaction, "utf8");
  const noRestore = interactionSource.replace("    this.doc = frame.doc;", "    this.doc = this.doc;");
  if (noRestore === interactionSource) throw new Error("subflow-restore mutation did not apply");
  // 注入测试 4：MCP 工具固定用 @1，子进程必须在 mcp.call@2 断言上红。
  const wrongMcp = interactionSource.replace("'mcp.call@' + major", "'mcp.call@1'");
  if (wrongMcp === interactionSource) throw new Error("mcp-major mutation did not apply");
  const noRevision = interactionSource.replace("doc.revision = token;", "");
  if (noRevision === interactionSource) throw new Error("revision mutation did not apply");
  const dir2 = mkdtempSync(join(tmpdir(), "flow-v4-editor-sub-"));
  const noRestorePath = join(dir2, "interaction-no-restore.js");
  const wrongMcpPath = join(dir2, "interaction-wrong-mcp.js");
  const noRevisionPath = join(dir2, "interaction-no-revision.js");
  const noTools = source.replace(
    '<g class="fv4-node-tools"',
    '<g class="fv4-tools-off"'
  );
  if (noTools === source) throw new Error("node-tools mutation did not apply");
  const expandedDefault = source.replace(
    "var expanded = open[name] === true;",
    "var expanded = open[name] !== false;"
  );
  if (expandedDefault === source) throw new Error("collapsed-default mutation did not apply");
  const schemaSource = readFileSync(FILES.schema, "utf8");
  const noRegionNext = schemaSource.replace(
    "      { key: 'next', label: '下一轮输入', type: 'mapping' },",
    ""
  );
  if (noRegionNext === schemaSource) throw new Error("region-next mutation did not apply");
  const noFrom = schemaSource.replace(
    `{ op: '$from', label: '引用字段', detail: '按 JSON Pointer 取一个值', example: '{"$from": "/input/url"}' },`,
    ""
  );
  if (noFrom === schemaSource) throw new Error("expression-ref mutation did not apply");
  const noMapEntry = source.split('data-action="open-map-dialog"').join('data-action="none"');
  if (noMapEntry === source) throw new Error("map-entry mutation did not apply");
  const noExprButton = source.replace('data-action="open-expr-dialog"', 'data-action="none"');
  if (noExprButton === source) throw new Error("expr-view mutation did not apply");
  const editorSource = readFileSync(join(DIR, "editor.js"), "utf8");
  // 编辑器重绘路径的注入用例：每项只改 editor.js 的一处，子进程必须在对应断言上红。
  const editorMutations = [
    {
      file: "editor-no-array-flows.js",
      mutation: "flow-array mutation did not apply",
      assertion: "bare /api/v1/flows array",
      mutate: function (text) {
        return text.replace(
          "Array.isArray(body) ? body : body && Array.isArray(body.flows) ? body.flows : []",
          "body && Array.isArray(body.flows) ? body.flows : []"
        );
      }
    },
    {
      file: "editor-no-view-fast-path.js",
      mutation: "canvas-fast-path mutation did not apply",
      assertion: "per-pane view",
      mutate: function (text) {
        return text.replace("view.canvas(state())", "view.inspector(state())");
      }
    },
    {
      file: "editor-no-drag-coalesce.js",
      mutation: "drag-coalesce mutation did not apply",
      assertion: "at most once per frame",
      mutate: function (text) {
        return text.replace("schedulePaint('canvas')", "render()");
      }
    },
    {
      file: "editor-no-viewport-coalesce.js",
      mutation: "viewport-coalesce mutation did not apply",
      assertion: "viewport transform",
      mutate: function (text) {
        return text.split("schedulePaint('viewport')").join("render()");
      }
    },
    {
      file: "editor-no-head-guard.js",
      mutation: "head-guard mutation did not apply",
      assertion: "canvas toolbar clicks",
      mutate: function (text) {
        return text.replace(
          ".fv4-canvas-head, button, .fv4-tool",
          ".fv4-unknown, button, .fv4-tool"
        );
      }
    },
    {
      file: "editor-no-deferred-refresh.js",
      mutation: "deferred-refresh mutation did not apply",
      assertion: "defer the repaint",
      mutate: function (text) {
        return text.replace("schedulePaint('full')", "render()");
      }
    },
    {
      file: "editor-inherit-revision.js",
      mutation: "revision-inherit mutation did not apply",
      assertion: "does not inherit the previous revision",
      mutate: function (text) {
        return text.replace(
          "revision: options && options.revision ? options.revision : null",
          "revision: activeOptions.revision || null"
        );
      }
    }
  ];
  editorMutations.forEach(function (item) {
    const mutated = item.mutate(editorSource);
    if (mutated === editorSource) throw new Error(item.mutation);
    const path = join(dir2, item.file);
    writeFileSync(path, mutated);
    const run = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
      env: Object.assign({}, process.env, { FLOW_V4_EDITOR_PATH: path }),
      encoding: "utf8"
    });
    if (run.status === 0 || !String(run.stderr).includes(item.assertion)) {
      throw new Error("self-test: " + item.assertion + " still passed");
    }
  });
  const noPointerFilter = source.replace("if (key.charAt(0) === '$') return;", "");
  if (noPointerFilter === source) throw new Error("operator-filter mutation did not apply");
  const noExprSection = source.replace(
    "if (mappingKeys.length === 1 && mappingKeys[0].charAt(0) === '$') {",
    "if (false) {"
  );
  if (noExprSection === source) throw new Error("expression-section mutation did not apply");
  const noRemoteAuthority = interactionSource.replace(
    "this.issues = remoteFresh ? (this.remoteIssues || []).slice() : local;",
    "this.issues = local;"
  );
  if (noRemoteAuthority === interactionSource) throw new Error("remote-authority mutation did not apply");
  const noHumanAdd = source.replace('data-action="human-schema-add"', 'data-action="none"');
  if (noHumanAdd === source) throw new Error("human-schema mutation did not apply");
  const noEdgeDelete = source.replace(
    'data-action="delete-edge"',
    'data-action="none"'
  );
  if (noEdgeDelete === source) throw new Error("edge-delete mutation did not apply");
  const noToolsPath = join(dir2, "view-no-tools.js");
  const noEdgeDeletePath = join(dir2, "view-no-edge-delete.js");
  const expandedPath = join(dir2, "view-expanded-default.js");
  const noRegionNextPath = join(dir2, "schema-no-region-next.js");
  const noMapEntryPath = join(dir2, "view-no-map-entry.js");
  const noFromPath = join(dir2, "schema-no-from.js");
  const noExprButtonPath = join(dir2, "view-no-expr-button.js");
  const noHumanAddPath = join(dir2, "view-no-human-schema.js");
  const noPointerFilterPath = join(dir2, "view-no-pointer-filter.js");
  const noRemoteAuthorityPath = join(dir2, "interaction-no-remote-authority.js");
  const noExprSectionPath = join(dir2, "view-no-expr-section.js");
  writeFileSync(noToolsPath, noTools);
  writeFileSync(noEdgeDeletePath, noEdgeDelete);
  writeFileSync(expandedPath, expandedDefault);
  writeFileSync(noRegionNextPath, noRegionNext);
  writeFileSync(noMapEntryPath, noMapEntry);
  writeFileSync(noExprButtonPath, noExprButton);
  writeFileSync(noHumanAddPath, noHumanAdd);
  writeFileSync(noPointerFilterPath, noPointerFilter);
  writeFileSync(noRemoteAuthorityPath, noRemoteAuthority);
  writeFileSync(noExprSectionPath, noExprSection);
  writeFileSync(noFromPath, noFrom);
  writeFileSync(noRestorePath, noRestore);
  writeFileSync(wrongMcpPath, wrongMcp);
  writeFileSync(noRevisionPath, noRevision);
  const noRestoreRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_INTERACTION_PATH: noRestorePath }),
    encoding: "utf8"
  });
  const wrongMcpRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_INTERACTION_PATH: wrongMcpPath }),
    encoding: "utf8"
  });
  const noRevisionRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_INTERACTION_PATH: noRevisionPath }),
    encoding: "utf8"
  });
  const noToolsRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noToolsPath }),
    encoding: "utf8"
  });
  const noEdgeDeleteRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noEdgeDeletePath }),
    encoding: "utf8"
  });
  const expandedRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: expandedPath }),
    encoding: "utf8"
  });
  const noRegionNextRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_SCHEMA_PATH: noRegionNextPath }),
    encoding: "utf8"
  });
  const noFromRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_SCHEMA_PATH: noFromPath }),
    encoding: "utf8"
  });
  const noMapEntryRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noMapEntryPath }),
    encoding: "utf8"
  });
  const noExprButtonRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noExprButtonPath }),
    encoding: "utf8"
  });
  const noHumanAddRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noHumanAddPath }),
    encoding: "utf8"
  });
  const noPointerFilterRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noPointerFilterPath }),
    encoding: "utf8"
  });
  const noRemoteAuthorityRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_INTERACTION_PATH: noRemoteAuthorityPath }),
    encoding: "utf8"
  });
  const noExprSectionRun = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: noExprSectionPath }),
    encoding: "utf8"
  });
  rmSync(dir2, { recursive: true, force: true });
  if (noRestoreRun.status === 0 || !String(noRestoreRun.stderr).includes("parent doc restored")) {
    throw new Error("self-test: a broken subflow restore still passed");
  }
  if (wrongMcpRun.status === 0 || !String(wrongMcpRun.stderr).includes("mcp.call")) {
    throw new Error("self-test: a wrong mcp uses still passed");
  }
  if (
    noRevisionRun.status === 0 ||
    !String(noRevisionRun.stderr).includes("keeps the opened revision")
  ) {
    throw new Error("self-test: a dropped opened revision still passed");
  }
  if (
    noToolsRun.status === 0 ||
    !String(noToolsRun.stderr).includes("every node carries its toolbar")
  ) {
    throw new Error("self-test: missing node tools still passed");
  }
  if (
    noEdgeDeleteRun.status === 0 ||
    !String(noEdgeDeleteRun.stderr).includes("edge middle delete button")
  ) {
    throw new Error("self-test: missing edge delete still passed");
  }
  if (expandedRun.status === 0 || !String(expandedRun.stderr).includes("groups start collapsed")) {
    throw new Error("self-test: default-expanded groups still passed");
  }
  if (
    noRegionNextRun.status === 0 ||
    !String(noRegionNextRun.stderr).includes("region form has 下一轮输入")
  ) {
    throw new Error("self-test: missing region.next field still passed");
  }
  if (noMapEntryRun.status === 0 || !String(noMapEntryRun.stderr).includes("reference")) {
    throw new Error("self-test: missing map reference entry still passed");
  }
  if (noFromRun.status === 0 || !String(noFromRun.stderr).includes("expression reference has $from")) {
    throw new Error("self-test: missing expression reference still passed");
  }
  if (noExprButtonRun.status === 0 || !String(noExprButtonRun.stderr).includes("expression view button")) {
    throw new Error("self-test: missing expression view button still passed");
  }
  if (noHumanAddRun.status === 0 || !String(noHumanAddRun.stderr).includes("human schema add field")) {
    throw new Error("self-test: missing human schema add still passed");
  }
  if (
    noPointerFilterRun.status === 0 ||
    !String(noPointerFilterRun.stderr).includes("operator key is not listed")
  ) {
    throw new Error("self-test: operator keys still listed as fields");
  }
  if (
    noRemoteAuthorityRun.status === 0 ||
    !String(noRemoteAuthorityRun.stderr).includes("backend valid clears local false positives")
  ) {
    throw new Error("self-test: backend validation is not authoritative");
  }
  if (
    noExprSectionRun.status === 0 ||
    !String(noExprSectionRun.stderr).includes("expression out row")
  ) {
    throw new Error("self-test: a whole-section expression still renders as a field");
  }
  console.log("flow-v4-editor: selftest ok");
}
