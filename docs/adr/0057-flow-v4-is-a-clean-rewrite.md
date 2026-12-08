# flow v4 是工作流子系统的干净重写

## Status

Accepted（2026-12-08）。取代 v1 的增量演进路线；不取代
[ADR-0056](0056-flow-is-a-workflow-ir.md) 的「通用工作流 IR」定位，也不取代
[ADR-0055](0055-flow-journal-is-the-authority.md) 的 journal 权威。

> **命名**：v2、v3 已被旧地图占用，工作流子系统的这次实现代际统一叫 **v4**。
> IR 文档格式仍是 `flow/2.0`（[规格](../specs/2026-12-07-flow-ir-and-runtime.md)），
> 两者不是同一个版本号。
>
> **当前范围**：P0 已落（文档/校验/Plan，见
> [交接](../handoff/2026-12-08-flow-v4.md)）；P1/P2 继续，不重开 v2/v3 地图。
> CLI 不新增版本化命令，统一叫 `flow`。

## Context

v1 的 flow 是「`steps` + `needs` + `target`」的静态 DAG。它把调度、重试、循环、
子流、gate、journal 都做在同一个模型里，单机运行可靠，但数据模型与
IR v2 规格存在结构性冲突：

- 节点种类被压成「调用 / 值」两类，`region`、`recursion`、`human`、`wait` 没有位置；
- 条件挂在节点 `when` 上，边不是一等对象；
- 目标写死为 `<service>.<capability>`，没有 `uses` + bindings；
- 文档层没有 `contract` / `interface` / `requires` / `extensions` 的稳定边界；
- `human` 只有 gate 审批，没有表单与 `paused(wait_input)`；
- 事件流是控制台快照，不是 per-run 的 journal 事件。

继续在 v1 上增量改造，会让同一语义存在两套字段、两套校验和两套恢复路径。
因此 v4 只保留 v1 的**运行事实**（journal 权威、run 状态机、at-least-once
与幂等安全门），代码按 IR v2 规格重新建立。

## Decision

### 1. 范围

本次重写覆盖工作流子系统的两半，二者共用同一份 `flow/2.0` schema：

- **执行引擎**：IR 文档模型、校验、编译、调度、run 状态、journal、事件流、人工等待；
- **编辑器**：画布、节点/连线、属性面板、参数映射、校验与试运行，直接读写 `flow/2.0`；
- 现有 `/api/v1/flows` 控制面与 console 的适配层；
- 旧 `src/orchestrate` 与 v1 编辑器在 v4 达到行为对等后删除。

不重写：平台发布/计费/多租户、插件与能力注册、控制台之外的 UI、桌面壳。
编辑器不再维护 v1 `flow.steps` 的第二套模型；P3 切换后只保留 v4 编辑路径。

### 2. 新模块边界

- 新实现放 `src/flow/`，只依赖 `kernel` 与 `platform`，不依赖 `supervise`/`face`；
- journal 的存储层是已验证资产：v4 提取 `orchestrate::ops::journal` 的
  store/reader/snapshot/fsync/compact，只重定义 v4 事件 schema；不重写
  append-only 存储与恢复算法；
- 调用能力通过 `CapabilityRouter` seam，由 `daemon`/`supervise` 注入；
- 旧 `src/orchestrate` 在迁移期只读保留，不接收新功能；切换完成后整块删除，
  不保留双实现、兼容字段或迁移脚本。
- 新模块直接编进 `flow` feature，不新开构建开关；CLI 不新增版本化命令，统一叫
  `flow`。

### 3. IR 与运行模型

- 文档版本：`ir: "flow/2.0"`；当前只接受精确 `2.0`。minor 兼容窗口等真有
  `2.1` 的字段语义再开；现在接受任意 `2.x` 会把未知 minor 当合法。
- 节点：`task` / `value` / `region` / `subflow` / `recursion` / `human` /
  `wait` / `opaque`。
- 递归是三家通用特征的落脚点：n8n 的回边循环、Dify 的 iteration/loop、
  GHA 的 reusable workflow 调用。
- 边：`from` / `to` / `on` / `when` / `port`；条件只在边上。
- `join`：`all` / `any` / `quorum(n)` / `best_effort` / `no_failure`。
- 能力需求：节点写 `uses: "<capability>@<major>"`；provider 由 run 起点的
  bindings 解析，解析结果写入 run，飞行中不替换。
- Run：`queued -> running -> succeeded/failed/cancelled`，可进入
  `paused(gate|wait_input|interrupted)`；journal 是唯一权威。
- 事件：`run.*` / `node.*` / `human.*` / `usage.*`，每条带 `run_id`、`seq`、
  `type`、`at`、`payload`；SSE 支持 `Last-Event-ID` 与快照回退。

### 4. 实施顺序

1. **P0 共享 schema**：`FlowDoc`、结构校验、内容哈希；执行引擎与编辑器共用；
2. **P1 执行引擎**：run 状态机、scheduler、capability router、journal、事件；
3. **P2 编辑器**：画布、节点/连线、属性、参数映射、校验、试运行；P0 完成后可与 P1 并行；
4. **P3 人工与恢复**：`human` wait、幂等提交、超时、崩溃恢复；
5. **P4 适配与切换**：`/api/v1/flows`、console 读写、旧引擎与 v1 编辑器删除；
6. **P5 边界**：edge 预算、serverless/worker 所需的释放/恢复接口（只做 seam，
   不实现平台）。

每一步都必须有独立测试；P0 可以先以 feature-gated 形式合入 `main`，
P1–P3 在 `feat/flow-v4` 上继续，P4 切换前不合并完整实现。

## Consequences

- 迁移期存在 `orchestrate`（旧）与 `flow`（新）两套代码，都在 `flow` feature 下编译；
  被 v4 覆盖的旧代码随替换删除，P4 整块删除，不留第二套实现。
- 现有 flow 文档不迁移、不转换；v4 loader 对 `flow/1.x` 明确拒绝，旧实现继续服务 v1，
  直到 P4 与旧引擎一起删除。
- 迁移期旧编辑器仍编辑 v1 文档；P2 新建 v4 编辑器，P4 切换后旧编辑器删除，
  不保留双格式编辑。
- 旧的 journal 数据不读；新 run 使用新事件格式，避免把 v1 的恢复语义带进 v4。
