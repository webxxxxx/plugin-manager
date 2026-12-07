# 主流工作流格式与核心语义对照（n8n / Dify / GitHub Actions）

> 调研日期：2026-12-07（Asia/Shanghai）。所有外部 URL 的访问日期均为 2026-12-07。
> 范围：回答 #676 的四个问题——三种格式的导出结构、节点模型、连接语义、表达式、触发器、
> 错误处理、子流程、凭证、版本字段；每类核心构造在本仓库 flow 里的对应物与降级方式；
> 首批支持子集与「未知节点」占位方案。
> 方法：只读一手来源——官方文档（含官方 Markdown 版）、官方 JSON/TS 源码、官方模板库与
> 官方示例仓库；仓库侧读 `docs/flow-semantics.md` 与 `src/orchestrate/model/*`。
> **凡推断标「推断」，凡未取到原文标「未确认」。** 本文只做映射研究，不改我们的模型，
> 也不写生产代码；不代替 #675 的 grilling 决策。

---

## 0. 摘要与结论

### 0.1 一句话结论

三家的**节点粒度不同**，这才是迁移的真正难点，语法差异不是主要难点：

- **n8n = item 级数据流 + 命名连接图 + 回边成环**。一个节点对「每条 item」执行一次，
  循环靠画回边（`Loop Over Items` → 下游 → 回边），**图里有环**。
- **Dify = 单次 run 的值流 + 显式 nodes/edges + 容器节点**。循环是 `iteration` / `loop`
  **容器**（子图套在节点里），主图无环。
- **GHA = job DAG + 步骤数组**。没有节点图：`needs` 只连 job，job 内部是线性 steps；
  唯一的「并发展开」是 `strategy.matrix`。
- **我们的 flow = 单值 step 的静态 DAG**（`needs` 是唯一调度边），`loop`/`repeat` 是
  step 级调用策略，**加载期拒绝环**，每个 step 产出**一个** mapped output。

推论：n8n 的**节点不等于我们的 step**（n8n 一个节点 ≈ 我们一个 `loop` step 的一次 item
调用 + 一次 output 映射）；反之我们的 step 也不等于 n8n 节点。任何「一对一搬节点」的
导入器都会在第一张有回边的图上崩掉。

### 0.2 首批支持子集（建议，按迁移价值/成本排序）

**P0（先做，能覆盖大多数真实导出骨架）**

1. 线性的 `connections` / `edges` / `needs` → `steps[].needs`（**单出口**边）。
2. `IF`(n8n) / `if-else`(Dify) → `when` + 互补 `when` + `join: {"mode":"no_failure"}`。
3. n8n `Code`(纯数据变换) / `Set`(字段映射) / Dify `template-transform` / `variable-aggregator`
   → **值节点**（无 `target`），或直接折叠进下游 `input` 映射。
4. `HTTP Request`(读) → `url.get` / `url.head`；Dify `http-request` 同上（仅只读）。
5. 顶层元数据：位置写定义文档顶层的 `layout`，其余丢弃（`stickyNote`、`viewport`、`pinData`）。
6. `Merge`(append 模式) → 下游 step 的多条 `needs` + `join: best_effort`。

**P1**：`loop`(数组逐项) ← n8n `Loop Over Items` 的回边 / Dify `iteration`；
`repeat`(条件循环) ← Dify `loop`；`on_error: continue` ← Dify「Default Value」/ `onError:
continueRegularOutput`；`retry` ← `retryOnFail`+`maxTries`；`timeout` ← `timeout-minutes`；
错误分支的**近似**（`when` 读 `/steps/<id>/status`·`class` + 错误分支配 `best_effort`）。

**P2（先不做）**：n8n 的 JS 表达式求值、错误分支的**完全等价**（detail/payload + 边级错误出口）、
子流程（Execute Sub-workflow / reusable workflow / workflow-as-tool）、凭证引用、
`loop.parallel` 的副作用顺序保证、GHA `matrix`。

### 0.3 最大的三个风险

1. **循环是三家的「图构造」，我们的是「调用策略」**。n8n 回边、Dify 容器、GHA matrix，
   三者都无法用我们现有的 `needs` 表达；n8n 的环还会**直接触发加载期拒绝**（`flow.dag`）。
2. **表达式是图灵完备的 JS（n8n）与受限表达式（GHA）**，我们是**封闭算子集 + 严格类型**。
   n8n 的 `={{ ... }}` 任意 JS 无法自动翻译，只能「拒绝 + 人工重写」或「占位」。
3. **凭证根本不在格式里**：n8n 导出只剩凭据名字，Dify 明确「模型与工具凭证不进导出」，
   GHA 只有 `secrets.*`。我们 flow **没有凭证概念**，所以凭证引用只能降级成「待填参数」。

---

## 1. 本仓库 flow 基线（对照基准）

> 来源：`docs/flow-semantics.md`、`docs/flow-expressions.md`、`docs/flow-subflows.md`、
> `src/orchestrate/model/{flow,step,fanin}.rs`。行号以 worktree `feat/676` 当前 HEAD 为准。

| 构造 | 我们的字段/取值 | 出处 |
|---|---|---|
| 定义文件 | `{schema, id, version, desc, flow}`；`flow` 段是引擎唯一读的部分 | `docs/flow-semantics.md` §2；`samples/flows/*.json` |
| 步骤 | `steps[].{id, needs, target, input, output, join, when, loop, timeout, stream, retry, on_error, gate, repeat, cache}` | `src/orchestrate/model/step.rs:84-117` |
| 目标 | `"<service>.<capability>"`，按第一个 `.` 切分 | `step.rs:8-12` |
| 调度边 | **只有 `needs`**；`$from` 引用不建边，引用必须是 `needs` 传递祖先 | `docs/flow-semantics.md` §4.2 |
| join | `all_success`(默认) / `any_success` / `quorum(n)` / `best_effort` / `no_failure` | `src/orchestrate/model/fanin.rs:6-21` |
| 条件 | `when`（节点属性，不是边）；`false` → `skipped(when)` | `docs/flow-semantics.md` §4.1-4.2 |
| 循环 | `loop{over,max,filter,parallel,max_failures}`（数组逐项）、`repeat{max,until,interval_ms}`（条件重复） | `step.rs:19-32,121-126` |
| 失败 | `on_error` 取值 `fail` / `continue`；`retry{attempts,backoff_ms}`；`timeout`(秒) | `step.rs:38-42,102-110,129-132` |
| 值节点 | 无 `target`，不求值 `input`、只求值 `output`；不占名额/预算 | `step.rs:88-91` |
| 子流 | step 的 target 指向另一条 flow 的入口能力；子 run 独立 | `docs/flow-subflows.md` |
| 触发 | `triggers[{id,kind:"interval",every_secs}]` / `{kind:"cron",expr,tz}`；**无事件触发器**，手动=入口能力 | `src/orchestrate/model/flow.rs:42-64` |
| 通知 | `on_complete` / `on_error`（插件能力，`/run` 只在通知里可见） | `flow.rs:69-73,147-159` |
| 表达式 | 封闭算子集：`$from/$exists/$eq…/$if/$default/$map/$filter/$reduce/…`，**严格类型、无隐式转换** | `docs/flow-expressions.md` |
| 作用域根 | `/input` `/const` `/steps/<id>` `/reply` `/item` `/index` `/acc` `/chunk` `/run`；`/steps/<id>` 的成员是 `status` / `class`（仅 failed）/ `output`（失败/跳过没有） | `docs/flow-semantics.md` §4.4；`src/orchestrate/ops/eval/resolve.rs:87-130` |
| 预算 | 定义期 `MAX_STEPS=128`/`MAX_NEEDS=64`/`MAX_FLOW_DEPTH=8`；run 级调用/字节/墙钟 | `docs/flow-semantics.md` §8 |
| UI 元数据 | 定义文档**顶层** `layout{schema,positions{<step>:{x,y}},end?}`（与 `flow` 同级，不在 `flow` 里），引擎不读 | `docs/flow-semantics.md` §2.1 |
| 凭证 | **无**。`credential` 在 flow 文档与 model 里都不存在 | 本文核对：`docs/flow-*.md` 无命中 |

**加载期是封闭的**：未知字段、未知 target 服务、未知算子、未知指针根一律拒绝
（`src/orchestrate/check/parse.rs:13,181`、`check/error.rs:148`、`check/expr.rs:326`、
`check/mapping.rs:160`）。这决定了「未知节点占位」**不能**用自定义节点表达，见 §8。

---

## 2. n8n

### 2.1 导出/存储结构

导入导出的**可粘贴 JSON**（官方示例仓库里的文件就是导入格式）：

```json
{
  "name": "RSS feed example",
  "nodes": [
    {"parameters": {}, "type": "n8n-nodes-base.manualTrigger", "typeVersion": 1,
     "position": [0, 0], "id": "e6e1cfe6-…", "name": "When clicking ‘Execute workflow’"},
    {"parameters": {"url": "={{ $json.url }}"}, "type": "n8n-nodes-base.rssFeedRead",
     "typeVersion": 1.1, "position": [660, 100], "id": "…", "name": "RSS Read"}
  ],
  "connections": {
    "Loop Over Items": {"main": [[], [{"node": "RSS Read", "type": "main", "index": 0}]]},
    "RSS Read": {"main": [[{"node": "Loop Over Items", "type": "main", "index": 0}]]}
  },
  "pinData": {},
  "meta": {"instanceId": "cb484ba7…"}
}
```

REST/DB 侧的完整工作流记录还带 `id`、`active`、`tags`、`settings.executionOrder`、
`versionId`（见样例 1814）。`nodes[]` 里可以混入 **UI 专用节点**（`n8n-nodes-base.stickyNote`、
`n8n-nodes-base.noOp` 是真实空操作节点，stickyNote 只是便签），导入时必须区分。

来源：[n8n-docs `_workflows/.../rss-feed-example.json`](https://github.com/n8n-io/n8n-docs/blob/main/docs/_workflows/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches/rss-feed-example.json)、
[源码 `packages/workflow/src/interfaces.ts`](https://github.com/n8n-io/n8n/blob/master/packages/workflow/src/interfaces.ts)。

### 2.2 节点模型

`INode`（源码逐字）：

```ts
export interface INode {
  id: string; name: string; typeVersion: number; type: string;
  position: [number, number];
  disabled?: boolean; notes?: string; notesInFlow?: boolean;
  retryOnFail?: boolean; maxTries?: number; waitBetweenTries?: number;
  alwaysOutputData?: boolean; executeOnce?: boolean;
  onError?: OnError;              // 'continueErrorOutput' | 'continueRegularOutput' | 'stopWorkflow'
  continueOnFail?: boolean;       // 旧字段，与 onError 并存
  parameters: INodeParameters; credentials?: INodeCredentials;
  webhookId?: string; extendsCredential?: string;
}
```

要点：

- **节点实例 = 类型 + `typeVersion` + `parameters`**。`type` 是 `n8n-nodes-base.<x>` 形式；
  节点行为由该版本的 `parameters` 决定（同一 `type` 不同 `typeVersion` 参数形状可不同）。
- **按 item 执行**：节点默认对输入里的**每条 item** 执行一次；`executeOnce: true` 才只处理第一条。
  「一个节点」在运行期可能跑 N 次。来源：[Loop](https://docs.n8n.io/build/flow-logic/loop.md)。
- 数据形状是 `INodeExecutionData`（`{json, binary?, pairedItem?}`）的二维数组（按输出口分）。
- `credentials` 是 `{ <credentialType>: { id, name } }`；**导出/模板里只剩名字**。

### 2.3 连接/边语义（含分支与 fan-in）

```ts
export interface IConnection { node: string; type: NodeConnectionType; index: number }
export interface INodeConnections { [inputName: string]: Array<IConnection[] | null> }
export interface IConnections { [nodeName: string]: INodeConnections }
```

读法：`connections[源节点名][连接类型("main")][**源**输出端口下标] = [{node: 目标节点名, type, index: **目标输入端口下标**}]`。

三条硬事实：

1. **图的主键是节点 `name`**，不是 `id`。改名即断边；同名节点必然冲突破坏连接表。
2. **分支 = 不同的输出端口**：`IF` 有 2 个（`main[0]`=true，`main[1]`=false），`Switch` 有 N 个，
   样例 1130 的 `IF.main = [[Twitter],[NoOp]]` 即 true→Twitter、false→NoOp。
3. **fan-in = 目标节点的输入端口号**，不是一个「join 策略」。样例如 1747：
   `B. Recipe quantities → Merge recipe (index 1)`、`A. Ingredients → Merge recipe (index 0)`。
   `Merge` 节点「waits for the execution of all connected inputs」，但**没有** any_success /
   quorum 这类策略；它只有数据合并模式：`append` / `combine`(matching fields | position |
   all possible combinations) / `choose branch` / `sql`。

**副作用顺序**：n8n 1.0 起的默认 `executionOrder: "v1"` 是**逐分支跑完再跑下一条分支**，
分支顺序由画布 Y 坐标（上→下，同高左→右）决定；1.0 之前是「每条分支各走一步」轮转。
所以 n8n 的「并行分支」是**逻辑并行、物理串行**（`Merge` 甚至会反向把没数据的分支拉起来跑，
v0 遗留行为）。来源：[Understand execution order](https://docs.n8n.io/build/flow-logic/understand-execution-order.md)、
[Merge](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.merge.md)。

### 2.4 表达式语言与作用域

- 参数值是字符串时用 `={{ … }}` 前缀进入表达式模式（例：`"url": "={{ $json.url }}"`、
  `"value1": "={{$runIndex}}"`）；文本字段里用 `{{ … }}` 插值。
- 语言就是 **JavaScript（沙箱 vm）**，外加 n8n 注入的全局：`$json`、`$binary`、
  `$("<Node Name>").first()/last()/all()/item`、`$now`/`$today`、`$if()`、`$ifEmpty()`、
  `$runIndex`、`$node["X"].context[...]`、`$workflow`、`$execution`；字符串/数组/数字/日期
  （Luxon）方法全部可用。
- **作用域**：当前 item 的 `$json` + **本次 run 中任意已执行节点**的输出（按名字访问，
  不是按 `needs` 拓扑）。这与我们「只能读 `needs` 传递祖先」是**不同**的可见性模型。
- 来源：[Expression reference](https://docs.n8n.io/build/work-with-data/transform-data/expression-reference.md)、
  [Root](https://docs.n8n.io/build/work-with-data/transform-data/expression-reference/root.md)。

### 2.5 触发器

触发器就是**图的起点节点**（无输入口），不是独立配置块：`manualTrigger`、
`scheduleTrigger`、`webhook`、`errorTrigger`，以及各 app 的 trigger 节点。

- `scheduleTrigger`：**6 段 cron**（第 6 段秒，可省略）+ 秒/分/时/日/周/月 的「间隔 + 对齐」模式；
  可加多条 Trigger Rule；时区取 workflow 设置或实例设置；还有「错过执行」策略
  （`Don't Run` / `Run the Most Recent Missed Execution` / `… Per Rule`）。
  来源：[Schedule Trigger](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.scheduletrigger.md)。
- `errorTrigger`：只在**自动执行**失败时被触发；错误工作流要发布，且手动执行不会触发它。
- 触发器节点自身的 `parameters` 决定监听目标（如 webhook 的 path/method）。

### 2.6 错误处理与重试

两层：

1. **节点级**：`onError` 三态——`stopWorkflow`（默认，整条 run 失败）、
   `continueRegularOutput`（继续，走正常输出口）、`continueErrorOutput`（错误从**额外输出口**
   出去，即「错误分支」）；配合 `retryOnFail` / `maxTries` / `waitBetweenTries` /
   `alwaysOutputData`。
2. **工作流级错误工作流**：在 workflow settings 里指定另一条工作流，它必须以 `errorTrigger`
   开头；接收数据形状固定：

```json
[{"execution": {"id": "231", "url": "…", "retryOf": "34",
   "error": {"message": "…", "stack": "…"}, "lastNodeExecuted": "Node With Error", "mode": "manual"},
  "workflow": {"id": "1", "name": "Example Workflow"}}]
```

（触发器节点自身报错时数据换成 `{trigger:{error:{…}}, workflow:{…}}`。）
还有 `Stop And Error` 节点用来**主动**制造失败。来源：
[Handle errors gracefully](https://docs.n8n.io/build/flow-logic/handle-errors-gracefully.md)、
[Error Trigger](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.errortrigger.md)。

### 2.7 循环

**没有 loop 构造，只有回边**：

- 「处理数组」默认由 item 机制完成（无需连回边）。
- 要真正循环：把某个输出接回前面的输入形成**环**，用 `IF` 判退出（样例 1130：`Twitter → IF`，
  `IF` 的 false 口接 `NoOp` 收尾，用 `$runIndex` 而不是业务变量判终止）。
- 批量循环用 `Loop Over Items`（`n8n-nodes-base.splitInBatches`）：**两个输出口**，
  `main[0]` = done（全部处理完），`main[1]` = loop（每次一批）；终止判据是
  `{{$("Loop Over Items").context["noItemsLeft"]}}`，当前批次序号是 `currentRunIndex`。
  官方警告：**终止条件写错 → 死循环**。

### 2.8 子流程

`Execute Sub-workflow` 节点 + 被调方以 `Execute Sub-workflow Trigger`（画布名
"When Executed by Another Workflow"）开头。

- 来源四种：**Database**（按 workflow ID / 从列表选）、**Local File**（本地 JSON 路径）、
  **Parameter**（把工作流 JSON 直接塞进参数）、**URL**。
- 输入：被调方 trigger 的 "Input data mode"（字段 / JSON 示例 / 接受全部）；父节点缺项传 `null`，
  可选「尝试类型转换」。
- 输出：**子流程最后一个节点**的输出回到父节点。
- 选项 `Wait for Sub-Workflow Completion`：关掉则父流程不等（**fire-and-forget**）。
- n8n 3.0 移除了 "Run once for each item" 模式（旧节点设成该模式会直接失败）。
- 子流程转换（1.97+）有**结构约束**：选区必须连续、不含 trigger、只有单一入口节点与单一出口
  节点，且入口节点不能是 Merge、出口不能是 IF（即**不能跨分支切**）。

来源：[Break workflows into smaller parts](https://docs.n8n.io/build/flow-logic/break-workflows-into-smaller-parts.md)、
[Execute Sub-workflow](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.executeworkflow.md)、
[Convert to sub-workflows](https://docs.n8n.io/build/flow-logic/convert-to-sub-workflows.md)。

### 2.9 凭证与版本字段

- **凭证**：`node.credentials[<credentialType>] = {id, name}`。导出**不含 secret**；模板里
  只剩名字字符串（样例 1130：`"credentials": {"twitterOAuth1Api": "Dummy Account"}`）。
- **版本字段**：`versionId`（工作流快照 UUID）、逐节点 `typeVersion`、
  `settings.executionOrder`（`"v0"`/`"v1"`）。**没有顶层 schema 版本号**——
  「这个导出能不能导入」由节点 `typeVersion` 决定，不看文件版本。
- `active`（是否发布）、`pinData`（编辑器固定数据，导出会带上，导入时应丢弃）。

---

## 3. Dify

### 3.1 导出/存储结构

Dify DSL 是 **YAML**。旧导出是单个 `.yml`；**1.18.0 起导出 `.ifpkg` 应用包**
（ZIP，内含 `app.yaml` + 图标/技能等附属文件）。来源：
[Key Concepts → Dify DSL](https://docs.dify.ai/en/learn/key-concepts)、
[Export and Import Apps](https://docs.dify.ai/en/self-host/use-dify/workspace/export-import-apps.md)。

顶层（较新导出，样例 mcp_server_integration）：

```yaml
app:
  description: ''
  icon: 🤖
  icon_background: '#FFEAD5'
  mode: advanced-chat        # workflow | advanced-chat | chat | completion | agent-chat
  name: Assistant_1
  use_icon_as_answer_icon: false
dependencies: []             # 插件依赖（例如 langgenius/bedrock:0.0.x@sha256:…）
kind: app
version: 0.1.5               # DSL 版本
workflow:
  conversation_variables: [] # 仅 chatflow
  environment_variables: []
  features: {file_upload: {...}, opening_statement: '', retriever_resource: {...}, …}
  graph:
    edges: [...]
    nodes: [...]
    viewport: {x: 249, y: 172.5, zoom: 1}
```

更老的导出（样例 andrew_translation_agent）**没有 `kind` 与 `version`**，只有 `app` + `workflow`，
说明 DSL 版本字段本身是后加的、且缺失时由导入器补。

### 3.2 节点模型

```yaml
- data:
    desc: ''
    title: LLM 3
    type: llm
    selected: false
    model: {provider: bedrock, name: 'us.anthropic.…', mode: chat,
            completion_params: {temperature: 0.7}}
    prompt_template:
    - {id: fd1f1326-…, role: system, text: 'You are an expert linguist … {{#1719155682798.source_lang#}} …'}
    context: {enabled: false, variable_selector: []}
    vision: {enabled: false}
  height: 97
  id: '1719156156959'
  position: {x: 992, y: 282}
  positionAbsolute: {x: 992, y: 282}
  sourcePosition: right
  targetPosition: left
  type: custom                 # 固定 "custom"（ReactFlow 自定义节点）
  width: 244
```

`data.type` 是真正的节点种类。官方前端源码的 `BlockEnum`（逐字）：

```ts
Start:'start' StartPlaceholder:'start-placeholder' End:'end' Answer:'answer'
LLM:'llm' KnowledgeRetrieval:'knowledge-retrieval' KnowledgeRetrievalV2:'knowledge-retrieval-v2'
QuestionClassifier:'question-classifier' IfElse:'if-else' Code:'code'
TemplateTransform:'template-transform' HttpRequest:'http-request'
VariableAssigner:'variable-assigner' VariableAggregator:'variable-aggregator' Tool:'tool'
ParameterExtractor:'parameter-extractor' Iteration:'iteration' DocExtractor:'document-extractor'
ListFilter:'list-operator' IterationStart:'iteration-start' Assigner:'assigner' Agent:'agent'
AgentV2:'agent-v2' Loop:'loop' LoopStart:'loop-start' LoopEnd:'loop-end'
HumanInput:'human-input' HumanInputV2:'human-input-v2' DataSource:'datasource'
DataSourceEmpty:'datasource-empty' KnowledgeBase:'knowledge-index'
TriggerSchedule:'trigger-schedule' TriggerWebhook:'trigger-webhook' TriggerPlugin:'trigger-plugin'
```

`CommonNodeType` 里还有三个迁移相关字段：`error_strategy`、`retry_config`、`default_value`，
以及容器归属 `isInIteration / iteration_id / isInLoop / loop_id`。来源：
[`web/app/components/workflow/types.ts`](https://github.com/langgenius/dify/blob/main/web/app/components/workflow/types.ts)。

### 3.3 连接/边语义

```yaml
edges:
- data: {isInIteration: false, sourceType: if-else, targetType: llm}
  id: 1738746410372-true-1738746481043-target
  source: '1738746410372'
  sourceHandle: 'true'      # ← 分支名；线性边是 'source'
  target: '1738746481043'
  targetHandle: target
  type: custom
  zIndex: 0
```

- **节点主键是 `id`（字符串）**，`source`/`target` 都引用 id；`answer` 这类节点 id 可以是
  字面量（样例 mcp：`target: answer`）。
- **分支 = `sourceHandle`**：线性 `'source'`；if-else 的 `'true'`/`'false'`/`'elif-N'`/`'else'`
  （样例 eks 里出现多条 `sourceHandle: 'true'`）。这与 n8n 的「端口下标」是同一类信息，
  但用**命名**表达。
- **fan-in = 多条边指向同一 `target`**（+ `targetHandle`）。互斥分支的汇聚有专门的
  `variable-aggregator` 节点（"Converge exclusive workflow branches into a single output"）。
- **没有 join 策略**：Dify 没有 any_success/quorum 这类语义；一条边意味着「上游执行完
  才轮到下游」，分支没走 → 下游拿到空/未定义值（靠 aggregator 或 if-else 兜）。
- 容器（iteration/loop）的子节点与被调图**平铺在同一个 `graph.nodes`** 里，靠
  `isInIteration`/`iteration_id` 关联（`IterationStart`/`LoopStart`/`LoopEnd` 是边界标记节点）。
  （容器在 DSL 里的具体键名本次未逐字取到 → **推断**。）

### 3.4 表达式语言与作用域

三种引用形态，各有出处：

1. **文本插值 `{{#<node_id>.<field>#}}`**：LLM 提示词/模板文本里（样例 andrew、eks）。
2. **结构化选择器 `value_selector: [node_id, field]`**：end 输出、if-else 条件、迭代输入等
   （样例 andrew 的 `outputs[].value_selector`）。
3. **`{{variable_name}}`**：if-else 文档给出的简写（也用于 Jinja2 `template` 节点/代码节点）。

作用域：`<node_id>.<output_field>` + `sys.*`（`sys.user_id`/`sys.app_id`/`sys.workflow_id`/
`sys.workflow_run_id`/`sys.timestamp`，chatflow 另有 `sys.conversation_id`/`sys.dialogue_count`）
+ `environment_variables` + chatflow 的 `conversation_variables`。文本转换用 **Jinja2**，
代码节点用 **Python / JavaScript**。来源：
[Key Concepts → Variables](https://docs.dify.ai/en/learn/key-concepts)。

### 3.5 触发器

**Start 节点**是统一起点，两种：`User Input`（按需，API/web 调用）与 **Trigger 节点**
（`trigger-schedule` 定时、`trigger-webhook` 外部事件、`trigger-plugin` 集成事件）。
Chatflow 每轮对话触发。工作流**必须有 start**。来源：
[Start Node](https://docs.dify.ai/en/self-host/use-dify/nodes/start.md)、
[Trigger 概览](https://docs.dify.ai/en/self-host/use-dify/nodes/trigger/overview.md)。

### 3.6 错误处理与重试

只有 **LLM / HTTP / Code / Tool** 四类节点有开箱错误处理，三态：

| 模式 | 行为 |
|---|---|
| `None`（默认） | 节点失败 → **整条工作流停止**，返回原始错误 |
| `Default Value` | 失败时用备用值继续（类型必须与节点输出一致） |
| `Fail Branch` | 失败走一条**独立的错误分支**（橙色边） |

错误时额外暴露 `error_type` / `error_message` 两个变量。节点级还有 `retry_config`（类型定义里
存在，文档未展开说明）。**loop 内子节点失败 → loop 立即整体终止**；**iteration** 三态：
`terminated`（默认）/ `continue-on-error`（失败项输出 `null`，保持下标）/
`remove-abnormal-output`（输出数组变短）。来源：
[Handle Errors](https://docs.dify.ai/en/self-host/use-dify/build/predefined-error-handling-logic.md)、
[Iteration](https://docs.dify.ai/en/self-host/use-dify/nodes/iteration.md)。

### 3.7 循环

两种，都是**容器节点**：

- **Iteration**：对数组逐项跑内部子图；内置变量 `items`、`index`；串行或**并行（≤10 项）**；
  三种错误模式（见上）。输出是结果数组。
- **Loop**：**带状态**的重复（每轮基于上一轮结果），有 **loop variables**（跨轮保留、循环后可见）、
  **终止条件表达式**（如 `quality_score > 0.9`）、**最大轮数**、以及 **Exit Loop 节点**
  （立即退出）。终止条件 / 最大轮数 / Exit Loop 三者任一满足即停；都不给就只受最大轮数约束。
  来源：[Loop](https://docs.dify.ai/en/self-host/use-dify/nodes/loop.md)。

此外还有「单条执行路径最多 50 个节点」（`MAX_TREE_DEPTH`）的深度限制。

### 3.8 子流程

DSL 里**没有独立的「调用子工作流」节点类型**（`BlockEnum` 无对应项，2026-12-07 的文档索引
也没有该节点页）。Dify 的复用方式是**把工作流当作 tool**：`Tool` 节点调用
「workflow tool」，导出文档明确说应用包里会携带 "workflows your app calls as tools"，
并且「导入一个带有被当作工具调用的工作流的包需要 Owner/Admin 角色」。来源：
[Export and Import Apps](https://docs.dify.ai/en/self-host/use-dify/workspace/export-import-apps.md)、
[Orchestration Logic](https://docs.dify.ai/en/self-host/use-dify/build/orchestrate-node.md)。

### 3.9 凭证与版本字段

- **凭证**：模型 provider 与工具凭证属于**工作空间**，`Export and Import Apps` 的
  「What the Export Leaves Behind」逐条列出：**Model and tool credentials**、Service API keys、
  Linked knowledge bases、Used integrations……都**不进导出**。
  唯一的秘密载体是 **Secret 类型的环境变量**：导出时可选 "Export secret values"，
  **默认不导出**（值留空，由导入方填）；版本历史导出**从不**包含 secret。
- **版本字段**：顶层 `version`（DSL 版本；样例为 `0.1.5`）+ `kind: app`。
  兼容规则是**按 Dify 版本**说的：1.19.0+ 导出的包只能导入 1.19.0+，1.18.x 导出的只能导入
  1.18.0+；要往更早版本搬，就把 `.ifpkg` 解压、只拿里面的 `app.yaml` 单独导入。
  DSL 版本常量在源码 `api/constants/dsl_version.py`；**本次未能取到该文件正文**
  （GitHub 页面只返回导航、jsDelivr 对 `.py` 返回 octet-stream、api.github.com 限流），
  因此**当前 DSL 版本号：未确认**（社区材料提到 0.6.0/0.7.0，未采信为结论）。

---

## 4. GitHub Actions

### 4.1 结构与存储

YAML 文件，必须放在仓库的 `.github/workflows/`，扩展名 `.yml`/`.yaml`。顶层键（官方语法页
逐节列出）：`name`、`run-name`、`on`、`permissions`、`env`、`defaults`、`concurrency`、`jobs`。

```yaml
name: Node.js CI
on:
  push: {branches: [ $default-branch ]}
  pull_request: {branches: [ $default-branch ]}
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      matrix: {node-version: [18.x, 20.x, 22.x]}
    steps:
    - uses: actions/checkout@v4
    - name: Use Node.js ${{ matrix.node-version }}
      uses: actions/setup-node@v4
      with: {node-version: '${{ matrix.node-version }}', cache: 'npm'}
    - run: npm ci
```

**没有节点图**：`jobs` 是 job 的映射（`jobs.<job_id>`），job 内是**有序 `steps` 数组**。
来源：[Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)、
官网 Markdown 源 [`github/docs`](https://github.com/github/docs/blob/main/content/actions/reference/workflows-and-actions/workflow-syntax.md)。

### 4.2 步骤模型（job / step）

job 键：`name`、`permissions`、`needs`、`if`、`runs-on`、`environment`、`concurrency`、`outputs`、
`env`、`defaults`、`steps`、`timeout-minutes`、`strategy`（`matrix`/`include`/`exclude`/
`fail-fast`/`max-parallel`）、`continue-on-error`、`container`、`services`、
可复用工作流用的 `uses`/`with`/`secrets`。

step 键：`id`、`if`、`name`、`uses`（action）或 `run`（shell 命令）、`with`、`env`、
`working-directory`、`shell`、`continue-on-error`、`timeout-minutes`
（新版还有 `background`/`wait`/`wait-all`/`cancel`/`parallel`）。

step 之间**没有依赖语法**，只能顺序执行；「并行」只在 job 层与 `matrix` 层。

### 4.3 连接/边语义

- **`jobs.<job_id>.needs`**：job 级 DAG。语义：等待列出的全部 job；**默认只要某个前置 job
  失败/取消/跳过，本 job 就被 skip**，除非 `if` 里显式用状态函数覆盖。
  来源：[`jobs.<job_id>.needs`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idneeds)。
- **`if`**：job/step 级条件；**在 `strategy.matrix` 展开之前求值**；条件不成立 → 标记
  **skipped**（不是失败）。来源：[`jobs.<job_id>.if`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idif)。
- **`strategy.matrix`**：笛卡尔积 fan-out（`include` 追加、`exclude` 剔除），`max-parallel`
  限并发，`fail-fast`（默认 true）在一个组合失败时取消其余组合。这是 GHA **唯一的
  "循环 + 并行"** 机制。
- **`concurrency`**（workflow 级与 job 级）：`group` + `cancel-in-progress`，用于**互斥/取消**，
  不是 fan-in。
- **fan-in 的数据面**是 `needs.<job>.outputs.<name>`（job 的 `outputs` 映射）。

### 4.4 表达式与作用域

`${{ … }}`，语言是**受限表达式**（不是通用 JS）：

- 字面量：`boolean`/`null`/`number`/`string`（字符串可用 `'…'`，单引号转义 `''`）。
- 运算符：`( )` `[ ]` `.` `!` `<` `<=` `>` `>=` `==` `!=` `&&` `||`。
- **宽松相等**：类型不同会**强制转成 number** 再比（`null→0`、`true→1`、`""→0`、数组/对象→`NaN`）；
  字符串比较**忽略大小写**；`NaN` 参与关系比较恒 `false`。
- 函数：`contains` / `startsWith` / `endsWith` / `format` / `join` / `toJSON` / `fromJSON` /
  `hashFiles`，以及状态函数 `success()` / `failure()` / `always()` / `cancelled()`。
- 上下文：`github` `env` `vars` `job` `jobs` `steps` `needs` `inputs` `matrix` `strategy`
  `secrets` `runner`；`steps.<id>.outputs.<x>` 恒为字符串。
- **`if` 的隐式默认**：不含状态函数的 `if` 会在前面自动加 `success()`；所以要把
  「失败时才跑」写成 `if: ${{ failure() }}`，要「不管成败都跑」写 `if: ${{ !cancelled() }}`
  （官方明确不建议用 `always()` 做关键步骤）。

来源：[Expressions](https://docs.github.com/en/actions/reference/workflows-and-actions/expressions)、
[Contexts](https://docs.github.com/en/actions/reference/workflows-and-actions/contexts)。

### 4.5 触发器

`on` 下的**事件名**：`push`、`pull_request`、`schedule`（POSIX 5 段 cron，UTC）、
`workflow_dispatch`（人工，带 `inputs`）、`workflow_call`（被复用）、`release`、`issues` 等；
事件可带过滤：`branches`/`branches-ignore`/`tags`/`paths`/`paths-ignore`/`types`。
过滤模式有自己的迷你语法（`*`、`**`、`?`、`+`、`[]`、`!` 取反）。

来源：[Events that trigger workflows](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows)、
[Workflow syntax §`on`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#on)。

### 4.6 错误处理与重试

- **job 失败**：任一 step 非零退出即 job 失败（除非该 step/该 job 有 `continue-on-error: true`）。
- **传播**：前置 job 失败 → 依赖它的 job **skip**；用 `if: ${{ failure() }}` 做错误分支，
  `if: ${{ always() }}` / `!cancelled()` 做必跑收尾。
- **没有内建 retry 语法**（重试要自己写 step 循环或依赖 action 自己的实现）。
- **超时**：`jobs.<job_id>.timeout-minutes`、`jobs.<job_id>.steps[*].timeout-minutes`（正整数）。
- **矩阵容错**：`strategy.fail-fast: false`、`jobs.<job_id>.continue-on-error`（可为表达式，
  如 `${{ matrix.experimental }}`）。
来源：[`jobs.<job_id>.continue-on-error`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idcontinue-on-error)、
[`strategy.fail-fast`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#jobsjob_idstrategyfail-fast)。

### 4.7 循环

**没有循环语法**。只有 `strategy.matrix`（对预声明组合 fan-out）。要「跑 N 次 / 直到条件」，
只能写 shell 循环或把逻辑塞进一个 `run:` 步骤。

### 4.8 子流程（可复用工作流）

两条路：

1. **可复用工作流**：调用方 `jobs.<id>.uses: ./.github/workflows/x.yml`（或 `owner/repo/.github/workflows/x.yml@ref`），
   传参 `with:`（对应 `on.workflow_call.inputs`，**必须声明 `type`**：`boolean`/`number`/`string`），
   传 secret `secrets:` 或 `secrets: inherit`；被调方用 `on.workflow_call.outputs` 把
   `jobs.<job>.outputs` 映射成 `outputs.<name>.value`。传入未声明的 input/secret 是**错误**。
2. **composite action**（`uses: ./.github/actions/x`）——step 级复用，粒度更小。

来源：[Reusing workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows)、
[Workflow syntax §`on.workflow_call`](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax#onworkflow_call)。

### 4.9 凭证与版本字段

- **凭证**：`secrets.*`（仓库/组织/环境级），`secrets.GITHUB_TOKEN` 由平台注入；
  `on.workflow_call.secrets.<id>` 声明 + `required`；`secrets: inherit` 整包透传。
  **文件里永远不出现 secret 值**。
- **版本字段**：**没有 schema 版本号**。workflow 由 git 提交版本化；外部依赖靠
  `uses: <action>@<ref>`（tag/SHA）锁定——这是「兼容字段」的实际形态。
- `permissions` 是对 `GITHUB_TOKEN` 的**显式收窄**，默认权限随仓库设置变化。

---

## 5. 对照矩阵

图例：**有** = 原生一等构造；**部分** = 只能间接表达/需约定；**无** = 没有对应物。
最后一列是**给 #675 与导入器用的映射/降级**。

| # | 构造 | n8n | Dify | GHA | 我们的 flow | 映射 / 降级 |
|---|---|---|---|---|---|---|
| 1 | 文件形态 | JSON | YAML（1.18+ 为 `.ifpkg` ZIP） | YAML | JSON | 导入器按扩展名/魔数分派；`.ifpkg` 当 ZIP 解 `app.yaml` |
| 2 | 顶层元数据 | `name/nodes/connections/pinData/meta/settings/versionId/tags/active` | `kind/version/app/dependencies/workflow` | `name/run-name/on/permissions/env/defaults/concurrency/jobs` | `{schema,id,version,desc,layout,flow}`（`layout` 与 `flow` 同级） | 名字→`id`/`desc`；UI 坐标→顶层 `layout`；其余丢弃 |
| 3 | 节点/步骤单元 | 节点=对每条 item 执行；有 `typeVersion` | 节点=图节点（含容器） | step=job 内一条命令/action | step=**一次能力调用**（loop 内 N 次） | 粒度不同，必须按「数据依赖」重组而非按节点搬 |
| 4 | 主键 | 节点 **name** | 节点 **id** | job_id / step_id | step `id` | n8n 重名即断边；导入时用 name→id 建表 |
| 5 | 连接表达 | `connections[src][main][源端口]=[{node,index:目标端口}]` | `edges[{source,sourceHandle,target,targetHandle}]` | `needs: [job]`（仅 job 级） | `needs: [step]` | 单出口边直接映射；多出口需拆分支 |
| 6 | 分支（多出口） | `IF`/`Switch` 多端口；`onError:continueErrorOutput` 额外错误口 | `sourceHandle: 'true'/'false'/'elif-N'/'else'` | `if:` 条件 + job skip | **无多出口** | 拆成互补 `when` + `join: no_failure`（金样例 2） |
| 7 | fan-in / join | `Merge` 节点的**多输入端口**，无策略 | 多条边指向同一 target；`variable-aggregator` | `needs` 全成功才跑（默认） | 5 种 `join` | `Merge(append)`→`best_effort`；GHA 默认→`all_success`；互斥分支→`no_failure` |
| 8 | 条件执行 | 节点内条件/IF 端口 | if-else 节点 | job/step `if`（默认 `success()`） | `when` | 节点内条件 → 无法表达，须拆成独立 step 或占位 |
| 9 | 表达式语言 | **任意 JS**（vm 沙箱） | `{{#id.field#}}` + Jinja2 + Python/JS 代码节点 | 受限表达式（宽松相等） | 封闭算子集（严格类型） | 纯取值/比较可翻译；`$if/$default/$map` 有对应；其余**拒绝** |
| 10 | 表达式作用域 | 当前 item + 任意已执行节点（按名） | `<node_id>.<field>` + `sys.*` + 环境/会话变量 | 12 个上下文对象 | `/input /const /steps/<祖先> /reply /item /index /acc /chunk /run` | n8n「任意节点」→必须补 `needs`（否则加载期拒绝）；`sys.*`→`/run` 或丢弃 |
| 11 | 触发器·手动 | `manualTrigger` 节点 | User Input start | `workflow_dispatch` | 入口能力（`capability`）+ `flow.trigger` | 手动触发→`capability`；`inputs`→`input_schema` |
| 12 | 触发器·定时 | `scheduleTrigger`（6 段 cron/间隔，多条规则，错过策略） | `trigger-schedule` | `on.schedule`（5 段 cron，UTC） | `interval`/`cron`（6 段 + 固定 offset，2026-12-08 #705 起） | n8n 末位秒移到首位；GHA 5 段在首位补 0；错过策略丢弃 |
| 13 | 触发器·事件 | `webhook`/app trigger 节点 | `trigger-webhook`/`trigger-plugin` | 全部 `on.*` 事件 | **无** | 只能降级为「入口能力 + 外部调用」，或拒绝并报告 |
| 14 | 错误策略（节点级） | `onError` 三态 + `continueOnFail` | `None`/`Default Value`/`Fail Branch` | step `continue-on-error` | `on_error: fail/continue` | `continueRegularOutput`/`Default Value`→`continue`；`stopWorkflow`→`fail` |
| 15 | 错误分支 | `continueErrorOutput` 走额外端口 | Fail Branch（橙色边） | `if: failure()` 的后续 step | **部分**（`when` 可读 `/steps/<id>/status`·`class`） | 错误分支 step 用 `join: best_effort` + `when: {"$exists":"/steps/x/class"}`；读不到 detail、失败 step 无 output、run 终态记账不同 → 报告标不等价 |
| 16 | 重试 | `retryOnFail/maxTries/waitBetweenTries` | `retry_config`（类型存在，文档未展开） | **无**（自己写） | `retry{attempts,backoff_ms}` + 类别/安全门 | 次数映射；退避夹取；`waitBetweenTries` 单位需换算（ms） |
| 17 | 超时 | 部分（节点参数/节点设置里有超时项，键名未逐个核对） | 部分（工作流与节点层有超时/重试设置，文档未展开） | `timeout-minutes`（job/step） | `timeout`（秒，受平台上限夹取） | 分钟→秒；GHA 的 job 超时不能平摊到每个 step，建议只设入口 step |
| 18 | 循环·数组 | item 机制 + `Loop Over Items`（**回边成环**） | `iteration` 容器（`items`/`index`，并行≤10） | `matrix`（笛卡尔积） | `loop{over,max,filter,parallel,max_failures}` | n8n 回边→`loop`（**唯一合法降级**）；容器子图→单 step 或拆流 |
| 19 | 循环·条件 | 回边 + `IF` 判终止（可能死循环） | `loop` 容器（loop 变量 + 终止条件 + 最大轮数 + Exit Loop） | 无 | `repeat{max,until,interval_ms}` | Dify loop→`repeat`；**loop 变量无处安放**（除非拆成 step 间传递） |
| 20 | 循环容错 | 无逐项容错（失败即 run 失败，除非 `onError`） | iteration 三态：terminated/continue/remove | `fail-fast: false` | `loop.max_failures` + `on_error` | `continue-on-error`→`max_failures=max`（失败项占 null）；`remove`→**无对应**（我们会保留 null 位） |
| 21 | 并行/并发 | 逻辑并行、物理串行（v1 按画布顺序） | 并行分支 + iteration 并行≤10 | job 并行 + `matrix.max-parallel` + `concurrency` | `flow_parallel_steps`/`loop.parallel`/`MAX_NEEDS` | 顺序差异要在报告里点明（n8n 分支是串行的） |
| 22 | 子流程 | `Execute Sub-workflow`（DB/文件/内联/URL；可不等） | 工作流**发布为 tool** 再调 `tool` 节点 | 可复用工作流 `jobs.<id>.uses` + `workflow_call` | step target 指向另一条 flow 的入口能力 | 子流程→「先导入被调方为 flow，再把 target 指向它」；跨文件引用必须人工确认 |
| 23 | 凭证/secret | `node.credentials`（只剩 id/name） | **不进导出**；Secret 环境变量可选导出 | `secrets.*` + `GITHUB_TOKEN` | **无**（服务侧配置） | 一律降级为「待填参数 + 报告」；绝不落盘 secret |
| 24 | 版本字段 | `versionId` + 逐节点 `typeVersion` + `settings.executionOrder` | `version`（DSL）+ `kind` | 无（git + `@ref`） | `schema:1` + `version`（服务版本） | 记进导入报告的 `source.version`；不参与运行时校验 |
| 25 | 预算/限额 | 无（有执行超时/内存） | 单路径 ≤50 节点、并行 ≤10 | 无 | 定义期 128 step / 64 needs / 深度 8；run 级三层预算 | 超限一律加载期 `flow.limit` 拒绝并报告来源位置 |
| 26 | UI 坐标 | `position: [x,y]` | `position`/`positionAbsolute`/`viewport` | 无 | 定义文档顶层 `layout.positions`（与 `flow` 同级） | 有则写，无则留空；引擎不读 |
| 27 | 数据模型 | item 数组（二维） | 单值 + 数组类型变量 | 字符串/JSON 输出 | 单值（mapped output） | item 数组→`loop` 的数组或值节点构造；二元性是最容易静默错的地方 |
| 28 | 人工闸门 | 无内建（社区模板） | `human-input` 节点 | `environment` 保护规则（部分） | `gate` + `flow.approve` | Dify human-input→`gate`（**部分**：无表单渲染） |
| 29 | 流式输出 | 无（有 streaming 参数但非图语义） | `answer` 节点流式 | 无 | `stream{collect,fold}` | 一般不映射；`answer` 流式→丢流式、保留最终值 |
| 30 | 完成通知 | error workflow / 后续节点 | 无（end 输出） | 末 step | `on_complete`/`on_error` | 无对应时留空；不要用「最后一步」假装通知 |

---

## 6. 真实样例清单

> 全部为**官方来源**的真实导出。n8n 用官方模板库 API（`api.n8n.io`）与 n8n 官方文档仓库；
> Dify 用 Dify 官方文档 + AWS 官方示例仓库（**注：未找到 LangGenius 自己发布的 DSL 样例**，
> 见 §6.4）；GHA 用 GitHub 官方 `actions/starter-workflows`。
> 「关键结构」只保留能证明结论的字段，省略号表示有删减。

### 6.1 n8n（6 个）

**N1. Add a check condition for a loop —— 回边循环 + `$runIndex` + 凭证名**
来源：[n8n.io/workflows/1130](https://n8n.io/workflows/1130)（模板 API `https://api.n8n.io/api/templates/workflows/1130`）；
官方文档 [Loop](https://docs.n8n.io/build/flow-logic/loop.md) 直接引用该工作流。

```json
{"workflow":{"nodes":[
  {"name":"On clicking 'execute'","type":"n8n-nodes-base.manualTrigger","typeVersion":1,"parameters":{}},
  {"name":"IF","type":"n8n-nodes-base.if","parameters":{"conditions":{"number":[
      {"value1":"={{$runIndex}}","value2":4}]}},"typeVersion":1},
  {"name":"Twitter","type":"n8n-nodes-base.twitter","parameters":{"text":"Hello from n8n!"},
   "credentials":{"twitterOAuth1Api":"Dummy Account"},"typeVersion":1},
  {"name":"NoOp","type":"n8n-nodes-base.noOp","typeVersion":1}],
 "connections":{
  "On clicking 'execute'":{"main":[[{"node":"Twitter","type":"main","index":0}]]},
  "Twitter":{"main":[[{"node":"IF","type":"main","index":0}]]},
  "IF":{"main":[[{"node":"Twitter","type":"main","index":0}],
                [{"node":"NoOp","type":"main","index":0}]]}}}}
```

证明：IF 两个输出口（true=`main[0]`→Twitter、false=`main[1]`→NoOp）、**`Twitter→IF→Twitter` 是环**、
表达式 `={{$runIndex}}`、凭证只剩名字、无 `needs` 概念。

**N2. Joining different datasets —— Merge 多输入口（enrich/内连接/并集）**
来源：[n8n.io/workflows/1747](https://n8n.io/workflows/1747)，官方文档 [Merge data](https://docs.n8n.io/build/flow-logic/merge-data.md) 引用。

```json
{"nodes":[
  {"name":"A. Ingredients","type":"n8n-nodes-base.code","typeVersion":1},
  {"name":"B. Recipe quantities","type":"n8n-nodes-base.code","typeVersion":1},
  {"name":"Merge recipe","type":"n8n-nodes-base.merge",
   "parameters":{"mode":"combine","joinMode":"enrichInput1",
                 "mergeByFields":{"values":[{"field1":"Name","field2":"Name"}]}},"typeVersion":2},
  {"name":"Super Band","type":"n8n-nodes-base.merge","parameters":{},"typeVersion":2},
  {"name":"Note","type":"n8n-nodes-base.stickyNote","parameters":{"content":"# 3. Add items…"}}],
 "connections":{
  "A. Ingredients":{"main":[[{"node":"Merge recipe","type":"main","index":0}]]},
  "B. Recipe quantities":{"main":[[{"node":"Merge recipe","type":"main","index":1}]]},
  "On clicking 'execute'":{"main":[[{"node":"A. Ingredients Needed","type":"main","index":0},
                                   {"node":"B. Ingredients in stock","type":"main","index":0},
                                   {"node":"A. Ingredients","type":"main","index":0}]]}}}
```

> 本片段**省略了未列出的节点与连接**：`On clicking 'execute'`（`manualTrigger`，扇出源）、
> `A. Ingredients Needed` 与 `B. Ingredients in stock`（`code`，被扇出的目标）、
> `Ingredients in stock from recipe`（第三个 `merge`，入边来自上面两个 `code`）、
> `A. Queen` / `B. Led Zeppelin`（`code`）到 `Super Band` 的两条入边。上面列出的每条边，
> 两端都能在片段或本说明里对上。

证明：fan-in 是**目标节点的输入端口号**（`index:0`/`index:1`）；合并模式靠 `parameters.mode`；
同一个源节点的一个输出口可以扇出到多个目标；`stickyNote` 混在 `nodes` 里。

**N3. Merge greetings（同模式不同 `typeVersion`）**
来源：[n8n.io/workflows/655](https://n8n.io/workflows/655)，官方文档 [Merge](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.merge.md) 的逐步示例。

```json
{"nodes":[
  {"name":"Merge (name + language + greeting)","type":"n8n-nodes-base.merge",
   "parameters":{"mode":"combine","options":{},"fieldsToMatchString":"language"},"typeVersion":3}],
 "connections":{
  "Sample data (name + language)":{"main":[[{"node":"Merge (name + language + greeting)","index":0}]]},
  "Sample data (greeting + language)":{"main":[[{"node":"Merge (name + language + greeting)","index":1}]]}}}
```

> 本片段省略了两个源节点 `Sample data (name + language)`、`Sample data (greeting + language)`
> （均为 `code`）；它们各自只有一条出边，就是下面这两条。

证明：**同一 `type`、不同 `typeVersion` 参数形状不同**（v2 用 `mergeByFields.values[]`，v3 用
`fieldsToMatchString`）；版本字段是**逐节点**的，导入器必须按版本分派。

**N4. Merge multiple runs into one —— Loop Over Items 双出口 + `noItemsLeft` + 完整工作流记录**
来源：[n8n.io/workflows/1814](https://n8n.io/workflows/1814)，官方文档 [Merge data](https://docs.n8n.io/build/flow-logic/merge-data.md) 引用。

```json
{"id":"ynTqojfUnGpG2rBP","name":"Merge multiple runs into one","tags":[],"active":false,
 "settings":{"executionOrder":"v1"},"versionId":"0fd71e8c-7938-43a3-acec-fe746a183f9c",
 "pinData":{},
 "nodes":[
  {"name":"Loop Over Items","type":"n8n-nodes-base.splitInBatches","typeVersion":3,"parameters":{"options":{}}},
  {"name":"Wait","type":"n8n-nodes-base.wait","webhookId":"bfa744d6-…","parameters":{"unit":"seconds"}},
  {"name":"Done looping?","type":"n8n-nodes-base.if","parameters":{"conditions":{"boolean":[
     {"value1":"={{$node[\"Loop Over Items\"].context[\"noItemsLeft\"]}}","value2":true}]}}}],
 "connections":{
  "Loop Over Items":{"main":[[],[{"node":"Wait","type":"main","index":0}]]},
  "Wait":{"main":[[{"node":"NoOp","type":"main","index":0}]]},
  "Done looping?":{"main":[[{"node":"Merge loop items","index":0}],
                            [{"node":"Loop Over Items","index":0}]]}}}
```

> 本片段省略了 `On clicking 'execute'`（`manualTrigger`）、`Customer Datastore`
> （`n8nTrainingCustomerDatastore`）、`NoOp`（`noOp`）、`Merge loop items`（`code`）四个节点，
> 以及 `On clicking 'execute' → Customer Datastore → Loop Over Items` 两条边与
> `Merge loop items` 之后的边。列出的三条连接里，`NoOp` 与 `Merge loop items` 就是这两个
> 被省略的目标节点。

证明：`Loop Over Items` 的 `main[0]`=done（**空数组 = 该口未连**）、`main[1]`=loop；
**`Done looping? → Loop Over Items` 又是一条回边**；`executionOrder: v1`；
`$node["X"].context["noItemsLeft"]` 这种「节点运行期上下文」在表达式里可见（我们无法表达）。

**N5. Comparing data with the Compare Datasets node —— 单节点 4 个输出口**
来源：[n8n.io/workflows/1943](https://n8n.io/workflows/1943)，官方文档 [Merge data](https://docs.n8n.io/build/flow-logic/merge-data.md) 引用。

```json
{"nodes":[
  {"name":"Compare Datasets","type":"n8n-nodes-base.compareDatasets","typeVersion":2.3,
   "parameters":{"options":{},"mergeByFields":{"values":[{"field1":"fruit","field2":"fruit"}]}}},
  {"name":"Sticky Note","type":"n8n-nodes-base.stickyNote"}],
 "connections":{
  "Dataset 1":{"main":[[{"node":"Compare Datasets","type":"main","index":0}]]},
  "Dataset 2":{"main":[[{"node":"Compare Datasets","type":"main","index":1}]]},
  "When clicking \"Execute Workflow\"":{"main":[[{"node":"Dataset 1","index":0},{"node":"Dataset 2","index":0}]]}}}
```

> 本片段省略了 `Dataset 1` / `Dataset 2`（`code`）与 `When clicking "Execute Workflow"`
> （`manualTrigger`）三个节点；它们只作为下面三条连接的源出现。`Sticky Note` 只出现在
> `nodes` 里、没有任何连接。

证明：**输出口数量是节点类型自带的属性**（Compare Datasets 最多 4 个分支），导入器不能假设「一个节点一个输出」。

**N6. RSS feed example —— n8n 官方文档仓库里的可导入 JSON（权威导出形状）**
来源：[n8n-docs `_workflows/…/rss-feed-example.json`](https://github.com/n8n-io/n8n-docs/blob/main/docs/_workflows/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches/rss-feed-example.json)，
被 [Loop Over Items](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches.md) 页面直接嵌入。

```json
{"name":"RSS feed example",
 "nodes":[
  {"name":"When clicking ‘Execute workflow’","type":"n8n-nodes-base.manualTrigger",
   "typeVersion":1,"position":[0,0],"id":"e6e1cfe6-…"},
  {"name":"RSS Read","type":"n8n-nodes-base.rssFeedRead","typeVersion":1.1,
   "parameters":{"url":"={{ $json.url }}"}},
  {"name":"Loop Over Items","type":"n8n-nodes-base.splitInBatches","typeVersion":3,
   "parameters":{"options":{}}}],
 "connections":{"RSS Read":{"main":[[{"node":"Loop Over Items","type":"main","index":0}]]},
                "Loop Over Items":{"main":[[],[{"node":"RSS Read","type":"main","index":0}]]}},
 "pinData":{},"meta":{"instanceId":"cb484ba7…"}}
```

> 本片段省略了 `Code`（`n8n-nodes-base.code`）节点，以及
> `When clicking ‘Execute workflow’ → Code`、`Code → Loop Over Items` 两条边。

证明：**最小导出骨架就是 `{name, nodes, connections, pinData, meta}`**；`Loop Over Items` 的 batch
循环是「loop 口 → 处理节点 → 回边」；表达式在参数里带 `=` 前缀；节点 `position` 是元数据。

### 6.2 Dify（3 个）

> 三个都取自 **AWS 官方示例仓库** `aws-samples/dify-aws-tool`（Dify 官方文档未提供可下载 DSL）。
> 两个是 `version: 0.1.5` + `kind: app`，一个是无版本字段的早期导出——正好覆盖两代格式。

**D1. translation-agent（无 `kind`/`version` 的早期导出；LLM 链 + `{{#id.field#}}`）**
来源：[`workflow/andrew_translation_agent.yml`](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/andrew_translation_agent.yml)（仓库 README 的 Workflows 表登记）。

```yaml
app: {description: "复刻 andrewyng/translation-agent", icon: "🤖", icon_background: '#FFEAD5',
      mode: workflow, name: translation-agent}
workflow:
  features: {file_upload: {...}, opening_statement: '', ...}
  graph:
    edges:
    - data: {isInIteration: false, sourceType: start, targetType: llm}
      id: 1719155682798-source-1719155705207-target
      source: '1719155682798'
      sourceHandle: source
      target: '1719155705207'
      targetHandle: target
      type: custom
    nodes:
    - data: {type: start, title: 开始,
             variables: [{label: source_text, variable: source_text, type: paragraph, required: true,
                          max_length: 5000}]}
      id: '1719155682798'
      type: custom
    - data: {type: llm, title: LLM 3,
             model: {provider: bedrock, name: 'anthropic.claude-3-sonnet-20240229-v1:0', mode: chat,
                     completion_params: {temperature: 0.7}},
             prompt_template: [{role: system, text: 'translate from {{#1719155682798.source_lang#}} to
                                {{#1719155682798.target_lang#}}'}]}
      id: '1719156156959'
    - data: {type: end, outputs: [{variable: translation, value_selector: ['1719156156959','text']}]}
      id: '1719156275567'
    viewport: {x: 226.4, y: 207.1, zoom: 0.7438}
```

> 本片段省略了 id 为 `1719155705207`、`1719155983575` 的两个 `llm` 节点及其入边。源文件的完整连接
> 是一条链：`start 1719155682798` → `llm 1719155705207` → `llm 1719155983575` →
> `llm 1719156156959`（片段里的「LLM 3」）→ `end 1719156275567`（片段里的「结束」）；
> 片段里列出的那条 `start → 1719155705207` 是被省略链路的**第一段**。

证明：**没有 `kind`/`version` 的旧格式存在**（导入器必须容忍）；`edges` 是显式数组、线性边
`sourceHandle: source`；节点 id 是时间戳字符串；变量两种形态并存（文本 `{{#id.field#}}` 与
结构化 `value_selector`）。

**D2. mcp_server_integration（`kind: app` + `version: 0.1.5` + 插件依赖 + agent 节点）**
来源：[`workflow/mcp_server_integration.yml`](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/mcp_server_integration.yml)。

```yaml
app: {mode: advanced-chat, name: Assistant_1, use_icon_as_answer_icon: false, ...}
dependencies: []
kind: app
version: 0.1.5
workflow:
  conversation_variables: []
  environment_variables: []
  features: {file_upload: {allowed_file_types: [image], ...}, retriever_resource: {enabled: true}, ...}
  graph:
    edges:
    - {data: {isInIteration: false, sourceType: start, targetType: agent},
       source: '1741229963681', sourceHandle: source, target: '1744037121691', targetHandle: target}
    - {data: {isInIteration: false, sourceType: agent, targetType: answer},
       source: '1744037121691', sourceHandle: source, target: answer, targetHandle: target}
    nodes:
    - {data: {type: start, variables: []}, id: '1741229963681'}
    - {data: {type: answer, answer: '{{#1744037121691.text#}}'}, id: answer}
    - {data: {type: agent, agent_parameters: {maximum_iterations: {value: 5}, model: {...}},
              agent_strategy_provider_name: hjlarry/agent/mcp_agent,
              plugin_unique_identifier: hjlarry/agent:0.0.1@f42a5a80…},
       id: '1744037121691'}
```

证明：顶层版本三件套 `kind`/`version`/`dependencies`；**节点 id 可以是字面量 `answer`**；
插件类节点靠 `plugin_unique_identifier`（含 sha256）锁定实现——这是 Dify 的「节点类型版本」。

**D3. eks_upgrade_planning（if-else 分支边 + tool 节点，多分支大图）**
来源：[`workflow/eks_upgrade_planning/eks_upgrade_planning.yml`](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/eks_upgrade_planning/eks_upgrade_planning.yml)。

```yaml
kind: app
version: 0.1.5
workflow:
  graph:
    edges:
    - {data: {isInIteration: false, sourceType: if-else, targetType: llm},
       id: 1738746410372-true-1738746481043-target,
       source: '1738746410372', sourceHandle: 'true',
       target: '1738746481043', targetHandle: target, type: custom}
    - {data: {isInIteration: false, sourceType: tool, targetType: tool},
       source: '1738829114561', sourceHandle: source, target: '1738829154148'}
    nodes:
    - {data: {type: llm, model: {provider: bedrock, name: 'us.anthropic.claude-3-7-sonnet-20250219-v1:0',
              completion_params: {temperature: 0.1, top_k: 50, top_p: 0.7}},
              prompt_template: [{role: system, text: '…参考文档：{{#1741154988163.text#}}'}]}}
```

> 本片段只摘了两条边和一个 `llm` 节点作示例：`1738746410372`（if-else）、`1738829114561` /
> `1738829154148`（tool）、`1741154988163`（被 prompt 引用）等其余节点，以及片段外的边
> **一律省略**（源文件约 1800 行）；片段里这个 `llm` 节点在源文件中的 id 是 `1741155317877`。

证明：**分支靠 `sourceHandle` 的值**（`'true'`）而非端口下标；一个节点可以有多条同 `sourceHandle`
的边（扇出）；图规模可以很大（上千行 YAML），所以**未映射节点的报告必须可定位**。

### 6.3 GitHub Actions（3 个）

**G1. `actions/starter-workflows` ci/node.js.yml（matrix + `${{ }}`）**
来源：[`ci/node.js.yml`](https://github.com/actions/starter-workflows/blob/main/ci/node.js.yml)。

```yaml
name: Node.js CI
on:
  push: {branches: [ $default-branch ]}
  pull_request: {branches: [ $default-branch ]}
jobs:
  build:
    runs-on: ubuntu-latest
    strategy:
      matrix: {node-version: [18.x, 20.x, 22.x]}
    steps:
    - uses: actions/checkout@v4
    - name: Use Node.js ${{ matrix.node-version }}
      uses: actions/setup-node@v4
      with: {node-version: '${{ matrix.node-version }}', cache: 'npm'}
    - run: npm ci
```

证明：`jobs` 是映射、steps 是数组；`matrix` 是唯一的「展开」构造；`${{ matrix.* }}` 是表达式；
`uses: …@v4` 就是版本锁。

**G2. `actions/starter-workflows` ci/python-app.yml（`permissions` + 多行 `run`）**
来源：[`ci/python-app.yml`](https://github.com/actions/starter-workflows/blob/main/ci/python-app.yml)。

```yaml
name: Python application
on: {push: {branches: [ $default-branch ]}, pull_request: {branches: [ $default-branch ]}}
permissions: {contents: read}
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
    - uses: actions/checkout@v4
    - uses: actions/setup-python@v3
      with: {python-version: "3.10"}
    - name: Install dependencies
      run: |
        python -m pip install --upgrade pip
        pip install flake8 pytest
        if [ -f requirements.txt ]; then pip install -r requirements.txt; fi
```

证明：`permissions` 是顶层收窄；步骤内是**任意 shell**（不可结构化，只能整块当不透明调用）；
`run` 里可以有 `if`——**shell 的条件跟图的 `if` 不是一回事**，导入器不要解析 shell。

**G3. `actions/starter-workflows` automation/stale.yml（定时触发 + secret）**
来源：[`automation/stale.yml`](https://github.com/actions/starter-workflows/blob/main/automation/stale.yml)。

```yaml
name: Mark stale issues and pull requests
on:
  schedule:
  - cron: $cron-daily          # 模板占位符，实际由仓库替换成 5 段 cron
jobs:
  stale:
    runs-on: ubuntu-latest
    permissions: {issues: write, pull-requests: write}
    steps:
    - uses: actions/stale@v5
      with:
        repo-token: ${{ secrets.GITHUB_TOKEN }}
        stale-issue-message: 'Stale issue message'
```

证明：`on.schedule[].cron` 是 **5 段 POSIX**（UTC）；凭证只以 `secrets.*` **引用**出现；
`permissions` 可以下沉到 job。

### 6.4 样例数量的诚实说明

| 格式 | 要求 | 实际 | 说明 |
|---|---|---|---|
| n8n | ≥6 | **6** | 5 个来自官方模板库（1130/655/1747/1814/1943，均由 n8n 官方文档正文引用）+ 1 个 n8n 官方文档仓库的 `.json`（N6） |
| Dify | ≥3 | **3** | **都不是 LangGenius 直接发布**：Dify 官方文档无可下载 DSL，官方仓库未找到可稳定引用的示例 YAML 路径。三个样例来自 AWS 官方示例仓库（真实导出，含 0.1.5 与无版本两种格式）。**若必须只用 LangGenius 一手样例，则本项只有 0 个** |
| GHA | ≥2 | **3** | `actions/starter-workflows`（GitHub 官方组织仓库） |

---

## 7. 迁移风险清单

按「会静默出错」优先排序。**R 编号供 #675 grilling 引用。**

### R1 触发器（高）

| 现象 | 风险 | 处置 |
|---|---|---|
| n8n `scheduleTrigger` 用 **6 段 cron（带秒）** 或多条 Trigger Rule | 我们是 6 段 + 固定 offset（#705 起），秒段在首位 | 把 n8n 末位秒移到首位；GHA 5 段在首位补 0；多条规则拆成多个 `triggers[]`（上限 8） |
| GHA `on.schedule` 是 UTC；n8n 时区取 workflow/实例 | 时区不一致 → 触发时间整体偏移 | 必须显式要时区；缺失时**按 UTC 解释并写进报告**，不猜 |
| n8n webhook / Dify webhook / GHA `on.push` 等**事件触发** | 我们**没有事件触发器** | 一律降级为「入口能力 + 外部调用」；不能自动变成定时器（会改变语义） |
| n8n「错过执行」策略（补跑/丢弃） | 我们是队列 + 丢弃 | 丢弃语义与默认一致；补跑策略**报告为不支持** |
| GHA `workflow_dispatch.inputs` / Dify start `variables` | 我们 `capability.input_schema` 只是声明、内核不校验 | 可映射为 `input_schema`，但要在报告里点明**不校验** |

### R2 表达式（最高）

| 现象 | 风险 | 处置 |
|---|---|---|
| n8n `={{ ... }}` 是**任意 JS** | 无法翻译；错译会改变副作用 | 只翻译白名单形状（纯取值/比较/`$if`）；其余 **拒绝 + 占位**，绝不「尽力猜」 |
| n8n 表达式可读**任意已执行节点**（`$("X").all()`） | 我们的可见性只到 `needs` 传递祖先 | 必须把被引用节点补进 `needs`（否则加载期 `flow.map`/`flow.expr` 拒绝）；补边会**改变并行度与执行顺序** → 报告里列出每条补边 |
| n8n item 上下文（`$json`、`$("X").item`、`pairedItem`） | 我们是单值；item 级语义无处安放 | 只有「在被 `loop` 包住的 step 里」才允许映射成 `/item`；否则占位 |
| GHA 表达式**宽松相等**（`"1" == 1` 为真、字符串忽略大小写） | 我们 `$eq` 严格类型 | 直接映射会**翻转条件**。必须按字面类型推断，推断不出 → 拒绝 |
| Dify `{{#id.field#}}` / `value_selector` | 一般是纯取值，可映射成 `$from` | 但 `id` → step id 的映射表必须可靠；引用了未导入节点 → 占位 |
| Jinja2 模板（Dify `template-transform`） | 我们是纯 JSON 表达式，无模板引擎 | 简单插值可折成 `$concat`；有 `{% if %}`/`| filter` → 拒绝或人工重写 |
| 类型静默转换（n8n/GHA 都做） | 我们严格 | 任何类型不确定的位置都要报告；不允许「先跑起来再说」 |

### R3 错误分支（高）

- n8n `onError: continueErrorOutput` 与 Dify `Fail Branch` 都是**一条真实的控制流边**；
  我们**没有边级条件**，也没有「错误出口」。
- **但 `when` 读得到上游状态**：`/steps/<id>` 的成员是 `status` / `class` / `output`
  （`src/orchestrate/ops/eval/resolve.rs:87-130`；视图只有 `StepView { state, class, output }`，
  `src/orchestrate/ops/eval.rs:28-32`）。`status` 取值 `pending/running/succeeded/failed/skipped/cancelled`
  （`src/orchestrate/model/run.rs:57-67`）；`class` 只在 `failed` 且类别存在时才有；
  失败 step **没有 output**。`docs/flow-semantics.md` 金样例 3 就是用 `/steps/probe/status` 的例子。
  所以错误分支**可以生成可跑的近似**：

  ```json
  {"id": "alert", "target": "demo.alert", "needs": ["fetch"],
   "join": {"mode": "best_effort"},
   "when": {"$exists": "/steps/fetch/class"}}
  ```

  判类别写法：`{"$eq": [{"$from": "/steps/fetch/class"}, "timeout"]}` —— 必须先 `$exists` 守卫，
  因为非失败 step 上没有 `class`，直接读是 `Missing` → `when` 求值失败 → step
  `failed(implementation_error)`。
- **仍不等价的四点**（报告里必须逐条写）：
  1. 失败 step **没有 output**，错误分支读不到失败调用留下的半成品结果；
  2. `class` 只有**类别**，没有 `detail` —— n8n 的 `execution.error.message/stack`、Dify 的
     `error_message` 都没有对应物；
  3. 没有边级出口：错误分支只是一个**普通 step**，准入靠 `join`。上游 `failed` 时
     `no_failure` 会拒绝，所以错误分支必须配 `best_effort`；正常分支则配 `no_failure` ——
     两条分支要**各自一个 join**，不能用同一个 join 兼得；
  4. run 终态仍由 `on_error` 决定：失败 step 若保持 `fail`，错误分支跑完 run 还是 `failed`
     （这反而更接近 n8n 的语义）；要让错误分支「接管」就必须给失败 step `on_error: continue`，
     于是 run 变成 `succeeded + partial` —— 这是**两种不同的账**，导入器不能替作者选。
- 结论：**v1 用 `status`/`class` 生成近似，不等价的部分写进报告**；需要错误
  detail/payload 的错误分支 → **拒绝**。要完全等价得新增「边级错误出口」语义，
  归 #675 的模型决策。

  三种形态的推荐改写（`fetch` 失败时跑 `alert`）：

  | 源格式 | 源构造 | 我们的近似 | 记账差异 |
  |---|---|---|---|
  | n8n | `onError: continueErrorOutput` | `fetch` 保持默认 `fail`；`alert`：`needs:["fetch"]`、`join: best_effort`、`when: {$exists:"/steps/fetch/class"}` | run 仍 `failed`，`alert` 的副作用照跑（≈ n8n） |
  | Dify | `Fail Branch` | 同上 | 同上 |
  | 需要恢复（把失败吞掉） | — | 还要给 `fetch` 加 `on_error: continue` | run 变 `succeeded + partial`，调用方拿到 `Ok` |

### R4 凭证（高，但方向单一）

- 三家都**不在文件里放 secret**：n8n 只剩 `{id, name}`、Dify 干脆不导出、GHA 只有 `secrets.*` 名字。
- 我们 **flow 没有凭证字段**，所以：
  - 原始引用（`credentials.twitterOAuth1Api = "Dummy Account"`、`${{ secrets.GITHUB_TOKEN }}`、
    Dify 的 provider/model）**一律丢弃**，改写成「待填参数」占位。
  - 绝不能把 `id`/`name` 写进 flow（既无字段，也会误导使用者以为已经配好）。
  - 报告里必须逐条列出 `{step, provider/model, credential_type, source_ref}`，供人工补配置。
- 附带风险：Dify 的 **Secret 环境变量**可能被导出成明文（"Export secret values" 打开时）。
  导入器读到 `environment_variables[].type == secret` 且**有值**时，应**拒绝写入并提示**，
  避免把别人的明文 secret 落到我们的数据目录。

### R5 循环（最高，且会直接失败）

- **n8n 图上真的有环**。我们的加载期拒绝环（`check/dag.rs`）。所以：
  - `Loop Over Items` 回边 → 必须识别成 `loop` 语义（`main[0]`=done、`main[1]`=loop、
    终止判据 `noItemsLeft`），映射成一个 `loop` 或 `repeat` step；
  - 任意其他回边 → **无法表达**，必须拒绝并报告环路径。
- **Dify `iteration` 是容器**，内部子图可以有任意多节点；我们 `loop` 只能包**一次调用**
  （`input` 读 `/item`/`/index`）。多节点循环体只能：
  1. 折叠成一条 flow 的 `loop`（仅当体内只有一个真正的调用 + 纯映射）；
  2. 把循环体拆成独立 flow，父 flow 用 `loop` 调子流（**推荐**，但需要子流文件）；
  3. 拒绝。
- **Dify `loop` 的 loop 变量**（跨轮累加）我们**没有**：`repeat` 只有 `until`，轮间状态只能靠
  子流自己或 step 输出。要么拒绝，要么把 loop 变量外提成「每轮一条 step」的展开（轮数上限已知时）。
- `max_failures` 语义差异：Dify `remove-abnormal-output` 会**缩短数组**，我们是**保留 `null` 占位**。
  这条差异必须在报告里写明（下游 `$len` 会不同）。

### R6 子流程（中）

- **n8n**：`Execute Sub-workflow` 有 4 种来源（DB id / 本地文件 / 内联 JSON / URL）。
  - DB id / URL 形式**导入器拿不到被调方**（没有跨实例解析能力）→ 只能占位 + 报告。
  - 内联 JSON / 本地文件形式**可以**递归导入成另一条 flow，再把 target 指向其入口能力。
  - `Wait for Sub-Workflow Completion = false`（不等）我们**没有** fire-and-forget：我们的
    step 一定等子 run 结算 → 必须拒绝或改成等待。
  - n8n 子流程「最后一个节点的输出就是返回值」→ 我们要求有 `capability` 入口；若被调流没有
    唯一终端，就无法确定返回值 → 拒绝。
- **GHA reusable workflow**：`jobs.<id>.uses` 是**仓库内路径**，语义接近我们的子流（有 inputs/
  secrets/outputs 声明）。可映射，但要注意 `secrets: inherit` 我们会丢（无凭证概念）。
- **Dify workflow-as-tool**：需要「先把被调工作流导入并发布为可调用 target」，跨包引用无法解析
  → 占位 + 报告。
- 共同风险：**递归深度**。我们 `MAX_FLOW_DEPTH = 8`；导入递归要有同样的上限并拒绝超深。

### R7 其他（低但会咬人）

- **n8n stickyNote / Dify viewport / GHA 注释**：UI 噪声，丢弃即可，但要计数进报告。
- **节点重名**（n8n 以 name 为键）：重名导出本身是坏数据，导入时应**拒绝整张图**而不是猜。
- **GHA `run:` 里的 shell**：整块当不透明；若降级成 `script.run`，**必须人工审**（等于执行
  别人写好的任意脚本）。默认策略应是「拒绝」，不是「照跑」。
- **`position` 缺失**：定义文档顶层 `layout` 可整段省略，不影响语义。

---

## 8. 未知节点占位与降级规则

### 8.1 硬约束（来自我们的加载期）

1. `steps[].target` 必须是**已存在的服务/能力**，否则 `flow.target`（`check/error.rs:148`
   的用例：`step "fetch" targets unknown service "nope"`）。
2. `flow` 段与 `steps[]` 的**未知字段一律拒绝**（`check/parse.rs:13,181`）。
3. 指针只能从 `/input /const /steps /run /reply /item /index` 起（`check/mapping.rs:160`）。
4. 算子集封闭（`check/expr.rs:326`）。
5. 图必须无环（`check/dag.rs`），`MAX_STEPS=128`。

→ **不能用「自定义节点类型」表示未知节点**。占位只能落在**已有语法**里。

### 8.2 未知节点占位：`when: false` 的值节点 + 旁路报告

**flow 侧**（只用已有字段，加载期必过）：

```json
{
  "id": "ph__Twitter",
  "needs": ["check"],
  "when": false,
  "output": {"unmapped": {"source_type": "n8n-nodes-base.twitter",
                           "source_id": "Twitter",
                           "digest": "sha256:9f2c…"}}
}
```

理由：

- **值节点**（无 `target`）不派发调用，唯一可能的失败是表达式错 → 不会因为「目标不存在」被拒。
- `when: false` 保证它**永远 skipped**：不占名额、不耗预算、不产生副作用。
- `output` 里的字面量只是**面包屑**（方便人肉看 flow 文件时知道这原来是什么）；权威信息在
  旁路报告里。`when: false` 意味着它不会求值，所以即使字段名怪也不会出错。
- **下游必须配 `join: no_failure`**：否则 skipped 会按 `all_success` 毒化下游。导入器在
  「存在占位 step 的入边」的所有下游 step 上强制 `no_failure`，并在报告里列出这些改写。

**旁路报告**（不进 flow schema，落在 flow 文件旁边，由导入器拥有）：

```json
{
  "schema": 1,
  "source": {"format": "n8n", "file": "Twitter-loop.json",
             "declared_version": "1.0", "imported_at": "2026-12-07T10:00:00+08:00"},
  "status": "partial",                     // full | partial | refused
  "steps": [
    {"kind": "mapped",      "source_id": "IF",      "step": "check"},
    {"kind": "placeholder", "source_id": "Twitter", "step": "ph__Twitter",
     "source_type": "n8n-nodes-base.twitter",
     "reason": "unknown_node",
     "params_digest": "sha256:9f2c…",
     "needs": ["check"],
     "capability_hint": "twitter.create"}
  ],
  "dropped":    [{"source_id": "Note", "source_type": "n8n-nodes-base.stickyNote", "reason": "ui_only"}],
  "rewrites":   [{"step": "publish", "field": "join", "from": "all_success", "to": "no_failure",
                  "because": "upstream placeholder ph__Twitter"}],
  "unsupported":[{"construct": "error_branch", "source_id": "Twitter", "step": "ph__Twitter",
                  "reason": "no error edge in v1"}],
  "credentials":[{"step": "ph__Twitter", "credential_type": "twitterOAuth1Api",
                  "source_ref": "Dummy Account", "action": "fill_by_hand"}],
  "notes": ["n8n 分支执行顺序按画布 Y 坐标，导入后并行度变化"]
}
```

**为什么不用「保留一个连通的空 step」以外的方案**：

| 方案 | 结论 | 理由 |
|---|---|---|
| 自定义 `kind: "unknown"` 节点 | ✗ | 未知字段直接拒绝（parse.rs） |
| `target: "svcd.flow_unmapped"` | 暂缓 | 需要 daemon 侧新增管理工具（生产代码），且会污染控制面工具表；作为 v2 选项 |
| 直接删掉节点并接直边 | ✗ | 会让下游突然拿到「看似正常」的输入，静默错 |
| `when: false` 值节点 + 报告 | ✓ **推荐** | 只用现有语法；图形状与 `needs` 保留；下游 join 显式改写；人可读 |
| 整张图拒绝 | ✓ 兜底 | 未知节点占比过高 / 存在环 / 无法确定终端时用 |

### 8.3 六类降级的逐条规则

| 类别 | 选择 | 具体规则与理由 |
|---|---|---|
| **未知节点** | **占位（`when:false` 值节点）+ 报告** | 保留图形状；不猜语义；下游 `join` 改写为 `no_failure`；`params_digest` 便于「同一节点被重复导入」时去重与人工比对。占比 > 50% 或含环 → 整体 **refused** |
| **表达式不兼容** | **报错（拒绝该 step）+ 占位** | 翻译白名单只有：纯取值（`$json.x` / `$('#id#).field` / `value_selector`）、比较、`$if`、`$default`、`$len`、字符串方法里能一对一映射的少数几个。其余（任意 JS、Jinja2 控制流、正则、日期库、`$node[...].context`）**一律拒绝**。理由：静默错译是唯一不可接受的失败模式 |
| **触发器不支持** | **报错（拒绝该触发器）+ 保留其余** | 事件类触发器无法降级（改成定时器会改变语义）。报告写 `unsupported: trigger`，并给出「已导出为入口能力，可由外部调用」的建议。cron 秒段自 #705 起可直接表达，不再拒绝 |
| **凭证缺失** | **忽略引用 + 报告 + 待填参数** | flow 无凭证字段；把 provider/model/token 引用写成 `input` 里的占位字符串（`"__fill__: twitterOAuth1Api"`）会让下游在运行前就必须改，而不是运行到一半才失败。**绝不写 secret 值**；遇到明文 secret 直接 refuse 并提示 |
| **错误分支语义不同** | **自动生成 `status`/`class` 近似 + 报告标不等价** | 错误分支 → 普通 step：`needs: [<失败step>]`、`join: best_effort`、`when: {"$exists": "/steps/<id>/class"}`（或 `$eq` 判具体 class）；正常分支保持 `no_failure` + `when` 判 `status == "succeeded"`，两分支**各自一个 join**。**不自动**改失败 step 的 `on_error`——那会把 run 记成 `succeeded + partial`，必须由作者选。要求错误 detail/message → 拒绝 |
| **循环/子流程边界** | **循环：能识别的形态才映射，否则拒绝；子流程：文件内可解析则递归导入，否则占位** | 循环只认三种形态：n8n `splitInBatches` 回边、Dify `iteration`（体内单调用）、Dify `loop`（能外提 loop 变量）。其余 → 拒绝。子流程：内联/同目录文件 → 递归导入（受 `MAX_FLOW_DEPTH=8`）；DB id/URL/跨包 tool → 占位 |

---

## 9. 首批支持子集与后续顺序

### 9.1 P0（第一版导入器必须有的）

| # | 能力 | 输入形态 | 输出形态 | 成本 | 价值 |
|---|---|---|---|---|---|
| P0-1 | 线性边 | `connections[src].main[0]` 单目标 / Dify `sourceHandle: source` / `needs` | `steps[].needs` | 低 | 极高（所有图都有） |
| P0-2 | 分支 | n8n `IF`(2 口) / `Switch`(N 口)、Dify `if-else`(`'true'`/`'false'`/`'else'`) | 每个出口一个 step，`when` 读同一个上游字段（正/反），下游 `join: no_failure` | 中 | 高 |
| P0-3 | 值变换 | n8n `Set`/`Code`(纯 return 字面量) / Dify `template-transform`(纯插值) / `variable-aggregator` | **值节点**（无 target）或折叠进下游 `input` | 低 | 高 |
| P0-4 | 只读 HTTP | n8n `HTTP Request`(GET/HEAD) / Dify `http-request`(GET) | `url.get` / `url.head`，`input.url/timeout_ms` | 低 | 高 |
| P0-5 | 元数据卫生 | `stickyNote`/`viewport`/`pinData`/`position` | 丢弃 + 定义文档顶层 `layout.positions` | 低 | 中（否则噪声淹没报告） |
| P0-6 | 报告 | 上述全部 | §8.2 的旁路报告 | 低 | 极高（没有它，占位就是黑箱） |

**明确先不做**：任何 JS 表达式、错误分支、子流程、凭证、事件触发器、`matrix`。

### 9.2 P1（第二版）

| # | 能力 | 映射 | 风险 |
|---|---|---|---|
| P1-1 | n8n `Loop Over Items` 回边 | → `loop{over,max}`（`batchSize`→`max`；`main[1]` 体 → step 的 `input`/`output`） | 体内多节点时必须折叠或拒绝 |
| P1-2 | 容忍失败 | `onError: continueRegularOutput` / Dify `Default Value` / GHA `continue-on-error` → `on_error: continue`；`partial` 表达 | 与「错误分支」不同，只是容忍 |
| P1-3 | 重试 | `retryOnFail/maxTries/waitBetweenTries` → `retry{attempts,backoff_ms}` | 只对 `read`/幂等写生效（我们的安全门），报告里要提示「原流程可能对写也不幂等重试」 |
| P1-4 | 超时 | `timeout-minutes` → `timeout`(秒)，受平台 `max_timeout` 夹取 | 夹取要报告 |
| P1-5 | Dify `iteration` | 体内单调用 → `loop{over,parallel}`；`continue-on-error`→`max_failures=max` | `remove-abnormal-output` 无对应 |
| P1-6 | Dify `loop` | 无 loop 变量 → `repeat{max,until}` | 有 loop 变量 → 拒绝或外提 |
| P1-7 | 错误分支 | 错误分支 step：`needs:[<失败step>]` + `join: best_effort` + `when: {"$exists":"/steps/<id>/class"}`；正常分支配 `no_failure` 判 `status` | 只读得到 `class` 类别，读不到 detail；见 R3 的四点差异 |

### 9.3 P2（第三版 / 需要模型改动）

- **错误分支的完全体**：`status`/`class` 近似已在 P1 可用（见 R3）；完全等价还需要
  「边级错误出口」+ 把错误 `detail`/payload 放进值面（现在只有 `class` 类别）。
  属 ADR 级改动，先出问题清单给 #675。
- **子流程递归导入**：需要跨文件解析、target 指向另一条 flow、深度限制、增量导入顺序。
- **n8n 表达式子集编译器**：从 JS 到我们算子的**受限**翻译（只做纯函数子集），失败即拒绝。
- **GHA `matrix` 展开**：把 `matrix` 笛卡尔积展开成多个 step（受 `MAX_STEPS=128` 约束，
  组合数超限直接拒绝）。
- **事件触发器**：如果以后要支持 webhook 入口，这是新语义（可能要引入 `svcd.flow_event` 之类），
  不在导入器里临时发明。

### 9.4 排序理由（一句话版）

**先做「形状」再做「语义」**：P0 只搬图和只读调用，让导入出来的 flow **一定能加载、一定能
validate、跑起来不会静默错**；凡是要猜的地方一律占位 + 报告。等 #675 把错误分支的完全体/
凭证/子流程的模型问题定了，再逐项把 P2 从「报告/近似」升级成「真支持」。

---

## 10. 参考来源

| # | 来源 | 用途 |
|---|---|---|
| 1 | [n8n `packages/workflow/src/interfaces.ts`](https://github.com/n8n-io/n8n/blob/master/packages/workflow/src/interfaces.ts) | `INode`/`IConnections`/`INodeCredentials`/`OnError` 逐字定义 |
| 2 | [n8n-docs `rss-feed-example.json`](https://github.com/n8n-io/n8n-docs/blob/main/docs/_workflows/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches/rss-feed-example.json) | 最小可导入导出形状（样例 N6） |
| 3 | [n8n 模板 1130](https://n8n.io/workflows/1130) / [655](https://n8n.io/workflows/655) / [1747](https://n8n.io/workflows/1747) / [1814](https://n8n.io/workflows/1814) / [1943](https://n8n.io/workflows/1943) | 真实导出样例 N1–N5（模板 API：`https://api.n8n.io/api/templates/workflows/<id>`） |
| 4 | [Loop](https://docs.n8n.io/build/flow-logic/loop.md) | item 级执行、`Execute Once`、回边循环 |
| 5 | [Merge](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.merge.md) | Merge 模式与「等全部输入」语义 |
| 6 | [Split in Batches / Loop Over Items](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches.md) | 双出口、`noItemsLeft`、死循环警告 |
| 7 | [Split with conditionals](https://docs.n8n.io/build/flow-logic/split-with-conditionals.md) | IF/Switch 分支 |
| 8 | [Understand execution order](https://docs.n8n.io/build/flow-logic/understand-execution-order.md) | v0/v1 执行顺序与画布坐标 |
| 9 | [Handle errors gracefully](https://docs.n8n.io/build/flow-logic/handle-errors-gracefully.md) + [Error Trigger](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.errortrigger.md) | 错误工作流与错误数据形状 |
| 10 | [Execute Sub-workflow](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.executeworkflow.md) + [Convert to sub-workflows](https://docs.n8n.io/build/flow-logic/convert-to-sub-workflows.md) | 子流程四种来源、返回值、结构约束 |
| 11 | [Break workflows into smaller parts](https://docs.n8n.io/build/flow-logic/break-workflows-into-smaller-parts.md) | 子流程数据传递与 trigger |
| 12 | [Schedule Trigger](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.scheduletrigger.md) | 6 段 cron、时区、错过执行策略 |
| 13 | [Expression reference](https://docs.n8n.io/build/work-with-data/transform-data/expression-reference.md) | 表达式与内置变量 |
| 14 | [Dify Key Concepts](https://docs.dify.ai/en/learn/key-concepts) | DSL/`.ifpkg`/变量/`sys.*` |
| 15 | [Dify Export and Import Apps](https://docs.dify.ai/en/self-host/use-dify/workspace/export-import-apps.md) | 导出遗漏项（含凭证）、`.ifpkg`、版本兼容 |
| 16 | [Dify `web/.../workflow/types.ts`](https://github.com/langgenius/dify/blob/main/web/app/components/workflow/types.ts) | `BlockEnum`、`error_strategy`、`isInIteration` 等 |
| 17 | [Dify Handle Errors](https://docs.dify.ai/en/self-host/use-dify/build/predefined-error-handling-logic.md) | 三态错误、`error_type`/`error_message` |
| 18 | [Dify Iteration](https://docs.dify.ai/en/self-host/use-dify/nodes/iteration.md) / [Loop](https://docs.dify.ai/en/self-host/use-dify/nodes/loop.md) | 容器循环、并行 10、三态容错、loop 变量 |
| 19 | [Dify If-Else](https://docs.dify.ai/en/self-host/use-dify/nodes/ifelse.md) | 分支与条件类型、`{{variable_name}}` |
| 20 | [Dify Orchestration Logic](https://docs.dify.ai/en/self-host/use-dify/build/orchestrate-node.md) | 串/并行、节点复用、`MAX_TREE_DEPTH=50` |
| 21 | [Dify Start](https://docs.dify.ai/en/self-host/use-dify/nodes/start.md) / [Trigger 概览](https://docs.dify.ai/en/self-host/use-dify/nodes/trigger/overview.md) | 触发器 |
| 22 | AWS `dify-aws-tool` [D1](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/andrew_translation_agent.yml) / [D2](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/mcp_server_integration.yml) / [D3](https://github.com/aws-samples/dify-aws-tool/blob/main/workflow/eks_upgrade_planning/eks_upgrade_planning.yml) | 真实 DSL 样例 |
| 23 | [GHA Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)（[Markdown 源](https://github.com/github/docs/blob/main/content/actions/reference/workflows-and-actions/workflow-syntax.md)） | 全部顶层/job/step 键 |
| 24 | [GHA Expressions](https://docs.github.com/en/actions/reference/workflows-and-actions/expressions) | 宽松相等、`failure()`/`success()`、对象过滤 |
| 25 | [GHA Events that trigger workflows](https://docs.github.com/en/actions/reference/workflows-and-actions/events-that-trigger-workflows) | `on.*` 事件与过滤 |
| 26 | [GHA Reusing workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows) | 可复用工作流 inputs/outputs/secrets |
| 27 | `actions/starter-workflows` [G1](https://github.com/actions/starter-workflows/blob/main/ci/node.js.yml) / [G2](https://github.com/actions/starter-workflows/blob/main/ci/python-app.yml) / [G3](https://github.com/actions/starter-workflows/blob/main/automation/stale.yml) | GHA 真实样例 |
| 28 | 本仓库 [`docs/flow-semantics.md`](../flow-semantics.md) / [`docs/flow-expressions.md`](../flow-expressions.md) / [`docs/flow-subflows.md`](../flow-subflows.md) | 我们的语义基线 |
| 29 | 本仓库 `src/orchestrate/model/{flow,step,fanin}.rs`、`src/orchestrate/check/{parse,dag,error,expr,mapping}.rs` | 字段与加载期约束 |

### 10.1 未确认 / 未取到原文（不要当结论用）

| 项 | 状态 | 说明 |
|---|---|---|
| Dify 当前 DSL 版本号（`api/constants/dsl_version.py`） | **未确认** | GitHub blob 页只返回导航；jsDelivr 对 `.py` 返回 octet-stream（工具拒绝）；api.github.com 限流。样例里见到 `0.1.5`，社区材料提到 0.6.0/0.7.0，本文不采信 |
| Dify 容器节点（iteration/loop）在 DSL 里的父子键名 | **推断** | 未取到含 iteration 的官方 DSL；依据是 `types.ts` 的 `isInIteration`/`iteration_id` 与边上的 `data.isInIteration` |
| Dify `retry_config` 的字段形状 | **未确认** | 仅 TS 里有该类型引用，官方文档未展开 |
| n8n 节点级 `timeout` 参数的准确键名 | **部分** | `INode` 里没有 `timeout` 字段（在节点 `parameters` 里），未逐个节点核对 |
| n8n `onError` 与 `continueOnFail` 同时存在时的优先级 | **未确认** | 源码注释未说明；迁移时按 `onError` 优先、并在报告里标注冲突 |
| GHA `needs` 的 skip 传播逐字表述 | **未取到** | 语法页该节是 `{% data reusables %}` 引用，引用文件因仓库体积限制取不到；结论按同一页的 `if`/`continue-on-error` 语义与官方长期表述给出，**建议 #675 前再核一次** |
| LangGenius 官方发布的 Dify DSL 样例 | **0 个** | 官方文档无可下载 DSL；官方仓库未找到稳定可引用的示例路径。见 §6.4 |

---

## 11. 变更记录

- 2026-12-07：首版（#676）。覆盖 n8n / Dify / GHA 三家；6/3/3 个真实样例；30 行对照矩阵；
  R1–R7 风险清单；占位契约与 P0/P1/P2 顺序。
