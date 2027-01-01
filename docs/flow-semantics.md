# 流（flow）语义：v4 运行时

> 状态：**v4（`flow/2.0`）**。v1 执行器、`flow.steps` 文档、v1 编辑器与 v1 控制方法已在
> #726 删除；本文只描述仓库里现存的实现。设计决定见 [ADR-0057](adr/0057-flow-v4-is-a-clean-rewrite.md)、
> [ADR-0058](adr/0058-capability-router.md)、[ADR-0061](adr/0061-human-wait-and-recovery.md)、
> [ADR-0065](adr/0065-flow-control-plane-runtime.md)。

## 0. 一句话

flow 是一份 `flow/2.0` 工作流定义：加载期校验并编译成 Plan，运行期每条 run 一条线程推进，
**journal 是唯一权威**；run 不是注册表里的服务，没有复合入口、没有 launcher、没有监督槽。

## 1. 文档与定义

- 定义存 `<data>/flows/<id>.json`，`ir` 必须是 `flow/2.0`；其余文档明确拒绝（不转换、不迁移）。
- 顶层：`ir` / `id` / `version` / `meta` / `contract` / `interface` / `const` / `graph` /
  `extensions` / `requires` / `bindings`（可选，定义自带固定绑定）/ `layout`。
- 节点 `kind`：`task`（`uses` 调用）、`activity`（根 run 顶层平铺图里的 durable
  activity，见 §4.2）、`value`（只求值 `out`）、`region`（子图 / loop）、`subflow`、
  `recursion`、`human`、`wait`、`opaque`（编辑器保留未知节点）。
- v4 编辑器已收录 `activity` 节点：节点面板可添加，检查器提供 `uses` / `in` /
  `out` / `policy`（仅 `timeout_secs` / `retry`），画布与运行图使用「持久活动」标签。
  region body 内的 activity 由编辑器与 `flow validate` 同码 `flow.activity.region`
  拒绝；activity 的 `cache`/`gate`/`stream` 由编辑器与后端同码 `flow.activity.policy`
  拒绝；控制台运行页显示 `parked`（「等待 Worker/请求」）并允许取消。
- `task.uses` 是 `<capability>@<major>`；`bindings` 在 run 起点解析成 provider 并写进
  `run.bound`，飞行中不替换。应用 flow 可以把 `uses → provider` 固定写在顶层
  `bindings` 里（加载期按 `flow.bindings` 校验必须恰好覆盖所有 `uses`）：这种 flow
  起 run 可省略客户端 `bindings`，普通 flow 仍维持显式绑定（#953，契约见
  [run-contract.md](run-contract.md)）。
- `layout` 只给编辑器，不参与语义；保存定义时它计入 revision。

## 2. 加载、校验与编译

1. 解析 + schema 校验（`flow.def.validate`）；未知字段拒绝。
2. 部署档检查：`contract.limits` / `contract.requirements` 超当前档位拒绝；节点数
   不再按部署档限制。
3. 编译 DAG：边决定依赖，`join` / `on_error` / `region` 的形状在这里确定；输出 Plan
   （`order` / `roots` / `hash`）。

`flow validate` 与 HTTP `POST /api/v1/flows/validate` 都只做这三步；`flow upsert` 通过后
原子替换文件并让调度器重扫。

`activity` 的 `policy` 只允许 `timeout_secs` 与 `retry`；`cache`/`gate`/`stream` 在加载期
以 `flow.activity.policy` 拒绝。activity 出现在 `region` body 中（含其嵌套 region/recursion）
在加载期以 `flow.activity.region` 拒绝；节点 `uses` 绑定到 `stream: true` provider 时，引擎
在派发前以 `activity_stream_unsupported` 拒绝该 run，且不创建 WorkUnit/Attempt；子 run 或根
run 的 recursion body 运行到 activity 时以 `activity_nested_unsupported` 失败。

### 2.1 校验规则两端同源与离线回退（#873）

编辑器保存前会在本地跑同一套映射规则（`src/assets/console/modules/editor-v4/mapping.js`）。
后端是权威：daemon 用 registry 投影出的能力目录（`/api/v1/flows/targets` 同一份数据）
经 `loader::validate_with_capabilities` 执行 `src/flow/validate/` 里的规则，两侧的
`code` 与 `path` 完全相同（映射问题用 `flow.mapping.*`，节点引用可见性沿用
`flow.pointer`）。`flow.pointer` 只检查真正的指针位置，即 `$from` / `$exists` 的
操作数（嵌在 `$if` / `$default` 等分支里也一样）；普通字符串常量即使以 `/nodes/`
开头也不是指针，不会报悬空（#887）。没有能力目录的路径（单测、CLI）退化为只查
文档自声明 schema 能覆盖的部分。

- 在线：文档内容指纹变化后 debounce 400 ms 调 `POST /api/v1/flows/validate`，用后端
  返回的 `issues` 替换本地问题列表（`validationSource = "remote"`）；过期响应按递增
  `seq` + 指纹丢弃。
- 离线：请求失败时保留本地结果，并在问题面板标注「离线：本地规则」
  （`validationSource = "offline"`）；没有注入 transport 的宿主（单测、无 daemon）
  直接用本地规则（`"local"`）。
- 保存路径仍先看当前问题列表，有 issue 时不发 PUT。
- 本地校验器**不删除**：它是离线回退，不是第二套权威。
- 两端用共享夹具 `tests/fixtures/validation-aligned.json` 双向断言同一组
  `code @path`（排序后比较）；Rust `flow::validate::mapping::tests` 与
  `tools/check-flow-editor-v4.mjs` 各读一次，任何一侧单独改规则都会红。

## 3. run 状态

| 状态 | 终态 | 含义 |
|---|---|---|
| `queued` | 否 | 已受理，等并发名额 |
| `running` | 否 | 正在派发 / 结算节点 |
| `paused` | 否 | `pause_reason` 为 `gate` / `wait_input` / `wait` / `interrupted` / `manual` / `journal_limit` |
| `parked` | 否 | 停在 durable activity 上，图线程已退出；无 `pause_reason` / `wait_id`，等 Worker 结果 |
| `succeeded` | 是 | 所有可达节点结算且 run 没有被 `on_error: fail` 判失败 |
| `failed` | 是 | 有不可容忍的失败 |
| `cancelled` | 是 | 被 `flow.runs.cancel` 或父 run 级联取消 |

节点状态：`started` / `succeeded` / `failed` / `skipped` / `pending`（operator retry 等下一次派发）/
`cancelled`。`partial` 是 run 的记录标志，表示存在被 `on_error: continue` 容忍的失败，不是终态。
activity 节点在 `parked` 期间保持 `started`，Worker 结果回到协调器后由恢复线程结算一次。

## 4. 暂停与恢复入口

| `pause_reason` | 恢复动作 |
|---|---|
| `gate` | `flow.runs.approve <run> <wait_id>` |
| `wait_input` | `flow.runs.submit <run> <wait_id> --values JSON` |
| `wait` | `flow.runs.signal <run> <wait_id> --payload JSON`，或到期自动继续 |
| `interrupted` | `flow.runs.recover <run> <node> --action retry\|fail\|success [--output]` |
| `manual` | `flow.runs.continue <run>` |
| `journal_limit` | `flow.runs.compact <run>`（压缩 journal 后继续；`flow.runs.continue` 等价于 compact+continue） |
| `failed`（终态） | `flow.runs.retry <run> <node>`：从顶层失败节点继续同一条 run，下游重跑，已成功节点不重跑 |

`wait_id` 是一次性令牌（`<node>#<attempt>`，gate 是 `<node>#gate`）：首次提交获胜，
已消费令牌（`closed_waits`）重复投递按幂等返回当前视图（HTTP 200），未知/不属于当前
暂停的令牌报冲突；合法提交仍回 202 异步接受，人工表单/wait 显式 schema 校验失败在
控制面同步回 400 + `{error:{code,path,message}}`（HTTP 与引擎共用 `flow::wait::check`
与 `flow::form::check_input`，#953，详见 [run-contract.md](run-contract.md)）。操作员
暂停只停新派发，已派发调用照常收尾；继续不重跑已完成节点。所有暂停在 daemon 重启后
保持 `paused`，仍可继续。

`human.display` 是「字段名 → 表达式」映射，能力与其它映射一致（可引用 `/nodes/<id>/out`、
`/input`、`/params`、`/const` 与当前帧），但没有 `/reply`。引擎在 human 暂停前求值并写进
`run.paused.display` / run 视图的 `display`；审核页按字段名只读展示，不进入提交表单，
继续后清掉。求值失败按节点的 `eval_failed` 失败；字段名不能为空。显式 `display` 优先于
控制台的自动展示。

控制台在暂停面板与运行图的节点输入页按起跑文档快照的入边展示当前暂停节点的**直接上游结果**：
来源是 run 视图里已执行节点的输出（沿用 preview/blob/error 投影），只读、不进入表单
schema、不参与求值，也不改变 journal。`human` / `wait` 没有 `in` 映射，未声明 `display` 时
操作员仍能看到直接上游节点的结果；`extensions` 仍是注释型元数据，不承担输入或展示语义。
文档层 `meta.desc` 是 flow 描述；每个节点还可写 `desc`（展示说明，不参与执行，也不进内容
哈希）。控制台暂停面板与继续弹框的标题优先显示暂停节点的 `desc`，没有则显示节点 id；
继续表单的字段标签只显示 schema 的 `title` / `description`，缺省时才退回字段名。

**定时等待的投影**（#861）：只有 `for.duration_ms` 的 `wait` 到点由 worker 自己接着跑，
既没有表单要填，也没有人能「继续」它——journal 里它仍是 `paused(wait)`（重启后靠这个暂停
状态重新武装唤醒），但控制台与接口（`flow.runs.get` / `flow.runs.list` / SSE 快照）把它报成
`running` + `deadline_ms`（到点时间）。否则一秒一轮的循环会让列表在「运行中 ↔ 暂停」之间
反复跳。带 `signal` 的 `wait` 仍按 `paused` 上报，等 `flow.runs.signal`。

`failed` 是终态，唯一的恢复入口是 `flow.runs.retry`：只接受**顶层**失败节点，沿顶层图
出边可达的下游节点重置为 `pending` 后重新派发，已成功节点保持 seed 不重跑；嵌套 loop/region
内的节点暂不支持（事件 id 带前缀，明确拒绝）。投影把 `run.retried` 写成 `failed → running`，
清掉 error 与 finished_at，worker 从 `pending` 节点继续。

`wait` 暂停时，若节点声明了显式 `form.schema`（仅 `for.signal` 支持，复用
`human.form.schema` 子集，见 [editor-descriptor-contract.md](editor-descriptor-contract.md)），
`run.paused` / 视图的 `form` 携带它，signal payload 按它校验，`signal_schema`
不再推导；未声明时 `signal_schema` 由引擎从文档里所有
`/nodes/<wait 节点>/out[/<字段>]` 引用推导（#828）：字段树是
`{"type": "object", "properties": ...}`，控制台按它渲染 payload 表单，字段值按 JSON
解析；没有下游引用时为空，控制台保留裸 JSON 输入。显式 `form.schema` 在加载期
与 run 起点按共享表单子集校验，不支持的断言关键字在 `flow validate` 就带路径
拒绝；未声明时推导出的 `signal_schema` 直接由引擎生成使用。

### 4.1 暂停回调 `on_pause`、`/run_id` 与事件信箱（票 06）

`human` 与 `wait(for.signal)` 节点可声明 `on_pause: {uses, in}`：`run.paused` 事件 commit
之后、引擎返回暂停视图之前，宿主调用一次 `uses` 能力（固定在 `bindings` 里解析；`in`
是按当前作用域求值的对象映射，可引用 `/run_id` 等）。调用输入是 `in` 的求值结果再叠加
宿主注入的暂停上下文：`{run_id, wait_id, node, attempt, resume_action, form, display}`；
`form`/`display` 没有时为 `null`。`resume_action` 对 human 是 `submit`，对 signal wait 是
`signal`。回调必须轻量（不要做 git 提交/LLM），宿主给 5s 协作式预算；**失败只记日志、
不重试、不影响暂停**。`on_pause` 只支持根 run 自身节点（子流/子 run 的节点跳过）；回调
失败/重启丢失不补发。旧宿主会把 `on_pause` 当未知节点字段拒绝（fail-closed）；它是
flow/2.0 的向后兼容扩展，不提高 IR 版本。

`/run_id` 是表达式根，值为当前 run 的 id（字符串，无子路径），见
[flow-expressions.md](flow-expressions.md)。

`wait(for.signal)` 除了用 `wait_id` 定向投递（`flow.runs.signal {id, wait_id, payload}`，
兼容 `chat.notify`）外，还可以按信号名投递到 **per-run 持久事件信箱**：
`flow.runs.signal {id, name|signal, key?, payload}`（缺省从 `payload.signal` 取名字、
`payload.key` 取 key；`svcd.flow_run_signal` 同形）。语义：

- 早到不丢：run 尚未到达等待节点时事件入信箱（journal 事件 `signal.queued` / `signal.consumed`，
  重启从 journal 恢复），FIFO；到达同名等待时直接消费，不再暂停；
- 暂停在同名 signal 等待上时立即校验并消费（校验失败返回错误、不消费）；等待超时可用
  `timeout_secs`（仅 `for.signal`），到点节点以 `timeout` 失败；
- `key` 在整个 run 生命周期内去重（重复 key 幂等返回当前视图，终态后仍幂等）；
- 信箱容量 64；满后再投递返回 `mailbox_full`（不丢旧事件）；run 终态后按 name 投递
  返回「已结束」错误；
- 控制面仍同步校验，投递异步入 run 线程；`wait_id` 与按 name 两种形态二选一。

### 4.2 durable activity 与 parked（ADR-0083）

`activity` 只在根 run 顶层平铺图生效，同一时刻最多一个活跃 durable activity；旧 flow/2.0
定义不产生 work 事件，也永不进入 `parked`。节点字段 `uses` / `in` / `out` / `policy` 与
`task` 同形。首次到达时引擎写 `node.started`、`workunit.opened`（含排队 Attempt）与
`run.parked`，run 进入非终态 `RunStatus::Parked`，图线程退出；`active_runs()` /
`flow_max_runs` 不统计 parked，Worker 槽位按 provider 由 `flow_worker_slots` 单独限制。

WorkUnit / Attempt / RequestGroup / Request 的状态与 work 事件由同一条 run journal 投影
（ADR-0083 §2），有 work 的 snapshot 写 `{run, work}`。Worker 经 `svcd.call` 的保留服务
`flow` 调用 `worker.register/claim/heartbeat/finish`，不进入 flow target、管理工具表或
服务表；worker session 是启动代次内的临时会话，重启全部失效，旧 session 的 heartbeat/finish
被拒绝。claim 只领取 `WorkUnit.binding.version` 与当前注册 provider 契约版本一致的
WorkUnit（不匹配时保留排队，不切换 provider），每个 grant 递增持久 fence。finish 的
`completed` / `failed` / `cancelled` 是节点结算依据：协调器重新起一个短促图线程，引擎写
`run.resumed`，按 WorkView 的状态结算 activity 节点（`out` 映射、`on_error`、成功/失败边与
旧节点一致）后结束或进入下一个 parked；相同 finish 幂等，节点只结算一次。`needs_input`
结束 Attempt、让 WorkUnit 进入 `waiting` 并打开一个 RequestGroup，run 保持 parked，不占
Worker 槽或图线程。`policy.retry` 预算固定在 WorkUnit 里。

失败、租约丢失、活动超时与 Request 到期的恢复规则（ADR-0083 §3、§5、§7）：

- 自动重试仅针对 `ResolvedBinding::retry_safe()`（只读或声明幂等）且未超过固定预算的失败。
  失败计数是同一 WorkUnit 内 `failed` Attempt 加上因 `deadline` 关闭的 RequestGroup 数；
  `needs_input` 与回答动作本身不消耗预算，但回答后 Attempt 若以 `failed` 结束，这次
  失败仍计入。预算内自动排队下一个 Attempt（ordinal + 1、cause `retry`、继承
  失败 Attempt 的输入/worker_context 快照），每次领取仍分配新的 lease/fence；
  `retry_backoff_ms > 0` 时 Attempt 带 `not_before_ms`，claim 在到点前不授予并返回
  `retry_after_ms`。预算耗尽的读/幂等写不创建新 Attempt，把 WorkUnit 置为 `failed`
  （保留原失败 class）后由引擎把节点结算为失败。
- `policy.timeout_secs` 从 lease 授予时刻起算，由 tick 与 Worker 控制调用结算；超时的
  Attempt 以 `timeout` 失败、租约撤销，之后的 heartbeat/finish 返回 `stale_lease`。
- lease 过期或 daemon 重启遇到未结算 lease 时记录一次 `attempt.lease_lost`（class
  `lease_lost`），再按上面的失败规则处理（读/幂等写自动重试，非幂等写进入 recovery）；
  重启后的旧 `session_id` 一律无效。
- 非幂等/写入类 Attempt 失败、租约丢失或超时时不自动重跑，而是创建 `recovery`
  RequestGroup（一个 kind 为 `recovery` 的 Request，无默认 deadline），不创建新 Attempt，
  run 保持 parked。Request 的 schema 公开 `command` 枚举并拒绝额外字段，payload 必须带
  `command`；`mark_success` 的 `output` 必填性由答案校验强制（schema 子集无法表达条件必填）。
- Request 到期时关闭该组；读/幂等写在预算内自动重试，非幂等写转为 recovery
  RequestGroup，预算耗尽的读/幂等写才以 `request_deadline` 失败 WorkUnit；不会静默创建
  Attempt。
- `flow.requests.answer` 对 recovery 组的答案是一个对象：
  `{"command":"retry"}` 创建 cause `recovery` 的新 Attempt（新 fence，不消耗自动重试预算）；
  `{"command":"fail"}` 把 WorkUnit 置为 `failed`（class `recovery_failed`）；
  `{"command":"cancel"}` 把 WorkUnit 置为 `cancelled`（class `activity_cancelled`，节点按
  失败结算）；`{"command":"mark_success","output":...}` 要求 `output` 键显式存在（可以是
  JSON null），把 WorkUnit 置为 `completed` 并携带该输出，引擎按 `out` 映射结算节点。
  缺少 `output`、额外字段或未知命令都是 `invalid_input`，整组不写；resolution 与后续事件
  同一 commit，重复 `submission_id` 幂等，迟到/不一致答案拒绝。recovery 组只能由 operator
  裁决，产生该 WorkUnit 的 Worker 插件即使能查询/看到请求，也不能自答 retry/mark_success。

取消根 run（含 parked）是持久且幂等的：关闭所有 pending RequestGroup、取消排队 Attempt、
把等待中的 WorkUnit 直接取消；已有租约的活跃 Attempt 只写 `attempt.cancel_requested`，
Worker 在下一次 heartbeat 看到 `cancel_requested: true`。取消后迟到的 `completed` /
`failed` / `needs_input` finish 返回 `run_finished`，只有 `cancelled` finish 可以收尾该
Attempt；迟到答案返回 `request_closed`，迟到结果与答案都不会复活 WorkUnit 或 run。重复
取消已取消的 run 返回成功且不写新事件。`flow.runs.clear --include-active` 会先走同样的
parked 取消再删除数据并丢弃该 run 的 Worker lease；不带 `include_active` 时 parked 与其它
未结束 run 一样跳过。

旧的 `flow::worker` 释放/唤起 seam 把 parked 视为可安全释放（没有图线程，状态都在
journal）；唤起后 daemon 恢复入口仍按上面的可结算条件决定是否起图线程。parked 上的
pending Request 与未结算 Attempt 都留在 journal；活跃 Attempt 的 lease 在进程重启后按
`lease_lost` + 恢复策略处理，不会静默丢失。旧 job 的 `interrupted`、旧
`paused(interrupted)` 恢复与旧 `wait_id` 语义不变。

### 4.3 Request 查询与回答（#1188）

`flow.requests.list` / `flow.requests.get` / `flow.requests.answer` 是全局查询与回答入口：
operator 通过控制通道、HTTP、CLI 或 MCP 调用（见 §9），Worker 插件通过 `svcd.call` 的保留服务
`flow` 调用同名能力（完整方法名也是 `flow.requests.*`）。operator 可读全部；Worker 插件只能
看到和回答 `WorkUnit.binding.provider` 等于自己插件 id 的 Request，但 `recovery` 组只能
由 operator 回答。索引每次都从
work-bearing journal 的 WorkView 重建，不落第二份状态。

- `list` 支持 `run` / `flow` / `kind` / `provider` / `status` / `deadline` 与
  `work_unit_id` 过滤；`status` 缺省包含全部（`pending` / `resolved` / `cancelled`，
  也接受 `open` / `closed` / `all`），`deadline` 为数字时匹配该毫秒值、为布尔时按
  “是否有 deadline”过滤。结果按 `(deadline_ms, run_id, request_id)` 排序，`limit`
  默认 100、范围 1..=1000；响应 `{requests:[...], next?: cursor}`，`cursor` 是不透明
  的 key 游标，下一页不重不漏。输入同时接受 `run_id`→`run`、`work_unit`→
  `work_unit_id`、`group`→`group_id`、`id`→`request_id` 的简称；响应的
  `run` / `status` / `deadline` 分别与 `run_id` / `state` / `deadline_ms` 同值。
- `get` 用 `{id, run?}` 读取一条 Request（`id` 是组内 request id；跨 run 重名时
  必须带 `run`）。响应包含 `run_id` / `flow` / `provider` / `node` / `group_id` /
  `work_unit_id` / `attempt_id` / `kind` / `title` / `description` / `schema` /
  `owner` / `role` / `state` / `answer` / `group_state` / `submission_id` /
  `deadline_ms` 等投影字段。
- `answer` 用 `{group_id 或 request_id, run?, submission_id, answers}` 一次回答整个
  RequestGroup；`answers` 是 `request id → value` 的对象，必须恰好覆盖组内全部
  Request，非空 schema 按共享表单子集校验，任一项非法或缺失则整组不写。全部合法时
  同一次 commit 写 `request_group.resolved` 与 `attempt.queued`（ordinal 递增、cause
  `answer`、input 为 `{answers:{...}}`、继承 WorkUnit 的 `worker_context`），然后由
  Worker 领取新 Attempt。`submission_id` 是幂等键：相同 id 与相同答案返回原结果；
  相同 id 不同答案、已解决组换 id 或已关闭组的迟到答案都拒绝，不创建新 Attempt。
  Worker 的 `needs_input` finish 只接受 `question` / `approval` / `gate` RequestGroup
  （组与组内每个 Request 的 kind 都必须在三者之内），且必须与 `needs_input` 同时出现。
  gate 与 question/approval 走同一打开、回答、幂等与恢复路径；flow 不自动回答，也不把
  gate 当作 recovery。`recovery` 组仍只由 flow 侧的恢复逻辑创建。
- RequestGroup 带 `deadline_ms` 且到期时，`FlowRuntime` 的 tick 会关闭该组（reason
  `deadline`）、取消其 pending Request，并按 §4.2 的恢复规则自动重试、打开 recovery
  RequestGroup 或以 `request_deadline` 失败 WorkUnit；不会静默创建新 Attempt。

## 5. 取消与子流

`flow.runs.cancel` 取消整条 run（含未结算节点与 parked 的 durable work，见 §4.2）；取消是
级联的：父 run 取消/超时会取消子 run，子 run 被取消不反推父 run 状态。`subflow` 节点产生
独立子 run（自己的 journal 与暂停令牌），父节点在派发前把预分配的 child run id 与坐标写进
`step.dispatched`；详见
[docs/flow-subflows.md](flow-subflows.md)。

## 6. journal、恢复与清理

- 每条 run 一个或多个 append-only 事件段（`<data>/run/flow/<run>.journal.<seq>.jsonl`），
  加 `<run>.journal.meta` 与 `<run>.snapshot.<seq>.json`；单条事件上限由
  `flow_journal_max_event_bytes` 配置（默认 64 KiB，run 创建时写进 meta）。
- 派发上下文（#913）：`node.started` 还记 `frame: {frame, item, index}`——递归帧的
  `/frame`（含 `input`/`output`/`depth`）、map/loop 的 `/item` 与 `/index`，有几个
  记几个；根层节点不写空对象。`value` / `wait` / `human` / `region` 没有 `in`，
  它们读到的就是这几个根，运行图的输入页直接显示这份记录，不再按上游输出现推。
  它和 `input` 走同一套内联/blob 预算（`frame` / `frame_blob` / `frame_preview`）。
- 大对象 blob 投影（#798 / #897）：`node.started` 的输入、`node.succeeded` /
  `run.succeeded` 的输出序列化后超过 `flow_output_inline_bytes`（默认 8 KiB，
  0 = 一律 blob）时，完整值先写成内容寻址 blob
  `<data>/run/flow/<run>/blobs/<sha256 hex>`（临时文件 + fsync + rename，
  Unix 同时 fsync 目录，与 journal 自身同一落盘强度）；事件与 run 视图只留
  `blob: {id, bytes}` + preview（默认前 8 KiB），未超限仍内联成 `input` / `output`。
- 内联还要装得进单事件上限：`flow_output_inline_bytes` 与
  `flow_journal_max_event_bytes` 互相独立，投影按真实序列化后的事件判断，
  放不下就改走 blob，preview 也按该上限收缩；不会写出 writer 拒绝的事件。
- 恢复 seed（暂停/崩溃恢复、submit/approve/signal/recover 之后重跑）与 human 输出映射
  从 blob 读回完整值，缺失/损坏按 `journal_corrupt` 失败，不会把 preview 当输出
  继续跑。子流 reply 是例外：child 已终态但 reply blob 读不回时，父 run 落
  `paused(interrupted)`（节点记父 subflow），等 `flow.recover` 裁决；`retry`
  按新 attempt 重派子流，`fail` / `success` 按 ADR-0055 §6 结算父节点。
  `GET /api/v1/runs/{id}/blobs/{digest}` 在 face 直接读盘（run id 与 64 位 hex 都
  校验，路径穿越拒绝），返回完整 JSON，走 `SendFile` 流式发送、不整块读进内存，
  也不走控制帧。它支持单段 `Range: bytes=start-end` / `bytes=start-` /
  `bytes=-suffix`：命中回 206 + `Content-Range` 且只发请求区间，
  `start >= total`、`end >= total`（显式给出的 `end` 越界）、`start > end`
  与多段回 416 + `Content-Range: bytes */total`，200/206 都带
  `Accept-Ranges: bytes`；区间按偏移 seek 后交给 `SendFile`，不为切片整体读文件
  （#864）。`end` 越界不按 RFC 截到 `total - 1`：静态下载（`face::blob`）为了
  浏览器/播放器兼容仍截断，blob 下载则严格拒绝，免得客户端把短一截的字节当成
  请求成功（#886）；suffix 形式的 `-N` 超过总长仍按 RFC 取整份。
  `flow.runs.get` 只有 preview + 引用，run 视图的内联输出合计受
  `VIEW_INLINE_BUDGET_BYTES`（512 KiB）约束、节点 preview 合计受 256 KiB 预算
  约束，合起来保证视图装进 1 MiB 本机帧；`flow.runs.list` 是 roster，只带状态
  与 blob 引用，不带节点表、输入与输出。
- 输出保留/prune（#801 / #816）：成功迭代构造到边界按
  `flow_retention_loop_items` 释放 item 的输出 blob——`map` 每项、`loop` 每轮、
  `recursion` 的 `iterate` 每轮 / `recurse` 每帧都算一个 item（帧 id 形如
  `<节点 id>#<n>/<节点>`，item 记 n；map/loop/iterate 从 1，recurse 的帧深度
  从 0）。run 终态按 `flow_retention_step_output` 删除 node 输出。两处都写
  `output.pruned{scope,node,item,blob,reason}` 审计事件；视图清 blob、保留
  preview 并标 `pruned`，被删的 blob 端点 404。`flow_retention=off` 时完全
  不 prune，失败/中止的构造不 prune；迭代边界的顺序是「包装节点结算 → prune
  → journal 上限判定」，暂停后 compact 恢复不会漏 prune，崩溃重放也不会把
  已释放 item seed 成 Null。GC 按 journal 的 owner 引用回收，
  snapshot/gap/未提交尾巴时宁留勿删。v1 的 per-flow/step IR `retention` 覆盖
  未恢复（v4 IR 没有该字段）。
- 起跑时冻结 `<run>.flow.json` 文档快照：恢复用快照，不用当前 `flows/` 里同 id 的文档；
  `GET /api/v1/runs/{id}/definition`（`flow.runs.definition`）只读暴露快照与 revision，
  宿主当前 flow 更新/外部删除后快照不变（#953）。
  **根 run 与子 run 都是先冻结快照再写 journal**（死在两者之间只留下可清扫的孤儿
  快照）；子 run 另写 `<run>.parent` 旁注，`run.queued.parent` 记父 run id。
  已有子 run 重开不覆盖快照；快照损坏按 `journal` 错误 fail closed，不回退当前定义。
- durable activity 的 WorkUnit / Attempt / RequestGroup / Request 由同一 journal 的 work
  事件投影；`run.parked` 与 work 状态事件都是屏障事件，`run.resumed` 可从 parked 回到
  running（不经 paused）。大输入/输出仍按同一套 blob 投影，work snapshot 保留未终态
  WorkUnit、活跃 Attempt 与 pending RequestGroup。
- daemon 启动时 `FlowRuntime::recover` 重放未结束的 run：`queued` 重新入队、`paused` 恢复等待、
  `running` 的未知在飞调用写成 `paused(interrupted)`；`parked` 只对 WorkUnit 已有可结算结果
  的根 run 起恢复线程，仍在排队/租约/等 Request 的保持无图线程，等 finish 或回答再恢复。
  **只恢复根 run**：子 run 不单独起 worker，由父 run 的引擎打开并驱动，否则会与父 run 双写
  同一份子 journal。
  - 父 run 在 subflow 节点 in-flight 时崩溃 → reattach：按确定性 child id 找到已存在
    子 run，终态按 reply 结算、非终态继续驱动（ADR-0055 §5）。
  - 父 run 已终态或不存在 → 仍在跑的子 run 落 `failed(parent_gone)` 收口，`clear` 能删。
- `flow.runs.delete` 删一条已结束 run：先删 `<run>/blobs/`（失败就中止并保留
  journal，run 仍可读），再删 journal 与起跑文档快照；`flow.runs.clear [--flow] [--include-active]`
  清掉 run 的 journal、起跑文档快照与 `<run>/blobs/`，默认只清终态，未结束的 run
  留在结果 `skipped` 里；带 `--include-active`（HTTP `?include_active=true`）时
  先取消未结束的 run（含 running / queued / paused / parked）再删。删 `flow.def.delete`
  也会清掉该 flow 的全部 run（含未结束的同理先取消），并从 `data/flows` 一起删除
  `<id>.config.json`；应用卸载/升级时不再声明的 flow 在定义删除后走同一套运行数据清理。blob 归属
  run 目录，不做跨 run GC；daemon 启动时清扫没有 journal 文件的孤儿 run 目录
  （旧删除顺序/掉电留下的空壳）。
- `flow.logs` 读审计线 `<logs>/flows.log`（ADR-0022 行格式，source 为 `flows`）；
  `flow.logs.clear` 清空该文件与轮转（关句柄、删文件、重新打开），不写审计行；两者都不读 journal。

## 7. 触发器

`interface.triggers` 的 `kind` 只有 `schedule`（6 段 cron + 固定偏移 tz）与 `interval`
（`every_secs` 1..=604800）。调度器在定义变更或每 30 秒重扫时武装；`flow.def.arm` 写
`<flows>/<id>.config.json` 的 `triggers_armed`，停用只影响触发器，手动起 run 不受影响。
触发没有调用方，所以每条 `uses` 必须恰好有一个声明该能力且主版本匹配的 provider，否则跳过
并记 `flows.log`；停机期间错过的不补跑。

## 8. 配置与预算

| 键 | 作用 |
|---|---|
| `flow_max_runs` | 并发根 run 数的硬顶（1..64，默认 4）；子 run 与 parked run 不计入 |
| `flow_worker_slots` | durable activity 的 Worker 并发槽，`provider=capacity,...`（1..1024，未配置默认 4）；按 provider 限制，不占用 `flow_max_runs` |
| `flow_journal_fsync` | 强制事件落盘时机：`tick` 同一 tick 一次 commit，`event` 每条立即 fsync |
| `flow_journal_max_events` | 单 run 保留段事件上限（0 = 不限） |
| `flow_journal_max_bytes` | 单 run 保留段字节上限（0 = 不限；只算 segments） |
| `flow_journal_on_exceed` | 超限动作：`pause`（默认，停在安全边界等 `flow.runs.compact`）/ `compact` / `fail`（终态失败，class=`limit`，保留现场） |
| `flow_journal_max_event_bytes` | 单条 journal 事件的序列化字节上限（默认 64 KiB；大输出走 blob，一般不必调高）；内联投影也受它约束 |
| `flow_output_inline_bytes` | 输入/输出内联上限（默认 8192；0 = 一律 blob；上限 1 MiB）；节点输入与节点/run 输出超过就写 blob，事件/视图只留引用 + preview；与单事件上限谁先到谁生效 |
| `flow_eval_max_ops` | 一次表达式求值的步数上限（默认 100000） |
| `flow_eval_max_collection_items` | `$split`/`$map`/`$filter`/`$reduce`/`$flatten`/`$join` 单次集合项数上限（默认 1000） |
| `flow_eval_max_reduce_bytes` | `$reduce` 累加值的序列化字节上限（默认 1 MiB） |
| `flow_retention` | 输出保留/prune 总开关（默认 on）；off 时两个粒度都不 prune |
| `flow_retention_loop_items` | 成功迭代构造（map/loop/recursion 帧）到边界时 item 输出的保留策略：`failed`（默认，与 v1 一致）/ `all` / `none` |
| `flow_retention_step_output` | run 终态 node 输出的保留策略：`keep`（默认）/ `drop`（run 最终输出永远保留） |

求值预算可配（#792）：部署档（`profile`）夹取 journal 的三个上限、输出内联
上限与这三个求值上限——未写的键按档位压低默认值，写超的键被夹取并在启动报告
里记 `profile-cap`。输出内联上限的档位值：edge 4 KiB、pc 16 KiB、server 64 KiB。
求值三项（步数、集合项数、累加器字节）只按档位表取值，**不随 `mem_budget_bytes`
等比缩小**（#915）：它们是防跑飞的语义上限而不是内存预留，缩放会让「配置里写
1M 项、实际只有 250k」变成无解——内存预算只影响深度、journal 与内联。
部署档会把递归深度在运行期夹到档位值（#815），但不限制节点数。`stream.fold` 仍用默认上限，不读 daemon 配置。v4 没有 v1 的队列、
每流并发、run 记录保留、重试上限、target 并发与缓存键；旧 `flow_max_eval_*`
（run 级预算）已随 v1 执行器删除，与现在的单次求值上限不是一组键。

## 9. 控制面方法

`flow.defs` / `flow.def` / `flow.def.put` / `flow.def.delete` / `flow.def.validate` /
`flow.def.arm` / `flow.targets` / `flow.descriptors` / `flow.logs` / `flow.logs.clear` /
`flow.runs.start` / `flow.runs.list` / `flow.runs.get` / `flow.runs.input` /
`flow.runs.definition` / `flow.runs.submit` / `flow.runs.approve` / `flow.runs.signal` /
`flow.runs.recover` / `flow.runs.cancel` / `flow.runs.pause` / `flow.runs.continue` /
`flow.runs.compact` / `flow.runs.delete` / `flow.runs.clear` / `flow.runs.retry` /
`flow.requests.list` / `flow.requests.get` / `flow.requests.answer`。

Request 方法经控制通道与 operator 的 HTTP/CLI/MCP 投影：HTTP 为
`GET /api/v1/flow/requests`（列表；query 支持 `run` / `flow` / `kind` / `provider` /
`status` / `deadline` / `work_unit_id` / `cursor` / `limit`）、
`GET /api/v1/flow/requests/{id}?run=` 与 `POST /api/v1/flow/requests/answer`（202）；
answer 的 body 与 `flow.requests.answer` 同形并接受 §4.3 列出的字段别名。
CLI 为 `flow requests` / `flow show-request` / `flow answer`；MCP 工具为
`svcd.flow_requests_list` / `svcd.flow_request` / `svcd.flow_request_answer`。
这些管理入口是 operator 作用域，插件 principal 不能经 `svcd.*` 管理工具越权；Worker 插件经
`svcd.call` 的保留服务 `flow` 调用
`worker.register` / `worker.claim` / `worker.heartbeat` / `worker.finish` 与
`requests.list` / `requests.get` / `requests.answer`。`worker.*` 不在管理工具、服务表或
flow target 目录里；worker session 只在启动代次内有效，claim 只授予
`WorkUnit.binding.version` 与当前注册 provider 契约版本匹配的 Attempt（不匹配保留排队，
不切换 provider），finish 只有 session/lease/fence 匹配时生效且相同内容幂等；`requests.*`
对 Worker 按 provider 隔离，recovery 组只能由 operator 回答。WebXUI Request/恢复 UI 属
ADR-0186 后续票；本切片只提供其 operator 入口。
HTTP 面（`/api/v1/flows*`、`/api/v1/runs*`、`/api/v1/flow/requests*`、
`/api/v1/editor/descriptors`）与 CLI
（`flow …`）是同一层投影；MCP 工具名见 `src/wire/control/management.rs` 的
`FLOW_TOOLS`。run 的外部契约（起跑快照、同步校验错误、wait_id 幂等、固定 bindings、
暂停/继续/取消与共享事件夹具）见 [run-contract.md](run-contract.md)。唯一例外是
`GET /api/v1/runs/{id}/blobs/{digest}`：它按需读回投影里的完整输出，由 face 直接读盘、
用 `SendFile` 流式发送，不经过控制方法，所以不受控制帧大小限制，也不整块读进内存。

## 10. 非目标

- 不做 v1 文档迁移或 v2 checkpoint 兼容：旧数据不读不写。
- 不做跨机器调度：run 与 journal 都在本机。
- 不做 v1 步骤文档、复合服务入口或 launcher。
- durable activity 首期只支持根 run 顶层平铺图：activity 出现在 region body 在加载期拒绝，
  出现在 subflow/recursion 的子 run 中运行期以 `activity_nested_unsupported` 失败；不支持
  run 内并行、`region.parallel` 或同一 run 同时多个 active durable activity。
- 不做 gate/recovery 专用节点；recovery 只由失败/租约丢失/超时自动生成的 RequestGroup 驱动。
- 不把 Worker 控制面（`flow.worker.*`）投影到 HTTP/CLI/MCP 或 flow target；Agent managed-turn
  worker、资源租约（worktree/合并/发布串行）、prompt 目录解析与版本固定、WebXUI Request/恢复
  UI 属于 ADR-0186 后续票。
