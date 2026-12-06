# 控制台、商店与安装/更新事务的 seam

## Status

Accepted（2026-11-30）。实现 #394。
C 方案的契约票；B 方案（资源检索 `search` + `download` 拆分）与宿主 install job 的最终形状。
项目未正式上线，**不保留兼容别名**：`release_asset`、`?embed=1`、`svcd:installed` 都直接删除，不写回退路径。

## Context

- 控制台是 daemon 自托管的单页（`/`，`src/assets/console/index.html`），管本机插件：已装清单、启停、自启、配置、日志、导入/导出、删除、信任、设置。它随核心发布；`--no-default-features` 的 lean 构建没有 HTTP 面。
- `plugin-store` 是一个普通插件（`webxxxxx/plugins`），管远端资源：多源目录、平台/device 过滤、详情、下载、svcd 发布资产。它可以独立安装/升级/卸载；没有它，核心和本地安装仍然工作。
- 两者在「已装清单」和「安装/升级」上看起来重叠，但它们是两个数据源、两个生命周期、两个更新节奏。
- daemon 没有 TLS/HTTP 客户端（`selfinstall::upgrade` 的注释写明下载在 store）；「目录/网络」不能搬进核心。反过来，store 是插件，首装之前不存在，不能承担启停/配置/日志/信任/设置这些宿主权限语义。
- 现在有三处重复/绕路：
  1. **安装绕一圈**：store 下载到自己的数据目录 → `package_blob` → 浏览器取字节 → 浏览器再 `POST /api/v1/plugins`。浏览器当字节泵，store 和宿主各有一套 status。
  2. **两套空间判断**：宿主已经返回 `need`/`installed`/`free`/`root`/`roots`（`manage/ops/install_plugin/root.rs`），控制台和 store 仍各自算「直接装 / 卸旧版 / 拒绝」，各自弹框、各自选根。
  3. **`release_asset` 特例**：宿主自更新通过 `plugin-store.release_asset` 查清单、下载资产；同一家 store 的插件目录却走 `list`/`detail`。两个接口，两套语义。
- 隐式契约：控制台硬编码 `plugin-store` id，store 硬编码 `?plugin=` / `postMessage`，`tests/http/ui.rs` 甚至断言字符串。没有文档、没有统一形状。

### 已接线

- console `/` → `openPluginUI` → 同源 iframe `/plugin-ui/{id}/{token}/` → store 页面；未运行按 #388 先启动。
- console 版本格 → store `?plugin=<id>`；store 以 `body.embedded` 隐藏列表，只留详情。
- store → `GET /api/v1/services`（已装版本/变体）、`GET /api/v1/disk`、blob 端点、`POST /api/v1/plugins`、`POST /api/v1/services/{id}/start`。
- store 页 → 自己的 `install` / `install_status` / `package_blob`；下载到 store 数据目录，再交给浏览器。
- host `selfinstall::upgrade` → `plugin-store.release_asset`（listing 或 blob）→ store `release.rs` → GitHub Releases / 镜像。
- store → `postMessage({type:"svcd:close-plugin-window"})` → console 关窗并重刷列表。

### 未接线 / 目标

- 控制台原生「已安装 / 可用」两视图 + 「待更新」过滤器 + 「上传安装」动作。
- 宿主 install job：`POST/GET/DELETE /api/v1/installs`；下载、校验、空间、选根、落盘、状态只有一套。
- store 的资源检索/下载：`search({kind:"plugin"|"core"})` + `download({kind, ...})`；`release_asset` 删除。
- store 页也使用宿主 install job；不再自己编排安装、空间、blob。
- 删除 `?embed=1`、`svcd:installed`、`release_asset`；不保留别名。

## Decision

### 1. 三个事实，各有唯一 owner

| 事实 | owner | 来源 | 不做什么 |
|---|---|---|---|
| 本机事实 | 控制台 | `GET /api/v1/services` + 宿主 ops | 不抓远端目录，不替 store 下载 |
| 资源事实 | `plugin-store` | 插件目录 `plugins.json/md`、GitHub Releases / 镜像、详情、下载 | 不拥有已装生命周期，不替宿主做验签/空间/选根，不拥有安装状态 |
| 安装/更新事务 | daemon | `POST/GET/DELETE /api/v1/installs`、`POST /api/v1/plugins`（本地）、`GET /disk` | 不做 UI 文案，不猜下载卷 |

「已装版本」只有一个来源：`/api/v1/services`。商店行上的「已安装 / 可升级」是由它派生的显示，不是第二份 inventory。

### 2. 控制台是唯一管理界面

信息架构：

- **已安装**（默认）：全部 local 插件；生命周期操作；有更新的行显示 `可更新 → x.y.z`。
- **可用**：`资源目录 ∩ 未安装 ∩ 平台/设备兼容`。与已安装互斥；已安装的插件不在这里重复出现。
- **待更新**：已安装的一个**过滤器 / 徽标**（`local ∧ remote ∧ remote > local`），不是平级的第三个视图。若产品坚持要独立入口，就做成「更新队列」（批量、失败列表、忽略版本），但不要做第二个「已安装」列表。
- **上传安装**：工具栏动作，不是视图。
- 搜索：当前视图内搜索；`可用` 用 store 的 `search(kind:"plugin", query)` 做服务端搜索/分页，`已安装` 客户端过滤。
- 计数：已安装恒有；可用/待更新在目录未加载或离线时显示 `—`，不阻塞已安装。
- 没有 store：隐藏「可安装」「待更新」，保留「已安装」+「上传安装」；不留空 tab。

控制台**原生渲染**目录：同一套 tokens、表格/卡片、按钮、徽标、弹窗、toast。不嵌入 store 页面，不用 `?embed=1`。

### 3. 宿主拥有 install job

```
POST   /api/v1/installs
  { source: "catalog", store: "plugin-store",
    name, version, platform, device,
    strategy, enable, allow_hooks, root? }
  -> 202 { job }
  -> 507 / 409 + error.data（预检失败，不建 job）

GET    /api/v1/installs/{job}   -> { phase, percent, verdict, root, error, ... }
DELETE /api/v1/installs/{job}   -> 取消（下载可停；安装尽力）
GET    /api/v1/installs         -> 活跃 / 最近 job
```

- 状态机：`queued -> downloading -> verifying -> installing -> done`；`failed` / `cancelled`。
- `downloading` 的进度来自 store 的 `download(kind="plugin")`；`verifying`/`installing` 来自宿主安装管线。
- **预检在下载之前**：目标根 + host temp 都要够；不够返回现有 507 的 `error.data`，两个 UI 用同一份数字弹「卸载旧版再装」。
- 下载落 **host temp**；宿主从文件安装，浏览器不碰字节。
- 空间判断只有一份：`install_plugin/root.rs`；UI 只渲染 `verdict`。
- 一个安装 job 同时只跑一个；批量更新由控制台排队，并发 `POST` 返回 409 + 当前 job id。
- job 在 daemon 里，关页面不中断；daemon 重启后 job 丢失，启动时按 `temp_retention_secs` 清孤儿文件，UI 显示「安装被中断，请重试」。
- 成功/失败/取消都清理 host temp；job registry 有界（活跃 1 + 最近固定条数）。
- 本地「上传安装」保持现有 `POST /api/v1/plugins` 同步路径（已经归宿主）；以后可并入同一个 job，让状态/取消/进度只有一套。

### 4. store 是资源检索 + 下载适配器

公开工具：

```
search({kind:"plugin", query, page, platform, device})
  -> 目录行（原 list）
search({kind:"core", repo?, platform?})
  -> { kind:"core", id:"svcd", version, assets:[...], sumsAsset, source }
detail({kind:"plugin", name})
  -> Markdown / 元数据
refresh()
  -> 触发后台刷新
download({kind:"core", asset})
  -> blob / host temp（归档、SHA256SUMS）
download({kind:"plugin", name, version, platform, device, target})
  -> host temp 文件（插件包；由宿主 install job 调用）
```

- `release_asset` 删除；不保留别名。`list` 也删除，统一为 `search(kind:"plugin")`。
- store 页也改用宿主的 install job；页面不再调用自己的 install/status/package_blob，不再算空间/选根/取 blob；507 对话框直接用宿主 `error.data`。
- store 的 Rust 侧保留 `release.rs`（GitHub Releases / 镜像 / token / ETag / 缓存 / 预发布 / 资产命名）；它只是 `search(kind="core")` 与 `download(kind="core")` 的实现，不是公开安装 API。
- 插件包下载改为 `$SVCD_TEMP_DIR`（host temp），不再落 store 的 `data/temp`；包缓存消失，host temp 由宿主清理。
- 只接受受控的 `kind`/`repo`/资产名；不允许宿主或页面传任意 URL；`download` 只允许已知资源。

### 5. 自更新

- `check`：`search({kind:"core", repo})` → `{version, assets, sumsAsset}`；`pick_asset` 按 `target` 选归档；`update_available` 比较版本。
- `apply`：`download({kind:"core", asset: archive})` + `download({kind:"core", asset: "SHA256SUMS"})` → SHA256 校验 → 解包/替换/重启。
- 宿主仍然自己判断「有没有新版本、要不要升」；store 只提供检索清单和字节。
- 不验签，只校验 SHA256SUMS（与现状一致）；这是发布信道信任，不是签名信任。要改签名另立 ADR。

### 6. 契约

| seam | 方向 | 形状 |
|---|---|---|
| `GET /api/v1/services` | console/store 页 → host | 本机事实（含 `kind:core/plugin`） |
| `POST/GET/DELETE /api/v1/installs` | console/store 页 → host | 目录安装 job；预检 + 状态 + 取消 |
| `POST /api/v1/plugins` | console → host | 本地 `.spk` 同步安装（已有） |
| `GET /api/v1/disk` | console/store 页 → host | 空间/根；verdict 由 install job 预检给出 |
| `search(kind="plugin")` / `detail` / `refresh` | console → store | 目录检索/详情/刷新，经 `POST /api/v1/call`（#645 修订；原 `/plugin-ui/{id}/{token}/rpc`） |
| `search(kind="core")` | host → store | svcd 发布清单（版本/资产/SHA256SUMS 名） |
| `download(kind="core")` | host → store | 发布资产 → blob/host temp |
| `download(kind="plugin")` | host → store | 插件包 → host temp |
| `release_asset` | — | **删除**；无别名 |
| `?embed=1` / `svcd:installed` | — | **删除**；控制台原生渲染，不再嵌页面 |
| `?plugin=` | console → store 页 | 仅独立商店页的详情深链，保留（可选） |

契约按当前代码形状管理，不做历史兼容；跨仓库同时发布。

### 7. 不变式

- **I1 自足**：未装 `plugin-store` 时，控制台仍能装本地包、启停、配置、日志、导出、删除；只是没有可用/待更新。
- **I2 事务唯一**：任何 UI 不得自行判定验签、平台、空间、选根；只渲染宿主的 `verdict`、job 状态与错误。
- **I3 网络在 store**：宿主不抓 URL；store 只访问受控的目录/发布源；下载落 host temp。
- **I4 状态唯一**：安装状态只有宿主 install job；store 的下载进度是 job 的一个阶段，不单独暴露给 UI。
- **I5 本机事实唯一**：已装版本只来自 `/api/v1/services`。
- **I6 一个渲染器**：控制台原生渲染目录；不嵌入 store 页；样式一致是结构性的，不靠主题变量对齐。
- **I7 无别名**：项目未上线，旧工具名/旧参数直接删除，不写回退路径。

### 8. 非目标 / 延后

- 不新增 `kind=core_plugin`：core 服务与 plugin 是两种来源，不是同一种东西的显示模式。
- 不做 C（核心发布并入 CI 目录、`release.rs` 退休）：那是跨仓库发布工程；B 先把 `release_asset` 拆干净。
- 不做通用 panel contract：目录提供方目前只有 `plugin-store` 一个 adapter。
- 不改自更新信任模型（仍 SHA256，不验签）。
- 不把本地上传并入 install job（可以后续做，先保证目录安装一条路）。

## Considered options

- **安装编排放在浏览器（现状）**：store 下载 → package_blob → 浏览器 → 宿主。双重拷贝、两套 status、两套空间逻辑。否决。
- **安装 job 归宿主（本 ADR）**：宿主调 store 下载到 host temp，自己校验/落盘/状态。选它。
- **`release_asset` 保留**：少改动，但 `list`/`release_asset` 两套接口，`search` 覆盖不了 core。否决。
- **`release_asset` 拆成 `search` + `download`（本 ADR）**：统一资源接口；宿主决定更新；store 仍是网络适配器。选它。
- **核心发布并入目录（C）**：最统一，但需要 CI 生成 core 资源条目、扩展 schema、跨仓库信任。延后。
- **控制台嵌 store 页（`?embed=1`）**：样式难完全一致，搜索/焦点跨文档。否决。
- **控制台原生渲染（本 ADR）**：一个渲染器；store 只提供 `search`/`detail`/`download`。选它。

## Consequences

- **宿主**：新增 install job（有界 registry、取消、清理、重启语义、预检、并发）；`selfinstall` 改调 `search`/`download`；`release_asset` 引用全部删除。
- **store**：`list`/`release_asset` 改为 `search(kind)`/`download(kind)`；插件包下载改 host temp；store 页改用宿主 job；API 破坏性变更，无别名。
- **控制台**：原生目录 UI（已安装/可用/待更新过滤/上传）；`CatalogSource` 只含 `search`/`detail`/`refresh`；`InstallClient` 调宿主 job；不再嵌 store 页。
- **文档**：README、`docs/core-selection-spec.md`、`docs/plugin-blob.md`、`docs/architecture.md` §14、GLOSSARY 同步。
- **测试**：宿主 install job 状态机/预检/取消/清理/并发；自更新 `search`/`download`；store 工具参数/错误/下载；控制台两视图/过滤器/空态；商店页使用宿主 job。
- **跨仓库**：plugin-manager 与 webxxxxx/plugins 同时发版；旧版 store 只保留只读 `search`/`detail` 兼容不在本 ADR 范围（未上线，不保留）。
- **安全**：`search` 只接受受控 kind/source；`download` 不接任意 URL；store 是签名插件，宿主仍做验签/平台/空间；自更新仍 SHA256，不验签。

## 图

实线 = 现状，虚线 = 本 ADR 的目标；红框 = 当前决策。

```mermaid
flowchart TD
  C["控制台 / 独立商店页"]:::actor
  SVC["GET /api/v1/services<br/>本机事实"]:::host
  S["plugin-store<br/>search · detail · refresh · download"]:::store
  R["release.rs<br/>GitHub Releases / 镜像"]:::adapter
  CAT["插件目录<br/>plugins.json/md"]:::adapter
  NET["远端目录 / 发布包"]:::ext
  J["宿主 install job<br/>POST/GET/DELETE /api/v1/installs"]:::host
  P["宿主安装管线<br/>验签 · 平台 · 空间 · 落盘"]:::host

  C -->|"现状：list / detail / ?plugin="| S
  S --> CAT --> NET
  S --> R --> NET
  C -->|"现状：install / install_status / package_blob"| S
  C -->|"现状：取 blob → POST /plugins"| P
  P --> SVC

  C -.->|"目标：search(kind=plugin) / detail"| S
  C -.->|"目标：POST/GET /installs"| J
  J -.->|"download(kind=plugin) → host temp"| S
  S -.->|"host temp 文件"| J
  J -.-> P
  P -.-> SVC

  H["宿主 selfinstall<br/>check / apply"]:::host
  H -->|"现状：release_asset"| S
  H -.->|"目标：search(kind=core)"| S
  H -.->|"目标：download(kind=core)"| S

  D{{"当前决策<br/>install/status 与 release_asset 的归属"}}:::decision
  J -.-> D
  H -.-> D

  D -.->|"A 浏览器编排 / 保留 release_asset"| A1["双重拷贝、两套 status、两套接口"]:::cost
  A1 -.-> A2["否决"]:::risk

  D -.->|"B 宿主 job + search/download（本 ADR）"| B1["宿主事务；store 只检索/下载"]:::chosen
  B1 -.-> B2["一套状态；一个资源接口；无别名"]:::chosen

  D -.->|"C 核心发布并入目录"| C1["CI 生成 core 资源；retire release.rs"]:::cost
  C1 -.-> C2["延后：跨仓库发布工程"]:::risk

classDef actor fill:#eef2ff,stroke:#94a3b8,color:#0f172a
classDef host fill:#f5f3ff,stroke:#6d28d9,color:#0f172a
classDef store fill:#eaf7ef,stroke:#178050,color:#0f172a
classDef adapter fill:#fff7e6,stroke:#b45309,color:#0f172a
classDef ext fill:#f3f4f6,stroke:#6b7280,color:#0f172a
classDef decision fill:#fff1f2,stroke:#e11d48,stroke-width:2px,color:#0f172a
classDef chosen fill:#e9f7ef,stroke:#178050,stroke-width:2px,color:#0f172a
classDef cost fill:#fff7e6,stroke:#b45309,color:#0f172a
classDef risk fill:#fdf0f0,stroke:#c94040,color:#0f172a
```
## 修订（2026-12-05，`webxxxxx/plugins#47` / `#623`）

- `kind=core` 的「svcd 发布」半区改名 **`kind=release` + `name=svcd`**，行为与原来
  完全一致（同样的镜像优先/回落、ETag 重验证、`assets`/`sumsAsset` 形状）。`core`
  从此只指**宿主托管的 core 包目录**（[ADR-0050](0050-core-capabilities-are-host-managed-packages.md)），
  本 store 还没接入时返回一条可操作的错误。
- 本仓消费方 `selfinstall::upgrade` 与新 store 同批发版，不保留旧拼写别名（沿用本
  ADR 的约定）。正文里出现的 `search(kind="core")` / `download(kind="core")` 按上文
  历史记录读。

## 修订（2026-12-06，#645）

控制台调商店能力的 seam 从 `/plugin-ui/{id}/{token}/rpc` 改到 **`POST /api/v1/call`**：

```json
{ "name": "store.search", "arguments": { "kind": "plugin", "page": 1 } }
```

- 宿主把请求转成 daemon 的 `registry.call`，用 `tools_call_result` 投影：能力值 200、
  工具错误 502 `capability_failed`、未知能力 404、坏 body 400。
- 控制台不再需要 per-plugin UI token，也没有 401 重签逻辑；core 包（无 UI）也能被
  控制台查询。
- `/plugin-ui/{id}/{token}/rpc` 保留给**插件自己的页面**，仍只转该插件自己的能力。
- 商店本身拆成 `store`（core，无 UI）+ `store-ui`（plugin，现有页面 + `svcd.call`
  代理）是 #53/#646 的修改；本节只改控制台到能力的 seam，安装事务与 `/api/v1/installs`
  的形状不变。

## 修订（2026-12-06，#646）：商店拆成 `store` core + `store-ui`

- 资源事实的 owner 从 `plugin-store` 插件改为 **`store` core 包**（检索/详情/
  更新日志/下载）；`store-ui` 是 UI 插件，页面原样保留，代理经 `svcd.call`
  调 core（见 [ADR-0050](0050-core-capabilities-are-host-managed-packages.md) 的
  同日修订）。
- 控制台经 `POST /api/v1/call` 调 `store.*`（#645）；install job 的 `store`
  字段填 `store`，下载能力是 `store.download`。
- `?plugin=<id>` 深链由 `store-ui` 页面自己处理；控制台的版本格仍打开本地
  详情，不再依赖商店页。
- 缺 `store` 时控制台不提示；`store-ui` 清单声明 `dependencies: ["store"]`，
  宿主在 `svc.start store-ui` 时拒绝（`missing dependencies: store`，见 #649）。
