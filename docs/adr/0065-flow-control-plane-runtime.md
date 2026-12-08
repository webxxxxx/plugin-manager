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

并发上界就是同时在跑的 run 数（部署档的内存预算已经约束它）；没有全局 run
队列，`flow_max_runs` 这类 v1 执行器参数随 v1 删除。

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
的那份」——定义改了、删了都不影响已起的 run（§2.5「不可变版本」）。

journal 根是 `<data>/flow-runs-v4`，与 v1 的 `<data>/flow-runs/` 分开扫描，
不迁移、不兼容。SSE 的 `Last-Event-ID` 就是 journal 的 `seq`。

### 4. 事件流：先 replay 再增量

`GET /api/v1/runs/{id}/events` 连接时从 journal 重放 `Last-Event-ID` 之后的
事件（新订阅者先拿一帧 `snapshot`），随后从进程内事件环（`flow::feed::Hub`，
每条 run 最近 2048 条）取增量。环里缺口或没有环（daemon 重启过）时回到
journal；续传点已被 compact 掉时退回全量重放并补新快照，不静默丢事件。

### 5. 控制动作是异步接受

`submit` / `approve` / `signal` / `recover` / `cancel` 先对内存投影做快照校验
（run 未知/已结束/不在暂停/`wait_id` 不符 → 409），再投递给 run 线程，HTTP 回
202。真正裁决在引擎里（`closed_waits` 去重、状态机拒绝），客户端以 run 投影
与事件流为准。事件循环不会为等一次控制动作而阻塞。

### 6. 显式绑定

`POST /api/v1/runs` 必须带 `bindings`（`uses → provider`），daemon 只解析与
校验。文档没有任何外部调用（例如纯 human 流程）时允许空对象：那种 run 没有
可歧义的目标，强行要一个假绑定只会挡住它。缺任何一条 `uses` 都是 400。

## 后果

- `src/flow` 的 `#[allow(dead_code)]` 在控制面接线后删除；
- 控制面读走内存投影、写走控制方法；HTTP 层不持有 daemon 状态；
- 旧的 `orchestrate` 引擎、v1 路由、v1 编辑器与 `flow.steps` 配置随 P4 删除；
- 崩溃恢复测试从「注入 crash 点」改为「真杀 daemon + 重启」：v4 的恢复依据
  只有 journal 与文档快照，没有进程内状态可注入。
