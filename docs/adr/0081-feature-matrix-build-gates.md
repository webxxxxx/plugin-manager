# 构建特性边界：无 `flow` / 无 `http` 时保持可编译

## Status

Accepted（2026-12-29；修复 `v0.2.19` release 的 ARM lean 构建与 `features` 矩阵；实施票 [#1182](https://github.com/webxxxxx/plugin-manager/issues/1182)）。

## Context

### 当前事实

1. **release 的实际失败。** `v0.2.19` 的 `release` workflow 中，`build / linux / aarch64-unknown-linux-musl` 与 `armv7-unknown-linux-musleabihf` 使用 `--no-default-features --features http` 构建，均在 `src/daemon/permissions.rs:333`、`:368` 报 `cannot find flow in the crate root`。`Cargo.toml` 的 `flow` feature 才启用 `src/flow/`，而 `src/main.rs` 的 `mod flow` 带 `#[cfg(feature = "flow")]`。
2. **`permissions.rs` 的 flow 引用没有随 feature 收口。** `check_bindings` / `check_bindings_value` 引用 `crate::flow::binding::Bindings`；生产调用方只有 `#[cfg(feature = "flow")]` 的 `src/daemon/flow_api.rs`，无 `flow` 构建里它们只剩测试 `bindings_with_admin_svcd_targets_are_refused_for_plugins` 引用。
3. **`manage` 的导出边界与调用方不一致。**
   - `src/manage/ops/component.rs` 的 `parse_ui_scope` 是纯解析函数（本身带 `cfg_attr(not(feature = "http"), allow(dead_code))`），但 `src/manage/mod.rs` 把它和其它 UI 相关函数一起放在 `#[cfg(feature = "http")]` 的 re-export 里；`src/daemon/job_api.rs:343` 与 `src/face/control.rs:349` 在所有构建里都调用它，导致 `lean` 与 `flow-only` 编译失败。
   - `src/manage/model/layout.rs` 的 `manifest_view_with_agent_extensions` 与 `build_manifest_view` 带 `#[cfg(feature = "http")]`，但 `src/daemon/plugins.rs:448` 的 `plugin_manifest`（控制通道/MCP 的 `svcd.plugin_manifest`）在所有构建里调用它，导致 `flow-only` 编译失败。
4. **CI 覆盖面。** `node tools/check.mjs features` 编译 `default / lean / http-only / flow-only`（Windows 另加 `gui`），本地可直接复现；`release.yml` 的 ARM 行就是 `http-only`。`test.yml` 的 `Clippy`、`mem-level`、`guardrails` 另有既有红项，本 ADR 不改它们的契约。

## Decision

1. `src/daemon/permissions.rs` 的 `check_bindings` 与 `check_bindings_value` 加 `#[cfg(feature = "flow")]`；对应测试 `bindings_with_admin_svcd_targets_are_refused_for_plugins` 同样只在 `flow` 下编译。`flow_api` 已在该 feature 下，不需要新的运行时分支。
2. `src/manage/mod.rs` 单独无条件 re-export `parse_ui_scope`；`scoped_bridge_name` 与 `ui_scope` 仍保留在 `#[cfg(feature = "http")]` 下，按实际调用方收口。`parse_ui_scope` 定义上的 `cfg_attr` 随无条件导出移除。
3. `src/manage/model/layout.rs` 去掉 `manifest_view_with_agent_extensions` 与 `build_manifest_view` 的 `#[cfg(feature = "http")]`：`plugin_manifest` 是控制通道/MCP 的常驻能力，不依赖 HTTP。`face/api.rs` 的 HTTP 路由继续复用同一视图函数。
4. 不改任何运行期行为、权限清单、协议或数据格式；不新增 feature 或兼容分支。

## 取舍

- **按调用方收口，而不是把 `permissions.rs` 整个模块挂到 `flow`。** 该模块的 `allowed_for`、`svcd_tool_allowed`、审计与本地安装判定还被无 `flow` 构建的桥调用；只把真正依赖 `crate::flow` 的两个 bindings 检查及其测试收到 `flow` 下，避免权限模块在 lean 构建里整体消失。
- **`plugin_manifest` 不依赖 `http`。** `svcd.plugin_manifest` 是控制通道/MCP 的常驻管理工具，flow-only 构建也需要；因此放开 `manifest_view_with_agent_extensions` / `build_manifest_view` 的 `http` 门，而不是把调用方 `daemon/plugins.rs` 收进 `http`。代价是 lean 构建也带上这段只读 manifest 视图代码，但它没有 HTTP/TLS 依赖。
- **`scoped_bridge_name` / `ui_scope` 保持 `http` 门。** 它们只被 HTTP 页面/路由使用，不随 `parse_ui_scope` 一起放开。

## Consequences

- `--no-default-features --features http`（release 的 ARM lean 行）、`--no-default-features` 与 `--no-default-features --features flow` 均能编译；默认构建行为不变。
- `parse_ui_scope` 在所有构建里可被 `job_api` / `control` 使用；`manifest_view_with_agent_extensions` 在所有构建里可被 `plugin_manifest` 使用。
- `permissions` 模块里依赖 flow 的测试同样只在 `flow` 下编译，无 `flow` 构建不再引用被 feature 配置掉的符号；完整测试集的 `--no-default-features` 编译不在本票范围。

## Verification

- `node tools/check.mjs features`：四行（Windows 加 `gui`）全部通过。
- `cargo check --no-default-features --bin svcd` 与 release 对应的 `cargo check --no-default-features --features http --bin svcd`。
- 受影响单测：`permissions::tests`（10）、`manage::model::layout::tests`（13）、`daemon::job_api::tests`（3）在默认构建下全绿；默认构建的 `cargo check --all-targets` 通过（无新增错误）。
- Linux 侧：WSL Debian 下 `cargo check --no-default-features --features http --bin svcd`、`--features flow` 与 `--no-default-features` 均通过；默认 `linux-check` 通过。
- 不声称修复既有无关红项：`Clippy`（`install_plugin.rs` 的大 Err 变体）、`mem-level` 单测、`guardrails`（arch-map 缺 17 文件映射与 2 条 seam）、`size`（x86_64 musl 6.15 MB 超 2.45 MB 预算）、`perf` / `compat`（fixture 服务未注册）。

## 增量（2027-01-01，#1193）

- **事实**：`main`（333e18f0）的 lean 构建在 `src/daemon/bridge.rs` 失败：`if service == "flow"` 分支与 `handle_flow_worker_bridge` 直接引用只在 `feature = "flow"` 下存在的 `Daemon.flow`。`no-default` 的 0 警告预算还暴露 14 项既有 feature 边界遗留（dispatch 的 flow-only `principal`、permissions 的 flow owner 助手、HTTP-only 的 `storage_package_cap` / `compact_summary`、test-only 的 `MAX_IN_FLIGHT`）。
- **决策**：`bridge.rs` 的 `service == "flow"` 分支与 `handle_flow_worker_bridge` 用 `#[cfg(feature = "flow")]` 门控；无 `flow` 时落入未知服务路径（`-32001`）。`storage_package_cap` 整个函数收进 `feature = "http"`，其 re-export 同步；被无门控测试引用或仅 http 使用的 helper 用 `cfg_attr(not(feature = "http"/"flow"), allow(dead_code))`；test-only 的 `MAX_IN_FLIGHT` 改 `#[cfg(test)]`。不改协议、权限清单或默认/flow 运行期行为。
- **验证**：`node tools/check.mjs no-default` ok（warnings 0/0）；`features` 五行全部写编译通过；`quick` 与 Linux `linux-check` 通过。完整测试集的 `cargo test --no-default-features --bin svcd --no-run` 在 main 上已有 33 个不止本票的既存编译错误（如测试代码访问仅 flow 配置存在的 `Config.deployment`），不在本票范围；lean 契约由编译门验证。
