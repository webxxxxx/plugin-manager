# Flow 平台产品需求总表（v2）

> 日期：2026-12-07（Asia/Shanghai）。状态：**Draft v2，待拍板 D1–D10 后转 Accepted。**
>
> **本文是需求的单一来源（what）。** 实现口径（how）见：
> [Flow IR v2 与 Runtime](2026-12-07-flow-ir-and-runtime.md)、
> [产品架构](../research/2026-12-07-product-architecture.md)、
> [从 IR 到应用](../research/2026-12-07-ir-to-app-compiler-runtime.md)、
> [平台发现/生成/健康](../research/2026-12-07-platform-discovery-generation-health.md)、
> [支付与余额](../research/2026-12-07-payments-and-balance.md)、
> [通用 UI 框架](../research/2026-12-08-general-ui-framework.md)、
> [ADR-0056](../adr/0056-flow-is-a-workflow-ir.md)。
>
> 冲突时：**需求以本文为准，实现细节以 IR/Runtime 规格为准。**

---

## 0. 范围与术语

### 0.1 范围

本文覆盖产品最终形态的 **15 组功能需求 + 11 条非功能需求**，并明确：

- 第一阶段（P1）做什么、不做什么、留什么扩展位；
- P2–P5 的阶段映射；
- 待拍板的设计决定 D1–D10。

需求域总览：

| 域 | 需求 | 阶段 |
|---|---|---|
| IR 与编辑器 | FR-1 | P1 |
| 执行与 Run | FR-2 | P1 |
| 发布 Service | FR-3 | P2 |
| 发布 App | FR-4 | P3 |
| 组合编辑器 | FR-5 | P4 |
| 平台发现/搜索 | FR-6 | P5（P2 基础目录） |
| LLM 生成服务 | FR-7 | P5 |
| 多租户与 Secret | FR-8 | P5（P1 留字段） |
| 公开访问/付费/余额/抽成 | FR-9 | P5（P1 留字段） |
| 依赖健康与替换 | FR-10 | P4/P5（P2 基础） |
| 质量分析与排序 | FR-11 | P5 |
| 部署形态 | FR-12 | P1/P3/P5 |
| 执行模式 Serverless/Service | FR-13 | P3 |
| 对外能力导出 | FR-14 | P2 |
| 通用 UI 框架 | FR-15 | P1/P3 |

### 0.2 术语

| 术语 | 含义 |
|---|---|
| **IR** | 一份可编译/执行的工作流定义；行为 + 契约，不含宿主细节 |
| **Run** | 一次执行；持久、可订阅、可暂停/恢复 |
| **Page / PageManifest** | Run 的页面投影；布局/组件/数据源，与 IR 分离 |
| **Service** | 发布出去的 IR 版本 + Page + 访问策略 + 价格（可选） |
| **App** | Service 的本地打包形态（PC/edge） |
| **Capability** | 语义能力契约（`id@major` + schema/effect/等价类） |
| **Provider** | 能力的实现（builtin/plugin/HTTP/service/供应商） |
| **Composition** | 多个 IR/Service 的组合（能力 + 页面） |
| **Tenant** | 租户/组织；资源、secret、计费的隔离单位 |

### 0.3 角色

| 角色 | 能做什么 |
|---|---|
| **创建者** | 用编辑器创建 IR、试运行、保存版本 |
| **发布者** | 发布 service/app、定价、上架、看运行/质量/收入 |
| **使用者/调用者** | 搜索、使用公开 service、付费、提交人工输入 |
| **设备运营者** | 在 PC/edge 单机部署，或将节点接入平台 |
| **平台运营** | 审核、目录、质量、风控、结算、争议 |
| **开发者** | 注册能力/provider、写插件/脚本、接入外部系统 |

### 0.4 实现语言与约束

- **核心实现语言：Rust。** runtime、编译器、打包器、平台服务、CLI、桌面壳都用 Rust；
  不引入第二实现语言，C/Go/Python 等不作为主线。C 只允许出现在系统 adapter/驱动
  （TUN/nft/平台调用）这类必须 native 的边界。
- 边缘：`aarch64/armv7-unknown-linux-musl` 交叉编译；`opt-level=z`、LTO、`panic=abort`、
  strip、静态链接；不引入 async runtime 和 GC。
- 插件/provider：P1 只用 Rust 内建 provider；后续可选 **Wasm 组件**作为插件 ABI
  （Wasmtime/WAMR），但 Wasm 是运行形态/接口，不是主线开发语言，也不改变 Rust 主线。
- 平台：Linux（含 musl/ARM 小内存）、macOS、Windows；单二进制 + feature flags 裁剪。
- 不追求“多语言 runtime”；语言无关性放在 IR/契约/插件 ABI 层，不重写 kernel。

---

## 1. 产品定位与目标

### 1.1 定位

> **可发布、可组合、可计费的交互式服务工厂。**

用户用拖拽生成 IR；IR 可以执行、发布成 Web service 或桌面/边缘 app；可以组合多个
IR/Service 做复杂应用；平台提供发现、生成、依赖治理、质量排序、支付与结算。

### 1.2 用户价值

- 不写代码/少写代码，把需求变成可运行、可分享的服务；
- 运行过程可见、可暂停、可人工介入，不是“提交后等结果”；
- 发布后别人能用，免费或付费；
- 单机/PC/小内存设备都能跑，断网也能用；
- 单机可以接入平台，把能力对外提供。

### 1.3 非目标

- 不做 BPMN 全量语义；**不做多机集群编排**：一个 run 只在一个节点上执行，平台只做路由/
  控制面，不跨节点切分一个 run 的步骤（详见 FR-12.9）；
- 不做任意代码表达式；任意代码只能是受控 provider；
- 不做移动端原生 app（Web/桌面优先）；
- 不做通用支付牌照/银行；支付走通道，平台做余额/账本/结算。

### 1.4 成功指标（建议）

- 从创建到首次成功运行的时长；
- 发布 service 数、公开 service 数、付费转化；
- run 成功率、p95 延迟、依赖可用率；
- 生成服务的采纳率/审核通过率；
- 单机/edge 部署占比、离线可用率。

---

## 2. 产品最终形态

```
作者层    编辑器 / IR / 版本
运行时    Run / 事件流 / 人工输入 / 页面投影
发布层    Service（Web）/ App（PC/edge）
组合层    多 IR/Service + PageManifest
平台层    搜索/生成/健康/替换/质量/租户/secret/支付/结算
部署形态  server / pc / edge × standalone / federated / hosted
```

核心原则：

1. **IR 只描述行为与契约**；provider、页面、租户、价格都不进 IR。
2. **Run 是资源，Page 是投影**；不做同步执行。
3. **单机是默认底座**；平台是可选控制面。
4. **发布 = 不可变版本 + 页面 + 访问策略 + 价格**。
5. **组合在 app/page 层**，不在 IR 层合并。
6. **依赖替换换 provider，不换服务行为**。

---

## 3. 功能需求

优先级：P1（第一阶段）/ P2 / P3 / P4 / P5。  
“留位”表示 P1 不做，但数据/接口/字段现在就要有。

### FR-1 IR 与编辑器（P1）

| ID | 需求 | 验收 |
|---|---|---|
| FR-1.1 | 控制台可视化拖拽节点、连线、配置表单，生成合法 IR | 拖拽即可保存/加载；非法图有定位错误 |
| FR-1.2 | 支持 task / value / region / subflow / recursion / human / wait；边条件与 join | 线性、分支、汇合、map、人工暂停可表达 |
| FR-1.3 | IR 用能力需求（`uses`）而不是具体 provider；绑定在 service/app 清单 | 同一 IR 可换 provider；IR 中无 service id |
| FR-1.4 | 保存草稿、生成不可变版本、校验、导入/导出 | 版本不可变；run 绑定版本 |
| FR-1.5 | 编辑器内试运行，展示校验/运行错误 | 一键运行；错误可定位到节点 |
| FR-1.6 | 页面/视图与 IR 分离；默认页面由 contract 生成 | 不写页面也能跑；PageManifest 可替换 |
| FR-1.7 | 单机/离线可编辑（本地存储，不依赖平台） | 断网可创建/保存/运行 |

### FR-2 执行与 Run（P1）

| ID | 需求 | 验收 |
|---|---|---|
| FR-2.1 | Run 异步、持久；返回 `run_id`，不阻塞等待终态 | 启动即返回；刷新/重启可查 |
| FR-2.2 | 事件流（SSE）支持快照 + `Last-Event-ID` 重放 | 刷新页面不丢进度 |
| FR-2.3 | 不需要人工的节点自动执行；结果事件逐个到页面 | 页面渐进出现结果块 |
| FR-2.4 | `human` 节点暂停 run，显示表单；提交后继续；幂等/超时 | 暂停/提交/继续；重复提交不重复执行 |
| FR-2.5 | 取消、失败、恢复；journal 权威 | 取消即时；崩溃后恢复 |
| FR-2.6 | 每次 run 带 tenant/owner/version/bindings/secret 上下文 | 记录可审计；不串租户 |
| FR-2.7 | 无 UI 时可通过 API/CLI 提交人工输入 | edge/headless 可用 |
| FR-2.8 | **Pod/进程重启后继续**：run 状态外置；新 pod 租约 claim；fencing 防双写；in-flight 按幂等策略恢复 | `kill -9` 后新 pod 继续；非幂等 in-flight 进 `paused(interrupted)` 不静默重跑 |
| FR-2.9 | 恢复粒度：server/hosted 可换 pod；edge/standalone 只承诺同机重启；federated 换节点要求状态/provider 可迁移 | 各 profile 验收矩阵 |

### FR-3 发布为 Service（P2）

| ID | 需求 | 验收 |
|---|---|---|
| FR-3.1 | 一键发布不可变版本；可回滚 | 发布后 run 绑定该版本 |
| FR-3.2 | 生成 Web 页面，公开/不公开/私有；有 URL | `/s/{slug}` 可访问 |
| FR-3.3 | 页面按数据类型渲染：表单/文本/表格/图片/JSON；结果渐进出现 | 不同类型有默认渲染器 |
| FR-3.4 | 人工节点在页面显示表单；提交继续 | 与 FR-2.4 一致 |
| FR-3.5 | 同一 service 可被 API/MCP 调用（无页面） | 页面/API 同一套权限/计费 |
| FR-3.6 | 页面可刷新、换设备、重新订阅 run | 不丢 run |
| FR-3.7 | Service 清单含 category/visibility/price/quality 元数据 | 可被目录/搜索消费 |

### FR-4 发布为 App（P3）

| ID | 需求 | 验收 |
|---|---|---|
| FR-4.1 | 同一 IR/Page 打包为桌面 app（webview 壳） | 交互与 Web 一致 |
| FR-4.2 | 本地 runtime；可离线；可选接平台 | 断网可用；接入后对外提供 |
| FR-4.3 | PC/edge 安装包、签名、更新/回滚 | 安装/升级可用 |
| FR-4.4 | App 与 Service 共享 IR/Page，不维护第二套 UI | 同一页面两端一致 |

### FR-5 组合编辑器（P4）

| ID | 需求 | 验收 |
|---|---|---|
| FR-5.1 | Web 端选择多个 IR/Service 组合成一个服务 | 可选自己/公开/已购 |
| FR-5.2 | 把子服务的输入/输出映射到页面 block、slot、顺序、大小 | 可视化布局 |
| FR-5.3 | 为输入/输出定制显示组件（含自定义组件） | 组件注册/预览 |
| FR-5.4 | 组合依赖、版本 lock、权限/计费边界 | 依赖可追溯 |
| FR-5.5 | 组合服务可试运行、发布 | 预览用真实 run 事件 |
| FR-5.6 | 组合不合并 IR；子服务保持独立版本/权限/计费 | 子服务可独立升级 |

### FR-6 平台发现（P5；P2 仅基础目录）

| ID | 需求 | 验收 |
|---|---|---|
| FR-6.1 | 首页搜索框：自然语言需求匹配服务 | 输入需求返回相关服务 |
| FR-6.2 | 匹配考虑能力/schema/场景，不只关键词 | 能力不匹配的不推荐 |
| FR-6.3 | **免费优先**：免费候选更高 tier；同 tier 按质量/稳定/使用量 | 免费优先可切换 |
| FR-6.4 | 分类/标签浏览 | 一级分类 + 标签 |
| FR-6.5 | 结果卡片含价格、质量、依赖健康、示例 | 可判断是否可用 |
| FR-6.6 | 无完全匹配时给最近服务 + “生成服务”入口 | 不硬凑 |
| FR-6.7 | 支持只看免费/价格/评分排序 | 过滤/排序可用 |
| FR-6.8 | 反作弊/滥用/质量门槛 | 刷量不上升 |

### FR-7 LLM 生成服务（P5）

| ID | 需求 | 验收 |
|---|---|---|
| FR-7.1 | 用需求 + skills + 服务创建工具生成 IR/Page | 生成可运行草稿 |
| FR-7.2 | 只用已注册能力与允许 provider；不虚构能力 | 未注册能力被拒 |
| FR-7.3 | 生成后校验、沙箱 dry-run、质量门 | 不通过不进目录 |
| FR-7.4 | 按策略发布 draft/private/official；带 provenance | 默认 draft |
| FR-7.5 | 用户可编辑/重试；失败回退到最近服务/需求收集 | 不空白 |
| FR-7.6 | 安全/成本/提示注入防护；限流 | 滥用可控 |

### FR-8 多租户与 Secret（P5；P1 留字段）

| ID | 需求 | 验收 |
|---|---|---|
| FR-8.1 | Tenant/User/Role；资源按 tenant 隔离 | 跨租户不可见 |
| FR-8.2 | Secret 管理：声明/引用/轮换/脱敏；不进 IR/日志/页面 | 泄露检查 |
| FR-8.3 | 配额/限流/匿名上限 | 超限拒绝 |
| FR-8.4 | 审计：发布/运行/替换/支付 | 可追溯 |
| FR-8.5 | 公开 service 归属发布者 tenant；调用者/发布者分离 | 计费/数据归属清晰 |

### FR-9 公开访问、付费、余额、抽成（P5；P1 留字段）

| ID | 需求 | 验收 |
|---|---|---|
| FR-9.1 | 可见性 private/unlisted/public；访问策略 | 公开可发现 |
| FR-9.2 | 免费/按次/按用量/订阅/一次性 | 价格可配置 |
| FR-9.3 | 付费 run：quote → hold → run → capture → settle；失败退款 | 不超扣/不重复扣 |
| FR-9.4 | 余额/账本：available/held/payable/revenue；充值/交易记录 | 余额可重算 |
| FR-9.5 | 支付通道/webhook/对账 | 回调幂等 |
| FR-9.6 | 平台抽成/发布者结算/提现/发票 | 分成可查 |
| FR-9.7 | 匿名/免费滥用控制 | 限流/配额 |
| FR-9.8 | 公开 service 能力可被 API/MCP 使用并计费 | 页面/API 一致 |

### FR-10 依赖健康与自动替换（P4/P5；P2 基础健康）

| ID | 需求 | 验收 |
|---|---|---|
| FR-10.1 | 发布时记录能力→provider→供应商映射 | 可查依赖图 |
| FR-10.2 | 主动探针/心跳/真实用量/抽样合成 run；状态 healthy/degraded/down | 状态可展示/告警 |
| FR-10.3 | 依赖图传播：provider down 影响哪些 service | 影响面可查 |
| FR-10.4 | fallback 策略 strict/equivalent/best_effort | 默认 equivalent |
| FR-10.5 | 替换只在 run 开始前；在飞 run 不换；记录实际 provider | 可复现/可审计 |
| FR-10.6 | 免费不能静默换付费；需权益/价格检查 | 不静默扣费 |
| FR-10.7 | 无候选 → service degraded/offline，明确提示 | 不返回假结果 |
| FR-10.8 | 替换通知发布者/审计/可人工锁定 | 可运营 |

### FR-11 质量分析与排序（P5）

| ID | 需求 | 验收 |
|---|---|---|
| FR-11.1 | 指标：成功率/错误/超时/在线率/p95/使用量/评分/投诉/依赖健康 | 可采集 |
| FR-11.2 | 质量分：窗口/衰减/贝叶斯平滑；用于搜索/推荐/门槛 | 分数可解释 |
| FR-11.3 | 反刷：异常用量/评分/关联账号 | 刷量无效 |
| FR-11.4 | 发布/official/生成的质量门 | 低质不推荐 |

### FR-12 部署形态（P1 部分；P3/P5 完整）

| ID | 需求 | 验收 |
|---|---|---|
| FR-12.1 | server 部署：Web + API + SSE | 可服务多用户 |
| FR-12.2 | PC 部署：桌面/webview + 本地 runtime | 离线可用 |
| FR-12.3 | 小内存/edge：无 webview、CLI/API、严格预算 | 1.5–2 MiB 级可裁剪 |
| FR-12.4 | 单机 standalone：本地身份/存储/secret/UI；断网可用 | 无平台依赖 |
| FR-12.5 | federated：节点出站接平台，平台代理对外服务 | 不需公网 IP |
| FR-12.6 | 同一 IR 跨 profile；编译期检查 requirements | 不支持则拒绝 |
| FR-12.7 | 离线：本地 run 继续；平台标 offline；重连补报有界 | 不阻塞本地 |
| FR-12.8 | 资源预算：节点/调用/loop/并行/journal/cache/递归按 profile 夹取 | 超限失败 |
| FR-12.9 | **边界**：federated 是「单机独立执行 + 平台路由」，**不是集群编排**；一个 run 只在一个节点上执行，无共享 journal/共识/跨节点步骤调度 | 架构评审 + 断网/节点下线演练 |

> **不是集群编排**：多台机器存在，但每台是独立执行域；平台不把一次 run 的步骤拆到多台机器，
> 也不做跨节点共享状态/共识/迁移。服务之间可以跨节点调用（组合），但每个子 run 仍在单个节点内
> 完整执行。详见 [IR/Runtime §23.5](../specs/2026-12-07-flow-ir-and-runtime.md)。

### FR-13 执行模式：Serverless / 常驻 Service（P2 留位；P3 serverless）

| ID | 需求 | 验收 |
|---|---|---|
| FR-13.1 | 发布 service/app 时可选 `execution: serverless / service` | 同一 IR 可两种形态发布 |
| FR-13.2 | serverless：平台代理收到请求 → 起/复用 worker → 跑 run → 终态且空闲后释放；状态外置 | 访问即起、空闲释放 |
| FR-13.3 | serverless 人工等待：worker 可释放，提交时唤起新 worker 继续 | wait 状态在外部；提交可续 |
| FR-13.4 | serverless 冷启动/并发/超时/内存/队列有上限；超限排队/拒绝 | 压测/冷启动指标 |
| FR-13.5 | service：常驻 warm；适合持续触发/高 QPS/长连接/长 run | 触发/长 run 可用 |
| FR-13.6 | serverless 要求外置状态、无本地持久依赖；不满足的 IR 拒绝该模式 | 编译期检查 |
| FR-13.7 | 计费/配额支持按调用/用量与常驻两种模型 | 与 FR-9 对齐 |

### FR-14 对外暴露能力（P2）

| ID | 需求 | 验收 |
|---|---|---|
| FR-14.1 | 执行包显式声明对外暴露的能力/页面；默认不暴露 | 未导出不可路由 |
| FR-14.2 | 每个 export 可单独设公开/私有、认证、价格、限流、版本 | 页面/API 一致 |
| FR-14.3 | 内部能力只能在 service 内 `uses`，外部 API/MCP/页面不可见 | 越权不可见 |
| FR-14.4 | app 也可导出能力（本地 IPC/其他 app） | 规则一致 |

### FR-15 通用 UI 框架（Web / Native）（P1 最小 Web；P3 Native）

| ID | 需求 | 验收 |
|---|---|---|
| FR-15.1 | 一套声明式 UI Schema，支持页面/布局/表单/表格/图片/文本/时间线/菜单/按钮/动作 | 同一 Schema 双端渲染 |
| FR-15.2 | 人工节点表单由 UI Schema 定义布局/组件/校验；IR 只给 `human.form` 数据 schema | 表单可换 UI 不改 IR |
| FR-15.3 | 自定义菜单/功能入口，可按角色/权益/feature 显隐 | 菜单可配置 |
| FR-15.4 | 自定义组件：注册/签名/props schema；Schema 内不写 HTML/JS | 自定义组件可用且安全 |
| FR-15.5 | Web 渲染器（P1）；Native 渲染器（P3，app 用原生控件，不用 WebView）；WebView 仅兜底 | app 使用 native 渲染 |
| FR-15.6 | 主题 tokens/i18n/可访问性；Web/Native 视觉回归 | 双端一致 |
| FR-15.7 | UI Schema 版本化；旧 app 与渲染器能力协商 | 升级不白屏 |

> 执行模式/导出/UI 框架属于**发布清单**，不进 IR。详见
> [执行模式与通用 UI 框架](../research/2026-12-07-execution-modes-and-ui-framework.md)（草案）与
> [通用 UI 框架：PageManifest、A2UI profile 与双端渲染器](../research/2026-12-08-general-ui-framework.md)
> （2026-12-08 调研；D19 已拍板：Web 用 JS DOM + Native 用 Rust）。

---

## 4. 非功能需求

| ID | 需求 | 验收 |
|---|---|---|
| NFR-1 | **单机可用**：断网/无账号/无支付也能编辑+执行+看页面 | 断网 E2E |
| NFR-2 | **小内存**：所有队列/缓存/journal 有界；feature flags 裁剪 | edge 预算内 |
| NFR-3 | **可移植**：同一 IR 多 profile；provider 可替换 | 编译期 profile 检查 |
| NFR-4 | **安全**：secret 脱敏、权限最小化、脚本沙箱、签名 | 审计/渗透 |
| NFR-5 | **隔离**：tenant、子 app、UI iframe/WebView | 跨租户/跨 app 不可见 |
| NFR-6 | **可观测**：run 事件、指标、日志、审计 | 可排障 |
| NFR-7 | **背压**：超时/并发/队列/预算；不无限堆积 | 压测 |
| NFR-8 | **兼容**：导入 n8n/Dify/GHA 核心子集；未知构造降级报告 | 金样例 |
| NFR-9 | **合规**：PCI、KYC、税务、数据驻留 | 支付/提现审查 |
| NFR-10 | **可运维**：升级/回滚/备份/迁移；在飞 run 不漂移 | 升级演练 |
| NFR-11 | **崩溃恢复**：hosted/server 的 run 状态外置；pod 重启可继续；租约/fencing；at-least-once + 幂等 | kill pod / split-brain / 非幂等暂停 演练 |

---

## 5. 关键流程

### 5.1 编辑 → 执行

```
拖拽 → IR（校验）→ 保存版本 → 启动 run → 事件流 → 运行面板
```

### 5.2 发布 → Web → 人工输入

```
发布版本 → Service URL → 用户打开页面 → 自动节点跑 → 结果块
→ human 节点暂停 → 表单 → 提交 → 继续 → 终态
```

### 5.3 无匹配 → 生成 → 审核 → 发布

```
需求 → 搜索无匹配 → 生成器 → IR/Page → 校验/沙箱 → draft
→ 用户确认/质量门 → private/official
```

### 5.4 依赖下线 → 替换

```
provider down → 标记 dependents → 选等价健康 provider
→ run 开始前绑定 → 审计/通知 → 无候选则 degraded/offline
```

### 5.5 付费 run

```
quote → order → hold → run → meter → capture → settle → release/refund
```

### 5.6 单机 → 接平台

```
本地单机跑 → 启用 outbound agent → register/publish
→ 平台目录/URL → 调用代理回节点 → 本地执行 → 事件/结果回平台
```

---

## 6. 核心对象

| 对象 | 关键字段 |
|---|---|
| IR | ir, id, version, contract, interface, graph, requirements |
| IRVersion | ir_id, version, hash, doc, immutable |
| Run | id, tenant, owner, ir_version, status, input/output, origin, resolved_bindings |
| RunEvent | run_id, seq, type, payload, at |
| Wait | id, run_id, node_id, form, status, deadline, submission |
| PageManifest | ir/service, layout, blocks, slots, view kinds |
| Service | id, tenant, ir_version, page, visibility, price, category |
| Capability | id@major, schema, effect, class, equiv |
| Provider | id, capability, supplier, endpoint, price, health |
| Binding | scope, requirement, provider, fallback, version |
| Tenant/Secret | tenant, user, role; secret name/provider_ref |
| Price/Order/Ledger | price, order, hold, transaction, entry |
| Quality/Health | metrics, score, status, windows |

---

## 7. 阶段与范围

| 阶段 | 做什么 | 不做什么 | 留位 |
|---|---|---|---|
| **P1** | 编辑器 + IR + 版本 + Run/事件流 + Page 面板 + human 最小 + 内置 provider + **pc/edge standalone** | 发布/公网/付费/多租户/组合/搜索/生成/联邦 | tenant/owner、usage、secret、capability/provider、fallback、ui_schema/page_manifest、mode、execution/exports |
| **P2** | 发布 Service + Web 页面 + 访问策略 + 基础目录 + 基础健康；**execution=service、exports、Web UI Schema** | 付费/余额/搜索排序/生成/组合/serverless | price/visibility/category、health |
| **P3** | App（PC/edge）+ 安装包 + 本地 runtime；**serverless worker + Native UI 渲染** | 组合/平台计费 | provider 健康上报 |
| **P4** | 组合编辑器 + 页面自定义 + fallback；**自定义菜单/组件** | 搜索/生成/支付 | 依赖图/等价/质量事件 |
| **P5** | 搜索/分类/生成/多租户/secret/支付/余额/抽成/质量/联邦 | — | — |


### P1 验收清单

1. 拖拽生成 IR，保存/加载/校验；
2. 生成不可变版本，run 绑定版本；
3. 线性/分支/汇合/map 执行；取消/恢复；
4. 事件流 SSE；刷新恢复；
5. 运行面板按结果渐进显示；默认 PageManifest；
6. `human` 暂停/表单/提交/继续（最小）；
7. `pc + standalone` 与 `edge + standalone` 编译/运行；断网可用；
8. edge 预算夹取；feature flags；
9. tenant/owner 字段；secret 引用；usage 记录。

**P1 不合格判据**：只能“点执行 → 等最终 JSON”；页面写死在代码；IR 里写具体 provider；
run 不持久；没有事件流；edge 另写一套 runtime。

---

## 8. 决策状态（D1–D10 待拍板；D11–D13 已接受）

> 2026-12-07：D11（execution 发布清单）、D12（exports 白名单）、D13（UI Schema 双渲染）
> 已接受；D1–D10 仍待拍板。

| # | 决定 | 建议 |
|---|---|---|
| D1 | IR `uses` + bindings 替换 `target` | 是 |
| D2 | Run 异步/持久/事件流，页面投影 | 是 |
| D3 | `human` 一等节点 + `paused(wait_input)` | 是 |
| D4 | PageManifest 与 IR 分离 | 是 |
| D5 | IR 版本不可变，run 绑定 | 是 |
| D6 | tenant/owner/secret 作为 run 上下文 | 是 |
| D7 | profile（edge/pc/server）× mode（standalone/federated/hosted） | 是 |
| D8 | 平台可选控制面，节点出站接入 | 是 |
| D9 | IR `requirements` 编译期检查 | 是 |
| D10 | binding `fallback` + run 开始前解析 + 在飞不换 + 免费不静默换付费 | 是 |
| D11 | `execution`（serverless/service）是发布清单选项，不进 IR | 是 |
| D12 | 对外能力/页面用显式 `exports` 白名单；默认不暴露 | 是 |
| D13 | UI Schema 与 IR 分离；Web + Native 双渲染；IR 只留 `human.form` 数据 schema | 是 |

其他开放问题：

- 搜索排序权重与“免费优先”的具体 tier 规则；
- 生成服务 official 的审核/策略；
- fallback `best_effort` 是否开放给普通发布者；
- 支付通道/币种/税务地区；
- edge 支持矩阵（架构/内核/WebView/包格式）；
- Page 渲染器的最小集合与自定义组件协议；
- 原生 UI 是否值得（webview 是否足够）。

---

## 9. 与现有文档的关系

| 文档 | 作用 |
|---|---|
| 本文 | 需求单一来源（what） |
| [Flow IR v2 与 Runtime](2026-12-07-flow-ir-and-runtime.md) | IR/runtime 实现口径（how） |
| [产品架构](../research/2026-12-07-product-architecture.md) | 五层产品架构与阶段 |
| [从 IR 到应用](../research/2026-12-07-ir-to-app-compiler-runtime.md) | 编译器/打包器/分发器 |
| [平台发现/生成/健康](../research/2026-12-07-platform-discovery-generation-health.md) | 搜索/生成/健康/替换/质量 |
| [支付与余额](../research/2026-12-07-payments-and-balance.md) | 支付/账本/结算/抽成 |
| [通用 UI 框架](../research/2026-12-08-general-ui-framework.md) | FR-15 的协议、PageManifest、Web/Native 渲染器与版本协商调研（D19 已拍板） |
| [ADR-0056](../adr/0056-flow-is-a-workflow-ir.md) | flow 是通用工作流 IR |

---

## 10. 变更记录

- 2026-12-07：首版。汇总编辑器/执行、发布 Service/App、组合、搜索、LLM 生成、
  依赖健康/替换、质量排序、多租户/secret、支付/余额、server/PC/edge/standalone/federated；
  给出 P1 验收与 D1–D10。
- 2026-12-07：补 FR-13 执行模式（serverless/service）、FR-14 对外能力导出、
  FR-15 通用 UI 框架（Web/Native）；新增 D11–D13 与 P2/P3 范围。
- 2026-12-07：v2 整合。明确 **核心实现语言 Rust**（不引入第二实现语言；Wasm 仅作为
  可选插件 ABI）；移除与产品需求无关的实现讨论；P1 验收只保留产品行为。
- 2026-12-08：FR-15 实现调研完成，见
  [通用 UI 框架](../research/2026-12-08-general-ui-framework.md)；D19 拍板
  “Web 用 JS DOM、Native 用 Rust”，Rust→Wasm 单实现仅保留附属视图 spike。需求本身未变。
