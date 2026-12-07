# 通用流格式设计：三家共性、第一性原理与两套方案

> 设计日期：2026-12-07（Asia/Shanghai）。外部来源访问日期同为 2026-12-07。
>
> **输入**
> - [R1：主流工作流格式与核心语义对照（n8n / Dify / GitHub Actions）](2026-12-07-flow-format-compatibility.md)
>   ——下称 R1，本文不重复它的 30 行对照矩阵与 R1–R7 风险清单，只抽取共性并往上设计。
> - [docs/flow-semantics.md](../flow-semantics.md)、[docs/flow-expressions.md](../flow-expressions.md)、
>   [docs/flow-subflows.md](../flow-subflows.md)、[docs/flow-streams.md](../flow-streams.md)、
>   [ADR-0052](../adr/0052-flow-is-a-composite-service.md)、[ADR-0055](../adr/0055-flow-journal-is-the-authority.md)。
> - 本轮补充的一手来源调研：声明式规范、持久执行、表达式与扩展机制、三巨头之外的四个产品（§4）。
>
> **本文做什么**：从三家格式的共性推导「通用流格式」的最小语义核，给出两套完整设计——
> **方案 A（在现有流上演进）**与**方案 B（重定基座）**——并说明推荐哪条路、代价与不可逆点。
>
> **2026-12-07 决策**：[ADR-0056](../adr/0056-flow-is-a-workflow-ir.md) 已采纳**方案 B**
> （通用工作流 IR）。本文的方案 A/A+ 仅作为决策前的对比记录保留；后续实现以 ADR-0056 与
> §7 为准。
>
> **本文不做什么**：不改代码、不改现有定义、不替 #675 做最终决策。它把 #675 要拍板的问题
> 变成一张带推荐答案的清单（§9），并给 #671（ADR-0056）提供可直接引用的设计素材。
>
> **术语**：本文讨论的是「定义格式」（definition format）。仓库内仍用
> [GLOSSARY](../../GLOSSARY.md) 的「流（Flow）」「步骤（Step）」；「工作流」只作为与
> n8n / Dify / GHA 对话时的外部同义词，不引入为新的领域名词。

---

## 0. 摘要与结论

### 0.1 一句话

三家格式的**完整公共语义核只有 10 项**（另有 2 项三家都必须解决、但形态各不相同）；
真正的分歧只有 **3 个轴**——分支怎么表达、汇合怎么表达、迭代单元是什么。通用格式不该去兼容
三套语法，而应该：**把公共核做成唯一语义，把三个分歧轴各规范化成一种表达，其余全部走
「有报告的降级」**。

### 0.2 三家共有的 12 项通用能力

按「是否三家都有」与「对真实流程的必要性」筛出来的最小集（逐项证据见 §2）。
其中 U1–U10 是**完整公共核**；U11/U12 是「三家都必须解决、但形态不同」的两项，列入是为了
提醒通用格式不能只抄语法：

| # | 通用能力 | 三家的共同形态 | 我们的现状 |
|---|---|---|---|
| U1 | 触发（手动 / 定时 / 事件） | 图起点节点、独立 trigger 对象、`on.*` 三种都有 | 有手动（入口能力）与 interval/cron，**无事件** |
| U2 | 任务调用 | 一个节点/步骤调用一个外部能力 | 有，`target: <service>.<capability>` |
| U3 | 数据选择与映射 | 表达式 / 变量选择器 / 上下文对象 | 有，封闭算子 + JSON Pointer |
| U4 | 分支路由 | 多输出端口（n8n/Dify）或条件（GHA） | 只有节点级 `when` + 互补谓词 |
| U5 | 扇出/并行 | 画布分支、并行容器、job 并行 | 有，`needs` 扇出 + 并行调度 |
| U6 | 汇合/合并 | Merge 多输入、隐式 AND、`needs` 默认 | 有，5 种 `join`（三家都没有这么细） |
| U7 | 有界迭代 | item 机制+回边、iteration/loop 容器、matrix | 有，`loop`（数组）/`repeat`（条件） |
| U8 | 子流程复用 | Execute Sub-workflow、workflow-as-tool、reusable workflow | 有，子流 = 复合服务，无需新语法 |
| U9 | 失败处理 | 停/继续/错误出口 + retry + timeout | 有停/继续 + retry/timeout，**错误出口只能近似** |
| U10 | 凭证引用 | 仅名字/引用，值不进文件 | **无**，只能占位 |
| U11 | 版本与元数据 | 文件版本 + 节点版本 + UI 坐标 | 有 `schema` + `version` + 顶层 `layout`，无节点版本 |
| U12 | 可观测与恢复 | 执行记录；部分有 journal/重放 | 有 run 记录 + journal（ADR-0055），强于三家 |

（U11/U12 严格说不是「三家都完整具备」；表中把「有部分」的也计入，理由写在 §2.2。）

### 0.3 三个分歧轴才是兼容难点

| 轴 | n8n | Dify | GHA | 我们 |
|---|---|---|---|---|
| **分支** | 节点的多个输出端口（`main[0]`/`main[1]`） | 边上的 `sourceHandle: 'true'/'false'/'else'` | job/step 的 `if:` | 节点属性 `when` + 互补谓词 |
| **汇合** | `Merge` 节点的多输入端口 + 合并模式 | 多条边指向同一节点（隐式 AND） | `needs` 默认全成功 | `join` 五种模式 |
| **迭代** | 图上真实回边 + item | `iteration`/`loop` 容器子图 | `strategy.matrix` 编译期展开 | step 级 `loop`/`repeat` 调用策略 |

**结论**：任何「按节点一对一搬运」的通用格式都会在这三处失真。通用格式必须对这三个轴
自己做出**唯一选择**，并给另外两种形态写确定的降级规则；不能把三种都收进核心，否则核心
会同时有三套「就绪/准入」答案，违反 [ADR-0052](../adr/0052-flow-is-a-composite-service.md)
的「一个问题一个答案」。

### 0.4 现有流（v3）的七个结构性缺口

| # | 缺口 | 现状证据 | 后果 |
|---|---|---|---|
| G1 | 分支只有节点级 `when` | `docs/flow-semantics.md` §4.2；R1 §5 第 6 行 | N 路分支要 N 个互补谓词；「默认分支」要手写全部取反；错误分支要两套 `join` |
| G2 | 失败没有值面 | 失败 step 无 `output`，`class` 只是成员，`detail` 不可读 | 错误分支只能按类别近似，读不到 detail；通知里也拿不到 detail |
| G3 | 循环体是「一次调用」 | `loop`/`repeat` 是 call policy；多节点循环体必须拆成子流文件 | 单文件表达力受限；Dify `iteration` 容器导入必须拆文件 |
| G4 | 无事件触发，也没有独立等待节点 | `TriggerSpec` 只有 `Interval`/`Cron`；ADR-0052 §4 明确非目标；等待只能靠 `repeat.interval_ms` 轮询 | webhook/消息类只能降级为「入口能力 + 外部调用」；长等待无法安全停在可恢复状态 |
| G5 | 无 secret 概念 | flow 文档与 model 都没有凭证字段 | n8n/Dify/GHA 的凭证引用只能占位；真实写操作无处放 token |
| G6 | 定义格式封闭且无扩展槽 | `check/parse.rs:13,173` 未知字段直接拒绝 | 未知节点只能用 `when:false` 值节点占位；导入器/编辑器无法带来源元数据 |
| G7 | 类型只在投影层 | `inputSchema`/`outputSchema` 只声明、不校验 | 编辑器无法从契约生成端口；导入无法在加载期发现类型错 |

其中 **G1 是人体工学缺口（可编译掉）**，**G2/G5/G6 是语义/契约缺口（要加字段或值面）**，
**G3/G4 是结构缺口（要么改执行模型，要么接受降级）**。

### 0.5 两套方案

**方案 A：演进（保持「复合服务」定位）**
保留 `needs` DAG + `join` + `when` + call policy 的全部语义，只做加法：
错误值面（A1）、边条件（A2，编译到 `when`）、`ext` 扩展槽（A3）、`$secret`（A4）、
导入/导出兼容层与保真报告（A5）、契约投影（A6）。
- 表达力上限：G1/G2/G5/G6/G7 关闭；G3 仍靠子流，G4 仍不做。
- 成本：不重写执行器；主要是 loader、表达式作用域、导入器、文档与测试。
- 风险：低。ADR-0052 的身份与四问不变。

**方案 B：重定基座（通用流 IR）**
把定义格式分成三层：文档层（契约/触发器/扩展/版本）、图语义层（节点 + 一等边 + 区域子图）、
运行时层（策略/预算/journal/恢复）。核心决定：
边是唯一的调度与条件载体（`on`/`when`/`port`），节点级 `when` 取消；循环/并行/分支体是
**区域（region）**，可嵌套；错误是值 + 失败边；secret 与事件触发是一等概念；递归是
**递归组 + 度量/深度/调用数**的一等能力；结构封闭、效果开放、扩展分「注释型 / 必选型」两条通道。
- 表达力：G1–G7 全关；可表达 Dify 容器、n8n 端口与错误出口、GHA matrix。
- 成本：需要新 loader、执行器支持区域或把区域编译成内部子流、编辑器与适配器；
  ADR-0052 必须被新 ADR 取代（定位从「复合服务」变成「通用工作流运行时」）。
- 风险：高。与单机、小体积、强契约的产品约束正面冲突。

**推荐：方案 A+（B 的格式，A 的引擎，分阶段）**
把方案 B 的 IR 作为**表层格式**，先用编译器**降级**到方案 A 的执行模型：
- 边 → `when` + `join` 的静态展开；
- 区域 → 内部子流（inline subflow），复用现有子流执行；
- 失败边 → 错误值面 + `when`；
- secret/事件触发 → 先定格式与契约，实现按宿主能力分阶段。
这样拿到 B 的兼容性与表达力，又不动执行主循环；只有「有状态 loop」需要执行器新增能力，
可以留到实测证明它是瓶颈之后。代价是「规范形式」与「执行模型」之间存在一层 lowering，
必须用等价性金样例锁住。

### 0.6 与 #675 / #671 的关系

- §9 原样保留为决策前的 grilling 清单（推荐 / 反方 / 影响面）；其中 #14 定位已由
  [ADR-0056](../adr/0056-flow-is-a-workflow-ir.md) 回答为「通用工作流运行时」，#9/#10/#15
  也按方案 B 固化。
- §7.3–§7.4 的 IR 草案与 §7.4.9/§7.4.10 的递归设计是 ADR-0056 的正文依据；
  #671 不再写 ADR-0056，而是按 ADR §6 落兼容层与导入器。

---

## 1. 方法与评估口径

### 1.1 证据等级

延续 R1 的约定：
- **未标注** = 一手来源（官方规范、官方文档、官方仓库源码）直接写明。
- **推断** = 由一手事实组合而来，官方没有直接这么写。
- **未确认** = 本轮没取到一手原文，或取到但不足以定论。

补充调研的原始笔记在本轮临时目录 `.scratch/flow-ir-design/`（仓库内、`.scratch/` 已忽略，
不入库）；本文只引用其中可回溯到 URL 的结论，来源以正文各节的 URL 为准。

### 1.2 评估维度

| 维度 | 问什么 | 怎么判 |
|---|---|---|
| **兼容性** | 能不能吃下 n8n/Dify/GHA 的常见导出，并诚实报告不能吃的部分？ | 覆盖 R1 §9 的 P0/P1 比例；降级是否有确定性；未知构造是否 fail-closed |
| **语义可表达性** | 能不能在不写任意代码的前提下表达真实流程的分支/循环/错误/人工/事件？ | 对 §0.4 七个缺口逐项给「原生 / 编译 / 子流 / 拒绝」 |
| **配置扩展灵活** | 新增一种节点、字段、方言时，旧解析器会不会崩？新能力能不能渐进落地？ | 扩展通道、版本协商、未知字段处理、节点身份命名空间 |
| **实现代价** | 改多少代码、动多少不变量、多少测试要重写？ | 是否动执行主循环、是否动 journal、是否动对外契约 |
| **风险与不可逆性** | 选错了多久能回头？ | 定义格式一旦分发，回滚成本；ADR 定位变更的连锁影响 |

### 1.3 一条前置约束（会话内更新）

本轮会话的 `AGENTS.md` 新增「不做历史迁移」：除非任务明确要求，不为旧数据、旧配置、旧接口
保留兼容层、迁移脚本或双写。**本文据此把「旧定义兼容」从设计目标里去掉**：
- 方案 A 的「兼容」指**读取外部格式**，不是「旧版本定义双读」；
- 方案 B 若被选中，就做**一次性转换 + 明确破坏性影响**，不设计 v1/v2 双 loader；
- 任何「新旧并存」的路径都必须由用户明确要求，不能默认写进设计。

---

## 2. 三家共性能力抽取

> 本节的一手事实与逐条 URL 在 R1 §2–§5；这里只做归纳与「共性强度」判断。

### 2.1 三家的「一等构造」对照

| 概念 | n8n | Dify | GHA |
|---|---|---|---|
| 定义单位 | workflow（JSON，nodes + connections） | app/workflow（YAML DSL，graph.nodes + graph.edges） | workflow（YAML，jobs + steps） |
| 任务 | 节点（`type` + `typeVersion` + `parameters`） | 节点（`data.type`，含容器） | step（`run` 或 `uses`） |
| 顺序 | 连接表（按源节点名 + 输出端口） | 边（source/target + sourceHandle） | `needs`（仅 job 级） |
| 分支 | 多输出端口 | `sourceHandle` | `if:` |
| 循环 | 回边 + item 机制 | 容器（iteration/loop） | `matrix` |
| 错误 | `onError` 三态（含错误出口） | 三态（含 Fail Branch） | `continue-on-error` / `if: failure()` |
| 子流程 | 子工作流节点（4 种来源） | workflow-as-tool | reusable workflow |
| 触发 | 图起点节点 | start/trigger 节点 | `on:` 事件 |
| 凭证 | 节点 `credentials`（仅名字） | 不进导出 | `secrets.*` |
| 版本 | `versionId` + 每节点 `typeVersion` | DSL `version` + 插件 sha | 无（git + `@ref`） |

### 2.2 共性能力表（U1–U12）

判断标准：**三家都有至少一种形态**，且**去掉它就无法表达大多数真实流程**。只有两家有的
（如人工闸门、流式）放进 §2.4 的「差异项」，不混进公共核。

| # | 能力 | n8n | Dify | GHA | 共性强度 | 备注 |
|---|---|---|---|---|---|---|
| U1 | 触发 | 图起点节点（manual/schedule/webhook/app trigger） | start + trigger 节点 | `on.*` | 强 | 形态差异大：节点 vs 对象 vs 事件表 |
| U2 | 任务调用 | 节点 | 节点 | step / action | 强 | 都要有「调用谁 + 参数 + 结果」 |
| U3 | 数据映射 | JS 表达式 + item | `{{#id.field#}}` + Jinja2 | 表达式 | 强 | 都需要从上游取值并整形 |
| U4 | 分支 | 多输出端口 | `sourceHandle` | `if:` | 强 | 语义都是「按谓词选后继」 |
| U5 | 扇出 | 画布多分支 | 并行分支 | job 并行 | 强 | 都不需要显式 fork 语法 |
| U6 | 汇合 | Merge 多输入 | 隐式 AND | `needs` 默认 | 强 | 都需要「等哪些上游」 |
| U7 | 迭代 | item + 回边 / Loop Over Items | iteration / loop 容器 | matrix | 强 | 形态差异最大 |
| U8 | 子流程 | Execute Sub-workflow | workflow-as-tool | reusable workflow | 强 | 都需要复用 + 输入输出契约 |
| U9 | 失败处理 | `onError` + retry + timeout | 三态 + retry_config | `continue-on-error` + timeout | 强 | 重试/超时是节点级，不是图语义 |
| U10 | 凭证引用 | `credentials` 名字 | 不导出（工作空间） | `secrets.*` | 强 | **值永远不进文件**，只有引用 |
| U11 | 版本与元数据 | `versionId` + `typeVersion` + position | DSL `version` + 插件标识 + position | git + `@ref`（无 schema 版本） | 中 | GHA 没有文件版本，但用 ref 锁实现版本 |
| U12 | 执行记录 | execution 记录 / error workflow | run 记录 / 日志 | run + job 日志 | 中 | 三家都能回答「这次跑了什么」 |

**为什么 U11/U12 也算共性**：它们不是「三家都有同一个字段」，而是「三家都必须解决同一个问题」。
通用格式若只抄语法不抄这两个问题的答案，导入后的流程无法版本化、无法排障。

### 2.3 三家都有、但我们更强的三项

这三项不该为了「兼容」而降级，反而是通用格式的差异化：

1. **汇合策略（join）**：n8n 的 `Merge` 是数据合并模式，没有 any_success/quorum；
   Dify 是隐式 AND；GHA 是默认全成功。我们的五态 `join` 能表达「部分成功也继续」
   「等全部落定再数成功数」「跳过不算失败」。通用格式应保留，并在导入时把三家的隐式语义
   映射到显式模式（R1 §5 第 7 行）。
2. **预算与背压**：三家都没有「这次 run 最多多少次调用/多少字节」的一等概念（补充调研
   的四个产品也都没有，见 §4.5）。我们的静态 + 运行期双层预算是正确方向。
3. **封闭表达式 + 严格类型**：n8n 的任意 JS 与 GHA 的宽松相等都会在迁移时翻转条件
   （R1 §7 R2）。封闭算子集是可静态检查、可跨宿主复现的前提；代价是翻译率低。

### 2.4 非三家共有、也不进公共核的差异项

| 能力 | 有谁 | 为什么不做进公共核 |
|---|---|---|
| 人工闸门 / 人工任务 | Dify `human-input`；GHA `environment` 保护规则（部分） | n8n 没有；且「谁能批、批完回填什么」是产品语义，不是图语义 |
| 流式输出 | Dify `answer` 流式；我们有 `stream` | n8n/GHA 无图语义；通用格式可留可选能力，但不能成为核心 |
| 补偿 / saga | 三家都没有内建（BPMN 有） | 明确非目标；用失败边 + 子流写模式，不做核心原语 |
| 常驻消费者 | Node-RED（补充调研） | 不是「一次 run 一个终态」的模型；通用格式应明确拒绝或降级 |

> **事件触发不在本表**：它是 U1 的一部分，三家都有；我们不做的原因是产品定位（ADR-0052 §4），
> 不是「它不是通用能力」。这条差异对应 G4，处理方式见 §6.6（降级为入口能力）与 §9 #13。

### 2.5 公共核的精确表述

把 U1–U10 展开成「语义核」，再补上 U11/U12 的运行时要求，得到一句话：

> **通用流格式 = 一份可静态解析的有向图；节点是一次能力调用或一次纯值计算；
> 边表达「等谁」与「什么条件下走」；汇合是边集合上的准入判定；迭代是有界的区域；
> 失败是带类别与细节的值；触发、凭证、版本、记录是图外的宿主契约。**

这句话有 7 个关键词，对应 §3 的七个问题。三家在这 7 个问题上的答案差异，就是 §0.3 的三个轴
加上 U1/U10/U11 的形态差异。

---

## 3. 第一性原理：一个流格式必须回答的七个问题

### 3.1 七个问题

| # | 问题 | 不回答的后果 | 现有流的答案 |
|---|---|---|---|
| Q1 | **组合**：什么是节点？节点能不能包含子图？ | 循环体/分支体只能拆文件，或者引入第二套「容器」语法 | 节点 = 一次调用或一个值；**不能**含子图 |
| Q2 | **顺序**：什么创建边？图允许环吗？ | 调度与数据依赖纠缠，导入时无法判断「谁等谁」 | 边 = `needs`；**无环**；数据引用不建边 |
| Q3 | **准入**：节点什么时候可以跑？ | `join`/`when`/错误分支各说各话 | 全部 `needs` settle → `join` → `when` |
| Q4 | **数据**：值从哪来、怎么变、类型谁保证？ | 映射不可静态检查，编辑器只能猜 | 闭算子 + JSON Pointer；schema 只声明 |
| Q5 | **失败**：失败是什么？怎么路由？run 怎么定终态？ | 错误分支只能近似，detail 丢失 | 失败 = 状态 + class；`on_error` 管 run；错误分支靠 `when` 近似 |
| Q6 | **重复**：迭代单元是什么？能嵌套吗？有状态吗？ | 循环体多节点、嵌套循环、loop 变量都无处安放 | step 级 `loop`/`repeat`；**不能**嵌套；**无**轮间状态 |
| Q7 | **生命周期**：谁触发、活多久、怎么恢复、怎么版本化？ | 导入的流程跑不起来或无法排障 | 触发 = interval/cron/入口；journal 权威；`schema` + `version` |

### 3.2 五个设计公理

从七问与三家的失败模式里抽出五条。它们不是口号，每条都带一个可检查的判据。

**A1 结构封闭，效果开放（structure closed, effects open）**
- 图的**结构**（节点种类、边、区域）是核心定义的一小撮；**效果**（调用谁、参数、返回）
  通过注册表/契约开放。
- 判据：新增一个业务能力不需要改格式；新增一种控制结构必须改核心版本。
- 依据：我们的 `target` 已经是开放命名空间；n8n 的社区节点是「效果即代码」，导致未知
  节点必须拒绝执行（§4.4 与 `leg-expr-ext.md` §4.4）；Dify 的插件节点同理。

**A2 一个问题一个答案（single answer per question）**
- `join` 只管准入、`on_error` 只管 run 终态、`partial` 只记录被容忍的失败——ADR-0052 已经
  写下这条。通用格式若同时引入「节点 `when`」与「边 `when`」，就是给 Q3 两个答案。
- 判据：任意两个字段的组合，是否能构造出「语义相同但记录不同」的定义？能，就是重复答案。

**A3 边是唯一调度事实（edge is the only scheduling fact）**
- 数据引用不建边；「引用了谁」必须能从边上推出来。这样导入器的补边、编辑器的连线、
  运行期的准入都用同一份事实。
- 判据：删掉所有数据引用，图是否仍然完整？是，则边承载了调度；否，则数据引用偷偷建了边。
- 现有流已经做到一半：`$from` 引用必须是被 `needs` 传递祖先，加载期就拒绝「只引用不建边」。

**A4 值面与状态面分离（value vs state）**
- 节点输出是值；失败是值（class/detail）；运行状态（pending/running/…）是记录，不是值。
- 判据：下游能不能只靠值决定分支，而不读运行状态？能，则语义可重放；不能，则分支依赖
  「什么时候看」，重放会漂。现有流允许 `when` 读 `/steps/<id>/status`，这是有意的近似，
  但它让「分支」依赖调度器内部状态；通用格式应把「失败」变成值，把「状态」留给记录。

**A5 兼容是适配器的责任（compat at the edge）**
- 核心语义不为某个源格式特判；导入器负责「翻译 + 报告」，导出器负责「保真度标注」。
- 判据：核心代码里能不能出现 `n8n`/`dify`/`github` 字样？不能。
- 推论：未知构造不猜。占位必须 fail-closed、保真、可定位（R1 §8 的结论）。

**A6 可解释的降级（no silent guessing）**
- 每一次「不能等价表达」都要有确定性规则、一条报告、一个可定位的来源。
- 判据：同一份输入跑两次导入，报告逐字节相同（除时间戳）；每个降级项都能指回源节点。

### 3.3 公理之间的冲突与取舍

- **A1 vs 兼容性**：要兼容 n8n 的任意 JS，就得开放表达式；但 A1 要求结构封闭、A6 要求
  可解释。取舍：表达式保持封闭，任意代码降级为**一个 target 能力**（`script.run` 之类），
  由插件/权限系统管，而不是写进格式。
- **A2 vs 表达力**：边条件会让「节点 `when`」变成第二个答案。取舍：二者只留一个。
  方案 A 保留节点 `when`，把边条件**编译**成它；方案 B 反过来，边是唯一载体。
- **A3 vs 数据流**：纯数据流（Prefect）用数据依赖建边，图更小；但副作用顺序不可控。
  取舍：边显式，数据引用必须落在祖先上（现有流已选）。
- **A4 vs 错误分支**：把失败变成值，会让「失败」也能被普通映射读取；但失败 step 没有
  output 的规则必须保留，否则下游会把半成品当成功。取舍：`/error` 与 `/output` 分开，
  读 `/output` 仍然失败。

---

## 4. 补充调研：先行方案给出的教训

> 本节是 R1 之外的扩展调研。四条腿的完整临时笔记在 `.scratch/flow-ir-design/leg-*.md`
> （不入库）；这里只留对设计有直接作用的结论，来源以各节 URL 为准。每条结论都标了来源类型；
> **推断**与**未确认**沿用 §1.1。

### 4.1 声明式规范（Open Workflow Specification / ASL / Argo / GHA）

已完成的要点（完整临时笔记在 `.scratch/flow-ir-design/leg-declarative.md`，不入库；来源以本节 URL 为准）。
先纠正三个容易记错的坐标：
- **Open Workflow Specification**（原 CNCF Serverless Workflow）当前是 **1.1.0**，且
  **1.x 已从 0.8 的 state 模型换成 task 模型**（没有 `states`/`start`/`transition`）；
  文件版本是 `document.dsl`，不是 `$schema`。
- **ASL** 的顶层版本字段是 `Version`（默认 `"1.0"`），**没有** `States.LanguageVersion`；
  `LanguageVersion` 在官方规范/文档/校验器 schema 里都找不到出处。
- **Argo** 的 CRD 仍是 `argoproj.io/v1alpha1`；**GHA** 的 workflow YAML **没有**版本字段，
  官方解析器 schema 文件叫 `workflow-v1.0.json`，但文档从不说「v1.0 语法」。

| 规范 | 图模型 | 分支 | 合并 | 循环 | 错误 | 版本/扩展 |
|---|---|---|---|---|---|---|
| Open Workflow 1.1 | task 序列 + 容器 + 跳转 | `switch: case[]` + `then` 跳转 | 容器收束（`fork.branches`，`compete` 取赢家） | `for` + `while` 容器 | RFC 7807 对象 + `catch.errors` 过滤器 | `document.dsl`；`use.extensions` 是**前后钩子**，不能加 task 类型 |
| ASL | 状态机 + `Next` 回边 | 独立 `Choice` state | `Parallel`/`Map` 隐式 join | 回边（`Next` 指回上游） | 字符串错误名 + `Retry`/`Catch` | 顶层 `Version`；无扩展点（校验封闭） |
| Argo | DAG/Steps 模板 | `when` + `steps` 嵌套 + `depends` 布尔式 | 边属性 `dependencies`/`depends` | `withItems/withParam/withSequence` 扇出 | 节点相位 + `continueOn` | 无文件版本；Plugin Template 自由格式 |
| GHA | job DAG + step 数组 | `if:` | 边属性 `needs` | `matrix` 编译期展开 | 步骤结论 + `if: failure()` | 无文件版本；`uses` 外部 action |

对通用格式最有用的六条：

1. **「节点属性 / 边属性 / 容器子图 / 回边」不是互斥选项，四个规范各选了不同组合**：
   DAG 型（Argo、GHA）把顺序与合并压进边；状态机型（ASL）用回边 + 独立节点换表达力；
   结构型（OWS）用容器子图 + 跳转换可读性。IR 只支持一种，跨规范降级必然有损；这正是
   §0.3 三个轴的另一种说法。
2. **错误模型分两派**：有类型/对象的（OWS 的 RFC 7807、Argo 的相位 + `continueOn`）适合
   「错误即数据」；只有字符串名的（ASL）适合「错误即谓词」。ASL 的 `States.ALL` 有硬编码
   例外（`DataLimitExceeded`/`Runtime` 捕不到），所以 IR 不能把 `catch-all` 折叠成一个布尔。
   我们的 `/error {class, detail}` 是「数据 + 类别」的折中，方向对，但没有「错误名」这一层。
3. **重试是 attribute 还是 node**：四个规范里三个把它做成节点属性，只有 Argo 允许
   `expression` 条件化。做成属性更省节点，代价是重试历史只能挂在节点状态里——这正是现有
   `retry` 的形态，应保留。
4. **人工闸门只有 Argo 是一等原语（`suspend`）**；其余三个都用「长时间等待 + 外部回传」
   模拟（ASL task token、GHA environment 保护、OWS wait+listen）。IR 若把 gate 做成独立
   原语，必须能降级到这三种形态；否则导入时会凭空多出一个源格式没有的语义。
5. **OWS 的版本三件套最完整**：文件版本必填 + 逐版本升级指南（`upgrade-to-1.1.0.md`，
   分 breaking/deprecation/behavior/additions）+ 一致性测试套件（`ctk/`）。这正是方案 B
   的 `ir` 版本、迁移说明、canonical 测试集要抄的三件事；ASL/Argo/GHA 都没有这么完整。
6. **扩展模型的反面教材**：OWS 的 `use.extensions` 是**行为注入**（`extend: all` +
   `before`/`after` 插任务，甚至能用 `then: exit` 跳过被扩展任务本体），不能新增 task 类型；
   ASL 完全没有扩展点；Argo 的 Plugin Template 是自由格式；GHA 用外部 action。
   这直接支持 §3.2 的两条通道：结构扩展要么改核心，要么通过「效果」开放；**不要**在
   `ext` 里放可执行钩子。

**对本文的影响**：
- 方案 B 的 `ir` 版本 + `requires` + canonical 测试集，参照 OWS 的三件套；
- 方案 B 的 `opaque` 与「结构封闭、效果开放」参照 ASL/Argo/GHA 的失败模式；
- 方案 A 的 `ext` 明确只做注释型，不做 OWS 式钩子；
- 错误「名字」是否进 IR（除了 class/detail）留给 #675（§9 #11），因为 ASL 的
  `ErrorEquals`/`States.ALL` 例外说明它不是一个可以随手加的字符串字段。

### 4.2 持久执行与模型驱动（Temporal / Airflow / Camunda+BPMN / Step Functions）

已完成的要点（完整临时笔记在 `.scratch/flow-ir-design/leg-durable.md`，不入库；来源以本节 URL 为准）：

| 系统 | 定义的事实载体 | 失败的主表达 | 运行中实例的版本解法 |
|---|---|---|---|
| Temporal | 代码；**没有可交换的定义文件** | Failure 类型系统（平台失败 vs 执行失败分开） | 不给定义版本，钉 Worker 版本 / patch marker |
| Airflow | Python → 序列化 JSON 存库 | 任务状态 + trigger rule | 解析版本 + bundle 版本 |
| Camunda 8 / Zeebe | BPMN 2.0 XML（规范即契约） | **incident**（卡住的显式状态）+ error event | **部署新版本 + 实例显式迁移指令** |
| Step Functions | ASL JSON | 错误名 + Retry/Catch（Retry 先于 Catch） | 版本/别名（未确认） |

对通用格式最关键的五条：

1. **定义版本、实例→版本绑定、迁移声明**是四家唯一没有便宜解法的地方。Camunda 的「部署即新版本、
   实例留旧版、迁移靠 element id 映射、失败就拒绝」是最干净的答案；Temporal 因为缺定义版本，
   被迫发明 patching 与 Worker 版本钉选两套外挂。格式最小要求：不可变定义版本 + 实例记录绑定版本 +
   节点级迁移映射（**推断**）。
2. **等待/事件必须是一等公民**，且要分四个正交属性：等什么（timer/message/条件/人）、有无回执、
   是否可打断、超时算哪种失败。四套系统的持久性全部建立在「能安全停在等待态」上；没有等待节点，
   运行时只能用轮询和 sleep 伪造，然后失去可恢复性。
3. **失败要分层**：平台级失败（worker 崩、超时）与业务级失败（错误名/类别）走不同通道；
   错误按**名字**匹配，且「不可重试」必须是业务可声明的数据（Temporal 的 `non_retryable`、
   ASL 的 `ErrorEquals`、Camunda 的 error event）。我们的 `Failure{class, detail, retry}` 方向一致，
   但缺少「错误名」与「不可重试」的显式声明。
4. **不要学 BPMN 把「穷举语义 + 图形交换」塞进同一份文件**：`definitions` 同时装可执行模型与
   `bpmndi` 图，导致每个实现只能宣称支持子集，而子集差异恰好落在分支/事件这些最容易错的地方。
   通用格式应把语义核心压到最小闭集，图形与布局分离成可选附件，扩展走命名空间。
5. **不要学 Temporal 的「确定性由用户代码负责」**：它的正确性靠开发者纪律 + 重放撞墙，格式层
   无法静态检查。对要承载多来源导入的通用格式，导入的图必须能被**静态**判定确定性（显式分支、
   显式状态、无隐式随机/时钟）。

**对本文的影响**：
- 方案 B 增加了 `contract.version` 的「实例绑定 + 迁移声明」要求，以及 `wait` 节点（§7.4.1）；
- 方案 A 不引入 `wait`，但应在文档里明确「等待只能靠 `repeat.interval_ms` 轮询」，并把它标为
  已知降级；这正是 G4 之外的另一处结构缺口。
- 两者都保留「错误类别 + detail」，但新增「错误名」是否必要，留给 #675 决定（见 §9 #11）。

### 4.3 表达式、类型与扩展机制（CEL / JSONPath / JMESPath / JSON Schema / 扩展先例）

已完成的要点（完整临时笔记在 `.scratch/flow-ir-design/leg-expr-ext.md`，不入库；来源以本节 URL 为准）：

| 结论 | 依据 | 对设计的含义 |
|---|---|---|
| **无副作用、保证终止、无循环**的表达式适合做条件/守卫；图灵完备的变换语言（JSONata）必须靠 stack/timeout 护栏，不能进核心 | CEL langdef；JSONata guardrails | 保留闭算子；不引入模板引擎/JS |
| JSONPath 的「查询合法就对任何数据不报错」是**取值定位**的好语义；JMESPath 能投影/过滤但无算术；JSONata 图灵完备 | RFC 9535；JMESPath spec；JSONata docs | 取值用 JSON Pointer（已有）；投影/过滤用现有 `$map/$filter`；不引入第二套路径语言 |
| JSON Schema 明确「未知关键字 SHOULD 当注释」；但引用进未知结构时行为未定义；`$vocabulary` 区分**必需**与**可选**词汇表 | JSON Schema 2020-12 core | 扩展要分两条通道：注释型（忽略）与必选型（不支持就拒绝） |
| K8s CRD 默认**剪枝**未知字段；`x-kubernetes-*` 由服务端解释 | K8s CRD 文档 | 工作流不能学剪枝：丢掉一个 `retry` 就是悄悄改语义 |
| BPMN `extensionElements` + `##other`/lax 允许任意 XML，但工具只能保留不能理解；各家自定义后退化成「XML 垃圾场」 | BPMN XSD | 扩展要**机器可读**（谁、什么版本、是否影响语义），否则不可维护 |
| n8n 未知节点类型**拒绝执行**（`UNRECOGNIZED_NODE_TYPE`），不是跳过 | n8n 源码/PR | 未知节点占位必须 fail-closed；「能加载」不等于「能跑」 |
| Open Workflow 的扩展可以**注入任务**（`extend`/`before`/`after`，还能用 `then: exit` 跳过本体） | Open Workflow `dsl-reference.md` §Extension（一手） | 行为型扩展不能和注释型共用一个字段，且必须绑定已授权实现 |

由此得到的最小规则集（本文采用）：
1. **两条扩展通道**：`annotations`（核心保证忽略，不改变语义）与 `requires`（必选能力，
   缺失即拒绝加载）。
2. **未知字段不剪枝**：保留并标记；核心只拒绝**未知的核心字段**。
3. **未知节点**：解析成功、执行前拒绝；占位保留原始 payload + 命名空间 + 版本 + 摘要。
4. **方言声明**：核心版本 + 必需扩展列表（类似 `$vocabulary`）。
5. **表达式层**：无循环、无用户递归、代价可估算；函数库版本进 IR。

### 4.4 三巨头之外的四个产品（Node-RED / Kestra / Windmill / Prefect）

已完成的要点（完整临时笔记在 `.scratch/flow-ir-design/leg-products.md`，不入库；来源以本节 URL 为准）：

| 产品 | 本体 | 最值得借 | 最该避免 |
|---|---|---|---|
| Node-RED | 消息流（`wires` + `msg`） | 极简的「节点收到消息就干活」；subflow 的 1 入 N 出 | 无正式 schema；`function` 节点任意 JS；常驻/自环不是「一次 run 一个终态」 |
| Kestra | YAML + 插件类名 | 触发器独立对象；`errors:` + `allowFailure`；并发 limit + behavior | 格式是空壳，语义在 Java 插件里；`conditions` 在 2.0 被移除即解析失败 |
| Windmill | 模块树（有正式 OpenAPI 规范） | 容器模块表达循环/分支；`suspend` + `resume_form` 结构化回填；规范版本号 | 把太多东西塞进一个 `modules` 树，简单 flow 也要懂容器 |
| Prefect | Python 代码 | 缓存键策略、artifacts 独立于执行结果 | **没有可静态解析的定义文件**——对「导入器」是根本性反例 |

四个产品共同暴露的通用缺口（对本文最有价值）：
- **引用必须结构化**：`{step_id, path}` 优于模板字符串；字符串只做渲染视图。
- **控制流用容器，不用回边**：循环/分支体是嵌套节点列表，DAG 边只连容器之间（Windmill）。
- **触发器独立于图**：顶层 `triggers[]`，不要「触发节点」（Kestra/Windmill）。
- **错误处理器是一等可执行子图**，带绑定范围（step/container/flow）。
- **重试/超时要带作用域与时间语义**：attempt vs total、是否含等待、闸门是否占并发槽。
- **定义版本与实现版本分离**：格式版本、定义 revision、组件/插件版本是三个位。
- **UI 与制品走旁路**：坐标、注释、artifacts 不参与执行语义。
- **四家都没有「预算」**：这项只能自定，不能从外部抄。

### 4.5 汇总：被反复验证的 8 条与反模式 6 条

**被反复验证（可直接进设计）**
1. 触发器独立对象，不做图节点。
2. 引用结构化，不藏进字符串。
3. 控制流用容器/区域，不用回边。
4. 错误处理器是可执行子图，带作用域。
5. 重试/超时带 attempt/total 与「是否含等待」。
6. 定义版本 ≠ 实现版本 ≠ 格式版本，三个位分开。
7. 未知节点 fail-closed，占位保真。
8. UI/制品旁路，不参与执行。

**反模式（明确不学）**
1. 任意 JS 进节点参数（n8n Node-RED）——不可静态检查、不可跨宿主。
2. 未知字段静默剪枝（K8s CRD）——悄悄改语义。
3. 格式只是空壳、语义在插件 jar 里（Kestra）——脱离运行时无法解析。
4. 无定义文件、依赖代码位置做身份（Prefect）——导入器不成立。
5. 扩展即注入（Open Workflow `extend: all`）——等于执行未审代码。
6. 把「循环」做成图上回边（n8n）——加载期就成环，导入只能特判 `Loop Over Items`。

---

## 5. 现状盘点：我们已经在哪，缺口到底缺什么

### 5.1 现有定义格式的语义骨架

| 层 | 现有构造 | 来源 |
|---|---|---|
| 文档 | `{schema, id, version, desc, category?, flow, layout?}`；顶层 `layout` 不参与语义 | `src/supervise/model/definition.rs`；`definition.layout` 在 `flow_admin/read.rs` 单独校验 |
| 图 | `steps[]`；边只有 `needs`；无环；`MAX_STEPS=128`、`MAX_NEEDS=64` | `src/orchestrate/model/step.rs`；`check/dag.rs`、`check/budget.rs` |
| 准入 | 全部 `needs` settle → `join` → `when` | `docs/flow-semantics.md` §4 |
| 数值 | 单值输出；失败 step 无 output；值节点只求值 `output` | `step.rs:88-120`；`run/eval/resolve.rs` |
| 迭代 | `loop{over,max,filter,parallel,max_failures}`、`repeat{max,until,interval_ms}`；循环体是一次调用 | `step.rs:19-33,121-129` |
| 策略 | `timeout`、`retry`、`gate`、`cache`、`stream`、`on_error`、`retention`、`recovery` | `step.rs`；`flow.rs` |
| 触发 | `interval` / `cron`；手动 = 入口能力 | `model/flow.rs:42-65` |
| 表达式 | 封闭算子集；JSON Pointer；严格类型 | `docs/flow-expressions.md` |
| 持久化 | journal 是权威；step 边界 snapshot；未知 in-flight 按 `recovery` 分流 | ADR-0055；`docs/flow-semantics.md` §10 |

### 5.2 必须保住的不变量（演进与重设计都不能丢）

1. **屏障式就绪**：`any_success` 也等全部前驱落定，不取消输家（副作用不可撤销）。
2. **四问各一个答案**：`join` 管准入、`on_error` 管 run 终态、`partial` 只记录容忍。
3. **单值数据面**：step 一个 mapped output；事件只在 `stream` 策略里折叠成值。
4. **封闭表达式 + 严格类型**：没有隐式转换，没有任意代码。
5. **journal 权威**：恢复、重放、审计不依赖当前定义的内存模型。
6. **子流即服务**：子流不需要新语法，靠契约组合。

这六条是现有实现比三家都干净的地方；任何新设计若破坏它们，必须给出比「兼容某个源格式」
更强的理由。

### 5.3 七个缺口的精确边界

#### G1 分支：不是表达力缺口，是人体工学缺口

现状能表达任意 N 路分支：
```json
{"id": "yes", "needs": ["check"], "when": {"$from": "/steps/check/output/ok"}},
{"id": "no",  "needs": ["check"], "when": {"$not": [{"$from": "/steps/check/output/ok"}]}},
{"id": "done","needs": ["yes", "no"], "join": {"mode": "no_failure"}}
```
代价：N 个分支要 N 个互补谓词；「默认分支」要把所有条件取反；错误分支要单独一个
`join: best_effort`；`when` 的谓词重复写在每个分支上。**语义是对的，写起来是痛的**。
所以 G1 可以用「编译器/表面语法」解决，不必改执行器；但如果表面语法引入「边条件」，
就必须决定它与节点 `when` 谁是唯一答案（见 §3.3）。

#### G2 失败：只有状态，没有值

- 失败 step 的 `/steps/<id>` 成员是 `status` / `class`；**没有 `output`**。
- `class` 只有类别（`timeout`/`busy`/…），没有 detail；n8n 的 `execution.error.message/stack`、
  Dify 的 `error_message` 都没有对应物（R1 §7 R3）。
- 错误分支只能用 `$exists`/`$eq` 做近似；通知里也拿不到 detail。
- 这不是「加个字段」那么简单：它要求把「失败」从状态面搬到值面，同时保留
  「失败没有 output」的规则，否则下游会把半成品当成功。

#### G3 循环：体是「一次调用」，不是「一张子图」

- `loop` 的体是同一个 step 的 N 次调用；`repeat` 是同一个 step 的 N 轮调用。
- 多节点循环体只能：折叠成一次调用、拆成子流文件、或拒绝（R1 §7 R5）。
- 嵌套循环只能用子流（ADR-0055 明确不做同 flow 嵌套）。
- 轮间状态无处安放：`repeat.until` 只读 `/reply`，`input` 每轮重新求值但看不到上一轮
  （除非把状态写进 reply 再读，等于让能力自己当状态机）。
- 这三件事是 Dify `iteration`/`loop` 容器与 n8n 回边能表达、我们不能的**真实结构差距**。

#### G4 事件触发与等待：定位问题，不是格式问题

- `TriggerSpec` 只有 `Interval`/`Cron`；ADR-0052 §4 把「事件驱动」列为非目标。
- 降级方案是「入口能力 + 外部调用」，语义上可行，但导入 n8n/Dify/GHA 的 webhook 类流程时
  只能报告「不支持」，不能生成可跑的定时器（会改变语义）。
- **等待**同样没有一等节点：`repeat.interval_ms` 是「同一个调用之间等」，不是「停下等人/等信号」。
  §4.2 的持久执行调研显示，四套系统的持久性都建立在「能安全停在等待态」上；没有等待节点，
  长等待只能靠轮询，既耗预算又不可恢复。
- 要不要做，取决于产品是否把「接收事件/等待外部信号」纳入运行时，不是格式设计能单方面
  决定的。

#### G5 凭证：没有「引用」这一层

- flow 文档、model、run 记录都没有 secret/credential 字段。
- 三家都只在文件里放引用，不放值；我们连引用都没有，所以导入时只能占位。
- 这不是「凭证管理 UI」的问题，是**值面缺一个 `$secret` 根**与契约缺一个声明。

#### G6 扩展：封闭是对的，但没有「注释通道」

- `flow` 段与 `step` 的未知字段一律拒绝（`check/parse.rs:13,173`）；顶层文档字段由 serde
  反序列化，未知字段实际被忽略（`CoreDefinition` 没有 `deny_unknown_fields`），这是
  **无意的开放**，不是设计。
- 结果：导入器无法在定义里保留来源元数据（只能写旁路报告）；编辑器无法带插件私有布局；
  未来版本加字段无法被旧版本「保留而不执行」。
- 对比：BPMN `extensionElements`、K8s `x-kubernetes-*`、JSON Schema 的 unknown keyword
  都证明「核心封闭 + 命名空间通道」能长期演进；但通道必须区分**注释型**与**行为型**。

#### G7 类型：契约只用于投影

- `inputSchema`/`outputSchema` 只进 `flow.targets` 与 MCP `tools/list`，内核不校验
  （`definition.rs` 的 `Entry` 注释、`docs/flow-streams.md`）。
- 后果：编辑器只能按整块值画端口；导入器无法在加载期发现「字段名写错」；运行期才
  `Missing` → `implementation_error`。
- 这不是兼容性的硬缺口，但它是「配置扩展灵活」的硬缺口：没有类型，就没有可校验的
  节点表单与端口。

### 5.4 现有设计的优势（重设计时别丢）

| 优势 | 为什么稀有 | 谁没有 |
|---|---|---|
| 五态 `join`（含 `no_failure`） | 把「等待」与「准入」分成两个概念 | n8n 只有 Merge 模式；Dify 隐式 AND；GHA 默认全成功 |
| 单值数据面 + 显式映射 | 副作用顺序与数据依赖解耦，易重放 | n8n 的 item 二维数组最容易静默错 |
| 封闭算子 + 严格类型 | 可静态检查、可跨宿主复现 | n8n 任意 JS；GHA 宽松相等 |
| journal 权威 + 恢复分流 | 崩溃后能解释每个未知 in-flight | 三家都只有执行日志 |
| 双预算（调用/字节 + 求值） | 小内存设备也能跑 | 三家与补充调研的四个产品都没有 |
| 子流 = 复合服务 | 不需要「子流程节点」这种特判 | n8n/Dify 都要专门的子流程节点/工具 |

**结论**：方案 A 与方案 B 都必须以这六条为不变量；方案 B 若为了「像三家」而丢掉其中任何
一条，就不值得做。

---

## 6. 方案 A：演进（保住「复合服务」，只做加法）

### 6.1 定位与不变量

- flow 仍是**静态数据流 DAG + 每步调用策略**，编译成一个普通 Service（ADR-0052 不变）。
- 四问不变：就绪 = 屏障 → join → when；结果 = 四态；传播 = join/on_error/partial 三分；
  事实 = run 记录 + admission。
- 新增能力必须落在「值面」「表面语法」「契约层」「宿主层」之一，**不得**改变就绪算法与
  执行主循环。唯一例外是 A5 的导入器（新模块，不碰引擎）。

> **关于全局参数**：现有 `const` + `input` 已经覆盖「定义期常量」与「每次 run 的输入」；
> 「部署期参数 / 环境差异」属于 #679–#681（数据流与参数模型）的范围，本文不重复设计。
> 方案 B 的 `contract.params` 是同一个问题的 IR 形态，供那条线参考；方案 A 若要加，应作为
> A7 单独出票，而不是塞进导入器。

### 6.2 A1：错误值面（把失败搬进值面）

**语法**（值面，不是新定义字段）：
```
/steps/<id>/error  = { "class": "<Class>", "detail": "<string>" }   // 仅 failed
/run/error         = { "class": "...", "detail": "...", "step": "<id>" } // 仅通知
```

**语义与加载期规则**
- `/steps/<id>/error` 只在 `status == "failed"` 时存在；`skipped`/`succeeded` 上不存在。
- 可见性沿用祖先规则：只有 `needs` 传递后代能读；`when`、`input`、`output` 都可读。
- `detail` 是已脱敏、已限长的字符串（建议 ≤ 4 KiB，与失败 detail 的现有上界一致）；
  **不允许**结构化 payload（n8n 的错误 item、Dify 的 `error_message` 只能进报告）。
- 失败 step 仍然**没有 `output`**；读 `/output` 仍是 `Missing`。
- `/run/error` 只出现在 `on_error` 通知的映射里，与 `/run` 的现有作用域一致。

**对七问的影响**：只改 Q5 的「失败是什么」——从「状态 + class」变成「状态 + 值」；
不改 Q3 的准入，不改 run 终态推导。

**破坏性**：现有 `when` 读 `/steps/<id>/class` 的写法要改成 `/steps/<id>/error/class`。
建议**一次 schema 2 升级**（按新策略不做双读），并用机械重写规则迁移：
`/steps/<x>/class` → `/steps/<x>/error/class`。若不想破坏，A1-lite 只加
`/steps/<id>/detail`，保留 `class`；代价是值面长期有两个平级成员。

**为什么值得**：它同时关闭 R1 §7 R3 的「读不到 detail」与「错误分支靠猜」两个问题，
而且不需要边级条件——错误分支仍是普通 step，只是谓词更准。

### 6.3 A2：边条件（把「按端口分支」编译成 `when`）

**语法**（`needs` 从字符串数组扩展为「字符串或对象」）：
```json
"needs": [
  "fetch",
  {"step": "parse", "on": "failure"},
  {"step": "check", "when": {"$eq": [{"$from": "/steps/check/output/ok"}, true]}}
]
```
- `on`：`success`（默认）| `failure` | `skipped` | `settled`（任何终态）。
- 边上的 `when` 是附加谓词；与节点 `when` 是**与**关系。

**语义**（加载期静态展开，canonical 模型不变）：
1. 节点 `needs` 集合仍是全部 `{step}`；屏障、`join` 的对象不变。
2. 每条边展开为一个状态谓词：
   - `success` → `{"$eq": [{"$from": "/steps/x/status"}, "succeeded"]}`
   - `failure` → `{"$eq": [{"$from": "/steps/x/status"}, "failed"]}`
   - `skipped` → `{"$eq": [{"$from": "/steps/x/status"}, "skipped"]}`
   - `settled` → 恒真
3. 节点最终 `when` = `AND(节点 when, 所有边谓词, 所有边 when)`。
4. `join` 的规则：
   - 全部边都是 `success`：允许 `all_success`（默认）/ `any_success` / `quorum` /
     `best_effort` / `no_failure`，语义与今天完全一致。
   - 只要存在一条非 `success` 边（`failure`/`skipped`/`settled`）：`join` **必须是
     `best_effort`**，其他值在加载期拒绝。原因：`join` 数的是源状态，不是 armed 边；
     `any_success`/`quorum` 在「唯一的源失败了」时永远不准入，`all_success`/`no_failure`
     则永远拒绝失败边。真实的门由展开后的 `when` 谓词做。
5. admission 记录新增 `edges: {<step>: {on_match, when_match, armed}}`，让记录能独立解释 skip。

**为什么这样而不是「多输出端口」**：
- 多端口会把「值」也拆成多份（n8n 每个端口一份 item），等于改数据面；
- 边条件只改「准入谓词」，数据仍从 `/steps/<id>/output` 读，单值面不动；
- 静态展开后执行器无新分支，测试只需覆盖展开规则与 admission 记录。

**代价与边界**：
- 互斥分支（n8n `Switch` 的「第一个命中」）不自动成立：多个边的谓词都为真时，多个后继都会跑。
  导入器必须把「第一个命中」编译成互斥谓词（`case1 AND NOT case0`），否则报告不等价。
- 错误分支仍需 `join: best_effort`；但谓词从 `$exists class` 变成 `$eq error/class`，可读性
  与精度都提升。
- `on: settled` 会与 `all_success` 冲突，加载期按 §3.2 A2 拒绝。

**对七问的影响**：只改 Q3 的「表面写法」，不改算法；Q5 因 A1 得到 detail。

### 6.4 A3：`ext` 扩展槽（注释型，唯一开放口）

**语法**：
```json
{
  "id": "nightly",
  "flow": {
    "steps": [...],
    "ext": {"impl.example/origin": {"format": "n8n", "node": "IF", "type_version": 2}}
  },
  "ext": {"editor.example/view": {"zoom": 0.8}}
}
```
- 允许位置：定义顶层、`flow`、`step`、`trigger`、`on_complete`/`on_error`、`capability`。
- `ext` 必须是对象；key 必须匹配 `<ns>/<name>` 或 `x-<name>`；value 是任意 JSON，
  但**不得包含 `$` 表达式语义**（纯 payload，不参与求值）。
- 单条 ≤ 16 KiB，单个对象总计 ≤ 64 KiB。
- 引擎与加载期**只校验形状，不解释内容**；编辑器/导入器负责保留与展示。
- `ext` 之外的未知字段仍然拒绝；顶层也改为严格（修掉 5.3 G6 的「无意开放」）。

**两条通道**（来自 §4.3 的结论）：
| 通道 | 字段 | 语义 | 缺失时 |
|---|---|---|---|
| 注释型 | `ext` | 核心保证忽略、不改变执行 | 保留，不影响加载 |
| 行为型 | 新增 target 能力 / 插件 | 由注册表与权限系统管 | 目标不存在 → 加载期拒绝 |

**为什么不把行为型扩展放进 `ext`**：Open Workflow 的 `extend` 能注入任务（§4.3），
那等于执行未审代码；我们的扩展点应是「安装一个能力」，不是「在定义里写一段行为」。

### 6.5 A4：`$secret` 引用（只加引用，不加值）

**语法**：
```json
"flow": {
  "secrets": {
    "report_token": {"required": true, "desc": "报表服务的 token"}
  },
  "steps": [
    {"id": "send", "target": "report.send",
     "input": {"token": {"$secret": "report_token"}, "body": {"$from": "/steps/build/output"}}}
  ]
}
```
- `flow.secrets` 是声明表；名字 charset 建议 `[a-z0-9_-]`（不含点，点留给 target 的
  `<service>.<capability>` 分隔）。
- `{"$secret": "<name>"}` 只允许出现在 `steps[].input`（以及 `triggers[].input`）；
  **禁止**在 `output`、`when`、`loop`、`repeat`、`notify.input` 里出现。
- 加载期：`$secret` 的名字必须已声明；不允许嵌套在 `$map/$filter/$reduce` 的表达式里
  （避免「每个 item 解析一次」带来的审计歧义）。
- 运行期：宿主 `SecretResolver` 解析成字符串；解析失败 → `MissingDependency` + `Never`，
  step 失败，run 按 `on_error` 收口。
- **解析时机与持久化**：journal 的 dispatch intent 必须在解析**之前**写，落盘的是未解析的
  映射（含 `{"$secret": "<name>"}`）或占位符；解析后的值只留在内存里交给本次调用。
  否则 secret 会进 blob/journal，脱敏就失去意义。
- **与 cache 互斥**：`cache: true` 的 step 不允许在 `input` 里使用 `$secret`（加载期拒绝），
  因为缓存键由 input 算出，会把 secret 卷进键和缓存条目；要缓存就先把 secret 换成显式参数，
  由宿主在调用层注入。
- 审计：journal 只记 `{"$secret": "<name>"}` 或 `"***"`，绝不记值；run 记录的 input 预览、
  错误 detail、通知都必须脱敏。
- 首批 provider：`env`（前缀 `SVCD_SECRET_`）或 `<data>/secrets.json`（权限 0600）；
  具体选型归实现票。没有 provider 时，使用 `$secret` 的定义在加载期拒绝（fail-closed）。

**对七问的影响**：只改 Q4 的值来源与 Q7 的宿主契约；不碰图。

### 6.6 A5：导入/导出兼容层（能力在边缘）

**接口**（管理工具或 CLI，命名归 #671）：
- `flow.import(source_bytes, format_hint?) -> {definition, report}`；拒绝时**不落盘**。
- `flow.export(definition, format, options) -> {bytes, report}`；只导出可表达子集，逐项标保真度。
- 格式探测：JSON（n8n/Dify）、YAML（Dify/GHA）、ZIP（Dify `.ifpkg`）。
- 适配器：`n8n`、`dify`、`gha`，各自带支持版本范围；源版本超出范围 → 拒绝或降级为
  `opaque` + 报告，不猜。

**报告**：沿用 R1 §8.2 的形状，补三个字段：
```json
{
  "schema": 1,
  "source": {"format": "n8n", "version": "...", "file": "...", "imported_at": "..."},
  "status": "full | partial | refused",
  "steps": [{"source_id": "IF", "step": "check", "fidelity": "equivalent"}],
  "edges": [{"from": "IF", "to": "yes", "on": "success", "because": "main[0]"}],
  "dropped": [], "rewrites": [], "unsupported": [], "credentials": [],
  "fidelity": {"exact": 0, "equivalent": 0, "approximate": 0, "placeholder": 0}
}
```
- 每个降级项必须能指回源节点（`source_id` + 源路径）。
- 「同一输入两次导入，报告除时间戳外逐字节相同」是验收条件（§3.2 A6）。

**映射规则**（在 R1 §9 的 P0/P1 上按方案 A 更新）：
| 源构造 | 方案 A 的映射 | 保真度 |
|---|---|---|
| 线性边 | `needs` | exact |
| n8n `IF` / Dify `if-else` | 边条件（A2）+ 互补 `when` | equivalent |
| n8n 错误出口 / Dify Fail Branch | `on: failure` 边 + `/steps/x/error`（A1） | approximate（无结构化 payload） |
| `Merge(append)` | 多 `needs` + `join: best_effort` | equivalent |
| `Loop Over Items` 回边 | `loop` | approximate（体内多节点需折叠或拆子流） |
| Dify `iteration` 容器 | 单调用 → `loop`；多节点 → 子流 | approximate |
| Dify `loop`（有 loop 变量） | 子流或拒绝 | refused / placeholder |
| GHA `matrix` | 展开成多个 step（受 128 上限） | equivalent（组合数内） |
| GHA `run:` 脚本 | `script.run` target（需人工审） | approximate |
| 子流程 | 递归导入 / 占位 | exact / placeholder |
| 凭证 | `$secret` 声明 + 占位（A4） | placeholder |
| 事件触发 | 入口能力 + 报告 | unsupported |

**拒绝阈值**（与 R1 一致）：未知节点占比 > 50%、存在未识别的环、n8n 节点重名、
导出里有明文 secret、源版本超出适配器范围且无法降级 → 整份 refused。

### 6.7 A6：契约投影（让类型从「声明」变成「可校验」）

- 编辑器从 `outputSchema` 生成端口、从 target 的 `inputSchema` 生成表单；这是投影，不是
  第二套语义。
- `flow.validate` 增加 `strict` 模式：对 `steps[].input` 的**字面量键**与 target 的
  `inputSchema` 做子集校验（只支持 object/properties/required/type/enum 子集），
  发现「字段名写错/必填缺失」在加载期报 `flow.map`。
- 运行期**不**强制校验返回值（保持现状），否则会把插件的宽松实现变成破坏性变更。
- 依赖：需要一个小型 JSON Schema 子集校验器；若不想引入，先把 projection 做好，
  strict 留作后续。

### 6.8 方案 A 的表达力矩阵

| 目标能力 | 方案 A 的答案 | 等级 |
|---|---|---|
| 线性/扇出/汇合 | 原生 | 原生 |
| N 路分支 | 边条件 + 互补谓词 | 编译 |
| 互斥 Switch（first-match） | 导入器生成互斥谓词 | 编译（有报告） |
| 错误分支 + 类别/detail | A1 + `on: failure` | 近似（无结构化 payload） |
| 多节点循环体 | 子流文件 | 降级 |
| 嵌套循环 | 子流 | 降级 |
| 轮间状态 | 子流自己当状态机 | 降级 |
| 事件触发 | 入口能力 + 外部调用 | 不支持 |
| 凭证 | A4 `$secret` | 原生（需 provider） |
| 任意 JS | `script.run` target | 降级（需权限） |
| 类型/端口 | A6 投影 + strict 校验 | 部分 |
| 流式 | 原生 `stream` | 原生 |
| 预算/journal | 原生 | 原生 |

### 6.9 代价、风险与不选 A 的条件

| 项 | 估计 |
|---|---|
| 动 loader | A1/A2/A3/A4 都动；A1 动值面解析与求值 |
| 动执行器 | **不动**（A2 静态展开；A4 解析在 dispatch 前） |
| 动 journal | A4 的脱敏要改记录写入；A1 的 error 已在失败记录里，不新增事件 |
| 动对外契约 | A1 的 `/class` → `/error/class` 是破坏性；A3 顶层严格化可能拒绝以前被忽略的字段 |
| 测试 | 展开规则、admission 记录、secret 脱敏、导入器金样例；不需要重写引擎测试 |
| 票数 | 约 6–10 张，可并行 |

**何时选 A**：
- 产品定位仍是「单机、小体积、强契约的复合服务」；
- 兼容需求主要是「导入别人的流程」，不是「成为别人的运行时」；
- 不愿意接受「新格式 + 编译器 + 内部子流」的额外复杂度；
- 能接受 G3/G4 继续靠子流与外部调用。

---

## 7. 方案 B：重定基座（通用流 IR）

### 7.1 定位变化：从「复合服务」到「工作流运行时」

方案 B 不是给现有 `flow` 加字段，而是换一份定义格式与语义模型。它必须明确改掉
ADR-0052 的定位段：

| 项 | 方案 A / 现状 | 方案 B |
|---|---|---|
| 身份 | 静态数据流 DAG + 调用策略，编译成 Service | 通用工作流 IR，可编译成 Service，也可独立执行 |
| 图 | 边 = `needs`；节点无子图 | 边是一等对象（含条件/端口/失败）；节点可含区域子图 |
| 分支 | 节点 `when` + 互补谓词 | 边 `on`/`when`；节点无条件 |
| 重复 | step 级调用策略 | 区域（sequence/parallel/map/loop），可嵌套 |
| 递归 | 不支持（流引用静态无环，深度 8） | 两档：图内自环（`recursion` 节点）+ 跨 flow 递归组；共享度量/深度/调用数护栏 |
| 失败 | 状态 + class | 值（class/detail）+ 失败边 |
| 凭证 | 无 | 声明的 secret + `$secret` |
| 触发 | interval/cron/入口 | manual/schedule/event |
| 扩展 | 无（`target` 空间开放） | 注释型 `extensions` + 必选型 `requires` + `opaque` 占位 |
| 版本 | `schema` + `version` | `ir` 格式版本 + 定义版本 + 组件版本 + 必需扩展 |

**这不是「推翻现有执行器」**。B 的落地路径（§8.2）是先把 IR **编译**到现有执行模型；
执行器只在「有状态 loop / 原生区域」被证明必要时才动。

### 7.2 三层模型

```
L0 文档层：ir / id / version / meta / contract / interface / defaults / extensions / requires / layout
L1 图语义层：nodes + edges + join + regions + subflow/递归 + scopes
L2 运行时层：policy（timeout/retry/cache/gate/stream）/ budget / journal / recovery
```

分层规则：
- **L0 只描述「这是什么、对外承诺什么、由谁触发」**，不描述执行顺序。
- **L1 只描述「何时准入、值从哪来」**，不描述重试/超时/持久化。
- **L2 只描述「一次调用/一次 run 怎么执行」**，不得改变 L1 的准入与 L0 的契约。

这三层对应 §3 的七问：Q1/Q2/Q6 在 L1，Q3/Q4 在 L1+L2，Q5 在 L1+L2，Q7 在 L0+L2。

### 7.3 L0：文档层

```json
{
  "ir": "flow/1.0",
  "id": "nightly-report",
  "version": "2.3.0",
  "meta": {"desc": "夜间报表", "category": "ops", "labels": ["nightly"]},
  "contract": {
    "input":  {"type": "object", "properties": {"date": {"type": "string"}}, "required": ["date"]},
    "output": {"type": "object"},
    "params": {
      "region": {"schema": {"type": "string"}, "default": "cn-east"},
      "batch":  {"schema": {"type": "integer"}, "default": 100}
    },
    "effect": "write",
    "idempotent": false,
    "secrets": [{"name": "report_token", "required": true, "desc": "报表服务 token"}],
    "limits": {"max_nodes": 128, "max_depth": 8}
  },
  "interface": {
    "capability": {"name": "run", "entry": "build", "output": "build"},
    "triggers": [
      {"id": "nightly", "kind": "schedule", "cron": "0 2 * * *", "tz": "Asia/Shanghai",
       "input": {"date": {"$from": "/schedule/date"}}},
      {"id": "hook", "kind": "event", "source": "http", "path": "/hooks/nightly",
       "input": {"payload": {"$from": "/event/body"}}}
    ]
  },
  "defaults": {
    "timeout_secs": 30,
    "retry": {"attempts": 2, "backoff_ms": 500},
    "on_error": "fail"
  },
  "const": {"report_format": "pdf", "max_rows": 5000},
  "graph": {"nodes": [], "edges": []},
  "extensions": {"impl.example/origin": {"format": "n8n", "workflow": "..."}},
  "requires": ["impl.example/semantics@1"],
  "layout": {"schema": 1, "positions": {"build": {"x": 0, "y": 0}}}
}
```

字段规则：

| 字段 | 规则 | 为什么 |
|---|---|---|
| `ir` | `flow/<major>.<minor>`；loader 接受同 major 且 minor ≤ 自身；更大 minor → 拒绝 | 格式兼容契约；不做「猜字段」 |
| `id` / `version` | 与现有定义一致；`version` 是作者版本，不是 revision | 定义版本与存储 revision 分开（#670/#674） |
| `meta` | 只含展示信息；不参与执行 | UI 旁路 |
| `contract` | `input`/`output` 是 JSON Schema；`params` 是部署期配置声明；`effect`/`idempotent` 必填；`secrets` 声明；`limits` 是静态上限 | 对外契约与安全门 |
| `interface` | 0/1 个同步能力入口 + 0..N 个触发器；触发器是宿主设施，不是图节点 | 与 Kestra/Windmill 一致（§4.4） |
| `defaults` | 节点/区域可覆盖；缺省值在加载期解析成显式值 | 让实现有唯一行为 |
| `const` | 字面量常量表；不求值，`$` 键也只是数据 | 复用现有 `flow.const` 的语义 |
| `extensions` | **注释型**：命名空间键、opaque、保留、不执行 | 见 §4.3 双通道 |
| `requires` | **必选型**：`{ns, version}` 列表；缺失即拒绝加载 | 类似 `$vocabulary` 的 required |
| `layout` | 与 `flow` 同级；不参与哈希 | 现有做法，继续 |

`interface.capability.entry` 是「同步调用从哪个节点开始」；`output` 是「哪个节点的值作为
reply」。没有能力入口的流只能由触发器启动（与现有 `flow.capability` 的 0/1 入口一致）。

**参数与变量层**（回答「配置从哪来」，也是「配置扩展灵活」的落点）：

| 来源 | 作用域根 | 谁提供 | 可变? | 典型用途 |
|---|---|---|---|---|
| `const` | `/const/<name>` | 定义作者 | 否 | 固定常量、枚举 |
| `contract.params` | `/params/<name>` | 部署/触发器/宿主配置 | 每次 run 固定 | 区域、批量大小、环境差异 |
| `contract.input` | `/input/<name>` | 调用方/触发器映射 | 每次 run 固定 | 本次 run 的输入 |
| `contract.secrets` | `$secret` | 宿主 secret provider | 否 | token/密码 |
| region `state` | `/state` | 上一轮的 `next` | 轮间变化 | loop 累加器/重试状态 |

- **不提供可变 run 变量**：需要跨步骤携带状态时，用值节点/映射显式传递，或用 region 的
  `state`。这样图是可静态分析的，重放不会漂（§3.2 A4）。
- `params` 与 `input` 的边界：`params` 是「这条流在这个部署里怎么配」，`input` 是「这次调用
  传什么」；同名时以 `input` 为准，并在加载期/报告里提示。
- n8n 的 workflow variables、Dify 的环境/会话变量、GHA 的 `vars`/`env` 都映射到
  `params`（会话级/运行级差异进 `input`，不进 `params`）。

**触发器契约**（L0 的 `interface.triggers`）：

| kind | 字段 | 语义 | 首批实现 |
|---|---|---|---|
| `manual` | 无 | 入口能力可被外部调用 | 是（现有） |
| `schedule` | `cron` 或 `interval_secs`、`tz`、`input` | 到点以 `input` 映射生成 run 输入 | 是（现有） |
| `event` | `source: http / bus / flow`、`filter`、`input`、`concurrency` | 事件到达且 `filter` 为真时起 run；`input` 读 `/event` | 首版只做 `http`，其余 fail-closed |

事件触发器是方案 B 与 A 最大的定位差异：它要求宿主有 ingress（HTTP 服务、topic 订阅），
是产品级工作量；格式先定契约，实现可分阶段。

触发器映射的作用域根（只在这两个映射里可见）：
- `/schedule = {fired_at, scheduled_at, date, time, tz}`：定时触发时由宿主填；
- `/event = {id, source, type, subject, time, data, headers, body}`：事件触发时由 ingress 填
  （CloudEvents 的字段名对齐，`body` 是 HTTP 原始体）。
- 两者都**不能**读 `/nodes`、`/input`、`$secret`；trigger 的 `input` 只产出本次 run 的 `/input`。

### 7.4 L1：图语义层

#### 7.4.1 节点

节点种类是**封闭集合**（§3.2 A1）：

| kind | 用途 | 必填 | 关键规则 |
|---|---|---|---|
| `task` | 调用一个能力 | `target`、`in` | `target: "<service>.<capability>"`；调用前校验 `in` against target 的 `inputSchema`（strict 可选） |
| `value` | 纯值计算 | `out` | 不求值 `in`；不派发；不占预算；只可能因表达式错失败 |
| `region` | 子图容器 | `mode`、`body` | 见 §7.4.4；可嵌套，深度受限 |
| `recursion` | 自环递归节点 | `mode`、self-edge | 见 §7.4.10；`iterate`（无栈）/ `recurse`（帧栈） |
| `subflow` | 调用另一条流（可递归） | `flow`、`in` | 见 §7.4.9；`flow` 是流 id，可带 `version`；递归由被调方的 `contract.recursion` 声明并受度量/深度/调用数约束 |
| `wait` | 时间/信号等待 | `for` | `{"duration_ms": n}` 或 `{"signal": "name"}`；不占调用预算 |
| `opaque` | 占位（导入用） | `origin` | 能加载、**不能执行**；运行前 `unsupported_node`；报告 |

节点的公共字段：
```json
{
  "id": "fetch",
  "kind": "task",
  "target": "http.get",
  "in": {"url": {"$from": "/input/url"}},
  "out": {"body": {"$from": "/reply/body"}},
  "policy": {"timeout_secs": 10, "retry": {"attempts": 3},
             "cache": {"ttl_ms": 60000}, "gate": false, "stream": {"mode": "collect"}},
  "on_error": "fail",
  "extensions": {"impl.example/origin": {"node": "HTTP Request"}}
}
```
- `out` 可选；省略表示「原样使用 reply」。值节点必须有 `out`；`task` 的 `out` 是投影。
- `policy` 是 L2；`on_error` 只允许 `fail` / `continue`（不引入 `route` 这个第二答案）。
- 节点**没有 `when`**；条件只在边上（§7.4.2）。根节点无条件（入口契约负责准入）。

#### 7.4.2 边

边是方案 B 的核心：

```json
{
  "from": "check",
  "to": "yes",
  "on": "success",
  "when": {"$eq": [{"$from": "/nodes/check/out/ok"}, true]},
  "port": "true"
}
```

| 字段 | 取值 | 语义 | 缺省 |
|---|---|---|---|
| `from` / `to` | 节点 id | 边的两端；`from` 必须是 `to` 的祖先 | 必填 |
| `on` | `success` / `failure` / `skipped` / `settled` | 源节点终态匹配；`settled` = 任何终态（含 cancelled？否，cancelled 是 run 级取消，不再准入） | `success` |
| `when` | 表达式 | 在源节点 settle 后求值；只能读源与祖先的值/错误 | 无 |
| `port` | 字符串 | 从 `/nodes/<from>/out/<port>` 取源值；只影响数据绑定与编辑器端口，不影响准入 | 无 |

**`port` 的准确定义**：它是一个**受校验的命名标签**，不是第二份数据。值仍然从
`/nodes/<from>/out` 读；`port` 只声明「这个出口对应 out 里的哪个键」，加载期若源节点有
`outputSchema` 就校验该键存在。这样 n8n 的 `main[i]` / Dify 的 `sourceHandle` 可以无损
落到 `port`，而运行期仍然只有一条取值路径（§3.2 A2）。

**边是唯一的调度事实**（§3.2 A3）：
- 数据引用 `/nodes/<id>/out` 必须存在一条从 `<id>` 到当前节点的有向路径；加载期检查。
- 删掉所有数据引用，图仍然完整；不会出现「引用偷偷建边」。
- 根节点没有入边；需要条件的根节点用一条从隐式 `start` 出发的边表达（序列化时省略
  `start`，加载期合成），这样「条件」永远只在边上。

#### 7.4.3 准入算法（唯一答案）

```
1. 屏障：node 的全部入边源节点 settle。
2. 对每条入边求：
   - on_match  = 源终态匹配 on
   - when_match = when 不存在 或 结果为 true
   - armed = on_match && when_match
3. 按 node.join 判定：
```

| join | 准入条件 | 失败边/跳过边可用? |
|---|---|---|
| `all` | 每条入边都 armed | 是（失败边是「源确实失败」才 armed） |
| `any` | ≥1 条入边 armed | 是 |
| `quorum(n)` | ≥n 条入边 armed | 是 |
| `best_effort` | 屏障通过即准入（不看 armed） | 是（用于「无论成败都跑 cleanup」） |
| `no_failure` | 所有入边源 ∈ {`succeeded`,`skipped`} | `failure` 边矛盾（拒绝）；`skipped` 边可用 |

- **没有节点 `when`**，所以「条件 + 汇合」不会被两个字段分别回答。
- `no_failure` 仍是「没有失败」，不是「全部成功」；它不看 armed，只源状态。
- 缺省 `join`：全部入边是 `success` → `all`；存在任何非 `success` 边 → **必须显式写 `join`**
  （避免猜）。空入边（根）→ `best_effort`。
- 与现有语义的对应：`all`≈`all_success`，`any`≈`any_success`，`quorum` 同名，
  `best_effort` 同名，`no_failure` 同名；差别是「条件从节点搬到边」。

**准入记录**：`{mode, edges: {edge-id: {on_match, when_match, armed}}, admitted, reason}`；
`edge-id` 用 `from->to` 稳定命名。记录必须能独立解释 skip（§3.2 A2/A6）。

**常见组合**（编辑器预设，不是特殊语义）：

| 意图 | 边 | join |
|---|---|---|
| 全部成功才跑 | 全部 `success` | `all` |
| if/else 汇合（跳过不算失败） | 每个分支 `success` + `when` | `no_failure` |
| 失败时 cleanup | 单条 `on: failure` | `all`（边 armed 的条件就是源失败） |
| 成功或失败都 cleanup | `success` + `failure` 两条边 | `any` |
| 无论 settle 都跑 | 单条 `on: settled` | `best_effort` |
| 至少 n 个成功 | 全部 `success` | `quorum(n)` |

#### 7.4.4 区域（region）

区域是「一张子图作为一个节点」，解决 G3：

```json
{
  "id": "each-file",
  "kind": "region",
  "mode": "map",
  "over": {"$from": "/nodes/list/out"},
  "max": 100,
  "parallel": 4,
  "max_failures": 2,
  "body": {
    "nodes": [
      {"id": "read", "kind": "task", "target": "file.read",
       "in": {"path": {"$from": "/item/path"}}}
    ],
    "edges": []
  },
  "out": {"$from": "/nodes/read/out"}
}
```

| mode | 语义 | 输出 | 关键字段 |
|---|---|---|---|
| `sequence` | body 执行一次 | body sink 的值 | — |
| `parallel` | body 的根节点同时起跑；等全部 sink settle | sink 的值（多 sink 为对象） | — |
| `map` | 对 `over` 的每个 item 执行一次 body | 每个 item 先按 `out` 投影、再按 item 顺序组成数组 | `max`、`parallel`、`max_failures` |
| `loop` | 重复 body 直到 `until` 为真或到 `max` | 最后一轮的状态 | `max`、`until`、`state`、`interval_ms` |

规则：
- **作用域**：body 内可见 `/item`、`/index`（map）、`/state`（loop）、`/input`、`/const`、
  body 内的 `/nodes/<id>`，以及外层祖先的 `/nodes/<id>`；**所有节点 id 在整个定义内唯一**
  （包括区域内部），所以不存在遮蔽，也不需要 `/up` 前缀。区域边界只决定「哪些值是 sink」，
  不决定可见性。
- **输出**：body 的 sink（无出边的节点）是区域输出；`out` 映射在区域边界做一次投影。
- **嵌套**：允许；加载期限制深度（建议 4）与总节点数（沿用 128 的展开后上限）。
- **失败**：body 内失败按 body 的 `on_error` 收口；区域把第一个未容忍失败冒泡为
  `{class, detail}`；`map` 的 `max_failures` 决定「容忍几个 item 失败」。
- **取消**：区域取消级联到 body 的所有在飞节点。
- **journal**：区域路径是 `region-id/node-id`；恢复以节点为粒度，区域重入必须幂等。

**loop 的状态语义**（解决 G3 的轮间状态）：
```json
{"id": "poll", "kind": "region", "mode": "loop",
 "state": {"tries": 0},
 "until": {"$eq": [{"$from": "/state/ready"}, true]},
 "max": 30, "interval_ms": 2000,
 "body": {"nodes": [...], "edges": []},
 "next": {"tries": {"$add": [{"$from": "/state/tries"}, 1]},
          "ready": {"$from": "/nodes/check/out/ok"}}}
```
- 每轮开始 `/state` 是上一轮的 `next` 结果；首轮是 `state` 初值。`next` 在区域边界求值，
  作用域与 body 相同（含 `/state`、body 的 `/nodes`、外层祖先）。
- `until` 在每轮 body sink settle 后求值；真则停。
- 到 `max` 仍为假 → 区域 `failed(implementation_error)`（与现有 `repeat` 一致）。
- `next` 缺省 = body sink 的输出（必须是对象）。

#### 7.4.5 失败

- 失败是值：`/nodes/<id>/error = {class, detail}`；失败节点**没有** `/out`。
- 失败边：`on: failure` + 可选 `when`；典型的 cleanup：
```json
{"from": "fetch", "to": "alert", "on": "failure"}
```
- **run 终态不因失败边而改变**：仍由 `on_error` 决定（`fail` → run failed；
  `continue` → run succeeded + `partial`）。这与现有「两个正交轴」一致，也避免
  「边吞掉失败」这种第二答案。
- 若作者想让错误分支接管，必须显式 `on_error: continue`；报告/编辑器要提示这是两个账。
- **补偿**：不内建。模式 = 失败边 → 一个 region/子流执行补偿动作；是否回滚由作者负责
  （与 ADR-0052 非目标一致）。

#### 7.4.6 数据与作用域

| 位置 | `/input` | `/params` | `/const` | `/reply` | `/nodes/<id>` | `/nodes/<id>/error` | `/item`·`/index` | `/state` | `$secret` |
|---|---|---|---|---|---|---|---|---|---|
| task `in` | ✓ | ✓ | ✓ | — | 祖先 | ✓ | map 内 | loop 内 | ✓ |
| task `out` | ✓ | ✓ | ✓ | ✓（仅调用节点） | 祖先 | ✓ | map 内 | loop 内 | — |
| edge `when` | ✓ | ✓ | ✓ | — | 源 + 祖先 | ✓ | map 内 | loop 内 | — |
| region `out` | ✓ | ✓ | ✓ | — | body sinks | — | 否 | loop 内 | — |
| trigger `input` | — | ✓ | ✓ | — | — | — | — | — | —（`/event`、`/schedule`） |

规则：
- `task` / `subflow` 的 `out` 读 `/reply`（调用的回复）；值节点的 `out` 读 `/input`/`/nodes`；
  region 的 `out` 读 body sinks。三者不能混用作用域。
- `$secret` 只在 task `in`；禁止出现在 `out`/`when`/`trigger`/通知。
- `$secret` 的解析在 journal intent 之后、调用之前；落盘的是未解析映射，解析值只在内存。
  `cache` 与 `$secret` 互斥（缓存键不得包含 secret），加载期拒绝。
- 失败节点没有 `/out`；读它是 `Missing` → `implementation_error`（现有规则）。
- `/nodes/<id>/error` 只在 `failed` 时存在；读它必须先 `$exists` 守卫，否则
  `Missing` → `implementation_error`（与现有 `when` 读 `/class` 的规则一致）。
- `cancelled` 是 run 级取消，不再准入；边不处理 cancelled。
- 表达式仍是封闭算子集；不引入模板字符串/JS/Jinja2。任意代码 = `script.run` target。

#### 7.4.7 L2：运行时层

| 字段 | 位置 | 语义 | 与现有对齐 |
|---|---|---|---|
| `timeout_secs` | node/region/defaults | 一次调用/一轮的超时；不含 gate 暂停 | 现有 `timeout` |
| `retry` | node/region/defaults | `attempts`、`backoff_ms`；类别与安全门由宿主决定 | 现有 `retry` |
| `cache` | node | `key: [inputs, definition_version]`、`ttl_ms`、`isolation`；只对只读/幂等 | 现有 `cache` + 补充键语义（§4.4） |
| `gate` | node | 派发前暂停；`approval: {policy, form_schema, on_timeout}` | 现有 `gate` + 结构化回填（§4.4） |
| `stream` | node | collect/fold；只改变「事件怎么变成一个值」 | 现有 `stream` |
| `budget` | run/flow | 调用数、字节、墙钟、求值；静态 + 运行期 | 现有双层预算 |
| `journal` | run | 事件为权威；step/region 边界 snapshot；未知 in-flight 按 `recovery` 分流 | ADR-0055 |
| `concurrency` | flow/trigger/region | `limit`、`behavior: queue / fail / cancel`、`on_paused: hold / release` | 新增（§4.4 的缺口） |

`policy` 的组合矩阵由加载期 pairwise 拒绝（沿用现有做法），不允许「宽表 + 运行期才知道」。

#### 7.4.8 扩展点清单（回答「配置扩展灵活」）

| 想扩展什么 | 走哪条通道 | 版本化/批准 | 旧宿主遇到时 |
|---|---|---|---|
| 新能力/新效果（调哪个服务） | `target`（`<service>.<capability>`） | 服务 manifest 的契约与版本 | 目标不存在 → 加载期拒绝 |
| 新业务参数/环境差异 | `contract.params` + `/params` | 参数 schema；部署时提供 | 旧宿主不认识 `params` → 若 `ir` minor 更高则拒绝 |
| 新控制结构（节点种类） | 核心 `kind` 枚举 | `ir` major/minor | 未知 `kind` → 加载期拒绝（不猜） |
| 新语义钩子（需要宿主理解） | `requires` | `{ns, version}`；缺失即拒绝 | 未声明支持 → 拒绝加载 |
| 新元数据/编辑器私有数据 | `extensions` | 无；注释型 | 保留、忽略、不改语义 |
| 新触发器 | `interface.triggers[].kind` | `ir` 版本；首批 manual/schedule/event | 未知 kind → 拒绝 |
| 新表达式函数/算子 | 核心算子集 | `ir` 版本 + 函数库版本 | 未知算子 → 加载期拒绝 |
| 新节点模板/作者糖 | 编辑器/宏展开到核心节点 | 不入格式 | 不适用 |

规则：**行为型扩展只能通过「已注册、已授权」的通道**（target 或 `requires`），
**注释型扩展永远不执行**（`extensions`）。任何「未知字段静默忽略」都不允许出现在核心字段上。

#### 7.4.9 递归：跨 flow 的递归组

> 如果需求是「节点把线接向自己」，先看 §7.4.10 的自环递归；本节是跨 flow 引用（子流调用）
> 的递归组，适合互递归、树递归与需要独立 child run 隔离的场景。

**一句话**：递归不是「子流 + 深度上限」的补丁，而是一个**有声明、有度量、有帧、有分组、有预算**的
一等构造：flow 通过 `contract.recursion` 声明自己是递归组的一员，`subflow` 节点是调用点，
运行期以 child run 为帧，用「度量严格递减 + 深度 + 总调用数」三重护栏保证有界；
加载期做 SCC、基例可达性、版本闭环检查。

##### 1. 三种递归，先划边界

| 形态 | 例子 | 答案 | 理由 |
|---|---|---|---|
| **图内自环** | 节点的一条边接回自己 | **支持**（§7.4.10） | 自环是显式的 `recursion` 节点；线上 `when` 与节点内 `until`/`base` 分工明确 |
| **多节点图内环** | 同一个 `graph` 里 `A -> B -> A` | **不支持** | 它和 `loop`/自环抢同一个答案；自环已经覆盖图内递归 |
| **子流递归** | flow 调自己，或 A/B 互调 | **一等支持，有界** | 每次调用是 child run（天然的帧），DAG 本身无环；适合树遍历、分治、递归下降 |
| **区域递归** | `region.body` 里再含自己 | **不支持** | 区域是静态嵌套，不是运行期递归；用嵌套 region 或子流表达 |

**递归与循环的分工**（同一问题只能有一个答案，但它们是两个问题）：

| 问题 | 构造 | 状态在哪 | 结果怎么来 |
|---|---|---|---|
| 「对同一层的数据重复做 N 次」 | `loop` / `repeat` region | 显式的 `/state`、`/item` | 每轮覆盖/累加 |
| 「进入下一层调用，回来再合并」 | `recursion`（子流递归） | 隐式的调用帧（child run） | 子调用返回后在父帧合并 |

因此两者不是重复答案：`loop` 是**帧内迭代**，`recursion` 是**跨帧调用**。任何「用递归模拟
for 循环」或「用 loop 模拟树遍历」都应被 lint 提示改写。

##### 2. 语义模型：帧、调用、组、度量、基例

- **帧（frame）**：一次对递归 flow 的调用。帧有 `flow`、`version`、`input`、`depth`、`measure`、
  `parent`（父 run + 父 step）、`output` / `error`。child run 就是帧的物化形式。
- **调用（call）**：`subflow` 节点。它求值 `in`，创建 child frame，等它结算，把 reply 投影成
  本节点输出。
- **递归组（group）**：flow 引用图里的一个强连通分量（SCC）。自递归 = 单元素 SCC；互递归 =
  多元素 SCC。组内所有成员都必须声明 `contract.recursion`，且 `group` 名一致。
- **基例（base）**：一条从入口到 `contract.output`、不经过组内任何 `subflow` 调用的路径。
  它是**控制流事实**，由边表达，不是一个新的节点类型。
- **度量（measure）**：从 `input` 求出的整数，声明在 `contract.recursion.measure`。
  运行期要求「child.measure < parent.measure」严格递减；这是比深度更强的有界性保证。
- **合并（combine）**：子调用返回后，父帧用普通的值节点/边合并结果。递归本身不提供
  `combine` 原语，避免和 region 的 `out` 抢答案。
- **调用链**：`root -> A -> B -> A -> ...`；每条 child run 记录 `depth`、`group`、
  `recursion_root`、`measure`，所以运行记录本身就是调用栈。

一个树求和的帧链：

```
tree-sum(node=root,   measure=7, depth=0)
  tree-sum(node=left, measure=3, depth=1)
    tree-sum(node=leaf, measure=1, depth=2)   // 基例：不再调用
  tree-sum(node=right, measure=3, depth=1)
```

##### 3. IR 语法

###### 3.1 flow 级声明：`contract.recursion`

```json
{
  "id": "tree-sum",
  "ir": "flow/1.1",
  "version": "1.0.0",
  "contract": {
    "input":  {"type": "object", "properties": {"node": {"type": "object"}, "size": {"type": "integer"}}, "required": ["node", "size"]},
    "output": {"type": "integer"},
    "effect": "read",
    "idempotent": true,
    "recursion": {
      "group": "tree-sum",
      "measure": {"$from": "/input/size"},
      "max_depth": 32,
      "max_calls": 10000,
      "on_exhausted": "fail"
    }
  },
  "interface": {"capability": {"name": "sum", "entry": "split", "output": "total"}},
  "graph": {"nodes": [], "edges": []}
}
```

| 字段 | 语义 | 规则 |
|---|---|---|
| `group` | 递归组名 | 自递归可省略（默认 = flow id）；互递归必填，组内一致 |
| `measure` | 帧的度量表达式 | 必填；只读 `/input`、`/params`；v1 要求整数 |
| `max_depth` | 单条调用链的最大深度 | 必填；1..=64；`depth` 从 0 起，`max_depth` 是允许的最大 depth；与全局 `flow_max_run_depth` 取小 |
| `max_calls` | 整棵递归树的总调用数上限 | 可选；默认 10000；1..=1_000_000；取**进入组那一帧**的 `max_calls`，按 `recursion_root` 共享 |
| `on_exhausted` | 护栏触发时的行为 | 只允许 `fail`；不做静默截断/返回 null |

`contract.recursion` 是**能力声明**：有它，flow 才能出现在递归 SCC 里；没有它，被递归引用
时加载期直接拒绝。非递归 flow 也可以声明它（表示「可被递归调用」），但没有实际效果。

###### 3.2 调用点：`subflow` 节点

```json
{
  "id": "sum-left",
  "kind": "subflow",
  "flow": "tree-sum",
  "version": "1.0.0",
  "in": {"node": {"$from": "/nodes/split/out/left"}},
  "out": {"$from": "/reply"}
}
```

| 字段 | 语义 | 规则 |
|---|---|---|
| `flow` | 被调流的 id | 必须是已注册的 flow；不能是普通插件服务 |
| `version` | 可选的版本 pin | 缺省 = 跟随当前绑定；组内成员必须可解析，否则加载期拒绝 |
| `in` / `out` | 子流 `contract.input` / reply 投影 | 与 `task` 同一套算子；`in` 里可用 `/depth`、`/measure` |
| `policy` | 超时/重试/gate/stream | 递归调用**不支持 cache**（见本节「运行期」） |

调用点**不需要**写 `recursion`。它是否属于递归组由「flow 引用图 + 被调方的
`contract.recursion`」推导；这样作者不会在两个地方维护同一个事实。

###### 3.3 互递归：组声明

```json
// flow a
"contract": {"recursion": {
  "group": "even-odd",
  "measure": {"$from": "/input/n"},
  "max_depth": 64
}}
```
```json
// flow b
"contract": {"recursion": {
  "group": "even-odd",
  "measure": {"$from": "/input/n"},
  "max_depth": 64
}}
```

规则：
- 组内每个成员都声明同一个 `group`；同一个 SCC 内不允许混用不同的 `group`。
- 非 SCC 的 flow 可以声明 `contract.recursion`（能力声明），但 `group` 不参与 SCC 一致性检查。
- 每个成员都可以有自己的 `measure` 表达式，但运行期比较的是**数值**；建议组内使用同一度量域
  （例如都是「剩余元素数」），否则运行期会出现类型不可比的失败。
- 组内版本必须闭环：A 调 B、B 调 A 时，双方 `version` pin 必须解析到同一代定义；导出/打包
  必须把整组带上，缺一个成员 → 加载期拒绝，而不是 opaque。

###### 3.4 结构化递归（可选宏，不进核心）

树/嵌套 JSON 的遍历很常见，但手写一个递归 flow 仍然重。可以定义 **`region mode:"recurse"`**
作为**宏**，展开成「递归 flow + map + combine」：

```json
{"id": "walk", "kind": "region", "mode": "recurse",
 "over": {"$from": "/input/tree"},
 "base": {"$exists": "/item/leaf"},
 "children": {"$from": "/item/children"},
 "body": {"nodes": [], "edges": []},
 "max_depth": 32}
```

- 它**不是**新语义：展开后仍是 `subflow` 递归 + `map` + `out` 合并；核心不认这个 region。
- 好处：树遍历不用手写 flow；坏处：只能表达「结构化下降」，不能表达任意递归（快速排序的
  划分、回溯搜索等仍用 `subflow`）。
- 先不做进 v1；等 `subflow` 递归稳定后再评估是否值得。

###### 3.5 最小完整例子：树求和

```json
{
  "ir": "flow/1.1",
  "id": "tree-sum",
  "version": "1.0.0",
  "contract": {
    "input": {"type": "object",
              "properties": {"node": {"type": "object"}, "size": {"type": "integer"}},
              "required": ["node", "size"]},
    "output": {"type": "integer"},
    "effect": "read",
    "idempotent": true,
    "recursion": {"group": "tree-sum", "measure": {"$from": "/input/size"},
                  "max_depth": 32, "max_calls": 10000}
  },
  "interface": {"capability": {"name": "sum", "entry": "split", "output": "total"}},
  "graph": {
    "nodes": [
      {"id": "split", "kind": "value",
       "out": {"leaf": {"$exists": "/input/node/value"},
               "children": {"$from": "/input/node/children"}}},
      {"id": "leaf", "kind": "value", "out": {"$from": "/input/node/value"}},
      {"id": "each", "kind": "region", "mode": "map",
       "over": {"$from": "/nodes/split/out/children"},
       "max": 1000, "parallel": 4,
       "body": {"nodes": [
         {"id": "sum-child", "kind": "subflow", "flow": "tree-sum",
          "in": {"node": {"$from": "/item"}, "size": {"$from": "/item/size"}}}
       ], "edges": []},
       "out": {"$from": "/nodes/sum-child/out"}},
      {"id": "sum-children", "kind": "value",
       "out": {"$reduce": [{"$from": "/nodes/each/out"}, 0,
                           {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}},
      {"id": "total", "kind": "value", "join": {"mode": "no_failure"},
       "out": {"$if": [{"$from": "/nodes/split/out/leaf"},
                       {"$from": "/nodes/leaf/out"},
                       {"$from": "/nodes/sum-children/out"}]}}
    ],
    "edges": [
      {"from": "split", "to": "leaf", "when": {"$from": "/nodes/split/out/leaf"}},
      {"from": "split", "to": "each",
       "when": {"$not": [{"$from": "/nodes/split/out/leaf"}]}},
      {"from": "each", "to": "sum-children"},
      {"from": "leaf", "to": "total"},
      {"from": "sum-children", "to": "total"}
    ]
  }
}
```

读法：
- 基例路径 `split -> leaf -> total` 不经过 `subflow`，所以加载期的「基例可达性」通过；
- 递归路径 `split -> each -> sum-child -> ...`，每个 child 的 `size` 严格小于父；
- `total` 用 `no_failure` 汇合两条互斥分支；`$if` 是惰性的，不会去读被跳过分支的 output；
- `max_calls` 是整棵树共享，`each` 的 `parallel` 只影响并发，不放宽预算。

##### 4. 加载期：静态能保证什么

1. **建 flow 引用图**：节点是 flow，边是 `subflow.flow`；`task` 不参与（它调的是服务）。
2. **求 SCC**：单元素自环与多元素 SCC 都是递归组；非递归引用沿用现有静态深度检查
   （最长链 ≤ `MAX_FLOW_DEPTH = 8`）。
3. **声明检查**：SCC 内每个 flow 必须有 `contract.recursion`；缺失 → `flow.recursion`，
   detail 带环路径（`a -> b -> a`）。
4. **组一致性**：SCC 内成员若声明 `group`，必须同名；不同 SCC 不得共用同一个 `group`；
   非 SCC 的 flow 可以声明 `contract.recursion`（能力声明），但没有实际效果，loader 只校验
   字段形状。自递归的 `group` 缺省 = flow id。
5. **基例可达性**：在 flow 内去掉所有指向本组的 `subflow` 节点，若入口仍能到达
   `contract.output`，则存在非递归路径；否则拒绝 `flow.recursion: no base case path`。
   互递归时**每个成员**都要有这条路径。这是**可达性**检查，不是终止性证明；它只能挡住
   「每一层都必然再递归」的明显死循环。
6. **度量存在**：`measure` 必填；`max_depth` 必填；`max_calls` 可选但会被夹到全局上限。
7. **版本闭环**：组内 `subflow.version` / 当前绑定必须能解析到组内成员；缺成员 → 拒绝。
8. **效果与幂等**：`effect: write` 的递归组必须显式选择一种安全策略：`idempotent: true`、
   调用点声明幂等键、或把 `retry` 关到 0；三者都没有 → 加载期拒绝（递归重试会重复副作用）。
9. **非自环的图内环仍然拒绝**：跨 flow 递归只发生在 flow 引用层，`graph.edges` 除
   `recursion` 节点的 self-edge（§7.4.10）外仍然无环；这是「一个问题一个答案」的边界。

错误码（沿用 `flow.*`）：`flow.recursion`（声明/组/基例/度量）、`flow.cycle`（非自环图内环
或未声明的引用环）、`flow.limit`（深度/调用数/节点数）。

##### 5. 运行期：三重护栏 + 帧

每次 `subflow` 调用在创建 child run 之前，按顺序检查：

| 顺序 | 护栏 | 条件 | 超限结果 |
|---|---|---|---|
| 1 | **深度** | `child.depth <= min(flow.max_depth, flow_max_run_depth)` | step `failed(limit)`，不派发 |
| 2 | **总调用数** | `recursion_tree.calls + 1 <= max_calls` | step `failed(limit)`，不派发 |
| 3 | **度量递减** | `child.measure < parent.measure`（整数严格小于） | step `failed(implementation_error)`，不派发 |
| 4 | **run 预算** | 父/子各自的调用、字节、墙钟预算 | 走现有预算失败路径 |

规则：

- **帧上下文**：父帧把 `recursion_root`、`group`、`depth`、`measure` 传给 child；子 run 记录
  这四个字段（外加 `parent_run` / `parent_step`）。首次从非递归 flow 进入递归组时，
  `recursion_root` = child run id，`depth` = 0。
- **共享 `max_calls`**：引擎按 `recursion_root` 维护一个计数器；同一棵树的所有帧共享。
  计数器在根帧终态时清理。不要用「每个 child 各自 max_calls」——那约束不了宽树。
- **度量的求值**：child 的 `measure` 在 child input 上求值（确定性、无副作用）；parent 的
  度量从父帧记录读，或从父 input 重算。缺失/非整数/类型不可比 → `implementation_error`，
  `Retry::Never`。
- **失败不重试**：深度、调用数、度量递减失败都是确定性失败，`Retry::Never`；否则重试只会
  重复同一个拒绝。
- **撤销/取消**：父帧取消沿 `parent_run` 级联；每个 child 走现有取消路径。
- **恢复**：每个 child 是独立 run，有独立 journal；父 step 的未知 in-flight 仍按
  `flow.recovery` 分流。恢复时 `depth`/`measure` 从记录读，不重新推断。
- **幂等**：child run id 是稳定的；幂等键用 `child_run:step`（或完整 `call_path`），
  不要只用父 run 的 `step`。
- **cache 禁用**：递归调用不能启用 `cache`。同一 input 在不同深度可能得到不同结果，
  缓存会跳过递归；若将来要支持，缓存键必须包含 `depth`/`measure`，且只在 `effect: read` 上。
- **tail call**：v1 不做尾递归优化；尾递归仍然建 child frame。将来若做，`tail: true` 只能
  复用帧，不能改变记录/恢复语义。
- **gate / pause**：递归链上某帧等人工闸门时，父 step 的超时按现有子流规则冻结；
  深链上会有多级冻结，需要实测。

##### 6. 可观测性

- run 记录新增：`depth`、`recursion_group`、`recursion_root`、`measure`（可选的
  `call_path`）。`measure` 只记整数，不记整个输入。
- `flow.runs` / 控制台能按 `recursion_root` 过滤出整棵树；UI 以树形展示，默认折叠，
  显示最大深度、扇出、总调用数、是否触发护栏。
- 指标：递归调用数、最大深度、度量递减失败数、深度/调用数耗尽数、每棵树墙钟。
- 日志：护栏触发时记录 `{group, depth, measure, max_depth, calls}`，不记录 input 全文。

##### 7. 与其它构造的组合

| 组合 | 规则 |
|---|---|
| `map` region + 递归 | 每个 item 调一次 `subflow`；`max_calls` 是整棵树共享，不是每个 item 各自 |
| `parallel` region + 递归 | 允许；但同一帧的并行子调用会放大扇出，`max_calls` 仍共享 |
| `gate` + 递归 | 允许；暂停期间不占并发槽（沿用现有 gate 规则），父 step 超时冻结 |
| `stream` + 递归 | 允许；每个 child 自己的 stream 折成 reply 后再回父帧 |
| `retry` + 递归 | 只对**调用失败**重试；护栏失败（深度/调用数/度量）是 `Never` |
| `cache` + 递归 | 加载期拒绝（见本节「运行期」） |
| `on_error: continue` + 递归 | 允许；子帧失败被容忍时父 run 记 `partial`，但递归组仍可能继续 |
| 非递归子流 | 不需要 `contract.recursion`；沿用现有静态深度 8 |

##### 8. 兼容与导入导出

| 源 | 映射 | 保真度 | 注意 |
|---|---|---|---|
| n8n `Execute Sub-workflow` 指向自己/环 | `subflow` + `contract.recursion` | equivalent | 源没有度量/深度时，导入器必须补 `max_depth`，并在报告里标「补的护栏」 |
| Dify workflow-as-tool 递归 | 同上 | approximate | Dify 是否允许递归调用工具需核实；不允许则 `opaque` |
| GHA reusable workflow 递归 | 同上 | approximate | 平台通常有嵌套上限；取源上限与我们的 `max_depth` 较小值 |
| 导出到源格式 | 递归组整体导出 | partial/refused | 源格式表达不了度量/组时，`refused`，不生成「看起来能跑」的假递归 |

打包：递归组是一个分发单位；导出/安装必须带上整组，缺成员 → 加载期拒绝。版本 pin 进
`flow.targets` / 包清单，升级时整组一起升级，不做「半组升级」。

##### 9. 替代方案与取舍

| 方案 | 结论 | 理由 |
|---|---|---|
| 允许 `graph` 内环 | ✗ | 和 `loop` 抢答案；调度、记录、编辑器都会出现「环 vs 重复」的二义 |
| 只做 `loop` + 显式栈 | ✓ 作为模式 | 不需要新语义，但作者要自己管理栈；可作为文档里的「无递归时怎么写」 |
| 只做结构化 `recurse` region | △ 作为宏 | 树遍历够用，表达不了快速排序/回溯/互递归；不进核心 |
| 无界递归 + 只靠预算 | ✗ | 无法保证有界；DoS 风险；记录会无限增长 |
| 递归写成 `script.run` | ✗ | 不可移植、无帧记录、无法静态检查；与「任意代码是 target」一致，但不能冒充一等递归 |
| `subflow` 递归 + 度量/深度/调用数 | ✓ **推荐** | 帧 = child run，复用现有子流/预算/journal；护栏可解释、可记录 |

##### 10. 落地路径

1. **IR 版本**：`flow/1.1`（minor）新增 `subflow` kind、`contract.recursion`、`/depth`、
   `/measure`。1.0 宿主遇到 1.1 → 按 `ir` 规则拒绝；不做双读。
2. **A+ 的 lowering**：`subflow` 可以降到「step target 指向流服务」，但**递归不能纯编译**：
   A 引擎必须在创建 child run 前执行三重护栏，并把 `depth`/`measure`/`recursion_root`
   写进 child 记录。这是 A+ 里唯一需要改执行器的构造（其余区域可编译成内联子流）。
3. **实现顺序**：
   - T1 loader：flow 引用图 SCC、声明/组/基例/版本检查（`flow.recursion`）。
   - T2 model/记录：`depth`/`group`/`recursion_root`/`measure` 字段；canonical 哈希。
   - T3 engine：child 创建前护栏、共享计数器、`/depth`/`/measure` 作用域、失败类别。
   - T4 import：n8n/Dify/GHA 递归映射 + 报告；导出暂不做。
   - T5 UI：递归树视图、护栏指标、递归节点不展开。
   - T6 测试：见下。
4. **验收金样例**：
   - 基例 + 单层递归（树求和）；
   - 互递归（even/odd）；
   - 度量不递减 → `implementation_error`，不派发；
   - 深度耗尽 → `limit`；总调用数耗尽 → `limit`；
   - 宽树（扇出 100）总调用数共享；
   - 递归中失败/取消/恢复各一条；
   - 未声明 `contract.recursion` 的自环 → `flow.recursion`；
   - 无基例路径 → `flow.recursion`；
   - 递归 + `cache` → 加载期拒绝；
   - 组缺成员/版本不闭环 → 加载期拒绝。
5. **开放问题**（留给 #675/后续 ADR）：
   - 度量域只支持整数，还是也支持数组字典序？
   - 基例可达性是否要更强的支配关系检查（每个递归调用被一个非递归分支支配）？
   - 互递归跨版本的 pin 语义（整组升级 vs 允许成员独立升级）？
   - `max_calls` 的共享计数器放引擎还是宿主统计层？
   - 尾递归优化是否值得（复用帧会改变 journal 语义）。
   - 递归 + gate 深链的暂停超时策略。

##### 11. 结论

- **一等递归 = flow 级 `contract.recursion` + `subflow` 调用点 + SCC 加载期检查 +
  度量/深度/调用数三重运行期护栏 + 帧记录**；不是「子流 + 深度上限」的补丁。
- 它支持跨 flow 的自递归与互递归；图内自环见 §7.4.10，任意多节点环与无界递归仍不支持；
- 代价明确：加载期从「无环可证明」变成「有界但不可证终止」；每层 child run；A+ 也必须
  改执行器（这是唯一不能纯编译的构造）。
- 如果递归不是产品目标，就不引入 `contract.recursion`/`subflow`，保持流引用静态无环；
  如果要做，就按本节做成一等能力，不要用 target 字符串 + 放宽环检查的临时方案。

---

#### 7.4.10 自环递归：节点把线接向自己

这是另一种「图上一眼看见递归」的形态，和 §7.4.9 的子流递归并列：

```
        ┌──────────────────┐
        │                  │ self-edge（线上给终止）
        ▼                  │
   [recursion node] ───────┘
        │
        ▼ normal out
```

- 节点 `kind: "recursion"`；一条从自己到自己、带 `when` 的边；
- **线上给终止**：`when` 为 false 时不再重入，走节点的正常出边；
- **节点内给终止**：`base`（非尾递归）或 `until` + `max`（迭代/尾递归）；
- 节点可以有自己的 `body` 子图，每轮/每帧执行一次；正常出边在递归结束后才跑。

##### 1. 先定死一个语义分叉：iterate 还是 recurse

| mode | 自环的含义 | 有栈吗 | 适合 | 对应现有概念 |
|---|---|---|---|---|
| `iterate` | **同帧重入**：状态机，每轮用新状态覆盖旧状态 | 无 | 轮询、重试、累加、线性遍历、状态机 | 图上的 `repeat`，但拓扑可见 |
| `recurse` | **压帧递归**：子调用返回后 `combine` 再回到父帧 | 有（run 内帧栈） | 链式/线性非尾递归、分治的线性化版本 | 没有直接对应物 |

一个节点只能选一个 mode；两种语义不能混。**只做 `iterate` 也能满足「节点接向自己 + 线上终止 +
节点内终止」**；`recurse` 是为了「子结果回来还要合并」的非尾递归。

> **避免「第二个循环答案」**：`iterate` 不是新语义，它是 `loop` region（带 `until`/`max`）
> 的**图内写法**；canonical 可以把它展开成 `loop` region，自环只作为「这是循环」的标记。
> `recurse` 才是新语义（帧栈 + 出栈合并），必须单独实现与单独记录。
>
> **备选写法**：不新增 `kind`，而是给 `region` 加 `mode:"recurse"`，`iterate` 就是
> `region mode:"loop"` + self-edge。本文选独立 `kind:"recursion"` 只是为了让编辑器直接
> 给出「Recursion」节点、让 loader 的 self-edge 规则更简单；两种写法语义相同，canonical
> 可互转。若坚持「结构封闭、少加 kind」，应选 region 模式。

##### 2. `iterate` 模式：状态机

```json
{
  "id": "poll",
  "kind": "recursion",
  "mode": "iterate",
  "in": {"attempt": 0},
  "body": {"nodes": [], "edges": []},
  "until": {"$from": "/frame/output/ready"},
  "next": {"$from": "/frame/output"},
  "max": 30,
  "out": {"$from": "/result"}
}
```
```json
{"from": "poll", "to": "poll",
 "when": {"$not": [{"$from": "/frame/output/ready"}]}}
```

语义（单帧，无栈）：

```
state = in
for round in 1..=max:
  /frame/input  = state
  /frame/output = body(state)          // body 省略时 = state
  if until(frame):        return /frame/output   // 节点内正常终止
  if !self_edge.when(frame): return /frame/output // 线上终止
  state = next(frame)                            // 缺省 = /frame/output
failed(limit)                                      // max 到仍不终止
```

- `until` 是**节点内终止条件**；`when` 是**线上继续条件**。两者都为真时，`until` 优先
  （正常结束）；`when` 为假时提前结束；`max` 到仍不结束 → `limit` 失败。
- 如果作者更想写「线上终止」，可以写 `until`（自环上的终止条件）；加载期归一化为
  `when: {"$not": until}`，canonical 只保留 `when`。两个都写 → 加载期拒绝（一个答案）。
- 没有 `/child`、没有栈；每轮是一个 journal 边界，恢复从上一轮继续。
- 这就是「节点把线接向自己」最直接的实现：图上有环，但运行时是同一个帧在转。

##### 3. `recurse` 模式：带帧的线性递归

```json
{
  "id": "sum",
  "kind": "recursion",
  "mode": "recurse",
  "in": {"node": {"$from": "/input/node"}},
  "base": {"$exists": "/frame/input/node/value"},
  "base_out": {"$from": "/frame/input/node/value"},
  "body": {"nodes": [], "edges": []},
  "next": {"node": {"$from": "/frame/input/node/child"}},
  "combine": {"$add": [{"$from": "/frame/output"}, {"$from": "/child/out"}]},
  "measure": {"$from": "/frame/input/size"},
  "max_depth": 32,
  "out": {"$from": "/result"}
}
```
```json
{"from": "sum", "to": "sum",
 "when": {"$not": [{"$exists": "/frame/input/node/value"}]}}
```

语义（每个帧）：

```
F(x):
  /frame/input = x; /frame/depth = parent.depth + 1
  if base(frame):   return base_out(frame)          // 节点内终止
  /frame/output = body(frame)                       // body 省略时 = x
  if !self_edge.when(frame): return /frame/output   // 线上终止
  child = F(next(frame))                            // 压帧
  return combine(frame, child)                      // 出栈时合并
```

- `/child/out` 只在 `combine` 里可见；`next` 看不到子结果（它决定子输入）。
- `measure` 必须严格递减；`max_depth`/`max_calls` 是安全网（同 §7.4.9 的护栏）。
- 单 self-edge 每帧只做**一次**递归调用，所以它表达的是**线性递归**；树/多子节点递归
  仍要用 `map` + 子流递归（§7.4.9），或把多个子调用显式串成一条链。不要用一个 self-edge
  假装支持树递归。

##### 4. 作用域

| 位置 | `/input` | `/params` | `/const` | `/nodes` 祖先 | `/frame/input` | `/frame/output` | `/frame/depth` | `/frame/measure` | `/child/out` | `/result` |
|---|---|---|---|---|---|---|---|---|---|---|
| 节点 `in` | ✓ | ✓ | ✓ | ✓ | — | — | — | — | — | — |
| `body` 内 | ✓ | ✓ | ✓ | ✓ | ✓ | — | ✓ | ✓ | — | — |
| `until` / `base` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | — | — |
| `next` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | — | — |
| self-edge `when` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | — | — |
| `combine` | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | — |
| `out` | — | — | — | — | — | — | — | — | — | ✓ |

- `/frame/output` 是**当前帧** body 的结果；不要和 `/result`（节点最终返回值）混用。
- `body` 里不能读 `/child/out`；只有 `combine` 能读子结果，这是「递归发生在出栈时」的边界。
- `in` 缺省 = `{"$from": "/input"}`；`out` 缺省 = `{"$from": "/result"}`；`body` 缺省 =
  恒等（`/frame/output = /frame/input`）。

##### 5. 加载期

1. `kind: "recursion"` 必须恰好有一条 self-edge，且 `from == to == 该节点`；其他节点
   不允许 self-edge。
2. **self-edge 不是调度边**：loader 构造图时把它从 `needs`/拓扑/`join` 里摘掉，只作为
   `recursion` 节点的模式标记与运行期 `when`；节点仍由正常入边调度，正常出边在递归
   返回后触发。self-edge 的 `when` 由递归运行时在帧内求值，不走准入算法。
3. **只允许 self-edge 这一种图内环**；`A -> B -> A` 仍然拒绝。图的其他部分保持 DAG。
4. `mode` 可省略；缺省 `iterate`：
   - `iterate`（缺省）：`until`、`max` 必填；`next` 可选；`body` 可选；不能有 `combine`；
   - `recurse`：`base`、`base_out`、`next`、`combine`、`measure`、`max_depth` 必填；
     `body` 可选；`max_calls` 可选。
   - 给了 `combine` 却没写 `mode` → 视为 `recurse`；写了 `mode:"iterate"` 又给 `combine`
     → 加载期拒绝。
5. self-edge 必须有 `when` 或 `until`（二选一）；`until` 在加载期归一化为
   `when: {"$not": until}`，canonical 只留 `when`。两个都写 → 拒绝（一个答案）。
6. `body` 子图必须无环，且不能再含该 `recursion` 节点，也不能 `subflow` 到同一 flow
   （自环递归与子流递归不要混；要嵌套用子流，要线性用 self-edge）。
7. `iterate` 的 `max` 1..=1000；`recurse` 的 `max_depth` 1..=64；`measure` 只读
   `/frame/input`、`/frame/depth`、`/params`、`/const`。
8. `effect: write` 的递归节点：`idempotent`、显式幂等键、或 `retry: 0` 三者之一，否则拒绝。
9. `cache` 不能和 self-edge 同用（同一 input 在不同帧/轮次可能结果不同）。

##### 6. 运行期与恢复

- `iterate`：单帧循环；每轮写 journal 边界（轮次、state、body 输出）；body 内节点记录
  按 `<node>#<round>/<id>` 限定（否则同一 id 会在多轮间覆盖）；崩溃恢复从上一轮继续；
  取消在轮边界生效；预算按轮计。实现接近现有 `repeat`。
- `recurse`：run 内帧栈；每个帧记录 `frame_id`、`input`、`depth`、`measure`、`body`
  输出、`child` 结果、`combine` 结果；body 内节点记录按 `<node>#<frame>/<id>` 限定。
  恢复有两种档位：
  - **restart（首版）**：崩溃后整棵递归从头重跑，靠幂等键收敛；实现简单，要求写操作幂等；
  - **resume（后续）**：journal 记 `enter` / `return` 事件，恢复时重建帧栈并只重跑未完成帧；
    代价是新事件族与 `combine` 的确定性重放。
- 护栏：`iterate` 用 `max`；`recurse` 用 `measure < parent`、`max_depth`、`max_calls`
  （按 run 共享，不是每个帧各自）。
- 失败：`until`/`base` 求值错、`measure` 不递减、深度/轮数耗尽 → 确定性失败，`Never`；
  body 内调用失败按 body 的 `on_error` 收口。
- 取消：取消整个帧栈/循环。

##### 7. 与子流递归的取舍

| 维度 | self-edge `iterate` | self-edge `recurse` | 子流递归（§7.4.9） |
|---|---|---|---|
| 图形态 | 自环，拓扑可见 | 自环，拓扑可见 | 跨 flow 引用 |
| 栈 | 无 | run 内帧栈 | child run 树 |
| journal/恢复 | 每轮边界 | 每帧事件（或 restart） | 每个 child 独立 |
| 包/分发 | 自包含 | 自包含 | 递归组必须整包 |
| 互递归 | 不支持 | 不支持（v1） | 支持 |
| 树/多子调用 | 线性 | 线性 | `map` + 子流，自然 |
| 编辑器 | 画一个自环徽标 | 画一个自环徽标 | 跨 flow 引用 |
| 实现代价 | 低（近似 `repeat`） | 中高（帧栈 + journal） | 中（loader SCC + 护栏） |

##### 8. 建议

- **先做 `iterate`**：它正好是「节点接向自己 + 线上终止 + 节点内终止」的最简形态，
  覆盖轮询、重试、累加、线性遍历；实现接近现有 `repeat`，不动 child-run 模型。
- **需要子结果回来合并**时再做 `recurse`：它要帧栈与 journal 事件，恢复语义比子流递归重；
  首版可以只支持 `restart` 恢复。
- **树/多子递归、互递归**仍走 §7.4.9 的子流递归；不要用一个 self-edge 硬撑树递归，
  那会把栈编码进用户状态，等于让作者手写解释器。
- 这样 B 的「递归」有两档：**图内自环（iterate/recurse）** 和 **跨 flow 递归组**；
  两者共享同一套深度/度量/调用数护栏，但栈与恢复模型不同，必须在 ADR 里写死。



### 7.5 规范化与 lowering

**规范形式（canonical form）**：
- 条件全部落在边上（没有节点条件）；缺省 `join`/`on`/`policy` 解析成显式值。
- 区域保留为区域（不展开），但节点 id 路径稳定（`region-id/node-id`）。
- `layout` 与 `extensions` 不参与内容哈希；`version` 参与。
- 同名节点、跨区域重名、数据引用到非祖先、**非自环的图内环**、深度/节点数超限 → 加载期拒绝；
  `recursion` 节点的 self-edge 是唯一允许的图内环（§7.4.10）；**flow 引用环**只在
  `contract.recursion` 声明下允许（§7.4.9），其余仍拒绝。
- 内容哈希 = canonical JSON 的 SHA-256；run 的 journal binding 记 `ir` + 哈希。
- **序列化**：canonical 形式是 JSON。YAML 可以作为作者前端（Dify/GHA 的用户更熟），但必须
  与 JSON 1:1：锚点/合并键在加载期展开，标签/自定义类型禁止，不允许 YAML-only 语义。
  这样同一份定义在两种写法下哈希相同。

**lowering 到方案 A 的执行模型**（推荐的落地方式）：
| IR 构造 | 降到 | 代价 |
|---|---|---|
| 边（`on`/`when`/`port`） | 节点 `when` = AND(状态谓词, when)，`join` 一一映射 | 无执行器改动；admission 记录要补边信息 |
| `sequence` / `parallel` 区域 | 一个内部子流（inline subflow）+ 一次调用 | 需要 loader 支持内联子流定义与合成 id |
| `map` 区域 | 现有 `loop` step → 子流；`/item` 通过 input 映射 | 同上；item 失败语义与现有 `max_failures` 对齐 |
| `loop` 区域（有状态） | 首版：`repeat`（仅无状态）或拒绝；后续：执行器原生 | 这是唯一需要真改执行器的构造 |
| `subflow` | 现有 step 的 target 指向流服务；额外带 `flow`/`version` | 非递归无执行器改动；递归护栏由引擎在 child 创建前执行（不能纯编译） |
| `recursion` | `iterate` 降到 `repeat` + 自环标记；`recurse` 需要 run 内帧栈 | `iterate` 近似现有 `repeat`；`recurse` 是新调度/恢复能力，不能纯编译 |
| `wait` | 新 builtin `svcd.sleep`；若按普通调用处理会计入调用预算，若按值节点处理则要定义「等待不派发」的例外 | 中（要明确预算口径） |
| `$secret` | A4 的值面 + provider | 与 A 共用 |
| `event` 触发器 | `http` ingress → 入口能力调用 | 产品级工作量 |

**等价性保证**：
- 每个 lowering 规则配一对金样例：IR + 期望的 run 记录（状态/输出/错误/admission）。
- 属性测试：对 `on/join` 的 4×5 状态组合，展开后的 `when` 谓词与 IR 的 armed 判定逐项一致。
- 导入器 + 导出器共用同一份 canonical 测试集（类似 JSON Schema test suite）。

### 7.6 兼容适配器

| 源 | 映射到 IR | 保真度 | 关键降级 |
|---|---|---|---|
| n8n | 节点 → task/value/region；`connections[src].main[i]` → 边（`port: i`）；`IF` 端口 → 边 `when`/`port`；`onError` → `on: failure` 边；`splitInBatches` 回边 → `map` 区域；错误工作流 → `interface.triggers` 的 `event` 或独立 flow | exact / equivalent | 任意 JS → `opaque` 或 `script.run`；子流程 DB/URL 引用 → `opaque`；凭证 → secret 占位 |
| Dify | `graph.nodes/edges` → 节点/边；`sourceHandle` → 边 `on`/`when`；`iteration`/`loop` 容器 → 区域；`if-else` → 边；`human-input` → gate；`answer` 流式 → `stream` | equivalent / approximate | Jinja2 → 拒绝/占位；插件节点（sha 标识）→ `opaque`；loop 变量 → `loop.state` 或拒绝 |
| GHA | job → region(`sequence`) 或节点；`needs` → 边；`if` → 边 `when`（含 `success()`/`failure()` 的映射）；`matrix` → `map` 区域（编译期展开或运行期）；reusable workflow → 子流 | equivalent | `run:` shell → `script.run` + 人工审；`secrets` → contract.secrets；`environment` 保护 → gate（部分） |

**导出**：IR → 源格式只导出 `fidelity` 为 `exact` / `equivalent` 的子集；任何 `opaque`/region 无法
表达时标 `refused`，不生成「看起来能跑」的假格式。

**报告**：与 A5 同形，增加：
- `region` 展开/保留的选择与原因；
- `opaque` 节点的 `origin`（format/type/version/payload_digest）；
- `secrets` 的声明与待填项；
- `lowering` 版本（IR → 执行模型）与已知不等价点。

### 7.7 代价、风险与不可逆点

| 项 | 估计 | 风险 |
|---|---|---|
| 新 model/loader | 新类型 + 校验 + canonical 哈希；约 2–3k LOC | 与现有 `Flow`/`Step` 并存会产生「两套语义」；按新策略只做一次性替换，不做双读 |
| 编译器/lowering | 边展开、内联子流、scope 检查；约 1–2k LOC | 内联子流的命名/可见性/分发（导出、删除、GC）需要设计 |
| 执行器 | 首版可不动；有状态 loop / 原生区域需要新调度与 journal | child-run 开销：1000 item = 1000 子 run，需实测（ADR-0055 已留出「subflow 表达嵌套」的口子） |
| 递归（可选） | 两档：自环 `iterate` ≈ `repeat` + 自环标记；自环 `recurse` 需 run 内帧栈 + journal；跨 flow 组需 SCC + child-run 护栏。合计约 1–2.5k LOC | `iterate` 低风险；`recurse` 的恢复语义复杂；跨 flow 组有 child-run 开销；A+ 也不能纯编译 |
| 编辑器 | 新图模型（边/区域/端口）+ 旧图迁移 | 这是最大的隐性成本；不做就等于「格式没人用」 |
| 适配器 | 3 个导入器 + 报告 + 金样例；约 3k LOC | 表达式翻译仍是深水区；只能白名单 + 拒绝 |
| ADR/文档 | 取代 ADR-0052；改语义/表达式/子流/流式文档；GLOSSARY 新词 | 定位变化会波及 README、路线图、控制台 |

**不可逆点**：
1. 定义格式一旦分发，改语义要迁移所有已保存定义；按新策略只能一次性转换 + 破坏性说明。
2. ADR-0052 定位一旦改为「通用工作流运行时」，后续就得接受事件、人工任务、补偿等
   需求进入路线图；很难再退回「复合服务」。
3. 若 IR 的 `ir` 版本号没有在第一天定好，后续每加一个构造都要破一次格式。

### 7.8 何时选 B

- 产品明确把「兼容 n8n/Dify/GHA、可导入别人的流程」作为核心卖点；
- 愿意接受「新格式 + 编译器 + 内联子流」的复杂度，并投入编辑器；
- 能接受 ADR-0052 被取代，以及事件/人工任务等需求进入路线图；
- 有实测证明「区域降级为子流」的开销可接受，或愿意先做编译器版、后做原生区域。

---

## 8. 两方案对比与推荐

### 8.1 评分矩阵

评分 1–5，**成本/风险两行分数越高表示越便宜/越低风险**。

| 维度 | 方案 A（演进） | 方案 B（重定基座） | 方案 A+（B 的格式 + A 的引擎） |
|---|---|---|---|
| 兼容性（吃下三家常见导出） | 3（P0/P1 子集；错误分支近似；无事件） | 5（三个轴都有规范化表达 + 适配器） | 4.5（同 B，但事件/有状态 loop 分阶段） |
| 语义可表达性 | 3（G1/G2/G5/G6/G7 关；G3/G4 仍降级） | 5（G1–G7 全关） | 4（G1/G2/G5/G6/G7 关；G3 用区域编译；G4 分阶段） |
| 配置扩展灵活 | 3.5（`ext` + target 空间 + schema bump） | 5（`ir`/`requires`/`extensions`/`opaque`） | 4.5（同 B 的扩展模型） |
| 实现代价（越高越省） | 5（不碰执行器） | 2（新 loader + 编译器 + 编辑器 + 适配器） | 3（编译器 + 内联子流 + 适配器；执行器基本不动） |
| 风险（越高越低） | 4.5 | 2.5 | 3.5（lowering 保真度是主要风险） |
| 产品契合（ADR-0052） | 5（身份不变） | 2（要取代 ADR-0052） | 4（身份不变，但非目标要改：事件/区域） |
| 可逆性 | 5（加字段，随时停） | 2（格式分发后难退） | 3.5（编译器隔离，可回退到 A 格式） |

### 8.2 推荐：A+（分阶段）

**先看决策在调用链里的位置**（实线 = 现有引擎已接线的能力；虚线 = 尚未接线的编译器/宿主能力）：

```mermaid
flowchart LR
  R676["#676 格式对照研究<br/>（已闭合）"] --> DOC["本文：共性抽取 / 七问 / 两方案"]
  DOC --> G675["#675 grilling<br/>兼容目标、导入契约、降级规则"]
  G675 --> A671["#671 ADR-0056<br/>兼容层与导入器"]
  A671 --> IMPL["实现票：值面 / 导入器 / IR / 区域"]

  subgraph DEC["当前决策点"]
    P{"定位：复合服务<br/>还是通用工作流运行时？"}
  end
  DOC --> P

  P -->|"保持复合服务"| A["方案 A：演进<br/>低风险；G3/G4 降级"]
  P -->|"兼容是产品卖点"| AP["方案 A+：B 的 IR + A 的引擎<br/>中风险；需 lowering 等价测试"]
  P -->|"重定基座"| B["方案 B：通用运行时<br/>高风险；取代 ADR-0052"]

  A -->|"现有引擎可直接跑"| IMPL
  AP -.->|"未接线：IR 编译器 / 内联子流"| IMPL
  B -.->|"未接线：原生 region / 事件 ingress"| IMPL

  classDef decision fill:#ffe6cc,stroke:#d79b00,stroke-width:2px;
  class P decision;
```

读图：
- **上游**是 #676 的研究与本文的共性抽取；**下游**是 #675 的 grilling、#671 的 ADR 与实现票。
- **当前决策点**只有一个：定位。A 的路径是实线（现有引擎已经能跑），A+ 与 B 的路径是虚线
  （编译器/原生区域/事件 ingress 都还没接线）。
- 三条路径的代价与风险见 §8.1；如果定位没变，A 是唯一不需要新接线的路径。

**结论**：
1. **如果只做一件低风险的事**：选 A，先做 A3（`ext`）+ A5（导入器 P0）+ A1-lite
   （只加 `/steps/<id>/detail`，保留 `class`）；三者都不破坏现有定义。A1 的完整形态
   （`error{class,detail}` + schema 2）与 A2 视是否接受一次小破坏再定。
2. **如果「兼容/迁移」是产品卖点**：选 A+——用 B 的 IR 作为**唯一新格式**，用编译器降级到
   现有执行模型。它能拿到 B 的兼容性与扩展模型，而不承担执行器重写。
3. **只有在产品定位整体转为「通用工作流运行时」时才选 B 的完整形态**（原生区域、事件
   ingress、人工任务队列、补偿），并接受 ADR-0052 被取代。

**A+ 的三个阶段**：

| 阶段 | 内容 | 产物 | 退出条件 |
|---|---|---|---|
| P0 定位与契约 | 决定是否接受「事件触发器 / 区域 / secret」进入产品；写新 ADR（或修订 ADR-0052 非目标）；定 `ir` 版本策略 | ADR + IR 规范草案 | #675/#671 拍板 |
| P1 低风险加法 | A1 错误值面、A3 `ext`、A4 `$secret`（provider 可后置）、A5 导入器 P0 | 可导入 n8n 线性/if/错误流程；报告可重复 | 金样例通过；无执行器改动 |
| P2 IR + 编译器 | B 的 L0/L1 子集：边、`sequence`/`parallel`/`map` 区域、`opaque`；编译到 A 模型 + 内联子流；导入器改为产出 IR | `flow/1.0` 定义可跑；IR 金样例与 A 记录等价 | 等价性测试通过；子流开销实测可接受 |
| P3 原生能力 | 有状态 `loop`、`wait`、`event` ingress；按实测决定是否原生区域 | 执行器新能力 | 只有 P2 证明瓶颈时才做；递归护栏例外（见 §7.4.9，P2 不能纯编译） |

**P2 的关键设计**：IR 是唯一对外格式，A 模型是**编译目标**，不是第二套语义。
- 不做「新旧双读」；切换时用一次性转换器把已有定义转成 IR（按新策略不留兼容层）。
- 内联子流用保留命名空间（如 `~<parent>#<region>`），不进用户可见的服务列表；
  导出/删除/GC 随父定义走。
- 等价性用「IR 金样例 + 期望 run 记录」锁住；任何 lowering 规则改动都要过这组测试。

**A+ 的主要风险**：
1. **lowering 泄漏**：用户看到的是 IR，运行的是 A 模型；记录里的 `when`/`join` 可能与 IR 的
   边不完全对应。缓解：admission 记录直接记 IR 边的 `armed`，A 的 `when` 只作内部实现。
2. **内联子流开销**：每个 `map` item = 一个子 run。缓解：先用 `parallel` 上限压住；
   实测超过阈值再做原生区域（P3）。
3. **编辑器成本**：IR 的边/区域/端口需要新的画布模型。缓解：先做只读/导入，编辑后置。

### 8.3 明确不建议的中间态

| 中间态 | 为什么不行 |
|---|---|
| 继续给 `step` 加字段（每个源格式一个字段） | 组合矩阵爆炸；ADR-0052 已经拒绝过一次 |
| 同时保留节点 `when` 与边 `when` | Q3 两个答案；记录无法解释 skip |
| 把 n8n 的 item 二维数组搬进核心 | 单值/多值两套数据面；所有算子要重写 |
| 把任意 JS 作为表达式层 | 不可静态检查、不可跨宿主；R1 已论证只能白名单 |
| 把事件/人工任务塞进 `step` 的 `kind` | 图的语义与宿主设施混在一起；触发器应独立 |
| 「先做 B 的完整形态再补编辑器」 | 没有编辑器的格式没人用；编辑器是格式的一部分 |

---

## 9. 给 #675 的决策清单（带推荐答案）

> #675 是 grilling 票，本文不替它拍板；下面每条给「推荐 / 反方 / 影响面」，
> 便于 grilling 时逐条过。标 **新** 的是本文新增的问题。

| # | 问题 | 推荐 | 反方理由 | 影响面 |
|---|---|---|---|---|
| 1 | 首个兼容目标 | **先定内部映射模型（IR/中间表），n8n 作第一个适配器** | Dify DSL 小、更容易先做；n8n 节点多、映射复杂 | 若先做 Dify，映射模型会被 LLM 节点形状带偏；先做 n8n 能逼出通用边/循环模型 |
| 2 | 支持子集 | P0：线性边、if/else、值变换、只读 HTTP、元数据、报告；P1：错误边、loop、retry/timeout、credentials | 先做完整错误分支再做 loop | P0 不含 B 的 region；若选 A+，P0 的导入器直接产出 IR |
| 3 | 未知节点 | **占位 + fail-closed + 报告**（A：`when:false` 值节点；B：`opaque`） | 直接拒绝整份图更简单 | 占位让「形状」可保留；必须保证占位不执行、下游 join 改写、报告可定位 |
| 4 | 表达式翻译 | **白名单 + 拒绝**；只翻纯取值/比较/`$if`/`$default`/`$len` | 「尽力猜」能提高导入率 | 静默错译是唯一不可接受的失败模式；白名单要进测试 |
| 5 | 凭证 | **`$secret` 引用 + 声明 + provider**；导入时占位 | 先不做，等 secret 管理产品化 | 没有它，n8n/Dify/GHA 的写操作流程导入后不可用 |
| 6 | 导入 vs 双向 | **先单向导入**；导出后置且标保真度 | 双向能形成迁移闭环 | 导出会遇到「源格式表达不了 IR」的硬墙；先导入能验证映射 |
| 7 | 报告形状 | R1 §8.2 + `edges`/`fidelity`/`regions`；**同输入两次报告一致** | 报告只是辅助，不必严格 | 报告是「不静默猜」的唯一证据；也是验收对象 |
| 8 | 验收 | R1 的样例 + 金样例 run 记录 + `flow.validate` 全过 | 只要导入成功即可 | 「能加载」不等于「语义对」；必须有期望状态/输出 |
| 9 **新** | 分支表达：节点 `when` 还是边 | 选 A：保留节点 `when`，边条件编译进去；选 B/A+：边是唯一载体 | 节点 `when` 更简单；边更通用 | 若两边都留，Q3 两个答案；必须在 ADR 里写死 |
| 10 **新** | 循环体：子流还是区域 | 选 A：子流；选 A+：区域编译成内联子流；选 B：原生区域 | 区域更接近 Dify/n8n；子流已经能用 | 区域会引入内联子流/编辑器/GC；子流会限制单文件表达力 |
| 11 **新** | 错误 detail 的表达 | **`/error {class, detail}` 值面**；不支持结构化 payload | 只加 `detail` 字符串更省 | 结构化 payload 会把源格式的错误对象带进核心；先不做 |
| 12 **新** | 扩展通道 | **注释型与行为型分开**：A 用 `ext`；B 用 `extensions` + `requires`；行为型只能通过 target 能力 | 一个 `extensions` 自由字段最灵活 | 混合通道会让「未知字段」既可能是注释也可能是行为，无法安全判定 |
| 13 **新** | 事件触发器 | 选 A：不做（入口能力 + 外部调用）；A+/B：只做 `http` ingress，`bus` 后置 | 事件是通用工作流的标配 | 做事件 = 产品级 ingress/鉴权/背压；不做 = 兼容报告里永远有 `unsupported` |
| 14 **新** | 定位 | **先明确「复合服务」还是「工作流运行时」** | 可以先做 A 再看 | 这是所有其他决策的前提；A 与 B 的差异主要来自这里 |
| 15 **新** | 递归调用 | **先做图内自环 `iterate`**（线上 `when` + 节点 `until`/`max`）；需要子结果合并再做 `recurse`；互递归/树递归用跨 flow 递归组（§7.4.9） | 用 `loop` + 显式栈能表达，不必引入递归；自环与 `loop` 有重叠 | 自环 = 图内环，会打破「DAG 可证明」；`recurse` 要帧栈/恢复；需要明确 iterate/recurse 两种语义，不能混 |

**给 grilling 的一句话**：先回答 #14，再回答 #9/#10/#13/#15；#1–#8 在定位确定后大多有唯一答案。

---

## 10. 附录

### 10.1 术语

| 术语 | 含义 | 避免叫法 |
|---|---|---|
| **流定义（flow definition）** | 一份可加载的 JSON 文档；现有格式 = `{schema,id,version,desc,flow,layout}`，IR = `{ir,id,version,contract,interface,graph,...}` | 工作流文件、pipeline |
| **IR** | 方案 B 的通用定义格式；`ir: "flow/1.0"` 是格式版本 | DSL（Dify 的 DSL 是源格式） |
| **区域（region）** | 含 `body` 子图的节点；`sequence`/`parallel`/`map`/`loop` 四种模式 | 容器节点、子流程（子流程是跨定义的） |
| **边条件（edge condition）** | 边上的 `on`/`when`/`port`；方案 B 中它是唯一的条件载体 | 边谓词、边守卫 |
| **注释型扩展（annotations）** | `ext` / `extensions`：核心保证忽略、保留、不执行 | 扩展字段（会与行为型混淆） |
| **必选型扩展（requires）** | 声明「必须有这个语义扩展才能正确加载」；缺失即拒绝 | 插件依赖（那是实现依赖） |
| **占位节点（opaque）** | 导入时无法映射的源节点；能加载、不能执行、保留原始 payload | 空节点、no-op（n8n 的 `noOp` 是真节点） |
| **子流递归（subflow recursion）** | `subflow` 节点调用自己或互调；每次调用是 child run，由 flow 级 `contract.recursion` 声明度量/深度/调用数 | 多节点图内环、无限递归 |
| **自环递归（self-loop recursion）** | `recursion` 节点有一条边接回自己；线上 `when` 终止，节点内 `until`/`base` 终止；`iterate` 无栈、`recurse` 有帧栈 | 多节点环、无界递归、把树递归硬塞进单 self-edge |
| **保真度（fidelity）** | `exact` / `equivalent` / `approximate` / `placeholder` / `refused` 五级 | 兼容性（太泛） |
| **lowering（降级编译）** | 把 IR 编译成现有执行模型（边 → `when`、区域 → 内联子流） | 翻译（那是跨格式） |
| **内联子流（inline subflow）** | 由区域编译出的、不进入用户服务列表的内部复合服务 | 隐藏服务（会被误读为产品概念） |

### 10.2 现有字段与 IR 字段速查

| 现有（`flow` 段） | IR（方案 B） | 变化 |
|---|---|---|
| `steps[].id` | `graph.nodes[].id` | 同名；全局唯一 |
| `steps[].target` | `graph.nodes[].target`（`kind:"task"`） | 同名；目标选择仍靠注册表 |
| 子流（`target` 恰好指向流服务） | `graph.nodes[].flow`（`kind:"subflow"`） | 从「目标恰好是流」变成有类型的流引用；递归见 §7.4.9 |
| 无（`repeat` 的图内形态） | `graph.nodes[].kind:"recursion"` + self-edge | 自环 `iterate`/`recurse`；见 §7.4.10 |
| `steps[].needs` | `graph.edges[]` | 从字符串数组变成一等对象 |
| `steps[].when` | `graph.edges[].when` | 条件从节点搬到边 |
| `steps[].join` | `graph.nodes[].join`（`all/any/quorum/best_effort/no_failure`） | 同名；语义按 §7.4.3 |
| `steps[].input` → `steps[].output` | `nodes[].in` → `nodes[].out` | 改名；作用域按 §7.4.6 |
| `steps[].loop` / `repeat` | `region`（`mode:"map"` / `"loop"`） | 从调用策略变成区域 |
| `steps[].timeout/retry/gate/cache/stream` | `nodes[].policy` | 分组；字段与语义沿用 |
| `steps[].on_error` | `nodes[].on_error` | 只保留 `fail` / `continue` |
| `flow.triggers` | `interface.triggers` | 加 `event`；仍是宿主设施 |
| `flow.capability` | `contract` + `interface.capability` | 契约与入口分开 |
| `flow.const` | `const`（L0） | 常量留在文档层，不进图 |
| 无（`const` + `input`） | `contract.params` | 部署期参数是新增层；见 §6.1 的说明 |
| 顶层 `layout` | `layout` | 不变 |
| 无 | `extensions` / `requires` / `opaque` | 扩展与占位 |
| 无 | `contract.secrets` + `$secret` | 凭证引用 |
| 无 | `region` / `wait` | 子图与等待 |

### 10.3 未确认清单

| 项 | 状态 | 说明 |
|---|---|---|
| Dify 当前 DSL 版本号、容器节点在 DSL 里的父子键名 | **未确认** | 沿用 R1 §10.1；导入器实现前需再核一次 |
| Dify `retry_config` 字段形状 | **未确认** | 同上 |
| n8n `onError` 与 `continueOnFail` 同时存在时的优先级 | **未确认** | R1 §10.1；迁移按 `onError` 优先并报告冲突 |
| GHA `needs` 的 skip 传播逐字表述 | **未取到** | R1 §10.1；建议 #675 前再核 |
| Serverless / Open Workflow `use.extensions` 的 `extend/before/after` 逐字语义 | **已核（见 §4.1）** | 行为型扩展的设计不依赖它 |
| Node-RED `wires` 的二维数组字面形状 | **推断** | 补充调研笔记；不影响本文结论（只用「多输出端口」这一层） |
| 四个补充产品是否都没有「预算」原语 | **推断** | 基于官方文档检索；「没有」难被证实 |
| 本文的方案编号（A/A+/B）与票号 | — | 只是本文的叙述编号，不是仓库术语 |

### 10.4 来源

**仓库内**
- [R1：主流工作流格式与核心语义对照（n8n / Dify / GitHub Actions）](2026-12-07-flow-format-compatibility.md)
- [docs/flow-semantics.md](../flow-semantics.md)、[docs/flow-expressions.md](../flow-expressions.md)、
  [docs/flow-subflows.md](../flow-subflows.md)、[docs/flow-streams.md](../flow-streams.md)
- [ADR-0052：flow 是复合服务](../adr/0052-flow-is-a-composite-service.md)、
  [ADR-0055：journal 是权威](../adr/0055-flow-journal-is-the-authority.md)、
  [ADR-0044：子流准入与深度](../adr/0044-subflow-admission-and-depth.md)、
  [ADR-0046：值节点](../adr/0046-value-nodes.md)
- 源码：`src/orchestrate/model/{flow,step,fanin}.rs`、`src/orchestrate/check/{parse,dag,expr,mapping,budget}.rs`、
  `src/orchestrate/ops/run/{schedule,dispatch,retry}.rs`、`src/supervise/model/definition.rs`

**外部（访问日期 2026-12-07；完整列表见 R1 §10 与本文各节 URL）**
- n8n：`packages/workflow/src/interfaces.ts`、[Execution order](https://docs.n8n.io/build/flow-logic/understand-execution-order.md)、
  [Merge](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.merge.md)、
  [Loop Over Items](https://docs.n8n.io/integrations/builtin/core-nodes/n8n-nodes-base.splitinbatches.md)
- Dify：[Key Concepts](https://docs.dify.ai/en/learn/key-concepts)、
  [Export and Import Apps](https://docs.dify.ai/en/self-host/use-dify/workspace/export-import-apps.md)、
  [Iteration](https://docs.dify.ai/en/self-host/use-dify/nodes/iteration.md)、
  [Loop](https://docs.dify.ai/en/self-host/use-dify/nodes/loop.md)
- GHA：[Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)、
  [Expressions](https://docs.github.com/en/actions/reference/workflows-and-actions/expressions)、
  [Reusing workflows](https://docs.github.com/en/actions/how-tos/reuse-automations/reuse-workflows)
- 声明式规范：[Open Workflow Specification 1.1.0](https://open-workflow-specification.org/)（[dsl.md](https://github.com/open-workflow-specification/specification/blob/main/dsl.md)、
  [dsl-reference.md](https://github.com/open-workflow-specification/specification/blob/main/dsl-reference.md)、
  [schema](https://open-workflow-specification.org/schemas/1.1.0/workflow.yaml)、
  [升级指南](https://github.com/open-workflow-specification/specification/blob/main/docs/upgrade-to-1.1.0.md)）；
  [ASL 规范](https://states-language.net/spec.html)、
  [Step Functions 状态机结构](https://docs.aws.amazon.com/step-functions/latest/dg/statemachine-structure.html)；
  [Argo Workflows 文档](https://argo-workflows.readthedocs.io/en/latest/workflow-concepts/)；
  [GHA Workflow syntax](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-syntax)
- 持久执行：[Temporal workflow definition](https://docs.temporal.io/workflow-definition)、
  [patching](https://docs.temporal.io/patching)、[failures](https://docs.temporal.io/references/failures)、
  [Airflow tasks](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/tasks.html)、
  [Airflow DAG bundles](https://airflow.apache.org/docs/apache-airflow/stable/administration-and-deployment/dag-bundles.html)、
  [Camunda incidents](https://docs.camunda.io/docs/components/concepts/incidents/)、
  [Camunda process instance migration](https://docs.camunda.io/docs/components/concepts/process-instance-migration/)、
  [ASL error handling](https://docs.aws.amazon.com/step-functions/latest/dg/concepts-error-handling.html)
- 表达式与扩展：CEL（[langdef](https://github.com/cel-expr/cel-spec/blob/master/doc/langdef.md)、
  [cel.dev](https://cel.dev/)）、[JSONPath RFC 9535](https://www.rfc-editor.org/rfc/rfc9535)、
  [JMESPath spec](https://jmespath.org/specification.html)、[JSONata guardrails](https://docs.jsonata.org/guardrails)、
  [JSON Schema 2020-12](https://json-schema.org/draft/2020-12/json-schema-core)、
  [K8s CRD](https://kubernetes.io/docs/tasks/extend-kubernetes/custom-resources/custom-resource-definitions/)、
  [BPMN 2.0 XSD](https://www.omg.org/spec/BPMN/20100501/Semantic.xsd)、
  [Open Workflow dsl](https://github.com/open-workflow-specification/specification/blob/main/dsl.md)
- 其他产品：[Node-RED docs](https://nodered.org/docs/)、[Kestra docs](https://kestra.io/docs)、
  [Windmill docs](https://www.windmill.dev/docs)、[Prefect docs](https://www.prefect.io/docs)

---

## 11. 变更记录

- 2026-12-07：补「递归」一等能力设计：§7.4.9 跨 flow 递归组（`contract.recursion` +
  `subflow` + SCC/基例 + 度量/深度/调用数 + child-run 帧）；§7.4.10 图内自环
  （`recursion` 节点 + self-edge，`iterate` 无栈 / `recurse` 帧栈）。明确多节点图内环与
  无界递归不做，并将 §9 决策 #15 更新为「先做自环 iterate」。
- 2026-12-07：首版。抽取 n8n/Dify/GHA 的 12 项共能力（10 项完整 + 2 项形态不同）与
  3 个分歧轴；给出七个结构性缺口；提出方案 A（演进，A1–A6）、方案 B（IR，L0–L2）与
  推荐路径 A+（B 的格式 + A 的引擎）；附 #675 决策清单（14 项）与术语/字段速查。
  补充调研四条腿：声明式规范（Open Workflow 1.1 / ASL / Argo / GHA）、持久执行
  （Temporal / Airflow / Camunda+BPMN / Step Functions）、表达式与扩展机制、四个非三巨头产品。

---
