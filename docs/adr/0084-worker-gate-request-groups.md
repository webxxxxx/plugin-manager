# ADR-0084：Worker `needs_input` 允许 gate RequestGroup

- 状态：Accepted（2027-01-02）。配套 WebXUI 全链路交付 flow（webxxxxx/plugins ADR-0190）；本 ADR 只改 flow Worker 的 finish 约束与配套文档/测试。
- 关联：`src/daemon/flow_worker/request_group.rs`、`src/flow/work/recovery.rs`、`src/flow/engine/activity.rs`、`docs/flow-semantics.md`。

## 背景与事实

- `RequestKind` 模型中已有 `Question` / `Approval` / `Gate` / `Recovery`，operator HTTP/CLI/MCP 和 WebXUI 待办均已能查询/回答 gate Request。
- 当前 Worker `worker.finish` 的 `validate_finish_group` 只允许 `needs_input` 携带 `question` / `approval` RequestGroup；`gate` 没有生产者，专用 gate 节点属于后续票。于是需要人工确认的 stage gate 无法通过 Worker 上报。
- 现有 flow 引擎规定根 run 顶层平铺 activity、根图不允许回边；不能在活动之外用回边循环实现多轮返工。Agent managed session 可以在同一 WorkUnit 内跨 Attempt 续跑，因此把 stage gate 做成 Worker 的 `needs_input` 可以在同一活动内实现批准/返工循环。

## 决策

1. `WorkerFinish` 的 `needs_input` RequestGroup 允许 `kind` 为 `question`、`approval` 或 `gate`；组内每个 Request 也允许这三种 kind。拒绝 `recovery`、未知 kind、空请求组、重复请求 id、非 needs_input 携带组等既有约束保持不变。
2. `gate` 与问题/审批使用同一 RequestGroup 持久化、回答、幂等、恢复与查询路径：回答创建同 WorkUnit 的新 Attempt，输入为固定 `{answers: {request_id: ...}}`；不消耗 retry 预算；group 状态、deadline、owner/role 投影与 UI 语义沿用既有实现。gate 不设置 deadline，也不由任何自动问题策略代答；是否自动确认由具体 worker/领域自己决定，flow 不隐式自动回答。
3. Request id 在 run 内唯一、同一 WorkUnit 同时只能有一个打开组、迟到/重复回答、租约/fence、取消、重启恢复规则不变。`gate` 不是 recovery：Worker 上报 `needs_input` 不会触发 recovery Request，也不会自动重试。
4. 不新增原生 gate 节点、不改旧 `human`/`wait`/pause 路径、不把 gate Request 映射到旧 wait_id，也不改 flow/2.0 的活动嵌套限制。编辑器/控制台继续显示 gate Request 的通用 schema。
5. Agent 的 `gate` 输入、gate 状态持久化和“未批准不完成”的领域语义由 plugins 仓实现；flow 只验证协议不猜测 Agent 的业务状态。

## 验证方式

- `cargo test --offline -- --test-threads=1` 全量。
- 在 `src/daemon/flow_worker` 的 finish 测试中新增 gate group 被接受、gate request 与组 kind 校验、recovery 被拒绝、needs_input 以外携带 gate 被拒绝等用例；
- 直接复用现有 activity needs_input/回答/恢复测试，确认 gate 组打开的 WorkUnit 进入 waiting、run parked、回答后创建新 Attempt、重启后不丢组；
- 确认 operator 查询/回答接口对 gate 的 `status/deadline/submission_id` 行为与 question/approval 一致。

## 后果与未决

- flow 仍不提供脱离 Worker/活动编排的独立 gate 节点；这属于后续能力，本 ADR 不承诺。
- Agent/managed 的 gate 持久化、返工和真实宿主验收在 plugins 仓的追踪票中完成；本 ADR 不把 agent 侧测试算作 plugin-manager 证据。

## 实现事实与验证（票 #1194）

- 实现：`src/daemon/flow_worker/request_group.rs` 的 finish 校验开放 `question` / `approval` / `gate`，组与每个 Request 分别校验；`recovery`、未知 kind、needs_input 以外携带组仍拒绝。未改 flow 引擎、旧 human/wait、activity 嵌套或 operator Request API。
- 文档同步：`docs/flow-semantics.md`、`docs/run-contract.md`、`GLOSSARY.md` 均改为 question/approval/gate。
- 测试：gate 打开/回答/幂等/重启恢复、回答只创建一个新 Attempt、迟到答案拒绝、gate 回答不消耗重试预算、gate-on-completed/混合组/未知 kind/错误组 kind 拒绝均有覆盖；gate budget 用例拆到 `src/daemon/flow_runtime/durable_recovery_tests/gate_budget.rs` 以守住测试文件行数预算。
- 针对性回归（`feat/1194`）：`flow_worker` 18 passed、`flow_runtime::requests` 的 gate 测试通过、`gate_budget` 1 passed，新增拒绝矩阵通过；`cargo check --all-targets` 在 WSL 通过。
- 全量 `cargo test --offline -- --test-threads=1`：lib/CLI/daemon 等目标通过；`tests/http.rs` 262 passed / 3 failed（`composite::a_fat_composite_package_installs_runs_configures_flows_and_uninstalls_cleanly`、`settings::settings_get_reports_values_sources_and_metadata`、`ui::plugin_web_ui_serves_assets_with_base_and_etag`），均不在本票改动模块；需在宿主环境基线上复核。`node tools/check.mjs size` 仍因本票之外的历史超限失败，本票改动文件不再新增超限。
- 两轴 review：Spec 无剩余发现；Standards 的文件规模、文档 stale、拒绝矩阵、rustfmt 发现均已修复并复核。
