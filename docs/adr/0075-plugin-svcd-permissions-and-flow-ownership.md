# 插件访问 `svcd.*` 的权限模型与插件自有 flow 归属

## Status

Accepted（2026-12-26，S1 前置 spike；工作台主线接线前的最小实现）。

## Context

`svcd.call` 桥原先只对 `agent` 插件放行宿主管理工具（ADR-0071），普通插件一律拒绝；而 flow 的 target 投影把整张管理工具表都列成可命名步骤，且派发不看 tier。一旦允许普通插件写/启动 flow，就可以写一条 flow 调 `svcd.install` / `shutdown` / `config_write` 等 Admin 工具，绕过桥的限制。另一方面，插件需要随包注册自己的流水线 flow（webxui 的 workbench 模块），但目前没有「插件自有 flow」的归属、revision 与清理约定，也没有可查询的授权审计。

## Decision

1. **统一权限判定**：`Principal` 取 `Operator` 或 `Plugin(id)`；授权只看一个函数（`permissions::svcd_tool_allowed`），两处调用：
   - `svcd.call` 桥：从槽的插件 id 得 `Plugin(id)`；
   - flow 的 `svcd.*` 步骤派发：按 flow id 查插件 owner，有 owner 则 `Plugin(owner)`，否则 `Operator`（用户自建 / 应用安装的 flow 不被插件限制误伤）。
2. **`webxui` 的最小授权集**：flow 定义读 + 自有 flow 的写/重命名/删除/arm；自有 flow 的 run 启动、查询、submit/approve/signal/recover/retry/cancel/pause/continue/compact；`job_*`（owner 隔离沿用 `JobOwner::Plugin`）。`svcd.install/uninstall/config_write/shutdown/auth_*` 等 Admin/不可逆工具不在授权集。`agent` 保持 ADR-0071 的现有规则不改；未知插件默认无权限。
3. **流程归属**：新增 `<data>/plugin-flow-owners.json`（flow id → 插件 id）。插件经桥写 flow 定义时：
   - 新 flow：记录 owner 为调用插件；已存在且无 owner（用户自建/应用安装）或属于别的插件 → 拒绝；
   - 更新自己的 flow：需带 revision（沿用 store 的乐观并发），成功后 owner 不变；
   - 改名/删除/arm：只有 owner 插件可做；改名搬 owner，删除清 owner；
   - 运行期与起跑时复查：非 agent 插件只能操作 owner 为自己的 flow（defs 列表过滤、run 控制按 run→flow 归属校验）；`flow.runs.start` 与固定 bindings 中的 `svcd.*` target 也按作者权限校验，运行期派发再查一次。
4. **审计**：`<data>/audit/svcd-calls.jsonl`，每条含 `ts/principal/plugin/tool/tier/allowed/reason/flow/run`。桥的判定与 flow 派发的判定都写；写失败不改变授权结果。
5. **停用/卸载清理规则**：宿主不自动删插件自有 flow 与 run（避免静默影响活跃 run）；`flow.def.delete` 由插件/操作员显式执行并清 owner。升级同步与卸载对账由后续插件启动/后台 actor 接线（S2）按 owner/revision 做；本 spike 只提供归属与清理原语。
6. **受限本地安装暂不开放**：未签名安装需要 Admin 的 `svcd.install`。本 spike 保持拒绝，S3 接入工作区发布装配时再以「工作区根 + 显式授权 + 审计」开放，不把 Admin install 作为普通插件通用权限。

## Consequences

- 普通插件（含 webxui）经桥/flow 均无法转授 Admin 工具；用户自建 flow 与 Agent 旧行为不回归。
- 插件 flow 的操作边界清晰：自带 flow 从创建到删除有 owner 校验与审计；但插件的卸载不会自动清 flow（需要后续接线或操作员显式删除），这是有意的安全取舍。
- `plugin-flow-owners.json` 与审计 JSONL 都在 data 根，可随数据目录备份/清理；权限判定表目前内置（webxui/agent），后续若要按安装来源配置授权需再演进，但判定入口已统一，不需要改两处。
- 剩余接线（不在本 spike）：插件启动时 `flow_def_put` 幂等注册、升级同步、卸载对账、后台 actor（S2）；工作区发布装配与受限安装（S3）。
