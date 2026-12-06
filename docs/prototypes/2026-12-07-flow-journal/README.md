# flow journal 崩溃恢复原型（PROTOTYPE）

一次性 spike，回答 [#673](https://github.com/webxxxxx/plugin-manager/issues/673) 的问题：

> G2 的「journal 唯一权威 + 周期 snapshot」在 3 步 + loop 的 flow 上，能不能在
> kill -9 后从日志重建并继续？事件数、字节数、fsync 成本、恢复时间，与现有
> 「每 step 一个 checkpoint」差多少？

**这不是生产代码，也不是 UI 原型。** 问题在持久化/崩溃，所以用真实子进程、
真实 `fsync`、真实 kill，而不是浏览器里的状态机。数字只代表这台 Windows 机器
上的量级，不是基准。

## 运行

```sh
python docs/prototypes/2026-12-07-flow-journal/journal_proto.py
# 或指定 loop 项数
python docs/prototypes/2026-12-07-flow-journal/journal_proto.py --items 1000
```

默认把数据写到仓库内 `target/proto-journal/`（git 忽略），并在同目录生成
`findings.md`。父进程启动子进程，子进程在指定崩溃点写 `ready` 后等父进程
`TerminateProcess` / `SIGKILL`；随后父进程只读 journal / checkpoint 重建状态。

## 覆盖的场景

| 场景 | 崩溃点 | journal 预期 | checkpoint 预期 |
|---|---|---|---|
| `queued` | `run.queued` 后 | 重新入队 | 从 queued 恢复 |
| `dispatched` | 非幂等写 `step.dispatched` 后、完成前 | 未知写 → 暂停同一 run | 从上一个 step 重跑，丢掉在飞 step |
| `completion` | `step.completed` 后、`step.settled` 前 | 应用完成，继续 | 从上一个已落盘 step 重跑 |
| `paused` | loop 后、c 前 `gate.paused` | 恢复 paused | gate 状态不在 checkpoint 里，重跑 c |
| `loop` | loop 第 0 项 dispatch 后 | 从该项重试（读/幂等） | loop 整段未落盘，从 0 重跑 |

## 结论（200 项 loop，单机 Windows）

| 指标 | journal-event | journal-tick | checkpoint |
|---|---:|---:|---:|
| 事件 / journal | 809 / 132 KB | 809 / 132 KB | 0 |
| snapshot | 35 KB | 35 KB | — |
| checkpoint | — | — | 7.7 KB |
| fsync（paused 场景） | 403 / ~197 ms | 13 / ~5.7 ms | 3 / ~3.5 ms |
| 恢复耗时 | ~2.7 ms | ~2.1 ms | ~0.4 ms |
| 崩溃丢失进度 | 0 | 0 | 200 项（loop） |

1000 项 loop 的规模（`--items 1000`）：

- journal-event：4009 事件 / 660 KB，snapshot 815 KB，fsync 2003 次 / ~955 ms，恢复 10.3 ms；
- journal-tick：事件/字节相同，fsync 63 次 / ~32 ms，恢复 10.2 ms；
- checkpoint：38 KB / 3 次 fsync，但 loop 中途崩溃丢失 1000 项。

**可行性结论**：journal + snapshot 能重建并继续，恢复时间在 10 ms 量级；
代价是写入放大。naive 的「每 100 事件存全量 loop outputs」在 1000 项时 snapshot
比自己还大，必须改。

## 按位存储可以吗？

可以，但要分清「bitmap 存状态」和「journal 存事件」：

- **journal 不要按位**。事件要可读、可演进、可 grep；JSONL 的 165 B/事件不是瓶颈。
- **snapshot 的 loop 状态可以按位**：1000 项目前 JSON 状态约 8 KB；2 bit/item
  （pending/running/done/failed）是 250 B，乘以 40 次 snapshot 约省 310 KB。
- **bitmap 救不了 outputs**：同一次 snapshot 的 outputs 约 14.9 KB；1000 项 × 40 次
  约 600 KB。真正的优化是「snapshot 不存 per-item outputs」，或只在 step 边界
  snapshot，让 journal replay 承担 item 级恢复（1000 项 replay 10 ms）。
- 结论：v1 先做 **step 边界 snapshot + 紧凑状态**；如果确实需要 mid-loop
  snapshot，再加 2-bit bitmap（snapshot schema 版本化，不复用 journal 格式）。

## fsync：event 还是 tick？

两种都可以配置，语义不同：

- `event`：每个关键事件 fsync；最稳，1000 项 loop 约 955 ms。
- `tick`：同一 tick 的关键事件先 append、最后 commit 一次；commit 必须发生在
  `invoke` / ack 之前。1000 项 loop 从 2003 次降到 63 次，约 32 ms；事件与恢复结果
  不变（崩溃只丢未 commit 的尾部，恢复看到一致前缀）。
- 推荐 `flow_journal_fsync = event | tick`；默认 `tick`，`event` 留给测试、排查和
  tiny 档的保守配置。不要加「按时间间隔 fsync」——没有明确 commit 边界，崩溃窗口
  不可解释。

## 对 T1 / ADR-0055 的输入

1. **snapshot 不要复制 loop 输出数组**：优先只在 step 边界 snapshot；如果需要
   mid-loop snapshot，用紧凑状态（状态位 + output 引用），不要每 100 事件复制全量
   outputs。状态位可以按 2 bit/item 打包，但这是二级优化。
2. **事件可以变薄**：每个 item 现在写 `admitted + dispatched + completed +
   settled` 四条；`completed` 与 `settled` 可合并、`item admitted` 可省，按 2 条/
   item 可再降一半。
3. **fsync 可配置**：`event` 保底，`tick` 提吞吐；tick 的 commit 边界必须是
   「append 完本 tick 的 intent → fsync → 再 invoke」。
4. **gate 的 fsync 需要补**：`gate.paused` / `gate.approved` 不在 G2 Q5 的强制
   fsync 列表里。原型是进程崩溃（页缓存还在），能读回；断电/系统崩溃会丢，
   恢复时可能绕过审批。T1 要把它们补进 fsync，或暂停前先 snapshot。
5. **checkpoint 的差距是精度，不是速度**：checkpoint 更小更快，但 loop 中途
   崩溃会整段重跑；journal 用体积换「不重复副作用」。

## 不覆盖

- 真实 `orchestrate` 引擎、插件调用、事件流、取消、通知；
- 真实 Rust 文件 I/O 与 Windows `rename`/`sync_all` 的边界；
- 断电（只 kill 进程，页缓存仍在）；
- 多 run 并发、目标并发、预算与背压。

这些留给 T1 的实现与测试矩阵。
