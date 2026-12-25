# 调用作业与等待预算

## Status

Accepted（2026-12-25）。本文修订 [ADR-0013](0013-service-contract-interface.md) 中「跨调用会话句柄不在 v1 边界内」与超时/取消部分，并补充 [ADR-0024](0024-call-stats-live-in-the-slot-and-land-in-the-log.md)、[ADR-0016](0016-s4-request-handover.md)、[ADR-0033](0033-a-call-number-names-one-request.md)、[ADR-0050](0050-core-capabilities-are-host-managed-packages.md)、[ADR-0051](0051-plugin-reply-projection.md) 的相关边界。实施见宿主 #1167、plugins 仓的 mcp/agent 票。

## Context

当前一次能力调用只有 `Invocation.timeout` 一个超时值，同时承担四件事：

- 调用方愿意等多久；
- 工作是否还活着；
- 工作最多能执行多久；
- MCP 会话/连接是否还活着。

后果已经在外部 MCP server（REA/Ghidra）上出现：provider 级调用超过宿主 30 秒预算时，宿主判 `Timeout`、mcp 组件也判超时并回收会话，结果是 **REA 仍在后台跑完但结果无法交付，`open_binary` 目标被丢弃，旧会话继续占 REA 的 4 个 session 配额**。把全局 `default_timeout` 调到 5 分钟只能掩盖问题：所有调用一起变慢、仍受 `max_timeout` 与插件侧 `Peer` 安全超时限制，超时后依然丢会话。

宿主也没有可复用的调用级 job 抽象：flow 的恢复依赖自己的 journal、冻结定义快照、节点 `effect`/`idempotent` 契约和人工裁决，不能直接当作通用能力 job 的存储；install job 只在内存里且绑定安装流程；blob 只存内容。

## Decision

### 1. 调用作业（call job）

宿主内核把一次能力调用统一表示为一个**调用作业**：带 id、owner、状态（`running` / `completed` / `failed` / `cancelled` / `interrupted`）、等待预算、执行预算、取消、结果或失败。所有能力调用都进入 job 内核；同步的 `tools/call`、`svcd.call` 与 flow step 只是「提交并等待」。

**等待预算与执行预算分离：**

- **等待预算**是调用方愿意等多久。等待到期时：
  - 没有 handle 能力的同步调用仍返回原来的 `Timeout` 失败并终止工作，响应形状不变；
  - 通过 job API 提交的调用返回 `running + job_id`，工作继续，直到执行预算到期或显式取消。
- **执行预算**是一次调用最多执行多久。调用方可以按调用传入，缺省仍是 `default_timeout`，由内核按契约 `max_timeout` 夹取；显式 `0`/负数/非法值拒绝。只有执行预算到期或显式取消才终止工作。

**三类载体统一：** slot、hook/tool-only、builtin 在等待窗口到期时都不终止工作；只有执行预算到期或显式取消才终止（slot 发 `notifications/cancelled` 并丢弃迟到结果，hook 此时才杀进程树，builtin 按自己的取消语义）。`job_wait` 只等待同一个 job 的终态/状态，不中断、不重排、不重新派发、不新建 worker；重复 `job_start` 会产生新的 job id。

### 2. 能力面

宿主内置 `svcd` 新增能力：

| 能力 | 入参 | 行为 |
| --- | --- | --- |
| `job_start` | `{ service, capability, arguments, timeout_ms? }` | 创建并提交一个调用作业，返回 job 视图（含 id/state） |
| `job_wait` | `{ id, wait_ms? }` | 等待同一 job 最多 `wait_ms`（受调用方自身等待预算约束，上限 30 秒）；窗口内完成返回结果，否则返回 running 视图 |
| `job_get` | `{ id }` | 立即返回 job 视图（含状态/结果/失败/时间戳） |
| `job_cancel` | `{ id }` | 请求取消 job；尽力通知上游并标记取消 |
| `job_list` | 可选过滤/limit | 列出调用方可见的 job |

job 视图的 `result` 是能力值，和同步调用的投影一致（大结果照旧走 `$blob`）；失败保留 `{ class, retry, detail }`，不改写成工具错误文本。既有 `tools/call`、`svcd.call` 的请求/结果形状不变，只新增可选的 `timeout_ms` 执行预算（按 Q4 的规则夹取；不需要调用方传预算的旧调用完全不变）。

### 3. 所有权、持久化与重启

- **所有权隔离**：job 归调用方所有（插件、flow run 或管理面操作者）。插件经 `svcd.call` 只能 `get/wait/cancel/list` 自己提交的 job；flow run 只能看自己 run 的 job；宿主控制/MCP 管理面作为操作者可查看和取消全部 job。job id 不跨所有者可操作。
- **只有通过 job API 提交的调用落盘**（job 记录：状态、owner、结果 blob 引用、TTL）。普通同步调用（`tools/call`、`svcd.call`、flow step）只在 daemon 内存里有临时 job 记录，不产生每调用落盘的写放大，也不出现在跨重启的 job 存储里。
- 完成 job 默认保留 1 小时、每 owner 最多 128 条（可配置）；结果内容沿用 blob TTL。运行中的 job 仍受 `max_in_flight` 与 mcp 每 server 并发约束。
- **Agent 插件重启（daemon 仍活着）**：宿主 job 继续运行，Agent 按 job id 重新挂接。
- **daemon 重启**：运行中的 job 标记 `interrupted`，**不自动续跑**；已完成 job 的结果在 TTL 内仍可读取。跨 daemon 重启续跑不在本轮边界内：它需要持久化调用 intent、幂等/副作用契约和人工裁决，不能直接复用 flow 的 run/journal 逻辑。

### 4. Agent

- 所有 Agent 工具调用先同步等待一个默认 10 秒的窗口（可配置）；窗口内完成就作为普通工具结果返回，未完成则自动转后台：`job_start` 后 `job_wait(wait_ms=10s)`，仍未完成就把 `running + job_id` 返回模型。适用于 `exec` 前台调用与 `subagent`；`jobs start` 后台入口不变。
- 扩展现有 `jobs` 工具：增加 `wait` action，`list/output/kill` 同时支持进程 job 与调用作业；不新建 MCP 专用 job 工具。UI 的「后台任务」统一展示进程 job 与调用作业；没有 command 的调用作业用工具名/类型作标签。
- 外部 MCP 工具的执行预算取 mcp core 该 server 的 `timeout_ms`（缺省回落宿主 `default_timeout`）；Agent 侧 `Peer` 安全超时 = 预算 + 余量。
- Agent 的 job 归属 `agent` 插件而非某次工具调用；等待窗口结束/工具调用结束不终止宿主 job。

### 5. mcp core

- `mcp` 仍是独立的宿主托管 core 包，不并入 Agent：flow、编辑器、宿主 `/api/v1/mcp/*` 路由与 Agent 共享它的配置、凭据隔离、会话和回环检查。
- 改为按 server 独立执行队列：不同 server 并行；同一 server 内 `mcp.tools` 与 `mcp.call` 共享一个串行队列；`mcp.servers` 与 status 查询不排队。避免同一 MCP 会话并发和 stdio 单 receiver 抢回复。
- **超时/取消不丢 MCP 会话**：请求超时或取消不重置 `Mcp-Session-Id`、不关闭 stdio 子进程；只在传输/协议失效或组件停止、配置变更时重建，回收时尽力发 MCP `DELETE`/关闭会话。
- **取消为尽力取消**：收到取消或执行预算到期时，向上游发 MCP `notifications/cancelled`（HTTP 与 stdio），job 立即终态，迟到响应丢弃；底层阻塞的 HTTP 读可能要等到上游返回或读超时才释放该 server 的执行槽。这是本轮接受的已知限制，不在本轮把 HTTP 传输重写为可中断读。
- 上游 `mcp.call` 的执行预算与宿主执行预算使用同一 server `timeout_ms` 来源，宿主只做上限夹取。

### 6. flow

flow step 统一走 job 内核但保持同步语义：节点 deadline 作为执行预算，超时/失败按既有 flow 语义处理；本轮不新增 flow 节点的异步 job handle/output 语法、不在 run 视图增加 job 状态。

### 7. 本轮不做

- 进度透传（SDK 暴露 `progressToken`、mcp 转发上游 `notifications/progress`、job 进度查询/事件）留下阶段；本轮只做状态/结果/等待/取消。
- 不改任何插件 manifest；`long_running` / `progress` / `cancellable` 等可选能力字段以后再加。
- 跨 daemon 重启续跑、flow 异步节点、Agent 自动后台之外的新调用模式。
- 调查中发现的旁支问题另开票：mcp 配置 legacy map、`--check-config` 不展开 secret、`mcp.tools` effect 文档/实现冲突、Agent host_tools 依赖 mcp 的 `local` 自调用桥、Agent `mcp_list/mcp_diagnostics` 的 5 秒串行阻塞。

## Consequences

- [ADR-0013](0013-service-contract-interface.md) 的「跨调用会话句柄不在 v1 边界内」被本文取代；`done` 仍一次性交付调用结果，但 job handle 是跨调用的稳定句柄。等待到期与执行预算到期的失败语义按本文区分。
- [ADR-0024](0024-call-stats-live-in-the-slot-and-land-in-the-log.md)：等待窗口到期不再是调用超时，不计入 `err.timeout`、不使服务降级；执行预算到期/显式取消才按实际终态计入。
- [ADR-0016](0016-s4-request-handover.md)：`job_start` / `job_wait` / `job_get` / `job_cancel` / `job_list` 都是短控制往返，长工作由 job 承载，不再靠一个 HTTP 请求占着等；`control_timeout_secs` 仍约束这些短往返，调用方传的 `wait_ms` 不能超出自己的等待预算。
- [ADR-0033](0033-a-call-number-names-one-request.md)：job id 是持久、不透明、跨调用可查询的 id，与进程内 `CallId`/日志 `call=N` 分开。
- [ADR-0050](0050-core-capabilities-are-host-managed-packages.md)：`svcd.call` 帧新增可选的 `timeout_ms` 执行预算；宿主内置 `svcd` 增加上述五个 `job_*` 能力；服务令牌与自调用拒绝规则不变。
- [ADR-0051](0051-plugin-reply-projection.md)：同步调用的能力值投影不变；job 视图的 `result` 字段是能力值，不是 MCP 信封。
- flow 现有 journal/恢复语义不变；不能把 flow journal 当作通用 job 存储。跨 daemon 重启续跑需另立 ADR。

## 备选（未采纳）

- **调大全局 `default_timeout`**：拖累所有调用、仍受 `max_timeout` 和插件侧安全超时限制，且超时后仍丢会话。
- **只做按调用 timeout**：解决单次调用等更久，但等待到期仍会杀工作/丢结果。
- **只在 Agent 层包 job、宿主和 mcp 保持同步**：Agent 重启、flow/其他调用方和宿主重启边界都绕不开，且无法统一三类载体的等待/取消语义。
- **只给 MCP 做专用 job**：外部 MCP 是当前触发点，但通用长调用/取消/等待能力需要落在宿主内核，不能让每个服务各造一套。
- **把 mcp core 并入 Agent**：会让 flow、编辑器、宿主 `/api/v1/mcp/*` 依赖可卸载的 Agent 插件，破坏 core/plugin 边界与凭据隔离。
- **用 flow journal 恢复通用 job**：journal 绑定 flow IR/run/node 与泄漏策略，且是重派发/人工裁决，不是恢复原调用。

## 修订（2026-12-25，#1171）

[ADR-0071](0071-agent-tool-catalog-and-host-capabilities.md) 接管「本轮不做」中
「Agent host_tools 依赖 mcp 的 `local` 自调用桥」的后续，并补充调用作业的内部可见性：
内部预取 job 对模型不可见、operator 仍可查询。ADR-0070 的调用作业内核、等待/执行预算、
mcp 会话与同 server 串行语义不变。

## 修订（2026-12-25，#1177）

持久化与结果常驻分离，内部作业不落盘：

- 普通 job API 作业的元数据统一写 `<data>/run/jobs/index.json`（不含 `result`），结果写
  `<id>.result.json`；启动只读索引，`job_get` / `job_wait` 按需读结果；`job_list` 只返回
  元数据摘要。原「job 记录：结果 blob 引用」的磁盘形态由本条取代，结果内容与 blob TTL
  的口径不变。
- 带 `purpose` 的内部作业不落盘（不写 `run/jobs` 作业文件），不跨 daemon 重启保留；结果保留到
  第一次被 `job_wait` 取走，或终态后最多 30 秒；元数据在 TTL 内留给 operator 查询，并受
  `job_max_per_owner` 约束。超过控制帧上限的结果仍按统一规则走临时 blob。
- 每 owner 增加结果字节上限 `job_result_bytes_per_owner`（默认 64 MiB），与
  `job_max_per_owner` 一起按完成时间淘汰最旧的已完成作业及其结果文件。旧单文件、内联
  `result` 的作业记录不做兼容，启动时清理。
- `job_wait` / `job_get` / `job_cancel` 的参数与返回形状、daemon 重启把运行中 job 标
  `interrupted` 的语义不变。

## 修订（2026-12-25，同步临时作业结果释放）

无 `purpose`、不落盘的同步临时作业在结果交付给调用方（以及已登记的等待者）后即释放结果值，
只保留元数据到 TTL；`job_get` 对这类作业不再返回已交付的结果。同步调用的请求与结果形状、
`job_list` 的摘要形状不变。
