# 外部编辑器消费的 run 契约：起跑快照、同步校验错误、wait_id 幂等统一

## Status

Accepted（2026-12-15）。规格见 [webxui#135](https://github.com/webxxxxx/webxui/issues/135)；实施见 #953。本文对外明确了 ADR-0061 §3 的幂等语义。

## Context

WebXUI 运行界面需要按 run 的冻结定义渲染入口表单/节点信息，需要提交失败能定位到字段，需要重试幂等。现状：

- 提交校验失败被 worker 吞掉：HTTP 返回 202、run 原地暂停、无错误事件；
- HTTP 层对旧 wait_id 返回 409，与 ADR-0061 的引擎幂等不一致；
- 起跑文档快照只在磁盘/恢复路径使用，没有对外读取口；
- 应用自有 flow 的 bindings 起 run 时需要客户端显式传。

## Decision

1. 对外只读暴露 run 的起跑文档快照（pinned doc）及 revision；宿主当前 flow 变更/删除不影响已起 run。
2. `submit`/`approve`/`signal` 的输入校验错误同步返回 4xx + `{code, path, message}`（human 子集、wait 显式 schema 等），不再吞掉只留 202；合法提交保持异步接受语义（202）。
3. 同一 `wait_id` 的重复提交按 ADR-0061 幂等返回当前视图；未知/已过期令牌给明确错误；HTTP 与引擎语义统一（修正当前 HTTP 对旧令牌一律 409）。
4. 应用自有 flow 的 bindings 固定随定义，起 run 不需客户端传；普通 flow 维持现状。
5. `paused(manual)` / 继续 / 取消的对外语义与事件视图对齐：暂停只停新派发、在飞调用收尾；继续不重跑已完成节点；取消终态且级联子 run；`paused(manual)` 与 `paused(wait_input/wait/gate)` 可区分。
6. `wait` 的 `for.signal` 节点支持可选显式 `form.schema`（复用 human 子集），声明后校验 signal payload；未声明沿用推导的 `signal_schema`（schema 子集与校验在 #951 落地，本契约消费其校验错误）。

## 实施落地（#953）

- 只读快照：`GET /api/v1/runs/{id}/definition`（`flow.runs.definition` /
  `svcd.flow_run_definition`），返回 `{run_id, flow, version, revision, definition}`；
  `revision` 是快照文件字节的 SHA-256。
- 错误形状：沿用 HTTP 错误信封，字段放在 `error` 内，即
  `{ "error": { "code": "invalid_input", "path": "/ok", "message": "…" } }`；
  输入校验失败 400，`stale_wait` / `not_paused` 409；合法提交仍 202；重复 `wait_id`
  回 200 + 当前 RunView。判定统一在 `src/flow/wait.rs`，HTTP 与引擎共用。
- 固定 bindings：`flow/2.0` 顶层可选 `bindings`；加载期校验必须恰好覆盖所有 `uses`
  （`flow.bindings`），起 run 可省略客户端 bindings，非空客户端 bindings 被拒绝。
- 共享夹具：`tests/fixtures/runs/*.json`（正常暂停、非法提交、重复 wait_id、暂停/继续、
  取消、子 flow 暂停/级联取消、断线重放），由 `tests/http/run_fixtures.rs` 驱动真实
  daemon 校验；字段与归一化约定见 `docs/run-contract.md`。

## Consequences

- 提交接口的 4xx/幂等行为变化会影响现有调用方，需在发布说明写清；控制台/编辑器按新语义处理；
- 事件序列 fixture 两端共享；webxui 侧 reducer 按该契约实现；
- 应用自有 flow 的 bindings 由定义承载，起 run 不再接受/要求客户端另行指定。
