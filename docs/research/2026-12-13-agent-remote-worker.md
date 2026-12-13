# 远程 worker 的现有地基与边界（#932）

> 调研日期：2026-12-13（Asia/Shanghai）。
> 范围：回答 #932 / 父地图 #927——「把执行放到远程 worker」在今天的地基上碰到哪些
> seam、哪些契约能承载、哪些要新开域、数据/产物/日志/审批/密钥跨机传输的现状。
> 方法：只读 `plugin-manager`（main 工作树与 `research/agent-remote-worker`）与
> `plugins` 仓库，以源码与 ADR 为一手来源；凡推断标「推断」，凡没查到标「未确认」。
> **本文不写实现方案**，只给事实、候选边界与风险。

---

## 0. 结论

1. **远程/集群在代码里是零。** 没有 `src/cluster/`，`src/` 里 grep 不到
   `cluster`，`svcd.conf` 没有节点/集群键。`docs/architecture.md:462` 明说
   「`cluster/` 等第一个文件出现时再建」，`docs/architecture.md:310` 重复了同一条。
   远程只存在于三处文字承诺：`Contract`/`ImplRef` 的注释、ADR-0011/0015、以及
   README 路线图里的「`ImplRef` 只差一个远程 adapter」。
2. **「远程 worker」不是一个 seam，是四个，且不在同一层。** 远程能力 adapter 在
   服务契约层（`ImplRef` + `Launcher` + `Wire`）；远程 flow provider 在编排派发层
   （`Bindings` → `HostRequest::Resolve/Call`）；远程 flow worker 在执行层
   （`flow::worker::WorkerHost` + 本机 journal）；远程 workspace/构建机在这三者
   之上，**仓库里连词条都没有**（`workspace` 在 `docs/`、`GLOSSARY.md` 中无命中）。
3. **能原样跨机的只有「契约值」。** 能力名、参数/结果 schema、`effect`、
   `idempotent`、`stream` 声明、失败 `{class, retry, detail}`、`timeout`/内联上限
   都是值而不是进程细节，`Instance` 已在调用入口做本地拒绝与归一
   （`src/kernel/contract.rs:492-526`）。`Wire::call` 还预留了 `EventSink` 事件面，
   所以「跨机事件流」在契约层有位置——但今天没有任何跨机 transport 实现。
4. **不能原样跨机的是整个数据面。** run journal 是 `<data>/run/flow` 下的本机文件、
   唯一写者是 run 线程；输出 blob 是本机内容寻址存储；日志是本机文件且明确不做
   汇聚；审批走本机控制通道；包签名信任是本地文件。详见 §1.3。
5. **今天唯一能跨机的现成面是 HTTP。** `bind` 默认 `127.0.0.1:8787`，非回环要
   `auth_passwd` 的 Bearer，没有服务端 TLS；`POST /api/v1/call` 与 `flow.runs.*`
   可用，但它们是**投影到本地控制通道的薄代理**（`support::rpc_response` 连本机
   UDS/命名管道），不是远程执行协议。跨机用它 = 一台机器远程操作另一台，不是
   「服务/run 在远程节点上运行」。
6. **第一版可落点（候选）**：先做「远程能力 adapter + 远程服务的声明面」这一个小
   切片，它复用契约值、不碰 flow 引擎；远程 flow worker 应推迟到 journal/存储的
   共享或复制有决定之后；远程 workspace/构建机先当远程能力的消费者，不新开域。

---

## 1. 事实清单

### 1.1 代码里与远程/运行时载体有关的地基

| 资产 | 位置 | 今天的事实 |
|---|---|---|
| 四种运行方式的承诺 | `src/kernel/contract.rs:1-7` | 注释写「本机进程、内置、复合、远程只实现同一个 `Wire`，由装配点按 `ImplRef::tag` 注册的 `Launcher` 创建」。复合服务的 v1 模型已删除（flow 不再注册成服务，ADR-0065；ADR-0052 已 superseded），只剩「本机进程 / 内置 / 远程」三种待实现。 |
| `ImplRef{tag, binding}` | `src/kernel/contract.rs:255-259` | `tag` 决定哪个 `Launcher`，`binding` 只有那个 launcher 看得懂。形状已就位，**没有远程 tag**。 |
| `Launcher` / `Launchers` | `src/kernel/contract.rs:608-655` | `tag → 工厂` 的注册表；未知 tag 归 `ImplementationError`。新增运行载体按设计「只加一个 launcher」。 |
| 生产装配点 | `src/supervise/ops/host.rs:105-113` | **只注册了 `builtin` 一个 tag**。`memory`（`src/kernel/memory.rs:144`）只出现在测试/一致性套件里。 |
| 载体互斥 | `src/kernel/registry.rs:263-272`、`371-379` | `Carrier` = `Slot` / `Launcher` / `Tool` / `None`；`exec` 与 `impl_ref` 同时存在是 `Conflict`。`impl_ref` 的注释（`registry.rs:213-215`）写「内置 `svc` 命名 `tag=builtin`」。 |
| `Wire` 的两个真实实现 | `src/supervise/ops/builtin_adapter.rs:273`、`src/supervise/ops/slot/handle.rs:135` | 只有 `BuiltinWire` 与 `SlotWire`。**没有 HTTP/远程 wire**；`MemoryWire` 是测试件。 |
| `ImplRef` 的外部声明面 | `docs/adr/0015-exec-services-default-to-slot.md:24` | 明说「`ImplRef` 不进入外部 `services.d` / `.spk` schema；等复合/远程有真实调用方再引入」。→ 今天**没有任何办法**把「这个服务由远程实现」写进配置或插件包。 |
| 放置词条 | `GLOSSARY.md:563` | 只有「决定一个服务实例在哪个节点上运行」这一行定义，没有对应类型、配置或代码。 |
| profile/容量 | `docs/adr/0066-capacity-mode-for-pc-and-server.md` | `profile` 由本机内存与核数推导，是**单机**容量模型；没有节点容量、没有放置输入。 |
| flow provider seam | `src/flow/provider.rs:1-8` | run 起点把 `uses` 解析成 provider，router 只按 provider id 派发；`timeout` 是协作式（`CallContext::deadline_ms`，无抢占）。 |
| flow 绑定解析 | `src/flow/binding.rs:1-10` | `bindings` 在 run 起点一次性解析，结果写进 `run.bound`，飞行中不替换、不做 fallback。 |
| 宿主桥 | `src/daemon/flow_runtime/host.rs:32-49`；`docs/adr/0065-flow-control-plane-runtime.md` §1 | run 线程**从不碰 `Supervisor`**，只通过 `HostRequest::{Resolve, Call}` 的 mpsc 发请求，结果经 reply channel 回来。provider 调用必须回到 daemon 事件循环。 |
| run 线程 | `src/daemon/flow_runtime/worker.rs:1-6`、`mod.rs:1046` | 每条 run 一条 `std::thread`，线程持有 `RunLog`（唯一写者）、文档、Plan、取消令牌。 |
| worker 释放/唤起 seam | `src/flow/worker.rs:1-36`、`30-49` | 只有 `before_release` / `after_wake` 两个方法；**`Standalone` 是仓库内唯一实现**，两个方法都 `Ok(())`。ADR-0064 明说本仓库不写网络调用、空闲计时器或宿主进程管理。 |
| seam 接线 | `src/daemon/flow_runtime/mod.rs:901`（release）、`recovery.rs:131`（wake） | 启动恢复前 `wake`，关停先 `release`；都是本机调用路径。 |
| 流程能调 HTTP 的现成能力 | `src/kernel/builtin.rs:52-122` | 内置 `url.get` / `head` / `post` / `put` / `sse` / `ws`，带 `Effect::Read` 等契约声明。→ **flow 今天就能调远程 HTTP**，但那是「flow 作者自己发请求」，不是远程执行载体，契约的 effect/idempotent/审批语义全部由作者自己承担。 |

结论：内核**预留了**一个干净的远程载体接缝（`ImplRef` + `Launcher` + `Wire`），但
只做到「接口存在」；外部声明面被 ADR-0015 明确挡住，生产只装配 `builtin`。

### 1.2 文档里与远程有关的承诺（全部是方向）

| 来源 | 原话要点 |
|---|---|
| `docs/adr/0011-service-contract-is-the-only-composition-point.md:6,8,14,18` | 运行方式只实现契约、不定义新接口；**集群只能让契约指向远程实例，编排不得知道节点存在**；契约里不许出现进程/端口/重启次数，否则「复合与远程就要开特判」；实现专属能力只能放进实现内部。 |
| `docs/adr/0015-exec-services-default-to-slot.md:10,24` | `ImplRef` 只用于槽之外的载体（内置 + 未来的复合/远程）；没有 `tag=process`；不进外部 schema。 |
| `docs/architecture.md:93,136,142,150,526` | 「集群：决定服务在哪台机器上运行——无」「远程节点由 `cluster` 负责——无」；「远程对编排透明仍是方向：flow 只认 `uses`/绑定，背后是本机还是远程由绑定解析决定」；`ImplRef` 只用于「内置 `svc`；未来的复合/远程」。 |
| `README.md:382` | 路线图「集群」行：「契约的 `ImplRef` 只差一个远程 adapter；**远程注册、健康、调度、跨机调用都还没有**」。 |
| `GLOSSARY.md:202` | 服务契约定义里把「本机进程、组合、远程节点与内置实现」并列为同一种服务。 |
| `docs/research/2026-12-06-flow-durable-execution.md:25` | 「不做：全量命令重放、**分布式 worker、跨机恢复**、把 run 状态搬进嵌入式数据库」——分布式 worker 在持久执行调研里是明确排除项。 |

即：ADR 承诺远程「应通过契约实现、编排不得感知」，但**没有一份 ADR 定义过远程
拓扑、节点身份、调用协议或放置算法**。远程相关决策仍是空白。

### 1.3 数据 / 产物 / 日志 / 审批 / 密钥的跨机现状

| 面 | 位置与事实 | 跨机现状 |
|---|---|---|
| run 状态（journal） | `src/platform/paths.rs:60`：journal 根是 `<data>/run/flow`；ADR-0065 §1：run 线程持有 `RunLog`（**唯一写者**）；`GLOSSARY.md:307`：append-only 事件段 + meta + snapshot，跨进程恢复靠打开 journal | 本机文件；两台机器同时写同一条 run 会破坏唯一写者。没有复制、没有租约、没有 fencing。 |
| 输出/产物（blob） | `docs/plugin-blob.md`：内容寻址 blob 存在宿主数据目录，`$blobPath` 经 `SVCD_TEMP_DIR` 环境变量交给插件，宿主校验后落盘；journal 只存 `sha256:` 引用与 preview（`GLOSSARY.md:307`）；blob 归属 run 目录、不做跨 run GC | 本机内容存储；控制帧上限 1 MiB，大对象只传引用。跨机要么共享同一存储，要么新增传输协议——两者都不存在。 |
| 日志 | `GLOSSARY.md:559`：`<logs>/flows.log` 由 v4 运行时**独占写入**；ADR-0065:169 重复该事实；`docs/core-selection-spec.md:437,440`：`svc logs` 只做本机合并，**不做远程 syslog、不做汇聚、不双写** | 本机文件 + HTTP tail 接口。跨机没有汇聚、没有归属规则（哪台写 `flows.log` 未定）。 |
| 审批（gate / wait / interrupted） | `flow.runs.approve` / `submit` / `signal` / `recover` 是控制方法（`src/face/flow_control.rs:234-260`），经控制通道/HTTP 到 run 线程的 `Command` 队列；ADR-0061 的 effect/idempotent 裁决是**本机恢复策略** | 本机单一权威。跨机后「谁有权批、批的是哪台」没有身份与路由模型。 |
| 密钥/签名 | 仓库内 `release-key.pub` / `docs/signing.pub`；信任列表是本地 store（`POST/GET/DELETE /api/v1/trust`，`src/face/api.rs:143,174,175`）；`allow_insecure_install` 是本地 conf 开关（ADR-0009） | 信任不跨机分发；远程安装/远程发布需要信任同步或中心信任源，未定。 |
| 控制面暴露 | `svcd.conf.example:24` 默认 `bind = 127.0.0.1:8787`；非回环必须 `auth_passwd`（`docs/core-selection-spec.md:51,336`），否则降级回环；回环免登录（ADR-0010/0043）；**没有服务端 TLS**（`src/` 里 TLS 只出现在 outbound `url`/vendor_login 客户端）；Windows 命名管道做不了远程客户端（ADR-0041:29），Unix UDS 只在本机 | 跨机唯一入口是明文 HTTP + 单一共享 Bearer，或外置反向代理/隧道。没有节点级身份、mTLS、token 轮换。 |
| HTTP 调用的真实路径 | `src/face/api/call.rs:16-50`：`POST /api/v1/call` 解析 `<service>.<capability>` 后走 `support::rpc_response(<control_dir>, "registry.call", …)`——即**连本机控制通道**；`src/wire/control/channel.rs:1`：「The local control channel: CLI/MCP clients ↔ the supervisor」 | HTTP 面是本地控制通道的投影，不是远程 RPC。`CallId`（`GLOSSARY.md` 调用号）是进程内序号，不跨重启唯一。 |
| flow 控制方法 | `flow.defs` / `flow.runs.*` 全部经同一控制通道；`POST /api/v1/flows`、`/api/v1/runs` 是投影（`src/face/flow_control.rs`） | 同上：跨机 = 远程操作本机 daemon，而非远程执行。 |

### 1.4 `plugins` 仓库

- grep `远程|remote|cluster|worker` 的命中**全部是线程池/并发语义**（`sdk/rust/src/runtime.rs` 的
  `tools/call` worker 池、`plugin-ui.mjs` 的并发 worker），没有集群、节点、远程执行概念。
- 插件 SDK 的传输是 stdio；宿主与插件的身份凭证是 spawn 时注入的
  `SVCD_PLUGIN_TOKEN`，**只活这一次 spawn、不落盘、不进 URL**（`plugins/README.md:1215`）。
- 结论：远程地基**不能从 plugins 仓库借**；插件侧协议（长度前缀/NDJSON over stdio）
  是进程内管道语义，天然不跨机。

---

## 2. 三种「远程 worker」分别碰到的 seam

先给一张总表，再逐条展开。

| 含义 | 现有 seam | 能承载多少 | 缺什么 |
|---|---|---|---|
| A. 远程能力 adapter | `ImplRef{tag}` + `Launcher` + `Wire`（`kernel/contract.rs`） | 契约值、调用信封、事件流、失败类别**全部可复用** | 外部声明面（ADR-0015 挡住）、远程 wire/transport、节点身份与授权 |
| B. 远程 flow provider | `Bindings` → `HostRequest::Resolve` → registry；`HostRequest::Call` 回事件循环（`daemon/flow_runtime/host.rs`） | 绑定已在 journal 里落定（`run.bound`），语义稳定 | provider 是进程内对象；调用必须回 daemon 事件循环；跨机等于换宿主桥传输 |
| C. 远程 flow worker | `flow::worker::WorkerHost` 两方法 + journal 恢复路径（ADR-0064） | 「能不能杀 / 起来恢复什么」的判定与恢复路径可复用 | run 线程、journal 唯一写者、blob、feed/SSE、控制命令队列全是本机 |
| D. 远程 workspace/构建机 | **无**（`workspace` 在 docs/GLOSSARY 无词条；构建在工作树外的 `tools/cli`） | 只有 `manage` 的 install job / trust 可作为上层消费者 | 全缺；不构成独立 domain seam |

### 2.1 A：远程能力 adapter（服务契约层）

**Seam 是真的。** `Contract` 是值，`Wire` 是「开始一次调用 + 事件 + 完成回调」的
两个入口（`src/kernel/contract.rs:492-506`），内核在 `Instance::call` 上统一做
「能力不在面 / 参数超内联 / timeout 为零」的本地拒绝（`:521-526`）。ADR-0011 的
设计正是「远程实现补到同一个 `Wire`，编排与调用方不感知」。

**能承载**：能力面与 schema、`effect`/`idempotent`/`stream` 声明、失败
`{class, retry, detail}`、`timeout` 上限、事件流（`EventSink`）。这些都不含
进程/端口细节，跨机语义成立——前提是远程侧真的按同一份 `Contract` 校验与归一。

**缺**：
1. **声明面**：`ImplRef` 不进 `services.d`/`.spk`（ADR-0015:24），生产只装配
   `builtin`（`host.rs:105-113`）→ 今天无法表达「这个服务由远程实现」。
2. **transport**：没有远程 `Wire` 实现，也没有跨机调用信封（`CallId` 是进程内序号，
   `Invocation.trace` 里那个号不跨机）。
3. **健康/生命周期**：`Control::{Ensure,Quiesce,Probe}` 在生产路径上**没有调用者**
   （`contract.rs:502-505` 注释；ADR-0015 把 exec 服务生命周期交给监督槽），
   跨机健康探测等于新开一条路径。
4. **身份**：远程实现要知道「我是谁、调用者是谁」，今天只有全机共享密码。

### 2.2 B：远程 flow provider（编排派发层）

run 起点 `Bindings` 只写 `{"provider": "<id>"}`（`src/flow/binding.rs`），解析一次、
落进 `run.bound`，飞行中不换（`binding.rs:1-10`）。派发时 run 线程把
`HostRequest::Call` 发回 daemon 事件循环，`CallRequest` 带 flow/uses/binding/input/
`deadline_ms` 与 reply channel（`src/daemon/flow_runtime/host.rs:43-49`）。

**能承载**：绑定语义已经稳定且可持久化——把 provider 换成「远程 provider」不改
flow 定义、不改 journal 形状，这正是 ADR-0011「远程对编排透明」的落点。

**缺**：provider 是宿主进程内的对象；`HostRequest::Call` 的 reply 是
`std::sync::mpsc`。把调用搬到远程，动的不是「新增一个 provider adapter」，而是
**宿主桥的传输**——它同时被 `Resolve`（读本地 registry）与 `Call` 共用。换句话说：
远程 provider 是「host bridge 换传输」的问题，不是 flow 领域的问题。

另外，flow 今天已经可以「调远程」：`url.get/post/put/sse/ws` 是内置能力
（`src/kernel/builtin.rs:52-122`），flow 作者可以直接写 HTTP 节点。这是**替代路径
的证据**，也是风险：它会诱导人们用 flow 作者自担的方式绕过契约语义（effect、
幂等、审批、失败类别），而不是等远程载体。

### 2.3 C：远程 flow worker（执行位置层）

`WorkerHost` 只有两个方法，`Standalone` 是唯一实现（`src/flow/worker.rs:30-49`）；
ADR-0064 把边界写得很死：**接口在仓库内，平台代理在仓库外**，本仓库不写网络调用
与空闲计时器；释放是「终态 + 暂停」的整体判定，`running`/`queued` 一律 blocked，
在飞调用的裁决留在 ADR-0061 的恢复策略里。

**能承载**：唤醒不需要新状态机——打开 journal 从暂停/未决处继续，就是
daemon 重启的同一条路（ADR-0064 决策节）。`release` / `wake` 的接线点已经存在
（`daemon/flow_runtime/mod.rs:901`、`recovery.rs:131`）。

**缺**（跨机后全部暴露）：
1. run 线程是 `std::thread`，线程本身就属于某个进程；「远程 worker」= 线程在另一台
   机器上跑，等于把 `RunLog` 与执行器整体搬走。
2. journal 是**唯一写者**的本机文件（ADR-0065 §1）——两台机器不能同时推进同一条
   run，需要租约/fencing，而这两样仓库里都没有。
3. provider 调用必须回 **哪台** 的 daemon 事件循环？`HostRequest` 是进程内 channel，
   跨机要先决定「调用在本机派发还是远程派发」。
4. blob、feed/SSE、控制命令队列、`Clock`（注入式，`CallContext::deadline_ms` 是
   协作式超时）都按本机假设写死。
5. 日志双写者问题：`flows.log` 唯一写者（ADR-0065:169），跨机后谁写未定。
6. `docs/research/2026-12-06-flow-durable-execution.md:25` 明确把「分布式 worker、
   跨机恢复」列为不做项——远程 flow worker 与这份调研的边界直接冲突，需要新决策。

### 2.4 D：远程 workspace / 构建机

- `plugin-manager` 里**没有 workspace 概念**：`docs/`、`GLOSSARY.md` 中 `workspace`
  无命中；与「机器上的目录/构建」最接近的是 `manage`（安装、配置、校验）与
  `face/install_job.rs`（宿主拥有的安装事务，按本机 temp 与 blob 保留清理），
  以及仓库外的 `tools/cli`（`plugin-tools build`）。
- 因此 D 在 plugin-manager 里**没有 seam 可接**。它不是第 5 个运行载体，而是
  A/B/C 之上的一层消费者：需要一个「工作区/任务」实体、一个执行位置字段、一套
  「出 workspace 要人批」的审批路由。
- 已有的可复用件只有：`manage` 的 install job 生命周期形状（有界 job 表、
  202/轮询、重启丢 job）、`trust`、`blob` 上传/下载面。这些解决「包怎么过去」，
  不解决「在哪执行、谁批准」。

---

## 3. 哪些已有契约能承载，哪些要新开域

| 需求 | 现有承载体 | 判断 |
|---|---|---|
| 能力面、调用信封、失败类别、effect/幂等/stream 声明 | `Contract` / `Wire` / `Failure`（`kernel/contract.rs`） | **能原样承载**；这是 ADR-0011 的既有承诺，无需新域 |
| 一个服务由谁实现 | `ImplRef{tag}` + `Launcher`（内核已留） | **载体能承载，声明面缺**：外部 schema 没有 `impl_ref` 字段（ADR-0015:24） |
| 一次能力调用的跨机传输 | 无（只有 stdio 与本地控制通道） | **要新开**：一种 `Wire` 的远程实现 + 调用信封（关联 id、预算、超时、取消） |
| 事件/流跨机 | `Wire::call` 的 `EventSink`（契约层有位置） | **半有**：契约有位置，无 transport、无背压/重连约定 |
| 远程健康/探活 | `Settled`/`Health`（`kernel/contract.rs`） | **半有**：状态语义可复用，但 `Control::Probe` 生产上无调用者 |
| 放置（服务在哪台跑） | `GLOSSARY.md:563` 只有词条 | **新开域** `cluster/`（第一个文件出现时创建，architecture:310/462） |
| 节点身份与授权 | 无（共享 `auth_passwd` Bearer；回环免登录） | **要新开或外置**（mTLS/反向代理/节点 token 三选一未定） |
| run 状态/journal 跨机 | 本机文件 + 唯一写者 | **要新开**（共享存储 / 复制 / 租约+fencing 都未定） |
| blob/产物跨机 | 本机内容存储 + `$blobPath` 本地临时目录 | **要新开**（共享存储或传输协议） |
| 日志跨机 | 本机文件、无汇聚（core-selection-spec:440） | **要新开**（若远程 worker 要可观测） |
| 审批跨机 | `flow.runs.approve` 等控制方法（本机权威） | **半有**：方法面可复用，缺身份/路由/审计归属 |
| 远程 workspace/构建机 | 无 | **新开**，且应等 A/B/C 定形后再定 |

**候选边界（供后续 grilling/决策票，不是实现方案）：**

- `cluster/` 只做三件事：节点名册、放置决定、远程载体的装配；不碰 flow 引擎、
  不碰 journal。放置的输入需要节点容量（今天的 `profile` 是本机内存推导，
  ADR-0066，不是节点容量）。
- 跨机传输属于 `wire/`（新增一种 transport），不属于 `cluster/` 的领域逻辑；
  ADR-0011「契约里不许出现端口/进程」同样适用于传输层：传输是装配点的事。
- 远程 flow worker 的边界应与「分布式 worker」明确切开：ADR-0064 的
  `WorkerHost` 是「同一台机器的进程生命周期」，不是「另一台机器上的执行器」；
  两者复用同一个类型名会让「杀进程」与「跨机迁移」混在一个 seam 里。
- 远程 workspace 不应成为第 4 种 `Wire`：它是消费者（工作区实体 + 执行位置 +
  审批路由），不是服务载体。

**第一版可落点（候选）：**

1. 最小可用：**远程能力 adapter**——`tag=remote` 的一个 `Launcher`，binding 至少
   要能表达「哪台 + 哪个服务」；复用 `Contract` 的校验与失败归一，新增最小调用
   信封。它不需要 flow 改动，也不需要 journal 改动，是 ADR-0011 承诺的最小切片。
2. 配套但必须先于实现决策的：远程服务的**声明面**（`ImplRef` 是否进
   `services.d`/`.spk`、还是只留在装配点）与**节点身份/授权**（今天没有）。
3. 明确不建议第一版做：远程 flow worker（journal 唯一写者与宿主桥都是本机假设，
   等于重做持久化层）；远程 workspace（没有实体，且依赖审批位置语义）。

---

## 4. 风险

1. **授权与身份是最大空洞。** 跨机只有「明文 HTTP + 全机共享 `auth_passwd`
   Bearer」；回环免登录（ADR-0043）；没有节点身份、没有 mTLS、没有 token 轮换、
   没有服务端 TLS。远程部署等于把管理面暴露在共享密码之后。
2. **单写者会被跨机打破。** journal 与 `flows.log` 都是唯一写者（ADR-0065 §1 /
   :169）；仓促做「同一 run 两台机器都能推进」会直接写坏权威状态。需要租约或
   fencing，而两者都没有。
3. **在飞调用的归属**。ADR-0061 的 effect/idempotent 裁决发生在**本机恢复路径**；
   跨机后「未知 in-flight 属于谁、由谁裁决」没有模型。ADR-0064 的释放判定只是
   「现在能不能杀」，不替恢复策略裁决。
4. **大对象与控制帧**。`max_inline` 与 1 MiB 帧上限决定了参数/结果只能走 blob；
   而 blob 是本机内容寻址存储 + `$blobPath` 本地临时目录，跨机天然断裂。
5. **失败类别语义**。`Failure{class, retry, detail}` 的词汇可用，但「远程不可达」
   「远程超时」是谁的实现失败、能不能自动重试，现有 Class 没有跨机口径；
   `detail` 又禁止被上层解析（ADR-0013），不能靠字符串补救。
6. **审计与日志归属**。`flows.log` 唯一写者、日志无汇聚：远程执行后
   「谁记录、记录在哪、跨机怎么对时」都未定。
7. **签名与信任**。远程安装/远程发布需要信任同步；今天是本地 trust store 与
   仓库内公钥，没有分发模型。ADR-0009 的 `allow_insecure_install` 是本地开关，
   不应被远程面继承。
8. **「对编排透明」可能被绑定的持久性反噬**。`bindings` 一次性解析并写进 journal
   （`binding.rs:1-10`），远程节点换机/下线后已有 run 不能漂移——这是既有语义的
   优点，但也是运维坑：远程放置的变更必须走新 run 或显式恢复。
9. **已有替代路径会稀释设计**。`url.*` 让 flow 今天就能「调远程」；如果不先定
   远程载体的语义，实际使用会先长成「flow 作者手写 HTTP」，之后很难收回到契约里。
10. **D 层的审批语义依赖执行位置**。地图已定「workspace 内自动、出 workspace 要
    人批」；今天 flow 节点没有「位置」字段，也没有 workspace 实体，越晚定越容易
    把审批写进错误的层。

---

## 5. 未确认

1. 目标里「远程 worker」的所指：父地图 #927 只写「把执行放到远程 worker」，与
   「编程工作区/构建机」并列提到，但**没有说 A/B/C 哪个是真目标**。三种含义的
   成本相差一个数量级。
2. 仓库外是否已有平台代理在实现 `WorkerHost`（ADR-0064 说「平台代理在仓库外」），
   未见到代码或仓库；若已有，会改变 C 的起点。
3. `plugins` 仓库只读了 README/SDK 目录与 grep 结果，未逐份读 `changelog/`；
   不排除有远程相关计划。结论「没有可借的远程地基」基于当前 grep。
4. 远程调用的网络暴露形态（TLS 终止、反向代理、mTLS、节点 token）未在任何 ADR
   里定；本文只记录「今天是什么」，不评优劣。
5. 是否接受「跨机调用 = 明文 HTTP + Bearer」这一既成事实；若不接受，需要新 ADR，
   且会决定第一版能否上线。
6. 远程 flow worker 是否需要「跨机恢复」：`flow-durable-execution` 调研明确列为
   不做，但那张票早于本目标，需维护者确认边界是否变了。
7. 共享存储（blob/journal）是否在目标内：若不在，C 应先于 A 被否掉；若在，
   需要先定存储域，而 `storage` 在架构里不是独立领域（architecture:526）。

---

## 6. 下一步建议（研究/决策，不含实现）

- 先让维护者回答 §5.1：远程 worker 指 A/B/C 哪个；这一个答案决定后续所有票。
- 若选 A：开一张决策票定「远程服务的声明面 + 节点身份/授权」，再开实现票；
  在此之前不要动 `services.d`/`.spk` schema。
- 若选 C：先开一张票定「journal/blob 的跨机权威模型」（共享存储还是复制），
  否则 `WorkerHost` 接出去也没有可信状态。
- D 不在 plugin-manager 现有 seam 上，建议等 A/B/C 定形后作为上层能力另起研究。
