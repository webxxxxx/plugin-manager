# flow 是复合服务，不是通用工作流引擎

## Status

Accepted（2026-12-06）。**Superseded by [ADR-0056](0056-flow-is-a-workflow-ir.md)（2026-12-07）
与 [ADR-0065](0065-flow-control-plane-runtime.md)（2026-12-08）**：flow 的定位从「复合服务」
改为「通用工作流 IR」，v4 运行时更不再是注册表里的复合服务；v1 的 composite launcher
与 `supervise::ops::flow*` 已在 #726 删除。本 ADR 保留为历史决策；其中屏障式就绪、
`join` 只管准入、`on_error` 只管 run 终态、`partial` 只记录被容忍的失败、记录必须能独立
解释 skip 这几条判据仍然有效，但「非目标」段不再作为格式设计的依据。

本 ADR 不取代任何现有 ADR；定位部分收拢 [ADR-0011](0011-service-contract-is-the-only-composition-point.md)、
[ADR-0014](0014-composite-service-v1-boundary.md)、[ADR-0045](0045-failure-authority-is-on-error.md)、
[ADR-0046](0046-value-nodes.md) 已经写下的结论；新增决定只有下面 `[P0]` 的五处。

## Context

v1 的定位是明确的：flow 是一份**静态的数据流 DAG**，加载期校验，运行期只处理数据相关
失败（#491 的 v1 决议）；复合服务用编排实现，对监督、注册表与各个对外面来说与普通
服务没有区别（[ADR-0011](0011-service-contract-is-the-only-composition-point.md) /
[ADR-0014](0014-composite-service-v1-boundary.md)）。GLOSSARY 甚至把「工作流、pipeline」
列为应避免的叫法（`GLOSSARY.md` 的「流（Flow）」词条）。

但 #577–#601 之后，实现已经长成一个单机工作流引擎：

- `step` 有 15 个字段、`flow` 有 8 个字段、`flow_*` 配置有 21 个键；
- 加了触发器、人工闸门与审批、checkpoint/resume、step 缓存、每 target 并发名额、
  重试退避、run 预算与 run 队列、完成通知；
- 字段组合靠加载期 pairwise 拒绝：`repeat` 不能和 `loop` / `stream` / `cache` 同用，
  `cache` 不能和 `stream` 同用，`stream` 不能和 `loop` 同用，值节点不能带调用字段；
- README 路线图仍写编排「方向，无票」「还没有编排语法与执行器」，架构表仍写复合流
  「无」，而代码已经有 151 个引擎测试和完整的控制台。

这不是某一张票的错。每张票都做了局部合理的选择：给 `step` 加一个 policy 字段。累积
起来就没有单一语义：`any_success` 听起来像“谁先成功谁先跑”，实际是“等所有分支落定
后再数成功个数”；`partial` 同时表示“有条件跳过”和“有失败被容忍”；编辑器不知道 flow
是复合服务，所以做不出入口能力表单，只能发明 start/end 节点。

根因是**没有一篇 ADR 回答“flow 到底是不是工作流引擎”**。没有这个答案，下一张票还会
在 `step` 上加字段，编辑器还会继续追。

## Decision

### 1. 身份：flow 是复合服务

- flow 定义是一份**静态数据流 DAG**：节点是 step（一次调用、一个值，或对数组 /
  条件的重复调用），边是 `needs`；输入输出是 JSON 值 + 闭算子表达式。
- flow 编译成一个 **Service**：有 0 或 1 个能力入口，和普通服务一样进注册表、监督、
  目录、MCP 面。组合靠契约，不靠特判（ADR-0011）。
- 执行是**屏障式 DAG**：一个 step 的全部 `needs` 落定后才判汇合；不做运行期改图，
  不做竞速，不做跨节点调度。
- `timeout` / `retry` / `gate` / `cache` / `stream` / `checkpoint` 是**一次调用的策略**，
  不是图语义。它们可以改变“这次调用怎么执行、要不要等人、能不能复用、事件怎么折”，
  但不得改变就绪规则、`join` 的计数对象、`on_error` 的 run 权威。

### 2. 四个基本问题，各一个答案

任何 flow 语义最终只回答这四个问题。完整决策表、边界与金样例在
[docs/flow-semantics.md](../flow-semantics.md)；这里只列不可协商的部分：

| 问题 | 唯一答案 |
|---|---|
| **就绪** | 全部 `needs` settle → 屏障后判 `join` → 再判 `when`。`join` 是屏障后的准入谓词，不是提前触发/竞速：`any_success` / `quorum` 也要等全部前驱落定，不取消输家。 |
| **结果** | 一个 step 的终态只有 Succeeded / Failed / Skipped / Cancelled。Succeeded 有 output，Failed 有 class + detail，Skipped 有 reason，Cancelled 没有 output。 |
| **传播** | `join` 只管这个 step 准不准入；`on_error` 只管 run 终态；`partial` 只记录被容忍的失败。三者不得互相兼职。 |
| **事实** | 一次 run 的事实由 run 记录 + admission 决策轨迹给出；记录必须能独立解释 skip，不依赖当前定义。 |

`[P0]` 的五个修正属于这个决定（#625 已落地）：

1. **`partial` 收紧**：只表示“有被容忍的失败”（`on_error: continue` 的步骤失败，或
   loop item 在 `max_failures` 内失败）；条件跳过不再算 partial。
2. **`Join::NoFailure`**：新增第五种汇合模式，`succeeded` 或 `skipped` 都算通过，
   `failed` / `cancelled` 拒绝。它让 if/else 不再需要借 `best_effort` 牺牲失败检测。
3. **`StepRecord.admission`**：记录 join 模式、每个 `need` 的终态、`count`、`when`
   结果。只加字段，不改现有记录的反序列化。
4. **`flow.capability.outputSchema`**：入口能力新增可选 `outputSchema`（形态与
   `inputSchema` 相同，必须是对象），投影到 `flow.targets`、`entrance_capability` 与
   MCP `tools/list`；只用于投影，不校验运行期返回值。旧定义不受影响。
5. **loop/repeat 的 resume**：在 per-item / per-round checkpoint 落地前，loop/repeat
   步骤不能作为恢复点（`--from` 指向它，或自动选中它，都拒绝）。旧实现会把
   `fixed_input` 当成每个 item 的输入重放；#625 已改成明确拒绝，不能给错误结果。

### 3. call policy 的边界

call policy 可以改变“这次调用怎么执行”，但不能改变图的语义。逐项边界：

- `gate`：派发前把整条 run 停进 `paused`；一次批准只放行该 step 的**第一次**派发，
  loop/repeat 的后续 item/round 不再停。paused 不占 `flow_max_runs` / 每流名额，
  也不计该 run 的墙钟；`flow_pause_timeout_secs` 到期按取消处理。
- `retry`：重新派发同一次调用；每次 attempt 都算一次调用预算。类别决定能否重试，
  effect 门强制（只有 `read` 或幂等写才自动重试），次数与退避受 step 与全局配置夹取。
- `cache`：只对 `read` 且无 `stream` 的调用生效；命中不占 target 名额、不计调用预算；
  resume 的 run 绕过缓存。只有整步全部命中的 loop 才在记录里记 `cached`。
- `stream`：只把调用期间的事件折成同一个 reply 值，不改变完成语义；collect/fold 的
  边界和失败口径见 [docs/flow-streams.md](../flow-streams.md)。
- `checkpoint`：持久化 step 结果；resume 的粒度是 **step**。loop/repeat 的隐藏多次
  调用在 per-call checkpoint 之前不提供恢复点。
- 触发器、通知、run 队列是**宿主设施**（调度与终态钩子），不是图节点；它们不改变
  step 的拓扑。

### 4. 非目标

flow 不是，也不应演化成：

- **通用工作流引擎 / BPMN**：不做人工任务队列、不做子流程编排语言、不做运行期动态图；
- **事件驱动引擎**：触发器只有 manual / interval / cron，不做 webhook 或消息触发；
- **竞速 / 对冲执行**：`any_success` 不取消输家；要竞速另立 ADR（v2），并明确
  “取消输家、副作用不可撤销”的代价；
- **分布式 / 多节点调度**：单机 daemon 内执行；
- **多租户配额 / 计费**；
- **补偿事务 / saga**：失败不自动回滚已经发生的副作用；
- **表达式里的任意代码 / 函数 / 循环**：封闭算子 + 有界遍历；
- **任意嵌套迭代**：v1 用子流表达嵌套；loop/repeat/stream 的组合矩阵由加载期约束。

### 5. 扩展规则

以后每个 flow 新能力在开票时必须回答：

1. 它改的是四个问题里的哪一个？如果改了两个，拆票。
2. 它是否引入第二个答案？如果是，先改本 ADR 与语义文档，不允许在实现里并存。
3. 它是否改变 call policy 的边界？如果是，在 `docs/flow-semantics.md` 的策略矩阵里
   加一行，并给出金样例。
4. 旧定义是否需要迁移？如果需要，给显式的迁移说明，不静默改语义。

审查时没有这四条的票，按“未定语义”退回。

### 6. 兼容与落地

- 本 ADR 不改变已加载的定义语法；`[P0]` 的五处是行为修正与新增可选字段，不是
  schema 版本变更。
- `partial` 的行为修正会影响控制台显示与通知里的 `/run/partial`；需要 release note。
- 编辑器必须按“投影”实现，不能按“第二套语义”实现：端口、边、入口、错误定位都从
  同一份契约推导。具体计划在 P1，不在本 ADR 展开。
- 文档债随 P0 一起修：README 路线图、架构表的“复合流=无”、GLOSSARY 的 `paused` /
  “事件触发”、`flow stop` 应为 `flow cancel`、`sample-url-fetch` 的失败语义。

## Consequences

- flow 的评审有了一个稳定判据：先问四个问题，再看字段；没有决策表与金样例的票会被退回。
- 新增字段不再能“先加上，语义以后再收”；组合矩阵、预算、失败语义必须同时更新。
- `any_success` 的文档与 UI 要改成“等全部分支落定后，至少一个成功”，不再暗示竞速。
- `partial` 的消费方（控制台、通知、外部调用）要接受“条件跳过不再算 partial”；
  这是行为修正，需要 release note。
- 编辑器可以停止猜：入口/出口、join、output 映射、端口都由语义契约投影出来。
- 引擎不重写；151 个引擎测试继续有效。`[P0]` 的修正是增量的，不动执行主循环。

## Considered options

- **保持现状，继续给 `step` 加 policy 字段**：每张票局部合理，但组合矩阵与“第二套
  语义”会继续膨胀，编辑器和文档永远追不上。拒绝。
- **升级成通用工作流引擎**：需要人工任务、动态图、事件触发、分布式调度与多租户；
  与 50 MB 预算、单机定位和“契约是唯一组合点”冲突。拒绝。
- **退回纯数据流，删掉 gate/cache/resume**：这些已经是真实产品能力，删除是破坏性的；
  作为 call policy 保留即可，不需要改变图语义。拒绝。
- **重写引擎**：现有执行器的屏障、预算、取消语义基本正确，重写风险大于收益；先把
  定义与投影收口。拒绝。
