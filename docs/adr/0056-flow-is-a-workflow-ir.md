# flow 是通用工作流 IR

## Status

Accepted（2026-12-07）。取代 [ADR-0052](0052-flow-is-a-composite-service.md) 的定位段与
「非目标」段；保留其中仍然成立的判据：屏障式就绪、`join` 只管准入、`on_error` 只管 run
终态、`partial` 只记录被容忍的失败、记录必须能独立解释 skip。

同时保留：[ADR-0045](0045-failure-authority-is-on-error.md) 的失败权威、
[ADR-0046](0046-value-nodes.md) 的值节点、[ADR-0047](0047-evaluation-budget.md) 的求值预算、
[ADR-0055](0055-flow-journal-is-the-authority.md) 的 journal 权威。

实现分两步：先把 IR **编译**到现有执行模型，再按实测把递归、原生区域等做成执行器能力。
本 ADR 只记录目标形态，不记录分阶段细节；字段与语义见
[docs/research/2026-12-07-flow-universal-format-design.md](../research/2026-12-07-flow-universal-format-design.md) §7。

> **待决修正（2026-12-07）**：后续设计提案
> [从 IR 到应用](../research/2026-12-07-ir-to-app-compiler-runtime.md) 指出，节点写
> `target: "<service>.<capability>"` 仍是宿主耦合；要做到「一份 IR 编译到 server/desktop/native」，
> 需要改成 `uses: "<capability-id>@<major>"` + app 清单的 `bindings`。
> 本 ADR 暂把 `target` 视为 v1 的默认绑定；`uses` 的引入由后续 ADR 决定。

## Context

v1–v3 的 flow 是「静态数据流 DAG + 每步调用策略」的复合服务：边只有 `needs`，分支靠节点
`when` + 互补谓词，循环是 step 级 `loop`/`repeat`，失败只有状态与 class，凭证与事件触发
没有一等表达，定义格式对未知字段封闭且没有扩展通道。

这套模型在单机编排上是干净的，但面对外部格式迁移与更复杂的控制流，出现了七个结构性缺口
（调研见 [R1](../research/2026-12-07-flow-format-compatibility.md)）：

1. 分支只有节点级 `when`：N 路分支要 N 个互补谓词，默认分支要手写全部取反；
2. 失败没有值面：错误分支只能按 class 近似，读不到 detail；
3. 循环体是「一次调用」：多节点循环体必须拆子流，嵌套循环只能跨文件；
4. 无事件触发、无独立等待节点：webhook/消息类只能降级为入口能力；
5. 无 secret 引用：n8n/Dify/GHA 的凭证只能占位；
6. 定义格式封闭且无扩展槽：未知节点只能 `when:false` 占位，导入/编辑器无法带来源元数据；
7. 类型只在投影层：编辑器无法从契约生成端口，导入无法在加载期发现类型错。

目标：**兼容性强**（能读写主流格式的核心子集，不能映射的有确定性降级报告）、
**语义可表达性强**（分支/汇合/迭代/递归/失败/等待/子流都有唯一表达）、
**配置扩展灵活**（核心封闭、效果开放、扩展分注释型与必选型两条通道）。

非目标保持不变的部分：不做分布式/多租户/计费，不做 BPMN 全量语义，不做补偿事务原语，
不做任意代码表达式。

## Decision

### 1. 身份与分层

flow 定义是一份**通用工作流 IR**，版本写作 `ir: "flow/1.x"`；它可以被编译成一个 Service，
也可以由运行时独立执行。定义分三层：

| 层 | 内容 | 不做什么 |
|---|---|---|
| **L0 文档层** | `ir`、`id`、`version`、`meta`、`contract`、`interface`、`defaults`、`const`、`extensions`、`requires`、`layout` | 不描述执行顺序 |
| **L1 图语义层** | 节点、边、`join`、区域、递归、作用域 | 不描述重试/超时/持久化 |
| **L2 运行时层** | `policy`（timeout/retry/cache/gate/stream）、预算、journal、恢复、并发 | 不改变 L1 的准入与 L0 的契约 |

### 2. L0：文档层

- `contract`：`input`/`output`（JSON Schema）、`params`（部署期配置）、`effect`、`idempotent`、
  `secrets`、`limits`、`recursion`（仅递归组/递归节点需要）。
- `interface`：0/1 个同步能力入口 + 0..N 个触发器；触发器是宿主设施，不是图节点。
- `triggers`：`manual`、`schedule`、`event`（首批只做 `http`，其余 fail-closed）。
- `const`：定义期字面量；`params` 与 `input` 的作用域分开。
- `extensions`：**注释型**扩展，命名空间键、opaque、保留、不执行。
- `requires`：**必选型**扩展，缺失即拒绝加载。
- `layout`：编辑器元数据，不参与内容哈希。

### 3. L1：图语义层

#### 3.1 节点

节点种类是封闭集合：`task`（调能力）、`value`（纯值）、`region`（子图容器）、
`subflow`（调另一条流）、`recursion`（自环递归节点）、`wait`（时间/信号等待）、
`opaque`（导入占位，能加载、不能执行）。新增节点种类必须提升 `ir` 的 major/minor。

#### 3.2 边是一等对象，且是唯一的条件载体

- 边：`{from, to, on, when, port}`；`on` 取 `success` / `failure` / `skipped` / `settled`。
- 节点**没有** `when`；条件全部在边上。根节点的条件用一条从隐式 `start` 出发的边表达。
- `port` 是受校验的命名标签，值仍从 `/nodes/<from>/out` 读；不引入第二份数据。
- `join` 取 `all` / `any` / `quorum(n)` / `best_effort` / `no_failure`，语义是「入边集合上的
  准入判定」；不取消输家，不提前触发。
- 图内只允许两种环：`recursion` 节点的 self-edge，以及 flow 引用层的递归组；
  其他 `A -> B -> A` 一律拒绝。

#### 3.3 区域

`region` 的 `mode`：`sequence`、`parallel`、`map`、`loop`，可嵌套，加载期限深。
区域是「一张子图作为一个节点」；body 的 sink 是区域输出，`out` 在边界投影。
`map` 有 `max`/`parallel`/`max_failures`；`loop` 有 `max`/`until`/`state`。

#### 3.4 递归

递归有两档，共享同一套护栏：

1. **自环递归**：`recursion` 节点 + 一条 self-edge。`mode: "iterate"` 是同帧重入（状态机，
   无栈）；`mode: "recurse"` 是压帧递归（run 内帧栈，出栈时 `combine`）。
   - **线上终止**：self-edge 的 `when`（或 `until`，加载期归一化为 `when` 的否定）。
   - **节点内终止**：`iterate` 的 `until` + `max`；`recurse` 的 `base` + `base_out`。
   - self-edge **不是调度边**：loader 把它从 `needs`/拓扑/`join` 里摘掉；节点仍由正常入边
     调度，正常出边在递归返回后触发。
2. **跨 flow 递归组**：`contract.recursion` + `subflow` 调用点 + flow 引用图 SCC；
   `measure` 严格递减、`max_depth`、`max_calls` 三重护栏；支持自递归与互递归。

护栏：`iterate` 用 `max`；`recurse`/递归组用 `measure < parent`、`max_depth`、`max_calls`
（按递归根共享）。超限是确定性失败（`limit` 或 `implementation_error`），`Retry::Never`。
递归禁用 `cache`；写操作必须幂等、显式幂等键或关闭重试三者之一。

#### 3.5 失败

- 失败是值：`/nodes/<id>/error = {class, detail}`；失败节点没有 `/out`。
- 失败边：`on: failure`；run 终态仍由 `on_error` 决定（`fail` → run failed；
  `continue` → succeeded + `partial`），失败边不会「吞掉」run 的失败。
- 补偿不是原语：失败边 + 子流/区域写模式。

#### 3.6 数据与表达式

- 作用域：`/input`、`/params`、`/const`、`/reply`、`/nodes/<id>`、`/item`、`/index`、
  `/state`、`/frame/*`、`/child/out`、`/result`、`$secret`；按位置裁剪，加载期校验。
- 表达式仍是封闭算子集 + JSON Pointer + 严格类型；不引入任意 JS、模板引擎或 Jinja2。
- 任意代码只能是一个 target 能力（如 `script.run`），由插件与权限系统管，不写进格式。

### 4. L2：运行时层

- `policy`：`timeout`、`retry`、`cache`、`gate`、`stream`；组合矩阵由加载期 pairwise 拒绝。
- 预算：调用数、字节、墙钟、求值；静态上限 + run 级上限双层。
- journal：事件是权威；节点/区域/帧边界 snapshot；未知 in-flight 按 `recovery` 分流
  （沿用 ADR-0055）。
- 并发：`concurrency` 的 `limit`、`behavior`、`on_paused` 显式声明；暂停是否占槽必须写死。

### 5. 扩展与版本

- **结构封闭、效果开放**：新业务能力通过 `target` 注册表扩展；新控制结构必须改核心
  `ir` 版本；行为型扩展必须走 target 或 `requires`，不能写进 `extensions`。
- 未知节点/未知构造：解析成功、执行前拒绝；`opaque` 保留原始 payload + 来源 + 摘要。
- `ir` 是 `major.minor`；loader 接受同 major 且 minor ≤ 自身，更大 minor → 拒绝。
- 定义版本、存储 revision、组件版本是三个位；run 绑定定义版本 + 内容哈希。
- canonical 形式：条件全部在边上、缺省值解析、区域保留、布局与注释型扩展不参与哈希。
- 按仓库策略**不做双读/历史迁移**；切换时一次性转换并写明破坏性影响。

### 6. 兼容

- 兼容是**适配器**的责任：核心不出现 `n8n` / `dify` / `github` 字样。
- 先做单向导入；导出后置，逐项标 `fidelity`（`exact` / `equivalent` / `approximate` /
  `placeholder` / `refused`）。
- 未知节点、表达式不能翻译、凭证缺失、事件触发不支持：全部走确定性降级 + 可定位报告，
  不猜、不静默错译。

## Consequences

- **ADR-0052 被取代**：flow 不再只是「复合服务」；它仍是可编译成 Service 的 IR，但也可以
  独立执行。ADR-0052 的「非目标」段不再作为格式设计的依据。
- **引擎**：新 loader 负责 IR 校验、canonical 哈希、SCC/递归检查；区域先编译成内部子流；
  递归护栏必须在 child/frame 创建前执行，不能纯编译。journal 的路径按节点/区域/帧限定。
- **编辑器**：需要新的图模型（边/区域/端口/自环）；递归节点显示徽标、不能无限展开。
- **分发**：递归组是一个分发单位，必须整组打包、版本一起升级；`opaque` 节点不执行。
- **文档**：`flow-semantics`、`flow-expressions`、`flow-subflows`、`flow-streams`、GLOSSARY、
  README 都要按 IR 改写；旧 ADR 只加「被取代」指针，不改历史正文。
- **代价与风险**：
  - 加载期保证从「静态无环、可证明有限」变成「有界但递归不可证明终止」；
  - 每个 `map` item / 递归层可能产生 child run，需要实测开销；
  - 编辑器与适配器是最大的隐性成本；
  - 一次性切换会破坏旧定义，必须在发布说明里写清。
- **后续**：
  - #671（兼容层与导入器）按本 ADR 的 §6 落适配器；
  - #675 的决策清单按本 ADR 收敛；
  - 实现票按「loader / 编译器 / 执行器护栏 / 编辑器 / 导入器 / 测试金样例」拆分。
