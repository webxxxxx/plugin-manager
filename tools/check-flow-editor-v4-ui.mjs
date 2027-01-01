#!/usr/bin/env node
// #724（P2-B）：flow/2.0 编辑器画布/交互/映射的回归测试（UI 轴）。
//
// 视图与状态机都是纯 JS（view.js / interaction.js），不依赖浏览器；这里按
// manifest 顺序在 vm 里加载，覆盖票面三条验收：
//   从空白画出分支+汇合图 / 布局移动不改内容 / 校验错误跳到节点。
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
  model: process.env.FLOW_V4_MODEL_PATH || join(DIR, "model.js"),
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

// 读源码：Windows 检出是 CRLF，注入测试的片段是按 \n 拼的，对不上就会误报
// 「mutation did not apply」。统一成 LF 再匹配。
function readSource(path) {
  return readFileSync(path, "utf8").replace(/\r\n?/g, "\n");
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

  // ---- 节点卡片（类型图标 + id + 输出字段）与小地图 ----------------------
  {
    const empty = newState();
    assert.ok(
      !empty.render().canvas.includes("fv4-minimap"),
      "an empty canvas has no minimap"
    );
    const state = newState();
    const task = state.addNode("task");
    state.doc.setNodeField(task.id, "uses", "http.get@1");
    state.doc.setNodePath(task.id, ["out"], { reply: 1, status: 2, headers: 3, extra: 4 });
    const region = state.addNode("region");
    state.doc.setNodeField(region.id, "mode", "loop");
    const html = state.render().canvas;
    assert.ok(
      html.includes('class="fv4-node-icon fv4-icon-task"'),
      "the card leads with the kind icon"
    );
    assert.ok(html.includes("fv4-icon-region"), "every kind has its own icon class");
    assert.ok(
      html.includes("out: extra, headers, reply +1"),
      "the second line lists output fields, capped at three"
    );
    assert.ok(html.includes("mode: loop"), "a region falls back to its mode");
    assert.ok(html.includes("<title>"), "the card keeps the kind label as a tooltip");
    const catalogHtml = state.render().catalog;
    assert.equal(
      countOf(catalogHtml, 'class="fv4-cat-icon"'),
      context.FlowV4Schema.NODE_KINDS.length,
      "every node kind row in the left catalog carries its icon"
    );
    assert.ok(
      catalogHtml.includes("M13 3 5 14h5l-1 7 8-11h-5l1-7"),
      "the catalog icon is the same path the card uses"
    );
    const projected = state.addNode("value");
    state.doc.setNodePath(projected.id, ["out"], { $from: "/nodes/t1/out" });
    assert.ok(
      state.render().canvas.includes("out: $from /nodes/t1/out"),
      "a single-expression out shows the expression instead of a blank line"
    );
    const joined = state.addNode("value");
    state.doc.setNodePath(joined.id, ["out"], { $join: [{ $from: "/a" }, "x"] });
    assert.ok(
      state.render().canvas.includes("out: $join [$from /a, x]"),
      "a nested operator stays readable on the one line"
    );
    const subflow = state.addNode("subflow");
    assert.ok(
      state.render().canvas.includes("(未选子流)"),
      "a subflow without a target keeps the hint on the card"
    );
    state.doc.setNodeField(subflow.id, "flow", "child");
    assert.ok(state.render().canvas.includes("flow: child"), "a picked subflow shows its target");

    const late = state.render().canvas;
    assert.equal(
      countOf(late, 'class="fv4-mini-node"'),
      state.nodes().length,
      "the minimap draws one box per node"
    );
    assert.ok(late.includes("fv4-mini-view"), "the minimap shows the viewport rectangle");
    state.setCanvasSize(1000, 500);
    state.viewport = { x: 0, y: 0, zoom: 2 };
    assert.ok(
      /class="fv4-mini-view" x="0" y="0" width="500" height="250"/.test(
        state.render().canvas
      ),
      "the minimap viewport follows zoom and canvas size"
    );
    state.centerOn({ x: 100, y: 50 });
    assert.equal(state.viewport.x, 300, "clicking the minimap centers that point (x)");
    assert.equal(state.viewport.y, 150, "clicking the minimap centers that point (y)");
    state.setCanvasSize(0, 0);
    assert.deepEqual(
      plain(state.canvasSize),
      { width: 1000, height: 500 },
      "an unmeasurable canvas keeps the last size"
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

  // ---- 改 id 走原地改名：旧 revision 不发给新 id，保存后重新绑定来源 id ----
  {
    const doc = new Model.FlowV4Doc(
      {
        ir: "flow/2.0",
        id: "demo1",
        version: "1.0.0",
        contract: {},
        interface: {},
        graph: { nodes: [], edges: [] }
      },
      { revision: "rev-1" }
    );
    assert.equal(doc.loadedId, "demo1", "a loaded doc remembers the id it came from");
    assert.equal(doc.renamed(), false);
    assert.equal(doc.ifMatch("demo1"), "rev-1");
    doc.doc.id = "demo2";
    assert.equal(doc.renamed(), true, "changing the id is a rename, not a create");
    assert.equal(doc.ifMatch("demo2"), null, "the old token never goes to the new id");
    assert.equal(doc.ifMatch(doc.loadedId), "rev-1", "the rename keeps the old id's token");
    doc.markSaved("rev-9");
    assert.equal(doc.loadedId, "demo2", "a save rebinds the source id");
    assert.equal(doc.renamed(), false, "saving the renamed doc ends the rename");
    assert.equal(doc.ifMatch("demo2"), "rev-9");
    const draft = new Model.FlowV4Doc();
    draft.setDocPath(["id"], "fresh");
    assert.equal(draft.loadedId, null, "a brand-new draft has no source id");
    assert.equal(draft.renamed(), false, "a brand-new draft is not a rename");
  }

  // ---- 验收 1：从空白画出分支+汇合图 ------------------------------------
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

    // 长链不再按视口宽度换行：一层一列一路向右，视口交给「定位」。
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
    chain.arrangeGraph();
    const chainPositions = chain.nodes().map(function (node) {
      return plain(chain.nodePosition(node.id));
    });
    assert.equal(
      new Set(chainPositions.map(function (position) { return position.y; })).size,
      1,
      "a long chain stays on one row instead of wrapping to the viewport"
    );
    for (let index = 1; index < chainPositions.length; index += 1) {
      assert.ok(
        chainPositions[index].x > chainPositions[index - 1].x,
        "each dependency step moves one column to the right"
      );
    }
    chain.fitViewport(900, 600);
    const viewport = chain.viewport;
    chainPositions.forEach(function (position) {
      const screenX = position.x * viewport.zoom + viewport.x;
      const screenY = position.y * viewport.zoom + viewport.y;
      assert.ok(screenX >= 0 && screenX <= 900, "fitted node x inside viewport");
      assert.ok(screenY >= 0 && screenY <= 600, "fitted node y inside viewport");
    });

    // 层内顺序按 barycenter 排：两条边 a→y / b→x 本来交叉，整理后应错开。
    const crossing = newState();
    const top = crossing.addNode("value", 0, 0);
    const bottom = crossing.addNode("value", 0, 200);
    const first = crossing.addNode("value", 400, 0);
    const second = crossing.addNode("value", 400, 200);
    connect(crossing, top.id, second.id);
    connect(crossing, bottom.id, first.id);
    crossing.arrangeGraph({ width: 900, height: 600 });
    assert.ok(
      crossing.nodePosition(second.id).y < crossing.nodePosition(first.id).y,
      "barycenter ordering untangles the two crossing edges"
    );
    assert.equal(
      crossing.nodePosition(first.id).x,
      crossing.nodePosition(second.id).x,
      "reordered branches still share a column"
    );
    const before = plain(
      crossing.nodes().map(function (node) {
        return crossing.nodePosition(node.id);
      })
    );
    crossing.arrangeGraph({ width: 900, height: 600 });
    assert.deepEqual(
      plain(
        crossing.nodes().map(function (node) {
          return crossing.nodePosition(node.id);
        })
      ),
      before,
      "arranging twice is a fixed point"
    );
  }

  // ---- 直角路由：三种形态 + 标签位置 ------------------------------------
  {
    const box = function (x, y) {
      return { x: x, y: y, w: 190, h: 64 };
    };
    const route = context.FlowV4View.edgeRoute;
    const pathOf = context.FlowV4View.orthogonalPath;
    const straight = route(box(0, 0), box(400, 0));
    assert.equal(straight.points.length, 2, "same-row edges are one straight segment");
    assert.equal(countOf(pathOf(straight.points), "Q"), 0, "a straight edge has no corner");
    const stepped = route(box(0, 0), box(400, 200));
    assert.equal(stepped.points.length, 5, "a cross-row edge bends twice");
    assert.equal(countOf(pathOf(stepped.points), "Q"), 3, "each bend gets one rounded corner");
    const detour = route(box(400, 0), box(0, 0));
    assert.equal(detour.points.length, 6, "a backward edge takes the detour");
    assert.ok(
      Math.max.apply(
        null,
        detour.points.map(function (point) {
          return point.y;
        })
      ) > 64,
      "the detour runs below both boxes"
    );
    const single = box(0, 0);
    const selfLoop = route(single, single);
    assert.equal(selfLoop.points.length, 6, "a self loop is a square bracket");
    assert.ok(selfLoop.label.y < 0, "the self-loop label sits above the node");
    assert.deepEqual(
      plain(route(box(0, 0), box(400, 200))),
      plain(stepped),
      "routing is deterministic"
    );
    assert.ok(
      stepped.label.y < 232 && stepped.label.x > 216,
      "the label sits on the longest horizontal run"
    );
    assert.ok(
      countOf(pathOf(stepped.points), "L") >= 3,
      "the path is drawn as orthogonal segments"
    );
    const returnA = route(box(400, 0), box(0, 0), 0);
    const returnB = route(box(400, 0), box(0, 0), 1);
    const depth = function (routed) {
      return Math.max.apply(
        null,
        routed.points.map(function (point) {
          return point.y;
        })
      );
    };
    assert.ok(
      depth(returnB) > depth(returnA),
      "parallel return edges are staggered instead of stacking on one line"
    );
  }

  // ---- 容器内联：展开画框与子节点，折叠收成卡片（layout.folded 持久化）----
  {
    const state = newState();
    const region = state.addNode("region");
    state.doc.node(region.id).body.nodes.push(
      { id: "inner-a", kind: "value", out: { x: 1 } },
      { id: "inner-b", kind: "value", out: { y: 2 } }
    );
    state.doc.node(region.id).body.edges.push({ from: "inner-a", to: "inner-b" });
    state.doc.moveNode(region.id, 600, 400);
    state.doc.moveNode("inner-a", 700, 500);
    state.doc.moveNode("inner-b", 900, 500);
    let canvasHtml = state.render().canvas;
    assert.ok(canvasHtml.includes("fv4-frame-box"), "an expanded container draws its frame");
    assert.ok(
      canvasHtml.includes('data-node="inner-a"'),
      "its children are drawn inside the frame, without drilling"
    );
    assert.equal(
      countOf(canvasHtml, "fv4-edge-line"),
      1,
      "the body edge is drawn too"
    );
    assert.equal(
      countOf(canvasHtml, 'data-action="edge"'),
      0,
      "a body edge is read-only: its index is not the current graph's"
    );
    assert.ok(
      canvasHtml.includes("fv4-frame-head"),
      "the frame carries its own header"
    );
    assert.ok(
      canvasHtml.includes('data-port="out" data-node="' + region.id + '"'),
      "an expanded container keeps its out port so an edge can start from the frame"
    );

    state.toggleFold(region.id);
    canvasHtml = state.render().canvas;
    assert.ok(!canvasHtml.includes("fv4-frame-box"), "a folded container drops its frame");
    assert.ok(
      !canvasHtml.includes('data-node="inner-a"'),
      "a folded container hides its children"
    );
    assert.ok(
      canvasHtml.includes('data-action="fold-node"'),
      "the card offers the fold toggle"
    );
    assert.ok(canvasHtml.includes("fv4-fold-count"), "the chip counts the hidden nodes");
    state.doc.normalizeLayout();
    assert.deepEqual(
      plain(state.doc.layout().folded || []),
      [region.id],
      "the folded id is kept in layout.folded"
    );
    assert.equal(
      JSON.parse(state.doc.contentText()).layout,
      undefined,
      "layout stays out of the content hash"
    );
    const reopened = new Interaction.FlowV4EditorState(
      new Model.FlowV4Doc(JSON.parse(state.doc.toText())),
      {}
    );
    assert.equal(
      reopened.doc.isFolded(region.id),
      true,
      "fold state survives a save/load round trip"
    );

    state.toggleFold(region.id);
    assert.ok(state.render().canvas.includes("fv4-frame-box"), "unfolding brings the frame back");
    const beforeInner = plain(state.nodePosition("inner-a"));
    state.moveNode(region.id, 640, 420);
    assert.ok(
      state.nodePosition("inner-a").x > beforeInner.x,
      "dragging an expanded container drags its children with it"
    );

    // 连线接在框边上：展开的容器在画布上是框，盒子不能再按隐藏卡片的 190×64 算。
    const outside = state.addNode("value");
    state.beginConnect(region.id, 0, 0);
    assert.equal(state.connectTo(outside.id), true, "connect the container to a sibling");
    const boxes = context.FlowV4View.nodeBoxes(state);
    const frames = plain(context.FlowV4View.containerFrames(state, boxes));
    assert.equal(frames.length, 1, "one expanded container yields one frame");
    const frame = frames[0];
    const starts = state.render().canvas.match(/M[\d.]+,[\d.]+/g) || [];
    assert.ok(
      starts.some(function (token) {
        return token.indexOf("M" + (frame.x + frame.w) + ",") === 0;
      }),
      "an edge out of an expanded container leaves from the frame edge"
    );
  }

  // ---- 整理递归排容器内部，容器按框尺寸参与父图布局 -----------------------
  {
    const state = newState();
    const region = state.addNode("region");
    state.doc.node(region.id).body.nodes.push(
      { id: "n1", kind: "value", out: {} },
      { id: "n2", kind: "value", out: {} }
    );
    state.doc.node(region.id).body.edges.push({ from: "n1", to: "n2" });
    const sibling = state.addNode("value");
    connect(state, region.id, sibling.id);
    state.arrangeGraph();
    const n1 = plain(state.nodePosition("n1"));
    const n2 = plain(state.nodePosition("n2"));
    const outside = plain(state.nodePosition(sibling.id));
    assert.ok(n2.x > n1.x, "the container body is laid out left to right");
    assert.equal(n2.y, n1.y, "a two-step body stays on one row");
    assert.equal(
      n2.x - n1.x,
      300,
      "body columns keep the same 190 + 110 rhythm as the top level"
    );
    assert.ok(
      outside.x > n2.x + 190,
      "a sibling clears the whole container frame, not just its card"
    );
    // 折叠的容器在画布上就是一张卡片：整理按展开后的框尺寸给它留位会白空一大片。
    const foldedState = newState();
    const folded = foldedState.addNode("region");
    foldedState.doc.node(folded.id).body.nodes.push(
      { id: "f1", kind: "value" },
      { id: "f2", kind: "value" },
      { id: "f3", kind: "value" }
    );
    foldedState.doc.node(folded.id).body.edges.push(
      { from: "f1", to: "f2" },
      { from: "f2", to: "f3" }
    );
    const afterFolded = foldedState.addNode("value");
    connect(foldedState, folded.id, afterFolded.id);
    foldedState.toggleFold(folded.id);
    foldedState.arrangeGraph();
    assert.equal(
      plain(foldedState.nodePosition(afterFolded.id)).x - plain(foldedState.nodePosition(folded.id)).x,
      300,
      "a folded container takes one card in the layout"
    );
    // 「定位」要装的是看得见的全部：只算当前图，容器框里的子节点全在屏外。
    const wide = newState();
    const wideRegion = wide.addNode("region");
    const fanout = ["w1", "w2", "w3", "w4", "w5", "w6"];
    wide.doc.node(wideRegion.id).body.nodes.push.apply(
      wide.doc.node(wideRegion.id).body.nodes,
      fanout.map(function (id) {
        return { id: id, kind: "value" };
      })
    );
    fanout.slice(1).forEach(function (id) {
      wide.doc.node(wideRegion.id).body.edges.push({ from: "w1", to: id });
    });
    wide.arrangeGraph();
    wide.fitViewport(900, 600);
    const viewport = wide.viewport;
    wide.visibleNodeIds().forEach(function (id) {
      const position = wide.nodePosition(id);
      const screenX = position.x * viewport.zoom + viewport.x;
      const screenY = position.y * viewport.zoom + viewport.y;
      assert.ok(
        screenX >= 0 &&
          screenX + 190 * viewport.zoom <= 900 &&
          screenY >= 0 &&
          screenY + 64 * viewport.zoom <= 600,
        "the fitted viewport keeps every visible node on screen"
      );
    });
  }

  // ---- 长边绕行：直连被中间节点挡住时，找一条空的走廊横穿 ------------------
  {
    const route = context.FlowV4View.edgeRoute;
    const board = function (items) {
      const boxes = {};
      items.forEach(function (item) {
        boxes[item[0]] = { x: item[1], y: item[2], w: item[3], h: item[4] };
      });
      return boxes;
    };
    const hits = function (points, box) {
      return context.FlowV4View.blockedSegmentCount(points, [box]) > 0;
    };
    const card = function (id, x, y) {
      return [id, x, y, 190, 64];
    };
    // a → b 跨两列，中间那列有个节点正好挡在 a、b 连线的水平高度上。
    const blocking = board([card("a", 0, 0), card("m", 400, 200), card("b", 800, 200)]);
    const naive = route(blocking.a, blocking.b);
    assert.equal(naive.points.length, 5, "without boxes a long edge keeps the plain two-bend route");
    assert.ok(hits(naive.points, blocking.m), "the plain route slices through the node in between");
    const threaded = route(blocking.a, blocking.b, 0, blocking);
    assert.ok(
      !hits(threaded.points, blocking.m),
      "it threads the gap instead of slicing the middle node"
    );
    assert.ok(threaded.points.length > 5, "a blocked long edge takes extra bends");
    assert.ok(
      threaded.points.every(function (point, index, list) {
        return (
          index === 0 ||
          (point.x >= list[index - 1].x - 0.001 && point.x >= 190 && point.x <= 800)
        );
      }),
      "the detour stays between the two ports and always moves forward"
    );
    // 中间那列的空档本来就挡不住：保持原来的两折，不要无故多拐。
    const clear = board([card("a", 0, 0), card("m", 400, 400), card("b", 800, 200)]);
    assert.equal(route(clear.a, clear.b, 0, clear).points.length, 5, "an unblocked long edge keeps the plain two-bend route");
    // body 边所在的容器框不算障碍：否则容器里的边会绕着自己的框走一圈。
    const nested = board([card("a", 40, 60), card("b", 440, 60)]);
    nested.frame = { x: 0, y: 0, w: 700, h: 200 };
    assert.equal(
      route(nested.a, nested.b, -1, nested).points.length,
      2,
      "a body edge does not route around its own frame"
    );
    // 源列里有比起点卡片更宽、又挡在出端口上的盒子：换高度的那一竖也得绕开它。
    const narrow = board([card("a", 0, 0), card("wide", 100, 150, 300), card("b", 800, 300)]);
    const vertical = route(narrow.a, narrow.b, 0, narrow);
    assert.ok(
      !hits(vertical.points, narrow.wide),
      "the vertical run clears the box sitting in the source column"
    );
    // 画布真的把盒子交给了路由：被挡住的长边在 DOM 里就是四拐（直连是三拐）。
    const rendered = newState();
    const head = rendered.addNode("value", 0, 0);
    rendered.addNode("value", 400, 200);
    const last = rendered.addNode("value", 800, 200);
    connect(rendered, head.id, last.id);
    const line = String(rendered.render().canvas).match(/<path class="fv4-edge-line" d="[^"]*"/);
    assert.ok(line, "the canvas draws its edge");
    assert.equal(countOf(line[0], "Q"), 4, "the canvas hands the boxes to the router");
    // 整理之后，前向边不该再从无关节点（含展开容器的框）中间穿过去。
    const nestedState = newState();
    const region = nestedState.addNode("region");
    nestedState.doc.node(region.id).body.nodes.push(
      { id: "in-a", kind: "value" },
      { id: "in-b", kind: "value" },
      { id: "in-c", kind: "value" },
      { id: "in-d", kind: "value" }
    );
    nestedState.doc.node(region.id).body.edges.push(
      { from: "in-a", to: "in-b" },
      { from: "in-c", to: "in-d" },
      { from: "in-a", to: "in-d" }
    );
    const middleCard = nestedState.addNode("value");
    const tailCard = nestedState.addNode("value");
    connect(nestedState, middleCard.id, tailCard.id);
    connect(nestedState, region.id, tailCard.id);
    connect(nestedState, middleCard.id, region.id);
    nestedState.arrangeGraph();
    const nestedBoxes = context.FlowV4View.canvasBoxes(nestedState).boxes;
    let crossings = 0;
    nestedState.edges().forEach(function (edge, index) {
      const from = nestedBoxes[edge.from];
      const to = nestedBoxes[edge.to];
      if (!from || !to || from === to || to.x < from.x + from.w) return;
      const routed = route(from, to, index, nestedBoxes);
      Object.keys(nestedBoxes).forEach(function (id) {
        const box = nestedBoxes[id];
        if (box === from || box === to) return;
        if (
          box.x <= from.x &&
          box.y <= from.y &&
          box.x + box.w >= from.x + from.w &&
          box.y + box.h >= from.y + from.h
        ) {
          return;
        }
        if (hits(routed.points, box)) crossings += 1;
      });
    });
    assert.equal(crossings, 0, "after arranging no forward edge slices through an unrelated node");
  }

  // ---- 9 种节点表单 / wait / 表达式模式 / 输出字段选择 --------------------
  {
    const kinds = ["task", "activity", "value", "region", "subflow", "recursion", "human", "wait", "opaque"];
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
      if (kind === "activity") {
        assert.ok(html.canvas.includes("(未选能力)"), "activity card shows the uses summary");
        assert.ok(html.inspector.includes("活动策略"), "activity has its own policy label");
        assert.ok(!html.inspector.includes("人工闸门"), "activity does not expose gate");
      }
    });

    const activityState = newState();
    const activity = activityState.addNode("activity");
    activityState.doc.setNodeField(activity.id, "uses", "http.get@1");
    activityState.selectNode(activity.id);
    assert.ok(
      activityState.render().canvas.includes("uses: http.get@1"),
      "activity card shows uses"
    );
    activityState.doc.setNodePath(activity.id, ["out"], {
      result: { $from: "/reply/body" }
    });
    activityState.selectNode(activity.id);
    activityState.openMapDialog(activity.id, "out");
    assert.ok(
      activityState.render().mapDialog.includes("/reply/title"),
      "activity out offers the provider reply fields"
    );
    activityState.closeMapDialog();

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

    // flow 级输入参数（contract.input）用表单：常用字段类型映射到共享 schema 子集。
    {
      const schemaApi = context.FlowV4Schema;
      assert.deepEqual(plain(schemaApi.inputFieldSchema("text", null, null)), { type: "string" });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("number", null, null)), { type: "number" });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("boolean", null, null)), { type: "boolean" });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("file", "path", null)), {
        type: "string",
        format: "path"
      });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("file", "uri", null)), {
        type: "string",
        format: "uri"
      });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("file", "binary", null)), {
        type: "string",
        format: "binary"
      });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("select", null, null)), {
        type: "string",
        enum: ["选项1"]
      });
      assert.deepEqual(plain(schemaApi.inputFieldSchema("multiselect", null, null)), {
        type: "array",
        items: { type: "string", enum: ["选项1"] }
      });
      const options = { type: "string", enum: ["a", "b"], title: "级别", description: "说明", default: "a" };
      assert.deepEqual(plain(schemaApi.inputFieldSchema("multiselect", null, options)), {
        type: "array",
        items: { type: "string", enum: ["a", "b"] },
        title: "级别",
        description: "说明",
        default: "a"
      });
      assert.equal(schemaApi.inputFieldKind({ type: "string", format: "url" }), "file");
      assert.equal(schemaApi.inputFieldKind({ type: "object", properties: {} }), "custom");
      assert.equal(schemaApi.inputFieldKind({ oneOf: [] }), "custom");

      const inputState = newState();
      inputState.clearSelection();
      const empty = inputState.render().inspector;
      assert.ok(empty.includes('data-action="input-schema-add"'), "flow input schema add field");
      assert.ok(
        empty.includes('data-role="input-schema-new-type"'),
        "flow input schema add row picks a type"
      );
      assert.ok(
        !empty.includes('data-path="[&quot;contract&quot;,&quot;input&quot;]"'),
        "flow input params are not a raw JSON textarea"
      );
      for (const label of ["文本", "文件", "数字", "多选", "单选", "布尔"]) {
        assert.ok(empty.includes(label), "flow input type option " + label);
      }
      inputState.updateInputSchema(function (schema) {
        schema.properties.name = { type: "string" };
        schema.properties.path = { type: "string", format: "path" };
        schema.properties.url = { type: "string", format: "uri" };
        schema.properties.bin = { type: "string", format: "binary" };
        schema.properties.count = { type: "number" };
        schema.properties.tags = { type: "array", items: { type: "string", enum: ["a", "b"] } };
        schema.properties.level = { type: "string", enum: ["low", "high"] };
        schema.properties.ok = { type: "boolean" };
        schema.properties.extra = { type: "object", properties: { n: { type: "string" } } };
        schema.properties.legacy = { type: ["string", "null"], enum: ["x", null] };
        schema.required.push("name");
        schema.additionalProperties = false;
      });
      inputState.doc.setDocPath(["contract", "input", "title"], "入口参数");
      inputState.updateInputSchema(function (schema) {
        schema.properties.name.title = "名称";
      });
      const filled = inputState.render().inspector;
      assert.ok(filled.includes('data-action="input-schema-type"'), "flow input type select");
      assert.ok(filled.includes('data-action="input-schema-key"'), "flow input field rename");
      assert.ok(filled.includes('data-action="input-schema-title"'), "flow input field title");
      assert.ok(filled.includes('data-action="input-schema-required"'), "flow input required");
      assert.ok(filled.includes('data-action="input-schema-remove"'), "flow input remove");
      assert.ok(filled.includes('data-action="input-schema-additional"'), "flow input additional");
      assert.ok(
        filled.includes('data-action="input-schema-file-source"'),
        "flow input file source selector"
      );
      assert.ok(filled.includes("文件来源"), "flow input file source label");
      assert.ok(filled.includes('data-action="input-schema-options"'), "flow input options input");
      assert.ok(filled.includes("多个选项用逗号分隔"), "flow input options hint");
      assert.ok(filled.includes('value="a, b"'), "flow input multi-select options");
      assert.ok(filled.includes("自定义 schema"), "custom schema row keeps a note");
      assert.equal(
        inputState.doc.doc.contract.input.title,
        "入口参数",
        "root schema metadata survives form edits"
      );
      assert.equal(inputState.doc.doc.contract.input.properties.name.title, "名称");
      assert.equal(inputState.doc.doc.contract.input.properties.url.format, "uri");
      assert.deepEqual(
        plain(inputState.doc.doc.contract.input.properties.extra),
        { type: "object", properties: { n: { type: "string" } } },
        "complex field schema is preserved untouched"
      );
      assert.deepEqual(
        plain(inputState.doc.doc.contract.input.properties.legacy),
        { type: ["string", "null"], enum: ["x", null] },
        "union field schema is preserved untouched"
      );
      assert.deepEqual(
        plain(inputState.doc.doc.contract.input.required),
        ["url", "name"],
        "required list keeps existing entries and adds form selections"
      );

      const rawState = newState();
      rawState.doc.setDocPath(["contract", "input"], { type: "string" });
      rawState.clearSelection();
      const rawHtml = rawState.render().inspector;
      assert.ok(
        rawHtml.includes('data-path="[&quot;contract&quot;,&quot;input&quot;]"'),
        "non-object input schema keeps the JSON textarea fallback"
      );
      assert.ok(
        !rawHtml.includes('data-action="input-schema-add"'),
        "non-object input schema does not pretend to be a field form"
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
    const defaultRow = state.render().inspector;
    assert.ok(defaultRow.includes('data-action="map-value"'), "default mode keeps one value input");
    assert.ok(
      !defaultRow.includes('data-action="map-fallback"'),
      "default mode must not render a second fallback box"
    );
    state.setMappingWhole(nodes.fetch.id, "in", "url", {
      $default: [{ $from: "/input/url" }, "fallback"]
    });
    assert.deepEqual(plain(state.doc.node(nodes.fetch.id).in.url), {
      $default: [{ $from: "/input/url" }, "fallback"]
    });
    assert.equal(
      state.saveExprDialog('{"$default": [{"$from": "/input/url"}, "n/a"]}'),
      false,
      "saving an unopened dialog is refused"
    );
    state.openExprDialog(nodes.fetch.id, "in", "url");
    assert.equal(
      state.saveExprDialog('{"$default": [{"$from": "/input/url"}, "n/a"]}'),
      true,
      "the full-value dialog replaces the whole mapping"
    );
    assert.deepEqual(plain(state.doc.node(nodes.fetch.id).in.url), {
      $default: [{ $from: "/input/url" }, "n/a"]
    });

    // 通用约束：不管映射值是哪一种形状，单个字段都只画一个值控件。
    for (const [label, value] of [
      ["field", { $from: "/input/url" }],
      ["constant", "n/a"],
      ["expression", { $add: [1, 2] }],
      ["default", { $default: [{ $from: "/input/url" }, "n/a"] }]
    ]) {
      state.setMappingWhole(nodes.fetch.id, "in", "url", value);
      const html = state.render().inspector;
      assert.equal(
        countOf(html, 'data-action="map-value"') + countOf(html, 'data-action="map-field"'),
        1,
        label + " mapping must render exactly one value control"
      );
      assert.equal(countOf(html, 'data-action="map-fallback"'), 0, label + " must not add a fallback box");
    }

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
    assert.ok(state.render().catalog.includes("持久活动"), "activity row is listed");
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

  // ---- 双击节点的去向：分组/递归进 body，子流进它引用的定义 ---------------
  {
    const state = newState();
    const region = state.addNode("region");
    assert.deepEqual(
      plain(state.doubleClickTarget(region.id)),
      { kind: "graph" },
      "double-click on a region opens its body"
    );
    const recursion = state.addNode("recursion");
    assert.deepEqual(
      plain(state.doubleClickTarget(recursion.id)),
      { kind: "graph" },
      "double-click on a recursion opens its body"
    );
    const subflow = state.addSubflowNode("child");
    assert.deepEqual(
      plain(state.doubleClickTarget(subflow.id)),
      { kind: "subflow", flow: "child" },
      "subflow double-click opens the child flow"
    );
    const blank = state.addNode("subflow");
    assert.deepEqual(
      plain(state.doubleClickTarget(blank.id)),
      { kind: "subflow", flow: "" },
      "a subflow without a picked flow still targets the slot (the editor then says why)"
    );
    const task = state.addNode("task");
    assert.equal(state.doubleClickTarget(task.id), null, "a plain task has nothing to open");
    const smuggled = state.addNode("task");
    state.doc.setNodeField(smuggled.id, "body", { nodes: [], edges: [] });
    assert.equal(
      state.doubleClickTarget(smuggled.id),
      null,
      "only region/recursion bodies are graph targets"
    );
    assert.equal(state.doubleClickTarget("missing"), null, "an unknown node has nothing to open");
    assert.ok(
      state.render().canvas.includes("双击 subflow 进入子流定义"),
      "the canvas hint mentions the subflow double-click"
    );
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
    assert.ok(html.includes('data-action="open-expr-dialog"'), "mapping row edit icon");
    assert.ok(!html.includes('title="引用参数"'), "no separate reference icon on the row");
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
      activity: ["能力需求", "输入映射", "输出映射", "活动策略", "超时（秒）", "重试"],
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
      "visual mapping entry remains on the section label"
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
    state.doc.setNodePath(node.id, ["in", "url"], { $from: "/nodes/x/out/y" });
    const fieldHtml = state.render().inspector;
    assert.ok(fieldHtml.includes('data-action="open-expr-dialog"'), "field row opens the same editor");
    state.openExprDialog(node.id, "in", "url");
    assert.ok(
      state.render().exprDialog.includes("/nodes/x/out/y"),
      "field reference is shown as JSON in the big textarea"
    );
    assert.equal(state.saveExprDialog("/input/url"), true, "a bare pointer saves as $from");
    assert.deepEqual(plain(state.doc.node(node.id).in.url), { $from: "/input/url" });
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
    assert.ok(state.render().exprDialog.includes("编辑映射值 · out"), "section mapping dialog");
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
    const draftHtml = state.render().mapDialog;
    assert.ok(draftHtml.includes("引用 /input/url"), "draft shows its source");
    // #893：草稿行与改名行同一套（一行、20px 按钮），来源只在 title 里。
    assert.ok(draftHtml.includes("fv4-map-key-edit"), "the draft reuses the rename row");
    assert.ok(draftHtml.includes("fv4-map-btn ok"), "the draft has small commit/cancel buttons");
    assert.equal(draftHtml.includes("fv4-map-draft-src"), false, "the draft has no second source line");
    assert.equal(draftHtml.includes("✕"), false, "the draft cancel uses the same × as the rows");
    assert.ok(
      draftHtml.includes('title="引用 /input/url"'),
      "the draft source stays readable in the title"
    );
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
      .split('<div class="fv4-map-item fv4-map-item-target fv4-map-key-edit"')[1]
      .split("</div>")[0];
    assert.ok(editRow.includes('data-role="map-key-edit"'), "the editing row holds the name input");
    assert.equal(editRow.includes('data-action="map-target"'), false, "an editing row is not a drop target");
    assert.equal(editRow.includes('data-wire="/input/url"'), true, "the editing row keeps its wire");
    // #890：改名行原地一行，字段图标还在，两个小按钮跟字段行的 × 同尺寸。
    assert.ok(editRow.includes('class="fv4-map-icon"'), "the rename row keeps the field icon");
    assert.ok(editRow.includes("fv4-map-btn ok"), "the commit icon is a small button");
    assert.ok(editRow.includes("fv4-map-btn danger"), "the cancel icon is a small button");
    assert.equal(editRow.includes("✕"), false, "the rename cancel uses the same × as the rows");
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
  const ids = ["fv4Editor", "fv4Head", "fv4Catalog", "fv4Canvas", "fv4Inspector", "fv4Issues", "fv4Error", "fv4File", "fv4ExprHelp", "fv4ExprBody", "fv4ExprSuggest"];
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
    if (path === "/api/v1/flows/child/definition") {
      // 双击子流节点要真去取那份定义：这条 mock 让下钻能跑到 enterSubflowDoc。
      return Promise.resolve({
        revision: "child-rev",
        definition: {
          ir: "flow/2.0",
          id: "child",
          version: "1.0.0",
          contract: {},
          interface: {},
          graph: { nodes: [{ id: "inner", kind: "value" }], edges: [] }
        }
      });
    }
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

  // ---- 改名：改 id 后保存是原地改名，不是再建一条 -------------------------
  apiCalls.length = 0;
  instance.doc.doc.id = "alpha";
  instance.doc.loadedId = "alpha";
  instance.doc.revision = "rev-alpha";
  instance.doc.revisionId = "alpha";
  instance.doc.doc.id = "beta";
  await domContext.FlowV4EditorSaveToServer();
  const renamePost = apiCalls
    .filter(function (call) {
      return call.options && call.options.method === "POST" && /\/rename$/.test(call.path);
    })
    .pop();
  assert.ok(renamePost, "renaming issues a POST to the rename endpoint");
  assert.equal(renamePost.path, "/api/v1/flows/alpha/rename", "the rename names the old id");
  assert.equal(
    renamePost.options.headers["if-match"],
    "rev-alpha",
    "the rename carries the old id's token"
  );
  const renameBody = JSON.parse(renamePost.options.body);
  assert.equal(renameBody.to, "beta", "the body names the new id");
  assert.equal(renameBody.definition.id, "beta", "the saved definition already carries the new id");
  assert.equal(
    instance.doc.loadedId,
    "beta",
    "after the rename the doc's source id is the new one"
  );
  assert.equal(instance.doc.renamed(), false);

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

  // flow 输入参数表单：新增/切类型/文件来源/选项都走同一条 DOM 事件接线。
  instance.clearSelection();
  const clickAction = function (action, parent) {
    elements.fv4Editor.listeners.click({
      target: {
        getAttribute: function (name) {
          return name === "data-action" ? action : null;
        },
        closest: function (selector) {
          return selector === "[data-action]" ? this : null;
        },
        parentElement: parent || null
      }
    });
  };
  const changeAction = function (action, key, value) {
    elements.fv4Editor.listeners.change({
      target: {
        getAttribute: function (name) {
          if (name === "data-action") return action;
          if (name === "data-key") return key;
          if (name === "data-old") return key;
          if (name === "data-type") return "string";
          return null;
        },
        type: "text",
        value: value
      }
    });
  };
  frames.length = 0;
  clickAction("input-schema-add", {
    querySelector: function (selector) {
      if (selector.indexOf("input-schema-key") >= 0) return { value: "attachment" };
      if (selector.indexOf("input-schema-new-type") >= 0) return { value: "file" };
      return null;
    }
  });
  assert.equal(frames.length, 1, "adding an input field schedules one frame");
  frames.shift()();
  assert.deepEqual(
    plain(instance.doc.doc.contract.input.properties.attachment),
    { type: "string", format: "path" },
    "new file field defaults to path source"
  );
  frames.length = 0;
  changeAction("input-schema-file-source", "attachment", "uri");
  frames.shift()();
  assert.equal(
    instance.doc.doc.contract.input.properties.attachment.format,
    "uri",
    "file source selector rewrites format"
  );
  frames.length = 0;
  clickAction("input-schema-add", {
    querySelector: function (selector) {
      if (selector.indexOf("input-schema-key") >= 0) return { value: "level" };
      if (selector.indexOf("input-schema-new-type") >= 0) return { value: "select" };
      return null;
    }
  });
  frames.shift()();
  assert.deepEqual(
    plain(instance.doc.doc.contract.input.properties.level),
    { type: "string", enum: ["选项1"] },
    "new single-select field starts with one option"
  );
  frames.length = 0;
  changeAction("input-schema-options", "level", "low, high");
  frames.shift()();
  assert.deepEqual(
    plain(instance.doc.doc.contract.input.properties.level.enum),
    ["low", "high"],
    "comma-separated options write the enum"
  );
  assert.ok(
    elements.fv4Inspector.innerHTML.includes('data-action="input-schema-options"'),
    "the reassembled inspector shows the options editor"
  );

  const reopened = domContext.FlowV4Editor.open();
  assert.ok(reopened, "editor reopens");
  assert.equal(
    reopened.doc.revision,
    null,
    "open() does not inherit the previous revision"
  );

  // ---- 双击：分组节点下钻 body，子流节点打开它引用的那份定义 --------------
  // hit: { node } 双击节点本体；再加 control 表示打在节点操作条上；inspector
  // 表示打在检查器的「选中 X」按钮上（两者都不该导航）。
  const dblclickOn = function (hit) {
    const node = {
      getAttribute: function (name) {
        if (name === "data-action") return "node";
        if (name === "data-node") return hit.node;
        return null;
      },
      closest: function (selector) {
        return selector === '[data-action]' || selector === '.fv4-canvas [data-action="node"]'
          ? this
          : null;
      }
    };
    const control = {
      getAttribute: function (name) {
        return name === "data-action" ? "enter-subflow" : null;
      },
      closest: function (selector) {
        if (selector === '[data-action]') return this;
        if (selector === '.fv4-canvas [data-action="node"]') return node;
        return null;
      }
    };
    const inspector = {
      getAttribute: function (name) {
        return name === "data-action" ? "node" : null;
      },
      closest: function () {
        return null;
      }
    };
    elements.fv4Editor.listeners.dblclick({
      target: hit.control ? control : hit.inspector ? inspector : node
    });
  };
  const drilled = reopened.addNode("region");
  dblclickOn({ node: drilled.id });
  assert.equal(reopened.graphPath.length, 1, "double-click on a region drills into its body");
  assert.ok(elements.fv4Canvas.innerHTML.includes("fv4-breadcrumb"), "the head shows the drill-down path");
  reopened.leaveGraph(0);
  const childNode = reopened.addNode("subflow");
  reopened.doc.setNodeField(childNode.id, "flow", "child");
  reopened.render();
  dblclickOn({ node: childNode.id, control: true });
  await new Promise(function (resolve) { setTimeout(resolve, 0); });
  assert.equal(
    reopened.subflowStack.length,
    0,
    "a tool-strip double-click does not navigate"
  );
  dblclickOn({ node: childNode.id, inspector: true });
  await new Promise(function (resolve) { setTimeout(resolve, 0); });
  assert.equal(
    reopened.subflowStack.length,
    0,
    "an inspector double-click does not navigate"
  );
  const bareSubflow = reopened.addNode("subflow");
  dblclickOn({ node: bareSubflow.id });
  assert.ok(
    reopened.message.includes("请先在属性面板选择子流"),
    "a blank subflow explains what to pick instead of doing nothing"
  );
  assert.equal(reopened.subflowStack.length, 0, "a blank subflow pushes no frame");
  dblclickOn({ node: childNode.id });
  await new Promise(function (resolve) { setTimeout(resolve, 0); });
  assert.equal(reopened.subflowStack.length, 1, "subflow double-click opens the child flow");
  assert.equal(reopened.doc.doc.id, "child", "the canvas switched to the child definition");
  assert.ok(
    elements.fv4Canvas.innerHTML.includes("子流 child"),
    "the head shows the subflow breadcrumb"
  );
  const leaf = reopened.addNode("value");
  dblclickOn({ node: leaf.id });
  assert.equal(reopened.subflowStack.length, 1, "double-click on a plain node opens nothing");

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
  const source = readSource(FILES.view);
  const modelSource = readSource(FILES.model);
  const broken = source.replace(".replace(/</g, '&lt;')", ".replace(/</g, '<')");
  if (broken === source) throw new Error("self-test mutation did not apply");
  const dir = mkdtempSync(join(tmpdir(), "flow-v4-editor-"));
  const brokenPath = join(dir, "view.js");
  writeFileSync(brokenPath, broken);
  const child = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
    env: Object.assign({}, process.env, { FLOW_V4_VIEW_PATH: brokenPath }),
    encoding: "utf8"
  });
  rmSync(dir, { recursive: true, force: true });
  const stderr = String(child.stderr);
  const red = stderr.includes("html.canvas");
  if (child.status === 0 || !red) {
    throw new Error("self-test: a broken escaper still passed");
  }
  // 注入测试 2：子流返回不恢复父文档，子进程必须在「parent doc restored」红。
  const interactionSource = readSource(FILES.interaction);
  const noRestore = interactionSource.replace("    this.doc = frame.doc;", "    this.doc = this.doc;");
  if (noRestore === interactionSource) throw new Error("subflow-restore mutation did not apply");
  // 注入测试 3：MCP 工具固定用 @1，子进程必须在 mcp.call@2 断言上红。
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
  const schemaSource = readSource(FILES.schema);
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
  const editorSource = readSource(join(DIR, "editor.js"));
  // 注入用例：每项只改一处源码（editor.js 或 interaction.js），子进程必须在
  // 对应断言上红。
  const mutationCases = [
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
    },
    {
      file: "view-no-backward-detour.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "backward-detour mutation did not apply",
      assertion: "the detour runs below both boxes",
      mutate: function (text) {
        return text.replace(
          "var bottom = Math.max(from.y + from.h, to.y + to.h) + 46 + stagger * 24;",
          "var bottom = from.y;"
        );
      }
    },
    {
      file: "view-no-corridor.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "corridor mutation did not apply",
      assertion: "it threads the gap instead of slicing the middle node",
      mutate: function (text) {
        return text.replace("var lane = candidates[index];", "var lane = ty;");
      }
    },
    {
      file: "view-no-vertical-clearance.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "vertical-clearance mutation did not apply",
      assertion: "the vertical run clears the box sitting in the source column",
      mutate: function (text) {
        return text.replace(
          "if (verticalBlocked(outX, sy, lane, obstacles)) continue;",
          "if (false) continue;"
        );
      }
    },
    {
      file: "view-no-frame-ports.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "frame-port mutation did not apply",
      assertion: "an expanded container keeps its out port so an edge can start from the frame",
      mutate: function (text) {
        return text.replace("framePorts(node, frame) +", "'' +");
      }
    },
    {
      file: "view-no-boxes-wiring.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "boxes-wiring mutation did not apply",
      assertion: "the canvas hands the boxes to the router",
      mutate: function (text) {
        return text.replace(
          "var route = edgeRoute(from, to, index, boxes);",
          "var route = edgeRoute(from, to, index, {});"
        );
      }
    },
    {
      file: "interaction-body-gap.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "body-gap mutation did not apply",
      assertion: "body columns keep the same 190 + 110 rhythm as the top level",
      mutate: function (text) {
        return text.replace("var gap = { x: 110, y: 64 };", "var gap = { x: 40, y: 64 };");
      }
    },
    {
      file: "interaction-folded-frame-size.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "folded-size mutation did not apply",
      assertion: "a folded container takes one card in the layout",
      mutate: function (text) {
        return text.replace(
          "sizes[node.id] = self.doc.isFolded(node.id)",
          "sizes[node.id] = false"
        );
      }
    },
    {
      file: "interaction-fit-current-graph.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "fit-visible mutation did not apply",
      assertion: "the fitted viewport keeps every visible node on screen",
      mutate: function (text) {
        return text.replace(
          "var ids = this.visibleNodeIds();",
          "var ids = (this.graph().nodes || []).map(function (node) { return node.id; });"
        );
      }
    },
    {
      file: "interaction-no-barycenter.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "barycenter mutation did not apply",
      assertion: "barycenter ordering untangles the two crossing edges",
      mutate: function (text) {
        return text.replace(
          "sequence[forwardIndex] = reorder(sequence[forwardIndex], preds);",
          "sequence[forwardIndex] = sequence[forwardIndex];"
        );
      }
    },
    {
      file: "view-no-frame-box.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "frame-box mutation did not apply",
      assertion: "an edge out of an expanded container leaves from the frame edge",
      mutate: function (text) {
        return text.replace("box.w = frame.w;", "box.w = box.w;");
      }
    },
    {
      file: "interaction-no-frame-size.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "frame-size mutation did not apply",
      assertion: "a sibling clears the whole container frame",
      mutate: function (text) {
        return text.replace(
          "              w: Math.max(190, inner.size.w + pad * 2),\n              h: inner.size.h + pad * 2 + header\n",
          "              w: 190,\n              h: 64\n"
        );
      }
    },
    {
      file: "view-no-frame.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "frame mutation did not apply",
      assertion: "an expanded container draws its frame",
      mutate: function (text) {
        return text.replace("return containerFrameSvg(state, frame);", "return '';");
      }
    },
    {
      file: "interaction-no-fold.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "fold mutation did not apply",
      assertion: "a folded container drops its frame",
      mutate: function (text) {
        return text.replace(
          "return this.doc.setFolded(id, !this.doc.isFolded(id));",
          "return false;"
        );
      }
    },
    {
      file: "model-drops-folded.js",
      env: "FLOW_V4_MODEL_PATH",
      source: modelSource,
      mutation: "folded-layout mutation did not apply",
      assertion: "the folded id is kept in layout.folded",
      mutate: function (text) {
        return text.replace("key !== 'folded'", "key !== 'folded-dropped'");
      }
    },
    {
      file: "interaction-no-frame-drag.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "frame-drag mutation did not apply",
      assertion: "dragging an expanded container drags its children with it",
      mutate: function (text) {
        return text.replace(
          "if (isObject(node.body) && !this.doc.isFolded(id)) {",
          "if (false) {"
        );
      }
    },
    {
      file: "view-no-expression-line.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "expression-line mutation did not apply",
      assertion: "a single-expression out shows the expression",
      mutate: function (text) {
        return text.replace(
          "if (expression) return 'out: ' + expression;",
          "if (false) return '';"
        );
      }
    },
    {
      file: "view-no-input-schema.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "input-schema mutation did not apply",
      assertion: "flow input schema add field",
      mutate: function (text) {
        return text.replace('data-action="input-schema-add"', 'data-action="none"');
      }
    },
    {
      file: "view-no-output-line.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "output-line mutation did not apply",
      assertion: "the second line lists output fields",
      mutate: function (text) {
        return text.replace("truncate(outputFieldLine(node), 30)", "truncate('', 30)");
      }
    },
    {
      file: "view-no-minimap.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "minimap mutation did not apply",
      assertion: "the minimap draws one box per node",
      mutate: function (text) {
        return text.replace("minimapSvg(state, boxes) +", "'' +");
      }
    },
    {
      file: "editor-no-subflow-dblclick.js",
      mutation: "subflow-dblclick mutation did not apply",
      assertion: "subflow double-click opens the child flow",
      mutate: function (text) {
        // 只掐掉「有 flow 时真的进去」，空子流的提示照旧走，好让红点落在
        // 这条断言上而不是前一条。
        return text.replace(
          "      enterSubflow(target.flow);",
          "      if (target.flow) return;\n      enterSubflow(target.flow);"
        );
      }
    },
    {
      file: "editor-dblclick-anywhere.js",
      mutation: "dblclick-guard mutation did not apply",
      assertion: "a tool-strip double-click does not navigate",
      mutate: function (text) {
        return text.replace(
          "if (event.target.closest('[data-action]') !== node) return;",
          "if (false) return;"
        );
      }
    },
    {
      file: "interaction-no-subflow-dblclick.js",
      env: "FLOW_V4_INTERACTION_PATH",
      source: interactionSource,
      mutation: "subflow-target mutation did not apply",
      assertion: "subflow double-click opens the child flow",
      mutate: function (text) {
        return text.replace("if (node.kind === 'subflow') {", "if (false) {");
      }
    },
    {
      file: "view-no-activity-summary.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "activity-summary mutation did not apply",
      assertion: "activity card shows the uses summary",
      mutate: function (text) {
        return text.replace(
          "if (node.kind === 'activity') return node.uses ? 'uses: ' + node.uses : '(未选能力)';",
          "if (false) return node.uses ? 'uses: ' + node.uses : '(未选能力)';"
        );
      }
    },
    {
      file: "view-no-activity-reply.js",
      env: "FLOW_V4_VIEW_PATH",
      source: source,
      mutation: "activity-reply mutation did not apply",
      assertion: "activity out offers the provider reply fields",
      mutate: function (text) {
        return text.replace(
          "if (section === 'out' && (node.kind === 'task' || node.kind === 'activity' || node.kind === 'human')) {",
          "if (section === 'out' && (node.kind === 'task' || node.kind === 'human')) {"
        );
      }
    },
    {
      file: "schema-no-activity-label.js",
      env: "FLOW_V4_SCHEMA_PATH",
      source: schemaSource,
      mutation: "activity-label mutation did not apply",
      assertion: "activity row is listed",
      mutate: function (text) {
        return text.replace("    activity: '持久活动',", "    activity: '能力调用',");
      }
    }
  ];
  mutationCases.forEach(function (item) {
    const base = item.source || editorSource;
    const mutated = item.mutate(base);
    if (mutated === base) throw new Error(item.mutation);
    const path = join(dir2, item.file);
    writeFileSync(path, mutated);
    const env = Object.assign({}, process.env);
    env[item.env || "FLOW_V4_EDITOR_PATH"] = path;
    const run = spawnSync(process.execPath, [fileURLToPath(import.meta.url)], {
      env: env,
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
  if (noMapEntryRun.status === 0 || !String(noMapEntryRun.stderr).includes("visual mapping entry")) {
    throw new Error("self-test: missing map reference entry still passed");
  }
  if (noFromRun.status === 0 || !String(noFromRun.stderr).includes("expression reference has $from")) {
    throw new Error("self-test: missing expression reference still passed");
  }
  if (noExprButtonRun.status === 0 || !String(noExprButtonRun.stderr).includes("mapping row edit icon")) {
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
