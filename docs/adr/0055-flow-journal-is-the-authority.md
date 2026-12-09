# flow 的持久状态是 journal，不是 checkpoint

## Status

Accepted（2026-12-07，#669）。扩展 [ADR-0052](0052-flow-is-a-composite-service.md)
（其定位由 [ADR-0056](0056-flow-is-a-workflow-ir.md) 取代；本 ADR 的 journal 权威继续有效）；
取代 [flow-semantics](../flow-semantics.md) §10 的 checkpoint/resume 契约，以及 #625
「loop/repeat 不作恢复点」的限制。本文是 v3 的目标契约：journal store/reader 见
#691；引擎接线（启动恢复、未知 in-flight 分流、`flow.recover`、通知 outbox、
`flow.runs.compact`）由 #692 落地；loop/repeat 的 per-item/per-round journal、
恢复与 `flow.resume` / `flow.replay` 由 #693 落地。`main` 上的 run 行为已切到
journal（同一 run 跨重启继续，loop 从第一个未完成 item 继续）；v2 checkpoint 的恢复
路径只剩单元测试在用，由 #695 删除。

## Context

v1/v2 的持久状态是：

- run 记录只在入队、开始、控制动作与终态等少数点写盘，运行中的权威状态在内存；
- `flow_checkpoint` 默认关；开着时每个 step 落一个 checkpoint 文件；
- daemon 重启把 `queued` / `running` / `paused` 一律标 `failed`；
- `flow.resume` 只能从**已结束** run 的 checkpoint 生成新 run；loop/repeat 不是
  恢复点；
- pending 通知在重启时标 `failed`，不重发。

P1（[#673](https://github.com/webxxxxx/plugin-manager/issues/673)）用一次性 spike
验证了 journal + snapshot：1000 项 loop 的恢复约 10 ms；代价是写入放大。G2
（[#677](https://github.com/webxxxxx/plugin-manager/issues/677)）据此定了恢复语义、
操作员动作与重放边界。

## Decision

### 1. 一个权威：journal

- 每条 run 一个或多个 append-only segment：`<data>/flow-runs/<run-id>.journal.<first_seq>.jsonl`
  + `journal.meta`；compact 时新增 segment、删旧段；
- step 的输入/输出写内容寻址 blob，journal 只存 `sha256:` 引用；
- `<run-id>.json` 是从 journal 重建的**只读快照**，服务列表/UI/审计；不是第二份真相；
- 新 run 不再写 `<data>/flow-checkpoints/`；旧目录不迁移、不读、不自动删；
- `flow_checkpoint`、`flow_checkpoint_max`、`flow_checkpoint_keep_days` 配置删除；
  `flow.checkpoints` / `flow.checkpoint.clean` 管理工具删除。

默认不做历史兼容：旧 checkpoint 不导入，旧 run 不再可 resume。需要时由用户在
仓库外自行归档。

### 2. run 身份与恢复

- 重启后**同一 run 继续**，run id 不变；不把 `queued` / `running` / `paused` 标 failed。
- 启动分流：
  - `queued`：重新入队；
  - `paused(gate)`：恢复暂停，等 `flow.approve`；
  - `paused(interrupted)`：等 `flow.recover`；
  - `running`：按 §5 的未完成 step 策略处理。
- `flow.resume` 只用于**已终态 run 的重跑**，产出新 run（`resumed_from`）；同一 run 的
  继续不叫 resume，叫「恢复」。
- `flow.approve` 仍只服务 gate；不拿它裁决未知副作用。

### 3. 事件

每行一个 JSON：

```json
{"v":1,"seq":12,"at":"2026-12-07T00:00:00.000Z","type":"step.dispatched",
 "run":"r-...","step":"fetch","attempt":1,"item":null,
 "target":"url.get","call":"c-7","input":"sha256:...","revision":"sha256:..."}
```

| 事件 | 关键字段 | 写入点 |
|---|---|---|
| `run.queued` | input、trigger、flow revision、binding、父 run/step 与 `(attempt, item, round)` 坐标 | 入队、返回 run id 前 |
| `run.started` | — | 开始调度 |
| `step.admitted` | join、needs 终态、when | 准入判定后 |
| `step.dispatched` | target、attempt、item、round、input、call id、capability version、revision、预分配的 child run id | `invoke` 前 |
| `step.completed` | state、output、class、detail | 调用完成后 |
| `step.settled` | 终态、output、cached/resumed | 写回 run 记录/预算后 |
| `gate.paused` / `gate.approved` | note | gate 进入/批准 |
| `run.paused` / `run.resumed` | reason、from | 暂停/恢复 |
| `step.recovery_decided` | retry/fail/success、output、note | `flow.recover` |
| `run.finished` | state、error、succeeded 的 reply blob | 终态 |
| `notification.queued/sent/failed` | target、state | 通知 |
| `output.pruned` | scope、step、item、output、reason | 保留策略删除 |
| `journal.truncated` | from、to | compact 删旧段 |

大对象不进 journal；`step.completed` / `step.settled` 的 output 是 blob 引用。
单 run 的保留上限是策略（§10），不是硬 50,000；超限按 `on_exceed` 处理，不静默丢。

### 4. fsync 与批处理

- 强制 fsync：`run.queued`（返回 run id 前）、`step.dispatched`（`invoke` 前）、
  `step.completed`（结算/下一次派发前）、`run.finished`（通知前）、
  `notification.queued`（发送前）、`gate.paused` / `gate.approved`（暂停/批准前）、
  `step.recovery_decided`（派发/结算前）。
- `flow_journal_fsync = event | tick`：
  - `event`：每个强制事件 fsync；
  - `tick`：同一 tick 的强制事件 append 后一次 commit，commit 必须在 invoke / ack /
    外部可见动作之前。
- 默认 `tick`；`event` 留给测试、排查和 tiny 档。
- journal 写失败 fail closed：不派发，run 进 `paused(reason: storage)` 或 failed；
  不能沿用 checkpoint 的 best-effort。

### 5. 未完成 step 与未知副作用

一次调用的生命周期是 `intent → send → accept → execute → completion`。只有
`step.dispatched`、没有 `step.completed` 的 step 是**未知**。

| 契约 | 动作 |
|---|---|
| `effect: Read` | 自动重试 |
| `effect: Write` + `idempotent: true` | 带 idempotency key 自动重试 |
| `effect: Write` + `idempotent: false` | 暂停同一 run（`paused` + `pause_reason: interrupted`） |
| 契约缺失 / 目标消失 | 暂停同一 run |
| subflow step 已派发、child 已终态 | 把 child 当已到达的 reply 结算父 step（成功走 output 映射，失败按失败表）；不重派。见 [flow-subflows.md](../flow-subflows.md)「崩溃恢复」 |
| subflow step 已派发、child 还活着 | reattach：父 run 保持 Running、记住 child id，child 终态后同一 tick 结算 |
| subflow step 已派发、child 从未创建 | 用同一个 child id 重派，不新增 attempt |
| subflow step 已派发但读不回 child（reply blob 缺失/prune），或 journal 没有 child 绑定（旧记录） | 暂停同一 run 等 `flow.recover`；`--retry` 对已有 child 绑定的 step 返回 conflict |

每流可有 `recovery: auto | pause | fail` 覆盖默认；默认 pause，与 ADR-0052
「副作用不可撤销」一致。

**v4 落地（#820）**：根 run 与子 run 都在写 journal **之前**把文档冻结在
`<journal-root>/<run>.flow.json`，子 run 的 `run.queued.parent` 记父 run id
（根 run 不写），并另写 `<run>.parent` 旁注（compact 折叠 `run.queued` 后仍在；
本票之前的旧 journal 没有它，恢复才退回 run id 父前缀）。daemon 重启时
`FlowRuntime::recover` 只接根 run；子 run 不单独起 worker，由父 run 的引擎按
暂停坐标打开并驱动，避免与父 run 双写同一份子 journal。

- **reattach**：父 run 在 subflow 节点 in-flight 时崩溃，恢复按
  `<父 run>.<节点事件>.<attempt>.<子 flow>` 定位已存在的 child run；还在就继续
  驱动/保持暂停路由，终态就按 reply 结算父节点，不新开 attempt、不重派。
- **孤儿**：父 run 已终态或不存在时，`recover` 把仍在跑的子 run 落
  `failed(parent_gone)`（`paused`/有在飞节点的先补 `run.resumed` + 逐节点
  `node.failed`），否则会永远 queued/running、`clear` 清不掉。
- 定义在子 run 起跑后被改/删也不影响恢复——父 run 用快照编译，不再读当前
  `flows/` 的定义；快照损坏 fail closed，不回退当前定义。

### 6. 操作员恢复

新命令：

```
flow.recover <run> [--step <id>] [--item <n>] --retry | --fail | --success
             [--output <json>] [--note <text>]
```

- `--retry`：重新派发未知 step/item（至少一次）；派发前写 `step.recovery_decided{retry}`。
- `--fail`：把 step 结算为 failed（detail = `interrupted, recovered by operator`）；
  run 按既有 `on_error` / join 走。
- `--success`：必须带 `--output`（显式 `null` 可），值是这一步的 **mapped output**
  （下游 `/steps/<id>/output` 直接看到的值），不再跑 `output` 映射；journal 记
  `step.recovery_decided{success}` + `step.completed{succeeded, operator:true}`。
  不允许无 output 的假成功。
- 默认处理所有未知 step；`--step` / `--item` 用于并行分支逐项裁决。
- `flow_pause_timeout_secs` 继续管超时；默认 0 = 一直等。

### 7. 重放

- **audit replay**：`flow.replay <run>` 只读返回时间线（事件、step 输入/输出摘要、
  attempt/item/class/detail），不调用能力。
- **result replay**：`flow.resume <run> --from <step|step#item>` 用记录的上游输出重跑
  下游；产出新 run。`--from step#item` 的 item 必须小于 loop 元素数（`#len` 越界）；
  resume 的 loop 种子校验或最终 record 写入失败时，刚提交的 run 必须从
  `runs` / queue / record / journal 撤销，不留可执行的新 run；撤销失败返回 `Internal`
  并记日志，不静默（#701）。
- **verify replay**：用记录的输入重算 `input`/`output` 映射，与记录摘要比较；不一致
  报 `replay drift`。
- **不做 deterministic replay**：表达式封闭确定性，插件副作用不可重放；记录结果即可。
- 已 prune 的输出，重放/重跑需要时显式报 `output_pruned`，不静默 null。

### 8. 保留与 prune

> v4 的保留/prune 契约见 [ADR-0065](0065-flow-control-plane-runtime.md) §14：
> 迭代构造覆盖 map 每项、loop 每轮、recursion 的 iterate 每轮 / recurse 每帧，
> 顺序是「包装节点结算 → prune → 边界判定」。本节保留 v1/v3 的 loop item 语义
> 与当时的决策背景。

- **执行中**：每个 loop item 的 mapped output 写 blob + journal；snapshot 只存状态位，
  不复制 per-item outputs。
- **迭代边界**：成功迭代构造的 item outputs 按 `loop_items = all | failed | none`
  处理，默认 `failed`（删成功项、留失败/被容忍失败项）；失败项始终保留。失败
  item 没有 mapped output（输出位是 null），所以 `failed` 与 `none` 在 blob 层面
  一致；`none` 表示显式不要任何 item 结果。v1/v3 只有 loop 轮次算 item；v4 的
  map / recursion 帧同样适用，见 ADR-0065 §14。
  item output 的唯一消费者是 loop step 自己的 output 映射，不需要引用计数。
- **run 终态**：step output 按 `step_output = keep | drop` 处理；成功 run 默认
  `keep`，失败/取消默认 `keep`。删除顺序是 run 终态 → entry reply / notification →
  retention sweep → blob GC。
- **配置**：全局默认 `flow_retention_loop_items = all | failed | none`（默认
  `failed`）、`flow_retention_step_output = keep | drop`（默认 `keep`）；流级
  `flow.retention { loop_items, step_output }`、step 级 `retention` 对象覆盖，
  默认值来自全局配置。`flow_retention = off` 是调试用的 no-prune 总开关
  （磁盘会持续增长）。
- **不做引用计数表 / consumer 图 / liveness 表 / 生产 pin**。debug session 自己持
  fixture，或用 `flow_retention = off`。
- `output.pruned` 只做逻辑删除；journal 保留，blob 由 store 的 GC 回收。GC 每次扫
  journal/snapshot，把引用归到 `(step, item)` 或「永不 prune」（输入、通知参数、
  记录文件），只有 owner 被 prune 的 output 引用才算死；因此跨 scope 共享的内容
  不会被一个 scope 误删，也不需要持久化引用计数。
- 成功 run 的 step output 已 prune 时，`flow.resume --from` 需要它则拒绝
  `output_pruned`；失败 run 默认保留。

### 9. 嵌套

- v3 只支持 **subflow 嵌套**：outer loop step 调 child flow，child flow 内再 loop；
  child run 有自己的 journal/retention，父只保留 child run 的 output。
- 同一 flow 内的嵌套 loop 不做（G7 #689 已关，Out of scope）；不做跨 child run 的
  per-item 级联 prune。
- 需要重开时，触发条件是：outer item 数很大且 child-run 开销实测不可接受、必须共享
  `/item` scope、或必须内层边界 prune。

### 10. 上限、压缩与保留

- 上限是策略，不是硬 50k（`svcd.conf` 是扁平 `key = value`，不写 JSON 对象）：

  ```ini
  flow_journal_fsync = event | tick          # 默认 tick
  flow_journal_max_events = 50000            # 0 = 不限
  flow_journal_max_bytes = 67108864          # 0 = 不限；只算 journal segments，不算 blob
  flow_journal_on_exceed = compact | pause | fail   # 默认 pause
  ```

  - 两个阈值先到先触发；计数在 compact / segment 切换后按保留段重算。
  - 默认 `on_exceed = pause`。
- **`pause`（默认）**：在下一次安全边界（step 或 loop item settle 后）进入
  `paused(reason: journal_limit)`；不丢事件；允许当前 in-flight 批次少量溢出。
  暂停**不会自动放行**：重启恢复、普通 `drive`、甚至提高上限配置都不会让它继续
  （重启后仍停在 `paused`），恢复只经 `flow.runs.compact`（压缩 journal 后继续）；
  `flow.runs.continue` 对 `journal_limit` 等价于 compact+continue，与 `manual`
  暂停的「清令牌继续」共用同一个控制入口。
- **`compact`**：在安全边界写 snapshot（正常 step 边界；大 loop 允许 item 边界，
  这是 compact 的例外），切新 segment，删掉 snapshot 之前的 segment；写
  `journal.truncated{from,to}`。replay 在缺口处显式提示；`flow.resume` 从
  snapshot 继承被删区间里的 step/item output，已 prune 的输出仍拒绝
  `output_pruned`；不删未 snapshot 的尾部。
- **`fail`**：终态失败，保留 journal 现场，不删。
- 分段是硬要求：单文件 append-only 不能安全删前缀；用
  `<run>.journal.<first_seq>.jsonl` + `journal.meta`。
- 保留：终态 run 整体跟随 `flow_runs_keep_days`；压缩与 retention 是两件事。
- snapshot 正常在 step 边界；mid-loop 用紧凑状态（状态位 + output 引用），
  2-bit bitmap 是二级优化，不是 v3 必需。

### 11. 当前实现与迁移

- 本 ADR 是目标契约。实现票见 spec
  [#690](https://github.com/webxxxxx/plugin-manager/issues/690)：store/reader 是
  #691；引擎接线与 run 行为切换是 #692（已落地）；loop item 级重放、`flow.replay`
  与 `--item` 是 #693（已落地）；retention/prune 是 #694（已落地）；删除 v2
  checkpoint 是 #695（已落地）；compact 后从 snapshot 继承 step/item output 是
  #697（已落地）。
- 不迁移旧 checkpoint；旧 `flow-checkpoints/` 不读不写，由用户自行归档/删除。
- 已删除 `flow_checkpoint` / `flow_checkpoint_max` / `flow_checkpoint_keep_days`；
  新增 `flow_journal_fsync` / `flow_journal_max_events` / `flow_journal_max_bytes` /
  `flow_journal_on_exceed` 与 `flow_retention_*`。
- `flow.resume` 语义收窄为「已终态 run 的重跑」；新增 `flow.recover` / `flow.replay`。
- `flow.checkpoints` / `flow.checkpoint.clean` 已删除；`flow.runs` / `flow.run` 仍可用。

## Consequences

- `flow` 的持久状态从「可选 checkpoint」变成「必开 journal」；所有 run 都有恢复/审计
  时间线，但写入放大约 2–4 事件/step。
- 上限默认 `pause`：存储有界，但超限 run 会停下等人工 `flow.runs.compact`（提额
  不会自动放行已暂停的 run）；`compact` 是显式选择，审计会留 `journal.truncated`
  缺口标记。
- `flow.resume` 不再用于同一 run 的继续；控制面多了 `flow.recover`，语义更清楚。
- `flow-semantics` §10 的 checkpoint 模型、§14 的 loop/repeat 限制、§12 的嵌套边界
  全部改写。
- 测试必须覆盖 kill -9 矩阵（intent 后、send 后、completion 后、snapshot 后）与
  `event`/`tick` 两种 fsync；跨平台文件 I/O 分别验证。
- **不留两套实现**：新逻辑落地后，v2 checkpoint 的代码、配置、管理工具、控制台与测试
  同步删除；不保留 feature flag、双写或影子路径。旧 checkpoint 文件不迁移。
- 实现前，`main` 的 v2 checkpoint 行为不变；文档以本文为目标契约。

## References

- P1 原型：[#673](https://github.com/webxxxxx/plugin-manager/issues/673)，分支
  `feat/673`（throwaway）。
- R2 研究：[2026-12-06-flow-durable-execution.md](../research/2026-12-06-flow-durable-execution.md)。
- G2 决策：[#677](https://github.com/webxxxxx/plugin-manager/issues/677)。
- 语义契约：[flow-semantics.md](../flow-semantics.md) §10。
