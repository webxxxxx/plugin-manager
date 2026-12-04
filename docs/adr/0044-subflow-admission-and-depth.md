# 子流准入与深度

## Status

Accepted（2026-12-05）。落地 #573 的准入与深度决策，实现见 #589 / #590。

## Context

子流就是「step 的 target 是另一条 flow 的入口能力」（ADR-0011：复合服务与普通
服务不可区分）。落地父子记录（#589）后，两个问题浮出来：

- `flow_max_runs` 原本数**所有**并发 run。父 run 调子流时父子同时占名额，
  `flow_max_runs = 1` 下父 run 永远等不到子 run 的完成回调——必然超时。
- 调用链深度没有上限；注册表里一串互相调用的 flow 可以让一次入口调用展开成
  很深的 run 树，加载期却看不出来。

## Decision

**`flow_max_runs` 只数根 run；子流调用链的静态深度上限 8。**

- 根 run = 无 `parent_run` 的 run（能力入口、手动、定时）。准入的并发计数只看
  根 run；子 run 不占这条名额。
- 子 run 仍受 `flow_queue`（满队列回 `busy`，可重试）与每流上限
  （`flow_runs_per_flow` / `flow.limits.max_runs`）约束——同一子流被多个父并发
  调用时仍会串行。
- 加载期沿「step.target 是另一条 flow」的边算最长链（根 = 0 条边）；> 8 →
  `flow.limit`，detail 带链（如 `a -> b -> c ...`）。常量 `MAX_FLOW_DEPTH = 8`
  在 `check/budget.rs`，不加配置键；计算在环检测之后（先删环）。
- 不设树总预算：每条 run 仍是自己的 1024 步 / 8 MiB / 墙钟；父为一次子流调用
  付 1 步。
- 失败、取消、父子记录三张表见 [docs/flow-subflows.md](../flow-subflows.md)。

## Consequences

- `flow_max_runs` 的对外语义从「并发 run 总数」变成「并发根 run 数」。README、
  `svcd.conf.example`、`config_doc` 的文案同步改写；控制台展示同名键时按根 run 解释。
- 旧行为下的「父等子占满名额」死锁消失；子流树再深也不会因为全局名额饿死。
- 深度 9 的调用链在加载期被拒，错误信息能直接看出是哪条链；已有的环检测仍先报
  `flow.edge`。
- 不做：树总预算、深度配置键、跨节点编排。

## Considered options

- **让子 run 也计数**：等于保留死锁，或者在父子之间做名额借用/优先级——复杂度
  远超收益。
- **根 run 也计入子 run 的队列**：会让子流调用在父已持名额时排队到超时。
- **深度做成配置键**：一个纯静态的图上限没有运行期调参需求；写死 8 更容易解释。
- **运行期树预算**：父 run 的步数预算已经覆盖一次调用的成本；按树累计会把
  失败定位变模糊。
