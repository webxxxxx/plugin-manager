# ADR-0065：v4 控制面运行时——每条 run 一条线程，宿主调用回到事件循环

- 状态：已采纳（P4，#726）
- 日期：2026-12-08

## 背景

`flow/2.0` 的引擎（P1–P3）是**同步**的：`drive` 一路跑到下一次暂停或终态，
provider 调用、重试退避（`Clock::sleep`）都发生在调用线程上。`Supervisor`
只能由 daemon 事件循环独占（registry、slot、控制通道的 tier 检查都在那里）。
v1 是把「异步调用 + 事件循环推进」写进引擎换来的非阻塞；v4 不重复那套。

控制面还要给出：run 异步、持久、刷新/重启可查；SSE 断线重连不丢事件；
同一 `uses` 能选 provider；旧 v1 引擎与编辑器在本阶段删除。

## 决策

### 1. 每条 run 一条线程

daemon 事件循环只做「派发宿主请求」，从不阻塞。一条 run 的推进
（`RunLog`、`Drive`、`clock.sleep`）在自己的线程上：

- 线程持有 `RunLog`（唯一写者）、文档、`Plan`、`Catalog`、取消令牌；
- 线程从不碰 `Supervisor`，只通过**宿主桥**发请求；
- daemon 关停时给每条 run 发 `Shutdown`；卡在 provider 调用上的线程无法中断，
  进程退出会带走它——journal 已落盘，下次启动恢复。

并发上界就是同时在跑的**根** run 数，由 `flow_max_runs` 做准入（子流产生的
子 run 不计入，部署档的内存预算已经约束它）；没有全局 run 队列，v1 执行器的
其余队列/保留参数随 v1 删除。

### 2. 宿主桥：provider 调用回到事件循环

worker 发 `HostRequest`（`Resolve` / `Call`），事件循环每轮 `pump` 一次：

- `Resolve`：读 registry 的契约（能力、effect、幂等、stream、版本），
  返回 `ResolvedBinding`；`svcd`（管理工具）是宿主自身，不参与版本匹配；
- `Call`：登记成一次 `invoke::call`；插件 slot 的回复投影成能力值，
  `svcd.*` 走 `dispatch_control`（和 CLI/MCP 同一条控制路径），
  结果、数据块通过 mpsc 回到 worker。

worker 在节点 deadline 内等回复；超时返回**可重试的 timeout** 并丢弃回复通道
（provider 仍可能在跑，结果无人接收）。事件循环永不阻塞。

`uses` 的 major 与 provider 契约版本的主版本必须一致（`provider_contract`）；
run 起点解析一次、写 `run.bound`，飞行中不替换、不 fallback。

### 3. run 是 journal；起跑文档另存一份快照

`RunView` 永远由 journal 投影而来。除此之外，run 起跑时把文档冻结在
`<journal-root>/<run>.flow.json`：恢复用的是这份快照，不是「当前目录里同 id
的那份」——定义改了、删了都不影响已起的 run（§2.5「不可变版本」）。**根 run
与子 run 都是快照先于 journal**：死在两者之间只会留下没有 journal 的孤儿快照
（启动清扫删除），反过来会留下一条无法恢复的 run。快照读不成文档时 fail
closed，不回退当前定义。

子 run 同样在起跑时冻结自己的文档快照（`run.queued.parent` 记父 run id，根
run 不写），并另写 `<run>.parent` 旁注：`run.queued` 被 compact 折叠进 snapshot
后仍能拿到显式父子关系；本票之前的旧 journal 没有旁注，恢复才按子 run id 的
父前缀反推（与 `engine::subflow::child_run_id` 强耦合，改格式必须同步改）。
`FlowRuntime::recover` **只恢复根 run**：子 run 不单独起 worker，由父 run 的
引擎打开并驱动，否则父子两个线程会双写同一份 journal。

- **reattach**：父 run 的 subflow 节点停在 `Started`、child run 还在时，父 run
  恢复后按同一个 child id 继续（终态按 reply 结算），不落 `child_run=None` 的
  interrupted，也不新开 attempt；child 读不回才等操作员裁决（ADR-0055 §5）。
- **孤儿**：父 run 已终态或不存在时，仍在跑的子 run 由 `recover` 落
  `failed(parent_gone)`，保证 `clear` 能收尾。
- 子 run 的 journal 缺失/损坏由父 run 的 ADR-0055 §5/§6 路径裁决，不会因为
  「找不到文档快照」被 `fail_orphan` 判死。

journal 根是 `<data>/run/flow`，与 v1 的 `<data>/flow-runs/` 分开扫描，
不迁移、不兼容。旧的 `<data>/flow-runs-v4/` 自 #823 起也不再读取、不迁移，
历史 run 需要保留的由操作员自行处理。SSE 的 `Last-Event-ID` 就是 journal 的 `seq`。

### 4. 事件流：先 replay 再增量

`GET /api/v1/runs/{id}/events` 连接时从 journal 重放 `Last-Event-ID` 之后的
事件（新订阅者先拿一帧 `snapshot`），随后从进程内事件环（`flow::feed::Hub`，
每条 run 最近 2048 条）取增量。环里缺口或没有环（daemon 重启过）时回到
journal；续传点已被 compact 掉时退回全量重放并补新快照，不静默丢事件。

### 5. 控制动作是异步接受

`submit` / `approve` / `signal` / `recover` / `cancel` 先对内存投影做快照校验
（run 未知/已结束/不在暂停/`wait_id` 不符 → 409），再投递给 run 线程，HTTP 回
202。`pause` / `continue` 同一套接受语义，令牌与派发边界见 §8。真正裁决在引擎
里（`closed_waits` 去重、状态机拒绝），客户端以 run 投影
与事件流为准。事件循环不会为等一次控制动作而阻塞。

### 6. 显式绑定

`POST /api/v1/runs` 必须带 `bindings`（`uses → provider`），daemon 只解析与
校验。文档没有任何外部调用（例如纯 human 流程）时允许空对象：那种 run 没有
可歧义的目标，强行要一个假绑定只会挡住它。缺任何一条 `uses` 都是 400。

### 7. triggers：调度与无人调用方的绑定

`interface.triggers` 在 v4 有两种：`kind = "schedule"`（`cron` 是 6 段表达式，
`tz` 只接受固定偏移 `+HH:MM` / `-HH:MM`，缺省 UTC）与 `kind = "interval"`
（`every_secs` 取 1..=604800，与 v1 同一条边界；不声明 `tz` / `cron`，从触发
时刻起算一个完整周期）。没有 IANA 时区与 DST，所以「下一次触发」是 epoch 毫秒
上的纯函数。6 段 cron 解析器是系统级能力，放在 `platform::cron`，v1 与 v4 共用
同一份；v4 的调度计划（cron + 固定周期）放在 `platform::schedule`，加载期与
调度共用同一条解析路径，八年窗口内一次都不匹配的表达式在加载期拒绝。

`FlowRuntime` 每 30 秒重扫一遍 `flows` 目录，定义保存/删除时
（`DefSave` / `DefDelete` → `flows_changed`）立即置脏、下一轮重扫。重扫把每份
文档的 trigger 武装成 `(flow, version, trigger_id) → next_fire_ms`；到点起 run
与 `POST /runs` 落到同一个入口 `FlowRuntime::start_doc`：

1. 版本 pin（给了 `version` 就必须等于起跑文档的版本）；
2. `validate_with_catalog`（结构 + `DeploymentCaps` + 跨 flow 递归组）；
3. `Bindings::parse`，并检查每条 `uses` 都有绑定（空 bindings 只在文档没有任何
   外部调用时成立）；
4. 对每条 `uses` 调 `host::resolve` 预检（未注册 / 契约不符在写事件之前拒绝）；
5. `params::resolve` → `compile` → `flow_max_runs` 并发准入；
6. 写 `run.queued`（`params` 是已解析的默认值 + 给定值）→ pin 文档 → spawn。

HTTP 入口只把原始请求包成 `StartRequest` 调 `FlowRuntime::start`（读文档后转给
`start_doc`），触发器入口由 registry 唯一确定 bindings 后同样调 `start_doc`；
校验、绑定与参数解析不再有两份。run 的 `trigger` 写
`{"id": <trigger.id>, "kind": <schedule|interval>}`；`params` 只取文档默认值
（无调用方可填）。同时推进的 run 到了 `flow_max_runs` 上限时记一条 warn 并跳过
本次触发，不排队。

**停机期间错过的不补跑**：启动时没有旧状态，全部按 `next_after(now)` 重新
武装；运行中重扫只在计划变化时重新计算，计划没变就保留已武装的时刻——否则
interval 的周期会被每 30 秒的重扫不断推后。下一轮开火时间并入事件循环的
`wait`（`FlowRuntime::next_wait`），整秒触发不会被心跳粒度拖后。

**无人调用方的绑定**是 §6「显式绑定」在触发场景下的唯一合理解释：没有调用方
可以问「用哪个 provider」，所以逐条 `uses` 在 `host.registry` 里找**声明了该
能力且契约主版本匹配**的 service；恰好 1 个才绑定，0 个或多个都拒绝这次触发
（`Level::Warn`，不起 run）。候选筛选与 run 起点的 `host::resolve` 共用
`host::major_matches` 这一份主版本比较，不各写一套。不猜默认，也不因为「只有
一个候选」之类的巧合绕过显式规则——候选唯一是 registry 的事实，不是调用方的
选择。

### 8. 操作员暂停（manual pause）

v1 的暂停/恢复在 v4 保留：`flow.runs.pause` / `flow.runs.continue`（HTTP
`POST /api/v1/runs/{id}/pause` / `POST /api/v1/runs/{id}/continue`，均回 202
`{run_id, accepted: true}`）。语义与 v1 对齐：

- **只有 `running`（以及投影为 running 的定时等待 `paused(wait)`，见 #870）的 run 可暂停，只有 `paused(manual)` 的 run 可继续**；其它
  状态是 409（没有推进线程、已结束、暂停原因不是 manual 各有明确错误），
  未知 run 是 404。gate / wait_input / wait / interrupted 的暂停仍走各自入口
  （`approve` / `submit` / `signal` / `recover`），不混用。
- **协作式，不抢杀**：每条 run 一份共享令牌 `engine::Pause`（`Arc<AtomicBool>`），
  daemon 控制方法置位/清除；worker 只在**派发边界**检查——`Engine::exec_node`
  入口（所有节点派发前）与 `Executor::task` 的重试循环、subflow 的重试循环
  （下一次 attempt/child 之前）。检查命中时引擎写 `run.paused(reason=manual,
  node=None, wait_id=None, …)` 并把控制权交回 `drive`，正在执行的调用一律
  让它结算完；`run.paused` 只写一次，重复 `drive` 不会重复记事件。
- **暂停不写节点事件**：检查发生在 `node.started` 之前，所以暂停投影里没有
  多出来的在飞节点；恢复时 `seed` 只播种已结算节点，暂停点之前的节点成功
  输出原样复用，不重跑。
- **继续**：`drive` 见到 `paused(manual)` 且令牌已清时写 `run.resumed` 并从
  暂停处继续；令牌还在则原样返回暂停视图。暂停状态落盘后 daemon 重启也保持
  `paused(manual)`，令牌不持久化（重启后本来就没有请求在飞），`continue`
  清一个已经为假的令牌即可继续。
- **子 run 共享令牌**：父 run 的暂停会让子 run 也停在它的派发边界，父投影
  带 `child_run`；继续时同一个令牌被清掉，`advance_child` 把子 run 跑到终态
  再续父图。`cancel` 优先于暂停：先清暂停令牌再落 `cancelled`。

### 9. 编排日志（`flows.log`）

v4 运行时是 `flows.log` 的唯一写入端（v1 删除后不再有第二个写者），文件在
`<logs>/flows.log`，行格式沿用 ADR-0022 的 `<stamp> <LEVEL> <source> <message>`，
source 固定 `flows`。`daemon/blocking.rs` 的 `LogBase::Flow` tail 与
`GET /api/v1/flows/logs?level=` 直接按这份文件读，所以级别列不能改形状：

- **写入点**：run 起点（flow/run/trigger 三要素）、pause/continue/cancel/recover
  被接受、触发开火与被跳过（含原因）、恢复跳过（`fail_orphan`）、worker 起不来。
  消息是给人读的审计线，不参与控制逻辑；
- **fail-open**：`LogSink` 打不开只记一条平台 warn，daemon 照常启动；写失败也
  只降级成平台 warn，不把控制动作连带失败；
- **读**：`GET /api/v1/flows/logs?lines=&level=` 复用平台 `tail_log`（与
  `GET /api/v1/logs` 同一份行过滤）；控制方法 `flow.logs` 继续走 blocking tail
  路径，只读文件；
- **清空**：`DELETE /api/v1/flows/logs` → `flow.logs.clear` → v4 sink 的
  `reset()`：先关句柄再删文件/轮转，然后重新打开；daemon 里已经拿着的写端不
  会出现「删了还在写」（#262）。

### 10. 清空运行数据

`flow.runs.clear`（`{flow?, include_active?}`）落到 `FlowRuntime::clear_runs`：
删除 run 的 journal、`<run>.flow.json` 文档快照与 `<run>.parent` 旁注（三者都算
`JournalStore` 的归属，单条 `delete` 同一条路径），返回 `{deleted, skipped}`。
默认只删**终态** run；`running / queued / paused` 的 run 保留并计入 `skipped`。
`include_active = true` 时这些未结束的 run 先取消——取消令牌会让 worker 在等
宿主回包时立即放弃等待，再等线程退出后删除；总时限内没停下来的 run 仍计入
`skipped`。终态但文件删不掉（Windows 上句柄未释放是典型原因）的也计入
`skipped` 并写一条 `flows.log`。终态但线程还没被 `reap` 回收的 run 先 join
再删，和单条 `delete` 同一条顺序。

HTTP 两个入口共用这个方法：`DELETE /api/v1/runs`（全部 flow）与
`DELETE /api/v1/flows/{id}/runs`（按流）；`?include_active=true` 对应清理未结束
run 的选项，缺省 false。按流清空只处理那条流，别的流既不删也不报。

### 10.1 删除定义时的运行数据

`DELETE /api/v1/flows/{id}` 把该定义的运行数据一起收口：先 `FlowStore::exists`
（只 stat 文件）确认定义存在（不存在 404，不碰同 id 的孤儿 run；损坏的定义
也能删），再 `FlowRuntime::clear_runs(Some(id), true)` 删除**全部** run
（journal、`<run>.flow.json` 快照、`<run>.parent` 旁注、blobs），未结束的 run
先取消再删。只要有运行数据进入 `skipped`（读不出、删不掉或超时没停下来）就
中止删定义，定义与剩余运行数据都保留，操作员可以重试；避免「定义没了、
journal 还在」的半状态。运行数据清完后删掉 `<id>.config.json` 旁路配置与定义
本身，返回 `{deleted, runs_deleted}`。

应用卸载和升级时不再声明的 flow 也走同一份运行数据清理：定义文件由安装事务
（`cleanup_uninstalled` / `AppFlowInstall::commit`）删除，卸载或升级成功后
daemon 再对应用自有的这些 flow 执行 `clear_runs(Some(id), true)`，把 run
（含未结束的）清掉；卸载或升级失败时运行数据不动。定义已经消失后才清运行
数据，不会再有新 run 插进清理窗口；清不掉的 run 记 warn，可稍后用清空数据
（`include_active=true`）重试。

直接删除定义文件（daemon 离线或外部操作）不经过这条 API，仍按 pinned doc
恢复；`clear_runs` 只保护经过控制面或应用生命周期清理的 flow。

### 11. 触发器开关（armed）

「启用/停用」在 v4 是每条 flow 的旁路配置：`<data>/flows/<id>.config.json`，
内容 `{"triggers_armed": bool}`，**文件不存在 = 启用**。定义是编辑器保存的
artifact，开关是操作员的本地状态，分两个文件，保存定义不会把「已停用」冲掉。
`.config` 后缀因此是 flow id 的保留名，`FlowStore` 的 id 规则会拒绝它，定义与
配置同目录也不会互相覆盖。

- roster `GET /api/v1/flows` 每行带 `armed`；`FlowStore::list` 不读配置，
  daemon 的 `flow.defs` 投影时补。读失败按启用处理并记 warn（fail-open）。
- 控制方法 `flow.def.arm`（`{id, armed}`）/ HTTP `PUT /api/v1/flows/{id}/armed`
  原子写配置文件，然后 `flows_changed()` 让调度器下一轮重扫。
- 调度器重扫时跳过 `armed = false` 的 flow：不武装它的触发器，已武装的随
  「整体替换」被移除；重新启用后按 `next_after(now)` 重新武装，停机期间错过的
  照旧不补跑。手动 `POST /api/v1/runs` 不读这个开关，一直可用。

### 12. 输出 blob 投影（#798）

v1 的 journal 事件先写内容寻址 blob，记录只存字节数、8 KiB preview 与引用；
v4 采用同构做法，journal 回到「事件信封」而不是「数据容器」：

- **事件形状**：`node.succeeded` / `run.succeeded` 的输出序列化后超过
  `flow_output_inline_bytes`（默认 8 KiB，0 = 一律 blob，上限 1 MiB，部署档位
  再夹取）时，完整值先写 `<journal-root>/<run>/blobs/<sha256 hex>`（临时文件 →
  fsync → rename，Unix 同时 fsync 父目录，与 journal 自己的 meta/snapshot 同一
  落盘强度——引用已随事件 fsync，blob 不能更弱；同内容去重），事件只带
  `blob: {id: "sha256:<64 hex>", bytes}` 与 preview（默认前 8 KiB），`output`
  为 `None`；未超限仍内联。`RunView.nodes[id]` 与 `RunView.output` 同步投影出
  同样的 `blob` / `preview`。
- **与单事件上限联动**：`flow_output_inline_bytes` 与
  `flow_journal_max_event_bytes` 独立配置（后者默认 64 KiB，可低到 1 字节）。
  投影按**装进事件后的真实序列化长度**判断内联是否放得下，放不下就改走 blob；
  blob 事件的 preview 也从 8 KiB 起按同一上限收缩，直到整条事件装得下。不能只
  按阈值投影，否则 writer 会拒绝事件、run 卡在 journal 不可写。
- **恢复**：seed（暂停恢复、崩溃恢复、submit/approve/signal/recover 之后重跑）
  遇到 blob 引用时按 run 读回完整值；读不到（缺失、字节数不符、不是 JSON）按
  `journal_corrupt` fail closed，绝不把 preview 当输出继续跑。human 输出映射
  走同一份读回逻辑。**子流 reply 例外**（ADR-0055 §5）：child 已终态但 reply
  blob 读不回时，父 run 暂停为 `paused(interrupted)`（节点是父 subflow），等
  操作员 `flow.recover` 用 retry/fail/success 裁决，不把父 run 直接判成
  `journal_corrupt`；retry 按新 attempt 重派子流。
- **按需读取**：`GET /api/v1/runs/{id}/blobs/{digest}` 在 face 直接读盘（run
  id 与 64 位 hex 都校验，路径穿越拒绝；也接受带 `sha256:` 前缀的完整引用），
  用 `SendFile` 流式发送完整 JSON，不整块读进内存，所以大输出不受本机管理帧
  限制，`LOCAL_FRAME_MAX` 回到 1 MiB。
- **视图预算**：`RunView` 原样进本机控制帧；单节点 preview 最多 8 KiB、128 个
  节点就能超过 1 MiB。视图构造时按 256 KiB 总预算保留节点 preview，超出的节点
  只留 `blob`/`bytes`（`preview = None`），保证整份视图装得下 1 MiB 帧。
- **归属**：blob 属于 run 目录；`flow.runs.delete`、`flow.runs.clear` 与
  `clear_runs` 删除 journal/起跑快照时连同 `blobs/` 一起删，不做跨 run GC；
  run 内的输出保留/prune 见 §14。删除顺序是**先 blobs 后
  journal**：blob 删失败就中止并保留 journal（run 仍可读），反之会留下没有
  journal 的孤儿目录；daemon 启动时清扫没有 journal 文件的孤儿 run 目录
  （跳过 active run）。
- **与 v1 的对应**：v1 用 `output_bytes` / `output_preview` / `truncated` /
  `blob` 四件套表达同一件事；v4 的 `BlobRef {id, bytes}` + `preview` 是同一
  投影的紧凑形式。事件字段是 `#[serde(default)]`，没有 blob 字段的旧 v4 事件
  按内联读，不新增迁移层。

### 13. journal 上限边界（#800）

`flow_journal_max_events` / `flow_journal_max_bytes` 的判定在 store
（`JournalWriter::boundary`）；引擎只在**节点结算点**（`node.succeeded` /
`node.failed` 之后）接上它，loop/region 内部的节点与 region / recursion /
subflow 的包装节点都用同一个结算边界，不另开检查点。空间/事件计数以 store 为
准，引擎不复制阈值逻辑。

- `pause`（默认）：写 `run.paused(reason=journal_limit, node=null)`，payload 带
  `journal_limit: {events, bytes, cause}`（`cause` 是 `events` / `bytes`）；
  `RunView.pause_reason` 与 `RunView.journal_limit` 原样投影。run 保持可恢复，
  事件一条不丢。**不会自动继续**（重启恢复也只停在 paused），必须由操作员处理。
- `fail`：写 `run.failed(class=limit)`，detail 带 events/bytes/cause；journal
  现场保留，`flow.runs.recover` 不服务这种失败。
- `compact`：到边界就写 snapshot/切段/删旧段，沿用 store 既有语义。

操作员 compact 是 `flow.runs.compact`（HTTP `POST /api/v1/runs/{id}/compact`，
202 + `{run_id, accepted}`），只服务 `paused(journal_limit)`：worker 用当前投影
当 snapshot 调 `JournalWriter::compact`，写 `run.resumed` 后由 compact 专用的
恢复入口继续，不重走 `running` 的崩溃分流（region / recursion 的包装节点还停在
started，那是暂停的落点，不是崩溃现场）。状态校验只读运行中的内存投影，journal
的读取与压缩全部在 worker 上做；其它状态 409。暂停现场在子 run 上时，命令仍投给
父 run 的线程：worker 递归到最深层（孙 run）先 compact 它的 journal，再逐层
`drive`，父 run 随 `advance_child` 恢复。`flow.runs.continue` 对
`journal_limit` 的 run 等价于 compact+continue（同一条命令）；`manual` 暂停仍是
清令牌后继续，gate / wait_input / wait / interrupted 走各自入口。

视图/控制台：`RunView` 多一个可选的 `journal_limit` 现场；运行详情在
`journal_limit` 暂停时显示 events/bytes/cause 与「压缩 journal 并继续」按钮
（走上面的端点）。MCP 表相应补 `svcd.flow_compact`。

### 14. 输出保留与 prune（#801，恢复 v1 #694；#816 覆盖所有迭代构造）

v1 的输出保留随 P4 一起删除，v4 在 blob 投影（§12）之上按同一语义恢复。三个
全局策略键沿用 v1 名字：`flow_retention`（bool，默认 `on`）、
`flow_retention_loop_items`（`all | failed | none`，默认 `failed`，与 v1 一致）、
`flow_retention_step_output`（`keep | drop`，默认 `keep`）。它们只影响之后的
结算，不重写历史事件；部署档位不夹取（策略选择，不是容量）。

- **两个结算点**：成功迭代构造的边界与 run 终态。迭代构造包括
  `region.mode = map` 的每一项（item）、`region.mode = loop` 的每一轮，以及
  `recursion` 的 `iterate` 每一轮 / `recurse` 每一帧。帧事件 id 形如
  `<节点 id>#<n>/<节点>`，边界按 `#<n>` 分组；`item = n`（map/loop/iterate
  从 1 开始，recurse 的 n 是帧深度、从 0 开始）。失败/中止的构造不 prune，
  恢复还要它的输出。
- **迭代边界**（`loop_items = failed | none`）：成功构造结算之后、边界判定
  之前，按 item 里是否有 `failed` 节点决定保留。`failed` 保留失败 item 的全部输出、释放成功
  item；`none` 释放所有成功结算的 item 输出。item 内有被 `on_error: continue`
  容忍的失败节点也算失败 item。只处理 `node.succeeded` 的 blob（失败节点没有
  mapped 输出）。每个被释放的节点写一条
  `output.pruned{scope:"loop_item", node, item, blob, reason:"loop_items"}`
  （`item` 复用 loop 轮次字段，语义是所有迭代构造的 item/帧序号）。
  迭代边界的顺序固定为「包装节点 `node.succeeded` 落盘（不判边界）→ prune →
  过 journal 上限边界」（`exec_region` / `exec_recursion`）。两边的理由：
  prune 在边界判定之前，`paused(journal_limit)` → `flow.runs.compact` 恢复后
  不会漏 prune；prune 在包装节点结算之后，崩溃重放会直接 seed 已结算的包装
  节点，不会出现「item 引用已删、包装节点未结算」的重放——否则已释放 item
  会被 seed 成 Null，违反 ADR-0055「不静默 null」。进程若死在结算与 prune
  之间，最坏只是多留 blob；prune 事件已落盘、GC 按事件回收，不会留下悬空
  引用。`seed_for_prefix` 另外防御性跳过 `pruned` 节点，不把它 seed 成空值。
- **嵌套迭代**：内层构造按自己的边界处理；内层 item 的失败节点留在 outer 帧的
  视图里，所以外层 item 只要含有内层失败节点也算 failed item，`failed` 策略
  会把外层 item 一起保留（失败向外层 item 上卷）。内层已 prune 的节点在外层
  边界跳过，不会重复写 `output.pruned`。
- **run 终态**（`step_output = drop`）：删除除 run 最终输出之外所有 node output
  blob，每个节点写 `output.pruned{scope:"step", node, blob, reason:"step_output"}`；
  run 输出永远保留（同一 digest 被 run 输出引用时不删）。prune 事件写在终态
  事件之后（与 v1 顺序一致：终态 → reply/通知 → retention → GC），投影允许
  `output.pruned` 出现在终态之后。`flow_retention = off` 时两个粒度都不 prune、
  不写事件。
- **逻辑删除 + 审计**：历史 `node.succeeded` / `run.succeeded` 与 journal 原样
  保留；视图把节点 `blob` 清空、`preview` 保留（v1 口径）并置
  `pruned = true`，`RunView.pruned` 表示这条 run 至少有一个节点输出被删。
  控制台对被 prune 的节点只画保留下来的 preview，不再给「查看完整输出」；
  preview 被截断时可以展开看这份保留文本（按钮是「查看保留的输出」，只读
  保留的预览，不去打已删的 blob）；连 preview 都没有时才显示「输出已按保留
  策略删除」。`GET /runs/{id}/blobs/{digest}` 因文件已删返回 404。
- **GC**：按 run 扫当前 journal 的引用，把 `node.succeeded` / `run.succeeded`
  的 blob 各记一个 owner，`output.pruned` 只摘掉它点名的那一个；snapshot 里的
  视图引用也算 owner（compact 后旧事件可能已删）。owner 集合空了才删文件，
  所以同一 digest 被另一个节点或 run 输出引用时不会误删。snapshot 读不懂时
  不删任何文件（宁留勿删）。顺序是「prune 事件 commit → 再删文件」：崩溃在
  中间只会留下一个孤儿文件，不会留下悬空引用。
- **范围**：只恢复全局配置键；v1 的 per-flow/step `retention` 覆盖**未恢复**
  （v4 IR 没有 `retention` 字段），需要时另开票改 IR 需求文档再实现。旧 v4
  journal 没有 `output.pruned`，按未 prune 读，不新增迁移层。

## 后果

- `src/flow` 的 `#[allow(dead_code)]` 在控制面接线后删除；
- 控制面读走内存投影、写走控制方法；HTTP 层不持有 daemon 状态；
- 旧的 `orchestrate` 引擎、v1 路由、v1 编辑器与 `flow.steps` 配置随 P4 删除；
- 崩溃恢复测试从「注入 crash 点」改为「真杀 daemon + 重启」：v4 的恢复依据
  只有 journal 与文档快照，没有进程内状态可注入。
