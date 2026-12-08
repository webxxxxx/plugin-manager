# 通用 UI 框架：PageManifest、A2UI profile 与双端渲染器

> 调研日期：2026-12-08（Asia/Shanghai）。状态：**调研稿；D19 已拍板 B（JS DOM Web + Rust Native），D14–D18 待拍板。**
>
> 关联：
> [产品需求总表](../specs/2026-12-07-product-requirements.md) FR-15、
> [执行模式与通用 UI 框架](2026-12-07-execution-modes-and-ui-framework.md) §3（草案，本文在其之上深化）、
> [产品架构](2026-12-07-product-architecture.md) §1.3/§3、
> [Flow IR v2 与 Runtime](../specs/2026-12-07-flow-ir-and-runtime.md) §4.6/§16/§23、
> [flow v4 最终需求](../specs/2026-12-08-flow-v4-final-requirements.md) §1.2。
>
> **取证方式**：一手来源（官方规范/官方文档/官方仓库源码/RFC/W3C/许可证原文）与本仓库文件；
> 抓取日期统一 2026-12-08。**推断**与**未确认**分开标注，未确认项见 §15。
> 分线取证底稿保存在本次会话的 `.scratch/ui-research/`（不随仓库提交），本文只保留结论与可执行设计。

---

## 0. 摘要（结论先行）

1. **不自造渲染协议；采用 A2UI v1.0 的受约束 profile 作为渲染线的 wire contract。**
   A2UI 已经定义了这层最难的形状：带版本的消息信封、扁平邻接组件树、catalog（JSON Schema）、
   `@path`/`@call` 数据绑定、双向输入、`@checks`、`@accessibility`、渲染器能力上报、
   catalog 版本与 `protocolVersion`。自造等于把这套形状重写一遍，还失去与 LLM 生成/外部 renderer
   的兼容位。决策矩阵见 §5.6。
2. **但平台自己的 UI Schema 不是 A2UI：是 PageManifest。**
   页面集合、入口/菜单、主题 token、i18n、数据源、动作映射、可见性规则都在 PageManifest；
   A2UI 只是 Page Host 编译出来的**单页 surface 线格式**。作者/发布者写 PageManifest，
   渲染器只认 A2UI profile + 平台 catalog。两层职责不混。
3. **A2UI 全量 v1.0 不要照单全收。** 双向 RPC（`callRendererFunction`/`callAgentFunction`）、
   inline catalog、agent 侧函数、多 catalog 混用，对 svcd 是净负担；P1 只实现
   `createSurface` / `updateComponents` / `updateDataModel` / `deleteSurface` / `action`
   五条消息 + 绑定/校验/可访问性/能力协商。其余在 profile 文档里标 "not in P1"。
4. **A2UI 缺的正好是平台层，不需要改协议。** Basic Catalog 没有 Table/Timeline/Menu；
   v1.0 删掉了 `theme`；i18n、catalog 签名、视觉回归都没有。这些落在
   **PageManifest + 平台 catalog + 构建期/发布期工具**，A2UI 侧只增加 `catalogId` 与平台组件。
5. **Web 渲染器 P1 不要引第三方运行时。** 官方 `@a2ui/web_core@0.17.0` 的 `+esm` 包
   约 462 KB raw / 120 KB gzip，`@a2ui/lit` 约 860 KB raw / 222 KB gzip（CDN 合并包，抓取 2026-12-08）；
   仓库控制台是 481 KB raw / 114.9 KB gzip 的单页，无 npm、无打包器，塞不进也不该塞。
   P1 用**仓库内手写的最小 A2UI 解释器**（目标 ≤120 KB minified / ≤35 KB gzip，硬上限 45 KB），
   只覆盖 profile + 平台 catalog；官方 SDK 只作为语义参照。
   **Rust→Wasm 单实现也不作为默认**（D19 已拍板 B：JS DOM Web + Rust Native）：
   Slint/egui 的 Web 输出是 canvas、无 a11y；在 native toolkit 候选里，naui-web 是唯一
   “wasm 但真 DOM”的路线，但太新（详见 §7.3）。
6. **Native 渲染器 P3 的关键不是选库，而是先澄清“原生控件”。** FR-15.5 的“原生控件”按字面
   还要求控件是 OS 系统控件；这只有平台绑定或 OS 控件封装路线（naui/windows-reactor）能满足。
   2026 年出现了 **naui**（WinUI 3/AppKit/GTK4/Web DOM 单 API，MIT/Apache）与 Microsoft 的
   **windows-reactor**（WinUI 3，preview，仅 Windows），把 OS 原生控件从“不可能”变成“可 spike”；
   但 naui 2026-08 才首发、当前 0.20.x、4 个月 22 个版本、单一维护者、下载约 1.5k，不能当生产承诺。
   **P3 主候选是 Slint（自绘，AccessKit + software renderer + 无 async runtime），退路 egui；
   naui/windows-reactor 只做并行对照 spike。** 若产品坚持字面 OS 控件，用 naui 做单平台试点；
   否则把 FR-15.5 验收口径改为“原生渲染、可被平台 a11y 树访问、不用 WebView”（D15）。
   Slint 另有一条硬限制：Royalty-free 2.0 只覆盖 Desktop/Mobile/Web Application，
   **明确排除 Embedded Systems**，且要求 attribution；edge 形态要么买商业许可，要么走 GPLv3。
7. **版本/降级必须服务端主导。** A2UI 给了协议 `version`、`a2uiRendererCapabilities`、
   `catalogId`/`protocolVersion` 与错误码，但**不定义“未知组件怎么办”**。旧 app 不白屏靠平台补：
   服务端按客户端能力裁剪/降级 surface；渲染器对未知组件渲染占位并继续兄弟节点；
   协议版本不支持时返回静态只读页/升级提示，不返回空白。
8. **绑定只用 RFC 6901 指针 + path 级 upsert，不用 RFC 6902。** `updateDataModel` 的
   upsert/`null` 删除与 `updateComponents` 的按 id 覆盖都幂等，天然匹配 run 事件流
   `seq` + `Last-Event-ID`；重连 = `createSurface` 快照 + 后缀重放。
9. **表单一分为二：IR 的 `human.form.schema` 是数据契约；PageManifest 决定布局/组件/提示；
   `@checks` 只做即时反馈，真值校验永远在服务端。** 这与 JSON Forms/RJSF 的
   “JSON Schema + UI Schema”分层同构。
10. **主题/i18n/a11y 的权威都在宿主，不在 Schema 作者。**
    主题用 DTCG 内部格式 + 白名单覆盖；UI 文案用 message key，Page Host 按 locale 解析；
    role 由组件类型派生，作者只能写 label/description/live/hidden。菜单可见性服务端裁剪，
    前端隐藏只是 UX。

---

## 1. 需求与判定口径

### 1.1 FR-15 逐条翻译成可验收的问题

需求原文见 [产品需求总表](../specs/2026-12-07-product-requirements.md) FR-15。

| ID | 需求 | 本文的回答 | 验收口径（建议） |
|---|---|---|---|
| FR-15.1 | 一套声明式 UI Schema；页面/布局/表单/表格/图片/文本/时间线/菜单/按钮/动作；同一 Schema 双端渲染 | PageManifest（作者层）+ A2UI profile（渲染层）+ 平台 catalog | 同一 PageManifest 在 Web/Native 生成相同**语义树**（节点、顺序、可见性、焦点集、a11y 名称/角色/状态）；像素不要求相同 |
| FR-15.2 | 人工节点表单由 UI Schema 定义；IR 只给 `human.form` 数据 schema | 表单字段由 PageManifest 编译；IR 的 JSON Schema 只提供数据形状/约束 | 换 PageManifest 不改 IR；服务端按 `form.schema` 复验提交 |
| FR-15.3 | 自定义菜单/入口，按角色/权益/feature 显隐 | PageManifest `menu[].visibility` 只写规则引用；服务端求值并裁剪 | 未授权项不下发；直接构造 action 仍被服务端拒绝 |
| FR-15.4 | 自定义组件：注册/签名/props schema；Schema 内不写 HTML/JS | catalog 条目 + 平台签名包；props 是 JSON Schema；无 HTML/JS 字段 | 未注册组件不渲染；签名/哈希不匹配拒绝加载；Schema 中出现 `html`/`script`/任意 CSS 字段校验失败 |
| FR-15.5 | Web 渲染器 P1；Native 渲染器 P3（原生控件，不用 WebView；WebView 仅兜底） | P1 Web DOM；P3 Rust 原生渲染（优先自绘 toolkit）；WebView 只做自定义 HTML 兜底 | P3 app 不加载 WebView 也能跑主页面；WebView 路径默认关闭 |
| FR-15.6 | 主题 tokens/i18n/可访问性；Web/Native 视觉回归 | DTCG token + MF2 key + WCAG 2.2 AA；语义树快照为主、像素快照为辅 | 双端语义树一致；AA 扫描通过；像素基线仅同平台自比 |
| FR-15.7 | UI Schema 版本化；旧 app 与渲染器能力协商，升级不白屏 | 协议/PageManifest/catalog 三层版本 + 能力握手 + 服务端降级 + 渲染器占位 | 旧 app 打开新页面：要么正常渲染，要么只读降级/升级提示，绝不空白 |

### 1.2 阶段口径

- PRD §7：P1 做“运行面板 + 默认 PageManifest + human 最小”；P2 做 Web UI Schema；
  P3 做 Native UI 渲染；P4 做自定义菜单/组件。
- [flow v4 最终需求](../specs/2026-12-08-flow-v4-final-requirements.md) §1.2 明确：当前 v4 交付
  **不做 Native UI 渲染器、桌面壳、Wasm provider，也不做平台发布**。
- 因此本文的落地建议是：**P1 先用现有控制台手写面板验证 PageManifest 的数据模型**；
  最小渲染器可以作为控制台内的预览模块先写（不发布），**正式 Web UI Schema 在 P2 随发布一起做**；
  P3 再做 Native。不要在 v4 里塞通用渲染器，也不要为了“先做 UI”把 PageManifest 模型做浅。

### 1.3 术语（本文口径）

| 术语 | 含义 | 不是什么 |
|---|---|---|
| **PageManifest** | 发布清单里的页面描述：页面集合、入口、菜单、主题、i18n、数据源、动作映射、可见性规则 | 不是 IR 的一部分；不是 A2UI 消息本身 |
| **UI Schema** | 单个页面的声明式渲染文档；在本文里由 PageManifest 的 `pages[].layout` 表达 | 不是 HTML/CSS/JS |
| **A2UI profile** | 本平台采用的 A2UI v1.0 受约束子集（消息/绑定/校验/a11y/协商） | 不是 A2UI 全量；不是作者直接写的格式 |
| **Catalog** | 组件/函数/校验的契约（JSON Schema + 实现映射） | 不是插件 UI 的静态资源；不是任意 JS 包 |
| **Renderer** | 把 A2UI profile + 数据模型 + catalog 渲染成 DOM/原生控件 | 不是 Page Host；不判权限、不判可见性 |
| **Page Host** | 服务端：把 PageManifest + run 事件 + viewer 能力编译成 A2UI 消息，处理 action | 不是渲染器；不信任客户端传来的权限/价格/ID |

---

## 2. 现状与约束

### 2.1 仓库事实（决定设计边界）

| 事实 | 来源 | 对 UI 框架的含义 |
|---|---|---|
| Rust 单二进制；核心不引入 async runtime | `Cargo.toml`；PRD §0.4 | Native 渲染器不能依赖 Tokio；事件循环要接现有 daemon 模型 |
| release `opt-level=z` + LTO + `panic=abort` + strip；二进制预算约 2 MB | `Cargo.toml`；`size-report.json`（当前 2.07 MB，已 FAIL） | Native 后端/依赖要过体积门；不能“先加进来再说” |
| edge/嵌入式用 feature 裁剪；桌面壳是可选 `gui`（wry 0.58 + tao 0.38） | `Cargo.toml`；ADR-0036 | WebView 只在 `gui` 里；Native 渲染器不能靠 WebView |
| 控制台是手写 ES modules + CSS，仓库内 Node 工具拼装/压缩成单个约 481 KB `index.html`；无 npm、无框架、无打包器 | `src/assets/console/modules/README.md`；`tools/assemble-console.mjs`；`tools/minify-static.mjs` | Web 渲染器要么走同一拼装链，要么独立资产；不能默认引 npm 构建 |
| 现有 token 是 CSS 变量（`--brand`/`--radius`/`--danger`），只有亮色 | `src/assets/console/modules/base/tokens.css` | 主题层要能映射现有变量，并补暗色/高对比/语义层 |
| run 事件流是 UI 唯一事实源；`seq` + `Last-Event-ID`，SSE/WS | IR 规格 §16；`src/face/console_sse.rs`、`console_ws.rs` | 增量更新必须可重放；不能轮询数据库 |
| `human` 节点 `form.schema` 是 JSON Schema；布局归 PageManifest | IR 规格 §4.6；D4/D13 | 数据 schema 与 UI schema 分离 |
| 已有 ed25519 包签名与公钥 | `src/manage/check/verify/signature.rs`；`src/assets/signing.pub` | 自定义 catalog/组件可复用信任链 |
| 仓库没有 `jsonschema`/`schemars` 依赖 | `Cargo.toml`/`Cargo.lock` | 全量 JSON Schema 2020-12 校验器会引入新依赖；要评估子集/预编译 |
| 表达式是封闭算子集 | `docs/flow-expressions.md` | UI 绑定/动作保持封闭、可静态校验 |
| 发布清单（execution/exports/UI）不进 IR | D11/D13 | PageManifest 是发布产物，不是 IR |

### 2.2 现有草案缺什么

`docs/research/2026-12-07-execution-modes-and-ui-framework.md` §3 给了 `schema: 1`、`pages/menu/actions`、
组件最小集与 Web/Native/WebView 三渲染器，但缺：

- 协议级版本/能力协商与降级规则（只有 `schema: 1` 一个整数）；
- catalog 契约（组件 props 只列了类型名，没有 JSON Schema/组合约束）；
- 数据绑定/增量更新（没有 path/事件/重放语义）；
- 自定义组件的注册/签名/沙箱；
- 主题 token/i18n/a11y 的具体契约；
- 表单数据 schema 与 UI schema 的编译关系。

本文在这六处补全，并纠正一处：**不要以 `schema: 1` 为协议号**；平台层用 PageManifest 版本，
渲染层用 A2UI profile 版本 + catalog 版本，三层分开。

---

## 3. 方案总览

### 3.1 数据流

```
IR（flow/2.0）+ interface + human.form JSON Schema
        │ 发布：生成默认 PageManifest（可被组合编辑器改）
        ▼
PageManifest（页面/菜单/主题/i18n/数据源/动作/可见性）
        │ Page Host：按 locale、viewer 权限、渲染器能力编译/裁剪
        ▼
A2UI v1.0 profile（createSurface / updateComponents / updateDataModel / action）
        │ SSE/WS，seq + Last-Event-ID
        ▼
renderer：A2UI 消息 → UiNode/VNode（平台中立语义树）
        ├── Web：VNode → DOM applier
        └── Native：UiNode → Slint/egui widget（P3）
        │ action（用户意图）
        ▼
Page Host（鉴权/幂等/运行动词）──► Run Service / Journal
```

关键边界：

- **IR 不知道 UI**；Page Host 也不知道 IR 的 provider/binding。
- **PageManifest 是作者/发布层的唯一 UI 来源**；A2UI 是运行时线格式，不是作者格式。
- **渲染器内部再分两层**：A2UI → `UiNode`（平台中立语义树，role/label/state 内建）→
  Web `VNode`/DOM 或 Native widget。A2UI 不直接绑 widget；这样 Web/Native 共享同一棵
  语义树 fixtures，A2UI 版本变化只影响解析层，不波及组件实现。
- **渲染器不判权限**；它只按收到的组件/数据渲染，action 由 Page Host 复验。
- **服务端主导降级**；渲染器只负责“不认识的组件不炸整页”。

### 3.2 为什么是两层（PageManifest + A2UI profile），不是一层

| 方案 | 问题 |
|---|---|
| 只有 A2UI，作者直接写 A2UI | 页面集合/菜单/主题/i18n/数据源没有位置；作者要手写扁平邻接表与绑定，默认页面生成困难；A2UI 版本变化直接影响发布物 |
| 只有 PageManifest，自造渲染格式 | 重写 A2UI 已定义的消息/绑定/校验/a11y/协商；失去兼容位；安全模型要重新设计 |
| **两层（推荐）** | 作者/发布层稳定、可生成、可组合；渲染层采用成熟语义；A2UI 版本变化被 Page Host 吸收，旧 app 由服务端编译适配 |

### 3.3 A2UI v1.0 的能力与缺口（决策依据）

采用它，不是因为“组件多”，而是因为它把这六块定义清楚了：

1. **消息信封**：`version` + 恰好一个消息键；传输无关。
2. **扁平邻接组件树**：`updateComponents` 按 id 覆盖，关系靠 id 引用；适合流式生成/增量更新。
3. **catalog 契约**：组件是 JSON Schema 条目，有 `allowedParents`/`allowedChildren`，`$ref` 不联网。
4. **数据绑定**：RFC 6901 指针、`@path`/`@call`、双向输入、`ChildList` 模板、`@index`。
5. **动作/校验/a11y**：`action.event`、`@checks`、`@accessibility`（label/description/live/hidden）。
6. **版本/能力原语**：协议 `version`、`a2uiRendererCapabilities`、`catalogId` + `protocolVersion`。

缺口（必须平台补）：

| 缺口 | 补法 |
|---|---|
| 无 Table/Timeline/Menu/Progress/Json/File/Secret | 平台 catalog 扩展组件 |
| 无页面集合/导航 | PageManifest `pages`/`menu` + 渲染器 shell |
| v1.0 删了 `theme` | PageManifest `theme` + 宿主 token |
| 无 i18n | PageManifest `i18n` + Page Host 解析 + 渲染器格式化 |
| 无 catalog 签名/信任链 | 复用 ed25519，签 catalog 包 + 哈希 |
| 无“未知组件怎么办” | 平台降级规则（§10.3），借 Adaptive Cards 的 MUST 级规则 |
| 无视觉回归 | §11 的语义树/像素策略 |

---

## 4. PageManifest（平台 UI Schema）

### 4.1 最小形态（v0 草案）

```jsonc
{
  "schema": "svcd.page/1",
  "id": "nightly-report",
  "version": "1.0.0",
  "surface": {"protocol": "a2ui/1.0", "profile": "svcd/1"},
  "catalog": "svcd:platform/service@1",
  "theme": {
    "mode": "auto",
    "brandSeed": "#2f6fed",
    "density": "normal",
    "radiusScale": 1
  },
  "i18n": {
    "default": "zh-CN",
    "locales": ["zh-CN", "en-US"],
    "catalog": {"ref": "svc:i18n/nightly-report@2026-12-08", "hash": "sha256:..."}
  },
  "menu": [
    {"id": "main", "label": "nav.main", "page": "main"},
    {"id": "history", "label": "nav.history", "page": "history",
     "visibility": {"features": ["history"]}}
  ],
  "pages": [
    {
      "id": "main",
      "path": "/",
      "title": "page.main.title",
      "layout": {
        "type": "stack", "gap": "space.3", "padding": "space.4",
        "children": [
          {"type": "form", "id": "input", "source": "interface.input",
           "submit": {"kind": "run.start"}},
          {"type": "timeline", "id": "events", "source": "run.events",
           "live": {"mode": "status", "throttleMs": 1000}},
          {"type": "block", "id": "report", "source": "/nodes/report/out",
           "view": "auto", "order": 10}
        ]
      }
    }
  ],
  "actions": {
    "run.start": {"kind": "run.start", "ir": "self"},
    "run.cancel": {"kind": "run.cancel", "run": "$run.id"},
    "wait.submit": {"kind": "run.wait.submit", "wait": "$wait.id"}
  }
}
```

约束：

- `theme`/`i18n`/`menu`/`actions` 是**平台层字段**，不进入 A2UI surface。
- `layout` 只允许闭集：`stack`/`row`/`grid`/`tabs`/`split` + 叶子组件；
  尺寸只允许 `hug`/`fill`/`fixed(px)`/`weight(n)` + `min`/`max`/`aspect`；
  禁止 `%`、`calc()`、`position`、`order`、原始 CSS。
- `label`/`title`/`placeholder` 用 message key（`"nav.main"`）或
  `{"literal": true, "value": "..."}` 二选一；UI 文案不直接写死中文。
- `source` 只允许：`interface.input`、`/nodes/<id>/out`、`run.events`、`run.output`、
  `runs.recent`、`$ctx.*`（服务端注入的只读上下文）。Page Host 负责把它们映射到数据模型路径。
- `actions` 里的 `$run.id`/`$wait.id` 是 **Page Host 从服务端 run/wait 记录解析的引用**，
  不是客户端可以伪造的值；渲染器只发动作名 + 用户数据。

### 4.2 三层之间的编译关系

| 作者写 | 编译后（A2UI profile） | 渲染器看到 |
|---|---|---|
| `layout.type = stack/row/grid/tabs/split` | 平台 catalog 的 `Stack`/`Row`/`Grid`/`Tabs`/`Split` 组件 | 布局组件 + `gap`/`padding`/`size` |
| `layout.children[]` 的叶子 `text/image/table/timeline/progress/json/button` | 对应平台组件；`source` 变成 `{"@path": ...}` 绑定 | 组件 + 绑定 |
| `form` + `human.form.schema` | 编译期展开成 `Column` + `TextField`/`CheckBox`/`ChoicePicker`/...；`@checks` 从 JSON Schema 约束生成 | 具体字段组件 |
| `view: "auto"` | 按值类型选 `Text`/`Table`/`Image`/`Json`/`Progress`；数组→Table，对象→Json/Table，图片 URL→Image | 具体组件 |
| `view: "custom:<id>"` | 自定义 catalog 组件 + props 校验（P4） | 组件 + props |
| `menu` | **不编译**；由渲染器 shell 渲染（Web 导航/原生菜单） | 菜单项 |
| `theme`/`i18n` | **不编译**；作为 surface 外层上下文/宿主主题 | 主题 + 已解析文案 |

**表单展开在服务端做**（编译期/发布期），不在渲染器做。理由：
- `human.form.schema` 是静态 JSON Schema（IR 节点的一部分），发布时已知；
- 把 JSON Schema → 字段的映射放在 Rust 编译器里，两端只实现固定字段组件，a11y/校验一致；
- 运行时不需要在渲染器里实现完整 JSON Schema 引擎（尤其是 `oneOf`/`$ref` 组合）。
- 动态表单（P4 的“按数据生成表单”）再引入平台 `Form` 组件或 `updateComponents` 动态展开。

P1 的 JSON Schema 子集与字段映射：

| JSON Schema | 组件 | 备注 |
|---|---|---|
| `object` | `Column` + 子字段 | P1 只展开一层；嵌套对象 P2 |
| `string` | `TextField` | `format: email/uri/password` → 对应输入类型/校验 |
| `string` + `enum` | `ChoicePicker` | 选项来自 `enum`/`oneOf` |
| `string` + 长文本标记 | `TextArea` | 平台扩展 `x-ui.multiline` |
| `number`/`integer` | `TextField`（numeric） | `min`/`max` → `@checks.numeric` |
| `boolean` | `CheckBox` | |
| `array` + `items.enum` | `ChoicePicker`（多选） | |
| `format: binary` / 文件字段 | `FileUpload` | 上传走独立端点，值只存文件 token |
| `x-ui.secret: true` | `SecretField` | 写后不回显、不进数据模型/日志 |
| `oneOf`/`anyOf`/嵌套对象 | P1 降级为 `Json` 编辑块 | P2 再做结构化展开 |

无法展开的 schema 不阻塞页面：编译成 `Json` 块 + 说明，服务端仍按原 schema 校验提交。

### 4.3 默认页面生成

发布时如果作者没写 PageManifest，编译器按 contract 生成默认页：

1. `interface.input` 有字段 → `form`（`human.form` 不存在时用 interface schema）；
2. 每个节点输出 → 一个 `block`，`view: "auto"`，`order` 按拓扑序；
3. 有 `human` 节点 → 对应表单 + `run.wait.submit`；
4. 终态 → `run.events` 的 timeline + `run.output` 的结果块；
5. 不生成菜单（单页），不生成自定义组件。

这满足 FR-1.6“不写页面也能跑；PageManifest 可替换”。

### 4.4 菜单与可见性

- `menu[]` 是 PageManifest 顶层；每项有 `id`/`label`/`page`（或 `action`）/`visibility`。
- `visibility` 只写**规则引用**：`{"roles": [...], "entitlements": [...], "features": [...]}`
  或 `anyOf`/`allOf`；不写“谁”的名单。
- **Page Host 求值并裁剪后再下发**；未授权项的名称/数量都不出现。
- 显隐规则只能**收缩** exports 白名单，不能扩大；`capability.invoke` 仍按 FR-14.1 白名单。
- 渲染器只渲染收到的菜单项；不实现角色判断。
- 离线 app：本地 Page Host 用同一规则求值；规则版本随 PageManifest 打包。

### 4.5 存储与缓存

| 对象 | 存放 | 说明 |
|---|---|---|
| PageManifest | `page_manifests`（service 版本 + doc + hash + created_at） | 随 service 版本不可变；run 绑定 service 版本 |
| UI catalog | `ui_catalogs`（id, version, doc, hash, signature, platforms） | 平台/自定义 catalog；签名与哈希可审计 |
| 编译缓存 | 内存/本地 | key = `(page_manifest_hash, locale, profile, capabilities_hash, visibility_rules_version)`；不含 run 数据 |
| run 投影 | Page Host 内存（有界） | 每个 run 的 `/events` 环形缓冲、节点输出；不写回 PageManifest |

缓存不得跨 tenant；`visibility_rules_version` 变化必须使 viewer 相关缓存失效。
run 数据与 PageManifest 分离：同一 service 版本可被多个 run 共享同一份编译结果。

---

## 5. A2UI profile（渲染线）

### 5.1 采用的消息（P1）

| 消息 | 用途 | 约束 |
|---|---|---|
| `createSurface` | 创建页面 surface；可内联 `components` + `dataModel` | 一个页面一个 surface；`surfaceId` 在一次会话内唯一；快照/重连也用它 |
| `updateComponents` | 结构变化：新增/替换组件（按 id） | 必须有一个 `id: "root"`；只发差量 |
| `updateDataModel` | 数据变化：JSON Pointer 路径 upsert；`value: null` 删除 | 幂等；与事件 `seq` 对齐 |
| `deleteSurface` | 页面/run 结束释放 | 可重放 |
| `action`（反向） | 用户动作：事件名 + `context` + `sourceComponentId` | Page Host 复验；不信任 context 里的权限/价格 |

**不实现（P1/P2 明确不写进 profile）**：`callRendererFunction`、`callAgentFunction`、
`agentFunctionResponse`、`rendererFunctionResponse`、inline catalog、多 catalog 混用、
agent 侧函数。理由：svcd 的 run 是确定性的，不需要把 UI 当双向 RPC 总线；这些能力
会扩大攻击面与实现面。

### 5.2 绑定与数据模型

- 表面有独立 JSON 数据模型；组件用 RFC 6901 JSON Pointer 绑定。
- 动态值三选一：字面量 / `{"@path": "/x"}` / `{"@call": "f", "args": {...}}`。
- 双向输入：`TextField`/`CheckBox`/`ChoicePicker`/`Slider` 的 `value` 绑定路径，
  用户输入先写本地数据模型；提交时按 action context 解析。
- 模板列表：`ChildList` 的 `{path, componentId}`；`@index` 只在模板迭代内有效。
- **路径根约定**（平台层，不写进协议）：
  - `/form/**`：人工节点的输入值（对应 IR `human.form` 的实例）；
  - `/nodes/<id>/out`：节点输出；
  - `/events`：run 事件的有界投影（供 timeline）；
  - `/ctx/**`：服务端注入的只读上下文（viewer、wait id、run id、可见性结果）；
  - `/runs`：运行列表（历史页）。
- 表达式保持封闭：只允许 `@path`/`@call` + 白名单函数；`formatString` 的 `${/x}` 只做指针替换；
  不允许任意 JS/模板求值。

### 5.3 校验

- `@checks` 只做**即时反馈**：`[{condition: {"@call": "required", "args": {...}}, "message": "..."}]`。
- Web 侧即时反馈优先用 **HTML constraint validation**（`required`/`pattern`/`minlength`/
  `type=email` 等），提交时 `novalidate` 接管，统一出错误摘要，避免浏览器原生气泡与自定义提示打架。
- 客户端校验函数只允许白名单：`required`/`regex`/`length`/`numeric`/`email`/`and`/`or`/`not`
  （以及平台补的少量纯函数）。`regex` 走 A2UI 的受限方言（长度上限、禁 lookaround 等）。
- **服务端永远复验**：`human.form.schema` 的 JSON Schema 校验在 Page Host；
  `@checks` 通过不代表提交通过；错误以字段级返回，渲染器展示。
- 错误呈现：顶部摘要（列出字段 + 链接到字段）+ 字段级文本；提交失败把焦点移到摘要/第一个错误；
  字段 `aria-invalid="true"` + `aria-describedby` 指向错误文本；`setCustomValidity`/自定义规则
  映射服务端错误。
- 校验消息用 message key（`field.<id>.error.required`），不写死文案；错误文案要带修复建议（3.3.3）。

### 5.4 动作

| PageManifest 动作 | A2UI action 名 | Page Host 处理 |
|---|---|---|
| `run.start` | `svcd.run.start` | 校验接口输入/权限/配额；创建 run；返回 run id；事件流开始 |
| `run.cancel` | `svcd.run.cancel` | 校验 run 归属；幂等取消 |
| `run.wait.submit` | `svcd.wait.submit` | 校验 wait 归属/状态/幂等键；按 `human.form.schema` 复验；写 wait；继续 |
| `capability.invoke` | `svcd.capability.invoke` | 只允许 exports 白名单；鉴权/价格/限流 |
| `navigate` | 平台 shell 动作（不进 surface） | Web 路由/原生本地路由 |
| `open_url` | 平台 shell 动作 | scheme 白名单 + `noopener,noreferrer` + 用户手势 |

- action 的 `context` 可以带绑定值，但**服务端只把它当“用户提交的数据”**：
  run/wait/tenant/price 等身份与授权信息必须从服务端会话/run 记录取，不信客户端。
- 幂等：每个 action 带 `idempotencyKey`（渲染器生成 UUID，重试复用）；Page Host 去重。
- 失败：返回结构化错误（字段级/页面级），渲染器展示；不把错误当空白页。

#### 5.4.1 一条完整链路（human 表单）

作者写 PageManifest（`form` + `source: interface.input`），Page Host 编译成：

```jsonc
{"version":"1.0","createSurface":{
  "surfaceId":"nightly-report/main",
  "catalogId":"svcd:platform/service@1",
  "sendDataModel":false,
  "components":[
    {"id":"root","component":"Stack","gap":"space.3",
     "children":["form","events"]},
    {"id":"form","component":"Column","gap":"space.2",
     "children":["name","submit"]},
    {"id":"name","component":"TextField","label":"姓名",
     "value":{"@path":"/form/name"},
     "@checks":[{"condition":{"@call":"required",
       "args":{"value":{"@path":"/form/name"}}},"message":"必填"}]},
    {"id":"submit_label","component":"Text","text":"开始运行"},
    {"id":"submit","component":"Button","variant":"primary","child":"submit_label",
     "action":{"event":{"name":"svcd.run.start",
       "context":{"input":{"@path":"/form"}}}}},
    {"id":"events","component":"Timeline",
     "live":{"mode":"status","throttleMs":1000},
     "items":{"path":"/events","componentId":"event_row"}},
    {"id":"event_row","component":"TimelineItem",
     "at":{"@path":"at"},"kind":{"@path":"kind"},"title":{"@path":"title"}}
  ],
  "dataModel":{"form":{"name":""},"events":[],"ctx":{}}
}}
```

> 示例里的中文是 Page Host 按 locale 解析后的字面量；作者写的是 `field.name.label` 这类 key。
> `Stack`/`Timeline`/`TimelineItem` 是平台 catalog 组件，不是 A2UI Basic Catalog 的组件。

用户提交后，渲染器发回：

```jsonc
{"action":{"name":"svcd.run.start","surfaceId":"nightly-report/main",
  "sourceComponentId":"submit","timestamp":"2026-12-08T06:00:00Z",
  "context":{"input":{"name":"张三"}},
  "metadata":{"extensions":{"svcd_idempotency_key":"..."}}}}
```

Page Host 校验输入/权限/配额 → 创建 run → 通过事件流发：

```jsonc
{"version":"1.0","updateDataModel":{"surfaceId":"nightly-report/main",
  "path":"/events","value":[
    {"at":"2026-12-08T06:00:01Z","kind":"run.started","title":"已开始"}
  ]}}
```

`/events` 按批替换（有界列表，超过上限截断最旧项），而不是逐条 append：
`updateDataModel` 的 path upsert 对数组索引依赖实现细节，整批替换更幂等、也更容易重放。
渲染器按 `seq`/时间排序展示；重连时 Page Host 重发 `createSurface` 快照
（当前 components + dataModel），再按 `Last-Event-ID` 补后缀；渲染器不需要自己重放历史。

### 5.5 可访问性

- 每个组件可带 `@accessibility`：`label`/`description`/`live`/`hidden`。
- role **不暴露给作者**；由组件类型派生（button、table、menu、dialog、progress…）。
- 平台 catalog 对交互组件要求 `label`（catalog schema `required` 或发布期校验）。
- 流式更新：`live` 只放在状态容器（timeline/status），按状态跃迁聚合 + 节流（≥500–1000ms），
  不逐条播报；用户输入中不播报；提供“减少播报/静音”。

### 5.6 为什么不是自造：决策矩阵

打分 1–5（5 最好）；“仓库约束匹配”指 2 MB 二进制、无 async runtime、无 npm/打包器、
481 KB 单页、ed25519 签名、事件流重放。

| 维度 | A2UI v1.0 全量 | **A2UI v1.0 profile（推荐）** | 自造 |
|---|---|---|---|
| 仓库约束匹配 | 2 | **4** | 4 |
| 生态与渲染器复用 | 4 | **3** | 1 |
| 稳定性 | 3（current，但 SDK 仍在为 v1.0 发 breaking） | **4**（钉快照，只跟语义） | 5 |
| 体积/依赖 | 2 | **4** | 4 |
| 离线 | 4 | **5** | 5 |
| a11y/i18n/主题 | 2 | **3**（a11y 继承，另两层自建） | 2 |
| 自定义组件安全 | 4 | **4**（+ 平台签名） | 2 |
| 迁移成本（从零） | 3 | **4** | 3 |
| **合计** | 24 | **31** | 25 |

> 稳定性风险要写进票面：A2UI v1.0 在 2026-12-01 的 SDK 发布说明里仍列着 `(v1_0)` 的
> BREAKING CHANGE；采用时**钉死规范快照**（commit + 抓取日期），按季度评估，不追周更。
> 若 P2 动工前出现 v1.1/首个 Final 声明，再评估是否升级。

---

## 6. 平台 catalog 与组件最小集

### 6.1 原则

- **P1 只有一个平台 catalog**（`svcd:platform/service@1`），包含本阶段所有组件；
  不启用多 catalog 混用。P4 要接第三方自定义组件时再开多 catalog（A2UI v1.0 支持）。
- **平台 catalog 是 A2UI Basic Catalog 的超集**：Basic 的组件名/语义尽量沿用；
  我们新增的 `Table`/`Timeline`/`Grid`/`Split` 等扩展组件，外部 A2UI renderer 不认识是正常的。
  因此“与 A2UI 生态互操作”只承诺**子集导出**（只发 Basic Catalog 能渲染的组件），
  不承诺外部 renderer 能渲染平台扩展组件。反过来，A2UI 只能作为我们的 wire 形状，
  不能当作我们的完整 UI Schema——完整 Schema 是 PageManifest。
- 组件名尽量沿用 A2UI Basic Catalog 的名字/语义（`Text`/`Button`/`TextField`/...），
  减少认知成本；布局扩展（`Stack`/`Grid`/`Split`）与数据扩展（`Table`/`Timeline`/...）是平台组件。
- 每个组件条目 = JSON Schema：`component: {const}`、props、`allowedParents`/`allowedChildren`、
  子节点用 `ComponentId`/`ChildList`、输入用 `Checkable`。
- catalog 不联网取 `$ref`；所有 `$ref` 指向自身或同版本 `common_types.json`。
- catalog 有 `protocolVersion` 与内容哈希；发布时签名，渲染器只加载签名匹配的版本。

### 6.2 组件最小集

| 类别 | P1（Web） | P3（Native） | 说明 |
|---|---|---|---|
| 布局 | `Stack` `Row` `Grid` `Tabs` `Split` `Card` `Divider` | 同左 | 尺寸 `hug/fill/fixed/weight` + `min/max/aspect`；`gap`/`padding` 用 token |
| 文本 | `Text`（`variant`/`tone`/`maxLines`/`overflow`） | 同左 | 支持安全 Markdown 子集（标题/粗体/链接/行内代码），禁原始 HTML |
| 图片 | `Image`（`src`/`alt`/`fit`/`aspect`） | 同左 | `alt` 必填或 `decorative: true`；URL scheme 白名单 |
| 图标 | `Icon` | 同左 | 用 catalog 内置图标名，不收 SVG 字符串 |
| 表格 | `Table`（`columns`/`source`/`rowKey`/`sort`/`page`/`empty`） | 同左 | 真 `<table>` 语义；P1 不做虚拟滚动 |
| 时间线 | `Timeline`（`source`/`items`/`live`/`autoScroll`） | 同左 | list/feed + `<time>`；流式节流 |
| JSON | `Json`（`source`/`mode`（tree 或 text）/`maxDepth`/`maxBytes`） | 同左 | 默认展开 2 层；secret 先脱敏 |
| 进度 | `Progress`（`value`/`indeterminate`/`label`） | 同左 | indeterminate 不设 `aria-valuenow` |
| 提示 | `Alert` `Empty` `Badge` | 同左 | 空态给下一步动作；错误用 `role=alert` |
| 输入 | `TextField` `TextArea` `CheckBox` `ChoicePicker` `Slider` `DateTimeInput` `FileUpload` `SecretField` | 同左 | secret 不回显、不进数据模型/日志；文件走系统选择器 |
| 动作 | `Button` `Link` | 同左 | `variant`/`loading`/`disabled`/`confirm`；pending 幂等 |
| 表单容器 | 编译期展开，不用运行时 `Form` | 同左 | P4 动态表单再引入 |
| 自定义 | `Custom:<id>`（P4） | 同左（编译进 app） | props schema + 签名；Web 沙箱，Native 编译期绑定 |

**不在 P1 的**：菜单组件（菜单由 shell 渲染）、图表、地图、富文本编辑器、视频/音频、
拖拽排序、虚拟滚动、动态表单。A2UI Basic 的 `Video`/`AudioPlayer` 也不进 P1，避免媒体解码负担。

### 6.3 布局契约

- 6 种容器：`stack`（纵向流）、`row`、`grid`（固定列数或 minColumnWidth，不开放
  `auto-fit/minmax`）、`tabs`、`split`（可拖分，必须有键盘替代）、`card`。
- 尺寸每轴：`hug` / `fill` / `fixed(px)` / `weight(n)` + `min`/`max`/`aspect`。
- 禁止：百分比高度、绝对定位、`order`、原始 CSS、`position`、`float`。
- 断点**按容器宽度**，不按视口；同宽度双端必须选同一档。
- 方向性用 `start`/`end`，不用 `left`/`right`；RTL 由渲染器镜像。
- 验收：同宽度下断点档位一致；无溢出；谁 fill 谁 hug 一致；允许文本换行点/行数差异。

### 6.4 自定义组件（P4）

- **注册**：catalog 包 = `catalog.json`（组件 JSON Schema + props + `allowedParents`）+
  实现映射 + 版本 + 支持的 profile/平台 + 签名。
- **签名**：复用现有 ed25519 信任链；签名覆盖 catalog 文档 + 实现包哈希；
  安装时校验，加载时再校验哈希；未签名/哈希不匹配拒绝。
- **Web 实现**：第三方组件运行在**沙箱 iframe**（`sandbox="allow-scripts"`，不带
  `allow-same-origin`），通过窄 postMessage 协议拿 props、发 action；宿主校验 origin/source/
  消息形状；默认 `connect-src 'none'`，不加载外部网络。平台内置组件可直接用 Web Components，
  但不作为第三方隔离边界（Shadow DOM 不是安全边界）。
- **Native 实现**：P3/P4 **不运行时代码加载**；自定义组件必须在 app 打包时编译进二进制，
  由发布者/平台审核；Wasm 组件（Wasmtime）作为 P5 选项，不改变主链路。
- **props schema**：JSON Schema 子集；**作者/发布期**严格校验，未知 props 拒绝（避免拼写错误静默）；
  **运行时渲染器**对未知 props 容忍（忽略并保留，不炸整页），这样旧 app 看到新字段不白屏。
  默认值由服务端填，客户端不猜；props 变更 = 新 catalog `@N`。
- **降级**：渲染器不支持该 catalog/组件 → 渲染 `Unsupported` 占位（带组件名/说明），
  服务端优先编译成 `Text`/`Json` fallback；不白屏。

---

## 7. 渲染器

### 7.1 Web 渲染器（P1 内嵌控制台；P2 抽出给 `/s` 复用）

**约束**

- 控制台是 481 KB 单页、手写模块、仓库内拼装/压缩，无 npm、无打包器；
  服务页面可以是独立资产，但同样不应为了 UI 引一条前端构建链。
- 现有页面没有 CSP/Trusted Types；引入通用渲染器后必须补（§9.2）。
- 主题/i18n/a11y 的契约见 §8；渲染器只实现，不重新定义。

**路线对比**

| 路线 | 体积（实测/估算） | 依赖/构建 | 评价 |
|---|---|---|---|
| **手写 DOM 解释器（推荐）** | 目标 ≤120 KB minified / ≤35 KB gzip（硬上限 45 KB） | 无 | 只实现 profile + 平台 catalog；与仓库工具链一致；可控 |
| Web Components / Shadow DOM | 0 依赖 | 无 | 可做内部组件封装，但 Shadow DOM 不是安全边界；a11y/焦点要额外测 |
| Lit | `lit@3.3.3` +esm 约 33 KB raw / 7.7 KB gzip；组件另写 | 需 vendor/构建 | 体积可接受，但多了模板/构建心智；P2 可重估 |
| Preact | `preact@11.3.0` +esm 约 12 KB raw / 5.3 KB gzip | 需构建 | 运行时小，但渲染器仍要自己写协议/catalog；收益低 |
| 官方 `@a2ui/web_core` | `0.17.0` +esm 约 462 KB raw / 120 KB gzip | npm/CDN + 自写 DOM catalog | 协议齐全，但体积是控制台的 1/4；不适合 edge/单页预算 |
| 服务端渲染 HTML | 0 JS | Rust 模板 | 适合降级/首屏/无 JS；不能替代交互页面 |

> 体积是 jsDelivr `+esm` 合并包实测（2026-12-08），不是生产 bundle；官方包含协议 + catalog +
> 依赖，不能直接当“渲染器大小”。结论不变：**P1 不引第三方运行时**。

**推荐**

- **P1 先把渲染器内嵌进控制台**：代码放 `src/assets/console/modules/render/`，进现有
  `console.manifest.json`，随 `minify-static` 拼装；零新增请求。P2 再从同一份源码产出
  `/ui/renderer.<hash>.js` + `.css` 给 `/s/{slug}` 复用；P1 不做独立页。
- 模块切分：
  - `vnode.js`（纯数据，可序列化；无 `document`）
  - `dom.js`（唯一碰 DOM 的模块：`createElement`/`textContent`/`setAttribute` + keyed diff）
  - `bind.js`（JSON Pointer、Dynamic*、受限函数）
  - `validate.js`（JSON Schema 子集 → 字段规则；URL/Markdown 安全函数）
  - `components/`（平台组件；只产出 VNode）
  - `surface.js`（消息 → 状态 → VNode）
  - `i18n.js`、`theme.js`
  这样 `node:test` 可覆盖 80% 逻辑，fake DOM 覆盖 applier，浏览器只测端到端。
- 渲染：语义 VNode → DOM applier；不做通用虚拟 DOM；列表用 keyed diff（`data-key`）；
  更新按批（rAF/100ms）合并；焦点/滚动/输入中状态保持；输入 dirty 时不被服务端值覆盖。
- 安全 sink 黑名单：禁 `innerHTML`/`outerHTML`/`insertAdjacentHTML`/`document.write`/
  `eval`/`new Function`/`setTimeout(string)`/`<iframe srcdoc>`；Markdown 只走安全子集；
  URL 走白名单（§9.2）。加源码守卫 + 注入测试（先证明坏输入会红，再证明恢复会绿）。
- 自定义组件（P4）：平台内置组件用普通 DOM；第三方组件用**独立文档 iframe**
  （`sandbox="allow-scripts"`，无 `allow-same-origin`），`MessageChannel` 端口 + 128-bit
  一次性能力令牌 + 消息 JSON Schema；不共享主页面 DOM/cookie。
- 降级：`<noscript>`/无 JS 时由 Page Host 返回服务端渲染的只读 HTML（同一 PageManifest 的
  简化投影：标题、说明、已完成的 run 输出、human 表单的 HTML 版）；不返回空白。
- 缓存：P1 整页走现有 ETag/no-cache；P2 哈希资产 `Cache-Control: immutable`；
  bootstrap 数据走 `<script type="application/json">` 或单独 fetch，不放可执行内联脚本。
- 体积门：P1 渲染器 **≤35 KB gzip，硬上限 45 KB**（当前整页 114.9 KB gzip）；
  CI 断言 min/gzip，超预算必须显式改基线并说明。

**测试**

- 纯逻辑（协议/绑定/校验/URL/Markdown/VNode）用 Node 内置 `node:test`，不起浏览器。
- DOM applier 用自写 fake DOM（记录 createElement/setAttribute/textContent）测属性、顺序、
  焦点/滚动恢复；不用 jsdom（README 明说不做布局/渲染，测不了几何/a11y）。
- 浏览器 E2E/截图/axe 放 P2（Playwright 1.65 + axe-core 4.14，引入 npm 依赖与浏览器下载），
  P1 只做 node:test + 契约守卫，不阻塞。
- 共享 fixtures 与 Native 跑同一份语义树（§11.1）。

### 7.2 Native 渲染器（P3）

**先把“原生控件”拆成两条独立要求**

| 要求 | 含义 | 满足者 |
|---|---|---|
| ① 不用 WebView | FR-15.5 的硬约束；app 不能靠系统浏览器内核 | 自绘 toolkit、OS 控件封装都满足；WebView 只做兜底 |
| ② 控件是 OS 系统控件 | 绘制/输入法/主题/无障碍由平台提供 | 只有平台绑定路线（WinUI 3 / AppKit / GTK4）或 `naui`/`windows-reactor` 这类统一封装 |

FR-15.5 的原文“app 用原生控件，不用 WebView”按字面同时要求 ① 和 ②。**这是产品必须先拍板的口径**
（D15）：如果只要求 ①，自绘 toolkit 是主力；如果要求 ②，P3 就只剩 OS 控件封装/三平台绑定。

**推荐（P3 主路线）**

```
UI Schema（PageManifest）
   │ 编译/校验
   ▼
UiNode（平台中立语义树：role/label/state/i18n key/action）
   ├── Slint adapter（P3 主候选）
   ├── egui adapter（退路）
   ├── naui / windows-reactor（OS 原生控件对照，spike）
   └── WebView adapter（兜底，现状 wry/tao）
```

主候选 **Slint**，退路 **egui**；`naui`/`windows-reactor` 只做 OS 原生控件路线的并行 spike，不进主干。
理由不是“Slint 最好”，而是它同时满足四个硬条件：

- 默认启用 `accessibility`（AccessKit），且 winit 后端把 `.slint` 的 `accessible-*` 映射到约 40 个
  AccessKit role（Button/CheckBox/ComboBox/List/TextInput/PasswordInput/Slider/Tabs/Table/Progress…），
  可做无头 a11y 树断言；
- 默认带 `renderer-software`（纯 CPU），无 GPU 的 CI 也能跑 headless + 截图；
- 依赖里**没有 tokio/futures**（tokio 只在 dev-dependencies），符合“核心不引入 async runtime”；
- 官方有 no_std/MCU 裁剪路径（`MinimalSoftwareWindow`），体积可压。

**候选对照（加权分数来自分线证据，权重：许可 15 / a11y 20 / 文本 15 / 体积线程 15 / 成熟度 20 / 测试 10 / 解耦 5）**

| 候选 | 许可 | a11y | 文本/i18n | 体积/线程 | 成熟度 | 测试 | 加权 |
|---|---|---|---|---|---|---|---|
| **Slint 1.19** | 4（桌面 RF 免费但要 attribution；embedded 需商业/GPLv3） | 5（AccessKit 默认开，约 40 role） | 4（fontique 回退、`@tr`+gettext、可选 parley） | 4（software renderer、无 async、可裁剪；默认 wgpu 后端较大） | 4 | 5（官方 headless + a11y 查询 + MCP 截图） | **4.30** |
| **egui 0.38** | 5（MIT/Apache） | 4（AccessKit + egui_kittest） | 2（无 bidi/复杂整形；CJK 要自带字体） | 3（即时模式；默认 wgpu） | 5 | 5（kittest 快照 + 容差） | **4.00** |
| **naui 0.20** | 5（MIT/Apache） | 5（系统 a11y，但跨平台一致性最差、未实测） | 3（平台栈强，但运行中不能切语言） | 4（无 async；但需 Windows App SDK/GTK4 运行时） | 1.5（0.20，2026-08 首发，4 个月 22 版，单维护者，~1.5k 下载） | 2（无 headless/快照工具） | **3.55** |
| windows-reactor 0.101 | 5（MIT/Apache） | 5（WinUI/UIA） | 3（仅 Windows） | 3（Windows App SDK） | 2（preview，API 会变） | 2 | 3.45（只覆盖 1/3 平台） |
| Xilem/Masonry 0.5 | 5 | 4（AccessKit + consumer） | 4（parley） | 3（tokio 普通依赖；MSRV 1.100 高于本机 1.99.1） | 2（experimental） | 3 | 3.40 |
| fenestra 0.41 | 5（MIT/Apache） | 4（AccessKit + `access_tree()`） | 3（parley；内嵌拉丁字体，CJK 待验） | 2（wgpu/vello 必需） | 2（0.x，单维护者） | 5（确定性 golden PNG） | 3.40 |
| iced 0.14 | 5（MIT） | **1（源码无 accesskit）** | 4（cosmic-text + IME） | 3（futures/executor 依赖） | 4 | 3（无官方快照） | 3.25 |
| Blitz 0.3-beta | 5 | 3（accesskit 可选） | 4（parley + ICU） | 2（wgpu + 完整 CSS 引擎） | 3（beta） | 3 | 3.25（HTML/CSS 与 FR-15.4 冲突） |
| Floem 0.2 | 5 | **1（无 a11y）** | 3 | 3 | 2（发版停在 2024-11） | 2 | 2.55 |
| Makepad 1.0 | 4 | **1（无 a11y）** | 2 | 3 | 3 | 2 | 2.45 |

> 结论：**iced 不适合**（无 a11y + futures/async 冲突）；Xilem 太实验；Floem/Makepad 无 a11y；
> Blitz 是 HTML/CSS 引擎，和“Schema 不写 HTML”冲突。真正可落地的是 Slint（主）/ egui（退）。

**Slint 的许可证边界（必须写进选型票）**

- 三选一：GPLv3 / Royalty-free 2.0 / Commercial。
- RF 2.0 只授予 Desktop / Mobile / Web Application，**§3 明确排除 Embedded Systems**；
  **§2 要求 attribution**（`AboutSlint` 组件或官网 badge 二选一）。
- 定价页：免费档/GPLv3 档不勾“attribution 可选”；Enterprise/Small Enterprise/Startup 三档才勾。
  嵌入式按设备收 royalty（$1/device 起）或走 GPLv3。
- → PC 桌面闭源 app 可免费用（带 attribution）；**同一渲染器随 edge 设备出货必须买授权或 GPLv3**。
  这是产品/法务决策，不是技术选型能消化的。

**OS 原生控件路线（并行 spike，不进主干）**

| 候选 | 事实 | 判断 |
|---|---|---|
| `naui` 0.20.1 | MIT/Apache；一套 Rust API 驱动 WinUI 3 / AppKit / GTK4 / Web DOM 真控件；2026-08-28 首发，4 个月 22 版，单维护者，~1.5k 下载；Windows App SDK 1.3+/GTK4.10+libadwaita/AppKit；UI 线程独占、`!Send`；无 a11y 实测、无 headless 工具；known-limitations 列 30+ 平台差异 | 只能做“真 OS 控件”的可行性 spike，不作为生产依赖 |
| `windows-reactor` 0.101 | Microsoft `windows-rs` 出品；MIT/Apache；WinUI 3；**preview，API 会变**；仅 Windows；Windows App Runtime 2.6.4 | 仅 Windows 参考；不能单独成案 |
| 手写平台绑定 | `objc2-app-kit`（下载 1.06 亿）、`gtk4` 0.11、`windows` 0.101 都成熟，但三套布局/事件/主题/打包 | 三平台 ≥6 人月且长期维护；只在必须字面 OS 控件时考虑，优先复用 naui 封装 |

**进程/线程模型（硬约束）**

- winit 文档明确：event loop 必须在主线程创建，否则 panic。GUI 不能塞进 svcd daemon 的 reactor/线程模型。
- 沿用现有 `gui` feature 的形态：**feature-gated 的独立子命令/二进制**（例如 `svc app`），
  main 线程 = toolkit event loop；与 daemon 走既有 IPC（控制通道/HTTP/SSE），不把 GUI 拉进 daemon 二进制。
- 嵌入式 2 MB 体积门不包含 GUI（`gui`/`app` feature 不参与嵌入式构建）；桌面 `gui` 门是 30 MB，
  容得下一个自绘 toolkit。**不能把 GUI 依赖加进默认构建**。

**P3 spike（4–6 周，1 人）**

| 里程碑 | 内容 | 验收 |
|---|---|---|
| M1（1 周） | `UiNode` 定义 + PageManifest→节点树（stack/form/table/text/button/select/progress）+ adapter trait | 纯数据单测：Schema→节点树快照 |
| M2（1–2 周） | Slint 后端：一个数据驱动 `Renderer` 组件（`for`/`if` + 组件注册表），跑通 form + table + timeline | 可运行 demo；CJK 表单可输入（IME） |
| M3（1 周） | a11y：AccessKit 树断言（button/textinput/table 的 role/label/state）+ 键盘焦点顺序 | headless 测试进 CI |
| M4（1 周） | 体积/视觉：release `opt-level=z`+LTO+`panic=abort` 下 GUI 二进制增量；software renderer golden PNG | 数字进报告 |
| M5（0.5 周） | 对照：naui 或 windows-reactor 单平台（Windows）最小窗体验证 + a11y/体积/部署事实 | 一页对照结论，决定 P4 是否换后端 |

**量化判据（建议写进票面）**：GUI 二进制 ≤ 30 MB 桌面门且相对 WebView 版增量 ≤ 12 MB；
冷启动 ≤ 200 ms（PC）；headless 无 GPU 可跑 a11y 断言 + golden；CJK 无 tofu、IME 可输入；
`cargo build --no-default-features` 不受影响。

**失败退路（按顺序）**

1. Slint 映射成本过高 → 换 **egui** 后端（adapter 不变；接受样式/文本弱项）。
2. 自绘路线整体不达标 → 回 **WebView 兜底**（现状 gui），把 FR-15.5 降级为“WebView + 原生外壳”，
   重开需求。
3. 产品坚持 OS 原生控件 → 用 **naui** 做单平台试点（Windows 优先），接受“三平台三套验收”。

**与现有代码的接法**

- Rust 侧新增 `ui/` 领域：PageManifest 解析/校验、A2UI profile 状态机、catalog 注册表、
  数据模型/绑定/校验；渲染器只实现 `render/` 适配层（widget 映射 + 事件）。
- 节点树是唯一跨端契约：`UiNode.role/label/description/value/state` 内建，Web 映射 ARIA、
  自绘后端映射 AccessKit、OS 控件映射控件属性；a11y 不靠后端补丁。
- i18n 在节点树上做：存 key + 参数，本地 Page Host 解析；渲染器只做值格式化。
- 降级有记录：不支持的节点 → fallback 组件 + `notes`（借 fenestra 的 `NoteKind/NoteSeverity` 思路），
  旧 app 不白屏。
- **fenestra 借、不买、不自建**：它的 A2UI v0.9 映射表、`Note` 降级上报、
  `Frame::access_tree()` + 确定性 golden PNG 是最佳参考；但它是 vello/wgpu 自绘、0.x、单维护者，
  且 A2UI v0.9 与我们的 v1.0 有版本漂移，不进 Cargo 生产依赖。


### 7.3 单实现路线：Rust 原生 + WebAssembly 上 Web 是否更好

> **2026-12-08 已拍板：方案 B（JS DOM Web 渲染器 + Rust Native），D19。**
> Rust→Wasm 单实现只保留“Web 是附属视图”的对照 spike，不作为公开发布页面的路线。

结论先行：**对公开发布的 Web service 页面，不推荐；对“Web 只是附属视图/内部工具”的场景，
可以作为对照方案。** 原因不是“wasm 慢”，而是三条硬约束叠在一起：a11y、浏览器/DOM 集成、体积/启动。

| 路径 | Web 渲染方式 | a11y | 主题/品牌 | 成熟度 |
|---|---|---|---|---|
| **Slint → wasm** | `<canvas>` + WebGL，**不用 DOM/CSS** | **无**（官方文档明确“Accessibility features … are not available”） | 自绘，完全可控 | Slint 成熟，但官方说 Web 不是通用场景 |
| **egui/eframe → wasm** | `<canvas>` + WebGL | AccessKit 官方 Web 后端缺位；第三方 `egui-web-accesskit` 把树镜像到 DOM，属实验插件 | 自绘，可控 | egui 成熟，Web 非主场景 |
| **naui-web → wasm** | **标准 DOM 控件 + Flexbox**（`<button>`/`<input>`/`<progress>`…） | 浏览器 DOM，理论可访问 | 浏览器默认样式为主，DTCG 品牌 token 受限 | naui 0.20，2026-08 首发，单维护者 |
| **iced/其他 → wasm** | canvas/自绘 | 无/弱（iced 源码无 AccessKit） | 自绘 | 中/低 |
| **JS DOM + Rust Native（本文推荐）** | DOM | 完整 ARIA | token 完整 | 高 |

关键事实：

- **Slint 的 Web 文档自己把结论写死了**：渲染到 `<canvas>` + WebGL，不使用 DOM/CSS；
  **screen reader 等无障碍能力不可用**；“currently not recommended for building general-purpose
  web applications”，只适合 demo、Web 非主平台的一致 UI、工具/dashboard。
  这直接违反 FR-15.6（WCAG 2.2 AA）和“页面/菜单/表单”的浏览器语义。
- **egui/eframe 的 Web 也是 canvas**；AccessKit 的 Web 适配器在官方生态里仍缺位，
  `egui-web-accesskit` 是社区实验插件。要满足 AA，等于在 canvas 外再维护一棵 DOM a11y 树，
  这比直接写 DOM 渲染器更贵。
- **naui-web 是 native toolkit 候选里唯一“Rust→wasm 但输出真 DOM”的路线**：标准 DOM 控件 + Flexbox。
  它可能同时满足 a11y 与单代码库，但 naui 本身 0.20、2026-08 首发、单一维护者、无 headless 测试；
  而且“浏览器默认控件样式”与 DTCG 主题/品牌 token 冲突，`Table`/`Timeline`/`Menu` 等
  平台组件仍要补。它是**值得 spike 的对照**，不是生产默认。
- **Rust DOM 框架（Dioxus/Leptos/Yew）不是这条路的替代**：它们能输出 DOM，但不是 native toolkit，
  本文未把它们纳入 native 候选；Dioxus 的 native 路线是否满足 FR-15.5（真 OS 控件）要单独核对。
  选它们等于走另一条“Rust 全栈”路线，不在本文的 native toolkit 候选内。
- **单实现不是零成本**：Web 侧仍要处理焦点、输入法、文件选择、剪贴板、滚动、响应式、CSP、
  浏览器差异；canvas 路线还要自己实现文本渲染与 a11y 镜像。省下的是 widget 实现，
  不是 Web 集成。
- **单代码库的前提是 native 与 Web 用同一个 toolkit**：Slint native + Slint wasm 是 canvas；
  naui native + naui-web 才是 DOM。不能把“Slint native + naui-web”叫一套代码。
- **可逆性**：先做 JS Web 不会锁死未来——PageManifest/A2UI profile 不变，渲染器可替换；
  反过来先把 Web 锁进 canvas wasm，回退成本更高。
- **CSP**：wasm 需要 `script-src 'wasm-unsafe-eval'`（或更宽的 `'unsafe-eval'`）才能实例化，
  比纯 JS 页面更宽；公开页面要权衡。
- **体积/启动**：wasm 包 + wasm-bindgen glue 通常显著大于 35 KB gzip 的 JS 渲染器；
  具体数字必须用同一个页面实测，不要拍脑袋。

**什么时候单实现更好**

- Web 只是桌面 app 的附属/演示，不是发布主面；用户少、可要求现代浏览器；a11y 不是硬指标；
- 或 `naui-web` 通过 spike：a11y/主题/组件/性能达标，且团队接受 0.x 依赖；
- 或只把**非 DOM 逻辑**（PageManifest 解析、绑定、校验、布局计算）编到 wasm，DOM 仍由 JS
  薄层渲染——这是折中，但收益要实测。

**推荐**

- 公开发布的服务页面：**JS DOM Web 渲染器 + Rust Native**；用 PageManifest/A2UI profile +
  共享 `UiNode`/`VNode` 语义树 fixtures 控制双端漂移。
- 若产品决定“Web 是附属视图”：立项做 **Slint→wasm 或 naui-web 的对照 spike**，同一页面测
  gzip/br、TTI、axe/屏幕阅读器、CJK/IME、主题、CSP；不通过就回 JS。
- **不要把“Rust 原生 + wasm”当默认**，除非 spike 用数字证明它更好。

**Spike 判据（建议，不是事实）**

| 指标 | 门槛 |
|---|---|
| a11y | axe + 手动屏幕阅读器通过 WCAG 2.2 AA；canvas 路线必须有 DOM a11y 镜像 |
| 体积 | 首次传输（gzip/br）与 JS 方案对比；目标不高于 JS 方案的两倍（具体由产品定） |
| 启动 | 中端移动设备 TTI 与 JS 方案同一量级 |
| 主题 | DTCG token 能映射；不能只剩浏览器默认样式 |
| 输入 | CJK/IME/RTL/200% 缩放可用 |
| CSP | 可接受 `'wasm-unsafe-eval'` |
| 维护 | 0.x 依赖/单一维护者的风险可接受 |

## 8. 主题、i18n 与可访问性

### 8.1 主题 tokens

- 文件格式用 **DTCG Design Tokens Format Module 2025.10**。状态有两份口径：W3C CG 的
  **Final CG Report**（2025-10-28）与 `tr.designtokens.org` 的 **Draft CG Report**（2026-09-08）；
  共同点是**都不是 W3C Standard、不在 Standards Track**，对外不要宣称“符合 W3C 标准”。
  我们只取 `$type`/`$value`/alias/group 的稳定子集，构建期编译成 CSS 变量/`Theme` 常量；
  不把整份规范当运行时契约。注意官方 JSON Schema 对“从 group 继承 `$type`”的值不校验，
  校验器必须自己按继承后的类型校验 `$value`。
- 三层 token：
  - primitive（色阶/字号/间距/圆角）：**只有宿主可改**，Schema 不可引用；
  - semantic（`bg.surface`/`text.primary`/`border.default`/`focus.ring`/`danger.*`）：
    作者可按白名单覆盖 seed/密度/圆角比例；
  - component（`button.primary.bg.hover` 等）：宿主与官方组件库所有，作者不可改。
- 模式：`light`/`dark`/`high-contrast` 三份同 key；缺 key 回退 light 并构建期报警。
- 颜色：sRGB 为基线；作者可用 OKLCH 书写，发布时预解析成 sRGB；P3/广色域只在宿主声明支持时启用。
- 对比度：按 WCAG 2.x 校验 semantic 对（正文 4.5:1、大文本 3:1、非文本 3:1）；
  **APCA 不作验收依据**（WCAG 3 仍未成标准）。
- Web 映射到 CSS 自定义属性（现有 `tokens.css` 的 `--brand`/`--radius` 可作为兼容层）；
  Native 编译成 `Theme` 常量/枚举，切主题换整张表。
- 作者可写：`mode`/`brandSeed`/`density`/`radiusScale`；宿主锁定：焦点环、语义色、
  字体家族/加载、组件态派生、低对比组合。越界键发布期告警并忽略。

### 8.2 i18n

- **目标消息语法是 ICU MessageFormat 2**（UTS #35 / CLDR Part 9，CLDR 49，2026-10-21 状态 stable，
  可作规范性引用）。但 **P1 不引 MF2 运行时**：浏览器没有内建 `Intl.MessageFormat`，引
  `intl-messageformat`/Fluent 会破坏“无依赖”约束。P1 只实现 **message key + `{name}` 占位符 +
  `Intl.PluralRules`/`NumberFormat`/`DateTimeFormat`** 的子集；需要 select/gender/嵌套时，
  P2 再选“构建期 MF2 编译”或 Fluent（二选一，不并行上两套）。
- 数字/日期/货币：Web `Intl`（ECMA-402 13th，2026-06）、Native ICU4X（v2.4）；
  服务端只发 ISO 8601 UTC + 数值，显示层格式化。
- PageManifest 存 **message key + 参数**，不存 UI 字面量；字面量只允许用户内容/
  作者显式标记 `literal: true` 的品牌名。
- 解析位置：**Page Host**（Web 服务端 / Native 本地宿主）按 locale 解析成字符串再放进 surface；
  渲染器只负责值格式化（`formatNumber`/`formatDate`/`formatCurrency`/`pluralize`）。
- 这样保持 A2UI wire 兼容（Text 仍是字符串），语言切换 = 重新生成/加载 locale 变体；
  Native 离线时本地宿主解析，不依赖平台。
- 回退链：`zh-Hant-HK` → `zh-Hant` → `zh` → 宿主默认 → `en` → 显示 key 并上报
  `i18n.missing_key`；构建期检查默认 locale 覆盖。
- RTL：根节点 `dir`；P1 用 `<bdi>`/LRI-PDI 隔离混排中的用户内容；P2 若采用 MF2，
  按其 bidi 章节自动插入隔离符；方向性图标镜像，logo/媒体/数字不镜像。
- 一致性：Web/Native 的 CLDR/ICU/tz 版本写进 release notes/health；
  golden fixtures 逐字比对；不一致以宿主锁定版本为准。

### 8.3 可访问性

- 基线 **WCAG 2.2 AA**（W3C Recommendation，2023-10-05）；WCAG 3 仍是草案，不作为验收。
- 关键 SC：1.3.1 结构、1.4.1 颜色非唯一编码、1.4.3 对比度、1.4.4 200% 缩放、
  1.4.10 320px 重排、1.4.11 非文本对比、2.1.1 键盘、2.4.3 焦点顺序、2.4.7 焦点可见、
  2.4.11 焦点不被遮挡、2.5.7 拖拽替代、2.5.8 24×24 目标、3.3.1/3.3.2/3.3.3 表单错误、
  3.3.7 不重复录入、4.1.2 名称/角色/值、4.1.3 状态消息。
- role 由组件类型派生；作者不能写 `role`/`aria-*`；只能写 label/description/live/hidden/
  heading level/decorative。
- 表单：label 用 `for`/`fieldset`/`legend`，placeholder 不算 label；必填不只靠颜色；
  提交失败把焦点移到错误摘要，摘要链接到字段；字段 `aria-invalid` + `aria-describedby`；
  已知修正给建议（3.3.3）；多步人工节点恢复后不重复录入（3.3.7）。
- 表格：只读用真 `<table>`/`table`/`row`/`columnheader` 语义；排序状态用 `aria-sort`；
  空态是独立节点（不是空表）并给下一步动作；**不做虚拟滚动**（会破坏行导航/find-in-page），
  用分页 + `aria-rowcount`。
- 时间线：用 list/feed + `<time datetime>`；`autoScroll` 在用户手动滚动后停止跟随；
  流式播报只放在单点 `role="status"`，不把整条时间线设 `aria-live`；错误一次性 `role="alert"`。
- APG 模式：menu（menubar/menu-button）、tabs、dialog（焦点陷阱）、table、
  split（windowsplitter）、select（listbox/combobox）、progress（meter）；
  **timeline 没有 APG 模式** → 用 list/feed + `<time>`，不自造 role。
- 流式更新：只播状态跃迁（started/waiting/finished/failed），不播中间日志；
  `role="status"` + `aria-atomic="false"`；≥500–1000ms 合批；用户输入中不播；
  提供减少播报开关。
- 焦点/目标：统一 `:focus-visible` 焦点环，不用 `outline:none`；目标 ≥24×24 CSS px；
  sticky 头/底栏留 `scroll-margin`，避免 2.4.11；`split` 拖拽/表格排序/文件拖拽提供键盘/单点替代。
- 高对比/缩放/RTL：forced-colors 下保留边框/形状；200% 文本缩放不丢内容；
  Native 响应系统字号；RTL 由渲染器镜像。
- AccessKit 是 Native 侧桥（egui/Slint/Bevy/Freya/Xilem 已集成，平台适配 macOS/Unix/Windows）；
  Web 用 DOM/ARIA。两者语义要对齐，但 live region/键盘模式需各自实现。

---

## 9. 安全模型

### 9.1 信任边界

| 边界 | 信任 | 不信任 |
|---|---|---|
| PageManifest 作者 | 平台内发布者/编辑器 | 不能写 HTML/JS/CSS；不能写角色名单；不能绕过 exports |
| Catalog | 平台签名 + 安装时校验 | 未签名/哈希不匹配的 catalog；运行时下载的代码 |
| Renderer | 宿主代码 | 不判权限、不信任 action context 里的身份/价格 |
| Page Host | 服务端 | 不信任客户端上报的能力以外的任何声明；不信任渲染器 |
| 自定义组件 | 签名 + 审核 + 沙箱 | 默认不信任第三方代码；Web 隔离，Native 不动态加载 |

### 9.2 具体规则

- **Schema 无 HTML/JS**：校验器拒绝 `html`/`script`/`style`/`srcdoc`/`on*`/`class`/`css`/
  `innerHTML` 一类键；字符串长度、数组长度、树深、节点数设上限。`Text` 的 Markdown 只允许
  安全子集（标题/粗斜体/链接/行内代码/列表），链接只允许 http/https，`rel="noopener noreferrer"`，
  禁原始 HTML。
- **渲染 sink 黑名单**（源码守卫 + 注入测试，不是口头约定）：`innerHTML`/`outerHTML`/
  `insertAdjacentHTML`/`document.write`/`eval`/`new Function`/`setTimeout(string)`/
  `<iframe srcdoc>` 一律禁用；替代是 `createElement` + `textContent` + `setAttribute`。
  守卫加进 `check-console` 的 self-test：先注入一个 `innerHTML =` 证明会红，再恢复证明会绿。
- **URL 白名单**：`new URL(value, location.origin)` 后只允许 `http:`/`https:`；相对路径必须
  同源；拒绝 `javascript:`/`file:`/`blob:`、协议相对 `//host`、控制字符；`data:` 只允许小尺寸
  位图，**不允许 `image/svg+xml`**（SVG 是活动内容）。`<base>` 不接受，CSP `base-uri 'none'` 兜底。
- **`openUrl`**：只允许 http/https；必须由用户手势触发；`noopener,noreferrer`。
- **CSP**：当前页面把全部 CSS/JS 内联进 `index.html`，`script-src 'self'` 直接失效。
  两条路：(a) 构建期算 sha256 写进响应头（`console.rs` 已有 sha256/ETag）；(b) 把内联块外置成
  `/assets/console.<hash>.js|css`，CSP 只写 `'self'`。**推荐 (b)**，它同时解决 P2 的
  `/ui/renderer.<hash>` 复用。基线：
  `default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:;
  font-src 'self'; connect-src 'self'; frame-src 'none'; object-src 'none';
  base-uri 'none'; form-action 'self'; frame-ancestors 'none'`。
  自定义组件 iframe 单独放宽 `frame-src 'self'`，iframe 内自己的 CSP 默认 `connect-src 'none'`。
- **Trusted Types**：`require-trusted-types-for 'script'` 可作渐进增强（Chrome 83+、
  Firefox 148+、Safari 26+；WebKitGTK/旧 WKWebView 需实测）。先
  `Content-Security-Policy-Report-Only` 观察，再决定是否强制；手写渲染器不碰 sink 时可
  `trusted-types 'none'` 运行。
- **自定义组件 iframe**：独立文档 + `sandbox="allow-scripts"`（**不给 `allow-same-origin`**），
  `allow` 默认拒绝 camera/mic/geolocation；父子只通过 `MessageChannel` 端口通信，消息
  `{v,id,type,payload}` 过 JSON Schema；握手用 128-bit 一次性能力令牌（绑定 surface/实例）。
  **opaque origin 下 `event.origin` 是 `"null"`，不能只靠 origin 判断**；要校验
  `event.source === iframe.contentWindow` + 令牌 + 端口。Shadow DOM 和 Web Worker 都不是安全边界。
- **不要沿用现有插件 UI 的 iframe 模型**：`core.js` 里的插件 iframe 是同源、无 sandbox，
  插件页与主页面同权限（可读 cookie/调 API）。自定义组件必须是独立 origin/sandbox；
  若要给插件 UI 降权，单独开票，不要混在 UI 框架里改。
- **Secret**：Schema 只引用字段名；值不在数据模型/日志/事件/导出/URL/`data-*` 里；写后不回显；
  提交后清空并重建节点；`<input type="password" autocomplete="new-password">`，值只写
  `input.value`。服务端脱敏；a11y 只掩码值，不要 `aria-hidden` 整个字段（会丢标签）。
- **Action 鉴权**：所有动作服务端复验 run/wait/tenant/role/entitlement/price；
  `capability.invoke` 只允许 exports；幂等键去重；审计 `(principal, action, decision)`。
- **catalog 签名**：ed25519，签名覆盖 catalog manifest 的 canonical JSON + 每个文件 sha256；
  安装时验一次、加载时按 `{id,version,hash}` 再验一次；注册表固定版本（run 启动时绑定，
  运行中不换组件）；未签名只能本地开发模式（显式开关）。
- **资源上限**：组件树深度 32、节点数 2,000、单节点 JSON 64 KB、时间线 500 条、
  表格每页 50–100 行、事件 50/s、action 速率；超限拒绝/截断并上报，不无限增长。


---

## 10. 版本化、能力协商与降级

### 10.1 三层版本

| 层 | 载体 | 变化频率 | 兼容策略 |
|---|---|---|---|
| PageManifest | `schema: "svcd.page/1"` | 快（业务） | 平台编译器支持 N/N+1；旧版本可读 |
| A2UI profile | surface `version: "1.0"` + `profile: "svcd/1"` | 慢（破坏性才动） | 渲染器按版本路由；不支持则静态降级 |
| Catalog | `catalogId` + `protocolVersion` + 内容哈希 | 中（加组件/改 props） | 只增不改；props 变更 = 新 `@N`；哈希精确身份 |

### 10.2 握手

1. 渲染器在会话开始上报能力（HTTP header 或 `POST /session`）：
   ```jsonc
   {
     "a2uiRendererCapabilities": {"1.0": {
       "supportedCatalogIds": ["svcd:platform/service@1"]
     }},
     "svcd": {
       "profile": ["svcd/1"],
       "catalogs": [{"id": "svcd:platform/service@1", "hash": "sha256:..."}],
       "platform": "web|windows|macos|linux",
       "locale": "zh-CN",
       "themeModes": ["light", "dark"],
       "features": ["table", "timeline", "a11y.live"]
     }
   }
   ```
2. Page Host 选：最高共同 profile → catalog 交集/哈希 → 生成 surface；
   选择结果写进事件/日志，便于回放与排障。
3. 缺能力不报错：走 §10.3 降级。

#### 10.2.1 Page Host 端点（建议）

| 端点 | 方法 | 用途 |
|---|---|---|
| `/s/{slug}` | GET | 页面 HTML：renderer 资产引用 + `<script type="application/json">` 初始 bootstrap（不含 secret）；无 JS/旧客户端走服务端只读版 |
| `/s/{slug}/session` | POST | 能力握手；返回 `{session, profile, catalog, locale, themeMode, surfaceId}` + 初始 `createSurface` 消息 |
| `/s/{slug}/events` | GET（SSE/WS） | A2UI 消息流；`seq`/`Last-Event-ID`；按 surface 订阅 |
| `/s/{slug}/actions` | POST | A2UI `action` 信封 + CSRF + `idempotencyKey`；返回 202/结构化错误 |
| `/s/{slug}/assets/*` | GET | 页面专用资产（图片/用户上传只读副本），带 hash/ETag；不是任意文件服务 |
| `/ui/renderer.<hash>.js`、`/ui/renderer.<hash>.css` | GET | 平台渲染器资产；`immutable` 缓存 |
| `/s/{slug}/fallback` | GET | 显式只读降级页（协议/能力不支持时） |

授权：页面可见性 + exports 白名单 + action 权限；`session` 绑定 principal，不把 token 放 URL。
CSRF：同源 cookie + `Origin`/`Sec-Fetch-Site` 校验 + action 的 `idempotencyKey`。

**会话与订阅的竞态**：`session` 返回 `snapshot_seq`；渲染器订阅 `events` 时带
`Last-Event-ID: snapshot_seq`，服务端只发 `seq > snapshot_seq`。若这段已被 compact，
服务端返回明确的“需重新快照”错误，渲染器重走 `session`，不要静默丢事件。

### 10.3 降级规则（平台补 A2UI 的缺口）

- **未知组件**：渲染器保留布局位，渲染 `Unsupported` 占位（组件名 + 说明），
  **继续渲染兄弟节点**；上报 `ui.unsupported_component`。借 Adaptive Cards 的 MUST 级规则
  （未知类型丢弃/降级并继续，未知属性保留）。**未知 props**：运行时忽略并保留，不因一个新字段
  炸整页；作者/发布期仍严格拒绝（§6.4）。
- **catalog 版本不匹配**：服务端按能力编译成旧版/fallback 组件（`Text`/`Json`）；
  渲染器再兜一次占位。
- **协议版本不支持**：服务端返回**静态只读页**（服务端渲染的 HTML：标题、说明、
  已完成的 run 数据/表单的 HTML 版本）或升级提示；不返回空白。
- **禁止**：把“客户端不支持”当错误终止整页；服务端猜测客户端能力（必须来自上报/build 白名单）。
- **可观测**：降级次数、未知组件名、catalog 不匹配率、协议版本分布进指标；
  可按 surface 回放。
- **旧 app**：Native app 的渲染器版本随包固定；Page Host 按它上报的 profile 编译，
  必要时只读降级；不要求 app 升级才能打开页面。

### 10.4 增量与重放

- 常规增量用 `updateDataModel`（path upsert）；只有结构变化才 `updateComponents`。
- `updateDataModel`/`updateComponents`/`deleteSurface` 都幂等 → 可安全重放。
- 重连：`Last-Event-ID` 续传；超出保留窗口或段被 compact → 重发 `createSurface` 快照
  （内联 components+dataModel）再续增量；页面显示“正在重新同步”，不清空已有内容。
- 顺序：`seq` 单调；客户端维护 `lastAppliedSeq`，`seq <= lastAppliedSeq` 丢弃；
  出现空洞必须显式重同步，不能静默跳过。`createSurface` 必须先于同一 surface 的更新。
- 列表：keyed diff（`data-key`），只改 text/attr，不整段重建；输入 dirty 时不被服务端值覆盖；
  时间线只 append、保持滚动位置（用户不在底部时显示“有新事件”，不抢滚动）；焦点节点仍存在则不移动。
- 不用 RFC 6902 patch 做 wire 增量：`test` 需要当前文档、`move/copy` 引入路径耦合，
  且 RFC 6902 的原子性来自 HTTP PATCH（RFC 5789），SSE 上没有这层保证。真要省流量，
  只对**对象**用 RFC 7386 merge patch；数组整体替换。
- 大表格服务端分页（offset/cursor），事件只推“页数据变了”，不推整表；不做虚拟滚动
  （会破坏 table 语义/屏幕阅读器行导航），用分页 + “加载更多”。

---

## 11. 测试与视觉回归

### 11.1 共享一致性套件（双端主力）

- 一组 JSON fixtures：`PageManifest → 期望 A2UI 消息`（编译器 golden）、
  `A2UI 消息 → 期望语义树`（渲染器 golden）。
- 语义树快照包含：节点集合/顺序/父子、可见性、可聚焦集合与 Tab 顺序、
  a11y name/role/description/state、布局关系（fill/hug）、断点档位、是否溢出。
- Web（JS）与 Native（Rust）跑**同一份期望树**；像素不参与这层。
- 契约测试：catalog 每个组件必须在 Web/Native 都有实现与 a11y 契约；缺一个就红。
- 模糊测试：消息解析、JSON Pointer、Markdown、URL 白名单、深度/长度上限。

### 11.2 Web

- 纯逻辑（协议/绑定/校验/URL/Markdown/VNode）用仓库内 Node 内置 `node:test`，不起浏览器。
- DOM applier 用自写 fake DOM（记录 createElement/setAttribute/textContent）测属性、顺序、
  焦点/滚动恢复；**不用 jsdom**：README 明说不做布局/渲染，`getBoundingClientRect` 等返回
  0/假值，测不了几何/a11y。
- 浏览器 E2E/截图/axe 放 **P2**（Playwright 1.65 + axe-core 4.14，需要新增 npm 依赖与浏览器下载）：
  `toMatchAriaSnapshot()` 语义树为主，`toHaveScreenshot()` 像素为辅；
  axe-core 显式选 `wcag2a/wcag2aa` + SC tag，不假设默认集覆盖 AA。
- 像素基线只在固定 Linux 容器 + 固定字体 + 固定 DPR/locale/timeZone + `reducedMotion` 下生成；
  Playwright 官方警告渲染随 OS/硬件/电源/headless 变化，**基线不能跨平台共享**。
- 阈值建议：`maxDiffPixelRatio` 0.01 左右；字体区域遮罩；动态时间戳/随机 ID 用 mask。

### 11.3 Native（P3）

- 语义树断言为主：
  - Slint：官方 `i-slint-backend-testing` 提供 `init_no_event_loop`、mock 时间、固定 NotoSans、
    `ElementQuery::match_accessible_role/label` 做无头 a11y 断言；`renderer-software` 无 GPU 可跑；
  - egui：`egui_kittest`（AccessKit 查询 + wgpu 快照 + 像素容差）；
  - fenestra：`Frame::access_tree()` + 确定性 golden PNG（参考，不作为默认依赖）。
- 像素基线每个平台只与本平台比（Win/macOS/Linux 各一套）；跨平台只比语义。
- egui 首帧可能不稳定 → 语义树断言优先，像素快照跳过首帧。
- 高对比/200% 缩放/RTL/减少动画各一组代表性用例；live region 播报需渲染器提供 announce 原语，
  自绘 toolkit 没有 `aria-live` 对等物，必须单独测。

### 11.4 CI 分层

| 层 | 内容 | 平台 | 成本 |
|---|---|---|---|
| L1 | 语义树 + 编译 golden | 全平台 | 低，必跑 |
| L2 | 布局不变量（断点/fill/hug/无溢出/目标尺寸） | 全平台 | 低，必跑 |
| L3 | Web 像素（代表组件 + 整页） | 1 个 Linux 环境 | 中，PR 可选 |
| L4 | Native 像素（稳定组件） | 每平台 | 高，nightly |
| L5 | axe-core + 平台 a11y 树抽样 | Web 全量 / Native 抽样 | 中 |

---

## 12. 分阶段落地

### 12.1 P1（v4 之后的第一刀）

目标：把 **PageManifest 数据模型 + 默认页面 + human 表单**跑通，不追求通用渲染器全量。

1. Rust 层新增 `ui` 域（或 `flow/page`）：PageManifest 结构体/校验/默认生成；
   `svcd.page/1` 的 JSON Schema 子集校验；`human.form` → 表单组件树的编译。
2. 控制台运行面板改为**读 PageManifest 快照**的手写渲染（复用现有 DOM），
   验证数据模型/事件映射；不接通用 A2UI 解释器。
3. 渲染器源码先放 `src/assets/console/modules/render/`，随 console manifest 内嵌；
   只支持 P1 profile + 平台 catalog 的 10–15 个组件，先用于预览/测试，不发布。
4. **补表单提交入口**：现有 `flow.approve` 只收 `id + note`；需要
   `POST …/wait/{wait_id}`（或 `flow.wait.submit`）按 `human.form.schema` 复验后写回，
   带 `idempotencyKey`。`run.paused` 事件本身已带 `form`，不需要额外拉取接口。
5. 共享 fixtures：PageManifest → 期望消息；消息 → 期望语义树（Web 先行）。
6. 测试只做 `node:test` + fake DOM + 契约守卫；Playwright/axe 放 P2。
7. 不做的：发布、菜单、主题切换、i18n 多语言、自定义组件、Native、WebView 兜底。

### 12.2 P2（发布 Web）

- 服务端 `/s/{slug}`：session/能力握手、surface 编译、SSE/WS、action 端点；
- Web 渲染器正式资产：从 P1 同一份 `src/assets/console/modules/render/` 源码产出
  `/ui/renderer.<hash>.js|css`，给 `/s/{slug}` 复用；体积预算见 §7.1；
- PageManifest 菜单/主题/i18n/可见性；exports/鉴权/价格占位；
- 表单/表格/时间线/JSON/进度/提示组件；错误/空态/加载态；
- 视觉回归 L1–L3。

### 12.3 P3（Native app）

- 先做 **4–6 周 spike**（见 §7.2）：Slint 主、egui 退、naui/windows-reactor 对照；
  验证许可证、a11y、CJK/RTL/IME、体积、headless 截图；
- 进程形态：**feature-gated 的独立 `svc app` 子命令/二进制**（main 线程跑 toolkit event loop），
  与 daemon 走现有 IPC；不把 GUI 依赖加进默认构建/嵌入式构建（2 MB 门）。桌面 `gui` 门 30 MB；
- Rust 渲染器 adapter：复用 Rust 侧协议/校验/PageManifest 编译，只换 widget 层；
- app 打包：PageManifest + catalog + renderer + 本地 Page Host；离线可用；
- 许可：Slint RF 2.0 桌面可用但需 attribution；edge 出货要商业许可或 GPLv3——**先让法务/产品确认**；
- WebView 仅作为“自定义 HTML/复杂第三方组件”的显式兜底，默认关闭。

### 12.4 P4（自定义菜单/组件、组合）

- 多 catalog 混用 + 第三方 catalog 签名/安装/审核；
- Web 沙箱 iframe 组件；Native 编译期组件；
- 组合编辑器：PageManifest 的 slots/order/size 可视化；
- 依赖健康/替换不涉及 UI。

### 12.5 明确不做

- 不在 IR 里写 UI/页面/组件；
- 不做“Schema 内任意 HTML/CSS/JS”；
- 不在 P1 引 React/Lit/Preact/官方 A2UI SDK；
- 不在 P3 做 OS 原生控件三套绑定（除非 D15 明确要求）；
- 不做第二套 Native UI 代码路径（复用 IR/PageManifest）。

---

## 13. 待拍板决策（D14–D19）

> 这些是设计决策，不是实现计划；拍板后再写 ADR/实现票。

| # | 决策 | 选项 | 建议 | 影响 |
|---|---|---|---|---|
| D14 | 渲染线 wire contract | A2UI v1.0 profile / 自造 | **A2UI v1.0 profile**（§5.6） | 决定渲染器/编译器/测试的协议形状 |
| D15 | FR-15.5“原生控件”的口径 | 字面 OS 控件（naui/windows-reactor/平台绑定）/ 非 WebView 的原生渲染（Slint/egui 自绘）/ 继续 WebView | **建议先拍板 ①/②**：接受“非 WebView” → P3 主路线 Slint（自绘）；坚持字面 OS 控件 → naui 单平台试点，接受三平台三套验收。WebView 只兜底 | 决定 P3 选型、工作量与“原生”的验收定义 |
| D16 | Native toolkit | Slint / egui / naui / windows-reactor / fenestra / iced / Xilem | **Slint 主候选，egui 退路，naui/windows-reactor 并行对照**；iced 因无 AccessKit + futures 依赖出局，Xilem 太实验，Floem/Makepad 无 a11y。P3 spike 4–6 周（M1 节点树 → M2 Slint → M3 a11y → M4 体积/视觉 → M5 naui 对照）；Slint RF 2.0 覆盖桌面/移动/Web 但**排除 embedded**且要 attribution | 决定 P3 依赖与二进制预算 |
| D17 | 自定义组件信任/执行 | Web 沙箱 iframe + Native 编译期 / Wasm / 只允许平台内置 | **P1–P3 只允许平台内置；P4 开签名 catalog；Web iframe 沙箱，Native 编译期绑定，不做运行时代码加载** | 决定 P4 安全模型与审核流程 |
| D18 | P1 是否接通用渲染器 | 先手写面板（推荐）/ 直接上通用 Web 渲染器 | **先手写面板验证 PageManifest，P2 再接通用 Web 渲染器** | 决定 P1 范围与 v4 交付边界 |
| D19 | Web 渲染实现 | Rust→Wasm 单实现（Slint/egui canvas 或 naui-web DOM）/ JS DOM + Rust Native | **已拍板（2026-12-08）：B，JS DOM + Rust Native**；Rust→Wasm 只在“Web 是附属视图”时做对照 spike（§7.3） | 决定 Web 体积/a11y/启动与双端漂移成本 |

### 13.1 决策在调用链上的位置

```mermaid
flowchart LR
  IR["IR + human.form<br/>数据契约"] --> PM["PageManifest<br/>页面/菜单/主题/i18n"]
  PM --> HOST["Page Host<br/>编译/裁剪/降级"]
  RUN["Run journal<br/>seq + Last-Event-ID"] --> HOST
  HOST --> D14{"D14 wire contract"}
  D14 -->|"A2UI v1.0 profile（建议）<br/>语义成熟；实现子集"| MSG["A2UI 消息<br/>surface/data/action"]
  D14 -->|"自造<br/>可控；重写协议/无生态"| OWN["自有协议"]
  MSG --> WEB["Web renderer<br/>P1/P2"]
  MSG --> NAT["Native renderer P3"]
  NAT --> D15{"D15 原生控件口径"}
  D15 -->|"非 WebView（建议）"| SL["Slint 主 / egui 退"]
  D15 -->|"字面 OS 控件"| NAUI["naui / windows-reactor 试点"]
  D15 -->|"WebView"| WV["wry（仅兜底）"]
  WEB --> ACT["action"]
  SL --> ACT
  NAUI --> ACT
  WV --> ACT
  ACT --> HOST
  classDef decision fill:#fff3cd,stroke:#d39e00,stroke-width:2px;
  class D14,D15 decision;
```

> 实线为已确定/建议路径；D14/D15 是当前主决策。D16（Slint/egui 具体后端）在 `SL` 分支内，
> D17（P4 自定义组件）在 `WEB`/`NAT` 的自定义 catalog 分支上，D18（P1 范围）在阶段计划里，
> D19（Web 用 JS 还是 Rust→wasm）在 `WEB` 节点的实现细节里；都不画进这条主链，避免图过载。

---

## 14. 证据表

| 事实 | 结论/用途 | 来源 URL | 日期·版本 |
|---|---|---|---|
| A2UI v1.0 = current，v0.9.1/v0.9 = previous，v0.8 = deprecated | 采用 v1.0，不做 0.9.1 双栈 | https://cdn.jsdelivr.net/gh/a2ui-project/a2ui@main/specification/versions.json | 抓取 2026-12-08 |
| A2UI 仓库 Apache-2.0；官方 renderer：React/Lit/Angular/Flutter/SwiftUI/Compose；官方社区目录抓取时未列 Rust renderer（第三方有 `fenestra-a2ui` 等） | 许可证友好；Rust 渲染器需自建/借第三方 | https://github.com/a2ui-project/a2ui/blob/main/LICENSE；https://a2ui.org/ecosystem/renderers/ | 抓取 2026-12-08 |
| v1.0 消息集：`createSurface`/`updateComponents`/`updateDataModel`/`deleteSurface` + 双向 RPC；每消息 `version` + 恰好一个键 | profile 取 5 条消息 | https://a2ui.org/concepts/messages/ | v1.0，抓取 2026-12-08 |
| `updateDataModel`：RFC 6901 路径 + `value` 必填；`null` 删除；upsert | 幂等增量/重放 | https://a2ui.org/concepts/data-binding/ | v1.0 |
| `@path`/`@call`、`ChildList` 模板、双向输入、`@index` | 绑定实现 | https://a2ui.org/concepts/data-binding/ | v1.0 |
| `@accessibility` = label/description/live/hidden；`@checks` = condition+message | a11y/校验 | https://cdn.jsdelivr.net/gh/a2ui-project/a2ui@main/specification/v1_0/json/common_types.json | v1.0 |
| `createSurface` 删 `theme`，改宿主样式；catalog 有 `protocolVersion`/`allowedParents`/`allowedChildren`；`$ref` 不联网 | 主题/组合约束由平台补 | https://a2ui.org/specification/v1.0-evolution-guide/ | v1.0 |
| 渲染器能力：`{"1.0": {supportedCatalogIds, inlineCatalogs}}` | 握手字段照抄 | https://cdn.jsdelivr.net/gh/a2ui-project/a2ui@main/specification/v1_0/json/renderer_capabilities.json | v1.0 |
| Basic Catalog 有 Text/Image/Icon/Video/AudioPlayer/Row/Column/List/Card/Tabs/Divider/Modal/Button/TextField/CheckBox/ChoicePicker/Slider/DateTimeInput；无 Table/Timeline/Menu | 平台 catalog 扩展 | https://a2ui.org/specification/v1.0-basic-catalog-implementation-guide/ | v1.0 |
| Basic Row/Column 只有 justify/align/weight，无 gap/padding/size | 平台布局组件补 | https://cdn.jsdelivr.net/gh/a2ui-project/a2ui@main/catalogs/basic/v1/catalog.json | v1.0 |
| 媒体 URL 白名单（http/https/data/相对）、`openUrl` 需用户手势、regex 受限方言 | 安全规则 | https://a2ui.org/specification/v1.0-basic-catalog-implementation-guide/ | v1.0 |
| A2UI 官方 SDK 到 2026-12-01 仍为 `(v1_0)` 发 BREAKING CHANGE | 钉快照、按季评估 | https://github.com/a2ui-project/a2ui/releases.atom | 2026-12-01 |
| `@a2ui/web_core@0.17.0` npm 包 11.4 MB / 1,179 文件，入口是未打包 ESM（含 zod 3.25、signals、测试文件），没有 `dist` 预打包 | 无打包器不能直接 vendor；必须自写或引构建链 | https://registry.npmjs.org/@a2ui/web_core/latest；https://unpkg.com/@a2ui/web_core@0.17.0/?meta | 0.17.0 / 2026-12-01 |
| `@a2ui/web_core@0.17.0` +esm 约 462 KB raw / 120 KB gzip；`@a2ui/lit` 约 860 KB raw / 222 KB gzip；`lit` 约 33 KB raw / 7.7 KB gzip | 不塞进 481 KB 控制台 | https://cdn.jsdelivr.net/npm/@a2ui/web_core@0.17.0/+esm（本次用 jsDelivr 合并包实测） | 抓取 2026-12-08 |
| Adaptive Cards：未知类型 MUST 丢弃并继续；card 版本过高 MUST 渲染 `fallbackText`；未知属性 MUST 保留 | 降级规则 | https://cdn.jsdelivr.net/gh/MicrosoftDocs/AdaptiveCards@main/AdaptiveCards/rendering-cards/implement-a-renderer.md | 文档 2021-03-09，抓取 2026-12-08 |
| JSON Forms：core 与 UI 技术解耦；renderer set 可加/替换 | 表单分层 | https://jsonforms.io/docs/architecture/ | 抓取 2026-12-08 |
| DivKit：SDUI，JSON 布局树，Android/iOS/Web，可针对不同 App 版本下发 | 跨版本 SDUI 经验 | https://github.com/divkit/divkit | 抓取 2026-12-08 |
| MCP Apps（SEP-1865 Final）：`ui://` 资源 + 沙箱 iframe + JSON-RPC | WebView 兜底参考 | https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/seps/1865-mcp-apps-interactive-user-interfaces-for-mcp.md | Created 2025-11-21 |
| SSE：EventSource 维护 last event ID，重连自动带 `Last-Event-ID`；仓库 feed 有快照 + 重放，段被 compact 时返回错误而非静默丢 | 增量/重连设计 | https://html.spec.whatwg.org/multipage/server-sent-events.html；`src/flow/feed.rs` | Living Standard / 2026-12-08 |
| 手写 Web 渲染器目标 ≤120 KB minified / ≤35 KB gzip（硬上限 45 KB）；P1 内嵌控制台，P2 抽 `/ui/renderer.<hash>` | 体积/分发预算 | 本次体积实测与推断（见 §7.1/§15） | 2026-12-08 |
| RFC 6901 JSON Pointer：`~0`/`~1`、数组索引禁前导 0、`-` 必然失败 | 绑定实现 | https://www.rfc-editor.org/rfc/rfc6901.txt | 2013-04 |
| DTCG Format Module 2025.10：W3C CG **Final CG Report**（2025-10-28）；`tr.designtokens.org` 版本页另标 **Draft CG Report**（2026-09-08）；都不是 W3C Standard / 不在 Standards Track | 内部 token 格式，只取稳定子集 | https://w3c.github.io/cg-reports/design-tokens/CG-FINAL-format-20251028/；https://tr.designtokens.org/format/ | 2025-10-28 / 2026-09-08 |
| WCAG 2.2 = W3C Recommendation（2023-10-05）；2.5.8 目标 24×24 AA；WCAG 3 仍是草案 | a11y 验收 | https://www.w3.org/TR/WCAG22/；https://www.w3.org/WAI/standards-guidelines/wcag/wcag3-intro/ | 2023-10-05 / 2026-11-16 |
| APG 模式无 timeline | timeline 用 list/feed + `<time>` | https://www.w3.org/WAI/ARIA/apg/patterns/ | 抓取 2026-12-08 |
| ICU MF2 = UTS #35 Part 9，CLDR 49（2026-10-21）stable；浏览器无内建 `Intl.MessageFormat` | 目标消息语法；P1 只做 key+Intl 子集 | https://www.unicode.org/reports/tr35/tr35-messageFormat.html；https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Intl | 2026-10-21 |
| ECMA-402 13th（2026-06）；ICU4X v2.4 | 值格式化基线 | https://ecma-international.org/publications-and-standards/standards/ecma-402/；https://icu4x.unicode.org/ | 2026 |
| AccessKit 已集成 egui/Slint/Bevy/Freya/Xilem，适配 macOS/Unix/Windows；iced/Floem/Makepad 源码无 accesskit | Native a11y 桥；排除无 a11y 候选 | https://accesskit.dev/；各 crate 源码 grep（见分线底稿） | 抓取 2026-12-08 |
| Slint 许可三选一：GPLv3 / Royalty-free 2.0 / Commercial；RF 2.0 只覆盖 Desktop/Mobile/Web Application，**排除 Embedded Systems**，且要求 attribution（AboutSlint 组件或 badge）；embedded $1/device 起或 GPLv3 | edge 形态用 Slint 需商业许可或 GPLv3；PC 闭源可免费但要 credit | https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md；https://slint.dev/pricing | Slint 1.19.1，抓取 2026-12-08 |
| Slint 默认 features 含 `accessibility`（AccessKit，约 40 role）与 `renderer-software`；依赖无 tokio/futures；官方 headless testing backend | P3 主候选依据 | crate `Cargo.toml`；`internal/backends/winit/accesskit.rs`；`i-slint-backend-testing` | 1.19.1 |
| egui 0.38 有 AccessKit/egui_kittest，但源码明确无 bidi/复杂整形（`grid.rs:135`），CJK 要自带字体 | egui 只作退路 | crate 源码/README；https://github.com/emilk/egui/blob/0.38.0/crates/egui_kittest/README.md | 0.38.0 |
| iced 0.14 源码无 accesskit；README 自述 async actions（futures/smol/tokio features） | iced 出局（无 a11y + async 约束） | crate 源码/README | 0.14.0 |
| Xilem 0.5 为 experimental，普通依赖 tokio，MSRV 1.100 > 本机 1.99.1 | 不作生产候选 | crate `Cargo.toml`/README | 0.5.0 |
| naui：单 Rust API 驱动 WinUI 3/AppKit/GTK4/Web DOM 真 OS 控件；MIT/Apache-2.0；首发 2026-08-28，当前 0.20.1（2026-11-25），4 个月 22 版，下载约 1.5k，单一维护者；UI 线程独占、无 headless/快照工具 | 只能进 P3 spike，不作生产承诺 | https://github.com/mokuichi147/naui；https://crates.io/crates/naui | 0.20.1，抓取 2026-12-08 |
| windows-reactor 0.101：Microsoft windows-rs 出品，MIT/Apache，WinUI 3，**preview/API 会变**，仅 Windows，Windows App Runtime 2.6.4 | OS 原生控件对照，不能单独成案 | https://docs.rs/windows-reactor/latest/windows_reactor/ | 0.101.0 / 2026-11-30 |
| fenestra 0.41 / fenestra-a2ui 0.41：MIT/Apache，vello/wgpu+taffy+parley 自绘，A2UI **v0.9** 全 18 组件，`Note` 降级 + `Frame::access_tree()` + golden PNG；0.x、单维护者 | 借参考，不进生产依赖 | https://github.com/richer-richard/fenestra；`fenestra-a2ui` crate | 0.41.0 |
| Slint Web：编译到 wasm 后渲染到 `<canvas>` + WebGL，**不用 DOM/CSS**；**无障碍不可用**；官方明确“不推荐用于通用 Web 应用”，只适合 demo/Web 非主平台/工具 | Rust→wasm 单实现不适合公开发布页面 | https://docs.slint.dev/latest/docs/slint/guide/platforms/web/ | 抓取 2026-12-08 |
| eframe/egui Web：wasm32 + wasm-bindgen，canvas/WebGL；AccessKit 官方 Web 后端缺位，第三方 `egui-web-accesskit` 镜像 AccessKit 树到 DOM | canvas 路线要额外维护 DOM a11y 树 | https://docs.rs/eframe/latest/eframe/；https://github.com/Spodeian/egui-web-accesskit | eframe 0.38.0，抓取 2026-12-08 |
| naui-web：wasm 构建，输出标准 DOM 控件（`<button>`/`<input>`/`<progress>`…）+ Flexbox；不自己绘制控件 | 唯一“Rust→wasm 但真 DOM”的候选；但 naui 0.20/新/first release 2026-08 | https://github.com/mokuichi147/naui；https://crates.io/crates/naui-web | 抓取 2026-12-08 |
| CSP 中 WebAssembly 实例化需要 `'wasm-unsafe-eval'`（或更宽 `'unsafe-eval'`） | wasm 方案要放宽 CSP | https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/CSP | 抓取 2026-12-08 |
| winit event loop 必须在主线程，否则 panic；嵌入式 2MB 门不含 GUI，桌面 `gui` 门 30MB | GUI 只能 feature-gated 独立子命令/二进制 | https://docs.rs/winit/latest/winit/event_loop/struct.EventLoopBuilder.html；`size-report.json`、`docs/testing.md` | 0.30.13 / 2026-12-08 |
| 控制台 481,135 B raw / 114,893 B gzip / 93,176 B brotli；内联 CSS/JS；无任何 CSP | Web 渲染器约束；P1 需处理 CSP 内联 | `src/assets/static/index.html`；`build.rs`；`src/face/console.rs` | 2026-12-08 |
| 仓库无 npm/package.json；CI Node 20；工具全 Node 内建；`check-console` 有 self-test | P1 只做 node:test；Playwright 放 P2 | `tools/check-console.mjs`；`ci/` | 2026-12-08 |
| 插件 UI 是同源 iframe、无 sandbox（`core.js` 只设 src/title/class） | 自定义组件绝不能沿用 | `src/assets/console/modules/base/core.js`；`src/face/plugin_ui.rs` | 2026-12-08 |
| `human.form.schema` 是 JSON object；`run.paused` 事件带 `form: Option<Value>`；`flow.approve` 只收 id+note | P1 有表单数据、缺通用提交入口 | `src/flow/doc.rs`；`src/flow/event.rs`；`src/face/api/orchestrate.rs` | 2026-12-08 |
| 仓库无 `jsonschema`/`schemars` 依赖 | 校验器要自己写子集/预编译 | `Cargo.toml`/`Cargo.lock` | 2026-12-08 |
| 已有 ed25519 包签名（`{alg,keyId,sig}`）与 `signing.pub` | catalog 签名复用 | `src/manage/check/verify/signature.rs`、`src/assets/signing.pub` | 2026-12-08 |
| CSP：`base-uri`/`frame-ancestors`/`object-src`/`require-trusted-types-for` 语义；Trusted Types 支持 Chrome 83 / Firefox 148 / Safari 26 | P1 Report-Only，P2 强制 | https://developer.mozilla.org/en-US/docs/Web/HTTP/Guides/CSP；MDN BCD | 抓取 2026-12-08 |
| iframe 无 `allow-same-origin` → 不透明 origin，拿不到 storage/cookie；opaque origin 下 `event.origin` 为 `"null"` | 自定义组件沙箱/令牌校验 | https://developer.mozilla.org/en-US/docs/Web/HTML/Reference/Elements/iframe；https://developer.mozilla.org/en-US/docs/Web/API/Window/postMessage | 抓取 2026-12-08 |

---

## 15. 未确认项

1. **A2UI v1.0 的发布日期/稳定窗口**：规范只给 `status: current`，没有日期；SDK 仍在发 breaking。
   采用前钉规范 commit，按季度评估；若 P2 前出现 v1.1/Final 声明再评估。
2. **A2UI 可访问性章节的逐条 MUST**：本次只核实 `@accessibility` 四属性与规范存在，
   焦点顺序/对比度/角色映射的强制条款未逐条读；实现前补读。
3. **A2UI MCP/A2A 扩展全文**：只读摘要；不影响 P1，但影响“WebView 兜底/外部 MCP 页面”的设计。
4. **Adaptive Cards 的元素级 fallback 细节**：只核实 renderer 规范的 MUST 级规则；
   具体 `fallback` 属性语义/各平台覆盖未逐条读。
5. **官方 A2UI renderer 的许可证/体积**：`@a2ui/web_core` 等包为 Apache-2.0（仓库级），
   但每个 npm 包的 NOTICE/依赖未逐包核对；体积是 CDN `+esm` 合并包实测，不等于生产 bundle。
6. **Native toolkit 的许可证/体积/a11y 实测**：§7.2 的候选矩阵是许可证/文档/源码层面的初筛；
   Slint/egui/naui 的 CJK/RTL/IME/文本缩放与二进制增量、naui 的打包/GTK4 依赖/a11y 实测，
   都需要 P3 spike 才能定，不能由本文替代。Slint Royalty-free 2.0 的完整条款
   （尤其 Embedded Systems 定义、attribution 方式、§3“不得分发暴露 Slint API 的应用”）
   要在选型票里让法务逐条读原文。iced 已确认无 AccessKit，已出局。
7. **Wasm 组件作为 Native 自定义组件**：P4/P5 选项；Wasmtime 体积、无 async runtime 约束、
   ABI 与签名未评估。
8. **i18n 解析位置的最终选择**：P1 已决定 message key + `Intl` 子集、Page Host 解析；
   若 Native 需要运行时切换语言，或消息需要 select/gender/嵌套，需补“本地消息目录 + `$t` 扩展”
   或按 locale 打包变体，成本待评估。
9. **视觉回归的实际 CI 成本**：Native 每平台像素基线的维护成本未实测；建议先 L1/L2，L4 nightly。
10. **PageManifest 的 JSON Schema 方言**：仓库无 `jsonschema` crate；是自写子集还是引入
    `jsonschema`/`schemars` 依赖，需在 P1 设计票里定。
11. **沙箱 iframe 在 opaque origin 下的 CSP 行为**：组件文档从同源路径加载脚本时，
    `script-src 'self'` 是否匹配不透明 origin，需要浏览器实测；MCP Apps 用双 origin 解决。
    若同源无法既隔离又加载脚本，P4 要么给 daemon 增加第二个 origin（端口/子域），
    要么改成单文件内联 + hash；这是 P4 的前置决策。
12. **Web 渲染器 ≤35 KB gzip 的体积目标**：基于 Lit 7.7 KB 模板层与组件集规模推断，
    尚无原型实测；P1 第一个 spike 要把它打成实测值，并决定是否改硬上限 45 KB。
13. **naui 的生产可用性**：无 a11y 实测、无 headless/快照工具、0.x 高频改 API、单维护者；
    Windows App SDK 在无管理员权限/离线客户机上的部署未验证。windows-reactor 仍为 preview。
14. **Rust→wasm 单实现的体积/启动/输入**：Slint/egui/naui-web 的 wasm 包 gzip/br 大小、
    中端移动设备 TTI、CJK/IME/RTL、内存、主题保真度均未实测；§7.3 的门槛是建议值，
    必须用同一页面原型对比，不能由文档替代。
