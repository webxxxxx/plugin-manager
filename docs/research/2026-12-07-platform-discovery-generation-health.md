# 平台发现、生成、依赖健康与自动替换

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 关联：[产品最终形态与架构](2026-12-07-product-architecture.md)、
> [从 IR 到应用](2026-12-07-ir-to-app-compiler-runtime.md)、
> [支付与余额](2026-12-07-payments-and-balance.md)、
> [Flow IR v2 与 Runtime](../specs/2026-12-07-flow-ir-and-runtime.md)。
>
> 本文补平台层的四件事：**搜索/分类发现、LLM 生成服务、外部依赖健康检查、依赖下线后的自动替换**；
> 以及它们共同依赖的**能力/供应商映射与质量分析**。

---

## 0. 摘要

### 0.1 平台的角色

平台不是“服务列表”，而是：

> **需求 → 匹配服务 → 没有就生成 → 运行 → 依赖健康 → 失效替换 → 质量排序。**

四层能力：

| 层 | 作用 | 关键对象 |
|---|---|---|
| **发现** | 搜索、分类、意图匹配、排序 | Service、Category、Quality |
| **生成** | LLM + skills + 创建工具，生成缺失的服务 | GenerationJob、Draft |
| **依赖治理** | 能力→供应商映射、健康检查、替换 | Capability、Provider、Health |
| **质量** | 成功率/稳定性/延迟/使用量/评分 | Metric、Score、Rank |

### 0.2 第一性原理

- 用户要的不是“工具”，是**需求被满足**；搜索单位应该是 **capability + 场景**，不是关键词。
- 服务不是黑盒：它 `requires` 能力；能力由 **provider/供应商** 实现；依赖下线时替换的是
  **provider**，不是改服务行为。
- 自动替换的前提是 **能力契约等价**（schema/effect/幂等/stream），不是“名字差不多”。
- 质量不是评分，是**证据**：成功率、延迟、在线率、使用量、投诉；需要窗口、平滑、防刷。
- 生成服务必须走**同一套 IR/校验/沙箱/评审**，不能是“LLM 直接发布”。

---

## 1. 能力 / 供应商 / 服务

### 1.1 能力契约

```json
{
  "id": "image.generate@1",
  "class": "image-generation",
  "summary": "根据文本生成图片",
  "input": {"type": "object", "properties": {"prompt": {"type": "string"}}},
  "output": {"type": "object", "properties": {"url": {"type": "string"}}},
  "effect": "write",
  "idempotent": false,
  "stream": false,
  "equiv": ["image.generate.v1", "text2image@1"]
}
```

- `id@major` 是需求；`class` 是语义类；`equiv` 是等价标签。
- 等价替换要求：input/output schema 兼容、effect 相同、幂等/stream 不降级。
- 能力契约是**注册表**，不是 IR 里的字符串。

### 1.2 Provider（供应商）

```json
{
  "id": "provider:acme-image",
  "capability": "image.generate@1",
  "kind": "http|plugin|builtin|service",
  "supplier": "acme",
  "endpoint": "https://...",
  "price": {"model": "per_call", "amount_minor": 20},
  "health": {"probe": "capability", "interval_secs": 60},
  "quality": {"success_rate": 0.998, "p95_ms": 1200, "uptime": 0.999}
}
```

- Provider 是实现的**实例**；一个能力可以有多个 provider。
- 供应商可以是平台内置、插件、外部服务、另一个已发布 service。
- 发布 service 时，`bindings` 绑定 requirement → provider；平台记录映射。

### 1.3 Service

```json
{
  "id": "poster-maker",
  "title": "海报生成",
  "category": "design",
  "tags": ["海报", "图片"],
  "requires": ["image.generate@1", "http.post@1"],
  "bindings": {
    "image.generate@1": {"provider": "provider:acme-image", "fallback": "equivalent"}
  },
  "quality": {"score": 0.87, "runs": 12000}
}
```

- Service 的 `uses` 是能力需求；bindings 是当前供应商。
- `fallback` 决定依赖失效时能不能替换：`strict` / `equivalent` / `best_effort`。
- 发布记录：能力→供应商映射、版本、价格、健康、质量。

---

## 2. 搜索与发现

### 2.1 首页搜索

输入：自然语言需求、可选的输入/输出示例、分类、预算、是否只看免费。

流程：

```
query → 意图/约束抽取（可选 LLM）
      → 候选召回（BM25 + 向量 + 分类 + 能力标签）
      → 硬过滤（可见性/权限/价格/健康/schema 兼容）
      → 排序（免费优先 + 质量 + 稳定 + 使用量 + 相关度）
      → 结果卡片（能力、价格、质量、依赖状态、示例）
```

### 2.2 排序策略

先定“硬过滤”，再算分：

| 过滤 | 规则 |
|---|---|
| 可见性/权限 | private/unlisted 不出现；public 才进目录 |
| 能力匹配 | `requires` 覆盖用户需求；schema 兼容 |
| 价格 | 用户选了“只看免费”则只留 free |
| 健康 | `down` 不推荐；`degraded` 降权并标注 |
| 依赖 | 关键依赖 down 的服务降权/隐藏 |

排序分（可配置）：

```
score = w_rel * relevance
      + w_quality * quality
      + w_stable * stability
      + w_pop * popularity
      + w_free * free_boost
      + w_fresh * freshness
      - penalties
```

- **免费优先**：不是“只显示免费”，而是免费候选进入更高 tier；同 tier 内按质量/稳定/使用量。
- 付费服务仍然可见，标注价格；用户可切换“免费优先/质量优先/最便宜”。
- 质量分见 §6；`free_boost` 是策略参数，不是硬编码。

### 2.3 分类

- 一级分类（办公/设计/数据/运维/生活/开发…）+ 标签 + 能力标签。
- 分类页：热门、最新、免费、评分；同一套排序策略。
- 分类是**策展**，能力是**机器匹配**；两者都要。

### 2.4 无匹配

- 返回“最接近的 N 个 + 缺少的能力/约束”。
- 提供“生成一个服务”的入口（§3）。
- 记录未满足需求（脱敏），作为生成/运营的信号。

---

## 3. LLM 生成服务

### 3.1 目标

用户描述需求；平台用 **skills + 服务创建工具 + 能力注册表** 快速生成一个可运行的服务；
按策略决定：草稿 / 私有 / 正式发布。

### 3.2 流水线

```
需求 → 意图/约束 → 召回相似服务/能力
     → LLM 规划（需要哪些能力、页面、输入输出）
     → 调用服务创建工具生成 IR + PageManifest + bindings
     → 校验（schema/能力/权限/预算/profile）
     → 沙箱 dry-run（样例输入，收事件/错误）
     → 质量门（自动 + 人工）
     → 发布为 draft / private / official
```

约束：

- 只允许**已注册能力**与**允许的 provider**；不能凭空发明能力。
- 生成的脚本/代码必须走 sandbox + 权限清单；默认不允许任意代码。
- 生成物带 provenance：`generated_by`、model、prompt hash、时间、审核状态。
- 生成失败/无匹配：给最近服务 + 需求收集，不硬造。

### 3.3 发布策略

| 状态 | 条件 |
|---|---|
| `draft` | 生成完成、校验通过；仅创建者可见 |
| `private` | 用户确认、样例跑通 |
| `official` | 质量门 + 人工/策略审核；进目录/搜索 |

- “是否正式发布”是平台策略 + 用户选择；默认 draft。
- 生成服务与手工服务走同一套 IR/运行时/页面/计费；不特殊化。

### 3.4 风险

- 幻觉能力、错误 schema、低质量页面；靠注册表/校验/dry-run 挡。
- 安全：脚本/网络/secret 权限；沙箱；审核。
- 成本：LLM 调用/沙箱运行；限流/配额。
- 版权/合规：生成内容与第三方 API 条款。
- 提示注入：用户描述/服务描述不可信；生成器不执行其中的指令。

---

## 4. 外部依赖与健康检查

### 4.1 依赖图

```
Service ──requires──► Capability ──provided_by──► Provider ──supplier──► 外部系统
```

- Service 发布时记录：能力需求、绑定、provider 版本、供应商、价格。
- Provider 可以依赖另一个 Provider/服务（外部 API、插件、另一个 service）。
- 依赖图用于健康传播、替换候选、影响分析。

### 4.2 健康检查

| 类型 | 说明 |
|---|---|
| **主动探针** | HTTP/TCP/能力级 probe；按 provider 配置 |
| **心跳** | 节点/供应商上报 |
| **真实用量** | 最近窗口的成功率/延迟/超时 |
| **合成 run** | 平台用样例输入跑一次（成本高，抽样） |

状态：`healthy` / `degraded` / `down` / `unknown`；带窗口、连续失败阈值、熔断。

- 聚合到 service：关键依赖 down → service degraded/down。
- 健康事件进审计与页面状态；搜索结果标注。
- 外部依赖下线/限流/证书过期/版本不兼容都要能识别。

### 4.3 依赖版本

- Provider 版本、能力 major、service 绑定版本都要记录。
- 升级 provider 先做契约兼容检查；不兼容 → 不能自动替换。
- 旧版本下线要提前通知；给迁移窗口。

---

## 5. 替换：依赖下线后自动换同功能服务

### 5.1 前提

自动替换不是“随便找一个”，必须满足：

1. 能力契约等价：id/class/equiv + schema/effect/幂等/stream 兼容；
2. 健康：候选 `healthy`；
3. 权限/价格：调用者/发布者有权益；免费服务不能静默换付费；
4. 数据/合规：数据驻留、供应商条款允许；
5. 版本：候选能力 major 兼容。

### 5.2 策略

Service 的 binding 带 `fallback`：

| 策略 | 行为 |
|---|---|
| `strict` | 不替换；依赖 down → service degraded/fail |
| `equivalent` | 只换同能力契约的 provider（默认） |
| `best_effort` | 允许同 class/equiv 的近似能力；必须标注/通知 |

- 默认 `equivalent`；关键/合规服务用 `strict`。
- 替换发生在 **run 开始前**；在飞 run 绑定不变（确定性）。
- 记录 `resolved_by: fallback`、旧/新 provider、原因；通知发布者；进审计。
- 免费→付费：必须重新检查 entitlement/价格；不能静默扣费。
- 无候选：service 标 degraded/offline；页面明确提示；不返回“看似正常”的结果。

### 5.3 替换流程

```
依赖 down → 标记 provider/dependents
→ 为新 run 解析候选（同契约、健康、权限、价格）
→ 选择（质量/价格/延迟）
→ 写 binding resolution + 审计 + 通知
→ run 使用新 provider；记录实际 provider
```

- 发布者可以查看“当前绑定的供应商/健康/替换历史”。
- 平台可人工锁定 provider，禁止自动替换。

---

## 6. 质量分析与排序

### 6.1 指标

| 维度 | 指标 |
|---|---|
| 可靠性 | 成功率、错误类别、超时率、熔断次数 |
| 稳定性 | 在线率、延迟 p50/p95、抖动、版本回退 |
| 受欢迎 | run 数、独立用户、复用率、收藏/评分 |
| 成本 | 免费/价格、平均成本、退款/投诉 |
| 依赖 | 关键依赖健康、替换次数 |
| 内容 | 审核状态、举报、滥用 |

### 6.2 评分

```
quality = w_success * success_rate
        + w_uptime * uptime
        + w_latency * latency_score
        + w_rating * rating
        - w_error * error_penalty
```

- 窗口（7/30 天）+ 指数衰减；低样本用贝叶斯平滑。
- `stability` 看趋势/回退；`popularity` 看使用量，防刷。
- 质量分用于搜索排序、官方推荐、生成服务的质量门。

### 6.3 防刷/反作弊

- 异常使用量/评分检测；关联账号；设备指纹。
- 质量分不只看发布者自报；以平台观测为准。
- 人工审核/下架通道。

---

## 7. 平台组件与数据

| 组件 | 职责 |
|---|---|
| **Catalog/Search** | 索引、查询、召回、排序、分类 |
| **Capability Registry** | 能力契约、provider、equivalence |
| **Dependency/Health** | 依赖图、探针、状态、熔断 |
| **Resolver** | 按 policy 选 provider、替换、审计 |
| **Generator** | LLM 规划、skills/工具、校验、dry-run |
| **Policy/Review** | 发布/official/生成/质量门 |
| **Metering/Billing** | 用量、支付、余额、抽成 |
| **Audit/Notify** | 替换/发布/审核/健康事件 |

数据：

- `capabilities`、`providers`、`provider_versions`、`bindings`
- `services`、`service_versions`、`service_capabilities`
- `dependency_edges`、`health_checks`、`health_status`
- `quality_metrics`、`quality_scores`
- `search_index`（全文/向量）
- `generation_jobs`、`generation_artifacts`、`review_queue`
- `usage_records`、`orders`、`prices`

---

## 8. 对 IR / Runtime 的要求

- **IR**：`uses` 是能力需求，不写 provider；binding 带 `fallback` 策略（§5.2）。
- **Runtime**：run 开始时解析 provider；记录实际 provider/版本/是否 fallback；在飞 run 不换。
- **Service manifest**：`requires`/`bindings`/`fallback`、`quality`、`visibility`、`price`。
- **Provider manifest**：能力、endpoint、健康探针、价格、供应商、版本。
- **搜索元数据**：title/desc/tags/category、能力摘要、示例、价格、质量；不塞进 IR 行为。
- **生成 provenance**：`generated_by`/model/prompt hash/review 状态；在平台侧，不进 IR 行为。

---

## 9. 阶段与留位

| 阶段 | 平台能力 | 现在要留的位 |
|---|---|---|
| P1 | 编辑器 + 执行 | `meta.title/desc/tags`、能力契约、usage/health 事件、provider 表可空 |
| P2 | 发布 service | service manifest（category/visibility/price）、基础健康探针 |
| P3 | app/edge | provider 健康上报、本地健康缓存 |
| P4 | 组合 | 依赖图、能力等价、fallback 策略 |
| P5 | 搜索/生成/市场/计费 | 索引、generator、质量分、审核、目录 |

P1 **不做**搜索/生成/替换；但 capability/provider/usage/health 的数据形状要先定，否则 P2/P4 会改表。

---

## 10. 风险与开放问题

- **自动替换改变语义/成本**：必须契约等价 + 权限/价格检查 + 审计；默认 `equivalent`，不要 `best_effort`。
- **搜索排序被刷**：质量以平台观测为准；免费优先不能压过健康/安全。
- **LLM 生成低质/不安全**：沙箱、能力白名单、审核、默认 draft。
- **依赖链健康传播**：一个 provider down 影响哪些 service；需要图与告警。
- **外部供应商条款/数据驻留**：替换可能违反 ToS；候选要带合规标签。
- **免费→付费静默切换**：禁止；必须用户确认/权益检查。
- **提示注入**：服务描述/用户需求不可信；生成器不执行其中的指令。
- **成本**：LLM/探针/合成 run；限流与抽样。

---

## 11. 结论

- 平台的核心闭环：**需求 → 搜索/分类 → 生成 → 运行 → 健康 → 替换 → 质量排序**。
- 自动替换的关键不是“找一个能跑的”，是 **能力契约等价 + 供应商映射 + 权限/价格/合规检查 + 审计**。
- 免费优先是排序策略，不是唯一过滤；质量/稳定/使用量必须参与。
- 生成服务必须走同一套 IR/校验/沙箱/评审；正式发布是策略决定，不是默认。
- P1 不做平台，但 capability/provider/usage/health 的数据形状与 `fallback` 字段要先留。
