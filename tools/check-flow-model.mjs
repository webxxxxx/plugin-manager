#!/usr/bin/env node
// #626: 编辑器纯逻辑层的回归测试。model.js 不碰 DOM，直接在 vm 里跑。
//
//   node tools/check-flow-model.mjs
//
// 只覆盖投影与操作栈：buildView 的全引用画边、端口推导、值节点/孤立节点，
// 以及 FlowDoc 的 move/undo/redo。画布交互仍由 check-console 守着。
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const FILE = resolve(ROOT, "src/assets/console/modules/editor/model.js");
const context = vm.createContext({ console });
vm.runInContext(readFileSync(FILE, "utf8"), context, { filename: FILE });
const { FlowDoc, buildView } = context.FlowModel;

const targets = [
  {
    service: "svc",
    capability: "version",
    kind: "core",
    inputSchema: { type: "object", properties: {} },
    outputSchema: { type: "object", properties: { version: { type: "string" } } }
  }
];

function flow(steps, extra = {}) {
  return {
    schema: 1,
    id: "demo",
    version: "1.0.0",
    desc: "test",
    flow: Object.assign({ steps }, extra)
  };
}

// 30 节点链：节点、边、entry/sinks 都对。
{
  const steps = [];
  for (let i = 0; i < 30; i += 1) {
    steps.push({ id: "s" + i, target: "svc.version", needs: i ? ["s" + (i - 1)] : [] });
  }
  const definition = flow(steps, {
    capability: { name: "run", desc: "d", output: "s29", effect: "read", idempotent: true }
  });
  const view = buildView(definition, targets);
  assert.equal(view.nodes.length, 30, "30 nodes");
  assert.equal(view.edges.length, 29, "29 needs edges");
  assert.equal(view.entry, "s29");
  assert.equal(view.sinks.join(","), "s29");
  assert.equal(view.nodes[0].position.x >= 16, true);
}

// 引用不只在 input：output 与 when 里的 /steps 也要画边。
{
  const definition = flow([
    { id: "a", target: "svc.version" },
    { id: "b", target: "svc.version", needs: ["a"], when: { $from: "/steps/a/status" } },
    {
      id: "c",
      target: "svc.version",
      needs: ["a"],
      output: { v: { $from: "/steps/a/output/version" } }
    }
  ]);
  const view = buildView(definition, targets);
  const pairs = view.edges.map((edge) => edge.from + "->" + edge.to).sort();
  assert.equal(pairs.join(","), "a->b,a->c", "when and output refs are edges: " + pairs);
  assert.equal(view.nodes[0].output[0].key, "version");
  assert.equal(view.nodes[2].output[0].key, "v", "output mapping wins over target ports");
}

// 值节点和孤立节点都是合法的，不需要 start/end。
{
  const definition = flow([
    { id: "iso", target: "svc.version" },
    { id: "value", output: { ok: true } }
  ]);
  const view = buildView(definition, targets);
  assert.equal(view.nodes.length, 2);
  assert.equal(view.edges.length, 0);
  assert.equal(view.nodes[1].isValue, true);
  assert.equal(view.nodes[1].kind, "value");
  assert.equal(view.sinks.slice().sort().join(","), "iso,value");
}

// 悬空引用变成 issue，而不是悄悄丢掉。
{
  const definition = flow([
    { id: "a", target: "svc.version", when: { $from: "/steps/missing/status" } }
  ]);
  const view = buildView(definition, targets);
  assert.equal(view.issues.length, 1);
  assert.equal(view.issues[0].code, "ref.missing");
}

// FlowDoc：move/undo/redo 与顶层 layout。
{
  const definition = flow([{ id: "a", target: "svc.version" }]);
  const doc = new FlowDoc(definition, "sha256:rev");
  doc.move("a", 120, 240);
  assert.equal(doc.definition.layout.positions.a.x, 120);
  assert.equal(doc.definition.layout.positions.a.y, 240);
  assert.equal(doc.dirty, true);
  assert.equal(doc.revision, "sha256:rev");
  doc.undo();
  assert.equal(doc.definition.layout === undefined || doc.definition.layout.positions.a === undefined, true);
  doc.redo();
  assert.equal(doc.definition.layout.positions.a.x, 120);
  assert.equal(doc.definition.layout.positions.a.y, 240);
  assert.equal(doc.definition.flow.steps.length, 1, "layout does not touch flow");
}

// FlowDoc：connect 写 input $from + needs，removeStep 清引用与布局。
{
  const definition = flow([
    { id: "a", target: "svc.version" },
    { id: "b", target: "svc.version" }
  ]);
  const doc = new FlowDoc(definition);
  doc.connect("a", "b", { key: "v", whole: false });
  const b = doc.step("b");
  assert.equal(b.needs.join(","), "a");
  assert.equal(b.input.v.$from, "/steps/a/output/v");
  doc.removeStep("a");
  assert.equal(doc.step("a"), null);
  assert.equal(doc.step("b").needs.length, 0);
  assert.equal(doc.step("b").input.v, undefined);
}

console.log("flow-model: ok");
