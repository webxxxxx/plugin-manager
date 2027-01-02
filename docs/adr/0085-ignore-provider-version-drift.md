# 0085 派发与 Worker 领取不再按 provider 精确版本失效

- 日期：2027-01-02
- 状态：Accepted
- 关联代码：`src/daemon/flow_runtime/host.rs`、`src/flow/provider.rs`、`src/daemon/flow_worker/mod.rs`、`src/daemon/bridge.rs`、`src/daemon/flow_runtime/worker_events.rs`、相关测试

## 背景

用户现场（PdfCraft）：WebXUI 0.3.216 期间启动的 delivery run `run-1798898971209-6` 停在 `require`；将 WebXUI 升级到 0.3.221 后，下一次 flow 调用报错并使 run 失败：

`provider webxui 在 run 绑定后变了（需求 webxui.wb_flow_delivery_check@0 / 绑定版本 0.3.216）`

当前事实：

- 插件服务契约版本 `service.contract.version` 必须等于插件版本（`kernel/registry.rs::check_identity`），不能由 manifest 单独声明稳定契约版本；每次 WebXUI 补丁升级都会让 provider 版本从 0.3.216 变为 0.3.221。
- `daemon/flow_runtime/host.rs` 派发时比较 `target.contract.version != binding.version` 以及 effect/idempotent/stream；版本不同返回 `provider_changed`。
- `flow/provider.rs::ProviderSet::call`（引擎/测试路径）同样比较 `decl.version != binding.version`。
- `daemon/flow_worker/mod.rs::version_matches` 在 `worker.claim` 时要求已观察到的 provider 版本等于 `WorkUnit.binding.version`，否则跳过该排队 Attempt；版本观察由 `bridge.rs` 在调用前写入。升级 provider 会让旧绑定的排队 WorkUnit 无法被领取。
- run 起点 `bindings::resolve`/`major_matches` 已按 `uses` 的 major 与 provider 契约版本的主版本校验；绑定结构记录 provider、version、effect、idempotent、stream。
- 当前 host 版本 0.2.20；运行中的 svcd 以 `run --foreground` 运行。

## 决策

1. 派发与领取不再比较 provider 精确版本（插件版本）：
   - `flow_runtime/host.rs` 的 `changed` 只保留能力不存在、effect/idempotent/stream 与 run 绑定不一致；移除 `target.contract.version != binding.version`，错误文案不再声称版本变化。
   - `flow/provider.rs::ProviderSet::call` 同样移除 `decl.version != binding.version`，保留 requirement/effect/idempotent/stream 检查。
   - `flow_worker` 移除 `version_matches` 精确版本门槛与 `provider_versions` 观察链路（`observe_provider_version`、`bridge.rs` 调用、`worker_events.rs` 方法），旧的排队 Attempt 不会因 provider 升级而被永久跳过。
2. run 起点的 major 兼容检查（`uses@major`）保持不变；已绑定 run 的兼容性改由能力存在性与 effect/idempotent/stream 声明检查保障。provider 作者如需破坏性变更，应更改能力名/契约声明或通过恢复/新 run 迁移，不能依赖插件版本号阻断旧 run。
3. 保留错误类 `provider_changed` 用于真正的契约声明变化或能力消失，不再用于版本号变化。
4. 文档同步：更新 GLOSSARY、ADR-0058 与 ADR-0083 中“按精确版本匹配/拒绝”的表述；本 ADR 为后续修订。

## 取舍

- 插件补丁升级不再中断已绑定 run 或让排队 Attempt 卡住；代价是宿主不再保证运行中的 run 使用启动时完全相同版本的 provider 实现。provider 必须保持同能力声明的向后兼容，破坏性改动需要改变签名或走新 run。
- 删除版本观察状态后，`worker.claim` 只按 provider id、WorkUnit 状态/重试时间和租约条件筛选；effect/idempotent/stream 的派发兼容检查仍在 host 派发侧执行。
- 仅修复宿主；不改 WebXUI 版本号/绑定格式，不恢复已失败的旧 run（用户需重新启动流程）。

## 验证方式

- host Rust 测试：更新 `a_provider_version_change_after_binding_is_accepted`（引擎 ProviderSet）、bridge 升级 provider 后旧排队 Attempt 可领取、移除/改写 worker 版本门槛测试；新增/保留 effect/idempotent/stream 变化触发 `provider_changed` 的覆盖（如已有测试）。
- 全量 `cargo test --offline`；`node tools/check.mjs size`（如适用）。
- 构建 host 0.2.21，安装并重启 svcd；确认运行版本与新二进制一致，插件/flow 服务恢复。必要时用临时项目验证新 run 正常；不自动改动用户 PdfCraft 需求，由用户点击重新启动流程。

## 实现事实（#1195）

- `src/daemon/flow_runtime/host.rs`：派发 `changed` 判断移除 `target.contract.version != binding.version`，保留能力不存在/effect/idempotent/stream 不一致；错误文案去掉绑定版本，只列 effect/idempotent/stream。
- `src/flow/provider.rs`：`ProviderSet::call` 移除 `decl.version != binding.version`，保留 requirement/effect/idempotent/stream 校验。
- `src/daemon/flow_worker/mod.rs`：移除 `provider_versions`、`observe_provider_version`、`version_matches` 与 claim 中的版本跳过；`bridge.rs` 与 `flow_runtime/worker_events.rs` 的版本观察调用/方法删除。
- 测试：`flow/engine/tests.rs` 改为 `a_provider_version_change_after_binding_is_accepted` 并新增 `a_provider_contract_change_after_binding_is_rejected`（idempotent 变化仍失败）；`daemon/tests/bridge.rs` provider 升级后旧排队 Attempt 仍可领取；删除 `durable_recovery_tests.rs` 的版本门测试。
- 文档：GLOSSARY worker claim 与 `uses` 版本说明、ADR-0058/0083 同步；Cargo.toml/Cargo.lock 版本 0.2.21。
- 验证（分支 `fix/provider-version-gate`，2027-01-02）：`cargo test --offline --bins -- --test-threads=1` **2273 passed / 0 failed**；targeted engine/bridge/durable tests 均通过。完整 `cargo test --offline -- --test-threads=1` 在 http 测试有 3 项失败（`settings_get_reports_values_sources_and_metadata` 87 vs 86、`plugin_web_ui_serves_assets_with_base_and_etag` Accept 头差异、`a_fat_composite_package_installs_runs_configures_flows_and_uninstalls_cleanly`），在未修改的 main 上单独重跑同样失败，属基线问题；其余 262 项通过。
- `node tools/check.mjs size` 报告 25 项既有超限，与未修改 main 基线相同；本次改动未新增超限文件。
- 部署（2027-01-02）：`cargo build --release --offline --features gui` 构建 0.2.21；安装器因重写 `D:\svcd\config\svcd.conf` 被本地拒绝访问（daemon 已停止仍失败），改为停止 daemon 后安全备份并替换 `svcd/svc/plugin/flow/mcp.exe` 五个二进制（SHA-256 与新 release 一致）。启动后 `GET /api/v1/version` 返回 `0.2.21`、features `flow,gui,http`；`svcd status` running（PID 13932）；agent/deck/deckcraft/webxui 插件均 running（webxui 0.3.221）。未对真实宿主做跨版本升级穿越验证（由 host engine/bridge 测试覆盖）；用户 PdfCraft 的旧 failed run `run-1798898971209-6` 保持 failed，需在页面点击“重新启动全链路流程”创建新 run。旧宿主 0.2.20 二进制备份已清理。
