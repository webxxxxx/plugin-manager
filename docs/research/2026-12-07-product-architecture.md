# 产品最终形态与架构：作者、运行时、发布、组合、平台

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 输入：[从 IR 到应用](2026-12-07-ir-to-app-compiler-runtime.md)、
> [ADR-0056](../adr/0056-flow-is-a-workflow-ir.md)、
> [通用流格式设计](2026-12-07-flow-universal-format-design.md)。
>
> 本文把最终产品拆成五层，并明确：**第一阶段只做「编辑器 + 执行」，但哪些扩展位现在就必须留，
> 否则第 2–5 阶段会推倒重来。**

---

## 0. 摘要

### 0.1 产品不是「工作流编辑器」，而是「可发布、可组合、可计费的交互式服务工厂」

五个产品能力对应五个架构层：

| # | 产品能力 | 架构层 | 核心对象 |
|---|---|---|---|
| 1 | 控制台拖拽生成 IR、可执行 | **作者层 + 运行时** | IR、Run |
| 2 | 发布为 service，Web 访问，结果渐进出现，人工输入暂停/恢复 | **发布层 + 页面投影** | Service、Page、RunEvent、Wait |
| 3 | 发布为 app，交互与 Web 一致 | **打包层** | App Package、Desktop profile |
| 4 | Web 服务编辑器，多个 IR 组合成服务，定制输入输出组件与位置 | **组合层** | Composition、PageManifest |
| 5 | 多租户、secret、发布/收费/平台抽成 | **平台层** | Tenant、Secret、Catalog、Price、Meter |

### 0.2 第一性原理：这个产品的核心不是 IR，是「Run」

用户真正消费的是**一次正在发生、可以看、可以打断、可以恢复的运行**，不是一段 JSON。

- IR 是**行为**；
- Run 是**事实**（持久、可订阅、可恢复）；
- Page 是 Run 的**投影**（按数据/事件渲染成表单、图片、表格、时间线）；
- Service 是**被发布的一次 Run 模板**（IR + Page + 权限 + 价格）；
- App 是 Service 的**本地打包**；
- Composition 是**多个 Service/IR 的页面级组合**；
- 平台是**身份、secret、计量、计费、目录**。

**如果第一阶段把「执行」做成同步请求/响应，第 2–5 阶段会全部返工。** 第一阶段可以不实现人工输入，
但必须把 **Run 的持久化 + 事件流 + 页面投影** 这条骨架立起来。

### 0.3 第一阶段的最小正确形态

```
编辑器（拖拽） → IR（版本化） → 编译器/校验 → Run（持久、事件流）
                                                   │
                                        页面投影（同一套 view renderer）
                                                   │
                              控制台运行面板 = 未来的 service 页面的第一版
```

不是「点执行 → 等最终 JSON → 弹一个结果框」，而是「点执行 → 页面出现 run → 节点结果依次出现 →
需要人填表就暂停 → 提交继续」。

---

## 1. 核心交互模型：Run 是资源，Page 是投影

### 1.1 一次 run 的生命周期

```
queued → running ──节点自动执行──► 结果事件 ──► 页面追加显示
                    │
                    ├─ human 节点 ──► paused(wait_input) ──► 页面显示表单
                    │                                      │
                    │                                      用户提交
                    │                                      ▼
                    └──────────────────────────────── running → succeeded/failed/cancelled
```

关键点：

- **不需要人工数据的节点自动往下跑**；每个节点的输出都以事件形式发布，页面按到达顺序渲染。
- **需要人工数据的节点**让 run 进入 `paused(wait_input)`；页面显示一个表单；提交后 run 继续。
- 页面刷新/换设备：run 不丢，页面用 `run_id` 重新订阅事件，按快照 + 事件重建。
- 失败/取消：页面显示失败块与可重试/可恢复动作；run 的终态不依赖页面是否打开。

### 1.2 事件流

最小事件集（版本化 schema）：

| 事件 | 载荷 | 页面行为 |
|---|---|---|
| `run.started` | run_id、service、version、input | 初始化页面 |
| `node.started` | node_id、attempt | 显示进度/骨架 |
| `node.succeeded` | node_id、output、view hint | 追加结果块 |
| `node.failed` | node_id、class、detail | 显示失败块 |
| `human.requested` | node_id、wait_id、form schema、timeout | 显示表单 |
| `human.submitted` | wait_id、values | 收起表单/显示已提交 |
| `run.succeeded` / `run.failed` / `run.cancelled` | run_id、output/error | 终态块 |
| `log` / `metric` | 级别、字段 | 可选折叠面板 |

传输：SSE 优先（浏览器单向够用；提交走 POST），WebSocket 可选。  
事件带 `seq`，支持 `Last-Event-ID` 重放；晚加入者先拿 run 快照再订阅。

### 1.3 结果如何变成页面

节点输出不直接决定 UI；页面用 **view binding** 把「数据源」映射到「显示组件」：

```json
{
  "schema": 1,
  "service": "nightly-report",
  "layout": {
    "slots": {
      "main": [
        {"id": "input",  "source": "interface.input", "view": {"kind": "form"}},
        {"id": "report", "source": "/nodes/report/out", "view": {"kind": "auto"}, "order": 10},
        {"id": "chart",  "source": "/nodes/chart/out",  "view": {"kind": "image"}, "order": 20}
      ]
    }
  }
}
```

- `view.kind`：`auto` / `form` / `text` / `table` / `image` / `timeline` / `json` / `custom:<id>`。
- `auto` 按数据类型选默认渲染器：对象→表单/表格、字符串→文本、图片 URL/二进制→图片、数组→表格。
- `source`：`interface.input` / `/nodes/<id>/out` / `run.events`。
- `order`、`slot`、`props`：位置与组件参数；这正是第 4 阶段「组合编辑器」要编辑的东西。
- 页面 manifest 与 IR 分开：IR 不知道 UI 组件，UI 可以换渲染器/布局而不改 IR。

### 1.4 人工输入节点

```json
{
  "id": "approve",
  "kind": "human",
  "form": {
    "schema": {
      "type": "object",
      "properties": {"approved": {"type": "boolean"}, "comment": {"type": "string"}},
      "required": ["approved"]
    }
  },
  "timeout_secs": 3600,
  "out": {"$from": "/reply"}
}
```

- run 到该节点 → `paused(wait_input)`，发 `human.requested`，携带 `wait_id` 与表单 schema。
- 用户提交 → `POST /runs/{id}/waits/{wait_id}`（幂等键）→ run 继续，节点输出 = 提交值。
- 超时/取消：按 `timeout_secs` / `on_timeout` 收口；默认 `fail`，可配置 `cancel`。
- 权限：谁能提交由 service 的访问策略决定；公开/付费 service 的提交也要走同一入口。

第一阶段可以**只定义 schema/事件**，不实现完整的人工节点 UI；但 run 状态机与事件里要留
`paused(wait_input)` 这个位置，否则第 2 阶段要改状态机。

---

## 2. IR 现在必须留的扩展位

### 2.1 能力需求 `uses` + bindings

IR 里不写具体 service id：

```json
{"id": "fetch", "kind": "task", "uses": "http.get@1"}
```

app/service 清单绑定到 provider：

```json
{"bindings": {"http.get@1": {"provider": "builtin:url.get"}}}
```

这是第 2/3/5 阶段的前提：换宿主、换租户 provider、换计费实现都不改 IR。

### 2.2 接口契约

- `interface.input` / `output`：JSON Schema；
- `interface.triggers`：manual/schedule/event；
- `interface.ui`：可选；页面 manifest 引用；
- `interface.secrets`：名字 + 必填 + 描述；
- `interface.effect` / `idempotent`：计费/重试/安全的判据。

### 2.3 版本

- IR 保存为**不可变版本**；运行绑定版本；发布绑定版本。
- 编辑器改的是草稿；`publish` 生成新版本；在飞 run 不漂移。
- 第一阶段就要有 `ir_versions` 表；不要用「一行 JSON 覆盖更新」。

### 2.4 运行上下文

- `run.tenant_id`、`run.user_id`、`run.service_id`、`run.version`、`run.parent_run`。
- 这些是**运行时上下文**，不是 IR 字段；IR 保持租户无关。
- 页面/API 按 tenant 过滤；第一阶段可以单租户，但字段要留。

### 2.5 Secret 引用

- IR 只写 `$secret: "name"`；值由 provider 按 tenant 解析。
- 第一阶段可用本地 env/file provider；第 5 阶段换 KMS/钥匙串，不改 IR。
- secret 永不进 journal/run 记录/日志/页面。

### 2.6 计量钩子

- run/node/capability 的事件已经足够计量：`run.started/finished`、`node.succeeded`、`capability.call`。
- 第一阶段只记录 usage；价格/账单/抽成后置，但事件 schema 要稳定。

### 2.7 不要现在放进 IR 的

| 东西 | 放哪 | 为什么 |
|---|---|---|
| 页面布局/组件/位置 | PageManifest | IR 要可移植；UI 可换 |
| 具体 provider/service id | bindings | 换宿主/租户 |
| 价格/计费/权限 | Service/平台 | 商业策略，不是行为 |
| 公网 URL/域名 | Service | 部署产物 |
| 用户/租户 | Run 上下文 | IR 保持租户无关 |

---

## 3. 发布为 Service / App

### 3.1 Service

一次发布生成：

```
service = 不可变 IR 版本 + PageManifest + 访问策略 + 价格(可选) + 绑定的 provider 版本
```

- **Web 入口**：`/s/{slug}`，页面由 PageManifest + Run 事件驱动。
- **运行入口**：`POST /s/{slug}/runs`（公开/登录/付费）；返回 `run_id` + 事件流地址。
- **访问策略**：private / unlisted / public；public 可匿名或要求登录；paid 需要 entitlement。
- **版本**：发布后不可变；编辑→新草稿→新版本；run 绑定发布版本。
- **API**：同一 service 也可以被 API/MCP 调用（无页面），页面只是投影。

### 3.2 App

- 同一个 Service/PageManifest + `desktop` profile + Wry/Tao 壳 + 本地 runtime。
- 交互与 Web 一致：同一套事件流/表单/结果块；只是运行在本地，数据在本地。
- 打包：安装包 + 签名；可离线；可连接平台同步/计费（可选）。
- App 与 Service 共享 IR/PageManifest；不维护第二套 UI。

### 3.3 部署形态：单机、PC、小内存、平台接入

产品不能只跑服务器；同一套 IR/Page 要能落在四种形态：

| 形态 | 典型设备 | UI | 平台 |
|---|---|---|---|
| `edge + standalone` | 小内存设备/路由器/工控机 | CLI/TUI、可选 LAN 页面 | 不需要 |
| `pc + standalone` | 桌面/PC | webview | 不需要 |
| `server + standalone` | 单机服务器 | web | 不需要 |
| `edge/pc/server + federated` | 任意 | 本地或平台代理 | 出站 agent 接入 |

规则：

- **单机是默认底座**：本地身份、本地存储、本地 secret、本地 UI；断网、无账号也能编辑 + 执行 + 看页面。
- **平台是可选控制面**：目录、鉴权、计费、公共 URL 在平台；执行、数据、secret 在节点。
- **接入走出站**：节点主动连平台（WSS），不要求公网 IP/端口；平台代理 `/s/{slug}` 到节点。
- **离线**：本地 run 继续；平台把 service 标 offline；重连后补报 usage/事件（有界队列）。
- **资源档位**：edge 的节点数/并发/缓存/journal/事件缓冲都更小；IR 的 `requirements`
  在编译期检查，不支持的构造不允许发到 edge。
- **UI 可选**：edge 可以 API-only；`human` 节点通过 API/CLI 提交，不强制 WebView。

**Pod 重启与 run 恢复**：

- `server`/`hosted`：run 状态外置到共享 DB + 对象存储；pod 无状态；新 pod 用租约
  claim + fencing 接着跑；旧 pod 复活写被拒绝。
- `pc`/`edge + standalone`：状态在本地磁盘，只承诺**同机重启**继续；换机无状态则中断。
- `federated`：同节点重启可恢复；换节点要求状态与 provider 都可迁移，否则 `interrupted`。
- 这是**同一个 run 整体切到新 pod**，不是把 run 拆到多台机器，也不是集群编排。

详细 profile/预算/协议/恢复见
[Flow IR v2 与 Runtime §23、§25](../specs/2026-12-07-flow-ir-and-runtime.md)。

### 3.4 执行模式与 UI 框架

发布 service/app 时还有三个选择：

| 选择 | 取值 | 说明 |
|---|---|---|
| **execution** | `serverless` / `service` | 按需起 worker、用完释放；或常驻后台 |
| **exports** | 能力/页面白名单 | 只暴露声明过的能力；内部能力不可外部路由 |
| **UI** | Web / Native 渲染 | 同一 UI Schema 渲染到浏览器或原生控件 |

- **serverless**：平台代理收到 Web 请求 → 起/复用 worker（runtime + 执行包）→ 跑 run →
  终态且空闲后释放；`human` 等待可释放，提交时再起。状态必须外置（DB/对象存储），
  受冷启动/并发/超时/内存上限。
- **service**：常驻 warm；适合持续触发、高 QPS、长连接、长 run。
- **exports**：默认不暴露；每个导出可单独设公开/私有、认证、价格、限流。
- **UI Schema**：平台定义的声明式 UI；支持人工表单、页面 block、菜单/动作、自定义组件；
  IR 只保留 `human.form` 数据 schema。Web 渲染器（P1）+ Native 渲染器（P3，app 用原生控件，
  不用 WebView）；WebView 只做自定义 HTML 兜底。

详见 [执行模式与通用 UI 框架](2026-12-07-execution-modes-and-ui-framework.md)。

---

## 4. 组合编辑器（第 4 阶段）

### 4.1 组合的不是 IR，是 Service/Page

```
父 Service
  ├─ 子 IR/Service A：输出 → 父页面 block
  ├─ 子 IR/Service B：输入 ← 父页面表单；输出 → 父页面 block
  └─ PageManifest：slots / order / view kind / custom component
```

- **能力组合**：父 IR `uses` 子 service 的导出能力；绑定到 `app/service` provider。
- **页面组合**：父 PageManifest 把子 service 的输入/输出挂到 slot；每个 block 可选组件/位置。
- **不合并 IR**：多个 IR 保持独立版本/权限/计费；组合层只做绑定与页面布局。
- **自定义组件**：注册 `custom:<id>`，声明 props schema 与数据源；平台审核/签名。

### 4.2 组合编辑器的产品形态

- 左：可用 IR/Service（自己/公开/已购）。
- 中：页面画布（slot/block/顺序/大小）。
- 右：选中 block 的属性（数据源、组件、props、权限）。
- 下：试运行；每个 block 用真实 run 事件预览。
- 发布：生成父 Service 的不可变版本 + PageManifest + 依赖 lock。

第一阶段不做组合编辑器，但要把 **PageManifest 的 schema** 和 **block/slot/order/view kind** 定下来，
否则第 4 阶段会推翻页面模型。

---

## 5. 多租户平台（第 5 阶段）

### 5.1 身份与隔离

- `tenant`（组织/个人）、`user`、`membership`、`role`。
- 资源按 tenant 作用域：IR、Service、Run、Secret、Page、Price、Usage。
- 公开 Service 是 tenant 资源的**只读投影**；运行仍归属发布者 tenant，计费/配额按发布者/调用者策略。
- 隔离：数据目录、secret、journal、UI 资产、日志按 tenant 命名空间；跨租户不可见。

### 5.2 Secret 管理

- 每 tenant 一个 secret namespace；provider 可插拔（env/file/KMS/钥匙串）。
- IR 只引用名字；发布时校验存在；运行时解析；日志/页面脱敏。
- secret 轮换不改变 IR/版本。

### 5.3 计量、计费、抽成

| 对象 | 说明 |
|---|---|
| `usage_meter` | 按 run/节点/能力/时长记录用量 |
| `price` | 免费 / 按次 / 按周期 / 按用量；发布者设定 |
| `entitlement` | 用户/租户对 service 的访问权；购买/订阅/赠送 |
| `invoice` / `payout` | 用户付费、平台抽成、发布者结算 |
| `catalog` | 公开 service 列表、分类、搜索、审核 |

- 运行前检查 entitlement；付费 service 先下单/扣费/预授权，再启动 run。
- 平台费 = 价格 × 费率；发布者结算 = 价格 − 平台费 − 支付通道费。
- 退款/失败：run 失败按策略退款/补偿；幂等键防重复扣费。

账本、余额、预授权、充值、结算、抽成、提现的完整设计见
[公开服务的支付与余额](2026-12-07-payments-and-balance.md)。
- 滥用：速率限制、配额、匿名 run 上限、内容审核。

### 5.4 公开访问

- `private`：仅 owner/成员。
- `unlisted`：有链接可访问。
- `public`：目录可见；免费或付费。
- API/MCP 访问用 token/API key；页面访问用 session；两者共享 entitlement 检查。

### 5.5 发现、生成、依赖健康与替换

平台首页与目录不是静态列表，而是「需求 → 匹配 → 生成 → 运行 → 依赖健康 → 替换 → 质量排序」：

| 能力 | 说明 |
|---|---|
| **搜索/分类** | 自然语言需求 + 分类/标签/能力匹配；免费优先，质量/稳定/使用量参与排序 |
| **LLM 生成** | 没匹配到就用 skills + 服务创建工具生成 IR/页面；校验/沙箱/审核后按策略发布 |
| **能力/供应商映射** | service `requires` 能力；能力由 provider/供应商实现；发布记录映射 |
| **健康检查** | 主动探针/心跳/真实用量；provider/service 的 healthy/degraded/down |
| **自动替换** | 依赖下线时，按能力契约等价 + 健康 + 权限/价格/合规选替代 provider；在飞 run 不换 |
| **质量分析** | 成功率/在线率/延迟/使用量/评分/投诉；用于搜索排序与发布门槛 |

规则：

- 自动替换默认 `equivalent`（同能力契约），不是 `best_effort`；免费服务不能静默换付费。
- 生成服务与手工服务走同一套 IR/校验/沙箱/评审；默认 draft，正式发布是策略决定。
- 搜索排序是策略（免费优先/质量优先/最便宜），不是硬编码；质量分以平台观测为准。

详细设计见
[平台发现、生成、依赖健康与自动替换](2026-12-07-platform-discovery-generation-health.md)。

---

## 6. 第一阶段（#1）的范围

### 6.1 必须做

| 项 | 最小形态 | 为哪一阶段留位 |
|---|---|---|
| IR 模型 | 节点/边/区域/uses/interface；`ir` 版本 | 2/3/4/5 |
| 编辑器 | 拖拽节点/连线/表单；保存草稿；校验 | 2/4 |
| 编译器/校验 | 类型/图/权限/profile 检查；Plan | 2/3 |
| Run | 持久化、状态机、事件流、SSE、取消 | 2/3/4/5 |
| 页面投影 | PageManifest（最小 block/slot/order/view kind）+ 默认渲染器 | 2/4 |
| 版本 | 不可变 `ir_versions`；run 绑定版本 | 2/5 |
| 身份字段 | `tenant_id`/`owner_id` 进存储与 API；单租户实现 | 5 |
| Secret 引用 | `$secret` + 本地 provider；声明/脱敏 | 5 |
| 计量事件 | run/node/capability 事件稳定 | 5 |

### 6.2 现在不做，但定义 schema

- `human` 节点：定义状态机/事件/表单 schema，不实现完整 UI（或只做最小审批）。
- Service 发布：定义 `service`/`page_manifest`/`visibility` 字段，不做公网/计费。
- Composition：定义 PageManifest 的 block/slot/order，不做编辑器。
- 多租户：字段留位，不做隔离/配额/计费。

### 6.3 绝对不能做的反模式

| 反模式 | 后果 |
|---|---|
| 执行做成同步请求/响应 | 第 2 阶段人工输入/渐进结果全部返工 |
| UI 写死在 IR 或前端代码里 | 第 4 阶段组合编辑器无法做 |
| IR 里写具体 service id | 第 3/5 阶段换宿主/租户 provider 失败 |
| IR 一行覆盖更新 | 在飞 run 漂移、无法回滚、无法计费 |
| 没有 run 事件流，只存最终结果 | 页面无法渐进显示/恢复 |
| secret 进 IR/日志 | 第 5 阶段安全事故 |
| 单租户假设写进全局配置 | 第 5 阶段改造成本极高 |

---

## 7. 路线图

| 阶段 | 产品 | 架构重点 |
|---|---|---|
| **P1** | 控制台编辑器 + 执行 | IR/Plan/Run/事件流/PageManifest/版本/身份字段；`edge/pc + standalone` |
| **P2** | 发布 service + Web 页面 + 人工输入 | Service/PageManifest/SSE/`human`/访问策略 |
| **P3** | 发布 app | desktop profile/包/签名/本地 runtime；edge 打包 |
| **P4** | 组合编辑器 | 多 IR/Service 组合/PageManifest 编辑器/自定义组件 |
| **P5** | 多租户/秘密/目录/计费/抽成/**平台接入** | tenant/secret/catalog/entitlement/meter/invoice/payout；出站 agent |

每一阶段都复用同一套 IR/Plan/Run/Page 模型；阶段之间只加层，不换底座。

---

## 8. 风险与开放问题

### 8.1 风险

- **Run 模型**：如果 P1 不做持久化/事件流，P2 的「暂停/恢复/渐进显示」无法补。
- **PageManifest**：如果 P1 把页面写死，P4 的组合编辑器无从下手。
- **uses/bindings**：如果 P1 继续用具体 target，P3/P5 的换 provider/租户会失败。
- **版本**：如果 P1 覆盖更新，计费/回滚/在飞 run 都不可靠。
- **多租户**：字段留位容易，隔离/配额/计费难；不要低估 P5。
- **计费**：支付通道、退款、抽成、税务、合规是产品外的工作，不要用 IR 设计解决。

### 8.2 开放问题

- 页面是「自动生成」还是「可自定义」为主？P1 的默认渲染器覆盖多少？
- `human` 节点是独立 kind，还是 `wait` + `form` 的组合？
- 公开 service 的匿名运行如何防滥用（配额/验证码/登录门槛）？
- 计费单位：按 run、按节点、按时长、按结果？P5 再定，但事件要够。
- 组合 service 的依赖是「内嵌」还是「引用」？影响分发/更新/计费。
- 平台抽成与发布者结算的合规/税务边界。

---

## 9. 结论

- 产品最终形态是 **作者 → 运行时 → 发布 → 组合 → 平台** 五层；IR 只负责行为，Run 负责事实，
  Page 负责投影，Service 负责发布，Composition 负责页面级组合，Platform 负责身份/secret/计费。
- **第一阶段只做编辑器 + 执行，但必须把 Run/事件流/PageManifest/版本/身份字段/uses-bindings
  这六条骨架立起来**；其余能力可以后置，骨架不能后补。
- 判断 P1 是否合格：把控制台运行面板直接当成「未来的 service 页面」来用；如果它只能等最终
  JSON，就不合格。
