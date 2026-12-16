# Flow IR v2 与 Runtime 设计（Draft v0）

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 状态：**Draft，待拍板 D1–D6 后转 Accepted。**
>
> 关联：[产品需求总表](2026-12-07-product-requirements.md)、
> [产品最终形态与架构](../research/2026-12-07-product-architecture.md)、
> [从 IR 到应用](../research/2026-12-07-ir-to-app-compiler-runtime.md)、
> [ADR-0056](../adr/0056-flow-is-a-workflow-ir.md)、
> [支付与余额](../research/2026-12-07-payments-and-balance.md)。
>
> 本文是**实现口径**：前面文档里的 `target`、页面、人工输入、多租户等分歧，以本文的
> D1–D6 为准；未拍板的点列在 §29。

---

## 0. 设计前提

### 0.1 产品要什么

1. 控制台拖拽生成 IR、可执行；
2. 发布为 service，Web 访问：节点自动执行，结果渐进出现，需要人工时暂停显示表单，提交后继续；
3. 发布为 app，交互一致；
4. Web 服务编辑器：多个 IR/Service 组合，定制输入输出组件与位置；
5. 多租户、secret、公开访问、付费、余额、平台抽成。

### 0.2 十三条设计决定（D1–D10 待拍板；D11–D13 已接受）

| # | 决定 | 影响 |
|---|---|---|
| **D1** | IR 用 `uses: "<capability>@<major>"` + app/service 清单 `bindings`，不写具体 service id | 多目标编译、换 provider、租户 provider |
| **D2** | Run 是**异步、持久、可订阅**资源；页面是 Run 的投影，不做同步执行 | 人工输入、渐进结果、刷新恢复 |
| **D3** | `human` 是一等节点；Run 增加 `paused(wait_input)` | 第 2/3 项的交互 |
| **D4** | PageManifest 与 IR 分离；编译器生成默认页面，组合编辑器改 PageManifest | 第 4 项组合编辑器 |
| **D5** | IR 版本不可变；Run 绑定 `ir_version` | 发布、回滚、计费 |
| **D6** | Tenant/owner/secret 是 Run 上下文，不是 IR 字段 | 多租户、计费、隔离 |
| **D7** | 部署用两个正交轴：**profile**（`edge`/`pc`/`server`）× **mode**（`standalone`/`federated`/`hosted`） | 单机、PC、小内存、服务器、平台接入共用一套 IR/runtime |
| **D8** | 平台是**可选控制面**；runtime 是数据面，local-first；接入平台走**出站** agent，不要求公网入口 | 单机可用、边缘 NAT、离线继续 |
| **D9** | IR 声明**语义需求**（UI/事件入口/内存档/网络方向）；编译器按 profile 检查，运行期按 profile 预算夹取 | 同一 IR 不会在边缘静默降级 |
| **D10** | binding 带 `fallback` 策略；provider 在 **run 开始前**解析；在飞 run 不换；免费不能静默换付费 | 依赖健康/替换可审计、可复现 |
| **D11** | `execution`（serverless/service）是发布清单选项，不进 IR | 同一 IR 两种执行形态 |
| **D12** | 对外能力/页面用显式 `exports` 白名单；默认不暴露 | 平台代理只路由声明项 |
| **D13** | UI Schema 与 IR 分离；Web + Native 双渲染；IR 只留 `human.form` 数据 schema | app 原生 UI 与 Web 同源 |

> 如果 D1 不成立，第 3/5 项会失败；如果 D2 不成立，第 2 项会返工；如果 D4 不成立，
> 第 4 项做不了；如果 D7/D8 不成立，单机/边缘/平台接入会变成第二套实现；如果 D10 不成立，
> 依赖替换会破坏可复现与计费。
>
> 2026-12-07：**D11/D12/D13 已接受**（execution 发布清单、exports 白名单、UI Schema 双渲染）。

### 0.3 两个部署轴

| 轴 | 取值 | 决定什么 |
|---|---|---|
| **profile** | `edge` / `pc` / `server` | 资源预算、UI 能力、功能裁剪、默认并发 |
| **mode** | `standalone` / `federated` / `hosted` | 是否接平台、谁做控制面、谁收费 |

矩阵示例：

| 组合 | 形态 | UI | 平台 |
|---|---|---|---|
| `edge + standalone` | 小内存设备本地跑，CLI/API | 无/轻量 | 不需要 |
| `edge + federated` | 小设备接入平台对外提供能力 | 平台页面/API 代理 | 出站 agent |
| `pc + standalone` | 桌面/PC 本地应用 | webview | 不需要 |
| `pc + federated` | PC 接平台接单 | 本地/平台 | 出站 agent |
| `server + hosted` | 平台自己的服务 | web | 平台内 |
| `server + federated` | 自建服务器接平台 | web/API | 出站 agent |

`profile` 是资源与能力；`mode` 是平台关系。两者独立，IR 不变。

---

# Part I：IR v2

## 1. 文档骨架

```json
{
  "ir": "flow/2.0",
  "id": "nightly-report",
  "version": "1.0.0",
  "meta": {"title": "夜间报表", "desc": "...", "tags": ["ops"]},
  "contract": {},
  "interface": {},
  "const": {},
  "graph": {"nodes": [], "edges": []},
  "extensions": {},
  "requires": [],
  "layout": {"schema": 1, "positions": {}}
}
```

| 字段 | 必填 | 语义 |
|---|---|---|
| `ir` | 是 | 格式版本；loader 接受同 major 且 minor ≤ 自身 |
| `id` | 是 | 稳定定义 id；charset 与 service id 相同 |
| `version` | 是 | 作者 semver；不可变版本由存储层绑定 |
| `meta` | 否 | 展示信息；不参与执行 |
| `contract` | 是 | 对外契约（§2） |
| `interface` | 是 | 入口与触发器（§3） |
| `const` | 否 | 字面量常量；`$` 键也是数据 |
| `graph` | 是 | 节点与边（§4–§10） |
| `extensions` | 否 | 注释型扩展；命名空间键；不执行 |
| `requires` | 否 | 必选语义扩展；缺失即拒绝 |
| `layout` | 否 | 编辑器坐标与折叠态（`schema` / `positions` / `folded` / `end`）；不参与哈希 |

**不在 IR 里**：具体 provider、文件路径、UI 布局/组件、价格、tenant、secret 值。

## 2. Contract

```json
{
  "input": {"type": "object", "properties": {"date": {"type": "string"}}},
  "output": {"type": "object"},
  "params": {
    "region": {"schema": {"type": "string"}, "default": "cn-east"}
  },
  "secrets": [{"name": "report_token", "required": true, "desc": "报表 token"}],
  "effect": "write",
  "idempotent": false,
  "limits": {"max_nodes": 128, "max_depth": 8},
  "requirements": {
    "ui": "optional",
    "event_ingress": "optional",
    "network": "outbound",
    "memory": "small",
    "storage": "local"
  }
}
```

| 字段 | 语义 |
|---|---|
| `input` | Run 启动输入；用于表单、API、校验 |
| `output` | Run 终态输出；用于结果页/API |
| `params` | 部署期配置；作用域 `/params/<name>`；每次 run 固定 |
| `secrets` | 只声明名字；值由 tenant/provider 解析 |
| `effect` | `read` / `write`；计费、重试、安全门 |
| `idempotent` | 写操作能否自动重试 |
| `limits` | 静态上限；展开后检查 |
| `recursion` | 跨 flow 递归组声明（§9.2） |
| `requirements` | **语义需求**：UI/事件入口/网络方向/内存档/存储；编译器按 profile 检查（§23） |

`requirements` 是 IR 对宿主的最小要求，不是宿主细节：

| 需求 | 取值 | 含义 |
|---|---|---|
| `ui` | `optional` / `required` | `optional` 表示 API/CLI 也能完整使用；`required` 表示必须有页面 |
| `event_ingress` | `optional` / `required` | `required` 表示需要入站事件（HTTP/bus）；edge 可能拒绝 |
| `network` | `none` / `outbound` / `inbound` | `outbound` 是 federated 节点；`none` 是纯本地 |
| `memory` | `small` / `normal` | `small` 触发更严格的静态/运行预算 |
| `storage` | `local` / `shared` | `local` 只用本机文件/SQLite；`shared` 需要平台存储 |

## 3. Interface

```json
{
  "capability": {"name": "run", "entry": "fetch", "output": "send"},
  "triggers": [
    {"id": "daily", "kind": "schedule", "cron": "0 2 * * *", "tz": "Asia/Shanghai"}
  ]
}
```

- `capability` 可选；有它就能被同步调用/发布为公开能力。
- `triggers` 是**逻辑触发器**；host adapter 负责绑定到 cron/HTTP/消息。
- `human` 节点在 graph 里，不在 interface 里。

## 4. 节点

公共字段：

```json
{"id": "fetch", "kind": "task", "join": {"mode": "all"}, "on_error": "fail"}
```

| 字段 | 语义 |
|---|---|
| `id` | 全定义唯一（包括 region body） |
| `desc` | 节点说明；展示信息，不参与执行与内容哈希 |
| `kind` | `task` / `value` / `region` / `subflow` / `recursion` / `human` / `wait` / `opaque` |
| `join` | `all` / `any` / `quorum(n)` / `best_effort` / `no_failure`；缺省 `all` |
| `on_error` | `fail`（默认）/ `continue` |
| `extensions` | 注释型 |

### 4.1 task

```json
{"id": "fetch", "kind": "task", "uses": "http.get@1",
 "in": {"url": {"$from": "/input/url"}},
 "out": {"body": {"$from": "/reply/body"}},
 "policy": {"timeout_secs": 10, "retry": {"attempts": 3}, "cache": {"ttl_ms": 60000}}}
```

- `uses` 必填；见 §11。
- `in` 缺省 `{}`；`out` 缺省 = reply。
- `policy`：timeout/retry/cache/gate/stream；组合矩阵加载期拒绝。

### 4.2 value

```json
{"id": "build", "kind": "value", "out": {"url": {"$from": "/params/url"}}}
```

- 不派发、不计调用预算；只求值 `out`；不能有 `in`/`policy`/`uses`。

### 4.3 region

```json
{"id": "each", "kind": "region", "mode": "map",
 "over": {"$from": "/nodes/list/out"},
 "max": 1000, "parallel": 4, "max_failures": 0,
 "body": {"nodes": [], "edges": []},
 "out": {"$from": "/nodes/read/out"}}
```

| mode | 语义 | 字段 |
|---|---|---|
| `sequence` | body 一次 | — |
| `parallel` | body 根节点并行 | — |
| `map` | 对 `over` 每项跑一次 body | `max`、`parallel`、`max_failures` |
| `loop` | 重复 body | `max`、`until`、`state`、`interval_ms` |

区域 body 是完整 graph；sink 是输出；`out` 在边界投影。

### 4.4 subflow

```json
{"id": "sub", "kind": "subflow", "flow": "other-flow", "version": "1.0.0",
 "in": {"x": {"$from": "/input/x"}}, "out": {"$from": "/reply"}}
```

- 调用另一条 flow 的 capability；`version` 可选 pin。
- 递归组见 §9.2。

### 4.5 recursion

见 §9.3；`mode: "iterate" | "recurse"`，必须恰好一条 self-edge。

### 4.6 human

```json
{"id": "approve", "kind": "human",
 "form": {"schema": {"type": "object",
   "properties": {"approved": {"type": "boolean"}, "comment": {"type": "string"}},
   "required": ["approved"]}},
 "display": {"order": {"$from": "/nodes/fetch/out/order"}},
 "timeout_secs": 3600,
 "on_timeout": "fail",
 "out": {"$from": "/reply"}}
```

- Run 进入 `paused(wait_input)`；页面显示表单。
- `display` 是「字段名 → 表达式」映射，暂停时求值进 `run.paused.display`，审核页只读展示；
  作用域与其它映射一致，但没有 `/reply`，求值失败按节点的 `eval_failed` 失败。
- 提交值成为 `/reply`；`out` 可投影。
- `timeout_secs` 到期按 `on_timeout`：`fail`（默认）/ `cancel`（v1 只 `fail`）。
- `form.schema` 是 JSON Schema；布局由 PageManifest 决定。

### 4.7 wait

```json
{"id": "pause", "kind": "wait", "for": {"duration_ms": 1000}}
```

- 时间等待；`{"signal": "name"}` 后置。
- 不占调用预算；计入墙钟。

### 4.8 opaque

```json
{"id": "ph", "kind": "opaque", "origin": {"format": "n8n", "type": "...", "digest": "sha256:..."}}
```

- 能加载、不能执行；发布/编译为 standalone 时拒绝。

## 5. 边

```json
{"from": "fetch", "to": "send", "on": "success",
 "when": {"$eq": [{"$from": "/nodes/fetch/out/ok"}, true]},
 "port": "body"}
```

| 字段 | 语义 |
|---|---|
| `from`/`to` | 节点 id；`from` 必须是祖先 |
| `on` | `success`（默认）/ `failure` / `skipped` / `settled` |
| `when` | 附加谓词；只能读源与祖先 |
| `port` | 受校验的命名标签；值仍从 `/nodes/<from>/out` 读 |

- 节点**没有** `when`；条件全在边上。
- 根节点没有入边；有条件时从隐式 `start` 出发。
- 图内只允许 `recursion` 的 self-edge；多节点环拒绝。

## 6. 准入

```
1. 屏障：全部入边源 settle。
2. 每条边：on_match && when_match = armed。
3. join:
   all          = 每条入边都 armed
   any          = ≥1 armed
   quorum(n)    = ≥n armed
   best_effort  = 屏障通过即准入
   no_failure   = 所有源 ∈ {succeeded, skipped}
```

- `no_failure` + `failure` 边 → 加载期拒绝。
- `all` + 非 success 边 → 加载期拒绝。
- 记录 `admission: {mode, edges: {from->to: {on_match, when_match, armed}}, admitted}`。
- 与现有实现映射：`all` = 现有 `all_success`；`any` = `any_success`；`quorum` /
  `best_effort` / `no_failure` 同名。

## 7. 数据与表达式

| 位置 | 可见根 |
|---|---|
| task `in` | `/input` `/params` `/const` `/nodes` 祖先 `$secret` |
| task `out` | `/input` `/params` `/const` `/nodes` 祖先 `/reply` |
| value `out` | `/input` `/params` `/const` `/nodes` 祖先 |
| edge `when` | `/input` `/params` `/const` 源 + 祖先 `/nodes` |
| region `over`/`until` | 外层祖先 + `/state`（loop） |
| body | 外层祖先 + `/item` `/index` + body `/nodes` |
| recursion | `/frame/*` `/child/out` `/result`（§9.3） |
| trigger `input` | `/schedule` / `/event` `/params` `/const` |

- 表达式是闭算子集 + JSON Pointer + 严格类型；无任意 JS/模板。
- `$secret` 只在 task `in`；不嵌套 `$map/$filter/$reduce`；`cache` + `$secret` 拒绝。
- 失败节点没有 `/out`；`/error` 只在 failed 存在；读前 `$exists` 守卫。

## 8. 失败

- `on_error: fail|continue`；失败是值：`/nodes/<id>/error {class, detail}`。
- 失败边 `on: failure`；run 终态仍由 `on_error` 决定。
- 入口 step 不允许 `continue`；`partial` 只记录被容忍失败。
- 错误分支：`join: best_effort` + `on: failure`；run 失败与否由 `on_error` 决定。

## 9. 递归

### 9.1 两档

| 形态 | 构造 | 栈 |
|---|---|---|
| 图内自环 | `recursion` 节点 + self-edge | `iterate` 无栈 / `recurse` 帧栈 |
| 跨 flow 递归组 | `contract.recursion` + `subflow` + SCC | child run |

### 9.2 跨 flow 递归组

```json
"contract": {"recursion": {
  "group": "tree-sum",
  "measure": {"$from": "/input/size"},
  "max_depth": 32,
  "max_calls": 10000
}}
```

- SCC 内每个成员都要声明；`measure` 严格递减；`max_depth`/`max_calls` 护栏。
- 基例可达性：去掉组内 `subflow` 后入口仍能到 output；否则拒绝。
- `cache` 禁用；写操作需幂等/显式键/`retry:0`。

### 9.3 自环递归

```json
{"id": "poll", "kind": "recursion", "mode": "iterate",
 "in": {"attempt": 0},
 "body": {"nodes": [], "edges": []},
 "until": {"$from": "/frame/output/ready"},
 "next": {"$from": "/frame/output"},
 "max": 30}
```
```json
{"from": "poll", "to": "poll",
 "when": {"$not": [{"$from": "/frame/output/ready"}]}}
```

- `iterate`：同帧重入；`until` 节点内终止；`when` 线上继续；`max` 安全网。
- `recurse`：`base`/`base_out`、`body`、`next`、`combine`、`measure`、`max_depth`；
  `/child/out` 只在 `combine` 可见。
- self-edge 不是调度边；loader 从拓扑/join 摘掉；只允许这一种图内环。
- `body` 不能再含该节点，也不能 `subflow` 同一 flow。

## 10. 版本与扩展

- `ir` 格式版本；`version` 作者版本；存储层生成不可变 revision/hash。
- **`flow/2.0` 是 major 升级**：`target` → `uses` + bindings 是破坏性变更；v1 定义一次性
  转换，不做双读。ADR-0056 的 `target` 只作为 v1 默认绑定保留。
- `requires`：必选语义扩展，缺失拒绝；`extensions`：注释型，保留不执行。
- canonical 形式：条件在边、缺省解析、区域保留；`layout`/`extensions` 不进哈希。
- 不做双读/历史迁移；一次性转换。

## 11. uses 与 bindings

IR：

```json
{"id": "fetch", "kind": "task", "uses": "http.get@1"}
```

App/Service 清单：

```json
{"bindings": {
  "http.get@1": {"provider": "builtin:url.get", "fallback": "equivalent"}
}}
```

- `uses` 只写能力 id + major；provider 在清单。
- provider 契约必须满足需求：input/output/effect/idempotent/stream。
- 编译器解析；运行时按 binding 派发。
- `fallback`：`strict`（不替换）/ `equivalent`（同契约，默认）/ `best_effort`（同 class，
  必须标注/通知）。替换只发生在 **run 开始前**；在飞 run 绑定不变。
- 解析结果写进 run：实际 provider/version/`resolved_by: fallback|binding`。
- 依赖健康由平台/运行时维护；免费服务不能静默换付费 provider。
- 现有 `target` 只作为迁移期默认绑定，不进新 IR。

能力/供应商/健康/替换的完整模型见
[平台发现、生成、依赖健康与自动替换](../research/2026-12-07-platform-discovery-generation-health.md)。


## 12. IR 示例

```json
{
  "ir": "flow/2.0",
  "id": "report",
  "version": "1.0.0",
  "contract": {
    "input": {"type": "object", "properties": {"date": {"type": "string"}}},
    "output": {"type": "object"},
    "effect": "write",
    "idempotent": false,
    "secrets": [{"name": "token", "required": true}]
  },
  "interface": {"capability": {"name": "run", "entry": "fetch", "output": "send"}},
  "graph": {
    "nodes": [
      {"id": "fetch", "kind": "task", "uses": "http.get@1",
       "in": {"url": {"$from": "/params/url"}}},
      {"id": "build", "kind": "value",
       "out": {"body": {"$from": "/nodes/fetch/out"}}},
      {"id": "send", "kind": "task", "uses": "report.send@1",
       "in": {"body": {"$from": "/nodes/build/out/body"},
              "token": {"$secret": "token"}}}
    ],
    "edges": [{"from": "fetch", "to": "build"}, {"from": "build", "to": "send"}]
  }
}
```

## 13. 加载期规则清单

1. `ir` 版本支持；`id`/`version` 合法；schema 形状。
2. 节点 id 全局唯一；边引用存在；`from` 是祖先。
3. 非 `recursion` 的图内环拒绝；self-edge 只允许 `recursion` 且恰好一条。
4. `join`/`on` 组合合法；`no_failure`+failure、`all`+非 success 拒绝。
5. `uses` 已绑定；provider 契约满足；`opaque` 在 standalone 拒绝。
6. 表达式作用域/类型/预算；`$secret` 位置；`cache`+secret 拒绝。
7. 递归：深度/度量/调用数/基例/组/版本；写操作安全策略。
8. 触发器/表单 schema/limits/扩展声明。
9. 展开后节点数/深度/区域嵌套不超限。

---

# Part II：Runtime

## 14. 组件

```
API/Console ──► Compiler ──► Plan
                   │
                   ▼
              Run Service ──► Scheduler ──► Capability Router ──► providers
                   │              │
                   │              ├── Journal/Store
                   │              ├── Human Wait Manager
                   │              └── Metering
                   ▼
              Event Stream (SSE) ──► Page Host
```

| 组件 | 职责 |
|---|---|
| **API** | IR CRUD、版本、run 启动/查询/取消、wait 提交、事件流 |
| **Compiler** | 校验 IR、解析 bindings、生成 Plan/hash |
| **Run Service** | run 生命周期、输入、终态、权限/租户 |
| **Scheduler** | 就绪/屏障/join/边条件/区域/递归 |
| **Capability Router** | 按 binding 派发；timeout/retry/cache/stream；用量 |
| **Journal/Store** | append-only 事件、快照、恢复 |
| **Human Wait** | wait 记录、超时、幂等提交 |
| **Metering** | usage 记录（不收费，P1） |
| **Page Host** | PageManifest、SSE、静态资产、默认渲染器 |
| **Trigger Host** | manual/schedule；event 后置 |
| **Secret Provider** | 按 tenant 解析；脱敏 |

## 15. Run 状态机

```
queued → running → succeeded
              │        failed
              │        cancelled
              └→ paused(reason) → running
```

`paused.reason`：`gate` / `wait_input` / `interrupted`。

- `wait_input`：`wait_id`、`form`、`deadline`；提交后回 `running`。
- `gate`：审批；后续可并入 `human`。
- `interrupted`：崩溃恢复；按 journal/策略。
- 终态写 `output`/`error`；`partial` 记录容忍失败。

## 16. 事件与 SSE

事件类型（`schema: 1`）：

```
run.queued run.started run.paused run.resumed run.succeeded run.failed run.cancelled
node.started node.succeeded node.failed node.skipped
human.requested human.submitted human.timed_out
usage.recorded log
```

- 每条事件：`run_id, seq, type, at, payload`。
- SSE：`GET /runs/{id}/events`；支持 `Last-Event-ID`；晚加入先拿快照。
- 事件是 UI 与计量的唯一事实源；不靠轮询数据库。

## 17. 存储

| 表 | 关键字段 |
|---|---|
| `tenants` | id, name |
| `users` | id, tenant_id, email |
| `irs` | id, tenant_id, owner_id, title |
| `ir_versions` | id, ir_id, version, hash, doc, created_at |
| `runs` | id, tenant_id, owner_id, ir_id, ir_version, status, input, output, error, parent_run, billing_context, **resolved_bindings**, origin |
| `run_events` | run_id, seq, type, payload, at |
| `waits` | id, run_id, node_id, form, status, deadline, submission, submitted_by |
| `usage_records` | id, run_id, node_id, capability, provider, unit, quantity, at |
| `secrets` | id, tenant_id, name, provider_ref |
| `page_manifests` | id, ir_id, version, doc |
| `providers` | id, capability, kind, supplier, endpoint, version, price |
| `provider_health` | provider_id, status, window, checked_at |
| `bindings` | scope(ir/service), requirement, provider, fallback, version |
| `services` | id, tenant_id, ir_version, execution, exports, visibility, price, page_manifest（P2；即 UI Schema） |
| `ui_schemas` | id, ir_id, version, doc（可选；与 page_manifests 合并前） |

- `ir_versions` 不可变；`runs.ir_version` 外键。
- `runs.resolved_bindings` 记录本次 run 实际用的 provider/version/是否 fallback；在飞 run 不换。
- 事件 append-only；快照按 run。
- 所有表带 tenant 作用域；P1 可以单租户实现，但字段在。
- P1 的 `providers`/`bindings` 可只含 builtin；`provider_health` 可空；P2 起接真实 provider。

## 18. API（P1）

```
POST   /api/v1/irs
PUT    /api/v1/irs/{id}                  # 草稿
POST   /api/v1/irs/{id}/versions         # 生成不可变版本
GET    /api/v1/irs/{id}/versions
POST   /api/v1/irs/{id}/validate
POST   /api/v1/irs/{id}/runs             # 启动 run
GET    /api/v1/runs/{id}
GET    /api/v1/runs/{id}/events          # SSE
POST   /api/v1/runs/{id}/cancel
POST   /api/v1/runs/{id}/waits/{wid}     # 提交人工输入
GET    /api/v1/page/{ir_id}/{version}    # PageManifest（默认生成）
```

- 启动 run 返回 `run_id` + `events_url`，不等待终态。
- 所有写接口幂等键；`run_id` 稳定。

## 19. 能力路由

- Plan 的 `bindings`：`uses` → provider。
- provider 类型 P1：`builtin`（url/file/script/svc）。
- 调用：输入校验 → 超时/重试/缓存/stream → 输出 → usage。
- 失败：class/detail；安全门（read/幂等写）决定重试。
- P2+：`plugin`、`app`、`http`、`wasm`。

## 20. 人工输入

- 到 `human` 节点：写 `waits`，run `paused(wait_input)`，发 `human.requested`。
- 页面/API 提交：`POST /runs/{id}/waits/{wid}`，幂等键；校验 schema；写 `human.submitted`；run 继续。
- 超时：`human.timed_out`；run 按 `on_timeout`（v1 fail）。
- 权限：提交者必须是 run 的 owner 或被授权者；公开 service 的 wait 由 service 访问策略决定。

## 21. 触发

- P1：手动（console/API）。
- P2：schedule（cron/interval）、event:http。
- 触发器是 host adapter；IR 只声明逻辑触发器。
- 触发 run 的 tenant/owner 由触发器配置决定。

## 22. Tenant / Secret / Metering

- 每个 run 带 `tenant_id`/`owner_id`；资源按 tenant 过滤。
- secret provider：P1 `env`/`file`；按 tenant namespace；脱敏。
- `usage_records` 每次 provider 调用写一条；P1 只记录，不收费。
- 公开/付费/余额 P5；P1 预留 `billing_context` 可空。

## 23. 部署档位：profile × mode

### 23.1 两个正交轴

| 轴 | 取值 | 决定 |
|---|---|---|
| **profile** | `edge` / `pc` / `server` | 资源预算、UI 能力、功能裁剪、默认并发 |
| **mode** | `standalone` / `federated` / `hosted` | 是否接平台、谁做控制面、谁收费 |

UI 是**适配器**，不是 profile：

| UI surface | 典型组合 |
|---|---|
| `cli` / `tui` | edge + standalone |
| `web`（本地或 LAN） | edge / server + standalone |
| `webview` | pc + standalone/federated |
| 平台页面 | federated / hosted |

### 23.2 功能矩阵

| 能力 | edge | pc | server | hosted |
|---|---|---|---|---|
| kernel / journal / runs | ✓ | ✓ | ✓ | ✓ |
| local store（file/SQLite） | ✓ | ✓ | ✓ | 平台库 |
| HTTP API | 可选（LAN） | ✓ | ✓ | ✓ |
| SSE | 可选 | ✓ | ✓ | ✓ |
| WebView | — | ✓ | — | — |
| 事件入站 | 可选 | 可选 | ✓ | ✓ |
| `script`/`bin` provider | ✓ | ✓ | ✓ | ✓ |
| plugin/app provider | — | 可选 | 可选 | ✓ |
| platform agent | 可选 | 可选 | 可选 | — |
| 多租户 | — | — | — | ✓ |

### 23.3 资源预算（档位硬上限）

数值按 #747 的实测校准（[2026-12-09-flow-profile-budgets.md](../perf/2026-12-09-flow-profile-budgets.md)）。
v1 的单 run 调用数、loop items、并行 step、cache 条目与事件缓冲随 v1 执行器在 P4 删除，不再出现在表里；
v4 单 run 内按图顺序执行，并发只有「并发根 run」（`flow_max_runs`，默认 4），不属于档位表。

| 项 | edge | pc | server | 强制面 |
|---|---|---|---|---|
| 递归深度 | 8 | 32 | 64 | 运行期取文档声明值与档位值的较小者 |
| journal 事件 | 5 000 | 50 000 | 200 000 | 运行期上限；超限按 `flow_journal_on_exceed`（默认 `pause`） |
| journal 字节 | 1 MiB | 16 MiB | 64 MiB | 磁盘预算（segment，不含 blob），不进常驻内存 |
| 单条 journal 事件 | 64 KiB | 1 MiB | 16 MiB | 序列化上限；装不下改走 blob，preview 随之收缩 |
| 输出内联 | 4 KiB | 16 KiB | 64 KiB | 每节点/run 输出的内联上限；视图内联总量另有 `VIEW_INLINE_BUDGET_BYTES` 约束 |
| 表达式求值步数 | 50 000 | 5 000 000 | 10 000 000 | 单次求值，运行期 |
| 集合算子项数 | 1 000 | 200 000 | 1 000 000 | `$split`/`$map` 等一次处理的项数 |
| `$reduce` 累加字节 | 1 MiB | 16 MiB | 1 GiB | 累加值的序列化字节 |

- 加载期：`contract.limits` 声明不能超过档位上限；节点数不再按部署档限制（文档仍可用自己的 `contract.limits.max_nodes` 声明静态上限）。
- 运行期：递归深度按档位夹取；journal、事件与求值预算超限失败或按 `flow_journal_on_exceed` 处理，不静默截断。
- 单条 run 的视图要把内联输出压在 1 MiB 本机管理帧内（#814）；列表只带状态与 blob 引用，不带节点表、输入与输出。
- 表里是**硬上限**，operator 在 `svcd.conf` 里的同名键默认更小（journal 事件默认 50 000、内联默认 8 KiB），只能收窄；写超的值被夹取并记 `profile-cap`。
- #826：pc 的求值预算按 aggregate 样例（1 MiB 文本、131 072 行）校准为 200 000 项 / 5 000 000 步；原 10 000 项 / 1 000 000 步是 #747 时未实测的保守估计。
- v1 的调用数、并行 step、缓存条目与事件缓冲已由本表删除（ADR-0063 记录的是当时的维度），不要再按旧表对实现。
- edge 的默认值要能落在单二进制 + 小内存预算内；所有队列/缓存有界。

### 23.4 单机模式（standalone）

- **本地身份**：本地 owner/node id；不需要平台账号。
- **本地存储**：file/SQLite；run/journal/page/secret 全在本地。
- **本地 secret**：env/file；不进平台。
- **本地 UI**：CLI/TUI、LAN web、pc webview；edge 可以 API-only。
- **本地目录**：自己的 service/IR；可导出/导入 bundle。
- **无平台依赖**：断网、无账号、无支付也能完整跑编辑器 + 执行 + 页面。
- 单二进制/小包：feature flags 裁剪；`flow` 可独立于 `http` 编译（现有能力）。

### 23.5 平台接入（federated）

单机接入平台对外提供服务，采用 **出站 agent + 平台代理**，不要求公网入口：

```
node（单机） ──出站 WSS──► platform（控制面/目录/计费）
      ▲                         │
      └──── 调用/事件/结果 ◄────┘
```

协议最小集：

| 消息 | 方向 | 作用 |
|---|---|---|
| `node.register` | node → platform | 设备身份、profile、能力清单 |
| `node.heartbeat` | node → platform | 在线/负载/版本 |
| `service.publish` | node → platform | 上架 service manifest（IR 版本、页面、价格） |
| `invoke` | platform → node | 平台转来的 run 请求（带 entitlement/order） |
| `run.event` | node → platform | 事件流（SSE 代理） |
| `wait.submit` | platform → node | 人工输入回传 |
| `usage.report` | node → platform | 用量（计费） |

- **平台做**：目录、搜索、鉴权、权益、支付、余额、发票、抽成、公共 URL `/s/{slug}`。
- **节点做**：执行、数据、secret、本地 UI；平台不碰节点数据。
- **离线**：本地 run 继续；平台标记 service offline；平台 invocation 可拒绝或有限排队；
  节点重连后补报 usage/事件（有界队列）。
- **信任**：设备密钥 + mTLS；service manifest 签名；平台只能调用已上架能力，不能下发任意命令。
- **计费**：平台向调用者收费；节点上报 usage；平台按分成结算给节点运营者。
- **UI**：平台页面代理节点 Page Host；edge 可 API-only，平台只展示能力/API。

#### 23.5.1 与「多机集群编排」的边界

**federated 不是集群编排。** 多台机器存在，但每台是独立执行域：

| 形态 | 一个 run 在哪 | 谁调度步骤 | 共享状态 |
|---|---|---|---|
| **federated（本设计）** | 单个节点，完整执行 | 该节点的 kernel | 不共享；平台只存元数据/事件 |
| **跨节点服务组合** | 每个子 run 在各自节点 | 各自节点的 kernel；父 run 只等调用 | 不共享；通过 capability 契约 |
| **集群编排（不做）** | 一次 run 跨多节点 | 全局调度器 | 共享 journal/共识/分布式事务 |

平台**不做**：

- 把同一个 run 的步骤拆到多台机器；
- 跨节点共享 journal、状态机、锁、共识；
- 在飞 run 的跨节点迁移/故障转移；
- 分布式事务/补偿。

平台**做**：整 run 路由、agent 鉴权、事件代理、目录/计费/审计。

> 即使不是集群，联邦仍有分布式系统的麻烦：超时、部分失败、幂等、离线、版本 skew、
> 观测断链。必须按分布式调用处理，不能当成本地函数。

如果以后要做高可用，优先做 **节点选择/放置**（一个 run 仍落单节点）与**重试/重放**，
不要引入步骤级集群调度；那会改变 run/journal 的权威模型。


### 23.6 一致性

`standalone` 与 `federated` 共用同一套 IR/Plan/Run/Page；差别只在：

- `run.origin`：`local` / `platform`；
- `run.caller` / `billing_context`：平台侧有，单机侧为空；
- trigger/UI 适配器：本地 vs 平台代理。

**平台停机不影响单机运行；单机离线不影响本地 run。** 这是 D8 的硬要求。

### 23.7 执行模式与对外导出

发布清单新增两个字段（不进 IR）：

```json
{
  "execution": "serverless | service",
  "exports": {
    "capabilities": [{"id": "report.generate@1", "public": true}],
    "ui": [{"id": "report.page@1", "public": true, "path": "/s/report"}]
  }
}
```

- **`service`**：常驻 worker/进程，warm；适合持续触发、高 QPS、长连接、长 run。
- **`serverless`**：平台代理按需起/复用 worker；run 终态且空闲后释放；**状态必须外置**；
  `human` 等待期间可释放，提交时唤起新 worker 继续；受冷启动/并发/超时/内存上限。
- **`exports`**：显式白名单；默认不暴露；平台代理只路由声明过的能力/页面；
  内部能力只能服务内 `uses`。
- 编译器检查：serverless 不允许本地持久依赖/超长 run；exports 必须存在于 `uses`/`interface`。

UI Schema 与 IR 分离：IR 只给 `human.form` 数据 schema；页面/菜单/组件/动作在 UI Schema，
由 Web 或 Native 渲染器解释；详见
[执行模式与通用 UI 框架](../research/2026-12-07-execution-modes-and-ui-framework.md)。



## 24. Page Host 与 UI Schema

- **PageManifest 即 UI Schema v0**：页面/布局/组件/表单/菜单/动作；与 IR 分离。
- 默认由编译器从 `contract` + 节点输出生成：
  - 输入表单（`contract.input`）
  - 每个公开输出一个 block（`view.kind: auto`）
  - 人工 wait 一个 form block
  - run 状态/时间线
- 组件：stack/grid/tabs、text/table/image/json/timeline/progress、form/field/select/file、
  button/menu/link、`custom:<id>`。
- 动作：`run.start`/`run.cancel`/`run.wait.submit`/`capability.invoke`/`navigate`。
- 渲染器：**Web**（P1）→ **Native**（P3，app 用原生控件）→ WebView 兜底；
  Schema 内不允许 HTML/JS；自定义组件必须注册/签名/声明 props。
- 人工节点：IR 的 `human.form` 提供数据 schema，UI Schema 决定布局/组件/校验提示。
- 页面通过 SSE 追加 block；刷新用快照重建；自定义布局/菜单/组件在 P4 编辑器里做。
- UI Schema 版本化；渲染器能力协商，旧 app 不白屏。


## 25. 崩溃恢复与 Pod 重启

### 25.1 目标与不变量

- **一个 run 同时只有一个 active pod**；一次 run 只在一个 pod 内执行（不是集群编排）。
- pod 是**无状态执行器**：run 的权威状态必须在 pod 之外。
- 目标是 **at-least-once + 幂等**；不承诺 exactly-once（外部副作用无法凭空去重）。
- 旧 pod 的写必须被 **fencing** 拒绝，避免 split-brain。

### 25.2 状态外置

| 状态 | 存哪 | 说明 |
|---|---|---|
| `runs` | 共享 DB | status、ir_version、input/output、owner、lease |
| `run_events` | append-only DB/流 | `seq` 连续 |
| `snapshot` | 对象存储/DB | 周期快照，减少回放 |
| `waits` | 共享 DB | 人工输入；重启后可提交 |
| `blobs` | 对象存储 | 输入/输出/journal 大对象 |
| `bindings/usage` | 共享 DB | 解析结果/计量 |

- pod 本地磁盘只做缓存/临时文件；重启不丢权威状态。
- **派发前**写 dispatch intent（step/attempt/idempotency key/provider）；**调用后**写 result。
- 读路径：snapshot + 事件回放；不依赖 pod 内存。

### 25.3 租约与 fencing

`runs` 增加：

```json
{
  "lease_owner": "pod-7f3a",
  "lease_epoch": 12,
  "lease_expires_at": "2026-12-07T10:00:30Z"
}
```

- **claim**：`UPDATE runs SET lease_owner=?, lease_epoch=lease_epoch+1, lease_expires_at=?
  WHERE id=? AND (lease_expires_at < now() OR lease_owner IS NULL)`；CAS 成功才执行。
- **写保护**：所有 run 写操作带 `WHERE lease_epoch = ?`；旧 pod 的 epoch 过期后写 0 行 → 中止。
- **心跳**：持有者定期续租；超时未续 → 可被新 pod claim。
- **优雅退出**：停止接新 run、flush intent、释放 lease；不做“等所有调用完成”。
- pod 身份是临时的；不要依赖 pod IP/名字做路由。

### 25.4 恢复流程

```
扫描过期/无主 run
→ CAS claim（epoch+1）
→ 读 snapshot + 之后的事件
→ 重建 step/region/recursion/wait 状态
→ 找 in-flight 调用
→ 按策略处理（§25.5）
→ 从最后一个 journal 边界继续调度
→ 发 run.resumed；页面 SSE 从 Last-Event-ID 续接
```

- 客户端重复 `POST /runs` 用同一幂等键 → 返回已有 run，不新建。
- 重复的 wait 提交用 wait_id 幂等。
- `paused(wait_input)` 的 wait 在 DB，新 pod 可直接接受提交。

### 25.5 in-flight 外部调用

崩溃可能发生在“已发出、未记录结果”之间。恢复时：

| 调用类型 | 策略 |
|---|---|
| `read` | 用同一幂等键重试 |
| 幂等写（provider 支持幂等键） | 用同一键重试 |
| 非幂等写 | **不自动重试**；`paused(interrupted)` 等人工 `retry/fail`，或按 `recovery: fail` |
| provider 支持按 key 查询 | 查询结果，避免重复 |

- 幂等键在第一次派发时确定，恢复沿用同一个键。
- “至多一次”做不到；“至少一次 + 幂等”是目标；文档必须写清。
- 非幂等写的 `paused` 是**显式状态**，不是静默重跑。

### 25.6 不同 profile 的能力

| profile / mode | 状态 | pod/进程重启 | 机器彻底坏 |
|---|---|---|---|
| `server` / `hosted` | 共享 DB + 对象存储 | 新 pod claim → 恢复 | 新 pod 可恢复 |
| `pc` / `edge` + `standalone` | 本地磁盘 | 同机进程重启可恢复 | 同机重装/重启可恢复；换机无状态则中断 |
| `federated` 节点 | 本地或平台存储 | 同节点重启可恢复 | 只有 state + providers 在别处可用才能换节点；否则 `interrupted` |

- 平台可以把**新 run** 路由到别的节点；**在飞 run** 的换节点恢复要求状态与 provider 都可迁移。
- edge/standalone 不承诺“机器坏了换一台继续”；只承诺“同一台重启继续”（本地状态在）。

### 25.7 事件与页面

- 新增 `run.resumed`（带 recovery reason / epoch）；`seq` 连续。
- 页面用 `run_id` + `Last-Event-ID` 重连；先快照后事件。
- 旧 pod 被 fencing 后不得再写事件；新 pod 的 epoch 写入。

### 25.8 验收

- `kill -9` pod 后，新 pod 在租约过期内 claim 并继续；
- 旧 pod 复活后写被 fencing 拒绝（split-brain 测试）；
- 非幂等 in-flight → `paused(interrupted)`，人工 retry/fail；
- 幂等 in-flight → 同键重试，无重复副作用；
- `paused(wait_input)` 重启后可提交；
- SSE 从 `Last-Event-ID` 续接，页面不丢块；
- 同一幂等键重复启动 run 不新建。

> **不是集群编排**：这是同一个 run 从旧 pod **整体切到新 pod**，一个 active writer；不是把
> 步骤拆到多台机器，也不是跨节点共享状态机。见 §23.5.1。


---

# Part III：P1 范围

## 26. P1 必须做

| # | 交付 | 验收 |
|---|---|---|
| 1 | IR v2 model + 校验 | 合法/非法样例；版本不可变 |
| 2 | 版本存储 | 草稿/版本/哈希；run 绑定 |
| 3 | 控制台编辑器 | 拖拽节点/边/表单；保存/加载/校验 |
| 4 | 编译器 | Plan（canonical + bindings + hash） |
| 5 | 运行时 | task/value/edge/join/region(sequence/map)/cancel |
| 6 | 内置 provider | url.get/file.read/script.run |
| 7 | Run 持久化 + 事件流 | SSE；刷新恢复 |
| 8 | 运行面板/Page Host | 输入表单、结果 block、状态 |
| 9 | `human` 节点 schema/状态 | 最小审批/表单，pause/resume |
| 10 | tenant/owner 字段 | 单租户实现；API 过滤 |
| 11 | secret 引用 | 声明/解析/脱敏 |
| 12 | usage 记录 | 每次 provider 调用一条 |
| 13 | **本地单机 profile** | `pc+standalone` 与 `edge+standalone` 都能编译/运行；无平台依赖 |
| 14 | **profile 预算** | edge/pc 默认预算；IR limits 超限拒绝 |
| 15 | 测试 | 金样例 + 事件重放 + 恢复 + 断网 |

## 27. P1 不做

- 发布 service/公开 URL/付费/余额；
- 桌面打包（P3）；
- 组合编辑器（P4）；
- 多租户隔离/配额/计费（P5）；
- 事件触发/HTTP ingress（P2）；
- plugin/app provider；
- **平台 agent / federated 接入**（P5；P1 只留 `mode` 字段与 outbound 依赖位）；
- 跨 flow 递归组（可后置；自环 `iterate` 可选）。

## 28. 里程碑

| M | 内容 | 出口 |
|---|---|---|
| M1 | IR model/校验/版本存储 | 样例全过 |
| M2 | 编译器 Plan | 同 IR 同 hash |
| M3 | runtime + provider + run | 线性/分支/map 跑通 |
| M4 | 事件流 + Page Host | 页面渐进显示/刷新恢复 |
| M5 | human + wait | 暂停/提交/继续 |
| M6 | 控制台编辑器接 IR | 拖拽生成/执行 |
| M7 | 测试/文档 | 金样例/恢复/权限 |

## 29. 待拍板

1. **D1**：`uses` + bindings 是否现在就替换 `target`？（建议是）
2. **D2**：Run 是否异步/事件流优先？（建议是）
3. **D3**：`human` 是否独立 kind，还是 `wait + form`？（建议独立）
4. **D4**：PageManifest 是否独立于 IR，默认生成？（建议是）
5. **D5**：IR 版本不可变，草稿/版本分离？（建议是）
6. **D6**：tenant/owner 是否现在进所有表？（建议是）
7. **D7**：profile（edge/pc/server）× mode（standalone/federated/hosted）两轴是否成立？（建议是）
8. **D8**：平台是否只做可选控制面、节点出站接入？（建议是）
9. **D9**：IR `requirements`（UI/事件入口/内存档/网络方向）是否作为编译期检查？（建议是）
10. **D10**：binding `fallback` + run 开始前解析 + 在飞不换 + 免费不能静默换付费？（建议是）
11. **D11**：`execution` 是发布清单选项，不进 IR？（建议是）
12. **D12**：能力/页面用显式 `exports` 白名单？（建议是）
13. **D13**：UI Schema 与 IR 分离，Web+Native 双渲染？（建议是）
14. P1 是否实现自环 `iterate`，还是只做普通 region/loop？
15. P1 的 Page Host 是否直接嵌在控制台，还是独立页面路由？
16. 事件 schema 是否一次定到 P2（human/trigger/usage），还是 P1 只做子集？

## 30. 结论

- IR v2 的核心是 **行为 + 契约 + uses + requirements**；页面、租户、价格、provider 都不进 IR。
- Runtime 的核心是 **Run 状态机 + journal + 事件流 + capability router + human wait**；
  同一 kernel 通过 **profile（edge/pc/server）× mode（standalone/federated/hosted）** 裁剪。
- **单机是默认底座**：本地身份/存储/secret/UI，断网可用；平台是可选控制面，通过出站 agent
  接入，不要求公网入口。
- P1 不做发布/计费/联邦，但必须把 **Run/事件流/PageManifest/版本/uses/tenant 字段/profile
  预算/本地单机** 立起来；否则 P2–P5 会返工。
- 拍板 D1–D9 后，本文转 Accepted，并拆实现票。
