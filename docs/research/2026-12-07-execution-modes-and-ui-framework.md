# 执行模式与通用 UI 框架：Serverless、能力导出、Web/Native 渲染

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 关联：[产品需求总表](../specs/2026-12-07-product-requirements.md)、
> [Flow IR v2 与 Runtime](../specs/2026-12-07-flow-ir-and-runtime.md)、
> [产品架构](2026-12-07-product-architecture.md)。
>
> 本文补三件事：
> 1. 发布时可选 **serverless / 常驻 service**；
> 2. 执行包可选**对外暴露哪些能力**；
> 3. 一套平台定义的 **UI Schema**，可渲染到 Web，也可编译到 Native（app 用 native 更高效），
>    支持人工节点表单、自定义菜单与自定义组件。
>
> **2026-12-08 深化**：UI 框架的协议选型（A2UI v1.0 profile）、PageManifest 分层、
> 渲染器（Web/Native）、主题/i18n/a11y 与版本协商，见
> [通用 UI 框架：PageManifest、A2UI profile 与双端渲染器](2026-12-08-general-ui-framework.md)。
> 本文 §3 保留为当时的草案，不再作为实现口径。

---

## 0. 摘要

### 0.1 发布时的三个正交选择

| 轴 | 取值 | 决定 |
|---|---|---|
| **execution** | `serverless` / `service` | 按需起进程、用完释放，还是常驻后台 |
| **profile × mode** | `edge/pc/server` × `standalone/federated/hosted` | 资源与平台关系 |
| **exports** | 能力/页面白名单 | 对外暴露什么 |

三者都在 **service/app 清单**里，不进 IR。

### 0.2 一句话

- **serverless**：平台代理收到请求 → 起/复用一个 worker 进程（runtime + 执行包）→ 跑 run →
  run 终态且空闲后释放；人工等待期间可以释放，提交时再起。
- **service**：常驻后台进程，warm，适合持续触发/高 QPS/长连接。
- **exports**：只暴露声明过的能力/页面；内部能力不可从外部路由。
- **UI Schema**：平台定义的声明式 UI；Web 渲染器 + Native 渲染器（app 用），
  IR 只保留 `human.form` 的数据 schema，不写 UI。

---

## 1. Serverless 与常驻 Service

### 1.1 两种执行模式

| 维度 | `serverless` | `service` |
|---|---|---|
| 进程 | 按需起，空闲释放 | 常驻，warm |
| 冷启动 | 有；靠预热/缓存降低 | 无 |
| 适合 | 偶发 Web/API/事件、短 run | 持续触发、高 QPS、长连接、长 run |
| 状态 | **必须外置**（DB/对象存储） | 可本地/外置 |
| 人工等待 | worker 可释放，提交时再起 | worker 挂着等 |
| 计费 | 按调用/用量 | 按常驻/套餐 |
| 隔离 | 进程/容器 | 进程 |

选择在**发布时**决定；同一 IR 可以发布成两种形态。

### 1.2 Serverless 请求流

```
用户 → 平台代理 /s/{slug}
     → 鉴权/权益/价格检查
     → 选择/启动 worker（该 service 版本）
     → worker 起 run（状态写外部 store）
     → 事件流回代理 → 用户页面（SSE）
     → run 终态 + 空闲超时 → 释放 worker
```

- **worker** = runtime + 执行包（IR/UI/targets/manifest）；不是“每个 IR 一个 OS 进程”的硬绑定，
  而是 **按 service 版本 + 租户/隔离级别** 的工作进程；可以处理多个 run。
- **释放条件**：没有在飞 run、没有待提交 wait、空闲超过阈值；**不是** run 一结束立刻杀，
  避免抖动。
- **人工等待**：`human` 节点把 wait 写外部 store；worker 可以释放；用户提交时由代理唤起
  worker 继续。**不依赖 worker 内存**。
- **冷启动**：包缓存 + runtime 预热 + 可选 warm pool；目标按 profile 定（edge 可放宽）。
- **并发**：worker 内并发 + 池上限；超出排队或拒绝（按 service 策略）。
- **限制**：单 run 墙钟、内存、CPU、并发、队列、冷启动超时；超限失败/降级。
- **长 run**：超过 serverless 上限 → 必须 `service`，或 checkpoint + 续跑（有限）。

### 1.3 与 Pod 恢复的关系

serverless worker 随时可能被释放，所以 **run 状态必须外置**（见 Runtime §25）：

- 租约 + fencing 保证一个 run 只有一个 active worker；
- worker 被释放后，新 worker claim 租约继续；
- 非幂等 in-flight 调用 → `paused(interrupted)`，人工 retry/fail。

### 1.4 与 profile/mode 的组合

| 组合 | 例子 |
|---|---|
| `hosted + serverless` | 平台托管，按需起 worker，Web 访问 |
| `hosted + service` | 平台托管常驻，持续触发 |
| `federated + serverless` | 节点按平台请求起 worker，用完释放 |
| `edge + serverless` | 小内存设备按需起子进程；冷启动更贵，默认不推荐 |
| `pc/edge + standalone + service` | 本地常驻后台 |

---

## 2. 对外暴露哪些能力（exports）

### 2.1 清单

```json
{
  "execution": "serverless",
  "exports": {
    "capabilities": [
      {"id": "report.generate@1", "public": true,
       "auth": "entitlement", "price": {"model": "per_run", "amount_minor": 500}}
    ],
    "ui": [
      {"id": "report.page@1", "public": true, "path": "/s/report"}
    ]
  }
}
```

- **默认不暴露**；必须显式列出。
- 每个 export 可单独设：公开/私有、认证方式、价格、限流、版本。
- 内部能力（未导出）只能在 service 内部 `uses`，外部 API/MCP/页面不可路由。
- App 也可以有 exports（本地 IPC/其他 app 调用），规则相同。

### 2.2 平台代理

- 代理只路由 `exports` 中的能力/页面；未导出 → 404/403。
- 代理做鉴权/权益/价格/限流，再把请求转给 worker。
- 公开 service 的 URL 只暴露声明的页面；内部节点/管理面不可见。

---

## 3. 通用 UI 框架

### 3.1 目标与约束

- **一套声明式 UI Schema**，同时渲染到 Web 和 Native；
- 支持：人工节点表单、页面 block、菜单/导航、按钮/动作、表格/图片/文本/时间线、自定义组件；
- **不在 Schema 里写 HTML/JS**；自定义组件是注册的代码，不是任意脚本；
- Web 用 DOM 渲染；Native 用原生控件（app 更高效）；WebView 作为兜底/自定义 HTML；
- 与 IR 分离：IR 只提供 `human.form` 的数据 schema、contract、节点输出；UI Schema 管布局/组件/动作。

### 3.2 UI Schema 草案

```json
{
  "schema": 1,
  "entry": "main",
  "theme": {"tokens": {"primary": "#2563eb", "radius": 8}},
  "menu": [
    {"id": "home", "label": "首页", "action": {"navigate": "main"}},
    {"id": "history", "label": "历史", "action": {"navigate": "history"}}
  ],
  "pages": {
    "main": {
      "layout": {"type": "stack", "children": [
        {"type": "form", "source": "interface.input",
         "submit": {"action": "run.start"}},
        {"type": "timeline", "source": "run.events"},
        {"type": "block", "source": "/nodes/report/out", "view": "auto"}
      ]}
    },
    "history": {
      "layout": {"type": "table", "source": "runs.recent"}
    }
  },
  "actions": {
    "run.start": {"kind": "run.start", "service": "self"},
    "wait.submit": {"kind": "run.wait.submit", "wait": "$event.wait_id"}
  }
}
```

组件最小集：

| 类别 | 组件 |
|---|---|
| 布局 | stack / grid / tabs / split |
| 数据 | text / table / image / json / timeline / progress |
| 输入 | form / field / select / file / secret |
| 动作 | button / menu / link |
| 自定义 | `custom:<id>` + props schema |

绑定：

- `interface.input` / `contract`；
- `/nodes/<id>/out`；
- `run.events` / `runs.recent`；
- `$event.*`（动作上下文）。

动作：

- `run.start` / `run.cancel` / `run.wait.submit`；
- `capability.invoke`（仅导出的能力）；
- `navigate` / `open_url`；
- 自定义动作（注册）。

安全：

- Schema 不允许 HTML/JS/内联脚本；
- 自定义组件必须注册、签名、声明 props；Web 侧沙箱，Native 侧由宿主实现；
- 表单校验用 JSON Schema 子集；secret 字段只显示/提交，不回显。

### 3.3 渲染器

| 渲染器 | 用途 | 说明 |
|---|---|---|
| **Web** | service 页面/控制台 | UI Schema → DOM；P1 先做 |
| **Native** | app（PC/edge） | UI Schema → 原生控件；无 WebView |
| **WebView** | 自定义 HTML/复杂组件兜底 | 复用 Wry/Tao；不是默认 |

Native 后端选型（开放）：

| 方案 | 优点 | 代价 |
|---|---|---|
| **Slint** | 声明式、编译到原生、Rust、体积小 | 需要 Schema→Slint 代码生成/映射 |
| **egui** | 简单、即时模式、无 WebView | 样式/可访问性弱；每帧重绘 |
| **iced** | Elm 架构、原生 | 生态/组件较少 |
| **自绘** | 完全可控 | 成本最高 |

建议：**UI Schema 是稳定层**；P1 先 Web 渲染；P3 做 Native 渲染（优先 Slint 代码生成），
WebView 只做兜底。不要现在把 Schema 绑死到某个 UI 库。

### 3.4 人工节点

- IR 的 `human` 节点给 `form.schema`（数据）与 `timeout`；
- UI Schema 决定表单的布局/组件/校验提示/提交动作；
- Web/Native 用同一个 form 组件；提交走 `run.wait.submit`；
- 没有 UI 时仍可用 API/CLI 提交（edge/headless）。

### 3.5 自定义菜单/功能

- `menu` 是 UI Schema 顶层；每项是导航/动作；
- 菜单可见性可按角色/权益/feature 控制；
- 自定义组件/页面通过注册表扩展；平台审核/签名；
- 与“插件菜单”类似，但声明式、可编译到 Native。

---

## 4. 执行包

```json
{
  "schema": 1,
  "id": "report",
  "version": "1.0.0",
  "execution": "serverless",
  "profile": ["server", "pc"],
  "mode": ["hosted", "standalone"],
  "ir": "flow.ir.json",
  "ui": "ui.schema.json",
  "targets": ["targets/"],
  "exports": {
    "capabilities": [{"id": "report.generate@1", "public": true}],
    "ui": [{"id": "report.page@1", "public": true}]
  },
  "permissions": {"net": ["..."], "script": ["targets/"]}
}
```

- **serverless**：执行包 + runtime 组成 worker 镜像/目录；平台代理按需起。
- **service**：执行包 + runtime 常驻；触发器/连接。
- **app**：执行包 + runtime + Native UI 渲染器；可离线。
- 包内不带 secret；secret 由 provider 注入。

---

## 5. 对 IR / Runtime 的要求

- IR 不写 execution/exports/UI；这些在 service/app 清单。
- `human.form` 仍是数据 schema；UI Schema 引用它。
- Runtime 增加 **worker 生命周期**（serverless）：启动、租约、空闲释放、唤醒；
  状态外置；fencing。
- Compiler 检查：
  - `serverless` 需要外置状态、无本地持久依赖；长 run 超过上限 → 拒绝；
  - `exports` 的能力必须在 `uses`/`interface` 中存在；
  - UI Schema 引用的组件/动作必须注册；
  - Native profile 需要的组件在 Native 渲染器中有实现。
- 代理只路由 exports；worker 只执行已加载的 service 版本。

---

## 6. 阶段

| 阶段 | 交付 |
|---|---|
| P1 | Web UI Schema v0 + 默认表单/结果块；人工表单；不选 serverless/native |
| P2 | 发布 service：execution=service、exports、Web 页面 |
| P3 | serverless worker + 平台代理释放/唤醒；app + Native 渲染器（Slint 优先） |
| P4 | 自定义菜单/组件；组合页面；UI Schema 编辑器 |
| P5 | 多租户/计费/规模；serverless 配额/冷启动优化 |

P1 要留位：`execution`/`exports`/`ui` 字段、worker 生命周期接口、UI Schema 组件注册表。

---

## 7. 风险与开放问题

- **Serverless 冷启动**：包大小、runtime 预热、worker 池；目标未定。
- **状态外置成本**：每次 run 的 DB/对象存储写放大；serverless 更敏感。
- **释放安全**：必须确认无在飞 run/wait；fencing 防旧 worker 写。
- **Native UI 选型**：Slint/egui/iced/自绘；是否值得自研组件库。
- **Web/Native 一致性**：布局/主题/可访问性差异；需要视觉回归。
- **自定义组件**：Web 沙箱 vs Native 代码；签名/审核。
- **UI Schema 版本**：Schema 升级与旧 app 兼容；渲染器能力协商。
- **exports 粒度**：能力级/页面级/字段级；v1 能力/页面级。
- **serverless 长 run**：上限、续跑、转 service 的迁移。
- **edge serverless**：冷启动/内存不划算，默认关闭。

---

## 8. 结论

- **execution / profile×mode / exports** 是发布时的三个正交选择，都不进 IR。
- **serverless** 的本质是“worker 按需起、状态外置、用完释放”；人工等待期间也可以释放。
- **exports** 是显式白名单；平台代理只路由声明过的能力/页面。
- **UI Schema** 是平台通用 UI 层：Web 渲染 + Native 渲染；IR 只保留 `human.form` 数据 schema。
- Native 优先用**声明式 UI Schema + 原生渲染器**，不要把 Schema 绑死到 WebView；WebView 只做兜底。
- P1 先做 Web UI Schema 与人工表单；serverless 与 Native 在 P2/P3，字段和接口先留。
