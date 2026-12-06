已合入 main：`e5c4e58a`（feat `b73aaa35`），远端 main 已确认。

## 交付

- 控制台 `STORE` 改为宿主托管的 `store` core（`id === 'store' && hostManaged`）；目录/详情/更新日志走 `storeCall` → `POST /api/v1/call`（`store.search` / `store.detail` / `store.changelog`），删除 `storeRpc` / `storeToken` / `STORE_TOKEN` / 401 重签 / 启动 store 的整条路径。
- 缺 core：插件页顶部显示「系统组件 store 未安装，插件目录不可用」+「去设置安装」（`openSettings('系统组件')`）；不会再试图启动 core。
- 商店页：工具栏「商店」按钮打开 `store-ui` 插件行；未安装时切到「可安装」并提示安装 `store-ui`。
- 设置页：`store` core 从 services 识别，core 目录升级走同一 `storeCall`。
- 宿主：`STORE_ID = store`，`store.search` / `store.download`；install job 与 selfinstall 改走 `registry.call`（core 能力不在 `tools/call` 面上），并用 `store_ready` 把 core 当作无需 start 的组件。
- 老 `plugin-store` 已在 plugins 仓库 `df2e99b` 删除；`docs/index.json` / `plugins.md` 的旧行已去。

## 评审处置

- 补了 core 就绪分支的单测 `store_ready`（core / running plugin / stopped plugin）。
- 补了 `store-missing-points-at-settings` 与 `store-ui-is-the-store-page` 两条检查；`console-has-no-store-token-path` 的注入改成插入 `storeRpc`，`system-core-list-is-host-managed` 的注入改成 cores 过滤块（不再被 STORE 识别行干扰）。
- 删掉已失效的 installLocked 停止锁与对应断言，`install-job-progress-cancel` 只保留进度/取消。
- `?plugin=` 深链：控制台版本格仍开本地详情，ADR 修订里已改成「由 store-ui 页面自己处理」，不再声称控制台用它。
- `tools/call` → `registry.call` 是 core 能力的必要条件（`tools/call` 只聚合 plugin 能力），保留并在票面记录。

## 验证

- `check-console`：150 checks，`--self-test` 150/150 注入被抓；`minify-static --check` current。
- Windows：`cargo test --test http call::` 3、`installs::` 6、`upgrade::` 7；`cargo test --bin svcd` 的 store_ready 单测 1。
- WSL Debian：`call::` 10+3、`installs::` 6、`upgrade::` 16+7，全绿。
- `check.mjs quick`、`guardrail`、`dep-lint` 全绿。

## 发布顺序（未在本次触发）

1. plugins 打 `store-v0.2.0` / `store-ui-v0.1.0`，让 `docs/core.json` 含 `store`。
2. plugin-manager 发版，发布包 `core/` 带出 `store`；控制台即可用。
3. 旧 `plugin-store` 已不再发布，已装机器按「装 store-ui / 卸 plugin-store」手工迁移（项目未上线，不做别名）。
