# P4 控制面：第一性原理设计（#726）

本笔记只回答「P4 的目标形态与接线顺序」，不重复 IR/引擎细节。状态：设计稿，待拍板
三个决策后实施。

## 1. 目标与硬约束

- 仓库只剩一套工作流实现：`flow/2.0` 文档、v4 引擎、v4 控制面、v4 编辑器。
- 不迁移 v1 数据、不转换文档、不保留只读 v1 视图；v1 文档在 API/校验入口明确拒绝。
- 行入口 `/api/v1/flows`、`/api/v1/runs` 的字段按 v4 直接定形，不为兼容 v1 改形状。
- CLI 仍叫 `flow`；本地校验不依赖 daemon。

## 2. 可直接复用的资产

| 资产 | 位置 | 用途 |
|---|---|---|
| 文档/校验/编译 | `src/flow/{doc,validate,compile}.rs` | 读写与静态错误 |
| 引擎 | `src/flow/engine/mod.rs` | `run`/`drive`/`submit`/`approve`/`signal`/`recover`/`cancel` |
| run 事件与状态机 | `src/flow/event.rs`、`run.rs`、`runlog.rs` | journal 权威、`RunView` 投影 |
| journal 存储 | `src/flow/journal/` | append-only + snapshot + fsync |
| 事件重放 | `src/flow/feed.rs` | SSE 快照 + `Last-Event-ID` |
| 子流目录/加载 | `src/flow/catalog.rs`、`loader.rs` | catalog 与组检查 |
| provider seam | `src/flow/provider.rs` | `Provider`/`ProviderSet`/`CallContext` |
| 宿主调用 | `src/daemon/flow.rs`（v1 适配器） | registry→invoke、管理工具、blocking pool 的现成路径 |
| 路径 | `src/platform/paths.rs` | `flows_dir`、`data_dir`、`run_dir` |

## 3. 第一性原理模型

1. **Flow store 是文件，不是数据库**：`flows_dir` 下每个 `flow/2.0` 文件就是一条 flow；
   id/version 以文档为准。列表 = 逐个 parse+validate（带缓存），写入 = 校验后原子替换。
   没有 v1 索引、没有双格式。
2. **Run 是 journal，不是内存对象**：一条 run 一个 journal 目录；`RunView` 由事件投影而来，
   任何 API 读到的状态都由 replay 得出。内存只放 `RunLog` + 文档 + 取消令牌的注册表。
3. **Provider 桥是宿主唯一入口**：daemon 实现 `CapabilityRouter`（registry→provider 声明、
   invoke→调用），引擎只认 `uses` 与绑定，不认识 plugin/MCP/管理工具。v1 的 `HostCalls`
   是这块的现成行为样本，随 v1 一起删除。
4. **绑定点是 run 起点**：`bindings` 在 run 起点解析并写 `run.bound`，此后不替换、不
   fallback。控制面必须能表达「同一 uses 选哪个 provider」，否则多 provider 无解。
5. **API 是投影，不是第二套模型**：`/flows` 是文件投影；`/runs` 是 journal 投影；
   `/runs/{id}/events` 是 `feed::connect` 的传输层；控制动作直接落到引擎函数。
6. **console 是客户端**：编辑器通过 `/flows` 读写、`/flows/validate` 校验、
   `/runs` 启动/订阅；不直接持有宿主状态。
7. **删除按依赖倒序**：先建 v4 路由并让测试走新路径，再切 console，最后删 v1 引擎/编辑器/
   路由/`flow.steps` 配置；删完用 grep 门 + 全量测试收口。

## 4. 建议的 API 面（v4 字段）

- `GET /api/v1/flows` → `[{id, version, valid, issues, triggers, updated_at}]`
- `GET|PUT /api/v1/flows/{id}/definition` → v4 文档 + `revision`
- `POST /api/v1/flows/validate` → `{issues: [{path, code, detail}]}`
- `POST /api/v1/runs` → `{flow, version?, input?, params?, bindings, trigger?}` → `{run_id}`
  （`bindings` 必填，空对象不合法）
- `GET /api/v1/runs` / `GET /api/v1/runs/{id}` → `RunView` 投影（status/nodes/pause/output）
- `GET /api/v1/runs/{id}/events` → SSE，`id:` 用 seq，支持 `Last-Event-ID`
- `POST /api/v1/runs/{id}/{cancel|submit|approve|signal|recover}` → 引擎控制函数
- `DELETE /api/v1/runs/{id}` / `DELETE /api/v1/runs` → 清 journal（保留策略另行）

## 5. 实施切片（每片可独立合入）

1. daemon v4 runtime：`RunRegistry`、journal 根目录、`flows_dir` catalog、
   `HostRouter: CapabilityRouter`（plugin/MCP/管理工具 + blocking pool）。
2. `/api/v1/flows` v4：列表/读写/校验 + v1 拒绝 + 单测。
3. `/api/v1/runs` v4：启动/查询/取消 + 事件流（SSE/replay）+ 单测。
4. 控制动作：submit/approve/signal/recover 与 human/wait/gate 端到端。
5. **triggers**：`interface.triggers` 的 cron/timer 解析、调度挂 daemon tick、触发 run 起点；
   与手动启动共用同一 run 起点（输入、bindings、trigger 字段）。
6. console 切换：编排页、v4 编辑器 save/validate/run transport、删除 v1 入口。
7. 删除 v1：`orchestrate`、v1 路由、旧编辑器、`flow.steps` 配置；grep 门 + 全量测试。
8. CLI：`flow` 本地校验走 v4，触发/查询走控制面；删除 v1 分支。

## 6. 已拍板决策（2026-12-08）

- **D1 绑定 = 显式**：run 启动请求必须带 `bindings`（`uses → provider`）；daemon 只做解析与
  校验，不做歧义兜底。console 在唯一实现时自动预填，多实现时让用户选。
- **D2 事件流 = SSE**：`GET /api/v1/runs/{id}/events`，先 replay 快照再推增量，`id:` 为 seq，
  支持 `Last-Event-ID` 断线重连。
- **D3 triggers 进 P4**：保留 v4 `interface.triggers`（cron/timer）与调度；手动启动与触发启动
  共用同一 run 起点。**代价**：P4 增加一个调度切片（§5.5），编排页的触发按钮按 v4 语义保留。

### 决策带来的约束

- `/api/v1/runs` 启动体的 `bindings` 必填（空对象不合法）；缺失/未注册 provider 在 run
  起点拒绝，不写事件。
- SSE 连接的 `Last-Event-ID` 与 journal seq 对齐；重放必须先快照后增量，避免重复投影。
- trigger 调度器只依赖 `flows_dir` 的 v4 文档与 daemon tick；不做 v1 trigger 兼容。

## 7. 风险

- v1 `HostCalls` 与 v4 桥会有重复实现期：先建新桥、删旧桥在同一片完成。
- 无 async runtime：长调用必须落 blocking pool，事件循环只做 drive 与 journal 写。
- journal 与 SSE 竞态：先 replay 后接 tail，按 seq 去重；断线用 `Last-Event-ID`。
- bindings/secret：secret 值不进 IR 与 API 响应；绑定解析失败在 run 起点拒绝。
