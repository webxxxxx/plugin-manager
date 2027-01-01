# 外部运行契约：起跑快照、同步校验、幂等提交与共享事件夹具

> 实施票：[#953](https://github.com/webxxxxx/plugin-manager/issues/953)。规格见
> [webxui#135](https://github.com/webxxxxx/webxui/issues/135)，决策见
> [ADR-0069](adr/0069-external-run-contract.md)。本文是 webxui 及外部页面消费的
> run 契约；事件夹具在 [`tests/fixtures/runs/`](../tests/fixtures/runs/)。

## 1. 起跑文档快照

`GET /api/v1/runs/{id}/definition`（USER 档控制方法 `flow.runs.definition`，MCP
工具 `svcd.flow_run_definition`）只读返回该 run 起跑时冻结的 `flow/2.0` 文档：

```json
{
  "run_id": "run-...",
  "flow": "fixture.normal-pause",
  "version": "1.0.0",
  "revision": "<64 位 SHA-256 hex>",
  "definition": { "ir": "flow/2.0", "id": "fixture.normal-pause", "…": "…" }
}
```

- `definition` 是 `<journal-root>/<run>.flow.json` 的内容，与引擎实际使用的快照
  是同一份；入口表单、节点名与当前节点信息都从这里取，不读宿主当前的
  `flows/<id>.json`。
- `revision` 是快照文件字节的 SHA-256（与 flow 定义 revision 同一算法）。快照按
  规范 JSON 序列化写盘，所以经 PUT/编辑器写入的规范定义在未被改写时两者相等；
  手工写入的非规范格式定义即使内容等价，起跑快照的 revision 也可能不同。宿主
  之后更新或从磁盘删除该定义，快照与 revision 都不变。
- 快照缺失/损坏 fail closed（500），不会回退当前定义；未知 run 回 404；无 `flow`
  feature 的构建回 404。
- 运行详情/运行图（控制台的 `loadRunGraphDefinition` / `loadRunOrder`）已经改用
  这个端点，所以宿主改/删定义后已起 run 仍能渲染节点与暂停表单。

## 2. 同步校验错误

`POST /api/v1/runs/{id}/submit`、`approve`、`signal` 在 daemon 控制面先做同步
校验；失败立即回 4xx，不再由 worker 吞掉只留 202。统一错误信封是：

```json
{ "error": { "code": "invalid_input", "path": "/ok", "message": "类型必须是 \"boolean\"" } }
```

- 人工提交（`submit` 的 `values`）与 wait 显式表单（`signal` 的 `payload`）按
  [共享表单 schema 子集](editor-descriptor-contract.md) 校验；`path` 是相对提交值
  根的 JSON Pointer（根错误为空串），`message` 是字段级原因。`code` 固定
  `invalid_input`，HTTP 400。
- `wait_id` 未知或不属于当前暂停：HTTP 409，`error.code = "stale_wait"`，
  `error.path = "/wait_id"`。
- run 不在对应暂停态（例如对 `wait_input` 调 `approve`、run 已终止且令牌未知）：
  HTTP 409，`error.code = "not_paused"`，`error.path = "/wait_id"`。
- 请求体缺字段/类型不对：HTTP 400 `error.code = "bad_request"`，并带字段路径
  （`/wait_id` 或 `/values` 等）。
- 合法提交仍保持异步接受语义：HTTP 202 +
  `{ "run_id": "...", "accepted": true }`，随后通过 run 投影与 SSE 观察结果。
- 校验失败不写任何事件，run 与原暂停状态不变。

## 3. `wait_id` 幂等

判定只有一份（`src/flow/wait.rs`），HTTP/控制面与引擎共用：

1. `wait_id` 已在 `closed_waits`：重复投递，直接返回**当前 RunView**（HTTP 200，
   body 与 `GET /api/v1/runs/{id}` 相同）；不重执行、不要求暂停还在、即使 run 已
   推进到下一暂停或终态也成立。
2. run 处于对应暂停态且 `wait_id == 当前暂停令牌`：执行（合法提交 202）。
3. 其余：`stale_wait` / `not_paused`（4xx，结构化错误见 §2）。

首次提交获胜：同一 `wait_id` 后续即使带不同值也不执行。`closed_waits` 是「已消费
令牌」，重复消费是幂等成功；从未发出的令牌或不属于本 run 的令牌才是 `stale_wait`。

`approve` 同样遵守这套幂等与错误语义（gate 暂停的 `wait_id` 形如 `<node>#gate`）。

## 4. 应用 flow 固定 bindings

`flow/2.0` 顶层允许可选的 `bindings` 对象（与起 run 的 `bindings` 同一形状：
`{"<capability>@<major>": {"provider": "<service id>"}}`）：

- 加载期校验（`flow.bindings`）：必须恰好覆盖图里所有 `uses`，provider 非空。
- 有固定 `bindings` 的 flow（应用自带 flow）起 run 时 `POST /api/v1/runs` 可省略
  `bindings`；空对象 `{}` 也按固定绑定处理；带非空调用方 bindings 会 400（不再
  接受客户端另行指定）。实际固定的绑定写入 `run.queued.bindings` 的
  `requested_bindings`，并照常解析成 `run.bound`。
- 应用 flow 的 `uses` 形如 `<dep>.<cap>@<major>`，provider 是应用服务 id
  `<app>`；解析时该能力的契约版本取应用当前绑定的组件 manifest 版本（不是应用
  包自身版本），所以应用的版本号不受依赖组件主版本影响。
- `GET /api/v1/editor/descriptors` 对固定 bindings 的 flow 返回 `bindings: []` 与
  `fixedBindings`（文档里的固定映射）；描述符驱动的客户端按契约省略起 run 的
  `bindings` 或传 `{}`，不再把候选 provider 回填进去（见
  [editor-descriptor-contract.md](editor-descriptor-contract.md)）。
- 触发器起跑同样直接使用定义固定 bindings，不按 registry 唯一候选重猜。
- 没有固定 `bindings` 的普通 flow 维持现状：`bindings` 必填（无外部调用时为空
  对象），缺少或绑定不合法回 400；`svcd.*` 管理工具等解析规则不变。

## 5. 暂停 / 继续 / 取消

- `POST /api/v1/runs/{id}/pause`：只停新派发；已派发调用收尾后，下一个派发边界写
  `run.paused(reason = manual)`，只写一次。202 只表示请求接受，以 run 投影为准。
- `POST /api/v1/runs/{id}/continue`：只对 `paused(manual)`（以及 `paused(journal_limit)`
  的 compact 兼容路径）有意义；写 `run.resumed` 从暂停边界继续，已成功节点走 seed
  不重跑。
- `POST /api/v1/runs/{id}/cancel`：任何非终态 run（含 `parked`）落 `cancelled`；未结算的
  `started` 节点在投影里标 `cancelled`；当前暂停令牌进入 `closed_waits`。parked 的取消
  幂等且会关闭 pending RequestGroup、取消排队 Attempt、让活跃 Attempt 在 heartbeat 收到
  `cancel_requested`（见 §8）。重复取消已取消的 run 返回 202 且不写新事件。暂停在子 flow
  里时先级联取消子 run，再取消父 run；取消后父子都是终态。
- 视图字段：`pause_reason` 明确区分 `manual`、`wait_input`、`wait`、`gate`、
  `interrupted`、`journal_limit`；`child_run` / `child_wait_id` 只在父 run 暂停在
  子 run 上时出现（父 `wait_id` 是 `<child_run>#<child_wait_id>`）。`closed_waits`
  用于幂等判定。

## 6. 事件流与断线重放

`GET /api/v1/runs/{id}/events` 是 SSE，`id:` 是 journal `seq`：

- 无 `Last-Event-ID` 的新订阅者先收一帧 `event: snapshot`（当前 `RunView`），随后
  收快照之后的事件；终态 run 只收快照即可关闭。
- 带 `Last-Event-ID: <seq>` 的续传只补 `seq` 之后的事件，**不发 snapshot**；续传点
  已被 compact 删掉时退回全量重放并补新快照，不静默丢事件。
- 事件帧不带 `journal.truncated`（内部事件跳过，游标正常推进）。

## 7. 共享事件夹具

目录 [`tests/fixtures/runs/`](../tests/fixtures/runs/) 是两端共享的 run 事件序列
样例。每个文件的结构：

```json
{
  "name": "normal-pause",
  "description": "…",
  "sandbox": "default",
  "flows": [ { "ir": "flow/2.0", "…": "…" } ],
  "start": { "flow": "fixture.normal-pause", "bindings": {} },
  "steps": [ { "kind": "wait", "status": "paused", "reason": "wait_input", "view": "paused" } ],
  "runs": {
    "run-1": {
      "flow": "fixture.normal-pause",
      "events": [ { "v": 1, "seq": 1, "at": "…", "run_id": "run-1", "type": "run.queued", "payload": {} } ],
      "views": { "paused": { "status": "paused", "…": "…" }, "final": { "status": "succeeded" } }
    }
  }
}
```

- `events` 是 wire 事件的 journal 原样形状（`v`/`seq`/`at`/`run_id`/`type`/`payload`）；
  `views` 是 `GET /api/v1/runs/{id}` 的 `RunView`；`steps` 描述可重放的动作与期望
  （`wait` / `wait_node` / `fetch_child` / `expect_view` / `post`），动作期望写在
  `steps[].expect` 里（`status`、`error`、`body`、`view`）。
- 归一化约定：时间字段固定 `2026-12-16T00:00:00.000Z`；根 run id 为 `run-1`，子
  run id 由根派生（如 `run-1.s.1.child`）；`wait_id` 也随之归一化。事件顺序由
  `seq` 表达，不依赖时间戳。
- 场景：

| 文件 | 覆盖 |
| --- | --- |
| [`normal-pause.json`](../tests/fixtures/runs/normal-pause.json) | human 暂停 → 合法提交 → 完成 |
| [`invalid-submit.json`](../tests/fixtures/runs/invalid-submit.json) | 非法 human 与 wait 显式 schema 提交返回 400 + path，视图不动 |
| [`duplicate-wait-id.json`](../tests/fixtures/runs/duplicate-wait-id.json) | 重复 `wait_id` 幂等返回当前视图 |
| [`manual-pause-continue.json`](../tests/fixtures/runs/manual-pause-continue.json) | 操作员暂停（在飞收尾）→ 继续（不重跑） |
| [`cancel.json`](../tests/fixtures/runs/cancel.json) | 暂停中取消 → `cancelled` 终态与 `closed_waits` |
| [`subflow-pause.json`](../tests/fixtures/runs/subflow-pause.json) | 子 flow 暂停的父子事件与 `child_run`/`child_wait_id` |
| [`subflow-cancel.json`](../tests/fixtures/runs/subflow-cancel.json) | 取消父 run 级联取消子 run |
| [`disconnect-replay.json`](../tests/fixtures/runs/disconnect-replay.json) | `Last-Event-ID` 续传与新订阅快照（`replay` 字段） |

`tests/http/run_fixtures.rs` 对每个夹具起真实 daemon 重放 `flows`/`start`/`steps`，
断言事件、视图与夹具逐字段一致，并验证 `replay` 的 SSE 行为。

## 8. durable activity 的 run 契约（ADR-0083）

- 节点 `kind: "activity"` 使用 `uses` / `in` / `out` / `policy`（`timeout_secs` 与 `retry`
  两种策略）。首期只支持根 run 顶层平铺图：activity 在 region body 中加载期拒绝，在
  subflow/recursion 的子 run 中运行期以 `activity_nested_unsupported` 失败。旧八种节点与
  不含 activity 的 run 不产生 work 事件、永不进入 `parked`，行为与旧版本一致；新旧 flow
  定义可在同一宿主并存。
- 含 activity 的根 run 在等待 Worker/Request 时进入非终态 `parked`：`pause_reason` /
  `wait_id` 为空，activity 节点保持 `started`，图线程退出且不占 `flow_max_runs`。Worker
  槽由 `flow_worker_slots` 按 provider 单独限制。`RunView` 仍是 run 的控制面投影；
  `WorkView` 与 `RunView` 从同一 journal 重建，含 work 的 snapshot 写 `{run, work}`，不把
  完整 WorkView 放进列表帧。
- Worker 通过 `svcd.call` 的保留服务 `flow` 调用 `worker.register` / `worker.claim` /
  `worker.heartbeat` / `worker.finish`；它不注册成服务、管理工具或 flow target，按插件
  principal 授权（provider 必须等于插件 id）。session 是启动代次内的临时会话，daemon
  重启全部失效；claim 只授予 `binding.version` 与当前注册 provider 契约版本匹配的
  Attempt（不匹配保留排队，不切换 provider），每次 grant 递增 fence；相同 fence/payload
  重复 finish 幂等，`needs_input` 可原子携带一个 question/approval/gate RequestGroup。
- `flow.requests.list` / `get` / `answer` 是全局待办入口：operator 走控制通道，Worker
  插件经保留服务 `flow` 只能查询/回答自己 provider 的 WorkUnit；`recovery` 组只能由
  operator 裁决。索引由 work-bearing journal 重建（无第二套存储）；answer 以
  `submission_id` 幂等、整组一次校验/一次 commit，迟到/不一致答案拒绝。operator 的
  HTTP/CLI/MCP 入口为 `/api/v1/flow/requests*`、`flow requests|show-request|answer` 与
  `svcd.flow_requests_list|flow_request|flow_request_answer`；插件 principal 不能经
  `svcd.*` 管理工具访问，WebXUI Request/恢复 UI 在后续票接入。
- 恢复语义：只读/幂等失败（含 lease 丢失、worker 崩溃导致的租约过期、活动 `timeout_secs`
  到期与 Request 到期）在固定预算内自动重试并继承失败 Attempt 的输入/上下文快照；非幂等
  写的失败/lease 丢失/超时不自动重跑，而是打开 `recovery` RequestGroup（retry / fail /
  mark_success（显式 output，可 null）/ cancel）。取消后迟到的结果与答案不复活
  WorkUnit/run；daemon 重启对未结算 lease 记录一次 `attempt.lease_lost` 并按同一策略处理。
  完整语义与限制见 [flow-semantics.md](flow-semantics.md) §4.2。
