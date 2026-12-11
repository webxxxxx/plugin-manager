# 能不能用 flowgram.ai 的 fixed layout 重做 flow 编辑器（保持 flow/2.0 做导入导出格式）

> 调研日期：2026-12-11（Asia/Shanghai）。所有外部 URL 的访问日期均为 2026-12-11。
>
> 触发问题（维护者原话）：「研究一下，能不能这个编辑器改造我们的
> https://github.com/bytedance/flowgram.ai/tree/main/apps/demo-fixed-layout ，
> 导出和导入的格式用我们 ir，主要是他们的流程图表达能力强可读性强，像 switch、if、loop、
> trycatch 可读性很强」。
>
> 范围：语义可往返性、可读性缺口归属、引入引擎的成本、备选方案、推荐与 spike。
>
> 方法：只读一手来源。flowgram 侧读 GitHub 仓库源码（`gh api` / `raw.githubusercontent.com`
> 取 main 分支原文）、官方文档的 mdx 原文（`apps/docs/src/**.mdx`，与线上
> <https://flowgram.ai> 同一份）、npm registry 元数据与 `bundlephobia` 体积数据。仓库侧读
> `docs/specs/2026-12-07-flow-ir-and-runtime.md`、`docs/specs/2026-12-08-flow-v4-final-requirements.md`、
> ADR-0057/0059/0060、`src/flow/doc.rs`、`src/flow/validate.rs`、`src/assets/console/modules/editor-v4/*`、
> `tools/assemble-console.mjs`、`tools/minify-static.mjs`、`build.rs`。
>
> 判定约定沿用本目录惯例：**凡推断标「推断」，凡没取到原文标「未确认」**。
> 本文只做研究，不改我们的 IR、不写生产代码。

---

## 0. 结论

**有条件可行，但不建议现在整体替换。**

一句话理由：**flowgram 的 fixed layout 文档是「树」，我们的 `flow/2.0` 是「节点 + 边」的图**。
flowgram 的有向连线由树结构隐含推导——`FlowDocumentJSON` 只有 `nodes`，边的唯一表达方式是
「同一个 block 里的兄弟顺序」和「split 节点的 `blocks` 分支」
（[flow.ts:14-24](https://github.com/bytedance/flowgram.ai/blob/main/packages/canvas-engine/document/src/typings/flow.ts)，
[docs: loading](https://github.com/bytedance/flowgram.ai/blob/main/apps/docs/src/en/guide/fixed-layout/load.mdx)）。
我们的 IR 里，条件全在边上（spec 原文「节点**没有** `when`；条件全在边上」，
`docs/specs/2026-12-07-flow-ir-and-runtime.md:289`），汇合语义由目标节点的 `join`
（`all`/`any`/`quorum`/`best_effort`/`no_failure`）决定，错误分流是 `on: failure` 的**任意边**
（`src/flow/doc.rs:517-538`）。把这些投影到树上，只有在「每张图是串并联 + 只走 `success`
边 + `join` 恒为 `all` + 不用 `port`」这个子集里才无损；一旦超出，要么丢信息，要么得出两套
真值（树上画的 ≠ IR 里写的）。

更关键的是维护者举的四个可读性例子，**三个至少部分是 IR 问题**（只有 loop 是纯编辑器问题）：

| 想要 | 我们 IR 有吗 | 换 flowgram 能拿到吗 |
|---|---|---|
| `loop` | **有**（`region.mode=loop`，外加 `recursion` 与 `map` 三种循环） | 能，但今天我们的画布也能——只是画成了「一个节点 + 双击进 body」 |
| `if` | 半有：条件边 + `join`，但没有「分支」这个构造 | 能画，但要靠**启发式**把「同一源的 N 条 `when` 边」猜成 if；猜错就是假可读 |
| `switch` | **没有**：没有 case 集合、没有互斥/兜底声明 | 同上，只能猜 |
| `try/catch` | **没有**：`on_error: fail / continue` 是**单个节点**的属性，没有「一段 block 的错误作用域」 | 不能——IR 表达不出「try 住这三步」，任何编辑器都画不出来 |

所以：**换引擎拿到的可读性上限，被 IR 的语义面卡住**；而换引擎的代价是 3–4 倍的页面体积、
一条今天不存在的 npm 构建链、以及一套 React 运行时。建议的路线见 §8：**先把 IR 的分支与
异常作用域补齐（c），再用容器语法在现有 SVG 画布上呈现（b）**；flowgram 作为视觉语法的参照与
一个对照 spike，不进依赖。

---

## 1. 判定口径

「可行」在本报告里指三件事同时成立：

1. **语义可往返**：`IR → 编辑器文档 → IR` 之后，除 `layout` 之外逐字节可比；或者所有不可表达
   之处都能**显式报错**而不是静默丢（这是本仓库既有立场：ADR-0059 §2「不认识的字段由校验报
   `flow.schema`，而不是静默丢」，`docs/adr/0059-editor-model-and-mapping-layer.md:54-55`）。
2. **可读性真的提升**：switch/if/loop/try-catch 在画布上一眼能读出边界与分支，而不是靠标签。
3. **成本可接受**：既有单页嵌入方式、体积、许可、维护面都能扛住（见 §6）。

一条额外硬边界：本仓库的控制台是**一个静态页**，`build.rs` 把
`src/assets/static/index.html` gzip 后 `include_bytes!` 嵌进 Rust 二进制
（`build.rs:39-61`）。所以「在 Rust 里跑一个 JS 引擎」这种方案不在讨论范围，只有「页面里跑 JS」。

---

## 2. 我们这边的事实（决定上限）

### 2.1 IR 的语义面

节点 8 种，`src/flow/doc.rs:232-243`，kind 字符串见 `doc.rs:263-274`：
`task` / `value` / `region` / `subflow` / `recursion` / `human` / `wait` / `opaque`。

公共字段 `NodeCommon`（`doc.rs:277-290`）：`id`、`join`、`on_error`、`extensions`、以及收口未知
字段的 `extra`（加载期拒绝，注释在 `doc.rs:286-289`）。

`region`（`doc.rs:313-347`）不是「容器节点」这么简单，它有四种 mode：

| mode | 语义（spec `2026-12-07-flow-ir-and-runtime.md:217-224`） | 字段 |
|---|---|---|
| `sequence` | body 一次 | — |
| `parallel` | body 根节点并行 | — |
| `map` | 对 `over` 每项跑一次 body | `max`、`parallel`、`max_failures` |
| `loop` | 重复 body | `max`、`until`、`state`、`interval_ms` |

`loop` 区域**必须有 `until`**，否则加载期报 `flow.region.until`（`src/flow/validate.rs:508-520`）。

`recursion`（`doc.rs:359-400`）：`mode: iterate | recurse`，恰好一条 self-edge
（`validate.rs:447-458` 校验「iterate 的终止条件只能写一处：until 或 self-edge.when」）。

边（`doc.rs:517-538`）：`from`、`to`、`on`、`when`、`port`。`on` 四种：
`success`（默认）/ `failure` / `skipped` / `settled`。`join` 五种
（`doc.rs:540-549`）。准入规则在 spec §6（`:293-310`），两条硬约束值得记住：
`no_failure` + `failure` 边加载期拒绝；`all` + 非 success 边加载期拒绝。

`layout` 是 `Option<Value>`（`doc.rs:33`），spec 明说「编辑器坐标；不参与哈希」（spec `:106`），
编辑器把它规范成 `layout.positions.<id> = {x, y}`（`editor-v4/model.js:48-64`），
`contentJSON()` 去掉 `layout`/`meta`/`extensions`（`model.js:144-147`）。

**根事实：IR 是「图的树」**——每张图（含每个 region/recursion 的 body）都是 `{nodes, edges}` 的
DAG，图的根节点没有入边，图内只允许 recursion 自环（spec `:274-291`）。节点 id 全定义唯一，
包括 body 内（spec `:180`；`validate.rs:1246` 有对应用例）。

### 2.2 四个可读性构造，逐条对 IR 原文

- **loop：有。** `region.mode=loop`（spec `:222`）+ `until`；`recursion.iterate`（spec `:360-375`）；
  `region.map`（spec `:221`）。三种循环都在 IR 里，且 runtime 有对应（spec §4.3、§9.3）。
- **if：有「条件边」，没有「if」。** 条件挂在边上，互斥性、穷尽性都没有声明，任何数量的
  `when` 边都合法；`if` 是读图读出来的，不是文档里写着的。
- **switch：没有。** IR 里没有任何「case 集合 / 默认分支 / 互斥」构造；`port` 是「受校验的命名
  标签」（spec `:287`），语义是数据出口标签，不是分支分组。`validate.rs` 里也没有任何
  「同一源的 when 必须互斥」之类的规则。
- **try-catch：没有。** `on_error: fail|continue`（`doc.rs:282-283`、spec `:329-334`）是**节点
  级**属性；错误分支的官方写法是「join: best_effort + on: failure」，即「一条失败边 + 一个
  best_effort 汇合」，**没有作用域**：无法表达「这三步里任何一步失败都走这条路」。
  这是 IR 的语义缺口，不是渲染缺口。

### 2.3 今天的编辑器怎么画

- 三个文件分工：`view.js` 出字符串、`interaction.js` 纯状态机、`editor.js` 碰 DOM
  （ADR-0060 §1，`docs/adr/0060-editor-canvas-and-interaction.md:26-32`）。
- 画布是 SVG，节点固定 190×64，边是三次贝塞尔（`editor-v4/view.js:8-9`、`:87-116`）。
- **位置来自 `layout.positions`，没有布局引擎**：取不到位置就用网格兜底
  （`view.js:59-68`）。
- **region / recursion 的 body 靠「双击下钻」看，不是容器框**：ADR-0060 §3
  「region / recursion 双击进入 body，面包屑回根图」（`0060:52-54`）；`view.js` 里就是
  `data-action="enter-body"` 按钮与 `leave-graph` 面包屑（`view.js:141-176`、`:753-756`）。
- 分支只表现为「边上挂 `when` 三个字母的标签」（`view.js:275-276`），`on`/`port` 只在属性面板里
  （`view.js:1610-1630`）。
- 没有 undo/redo（ADR-0060 §3 末，「无 undo/redo：P2-B 不做历史栈」，`0060:57`）。

规模（本机实测，2026-12-11）：

| 文件 | 行 | 字节 |
|---|---|---|
| `editor-v4/view.js` | 2015 | 80,423 |
| `editor-v4/editor.js` | 1899 | 74,049 |
| `editor-v4/interaction.js` | 1236 | 45,215 |
| `editor-v4/validate.js` | 863 | 34,830 |
| `editor-v4/mapping.js` | 535 | 20,962 |
| `editor-v4/model.js` | 499 | 18,429 |
| `editor-v4/schema.js` | 309 | 13,364 |
| `editor-v4/util.js` | 73 | 2,641 |
| `editor-v4/editor.css` | 296 | 27,391 |
| 合计（含 css） | 7725 | 317,304 |
| 另：只读运行图 `flows/run-canvas.js` | 740 | 30,024 |

### 2.4 页面是怎么生成的（这是「引入 React」的真正门槛）

- 源码按 `src/assets/console/console.manifest.json` 的顺序**拼接**：`styles` / `body` / `scripts`
  三段 marker 注入薄壳，脚本是**普通 JavaScript**，不是 ES module
  （`tools/assemble-console.mjs:1-14`）。
- 压缩器是**手写的、零第三方依赖**（`tools/minify-static.mjs:13-14`），它有三条会咬人的约束：
  1. 拒绝带属性的 `<script>`：`index.html has a <script> with attributes`（`minify-static.mjs:134-141`）。
     即 `type="module"`、`src=`、`defer` 全部走不通。
  2. 「压缩」后的脚本必须是单行——出现换行就**报错**（`minify-static.mjs:121-123`），
     块注释也直接失败。
  3. 它的正则/除法判定写明只对「本页这种代码」成立：`This page only has the former.`
     （`minify-static.mjs:98-108`）。把一份第三方 minified bundle 再喂一遍，**可能被改坏**，
     而且改坏了不会报错。
- `build.rs` 只认 `src/assets/static/` 下的产物，文本 gzip 后 `include_bytes!`
  （`build.rs:39-61`）；仓库里**没有** `package.json` / lockfile / `node_modules`（本机 `ls` 实测）。

结论：要把 React + flowgram 放进来，必须新增一条「npm 构建 → 产出一个自包含 IIFE → 绕过（或改造）
手写压缩器 → 进 `src/assets/static/`」的链路。这不是「装个包」的代价。

### 2.5 保存/版本语义已经有既定形状

`PUT /api/v1/flows/{id}/definition` 要带 `If-Match`（GET 返回的 `revision`），
`src/face/api/flow.rs:191-217`；store 层「替换已有定义必须带 revision：不带令牌的写入会静默覆盖
别人的改动」，`src/flow/store.rs:162`、`:356-362`。控制台已经接上
（`editor-v4/editor.js:1791` 设 `if-match`，`:1683-1686` 注释「revision 只属于这一次打开」）。
任何新引擎都要把这个 seam 重新接一遍，且不能让它自己偷偷自动保存。

### 2.6 现有语料有多富

`samples/` 与 `tests/` 下真正带 `"ir": "flow/2.0"` 的文档只有 5 份（`samples/flows/*.json` 3 份 + `tests/fixtures/*.json` 2 份）。
逐份看去：`aggregate.flow.json` 是 `region(parallel)` 包 `recursion(iterate)`、再串 `region(sequence)`、
`recursion(iterate)`、`subflow`、`human`、`wait`——**全是树/串并联 + 自环，没有一条 `when` 边、
没有一条 `failure` 边、没有一个 `join`**；`fib.flow.json` 是一个 `recursion(recurse)` + 自环。
`validate.rs` 的内联用例里 `"when"` 只出现 1 次、`"on": "failure"` 1 次、`"join"` 3 次。

这条事实很重要：**我们自己的样本会骗人**。它们在固定布局里 100% 可投影，但这只说明语料贫乏，
不说明语义等价（见 §4）。

---

## 3. flowgram 这边的一手事实

### 3.1 许可、框架、版本、活跃度

| 项 | 事实 | 来源 |
|---|---|---|
| 许可 | **MIT**，「Copyright (c) 2025 Bytedance Ltd. and/or its affiliates」 | 仓库 `LICENSE`（<https://github.com/bytedance/flowgram.ai/blob/main/LICENSE>）、`gh api repos/bytedance/flowgram.ai` 的 `license.spdx_id = MIT` |
| 框架 | **React（硬要求）**：`peerDependencies` 为 `react >=16.8`、`react-dom >=16.8`；客户端包只有 `editor` / `fixed-layout-editor` / `free-layout-editor` / `playground-react` 四个，**没有 Vue 绑定** | `npm view @flowgram.ai/fixed-layout-editor peerDependencies`；仓库 `packages/client/*` 目录 |
| 样式 | `styled-components >=5`（peer） | 同上、`npm view @flowgram.ai/fixed-semi-materials peerDependencies` |
| demo 额外依赖 | `@douyinfe/semi-ui` ^2.80、`@douyinfe/semi-icons`、`lodash-es`、`nanoid`、`@rsbuild/*`（构建）、`typescript`、`less` | `apps/demo-fixed-layout/package.json` |
| 版本 | `@flowgram.ai/*` 当前 **1.0.16**；npm 上共 151 个版本（从 `0.1.0-alpha.2` 起） | `npm view @flowgram.ai/fixed-layout-editor version versions` |
| 发布节奏 | 2026-06-08 v1.0.12 → 2026-08-12 v1.0.13 → 2026-08-20 v1.0.14 → 2026-10-13 v1.0.16 | `gh api repos/bytedance/flowgram.ai/releases` |
| 活跃度 | 8,647 stars，最后 push 2026-11-16，默认分支 main | `gh api repos/bytedance/flowgram.ai` |
| 厂商立场 | README 自己的功能表：「Fixed layout canvas where nodes can be dragged to specified positions, **with support for compound nodes like branches and loops**」；但 `create-app` 那一步写「We recommend choosing the `Free Layout Demo ⭐️` template」 | `README.md:87`、`README.md:70` |

### 3.2 文档模型：树，不是图（决定性事实）

```ts
// packages/canvas-engine/document/src/typings/flow.ts:14-24
export interface FlowNodeJSON {
  id: string;
  type?: FlowNodeBaseType | FlowNodeSplitType | FlowNodeType;
  data?: Record<string, any>;
  meta?: FlowNodeMeta;
  blocks?: FlowNodeJSON[];   // 子节点
}
export type FlowDocumentJSON = { nodes: FlowNodeJSON[] };
```

- **没有 `edges` 数组**。官方文档也这么写：「Canvas document data uses a **tree structure** that
  supports nesting」「`blocks` 数组 节点分支」
  （`apps/docs/src/en/guide/fixed-layout/load.mdx:5-23`）。
- 序列化：`document.toJSON()` 返回 `{ nodes: this.root.toJSON().blocks }`
  （`packages/canvas-engine/document/src/flow-document.ts:465-472`）；往返性有专门用例
  （`__tests__/flow-document-serialization.test.ts:11-57`，断言拖动后 `toJSON()` 等于期望树）。
  **往返稳定**——但稳定的是树。
- 对照：**free layout 才是图**，且带 port：
  `WorkflowJSON = { nodes: WorkflowNodeJSON[]; edges: WorkflowEdgeJSON[] }`
  （`packages/canvas-engine/free-layout-core/src/typings/workflow-json.ts:10-13`），
  `WorkflowEdgeJSON = { sourceNodeID, targetNodeID, sourcePortID?, targetPortID?, data? }`
  （`.../typings/workflow-edge.ts:9-15`）。
- **连线和 port 是 free layout 的概念**：官方文档两页标题直接把范围写死了——`# Free Layout Lines`
  （`apps/docs/src/en/guide/advanced/lines.mdx:1-3`）、`# Ports`「Add `defaultPorts` to node
  declaration」（`apps/docs/src/en/guide/free-layout/port.mdx:1-10`）。

一句话：**「可读性强」和「能表达我们的 IR」在 flowgram 里是两个互斥的引擎**。fixed layout 长得像
我们想要的流程图，文档形状却和 IR 相反；free layout 的文档形状几乎和 IR 同构，但画出来就是今天
这种「自由画布 + 连线」，正是维护者嫌不好读的那个东西。

### 3.3 内建复合节点（fixed layout 的真正卖点）

fixed layout 的内核自带复合节点，不是 demo 里现凑的：

- `dynamicSplit` / `staticSplit` / `simpleSplit`（`flow.ts:48-52`）：分支节点，`blocks` 是互斥分支。
- `loop`：`LoopRegistry` 把 `json.blocks` 变成「循环体」，自己再插一堆隐藏节点
  （`$blockIcon$`、`$inlineBlocks$`、`$loopLeftEmpty$`、`$loopRightEmpty$`）
  （`packages/canvas-engine/fixed-layout-core/src/activities/loop.ts:30-117`）。
- `tryCatch`：结构写在注释里——`tryCatch → tryBlock → catchInlineBlocks → catchBlock × N`
  （`.../activities/try-catch.ts:27-70`，结构注释 `:33-49`）。即 **N 个 catch 分支，块级捕获**。
- `break`（分支结束，`flow.ts:37`）、`slot` / `slotBlock`（插槽，demo 的 agent 用它）、
  `multiInputs` / `multiOutputs`。
- 复合节点「支持自定义连线」的能力就是 `FlowNodeRegistry.getLabels`（线标签）与
  `getInputPoint` / `getOutputPoint`，`loop.ts:118-170` 是最完整的例子。

demo 的 switch/if/loop/trycatch 是在这套原语上**自己注册**的节点类型，不是引擎的语义：

| demo 节点 | 实现方式 | 来源 |
|---|---|---|
| `switch` | `extend: FlowNodeSplitType.DYNAMIC_SPLIT`，`blocks` = 若干 `case` + 一个 `caseDefault` | `apps/demo-fixed-layout/src/nodes/switch/index.ts` |
| `if` | `extend: FlowNodeSplitType.STATIC_SPLIT`，`blocks` = `ifBlock`（true/false） | `.../nodes/if/index.ts` |
| `loop` | 普通节点，`meta.expandable:false`，body 走引擎的 loop 结构 | `.../nodes/loop/index.ts` |
| `tryCatch` | `blocks` = `tryBlock` + `catchBlock`，catch 上挂一个 boolean `condition` | `.../nodes/trycatch/index.ts` |

**「switch 的条件」不是引擎的边条件，而是 `case` 这个 block 节点 `data.inputsValues.condition` 里
的一个表单值**（见 `switch/index.ts` 的 `onAdd`）。也就是说，可读性来自「文档里有一个 case 容器」，
而不是「引擎懂条件分支语义」。

### 3.4 扩展缝（做映射要用到的每一处）

| 缝 | 位置 | 能不能承载我们的 IR |
|---|---|---|
| 节点类型注册 | `nodeRegistries: FlowNodeRegistry[]`（`type` / `extend` / `meta` / `formMeta` / `onAdd`） | 能：8 种 kind 就是 8 个 registry |
| 节点渲染 | `materials.renderDefaultNode`（demo 用 `BaseNode`） | 能 |
| 节点表单 | `formMeta` + `<Field name>` / `form.render()` | 能，但见下面的值模型问题 |
| 线标签 | `getLabels(transition)`（`loop.ts:118-143` 示范） | 只能给**结构线**贴标签：`on`/`when` 能画成文字，但那条线是「兄弟相邻」的线，不是任意边 |
| **导入导出钩子** | `fromNodeJSON(node, json)` / `toNodeJSON(node, json)`，`apps/demo-fixed-layout/src/hooks/use-editor-props.ts:94-105` | **这是唯一正经的映射缝**。但它是**逐节点**的，签名里没有边——它无法凭空造出 IR 的边表 |
| 文案/i18n | `materials.renderTexts`（demo 覆盖了 `loop-end-text` / `try-start-text` / `catch-text` 等，`use-editor-props.ts:200-206`）；`@flowgram.ai/i18n` 在依赖闭包里 | 能；但中文要自己覆盖这些 key |
| 只读态 | `readonly` / `readonly` 工具条组件（`.../components/tools/readonly.tsx`） | 能，运行图可复用 |
| 插件 | `createMinimapPlugin` / `createGroupPlugin` / `createPanelManagerPlugin` / `createDownloadPlugin` / `createClipboardPlugin` | 按需 |
| **值/变量模型** | demo 的节点数据是 `inputsValues?: Record<string, IFlowValue>`（`src/typings/node.ts`），`IFlowValue` 来自 `@flowgram.ai/form-materials`（`{type: 'constant' / 'ref' / 'template', content}`） | **不匹配**：我们的表达式是 `{"$from": "/nodes/x/out"}` + 算子树（ADR-0059 §4，`0059:63-80`）。要么把 ours ↔ IFlowValue 双向翻译，要么放弃 form-materials 的值控件自己写表单 |
| 端口 | 只有 free layout 有 `defaultPorts` | fixed layout 下 `port` 只能退化成 data 字段 |

### 3.5 体积

引擎本体很小，重的是依赖闭包和它绑定的 UI 套件。

| 度量 | 数值 | 来源 |
|---|---|---|
| `@flowgram.ai/fixed-layout-editor@1.0.16` 发布产物 `dist/index.js` | 26.5 KiB（ESM 23.4 KiB） | jsDelivr data API：`https://data.jsdelivr.com/v1/package/npm/@flowgram.ai/fixed-layout-editor@1.0.16` |
| 同上，**min / gzip（含其声明依赖）** | **679,162 B / 192,979 B** | bundlephobia：`https://bundlephobia.com/api/size?package=@flowgram.ai/fixed-layout-editor@1.0.16` |
| 从该包出发的 npm 依赖闭包 | **52 个包、18.16 MiB unpacked** | 本机按 `registry.npmjs.org` 元数据递归遍历（脚本逻辑见本文附注） |
| `react-dom@18.3.1` | 132,848 B min / 42,642 B gzip | bundlephobia |
| `styled-components@5.3.11` | 33,391 / 13,158 | bundlephobia |
| `@flowgram.ai/form-materials@1.0.16` | 369,526 / 39,754 | bundlephobia |
| `@flowgram.ai/fixed-semi-materials@1.0.16` | 129,870 / 10,810 | bundlephobia |
| `@douyinfe/semi-ui@2.80.0` | 642,321 / 67,164 | bundlephobia |
| **今天的整页** | **576,714 B raw / 137,492 B gzip / 110,575 B brotli** | 本机 `node -e` 读 `src/assets/static/index.html` 后用 zlib 实测（2026-12-11；任务描述里的「~557 KB」与当前产物差约 20 KB，以实测为准） |

口径提醒：bundlephobia 的数字是「该包 + 其声明依赖」，彼此**重叠**，**不能相加**。
保守结论：**接进一个固定的编辑器，量级落在 300–500 KB gzip，是现页面（137 KB gzip）的 2–4 倍**；
这是一个「推断」，真正的最小/压缩体积未实测（见 §9）。

闭包里的非 MIT 许可（都可再分发，但要带声明）：`reflect-metadata`（Apache-2.0）、
`tslib`（0BSD）、`@phosphor/algorithm` / `@phosphor/collections` / `@phosphor/messaging`（BSD-3-Clause）、
`make-plural`（Unicode-DFS-2016）。其余 46 个是 MIT。
仓库现在**没有**根级 `THIRD-PARTY` / `NOTICE` 文件（`ls` 实测），所以真接进来要补一份第三方许可清单
（Apache-2.0 与 BSD-3 都要求保留声明；这份页面是嵌进二进制分发出去的）。

---

## 4. 语义映射：节点、边、可往返

图例：**无损** = 结构 + 字段都能回来；**结构近似** = 画得出来、但位置/边界依赖约定；
**仅数据** = 只能塞进 `data`，画布上看不出语义；**不可表达** = 无处安放。

### 4.1 节点

| flow/2.0 | 关键字段（`src/flow/doc.rs`） | fixed layout 的对应物 | 可往返 | 说明 |
|---|---|---|---|---|
| `task` | `uses` / `in` / `out` / `policy`（`:292-303`） | 普通节点（`type:'task'`，IR 字段进 `data`） | 无损 | `data` 是不透明 `Record<string, any>`（`flow.ts:17`），字段可原样存 |
| `value` | `out`（`:305-311`） | 普通节点 | 无损 | |
| `subflow` | `flow` / `version` / `in` / `out` / `policy`（`:349-363`） | 普通节点（或 `group` 节点做视觉分组） | 无损 | 跨定义的钻取是**新窗口/新文档**，不是一个子画布 |
| `human` | `form` / `timeout_secs` / `on_timeout`（`:413-433`） | 普通节点 | 无损 | |
| `wait` | `for`（`duration_ms` / `signal`）（`:448-461`） | 普通节点 | 无损 | |
| `opaque` | `origin`（`:463-477`） | 普通节点 | 无损 | 「不能执行」是 loader 的事，画布不关心 |
| `region(sequence)` | `mode` / `body`（`:313-338`） | 单 block 容器（`blocks:[…]`） | 无损 | body 是完整 graph → 一个 block 的兄弟序列 |
| `region(loop)` | + `until` / `state` / `next` / `interval_ms` | 引擎内建 `loop` 节点（`loop.ts:30`） | 无损 | 四种 region 里最贴的一个 |
| `region(parallel)` | `body` 根并行 | 单 block 容器（视觉上是「一组」） | 结构近似 | fixed layout 没有「并行」原语：split 的 blocks 是**互斥**分支，不是并发。语义只落 `data` |
| `region(map)` | `over` / `max` / `parallel` / `max_failures` | `loop` 节点（for-each 视觉） | 结构近似 | `over`/`max_failures` 只落 `data` |
| `recursion(iterate)` | `body` / `until` / `next` / `max` + 恰好一条 self-edge（`:365-399`、spec `:360-375`） | `loop` 节点（回边由结构隐含） | 结构近似 | self-edge 的 `when` 必须搬成 `until`/循环条件，导出时再生成边；`max` 只落 `data` |
| `recursion(recurse)` | `base` / `base_out` / `combine` / `measure` / `max_depth` | `loop` 节点 | 仅数据 | 帧栈、基例、combine 在画布上没有形状 |

### 4.2 边、条件、汇合、错误

| IR 语义 | 位置 | fixed layout 的对应物 | 可往返 | 说明 |
|---|---|---|---|---|
| 顺序边 `from→to`（源唯一后继、目标唯一前驱） | `Edge{from,to}` | 同一 block 内的兄弟顺序 | 无损 | 导出时按兄弟顺序生成边，确定性可逆 |
| `when`（源有多个后继） | `Edge.when` | 只有 split 的 block 能挂条件，且条件挂在 **block 节点自己的 data** 上（demo 约定：`case.data.inputsValues.condition`） | **结构近似（需启发式）** | IR 里没有「这 N 条边属于同一个 switch」的分组；投影器只能**猜**：同一源的多条 `when` 边 → 一个 dynamicSplit。猜错的代价是画布语义与 IR 不一致 |
| `when`（顺序边却带条件，等于「有条件才往下走」） | 同上 | 只能造一个「1 个分支 + 1 个空分支」的 split | 不可无损 | 视觉上凭空多一个空分支 |
| `on: success`（默认） | `Edge.on` | 结构隐含 | 无损 | |
| `on: failure` | `Edge.on` | `tryCatch` 的 catchBlock（块级，`try-catch.ts:33-56`） | **结构近似** | 我们的 failure 边可以指向**任意节点**；flowgram 只能「整块失败进 catch」。逐边 vs 块级，不是同一种东西 |
| `on: skipped` | `Edge.on` | `break`（分支结束，`flow.ts:37`）最接近 | 不可表达 | 没有「跳过」这个状态边 |
| `on: settled` | `Edge.on` | 无 | 不可表达 | |
| `port` | `Edge.port`（spec `:287`） | fixed layout 无 port；free layout 有 `defaultPorts` | 仅数据 | 连线的锚点没了，只剩标签 |
| `join: all` | `NodeCommon.join` | 分支在 inlineBlocks 末尾汇合 | 无损 | |
| `join: any` / `quorum(n)` / `best_effort` / `no_failure` | 同上（`doc.rs:540-549`） | 无 | 仅数据 | 画布上永远是「所有分支到齐」，`any` 与 `quorum(2)` 长得一模一样 |
| 图中自环（只允许 recursion） | spec `:291` | 由容器自身隐含（loop 的回边） | 结构近似 | 自环边在 fixed layout 里不是边，是容器的形状 |

### 4.3 不可往返清单（逐条给理由）

1. **任意 DAG → 树**。目标节点有 2 个不同前驱、且这两个前驱不在同一个 split 的两条分支里时，
   树上无处安放（树里每个节点只有一个父）。这是结构性损失，不是映射写得好不好的问题。
2. **`join` 的四种非 `all` 模式**。fixed layout 的汇合语义恒等于「所有到达分支都到齐」。
   `any` / `quorum` / `best_effort` / `no_failure` 在画布上没有形状差异。
3. **`on: skipped` / `on: settled`**。没有对应状态边。
4. **`port` 作为连线锚点**。fixed layout 不连端口；free layout 才连。
5. **`on: failure` 的逐边精度**。flowgram 的 try/catch 是块级作用域；我们的失败边是任意目标。
6. **`recursion(recurse)` 的帧语义**（`base_out`/`combine`/`measure`）。视觉上只是「一个循环」。
7. **两张图的节点集合不同**：fixed layout 会**自动生成**隐藏节点（`$blockIcon$…`、`$inlineBlocks$…`、
   `trySlot` 等，`loop.ts:58-107`、`try-catch.ts:50-70`）。这些必须靠节点 id 前缀过滤，否则
   一保存就把隐藏节点写回 IR。**推断**：可以过滤（id 前缀固定且引擎自己会跳过），但需要在 spike 里验证。
8. **`layout` 无法原样返回**。fixed layout 的坐标是算出来的（`meta.position` 只属于 free layout，
   `load.mdx:18`）。好消息是 `layout` 本来就不进内容哈希（spec `:106`、`model.js:144-147`），
   所以这条损失**可接受**：导出时按树序生成一套坐标即可，代价是「用户手摆的位置」丢了。
9. **未知字段的收口冲突**。IR 的立场是「不认识就报 `flow.schema`，不静默丢」
   （`doc.rs:286-289`、ADR-0059 §2）。而把 IR 塞进 `data` 后，画布结构成了第二套真值：
   用户在画布上删一个分支，`data` 里的 `when` 还留着——这正是「两套模型」的老问题
   （ADR-0059 §2 开头就说「没有第二套内部结构」）。

### 4.4 那么「往返」到底在什么子集上成立

满足全部条件的文档可以**双向无损**（`layout` 除外）：

- 每张图（含所有 body）是**串并联**结构：要么顺序，要么「一个 split 的若干分支 + 汇合」；
- 所有边的 `on` 都是 `success`；
- 所有汇合节点的 `join` 都是 `all`（缺省值）；
- 没有 `port`；
- `recursion` 只有 `iterate`，`until` 与 self-edge `when` 不重复写（`validate.rs:447-458` 已经要求这一点）。

我们的 5 份样本**恰好全在这个子集里**（§2.6）——这正是「小样本显得无损」的原因。
但维护者要的 switch/if/try-catch 一旦落成 IR，就会撞上第 2、3、5 条。

---

## 5. 可读性缺口：到底是 IR 没有，还是编辑器没画

| 构造 | IR 有构造吗 | 今天的编辑器画出来了吗 | 换成 flowgram 能拿到吗 | 缺口归属 |
|---|---|---|---|---|
| `loop` | **有**（`region.loop` / `recursion` / `region.map`） | 只画成一个 190×64 的节点 + 双击下钻（`view.js:753-756`） | 能，且能画成真正的循环体框 | **编辑器**（+ 视觉语法） |
| `if` | 半有：条件边 + `join`，没有「if 块」 | 只有边上三个字母 `when`（`view.js:275-276`） | 只能靠**猜**（同源 when 边 → split） | **IR 缺分支构造**，编辑器跟着缺 |
| `switch` | **没有**：无 case 集合 / 无默认分支 / 无互斥声明 | 无 | 同上，只能猜；猜错就是假可读 | **IR 缺** |
| `try/catch` | **没有**：`on_error` 是节点级属性，失败边是任意边，无作用域 | 无 | **不能**：flowgram 的 try/catch 是「块」，我们没有块可包 | **IR 缺** |

把这张表和 spec 原文对着看：

- loop 有据：`region` 的 `loop` mode「重复 body」，字段 `max`/`until`/`state`/`interval_ms`
  （`docs/specs/2026-12-07-flow-ir-and-runtime.md:217-224`）；`recursion` 两档（`:336-379`）。
- if/switch 的依据只能说「条件在边上」：`| when | 附加谓词；只能读源与祖先 |`（spec `:286`）、
  「节点**没有** `when`；条件全在边上」（spec `:289`）。**spec 通篇没有 switch / case / 互斥 /
  穷尽 这些词**，也没有任何校验规则要求同一源的 `when` 互斥（`validate.rs` 只检查 `when` 是
  对象或布尔，`:846-851`）。
- try/catch 的依据：`on_error: fail|continue`（`doc.rs:282-283`）、「失败边 `on: failure`；
  run 终态仍由 `on_error` 决定」、「错误分支：`join: best_effort` + `on: failure`」（spec `:329-334`）。
  **「错误分支」是一条边，不是一个作用域。**

所以维护者的直觉是对的（flowgram 画得清楚），但**归因错了一半**：把编辑器换成 flowgram，
loop 立刻变好；if/switch 只能靠猜；try/catch 一点也不会变——因为 IR 里根本没有「一段可以被
try 住的 block」。这一点必须先讲清楚，否则会花掉一次引擎迁移，回来发现还是画不出 try/catch。

---

## 6. 成本：把 flowgram 塞进这个控制台

### 6.1 构建链（一次性、但不小）

今天：`src/assets/console/` 手写 JS（无 module）→ `tools/assemble-console.mjs` 按 manifest 拼接 →
`tools/minify-static.mjs` 手写压缩 → `src/assets/static/index.html` → `build.rs` gzip 嵌入。
仓库里没有 `package.json`。

接 flowgram 后要变成：`package.json` + lockfile + `rsbuild`/`vite` + `@rsbuild/plugin-react` +
TypeScript/TSX 编译 → 产出自包含 IIFE → **要么绕过手写压缩器**（它拒绝带属性的 `<script>`，
且过一遍可能改坏 minified 代码，`minify-static.mjs:98-141`）→ `src/assets/static/`。
`minify-static --check` 是 guardrail 的一部分（ADR-0059 §Consequences，`0059:128-129`），
这条 guardrail 要跟着改，还要补注入测试（本仓库对 guardrail 改动的硬要求）。

### 6.2 体积

见 §3.5。要点：现页面 137 KB gzip / 110 KB brotli；引入后 300–500 KB gzip（推断）。
页面是 gzip 后 `include_bytes!` 进二进制的，所以这笔体积直接落在二进制上——而仓库另有一份
`docs/research/2026-11-12-embedded-1mb-runtime-feasibility.md` 把 ≤1 MB 静态二进制当作紧约束
（该文结论 1：「对『单个二进制』1 MB 现实，但窗口很窄」）。+300–500 KB 压缩页面在这个预算里
不是零头。

### 6.3 许可

MIT，可再分发、可商用、无 copyleft。闭包里 6 个非 MIT 依赖（Apache-2.0 / BSD-3-Clause / 0BSD /
Unicode-DFS-2016 四类许可）都可再分发，但需要在发行物里附声明——仓库现在没有 `THIRD-PARTY` 文件，要新建。
对照：我们**不能**用 n8n 的编排 UI（Sustainable Use License，非 OSI 许可），见 §7。

### 6.4 维护面

- 上游 1.0.16，`1.0.x` 阶段两个月一个小版本（§3.1）。我们没有任何上游话语权；接口（`FlowNodeRegistry`、
  `FlowDocument`、`fromNodeJSON`）在 1.x 内相对稳，但 1.x 之前有 151 个版本，说明仍在快速变动（推断）。
- 真接进来要**自带**一套 React 生态的依赖更新节奏（react/styled-components/semi-ui 三条独立版本线），
  而今天这个控制台的依赖数是 0（无 npm 依赖）。
- 还需要把 flowgram 的 `eid` 概念、`document` 生命周期、`dispose`、`playground` 初始化都包进我们自己的
  `editor.js` 外壳（现在它是事件委托 + 字符串视图，`0060:26-32`）。

### 6.5 迁移面（容易低估的部分）

1. **编辑器本身**：8 种节点的 registry + 渲染 + 表单（`formMeta`），`in`/`out`/`policy`/`form` 的嵌套
   表单都要用 React 重写；现在这些由 `schema.js` + `view.js` 的数据驱动表单生成（`0060:59-70`）。
2. **映射编辑器**：`mapping.js`（535 行）是「字段选择 / 常量 / 表达式 / 默认值」四种模式 + 类型推断，
   与 flowgram 的 `IFlowValue` 值模型不通（§3.4），要么翻译要么弃用 form-materials。
3. **校验面板**：`validate.js`（863 行）把后端 issue 的 `{path,code,detail}` 定位到节点/字段
   （ADR-0059 §5）。flowgram 有自己的错误捕获/表单校验，但**我们的 issue 路径是 `/graph/nodes/<id>/…`**，
   要自己写「path → 节点」的跳转。
4. **保存/版本**：`If-Match` 与 `revision`（§2.5）、导入/导出 JSON 文件、`markSaved`，全部要重接，
   而且**不能**用 flowgram 的自动保存（demo 里 `history.onApply` 就是自动 `toJSON()`，
   `use-editor-props.ts:164-172`）。
5. **只读运行图**：`flows/run-canvas.js`（740 行）今天复用同一套画法。换引擎后要么也换成 flowgram
   的只读画布（`readonly` 组件），要么维护两套画法——两套就是长期的漂移源。
6. **可访问性/键盘/Escape 语义**：`interaction.js` 里已有的约定（`0060:55-56`）要重新对齐。

### 6.6 与 `2026-12-08-general-ui-framework.md` 的关系

- **确认**它的方法与本报告一致：一手来源、按包量体积、决策矩阵、spike 判据、未确认项单列。
- **确认**它的核心发现：官方前端运行时体量大到不能塞进这个页面——它当时量到
  `@a2ui/web_core` 462 KB raw / 120 KB gzip、`@a2ui/lit` 860 KB / 222 KB gzip，结论是
  「仓库控制台是 481 KB raw / 114.9 KB gzip 的单页，无 npm、无打包器，塞不进也不该塞」
  （`docs/research/2026-12-08-general-ui-framework.md:36-40`）。flowgram 是同一个结论的另一个样本：
  引擎 + React + materials 300–500 KB gzip，比那次的 A2UI 还重。
- **一处需要修正**：那份文档里的页面体积是 481 KB raw / 114.9 KB gzip（2026-12-08），
  现在是 **576,714 B raw / 137,492 B gzip**（2026-12-11 实测）。结论方向不变（仍然「塞不进」），
  但任何引用旧数字的地方要更新。
- **一处立场要区分**：那份文档的结论是「不引第三方运行时，手写最小解释器」；
  本报告的结论在同一个方向，但理由不同——这里不是「运行时太大」，而是「语义装不进树」。
  即使 flowgram 只有 50 KB，语义缺口也一样存在。

---

## 7. 备选方案

| 方案 | 具体做法 | 依赖 / 许可 | 体积 | 语义保真 | 工作量 | 结论 |
|---|---|---|---|---|---|---|
| **(a) 整体采用 flowgram** | React + `fixed-layout-editor` + 自写 registry，`toNodeJSON`/`fromNodeJSON` 做映射 | React 18 + styled-components + semi-ui（MIT，闭包 52 包） | 300–500 KB gzip（推断），新增 npm 构建链 | 树子集无损；`join` 四模式/`port`/`skip`/`settle`/块级 try 全丢 | 最大：编辑器 + 表单 + 映射 + 校验 + 运行图 + 构建链 | **不建议**：代价最高，且 try/catch 依旧拿不到 |
| **(b) 只借视觉语法** | 保留 SVG 画布，把 `region`/`recursion` 画成容器框 + 展开/折叠 + 分支泳道 | 零新依赖 | +视图片几十 KB | **IR 仍是唯一模型，100% 保真** | 中：`view.js` 加容器几何 + `interaction.js` 加命中测试/折叠态 | **推荐的一部分**：成本最低，风险最小 |
| **(c) 先补 IR 构造** | 给 `switch`/`branch`（分支集合：互斥 + 默认）与 `try`（错误作用域）加 IR 构造，再画 | 零新依赖，但要改 spec + `doc.rs` + `validate.rs` + compile/engine + 编辑器 | 0（IR 文本略增） | 100% | 大：跨 spec/runtime/编辑器三层；`requires` 目前**没有实现检查**（`doc.rs:31` 只有字段，全仓库无引用） | **推荐的主线**：这是唯一能真正拿到 try/catch 的路线 |
| **(d1) React Flow**（`@xyflow/react` 13.0.3，**MIT**） | 换掉 SVG 画布，保留 DAG + 边 | React | 261,722 B min / 88,396 B gzip | 保真（它就是「节点 + 边」），但**画出来还是今天的自由画布** | 中 | 不解决问题：可读性不是它给的 |
| **(d2) AntV X6**（3.1.8，**MIT**，框架无关） | 用 X6 做画布（支持 group 节点、port、布局），自己定义容器语法 | 无 React 要求 | 未实测（bundlephobia 返回 1.3 KB，明显失真，不可采信） | 保真 | 中大 | 可作 (b) 的「换画布」升级项，不是 (b) 的替代 |
| **(d3) bpmn-js**（18.33.1，**MIT**，Camunda） | 直接画 BPMN：网关/循环/边界事件天然可读 | 框架无关 | 未实测 | **不保真**：BPMN 语义（token、网关类型、事件）与我们的 IR 不对应 | 大 | 只适合「BPMN 就是我们想要的语义」时；不是 |
| **(d4) LogicFlow**（2.2.5，**Apache-2.0**） | 图编辑器，支持分组 | 框架无关 | 未实测 | 保真（DAG） | 中 | 同 (d2)，不给控制流语法 |
| **(d5) rete / LiteGraph**（均 **MIT**） | 节点编辑器框架（rete 有 scope/容器概念） | 框架无关 | 小 | 保真 | 中 | 数据流范式，不是控制流；不解决可读性 |
| **(d6) JointJS**（3.7.7，**MPL-2.0**） | 通用图框架 | 框架无关 | 未实测 | 保真 | 中 | MPL 是文件级 copyleft（可再分发，但改动 MPL 文件要公开）；无控制流语法 |
| **(d7) n8n 的编排 UI** | 直接借 n8n 画法 | **Sustainable Use License（非 OSI）** | — | — | — | **不可用**：不能进再分发的二进制 |

一句话排序：**可读性是「文档里有容器构造」带来的，不是画布库带来的**。flowgram 的 fixed layout
之所以好看，是因为它在文档里写了 `blocks` 和 `case`；任何引擎把同样的构造写进文档都能画出来，
包括我们自己的 SVG。

---

## 8. 推荐与 spike

### 8.1 推荐

**主线 (c) → (b)，不引 flowgram 依赖；把 flowgram 当参照物。**

理由按权重：

1. **语义**：只有 (c) 能把 try/catch 变成「文档里存在的东西」。换引擎做不到——IR 里没有块，
   画布上就没有块。switch 同理（要靠启发式猜的不叫可读）。
2. **保真**：IR 保持唯一模型，符合 ADR-0059 §2 的既定立场；也不会出现「画布结构 vs 边表」两套真值。
3. **成本**：不新增 npm 构建链、不新增 React/styled-components/semi-ui 三条版本线、页面体积基本不变、
   不碰许可清单。
4. **(b) 已经能解决四个里最实在的那个**：loop 的可读性。容器框 + 折叠态是纯视图改动，
   不碰 IR、不碰 runtime，也能顺带给只读运行图用（同一套容器几何）。

**如果维护者的真实诉求是「一周内看到流程图变好看」**：先做 (b)，把 loop/region/recursion 画成容器，
这是 1 张票的事；(c) 另开票、按 IR 变更的节奏走。

**如果维护者坚持「不改 IR，就换引擎」**：那么结论要改成「不可行」——因为换过去以后 try/catch
依然画不出来，而 `join`/`port`/`failure` 边的语义会在画布上消失，这是**净损失**，不是折中。

### 8.2 spike（按顺序，每个都能被证伪）

**S1：语义投影实验（半天，纯脚本，不进生产）**

- 做什么：写一个一次性 Node 脚本（放 `.scratch/`，用完删），把仓库里的 5 份 `flow/2.0` 文档 +
  手写的 3 份「分支密集」样例（含 `join: any` / `join: quorum` / `on: failure` 边 / `port` /
  `on: skipped`）投影成 `FlowDocumentJSON`（只需要 JSON 结构，**不需要 React**），再反向导出，diff。
- 判据：无分支样例必须零 diff（除 `layout`）；分支密集样例必须**逐条列出**丢在哪。
- **证伪条件**：只要「分支密集」样例里有用例无法用「启发式 split」无损表达，且无法在 IR 里补构造解决，
  则 (a) 与 (c) 同时被否决，只剩 (b) 的视觉改进 + 明确接受「switch/try 永远画不出来」。

**S2：容器视觉语法实验（1–2 天，改 `view.js` 的分支代码，不合并）**

- 做什么：把 `region`/`recursion` 画成容器框：用 body 内子节点的**绝对坐标**算 bbox（id 全定义唯一、
  坐标全局，`validate.rs:1246` + `model.js:48-64`），加折叠/展开，折叠时框内不画子节点。
  先只做 loop/sequence/map/parallel 四种 region，不做分支泳道。
- 判据：不看属性面板，能否一眼看出「这是一个循环体」「body 里有几步」。
- **证伪条件**：如果框画出来了，`if`/`switch` 仍然读不出（因为边上的 `when` 没有分组），
  说明缺的是 IR 的分支构造——这正是把预算转到 (c) 的依据。
- 附带产出：这个容器几何可以**同时**给只读运行图用（`flows/run-canvas.js`），摊薄成本。

**S3：构建成本实测（2–3 天，只在 S1 出人意料地好时做）**

- 做什么：用 `create-app` 的最小 fixed-layout 模板改成只留 start/task/if/loop/try，`rsbuild build` 成
  IIFE，量 min+gzip；再试着塞进 `assemble-console` 的 manifest，验证 `minify-static` 的手写扫描器
  会不会改坏产物（`minify-static.mjs:98-141`）。
- 判据：产物 gzip ≤ 2× 现页面（即 ≤ ~275 KB），且 `minify-static --check` 与 `--self-test` 能过。
- **证伪条件**：超 2×，或必须重写压缩器/加 `--vendor` 旁路才能过 guardrail → (a) 否决。

### 8.3 spike 必须回答的问题

1. 我们的真实文档里，**非串并联**结构占多大比例？（现在的 5 份样本一个都没有，说明没有数据）
2. 「同一源的多条 `when` 边」能否**稳定**识别成 switch？靠什么判定互斥/穷尽？（不能靠读 JSON 猜）
3. `join: any|quorum|best_effort|no_failure` 在画布上必须显示出差异吗？如果必须，fixed layout 直接出局。
4. `on: failure` 的目标多样性有多大？如果失败边总是「指向同一个收尾节点」，块级 try 勉强够用；
   如果指向不同节点，就必须是逐边。
5. 用户手摆的 `layout` 位置丢了，可接受吗？（fixed layout 会重排所有坐标）
6. 一张 30 节点、3 层嵌套的图，在 fixed layout 里可读性是否仍然优于 3 层下钻？（**需要在浏览器里看**，
   本机没有浏览器，只能由人验证）
7. 如果走 (c)，IR 的分支构造要不要进 `requires`？`requires` 现在只有字段、没有检查（§7 c 行），
   要么实现它、要么选别的版本门。

---

## 9. 未确认

1. **demo-fixed-layout 真实构建产物的 min+gzip 没有实测**。缺 npm 安装环境（本仓库无 `package.json`，
   也不允许在仓库外落盘），bundlephobia 的逐包数字彼此重叠不能相加。§6.2 的「300–500 KB gzip」是**推断**。
2. **bundlephobia 的口径本身未核**。它标 `dependencyCount: 11`，而我从 registry 递归出的闭包是 52 个包
   （18.16 MiB unpacked）；两者统计范围不同，我没有读它的构建脚本。同理，`@antv/x6@3.1.8` 返回的
   1,325 B 明显是失真值，本报告没有采用。
3. **闭包里各包的许可以 npm registry 的 `license` 字段为准**，我没有逐个下载 LICENSE 原文核对
   （MIT/Apache-2.0/BSD-3-Clause/0BSD/Unicode-DFS-2016 都是按字段记录的）。
4. **fixed layout 是否支持「一个节点两个不同父」**：我按 `FlowNodeJSON.blocks` 的树结构与官方
   「tree structure」表述判定为不支持，但没有找到一句「不支持 DAG」的正面文档。这是**推断**，
   S1 里会用真实引擎（如果做 S3）或纯结构推导（S1）验证。
5. **隐藏节点（`$blockIcon$…` 等）在 `toJSON()` 时是否被完整过滤**：只从代码里看到它们由
   `document.addNode` 创建、带 `hidden: true`，没有找到「序列化时跳过」的显式代码路径（`flow-document.ts:465-472`
   只调 `root.toJSON()`）。**未确认**，会直接影响「保存会不会把隐藏节点写回 IR」。
6. **`FlowNodeBaseType.CONDITION`**（`flow.ts:38`，注释「可以连接多条线的条件判断节点，目前只支持横向布局」）
   是活代码还是历史残留，没有确认。demo 用的是 `dynamicSplit`/`staticSplit`，不是它。
7. **中文/多语言在 demo 里的落地程度**：只确认了 `materials.renderTexts` 这层 key 覆盖
   （`use-editor-props.ts:200-206`）与 `@flowgram.ai/i18n` 在依赖里；semi-ui 的 locale 怎么切、有没有中文包，
   没有核对。
8. **flowgram 的表单/变量引擎能否脱离 `IFlowValue` 使用**：`fromNodeJSON`/`toNodeJSON` 是逐节点的，
   理论上可以不用 form-materials 的值控件，但「不用它还能不能用 form 引擎」没验证。
9. **上游长期维护承诺**：只有公开的发布节奏与 star 数，没有 SLA/路线图；「两个月一个小版本」是
   从 4 个 release 观察到的，样本很小。
10. **本报告没有在浏览器里看过 fixed layout 的实际观感**（本机无浏览器）。「可读性更强」这一点，
    我采信的是维护者的判断 + demo 源码与文档的描述，不是我自己的目视结论。

---

## 10. 一手来源清单

**flowgram 仓库（main 分支，2026-12-11 访问）**

- 仓库与许可：<https://github.com/bytedance/flowgram.ai>、<https://github.com/bytedance/flowgram.ai/blob/main/LICENSE>、`README.md:70,87`
- 文档模型（树）：`packages/canvas-engine/document/src/typings/flow.ts:14-52`、
  `packages/canvas-engine/document/src/flow-document.ts:465-472`、
  `packages/canvas-engine/document/__tests__/flow-document-serialization.test.ts:11-57`
- 自由布局（图 + port）：`packages/canvas-engine/free-layout-core/src/typings/workflow-json.ts:10-13`、
  `.../typings/workflow-edge.ts:9-15`
- 内建复合节点：`packages/canvas-engine/fixed-layout-core/src/activities/loop.ts:30-117`、
  `.../activities/try-catch.ts:27-70`、`.../activities/dynamic-split.ts:15-40`、
  `.../src/index.ts`（`FixedLayoutRegistries`）
- demo：`apps/demo-fixed-layout/package.json`、
  `apps/demo-fixed-layout/src/nodes/{switch,if,loop,trycatch}/index.ts`、
  `apps/demo-fixed-layout/src/hooks/use-editor-props.ts:94-105,190-206`、
  `apps/demo-fixed-layout/src/initial-data.ts`、`apps/demo-fixed-layout/src/typings/node.ts`
- 官方文档（mdx 原文，线上同源 <https://flowgram.ai>）：
  `apps/docs/src/en/guide/fixed-layout/load.mdx:5-23`（树 + blocks）、
  `apps/docs/src/en/guide/fixed-layout/composite-nodes.mdx:3`（"support custom lines, such as condition, loop, and TryCatch"）、
  `apps/docs/src/en/guide/fixed-layout/node.mdx`（registry / `node.toJSON()`）、
  `apps/docs/src/en/guide/free-layout/port.mdx:1-10`、`apps/docs/src/en/guide/advanced/lines.mdx:1-3`、
  `apps/docs/src/en/guide/getting-started/fixed-layout.mdx:35-53`（安装 + styled-components）

**npm / 体积**

- `npm view @flowgram.ai/fixed-layout-editor version license dependencies peerDependencies versions`（1.0.16 / MIT / react>=16.8）
- `https://registry.npmjs.org/@flowgram.ai%2Ffixed-layout-editor`（`dist.unpackedSize`、`dist.fileCount`）
- `https://bundlephobia.com/api/size?package=@flowgram.ai/fixed-layout-editor@1.0.16`（679,162 B / 192,979 B gzip）
  及其余逐包同端点
- `https://data.jsdelivr.com/v1/package/npm/@flowgram.ai/fixed-layout-editor@1.0.16`（发布产物 26.5 KiB）
- `gh api repos/bytedance/flowgram.ai/releases`（v1.0.16 = 2026-10-13）

**本仓库**

- `docs/specs/2026-12-07-flow-ir-and-runtime.md:74-110,170-291,293-334,336-379`
- `docs/specs/2026-12-08-flow-v4-final-requirements.md:86-123,212-219`
- `docs/adr/0057-flow-v4-is-a-clean-rewrite.md`、`docs/adr/0059-editor-model-and-mapping-layer.md:27-55`、
  `docs/adr/0060-editor-canvas-and-interaction.md:26-57,73-93`
- `src/flow/doc.rs:13,226-243,277-290,313-347,349-363,365-399,413-477,517-549`
- `src/flow/validate.rs:447-458,508-520,846-851,1246`
- `src/assets/console/modules/editor-v4/{view,model,interaction,editor}.js`（行号见 §2.3）
- `src/assets/console/modules/flows/run-canvas.js`、`src/assets/console/console.manifest.json`
- `tools/assemble-console.mjs:1-14`、`tools/minify-static.mjs:13-14,98-123,134-141`
- `build.rs:39-61`、`src/face/api/flow.rs:191-217`、`src/flow/store.rs:162,356-362`
- `docs/research/2026-12-08-general-ui-framework.md:18-68,36-40`、`docs/research/2026-12-10-run-view-as-readonly-graph.md:14-30`

---

## 附注：依赖闭包的统计口径

遍历方式：从 `@flowgram.ai/fixed-layout-editor@1.0.16` 出发，逐个包向
`https://registry.npmjs.org/<pkg>` 取元数据；依赖版本范围不是精确版本时取该包 `dist-tags.latest`
（因此个别包会比 `resolutions` 后的真实版本新，例如 `inversify` 会取到 8.x 而非 `^6.0.1` 解出的 6.x），
累加 `dist.unpackedSize`，得到 **52 个包 / 18.16 MiB unpacked**。这个数字的用途是「量级」，
不是「最终产物体积」——产物体积取决于 tree-shaking 与压缩，本报告没有实测（见 §9 第 1 条）。
