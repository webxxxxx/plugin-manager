# flow v4 最终需求

> 日期：2026-12-08（Asia/Shanghai）。状态：**Final（v4 工作流子系统）**。
>
> 本文是 v4 的单一需求来源，只覆盖**工作流执行引擎 + 工作流编辑器**。
> 平台发布、计费、多租户等需求保留在
> [2026-12-07 产品需求总表](2026-12-07-product-requirements.md)，不属于本次交付。
>
> 实现口径： [IR v2 规格](2026-12-07-flow-ir-and-runtime.md) /
> [ADR-0057](../adr/0057-flow-v4-is-a-clean-rewrite.md) /
> [v4 交接](../handoff/2026-12-08-flow-v4.md)。

---

## 0. 一句话

用一份 `flow/2.0` IR 同时驱动执行引擎和编辑器，取代 v1 的 `steps` + `needs` +
`target` 模型；不做双实现、不做 v1 迁移、不做平台。

---

## 1. 范围

### 1.1 做

| 域 | 内容 |
|---|---|
| IR | `flow/2.0` 文档、校验、Plan、内容哈希 |
| 执行引擎 | run 状态机、scheduler、capability router、事件流、human wait、恢复 |
| Journal | append-only 事件、snapshot、`Last-Event-ID` 重放、保留/清理、同机崩溃恢复 |
| 编辑器 | 画布、节点/连线、属性、参数映射、校验、试运行、布局持久化 |
| 控制面 | `/api/v1/flows`、`/api/v1/runs` 的 v4 投影；console 编排页 |
| CLI | 仍然叫 `flow`，不新增 `flow2`/`flow4` 命令 |
| 部署边界 | edge 预算、worker 释放/恢复 seam（只做接口，不做平台） |

### 1.2 不做

- 平台发布、Service/App、付费、余额、抽成、多租户、搜索、组合编辑器；
- Native UI 渲染器、桌面壳、Wasm provider；
- v1 定义迁移、v1 journal 读取、双格式编辑、双写、灰度兼容层；
- 多机集群编排：一个 run 只在一个节点上执行。

### 1.3 成功标准

1. 同一份 IR 在引擎里能跑，在编辑器里能画、能改、能校验、能试运行；
2. 引擎与编辑器不各自维护第二套节点/边模型；
3. `flow validate` 对 `flow/2.0` 给出可定位到节点的错误；
4. run 异步、持久、可订阅，暂停/恢复不丢状态；
5. P4 切换后旧 `orchestrate` 与 v1 编辑器删除，仓库只剩一套工作流实现。

---

## 2. 共同契约

### 2.1 版本

- IR 写成 `ir: "flow/2.0"`。
- 当前 loader **只接受精确 `flow/2.0`**；`flow/2.9` 也拒绝。
- 等真有 `2.1` 的字段语义时再开 minor 窗口；现在接受任意 `2.x` 会把未知字段
  当合法。
- v4 是**实现代际**，不是 IR 版本；v2/v3 是已废弃的旧地图代际。

### 2.2 文档层

```json
{
  "ir": "flow/2.0",
  "id": "nightly-report",
  "version": "1.0.0",
  "meta": {},
  "contract": {},
  "interface": {},
  "const": {},
  "graph": {"nodes": [], "edges": []},
  "extensions": {},
  "requires": [],
  "layout": {}
}
```

- `contract`：input/output schema、params、secrets、effect、idempotent、limits、requirements。
- `interface`：0/1 个 capability 入口 + 0..N 个逻辑触发器。
- `layout`：编辑器坐标，不参与内容哈希。
- 不在 IR 里：具体 provider、文件路径、UI 布局、价格、tenant、secret 值。

### 2.3 节点与边

节点种类固定为：

`task` / `value` / `region` / `subflow` / `recursion` / `human` / `wait` / `opaque`

- `task`：`uses: "<capability>@<major>"` + `in` / `out` / `policy`。
- `value`：只求值 `out`，不派发。
- `region`：`sequence` / `parallel` / `map` / `loop`，body 是完整 graph。
- `subflow`：调用另一条 flow 的 capability。
- `recursion`：`iterate` / `recurse`，恰好一条 self-edge；递归是三大平台通用特征的落脚点
  （n8n 回边循环、Dify iteration/loop、GHA reusable workflow 调用）。
- `human`：`form.schema`，进入 `paused(wait_input)`；提交按 `wait_id` 幂等，`out` 映射用 `/reply` 求值。
- `wait`：时间（`duration_ms`）或信号（`signal`）；进入 `paused(wait)`，到点或信号到达后继续。
- `opaque`：能加载、不能执行；standalone 拒绝。

边是条件唯一载体：

```json
{"from": "fetch", "to": "send", "on": "success", "when": {}, "port": "body"}
```

- `on`：`success` / `failure` / `skipped` / `settled`。
- `join`：`all` / `any` / `quorum(n)` / `best_effort` / `no_failure`。
- 图内只允许 `recursion` 的 self-edge；其他环拒绝。

### 2.4 能力与绑定

- IR 只写 `uses`，不写 `<service>.<capability>`。
- provider 在 run 起点按 bindings 解析，写入 run；飞行中不替换。
- 免费 provider 不能静默换付费 provider。
- P0 只校验 `uses` 语法；绑定解析归 P1-C。

### 2.5 版本与哈希

- 内容哈希去掉 `layout`、`meta`、`extensions` 与节点 `desc`。
- Plan 只含 `order`、`roots`、`hash`；join/边准入由运行时解释。
- 不可变版本、run 绑定版本在 P4 接控制面时落地。

---

## 3. 功能需求

### 3.1 IR 与编译

| ID | 需求 | 验收 |
|---|---|---|
| IR-1 | 解析 `flow/2.0` 文档 | 合法文档得到 `FlowDoc`；未知字段被拒绝 |
| IR-2 | 8 种节点 | 每种节点能加载；非法字段被拒绝 |
| IR-3 | 边与 join | 边引用存在、环规则、join/on 组合被校验 |
| IR-4 | contract/interface | 入口/回复节点存在；触发器形状合法 |
| IR-5 | `uses` 语法 | 非 `<capability>@<major>` 拒绝 |
| IR-6 | 结构化 issue | 每条带 `path/code/detail`，能定位到节点 |
| IR-7 | Plan | 输出拓扑 `order`、`roots`、内容哈希 |
| IR-8 | 拒绝 v1 | `src/flow` parser 拒绝 `flow/1.x`；不迁移、不转换；旧实现继续服务 v1，P4 随旧引擎删除 |

### 3.2 执行引擎

**journal 的存储层已经有 v1 实现，v4 不重写。** 现有
`src/orchestrate/ops/journal/` 约 2,496 行，已经落地 append-only segment、
`journal.meta`、snapshot、fsync 策略、compact、gap 检测和 reader
（[ADR-0055](../adr/0055-flow-journal-is-the-authority.md)）。

P1-A 的工作是**提取/移植** store、reader、snapshot、fsync、compact，
定义 v4 的事件 schema，接进 `src/flow`；不是从零写一套 append-only log。
run 记录只是 journal 的物化视图，不是第二份真相。

| ID | 需求 | 验收 |
|---|---|---|
| ENG-1 | run 异步、持久 | 启动返回 id；刷新/重启可查 |
| ENG-2 | run 状态机 | `queued/running/succeeded/failed/cancelled`；`paused(gate/wait_input/wait/interrupted)` |
| ENG-3 | journal 权威 | dispatch 前写 intent、完成后写 result；事件 append-only；snapshot 只做物化，可重建 |
| ENG-4 | 事件流 | SSE 支持快照 + `Last-Event-ID` 重放 |
| ENG-5 | 调度 | 边 `on/when`、join、region、subflow、跳过与 `partial` |
| ENG-6 | capability router | `uses` → binding；timeout/retry/cache/stream；effect/idempotency 安全门 |
| ENG-7 | human wait | 暂停、表单、幂等提交、超时、恢复 |
| ENG-8 | 取消/恢复 | 取消即时；崩溃后同机恢复；非幂等 in-flight 进 `paused(interrupted)` |
| ENG-9 | 预算/背压 | 节点数、深度、步数、字节、并发有上限；满了不静默丢 |

#### ENG-6 实现口径（P1-C，#722）

细节与取舍见 [ADR-0058](../adr/0058-capability-router.md)。摘要：

- bindings 形状是 `{"<capability>@<major>": {"provider": "<provider id>"}}`，严格解析；P5 之前不做 fallback 与健康替换。
- run 起点一次解析全部 `uses`（含 nested body），先写 `run.bound`（barrier）再写 `run.started`；缺失、provider 未注册或契约不符在写事件前拒绝，run 留在 `queued`，不落默认 provider。
- 同一 IR 换 provider 只改 bindings；run 飞行中不替换，恢复只读 `run.bound`，派发前核对 live provider 声明与绑定一致（不一致 fail closed）。
- `retry.attempts` 是节点整个生命周期内的总派发次数；只有只读或幂等写可以自动重试，非幂等写的 `retry.attempts > 1` 在 run 起点拒绝。
- `timeout` 是协作式 deadline（provider 负责中止），引擎在返回后还会检查一次，已过点按 timeout 失败；`cache` 只读、非 stream、单值 ≤1 MiB、只活在这次 `engine::run` 调用里；`stream` 沿用 v1 的 collect/fold 形状。
- 崩溃恢复：in-flight 只读/幂等写重派发；非幂等写留在 `paused(interrupted)` 等 P3。
- 破坏性：没有 `run.bound` 的旧 P1-A paused run 不能续跑，显式拒绝、不迁移。

#### ENG-7 / ENG-8 实现口径（P3，#725）

细节与取舍见 [ADR-0061](../adr/0061-human-wait-and-recovery.md)。摘要：

- 暂停 reason 四种：`gate` / `wait_input` / `wait` / `interrupted`。`run.paused`
  带 `node`、`wait_id`（一次性令牌）、`form`、`deadline_ms`、`signal`；`RunView`
  另存 `approved` 与 `closed_waits` 两个派生态，重启后从 journal 重放。
- gate 在派发前暂停，不写 `node.started`，一次批准只放行该节点首次派发；
  human / wait 先写 `node.started` 再暂停。提交/信号/到时/超时在暂停态结算节点，
  下一次 `drive` 补 `run.resumed`，进程死在两者之间也能续上。
- human：`form.schema` 只支持 JSON Schema 编辑器子集
  （type/enum/const/properties/required/additionalProperties/items/长度/范围），
  不支持的断言关键字在 run 起点拒绝。提交按 `wait_id` 幂等：首次获胜，
  已关闭令牌返回当前视图，未知令牌拒绝 `stale_wait`；`out` 映射用 `/reply` 求值。
- wait：`duration_ms` 由注入的 `Clock` 到点自动结算，输出
  `{"waited_ms": n}`；`signal` 等 `signal(wait_id, payload)`，节点输出就是 payload。
- 超时：`human.timeout_secs` 到期按 `on_timeout`；`fail` 结算节点后按失败边/
  `on_error` 走，`cancel` 直接把 run 落 `cancelled`（P0 的「只支持 fail」解除）。
- 恢复：`running` 的 in-flight 节点按 effect/idempotency 分流——只读与幂等写自动
  重派发，非幂等写与 subflow 留在 `paused(interrupted)`；`recover(node,
  retry|fail|success)` 写 `node.recovered`，retry 保留 attempts，success 必带
  显式 output；全部裁决完自动继续。
- 取消：`run.cancelled` 把 started 节点结算为 `cancelled`，重复取消返回当前视图；
  `Cancel` 令牌在派发边界协作式生效。
- 边界：#731 已用帧坐标补齐 `map`/`loop`/`recursion` body 的暂停恢复
  （事件 id 前缀 + 按帧播种），并让 subflow 子 run 的暂停向父 run 传播
  （父 `run.paused` 带 `child_run`/`child_wait_id`，提交/信号/裁决路由到子
  run，恢复复用同一 child，取消级联，见
  [ADR-0062](../adr/0062-frame-coordinates-and-child-pause.md)）；仍不支持跨
  flow 递归组成员里的暂停（组上下文不落 journal）。

### 3.3 编辑器

| ID | 需求 | 验收 |
|---|---|---|
| ED-1 | 画布 | 拖拽节点、连线、选择、删除、缩放/平移 |
| ED-2 | 节点覆盖 | 8 种节点都有属性表单 |
| ED-3 | 边 | 条件、join、port 可编辑；非法组合有提示 |
| ED-4 | 参数映射 | 字段选择、常量、表达式、默认值、类型/必填校验；不靠手写 JSON |
| ED-5 | 校验 | 服务端 issue 定位到节点/字段；错误不静默 |
| ED-6 | 布局 | `layout` 持久化；移动节点不改变内容哈希 |
| ED-7 | 试运行 | 编辑器内启动 run、看事件、定位失败节点 |
| ED-8 | 单一模型 | 编辑器不再读写 `flow.steps`；P4 后删除 v1 编辑路径 |

#### ED-2 / ED-4 / ED-5 / ED-8 实现口径（P2-A，#723）

细节见 [ADR-0059](../adr/0059-editor-model-and-mapping-layer.md)。摘要：

- 新增 `src/assets/console/modules/editor-v4/{schema,mapping,model,validate}.js`：纯数据层、不碰 DOM，经 `console.manifest.json` 加载，P2-B 的画布/检查器消费。
- 编辑器持有的文档就是磁盘上的 `flow/2.0` JSON；`contentJSON()` 去掉 `layout`/`meta`/`extensions` 与节点 `desc`，移动节点不改内容哈希；不引入 `flow.steps`。
- `schema.js` 是 8 种节点、边、策略字段的唯一字段表（类型/必填/枚举），检查器与校验共用。
- `mapping.js` 提供字段/常量/表达式/默认值构造器与类型校验；指针作用域 `/input`、`/params`、`/const`、`/nodes/<id>/out`，输出映射另有 `/reply`；issue 精确到字段。
- `validate.js` 本地校验的 code/path 与 `src/flow/validate.rs` 对齐；`remote()` 接后端 `flow validate`（P4 注入 transport），`locate()` 把 issue 映射回节点/字段。
- P2-A 不做 DOM、画布、undo/redo 与试运行；那些归 P2-B。

#### ED-1 / ED-3 / ED-6 / ED-7 实现口径（P2-B，#724）

细节见 [ADR-0060](../adr/0060-editor-canvas-and-interaction.md)。摘要：

- 新增 `editor-v4/{view,interaction,editor}.js` 与 `editor.html`/`editor.css`：`view` 生成 HTML 字符串、`interaction` 是画布/选中/视口/映射/run 状态机、`editor` 只做 DOM 挂载与事件委托；复用 v1 `.fe-*` 外壳，不动 v1 编辑器。
- 画布 SVG：8 种节点 palette、拖动写 layout、右侧端口连线、选中/删除、滚轮缩放与拖空白平移；region/recursion 双击进入 body、subflow 双击进入它引用的定义，面包屑回根图。
- 边属性可编辑 `on`/`when`/`port`，`join` 属于目标节点；非法组合由本地校验即时提示。
- 映射 UI：field/constant/expression/default 四模式，字段选择器来自 `/input`、`/params`、`/const`、`/nodes/<id>/out`（task out 含 `/reply`）；编辑后即时本地校验。
- 问题面板点击 `locate()` 跳回节点并高亮字段；失败/在途节点在画布上标记。
- 试运行只接注入的 transport（`start(doc, {onEvent})`/`stop`）；没有 transport 时明确提示，P4 接 `/api/v1/runs` 后可用。P2-B 前保存/打开是 JSON 文件，P4 接 `/api/v1/flows`。
- console 的 flows 页加「v4 编辑器」迁移期入口；P4 切换 console 时替换并删除 v1 入口。

### 3.4 控制面与 CLI

| ID | 需求 | 验收 |
|---|---|---|
| API-1 | `/api/v1/flows` | 列表/读取/写入/校验走 v4 |
| API-2 | `/api/v1/runs` | 启动/查询/取消/事件流 |
| API-3 | console | 编排页与编辑器切到 v4；旧页面不保留双格式 |
| API-4 | CLI | 命令仍叫 `flow`；v2 文档本地校验不依赖 daemon |

### 3.5 部署边界

| ID | 需求 | 验收 |
|---|---|---|
| DEP-1 | edge 预算 | 静态上限 + 默认并发；超限明确失败 |
| DEP-2 | worker seam | 释放/唤起接口存在；不实现平台代理 |
| DEP-3 | 离线 | standalone 不依赖平台；断网可编辑/执行 |

---

## 4. 非功能需求

- **语言**：Rust 主线；不引入第二 runtime 语言；不为平台重写 kernel。
- **并发**：不引入 async runtime；沿用 daemon 事件循环；有界队列/背压。
- **持久性**：journal 在 dispatch 前记录 intent，完成后记录 result；崩溃可恢复。
- **确定性**：同一 IR + 同一输入 + 同一 bindings 产生可解释的 run；时间/随机只经能力。
- **安全**：secret 值不进 IR、不进日志、不进编辑器预览；写操作有幂等/重试门。
- **跨平台**：Windows/Linux 行为测试；edge 构建单独验证预算。
- **可观测**：run 事件、node 事件、usage 记录、失败 detail 可读。
- **可测试**：每个阶段有独立测试；不靠端到端手工点页面验收。

---

## 5. 阶段与当前状态

| 阶段 | 内容 | 状态 |
|---|---|---|
| P0 | 文档、校验、Plan、哈希；`flow validate` v2 | **已完成**，提交 `059b320b`、`5f2bedea`，`src/flow` 26 tests |
| P1-A | run 状态机 + **journal** + SSE 事件流 | **已完成**（#720，merge `5b715d40`） |
| P1-B | scheduler：边/join/region/subflow | **已完成**（#721，merge `53d866d2`） |
| P1-C | capability router：bindings/retry/cache/stream | **已完成**（#722，merge `9799baa1`） |
| P1-D | recursion 引擎执行（iterate / recurse / self-edge） | **已完成**（#728，merge `a47e1d33`） |
| P1-E | recursion loader 组检查（SCC / 基例 / 版本闭环） | **已完成**（#729，merge `f8cd3ae2`） |
| P2-A | 编辑器模型层与参数映射数据层 | **已完成**（#723） |
| P2-B | 画布/属性/映射交互/试运行 | **已完成**（#724） |
| P3 | human/wait、幂等提交、恢复 | **已完成**（#725） |
| P4 | 控制面/console 切换，删除旧引擎与 v1 编辑器 | 未开始 |
| P5 | edge 预算、worker seam | 未开始 |

P0 代码在 `feat/flow-v4`，直接编进 `flow` feature（没有单独开关）；已随 #719 合入 `main`。

### P0 已验收

```sh
CARGO_PROFILE_DEV_DEBUG=0 cargo test flow::
# 70 passed
```

---

## 6. 最终验收清单

1. `flow/2.0` 文档能加载、校验、生成 Plan；
2. 线性/分支/汇合/map/子流能执行；
3. run 异步、持久、刷新/重启可查；
4. SSE 断线重连不丢事件；
5. `human` 暂停/表单/提交/继续，重复提交不重复执行；
6. 编辑器能画、能改、能保存、能试运行；
7. 参数映射不靠手写 JSON；
8. 同一 IR 换 provider 不改 IR；
9. edge 构建可用，超预算明确失败；
10. 旧引擎与 v1 编辑器已删除，仓库无第二套工作流实现。

---

## 7. 你接下来要做的事情

票已按你的要求全部关闭，下面只写行动，不再建票。

### 7.1 先做三个决定

| 决定 | 选项 | 建议 |
|---|---|---|
| P0 是否合入 `main` | 现在合 / 继续留在分支 | **现在合**：feature 默认关闭，行为不变；合了后续 P1/P2 才有共同基线 |
| 编辑器路线 | 复用现有画布 DOM / 重写画布 | **复用几何与交互，替换模型/检查器**；不要保留 `flow.steps` 第二套模型 |
| 参数映射范围 | 只做字段选择 / 字段+表达式+全局参数 | **先字段+表达式，P2-A 后再加全局参数**；一次做全会拖长 |

### 7.2 实现顺序

1. **合 P0**：review `feat/flow-v4`，合 `main`；`src/flow` 随 `flow` feature 编译，不保留额外开关；
2. **P1-A**：提取 v1 journal 的 store/reader/snapshot/fsync/compact，接 v4 事件 schema；再接 run 状态机与 SSE（先能跑一条最小 task/value 图）；
3. **P2-A**：编辑器模型层（`graph.nodes/edges`、`uses`/bindings、映射数据层）；
4. **P1-B / P1-C**：scheduler（边/join/region/subflow）与 router（bindings/retry/cache/stream）；
5. **P2-B**：画布/属性/映射交互/试运行；
6. **P3**：human/wait/幂等提交/恢复；
7. **P4**：控制面与 console 切换，删除旧 `orchestrate` 与 v1 编辑器；
8. **P5**：edge 预算与 worker seam。

P1-A 与 P2-A 在 P0 合入后可并行；P2-B 依赖 P2-A；P3 依赖 P1-B/C 与 P2-B。

### 7.3 每阶段开始前你要确认的输入

- P1：run 是否需要兼容现有 `/api/v1/runs` 字段，还是允许破坏性改；
- P2：参数映射是否要支持 `$map`/`$filter`/`$reduce` 的可视化，还是先只做字段与表达式；
- P4：v1 历史 run 是否保留只读；建议只保留列表展示，不保留恢复/重跑；
- P5：edge 的硬预算数值，等 P1 实测后再定。

### 7.4 不要做

- 不要重新打开 v2/v3 地图；
- 不要给 v1 加兼容层、双写或迁移脚本；
- 不要把平台发布/计费/多租户混进 v4；
- 不要先做编辑器 UI 再定模型，否则会返工。

---

## 8. 开放问题（不阻塞 P0）

- 编辑器映射的表达式构建器做到什么程度；是否允许直接编辑 JSON 作为高级兜底。
- P4 切换时 `/api/v1/flows` 是否保留只读 v1 视图；当前建议直接拒绝。
- v1 run 历史在 P4 后的展示范围。
- edge 预算与 serverless worker 的具体上限，等 P1 实测。
