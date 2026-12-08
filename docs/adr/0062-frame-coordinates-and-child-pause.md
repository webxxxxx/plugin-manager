# 帧坐标与子 run 暂停：按前缀播种，父 run 携带 child 引用

## Status

Accepted（2026-12-08），实施于 #731。承接
[ADR-0061](0061-human-wait-and-recovery.md) 的暂停/恢复口径，并复用
[#730](https://github.com/webxxxxx/plugin-manager/issues/730) 的 recursion 帧前缀。

## Context

P3（#725）只让根图与 `sequence`/`parallel` region body 里的暂停可恢复：

- `map` / `loop` / `recursion` 的 body 会在同一个节点 id 上重复执行，
  `RunView` 只保留最新一次结果，恢复会拿错 item/round/frame 的输出，所以在
  run 起点拒绝；
- `subflow` 目标 flow 含暂停节点时也拒绝：子 run 的暂停没有向父 run 传播的
  通道，父 run 会把「子 run 停着」误当成「子 run 已完成」。

#730 已经给 recursion body 的事件 id 加了帧前缀（`<node>#<round|frame>/<id>`），
但执行/恢复仍按整图重跑，没有按帧复用结果。

## Decision

### 1. 帧坐标 = 事件 id 前缀

沿用 `frame_prefix` / `frame_event_id`：

- `map` body：`<region>#<item index + 1>`；
- `loop` body：`<region>#<round + 1>`；
- `recursion` iterate：`<recursion>#<round + 1>`；recurse：`<recursion>#<depth>`；
- 嵌套时叠加外层前缀（`loop#2/map#1/ask`）；
- `sequence`/`parallel` body 不新增前缀（一次调用一条路径）。

事件 id 是 journal 里的坐标；`logical_node_id` 去掉最后一段前缀后回到图里的
节点 id。

### 2. 每个帧只播种自己的事件

`seed_for_prefix(view, Some(prefix))` 只取该前缀的已结算节点，键还原成逻辑 id；
`node_scope(view, prefix)` 给 `human.out` 这种在引擎外求值的映射用，取当前帧 +
祖先帧，同 id 以最近的帧为准。

`run_body` 用当前 `event_prefix` 播种，不再需要 `iterative_depth` 这种
「迭代 body 一律不 seed」的开关。效果：

- 恢复时第 1 轮/第 1 项的已结算节点直接复用，不重新派发；
- 只有暂停所在帧的未结算节点会继续执行；
- loop 的 `/state`、recursion 的 measure/next/combine 都从帧内已结算输出
  重新推导，结果与崩溃前一致。

### 3. 暂停令牌带帧前缀，gate 批准按逻辑节点

`human` / `wait` 的 `node`、`wait_id` 用帧限定的事件 id
（`loop#2/ask` / `loop#2/ask#1`）；提交/信号/超时都落在这一帧上。

gate 例外：它在派发前暂停、没有 `node.started`，批准是「该节点以后不再停」的
逻辑属性，所以 `run.paused.node` / `wait_id` 用逻辑 id（`g` / `g#gate`），
`RunView.approved` 按逻辑 id 记；loop 第 2 轮及之后不再暂停。

### 4. 子 run 暂停：父 run 带 child 引用

`RunPaused` / `RunView` 增加：

- `child_run`：子 run id；
- `child_wait_id`：子 run 的暂停令牌。

父 run 的 `run.paused`：

- `node`：父 subflow 的事件 id（稳定）；
- `wait_id`：`<child_run>#<child_wait_id>`（非 interrupted），interrupted 为 `None`；
- `reason` / `form` / `deadline_ms` / `signal` 从子 run 的暂停复制；
- 子 run `paused(interrupted)` 时父也 `interrupted`，父 API 的 `node` 仍是
  subflow 节点，裁决路由到子 run 里第一个 in-flight 节点。

child run id 是 `<parent run>.<父 subflow 帧事件 id>.<attempt>.<flow>`；父事件
id 里的 `/` 进文件名前编码成 `%2F`，所以 `map#2/s` 与 `map#3/s` 是两条不同的
child run，不会互相复用终态。

`drive` 看到 `paused` 且 `child_run` 时先驱动子 run：

- 子 run 终态 → 父补 `run.resumed`，重新执行父图；
- 子 run 仍暂停 → 暂停信息变化时父写一对 `run.resumed` + `run.paused`（没有
  派发），否则原样返回。

提交/批准/信号/裁决在父入口检查到 `child_run` 后打开子 journal、调用子 run
的同名入口，再驱动父 run；嵌套子流逐层路由。

### 5. 恢复父图时复用同一条 child

父 run 补 `run.resumed` 时，投影把「父节点 attempt + child_run」记进
`RunView.children`。父图重新执行到该 subflow 节点时：

- 节点仍是 `started` 且 attempt 与记录一致 → 不再写新的 `node.started`，
  直接用同一条 child run id 驱动子 run；
- 节点结算（succeeded/failed）时删除记录；
- 新 attempt 的 `node.started` 也会清掉旧记录。

否则 `node.started` 的 attempt 会 +1，child run id 跟着变，恢复时又开一条新
子 run，把暂停当成第一次进入。

### 6. 取消级联

父 run 取消时，沿 `child_run` 链逐层写 `run.cancelled`（最多 64 层），最后才
写父 run。子 run 自己取消不反推父 run（父 subflow 节点按失败语义收口）。

### 7. 边界

- 跨 flow 递归组（`contract.recursion` 成员）里的暂停仍拒绝：组的
  calls/measure 计数不落 journal，子 run 暂停后无法恢复父组上下文。检查会
  跟随 subflow 目标递归搜索（按 `(id, version)` 去重防环），不只看直接目标。
- 子流目标里的暂停现在支持；`subflow.policy` 的 timeout/retry 执行仍归 #732。
- HTTP/CLI 的 submit/signal/recover 投影、真实 transport 归 P4（#726）。

## Alternatives

- **把 item/round 写进新的 `node.started` 字段而不是 id 前缀**：事件 schema
  与所有按 id 查视图的代码都要改；#730 已经选了前缀，扩展它最小。
- **父 resume 时直接结算 subflow 节点**：`out` 映射需要父帧/上游值，节点在
  `started` 里没有保存这些；重跑节点并复用 child 更省状态。
- **父 restart 时让子 run 重新从 attempt 1 跑**：已结算帧不会重放，但
  child run id 会撞 journal；`children` 映射避免这一点。
- **子 run 暂停时父也新建一个 child run**：会重复子 run 的已执行部分。

## Consequences

- `RunView` 多一个 `children` 映射（可重放、随 snapshot 持久化）；
- 所有 body 事件 id 带帧前缀，断言要按帧 id 查（#731 已更新现有测试）；
- `prepare` 不再拒绝迭代 body 里的暂停；跨 flow 递归组仍拒绝；
- 运行面板显示子 run id 与令牌，动作仍走父 run 的 transport。
