# 桥大结果帧适配与 SDK 读循环健壮性

## Status

Accepted（2026-12-26，S5 前置 spike）。

## Context

- `svcd.call` 桥对能力调用的结果会经 `fit_result`：超过 `RESULT_MAX`（`CALL_FRAME_MAX - 1024`）时把结果落进宿主 blob store，帧里换成 `{"$blob": ..., "size": ...}`。但经桥转发的 `svcd.*` 管理工具（`flow_descriptors`、`flow_defs`、`flow_run` 等）以及 `job_*` 调用作业的回复直接写回插件，**没有走**同一个帧适配；大结果会让帧超过协议 1 MiB 上限。
- SDK `read_loop` 遇到超过 `MAX_FRAME_BYTES` 的入帧会打一行错误然后 **return**，整个插件协议循环退出——宿主不再能调用该插件任何能力（包括 on_pause 回调）。
- 开放普通插件调用 flow/job 控制面后，大结果更常见。

## Decision

1. **桥帧变换**：`wire::control::channel::Reply` 的桥目标与 `JobReplyTarget::Bridge` 增加可选 `FrameTransform`（`Arc<dyn Fn(String) -> String + Send + Sync>`）；daemon 的 `bridge.rs` 为**管理工具回复**与 **job_* 调用作业回复**都挂上 `fitted_reply(paths)`：
   - 回复行长度 ≤ `RESULT_MAX`：原样通过（不重复解析/序列化）；
   - 超限：解析 JSON-RPC 帧，取 `result` 调既有 `fit_result`（超限结果落成 `$blob` 引用并保留原 `id`）；没有 `result` 的超大错误帧或非 JSON 帧改为 `-32603` 明确错误，绝不把超 1 MiB 的帧发给插件；
   - 结果 blob 化失败也返回 `-32603` 错误帧。
2. **权限与审计不受影响**：变换发生在权限判定/审计（S1）之后，只改变回复帧形态，不改变 `svcd.*` 的 allow/deny 与审计记录；`$blob` 只回给已获授权的调用方，blob 仍在宿主 blob store。
3. **SDK `read_loop` 健壮性**：超过 1 MiB 的入帧改为 `-32700` 错误回复后 `continue`（不再 `return`）；非法 JSON / 非对象帧继续按原逻辑回错并继续；EOF/读错误仍是终止条件（宿主关闭连接）。写侧（`write_json`）原本就拒绝超限帧，不改变。
4. **兼容性**：没有协议版本变化；小回复字节级不变；大结果仍是既有能力调用语义里的 `$blob` 引用（可作为 blob 参数传回宿主能力）。宿主与 SDK 的改动互相独立：只升级宿主也让大回复变成 `$blob`，只升级 SDK 则至少不让大帧打死循环。
5. **使用约束（给 webxui 后台 worker）**：
   - 插件进程内共享一个 `Peer`（`Context::peer()` 克隆）即可从后台线程调用宿主；每次调用用 `call_with_budget(..., Some(ms))` 显式给预算，不占 serve 能力线程（S2 `BackgroundRuntime`）；后台任务长结果走任务记录/事件（`background/task`、`flow_run_signal`），不要一次性塞进单帧；
   - 大列表/日志优先用带 limit/游标的接口（`flow_runs_list` 的 `limit`、`flow_logs` 的 `lines`、`job_list` 的分页参数）；确需大对象（大描述符等）时接受 `$blob` 引用或按需分次拉取；
   - 权限模型（S1）决定可调的 `svcd.*`；后台 worker 不要依赖活动会话型接口（S4 已提供按 `session_id` 的查询/审批/交互能力）。

## Consequences

- `svcd.call` 桥的大结果不再能撑破 1 MiB 帧预算；管理工具、调用作业与能力调用在超限结果上语义一致（`$blob`）。
- SDK 协议循环对超限/畸形入帧更耐受：单个坏帧只产生错误帧，连接与后续能力调用继续可用；进程只会在 EOF/读错误时结束读循环。
- 已知限制：本 spike 不给插件新增 blob 下载工具；需要内容的大结果仍走分页/按需接口。大结果判定按序列化后的回复行长度（`RESULT_MAX`），与能力调用路径同一预算。

## Verification

- plugin-manager：`daemon::tests::bridge::an_oversized_management_reply_is_fitted_like_capability_results`（>1 MiB 管理回复被 `$blob` 化且小回复原样通过）+ 既有桥测试（权限/归属/大结果 blob）全部通过；`cargo test --bin svcd` 全量通过。
- plugins SDK：`tests/parallel.rs` 新增 `oversized_frame_keeps_loop_alive`（>1 MiB 入帧回 `-32700`，下一帧正常应答），SDK 全量测试通过。
