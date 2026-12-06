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

| 指标 | journal + snapshot | checkpoint |
|---|---:|---:|
| 事件 | 809 | 0（只有 JSON 快照） |
| journal | 132 KB | — |
| snapshot | 35 KB | — |
| checkpoint | — | 7.7 KB |
| fsync 次数（paused 场景） | 403 | 3 |
| fsync 总耗时 | ~197 ms | ~3.6 ms |
| 恢复耗时 | ~2.4 ms | ~0.5 ms |
| 崩溃丢失进度 | 0 | 200 项（loop） |

1000 项 loop 的规模（`--items 1000`）：

- journal 4009 事件 / 660 KB；snapshot 815 KB；fsync 2003 次 / ~1005 ms；恢复 10.8 ms；
- checkpoint 38 KB / 3 次 fsync，但 loop 中途崩溃丢失 1000 项。

**可行性结论**：journal + snapshot 能重建并继续，恢复时间在 10 ms 量级；
代价是写入放大。naive 的「每 100 事件存全量 loop outputs」在 1000 项时 snapshot
比自己还大，必须改。

## 对 T1 / ADR-0055 的输入

1. **snapshot 不要复制 loop 输出数组**：snapshot 只存 step 状态、loop 状态位和
   output 的 `sha256` 引用；全量输出在 blob/journal。或者干脆只在 step 边界
   snapshot，让 journal replay 承担 item 级恢复（原型 1000 项 replay 仅 10.7 ms）。
2. **事件可以变薄**：每个 item 现在写 `admitted + dispatched + completed +
   settled` 四条；`completed` 与 `settled` 可合并，`item admitted` 可省，按 2 条/
   item 可再降一半。
3. **fsync 必须按 tick 批量**：原型每个 `dispatched/completed` 都 fsync，
   1000 项约 1 s；按并行度/批量摊薄后才适合 server 档。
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
