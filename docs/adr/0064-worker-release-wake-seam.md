# ADR-0064：worker 释放/唤起 seam——接口在仓库内，平台代理在仓库外

- 状态：已采纳（P5-B，#746；P4 接线，#726）
- 日期：2026-12-08

## 背景

edge / pc 档的部署方（桌面宿主、移动壳、平台代理）可以在空闲时**释放**执行 run
的进程，按需**唤起**一个新的。仓库需要回答两件事，其余不属于本仓库：

1. 现在杀进程会不会丢掉在飞的工作？
2. 起来之后要恢复哪些 run？

v4 的 run 状态以 journal 为权威（ADR-0055），暂停态跨进程可恢复（ADR-0061），
所以唤起不需要新状态机：打开 journal、从暂停或未决处继续，就是现有恢复路径。
释放只缺一条判定。

## 决策

- **接口只有两个方法**（`flow::worker::WorkerHost`）：
  `before_release(&[RunView]) -> Result<(), String>` 与 `after_wake() -> Result<(), String>`。
  平台代理在仓库外实现它；本仓库不写网络调用、空闲计时器或宿主进程管理。
- **释放是整体判定**：`release` 的回收集是「终态 + 暂停」；`running`/`queued`
  一律 blocked，且只要有 blocked 就一条都不释放。在飞调用的裁决属于恢复策略
  （ADR-0061 的 effect/idempotent 分流），释放不替它裁决，也不静默丢。
- **唤起只给清单**：`wake` 调用 `after_wake` 后返回 `resume` / `keep`，恢复本身
  由调用方用 `RunLog::open` + `engine::drive` 完成，和 daemon 重启同一条路。
- **`Standalone` 是仓库内唯一实现**：单机 / 离线部署没有外部状态，两个方法都是
  `Ok(())`。这证明离线可用是结构性的——本模块没有网络与平台代码。
- **单实现 seam 的例外**：`WorkerHost` 在生产路径上只有 `Standalone`，它存在是
  为了给仓库外平台代理一个固定接缝；这是 ADR-0057「干净重写、不预埋抽象」的
  例外，理由是本阶段 DEP-2 明确要求「释放/唤起接口存在，但不实现平台代理」。

## P4 接线（#726）

- daemon 启动恢复：重放未结束的 run 之前调用 `worker::wake(&mut Standalone, &views)`；
  `after_wake` 失败只告警，journal 仍是权威。
- daemon 关停：先 `worker::release(&mut Standalone, &views)`；blocked 只告警，
  daemon 照常退出，未结算的 run 走崩溃恢复。
- 因此 `flow::worker` 不再是 dead code，模块级豁免删除。

## 后果

- 平台代理要接这个 seam 时只实现两个方法，不碰引擎与存储；
- 释放语义不包含「等在飞结算」与「flush journal」：前者是调度器/准入的职责，
  后者是 `RunLog::commit` 的职责；
- 若将来 hosted 部署需要“先把状态外化再杀”，实现 `before_release` 即可，
  调用点已经存在。
