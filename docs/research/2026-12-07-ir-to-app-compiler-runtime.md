# 从 IR 到应用：编译器、runtime、打包器与分发

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> **输入**：[ADR-0056](../adr/0056-flow-is-a-workflow-ir.md)、
> [通用流格式设计](2026-12-07-flow-universal-format-design.md)、
> [桌面发行基线](2026-11-12-desktop-packaging-and-platform-baselines.md)、
> [ADR-0036](../adr/0036-desktop-shell-is-wry-tao.md)、[ADR-0053](../adr/0053-packages-run-as-services-or-tools.md)。
>
> **目标**：一份通用 IR，既能编译成「单 server + 宿主 runtime + web 访问」，也能打包成
> 「桌面应用（webview 壳）」或「native 应用」；本文给出 **IR 的边界、编译器、runtime、
> 打包器、分发器** 的第一性原理设计与落地顺序。
>
> **本文是设计提案，不是已接受的 ADR。** 它对 ADR-0056 有一处关键修正：
> IR 里不能出现具体 service id，必须改成 **能力需求（`uses`）+ 晚绑定（`bindings`）**；
> 这条需要一张新 ADR 或 ADR-0056 的修订才能进实现。

---

## 0. 摘要

### 0.1 一句话

**应用 = 行为 + 效果 + 接口 + 状态 + 身份 + 宿主。**
IR 只描述**行为与契约**；效果、接口、状态、身份、宿主全部是**声明 + 晚绑定 + 适配器**。
编译器把 IR 链接成 **Execution Plan**；runtime 执行 Plan；打包器把 Plan + runtime + 资产
装成 server/desktop/native；分发器负责身份、版本、签名与更新。

### 0.2 四层制品

| 层 | 是什么 | 谁生产 | 谁消费 |
|---|---|---|---|
| **IR** | 行为 + 契约（host-neutral） | 作者/编辑器 | 编译器 |
| **Execution Plan** | IR 的规范化 + 能力绑定 + 宿主需求 + UI 清单 + 哈希 | 编译器 | runtime / 打包器 |
| **App Package** | Plan + targets + UI 资产 + `app.json` + lock | 打包器 | 分发器 / runtime |
| **Artifact** | server 二进制/OCI、桌面安装包、native 二进制、hosted 包 | 打包器 | 用户/宿主 |

### 0.3 关键修正（必须先做）

ADR-0056 目前的节点写 `target: "<service>.<capability>"`。这只是「把绑定写死在行为里」，
一份 IR 只能跑在装有同名服务的宿主上。要做到「一份 IR 编到 server/desktop/native」，必须：

```json
{"id": "fetch", "kind": "task", "uses": "http.get@1", "in": {"url": {"$from": "/input/url"}}}
```

```json
// app.json
"bindings": {
  "http.get@1": {"provider": "builtin:url.get"},
  "notify@1":   {"provider": "desktop:notification"}
}
```

- IR 只认**能力需求 id + major 版本**；
- app 清单把需求绑定到具体 provider（builtin / plugin / script / bin / http / wasm）；
- 编译器检查 provider 契约是否满足需求；
- server 与 desktop 可以绑不同 provider，IR 不变。

这是「一份 IR 多目标」的前提。没有它，打包器只能把整套服务一起搬，IR 仍然是宿主耦合的。

---

## 1. 第一性原理：一个应用必须回答的八个问题

从「什么东西必须存在，应用才能跑」出发，不先看现有代码：

| # | 问题 | 不回答的后果 | 对应制品 | 对应工具 |
|---|---|---|---|---|
| Q1 | **它做什么？**（控制流、数据流、失败、重复、递归） | 无法执行 | IR 行为 | 编译器 |
| Q2 | **它要求外部世界提供什么？**（HTTP、文件、脚本、通知、UI） | 无法移植/无法授权 | 能力需求 | 编译器 + bindings |
| Q3 | **它对外暴露什么？**（输入/输出/参数/触发器/界面） | 无法调用/无法生成 UI | 接口契约 | 编译器 |
| Q4 | **什么必须活过崩溃？**（run 状态、输出、未完成副作用） | 恢复语义不成立 | journal plan | runtime |
| Q5 | **它在哪里跑？**（server/desktop/native/hosted） | 一份定义绑死一种部署 | profile + 宿主需求 | 打包器 |
| Q6 | **它是谁？**（id、版本、发布者） | 无法升级/无法信任 | app 清单 | 分发器 |
| Q7 | **它被谁信任？**（签名、权限、SBOM） | 供应链风险 | 签名/清单 | 分发器 |
| Q8 | **它怎么变？**（IR/runtime/provider/UI 版本、迁移） | 升级即破坏 | lock + 迁移声明 | 分发器 + runtime |

**推论**：IR 只回答 Q1 与 Q3 的声明部分；Q2/Q4/Q5/Q6/Q7/Q8 都不该写进行为。
任何「路径、进程、端口、像素、secret 值、具体 service id」出现在 IR 里，都是把宿主
写进了行为，都会破坏可移植性。

### 1.1 一条判据

> **IR 里出现一个名词，问它是不是「宿主的东西」；是，就把它变成需求 + 绑定。**
>
> - 文件路径 → 能力需求 `fs.read` + 绑定 `data_dir/...`
> - 进程/解释器 → 能力需求 `script.run` + 绑定 provider
> - HTTP 端口 → 触发器声明 `event:http` + profile 绑定
> - UI 像素 → UI 清单 + 渲染器
> - secret 值 → 声明 + provider
> - service id → **能力需求 id** + binding

### 1.2 由此得到的分层

```
行为（IR）        不依赖宿主
  │
  ├─ 需求（uses）   声明「我需要什么能力」
  ├─ 接口（interface）声明「我暴露什么」
  │
  ▼
绑定（app.json）   需求 → provider；接口 → UI/触发器适配器
  │
  ▼
Plan              规范化 + 绑定 + 宿主需求 + 哈希
  │
  ▼
Runtime           内核 + 适配器（server/desktop/native）
  │
  ▼
Artifact          二进制/安装包/镜像
  │
  ▼
Distribution      身份/版本/签名/更新
```

---

## 2. IR 的边界：什么进，什么不进

### 2.1 进 IR 的

- 节点与边：task / value / region / subflow / recursion / wait；边上的 `on`/`when`/`port`。
- 组合：区域（sequence/parallel/map/loop）、子流、自环递归/递归组。
- 契约：`input`/`output`/`params`/`secrets`（只声明名字）/`effect`/`idempotent`。
- 能力需求：`uses: "<capability-id>@<major>"`；不写 provider。
- 接口：入口能力、逻辑触发器（manual/schedule/event）、UI 槽位（screens/actions/forms）。
- 策略：timeout/retry/gate/cache/stream；预算；并发。
- 版本：`ir`、`version`、`requires`、`extensions`（注释型）。
- 布局：仅编辑器坐标，不参与哈希。

### 2.2 不进 IR 的

| 东西 | 应该在哪 | 理由 |
|---|---|---|
| 具体 service id / 插件 id | app 清单的 `bindings` | 换宿主就失效 |
| 文件路径、工作目录 | capability binding 的 `config` | 平台/安装位置不同 |
| 进程、解释器、端口、socket | runtime 适配器 / binding | 执行与传输是宿主的事 |
| UI HTML/CSS/像素 | UI 资产 + `app.json.ui` | UI 是可替换的投影 |
| secret 值 | secret provider | 不能进包/进日志 |
| 签名/发布者 | app 清单 + 分发器 | 身份不是行为 |
| 部署形态（server/desktop） | `app.json.runtime` | 同一 IR 多目标 |
| 平台/架构 | 打包器 target matrix | 构建期决定 |

### 2.3 能力需求（`uses`）的形状

```json
{"uses": "http.get@1", "in": {"url": "..."}}
```
- id：`<domain>.<verb>`；major 版本；契约注册表定义 input/output/effect/idempotency/streaming。
- 需求可以带 `mode`：`read` / `write` / `stream`，编译器据此检查安全门与重试资格。
- provider 契约必须**满足**需求契约（类型、effect、幂等、streaming）；不满足 → 编译期拒绝。
- 需求 id 与 provider id 是两套命名：前者是语义，后者是实现。

### 2.4 接口契约（interface）

- `capability`：入口能力名、输入/输出 schema、effect、idempotent。
- `triggers`：逻辑触发器；profile 决定绑定到 HTTP/scheduler/本地事件。
- `ui`：屏幕/表单/动作的声明；可以是「从 contract 生成」，也可以是资产引用。
- 触发器和 UI 都是**声明**，不是图节点；它们不改变 IR 的调度语义。

---

## 3. Execution Plan：编译器的唯一输出

### 3.1 Plan 的形状

```json
{
  "schema": 1,
  "ir": "flow/2.0",
  "app": {"id": "nightly-report", "version": "1.0.0"},
  "profile": "server",
  "flow": { "canonical": "..." },
  "bindings": {
    "http.get@1": {"provider": "builtin:url.get"},
    "report.send@1": {"provider": "script:targets/send.py", "config": {"interpreter": "python3"}}
  },
  "interface": {"capability": {}, "triggers": [], "ui": {}},
  "host": {
    "features": ["http", "webview", "tray", "event:http"],
    "permissions": {"net": ["https://report.example"], "script": ["targets/"]}
  },
  "plan": {"journal": "node", "budget": {}, "recovery": "pause"},
  "hashes": {"ir": "sha256:...", "bindings": "sha256:...", "ui": "sha256:..."}
}
```

- **规范化 IR**：条件全部在边上、缺省值解析、宏展开、区域/递归保留为执行计划中的结构。
- **bindings**：需求 → provider + config；profile-specific。
- **host**：profile 必须具备的宿主能力与权限；编译器据此做构建期检查。
- **plan**：journal 粒度、预算、恢复策略；runtime 消费。
- **hashes**：内容寻址；签名与复现构建的输入。

### 3.2 编译阶段

| 阶段 | 输入 | 输出 | 失败 |
|---|---|---|---|
| **Load** | `app.json`、IR、能力注册表、UI 清单、lock | 内存模型 | 缺文件/版本不支持 |
| **Resolve** | `uses`、subflow、UI 槽位、triggers | 绑定表 | 未绑定/歧义/版本不匹配 |
| **Check** | 类型、作用域、图、递归、预算、effect、权限、profile | 诊断 | 编译错误，不出 Plan |
| **Lower** | 规范化 IR | 执行计划（边/区域/递归/触发器/journal） | 不支持的构造 |
| **Emit** | Plan + 报告 + 宿主需求 + 哈希 | `plan.json` / `report.json` | — |
| **Backend**（可选） | Plan | native 代码/字节码 | 仅 native 目标 |

原则：
- **确定性**：同一输入 → 同一 Plan/hash；不读网络、不读宿主环境。
- **fail-closed**：未绑定、provider 不满足契约、profile 缺能力、`opaque`、无界递归 → 拒绝。
- **诊断可定位**：报告指回 `app.json`/IR/UI 的行或路径。
- **Plan 是契约**：runtime 与 packager 只认 Plan，不重新解释 IR。

### 3.3 Profile 检查

profile 分两个正交轴：`edge|pc|server`（资源/UI）与 `standalone|federated|hosted`（平台关系）。
编译器同时检查两者：

| profile | 必须具备 | 可选 |
|---|---|---|
| `edge` | 本地 journal、file/sqlite、CLI/API | LAN HTTP、轻量页面、platform agent |
| `pc` | 本地 journal、webview 或本地 web、单实例 | tray、HTTP event ingress |
| `server` | HTTP/MCP、journal、secret provider、服务安装 | webview |
| `hosted`（mode） | 平台控制面、插件/内置能力 | web UI、桌面壳 |
| `federated`（mode） | 出站 WSS、设备身份、平台代理 | 本地 UI |

编译器在 **build time** 检查 `host.features` 是否覆盖 IR 的 `requirements`（UI/事件入口/
网络方向/内存档/存储）与触发器；缺 → 编译失败，而不是运行到一半才发现。
「桌面」是 `pc + standalone` 的打包形态，不是独立 runtime profile。

---

## 4. Runtime：内核 + 适配器

### 4.1 内核（host-neutral）

- 调度器：边/区域/递归；屏障、join、when（边条件）。
- journal：事件权威、节点/区域/帧边界、恢复、重放。
- 预算：调用数、字节、墙钟、求值。
- 分发器：按 Plan 的 bindings 调用 provider。
- 触发器：把宿主事件转成 run 输入。
- secret：引用解析与脱敏。
- 观测：run 树、指标、日志。

内核不写 `std::fs`、不绑端口、不开窗口；这些都通过适配器。

### 4.2 适配器

| 类别 | 适配器 | 负责 |
|---|---|---|
| **Host** | `hosted` / `server` / `desktop` / `cli` | HTTP/MCP、webview/tray、单实例、服务安装 |
| **Effect** | `builtin` / `plugin` / `script` / `bin` / `http` / `wasm` | 执行具体能力，返回契约值 |
| **UI** | `static` / `form` / `native` | 提供 UI 资产/表单/桥 |
| **Secret** | `env` / `file` / `keychain` | 解析 secret，脱敏 |
| **Trigger** | `cron` / `interval` / `http` / `bus` | 把事件变成 run |

### 4.3 同一内核，多种 profile

```
kernel + hosted adapters   → 现有 svcd 托管
kernel + server adapters   → 单 server 可执行 + web
kernel + desktop adapters  → webview 桌面应用
kernel + native adapters   → AOT/native UI
```

profile 只换适配器与 UI 渲染器，不换 IR、不换语义。

### 4.4 安全与权限

- Plan 的 `permissions` 是编译期产物；runtime 只按它放行。
- `script`/`bin` provider 必须有 per-app allowlist，不能依赖全局 `script_allow`。
- secret 由 provider 注入，不进 journal/记录/日志。
- 桌面/服务安装包签名；native 目标额外签名/公证。

---

## 5. 打包器：把 Plan 变成可分发物

### 5.1 输入

`plan.json` + `app.json` + `targets/` + `ui/` + runtime 二进制 + 图标/许可证/SBOM。

### 5.2 输出

| 目标 | 形态 | UI | 触发 | 备注 |
|---|---|---|---|---|
| `hosted` | `.app`/`.spk` 目录或 zip | daemon web + app UI | 全部 | 复用现有安装事务 |
| `server` | 单二进制 + 资产；或 OCI 镜像 | web | schedule/event/http | systemd/launchd/Windows 服务 |
| `pc`（桌面） | Wry/Tao 壳 + 安装包（MSI/pkg/AppImage） | webview | manual/schedule/本地事件 | 签名/公证；30 MB 预算 |
| `edge` | 单二进制（file/sqlite）+ CLI/API；可选 LAN 页面 | CLI/API/轻量 | schedule/manual | 小内存；无 webview；预算夹取 |
| `native` | AOT 二进制 + 资产 | native/webview | 同 pc | 可选阶段 |

### 5.3 单二进制 vs bundle

- **单二进制**：把 Plan、UI、targets 作为资源嵌入启动器；`script`/`bin` target 仍需
  外部解释器或同包二进制；跨平台要分别构建。
- **bundle**：目录 + 启动器；targets/UI 可替换；更适合脚本型应用。
- 推荐：**bundle 优先，单二进制作为打包选项**；不要为了「单文件」牺牲可更新性。

### 5.4 复现与签名

- 同一 Plan + 同一 runtime + 同一 target 集合 → 同一 hash。
- 清单、二进制、安装包三层签名；SBOM 记录 runtime/provider 版本。
- 桌面签名/公证按 [桌面发行基线](2026-11-12-desktop-packaging-and-platform-baselines.md)。

---

## 6. 分发器：身份、版本、信任、更新

### 6.1 清单

```json
{
  "id": "nightly-report",
  "version": "1.0.0",
  "publisher": "example",
  "channels": ["stable"],
  "requires": {"runtime": ">=1.2,<2", "ir": "flow/2.x"},
  "providers": {"http.get@1": "builtin:url.get", "report.send@1": "script:sha256:..."},
  "artifacts": [{"profile": "server", "os": "linux", "arch": "x86_64", "sha256": "..."}],
  "signature": "..."
}
```

### 6.2 Lockfile

`app.lock` 钉住：
- IR 版本 / 定义 revision；
- runtime 版本；
- 每个 provider 的版本/hash；
- UI 资产 hash；
- 迁移声明（从哪个版本升上来）。

### 6.3 更新

- 原子替换 + 回滚；run 绑定定义版本，升级不改变在飞 run 的语义。
- IR/Plan 版本不兼容 → 拒绝并给迁移命令；不静默跑旧 Plan。
- 频道路由（stable/beta）；签名验证；权限变更需重新确认。

---

## 7. 端到端示例：nightly-report

```
nightly-report/
  app.json
  flow.ir.json
  targets/send.py
  ui/index.html
  icons/app.png
```

`app.json`：

```json
{
  "schema": 1,
  "id": "nightly-report",
  "version": "1.0.0",
  "runtime": ["server", "desktop"],
  "flow": "flow.ir.json",
  "entry": {"capability": "run", "ui": "ui/index.html"},
  "bindings": {
    "http.get@1": {"provider": "builtin:url.get"},
    "report.send@1": {"provider": "script:targets/send.py", "config": {"interpreter": "python3"}},
    "notify@1": {"provider": "host:notification"}
  },
  "permissions": {
    "net": ["https://report.example"],
    "script": ["targets/"],
    "fs": ["data/output"]
  },
  "icons": {"png": "icons/app.png"}
}
```

`flow.ir.json` 片段：

```json
{
  "id": "nightly-report",
  "ir": "flow/2.0",
  "contract": {
    "input": {"type": "object", "properties": {"date": {"type": "string"}}},
    "output": {"type": "object"},
    "effect": "write",
    "idempotent": false
  },
  "interface": {
    "capability": {"name": "run", "entry": "fetch", "output": "send"},
    "triggers": [{"id": "nightly", "kind": "schedule", "cron": "0 2 * * *", "tz": "Asia/Shanghai"}]
  },
  "graph": {
    "nodes": [
      {"id": "fetch", "kind": "task", "uses": "http.get@1",
       "in": {"url": {"$from": "/params/url"}}},
      {"id": "send", "kind": "task", "uses": "report.send@1",
       "in": {"body": {"$from": "/nodes/fetch/out"}, "token": {"$secret": "report_token"}}}
    ],
    "edges": [{"from": "fetch", "to": "send"}]
  }
}
```

构建：

```bash
svcd app check app.json
svcd app build app.json --profile server   # -> dist/server/nightly-report[.exe]
svcd app build app.json --profile desktop  # -> dist/desktop/... 安装包
svcd app publish app.json --channel stable
```

server 产物：

```
dist/server/
  nightly-report          # 嵌入 runtime + Plan
  ui/                     # web 资产
  targets/send.py
  app.json / plan.json / report.json
```

desktop 产物：

```
dist/desktop/
  NightlyReport.app / .exe / .AppImage
  # 内部：Wry 壳 + 同一 kernel + 同一 Plan + ui/
```

同一份 IR、同一份 Plan；server 与 desktop 只换 adapter、UI 入口与触发器绑定。

---

## 8. 「完美 IR」的验收清单

| # | 标准 | 检查 |
|---|---|---|
| 1 | 宿主中立 | IR 里无路径/进程/端口/像素/service id/secret 值 |
| 2 | 契约完整 | 每个 input/output/capability/UI/trigger 都有 schema |
| 3 | 晚绑定 | `uses` 只写能力 id + major；provider 在 app 清单 |
| 4 | 确定性 | 纯表达式、显式状态、无隐式时钟/随机 |
| 5 | 有界 | 迭代 max、递归 measure/depth/calls、预算 |
| 6 | 可分析 | 类型/作用域/图/SCC/预算在编译期检查 |
| 7 | 可观测 | journal/run 树/指标能解释每一步 |
| 8 | 可组合 | 区域/子流/递归/并行/汇合 |
| 9 | 可版本化 | `ir`/`version`/`requires`/`extensions`/lock |
| 10 | fail-closed | 未绑定/opaque/不支持的构造 → 编译期拒绝 |
| 11 | 可移植 | 同一 IR 通过 server/desktop/native 的 profile 检查 |
| 12 | 可复现 | 同输入 → 同 Plan/hash/artifact |

---

## 9. 与现有仓库的映射

| 层 | 已有 | 缺口 |
|---|---|---|
| **IR** | ADR-0056、`orchestrate/model` | `uses`/bindings、UI 契约、app 清单 |
| **编译器** | loader/validate、flow feature | Plan 发射、绑定解析、profile 检查 |
| **Runtime** | kernel、journal、预算、脚本/内置能力 | app profile、适配器分层、flow-scoped UI |
| **打包器** | `.spk` 安装、Wry/Tao、桌面发行基线 | app bundle、server/desktop 产物、签名 |
| **分发器** | 插件商店/签名 | app registry、lockfile、更新/回滚 |

现有资产可以直接复用：
- `--no-default-features --features flow` 已经是可嵌入的 flow runtime；
- `--features gui` 已经是 Wry/Tao 壳；
- `script.run`/`file`/`url`/`svc` 是 effect adapter 的雏形；
- `.spk` 的 `ui`/`icons`/`tray`/`config` 是 app 清单的雏形。

---

## 10. 落地顺序

### Phase 0：IR 2.0 决策（必须先做）

- `uses` + bindings；`target` 只作为兼容别名/默认绑定。
- UI 契约（screens/forms/actions/assets）与 app 清单。
- 能力注册表：需求契约 + provider 契约 + 版本。
- 一张新 ADR（或修订 ADR-0056）定这三件事。

### Phase 1：编译器 + hosted app

- `svcd app check/build --profile hosted`；
- app bundle（`app.json` + IR + targets + ui）；
- flow-scoped UI 路由（现有 plugin UI 通道的推广）；
- 一个 demo（nightly-report）端到端跑通。

### Phase 2：server/desktop runtime

- `server` profile：单二进制/服务安装 + web UI；
- `desktop` profile：Wry/Tao + 本地 API + 安装包；
- 同一 kernel，adapter 分层；签名/公证后置。

### Phase 3：打包器/分发器

- MSI/pkg/AppImage、SBOM、复现构建；
- registry、lockfile、更新/回滚、频道/权限审查；
- native/AOT 作为可选后端，不阻塞主线。

---

## 11. 风险与开放问题

### 11.1 风险

- **`target` → `uses` 是破坏性变更**：必须在更多 flow 落地前做；否则迁移成本指数上升。
- **能力注册表可能变成第二套服务注册表**：需要明确「需求 id」与「provider id」的边界，
  并让编译器做契约匹配，而不是运行期猜。
- **UI 可移植性**：webview 是共同分母；native UI 是另一套渲染器，不能假装零成本。
- **target 可移植性**：script/bin 是平台相关；跨平台要出 target matrix 或 WASM。
- **安全/签名**：script/bin 是任意代码；权限、沙箱、签名、公证缺一不可。
- **分发器过早**：没有稳定 Plan/包格式前，不要先做 registry。

### 11.2 开放问题

- 能力 id 的命名与版本规则（`http.get@1` 的 `1` 是契约 major 还是 provider major？）。
- UI 契约的最小集：form/action/table/status 够不够？自定义 UI 的桥 API 怎么定？
- native UI 是否值得（webview 已覆盖大多数场景）。
- WASM provider 是否作为跨平台 target 的答案。
- 多用户 server 的鉴权/配额是否在本 IR 范围（当前非目标）。
- secret provider 的首批实现（env/file/keychain）。
- app 更新的原子性/回滚与在飞 run 的绑定。
- 是否允许「应用内编辑 IR」；若允许，编辑器 runtime 是否随包分发。

---

## 12. 组合应用：多个 IR / 多个 app 再编排

这是上面模型的自然延伸，不是新语义：**如果 app 是组件（行为 + 接口），组合就是把一个 app 的
`requires` 绑到另一个 app 的 `exports`。** IR 不变；新增的是 **app 图** 与 **UI 挂载契约**。

### 12.1 第一性原理：组合发生在哪一层

| 层 | 组合单位 | 组合机制 |
|---|---|---|
| **IR** | 节点/区域/子流 | `uses` 能力需求（已在 §2） |
| **App** | 整个应用 | `requires` → 另一个 app 的 `exports` |
| **UI** | 页面/面板 | 子 app 的 UI export 挂到父 app 的 slot |
| **Runtime** | 进程/隔离域 | app host + capability router + UI host |
| **分发** | 包/依赖图 | lockfile + 签名 + 安装顺序 |

关键：**IR 不需要知道「我在被另一个 app 组合」**。父 IR 只是 `uses` 一个能力；这个能力由
子 app 提供还是由 builtin 提供，是 app 清单的绑定问题。这样「一份 IR 多目标」的性质不被破坏。

**IR 级组合 vs App 级组合**：

| 组合 | 单位 | 能组合什么 | 不能组合什么 |
|---|---|---|---|
| IR 级（`subflow` / `uses`） | 一个 flow | 行为、数据、失败传播 | 页面、独立权限、独立数据目录、版本 |
| App 级（`requires`/`exports`/`bindings`） | 一个 app | 行为 + 页面 + 权限 + 数据目录 + 版本 | 任意 DOM/CSS（UI 必须沙箱挂载） |

所以「多个 IR 再编排」有两种做法：把多个 flow 合成一个 IR（IR 级），或把多个 app 组合成
一个父 app（App 级）。要做「组合他们的页面」，必须走 App 级。

### 12.2 能力组合：父 IR 调子 app

父 IR：

```json
{"id": "generate", "kind": "task", "uses": "report.generate@1",
 "in": {"date": {"$from": "/input/date"}}}
```

父 app 清单：

```json
{
  "requires": {"report.generate@1": {}},
  "bindings": {
    "report.generate@1": {"app": "nightly-report@1.2.0", "export": "run"}
  }
}
```

子 app 清单：

```json
{
  "exports": {
    "capabilities": [
      {"id": "report.generate@1",
       "input": {"type": "object", "properties": {"date": {"type": "string"}}},
       "output": {"type": "object"},
       "effect": "write", "idempotent": false}
    ]
  }
}
```

运行时：
- 父 run 的 task → capability router → 子 app 的 run；
- 子 run 记录 `parent_run` / `parent_step`，预算、取消、恢复沿用子流规则；
- 子 app 失败按父 step 的 `on_error` 收口；子 app 的 `partial` 不向上传播。

这就是「对多个 IR 再编排」：父 IR 是编排，子 app 是被编排的复合能力；可以递归多层，
但要有 app 图深度上限与环检测。

### 12.3 页面组合：父 shell 挂子页面

子 app 导出 UI：

```json
{
  "exports": {
    "ui": [
      {"id": "report.page@1",
       "entry": "ui/index.html",
       "contract": {
         "inputs": {"date": "string"},
         "events": ["saved", "navigate"],
         "slots": ["main"]
       }}
    ]
  }
}
```

父 app 声明 slot 与挂载：

```json
{
  "requires": {"report.page@1": {"slot": "main"}},
  "bindings": {
    "report.page@1": {"app": "nightly-report@1.2.0", "export": "page"}
  },
  "ui": {
    "shell": "ui/index.html",
    "layout": {
      "main": {"route": "/reports", "mount": "report.page@1"}
    }
  }
}
```

- 父 shell 拥有布局、导航、登录/权限、全局主题；
- 子页面拥有自己的路由、表单、状态；
- **不共享 DOM/CSS/JS 全局**：用 `<iframe sandbox>`（web）或独立 WebView（桌面）隔离；
- 父 → 子：`mount {params, context, theme}`；子 → 父：`event {name, payload}`、`resize`、
  `navigate`；需要调能力时走 runtime 的 app capability，不在 UI 里直接跨 app 调用；
- 主题只传 design tokens，不做 CSS 注入；可访问性由子页面自己负责，父 shell 提供 landmark。

### 12.4 App 图：requires / exports / lockfile

```json
// app.json 顶层
{
  "id": "ops-portal",
  "version": "2.0.0",
  "requires": {
    "report.generate@1": {},
    "report.page@1": {"slot": "main"},
    "alert.send@1": {}
  },
  "exports": {
    "capabilities": [{"id": "portal.open@1", "...": "..."}],
    "ui": [{"id": "portal.page@1", "entry": "ui/index.html"}]
  },
  "bindings": {
    "report.generate@1": {"app": "nightly-report@1.2.0", "export": "run"},
    "report.page@1": {"app": "nightly-report@1.2.0", "export": "page"},
    "alert.send@1": {"app": "alert-center@3.1.0", "export": "send"}
  }
}
```

- **requires**：能力/页面的语义需求；只认 contract id + major。
- **exports**：本 app 对外提供的 contract；子 app 只暴露声明的部分。
- **bindings**：需求 → `app:<id>@<version>` 的某个 export；也可绑 builtin/plugin/script。
- **lockfile**：钉住每个子 app 的版本/hash；升级是显式的，不静默漂移。
- **dep 图**：允许嵌套（app 组合 app），但要有深度上限（建议 8）与环检测；同一个 app 的
  多个版本默认隔离，不共享单例。

### 12.5 Runtime：app host + capability router + UI host

| 组件 | 职责 |
|---|---|
| **App host** | 安装/启动/停止子 app；每 app 独立数据目录、journal、权限、secret |
| **Capability router** | 按 binding 把父 task 路由到子 app 的 run；相关 id、取消、超时、预算 |
| **UI host** | 服务父 shell 与子 UI 资产；命名空间路由；iframe/WebView 隔离；token |
| **Scheduler** | 父/子 app 的 run 队列；并发与背压 |
| **Observer** | app 图、run 树、UI 路由、指标 |

隔离级别：
- **process（默认）**：每个子 app 一个进程/服务；崩溃隔离、权限隔离；
- **in-process（可信）**：同进程，省资源；只对签名可信 app 开放；
- **container/VM（未来）**：更强隔离，超出当前单机范围。

### 12.6 打包与分发

- **组合包**：父 app 包内嵌子 app 包；或父 app 只引用子 app，安装时解析依赖。
- **依赖安装**：lockfile → 下载/验证子 app → 安装顺序 → 权限审查；卸载要处理被依赖。
- **签名**：每个 app 独立签名；父 app 不能替子 app 提升权限；权限变更要重新确认。
- **更新**：父/子独立升级；contract 兼容性检查；滚动更新与回滚；在飞 run 绑定旧版本。
- **商店**：组合 app 是发布单位；依赖图是元数据；禁止「同名不同源」的混淆。

### 12.7 安全与边界

- 子 app 只暴露 `exports`；父 app 不能读子 app 的 DB、文件、secret。
- 父 app 不能给子 app 授予超出其清单的权限；权限是每 app 的，不是继承的。
- UI 必须沙箱：iframe `sandbox` + CSP + origin 校验；桌面用独立 WebView；
  禁止父页面直接操作子 DOM。
- 组合图要有深度/扇出上限；禁止环；同一 app 多版本默认隔离，不共享全局单例。
- 组合 app 的供应链风险更高：子 app 的签名/审查/权限清单必须可见。

### 12.8 这是不是「新的 IR」？

不是。组合只增加三样东西：

1. **app 清单的 `exports` / `requires` / `bindings`**（app 图层）；
2. **UI 的 mount/slot 契约**（页面图层）；
3. **runtime 的 app host / capability router / UI host**（执行层）。

IR 仍然是「行为 + 契约」；它不知道父/子，仍然可以单独编译成 server/desktop。
这正是把组合放在 app 层而不是 IR 层的原因：否则 IR 会重新变成宿主耦合。

### 12.9 落地顺序（组合）

- **C1**：能力组合——`app:` provider + 父 IR 调子 app + 相关 id/取消/预算；不做 UI。
- **C2**：页面组合——iframe/WebView mount + bridge（mount/event/navigate）+ 父 shell 路由。
- **C3**：app 依赖图——lockfile、安装/卸载、签名/权限审查、更新/回滚。
- **C4**：组合商店/模板——在 C1–C3 稳定后再说。

组合的难点不在编排，而在 **UI 组合与信任隔离**；C1 先做能力组合，能拿到大部分复用价值，
且不碰 micro-frontend 的复杂度。

## 13. 结论

- **能**：一份 IR 编到 server/desktop/native 是可行的；前提是 IR **只描述行为与契约**，
  把效果、UI、触发器、状态、身份、宿主全部外置。
- **关键不在 runtime，而在 IR 的边界**：`uses` + bindings 是「多目标」的闸门；
  没有它，打包器只能搬整套宿主。
- **四件工具要按顺序做**：编译器（Plan）→ runtime（kernel+adapters）→ 打包器（artifacts）
  → 分发器（identity/updates）。先做 Plan 与包格式，再谈 registry。
- **不要 AOT 优先**：解释 Plan 已足够覆盖 server/desktop；native/AOT 是可选后端，
  不该成为 IR 设计的前提。
- **组合应用不新增 IR 语义**：父 IR 把子 app 当能力用；页面组合靠 UI mount/slot 契约；
  先做能力组合（`app:` provider），再做页面组合（iframe/WebView + bridge），最后才是
  app 依赖图/商店。组合的难点是 UI 与信任隔离，不是编排。
