# flow journal 崩溃恢复原型：结果

日期：2026-12-07 01:37:10；loop items=200。
这是 `PROTOTYPE` 生成的数字，用来回答「journal + snapshot 是否可行」，不是生产基准。

| 场景 | 引擎 | 事件 | journal B | fsync | fsync ms | snapshot B | checkpoint B | 恢复 ms | 丢失进度 | 恢复动作 |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|
| queued | journal | 1 | 143 | 1 | 1.85 | 0 | 0 | 0.30 | 0 | requeue |
| queued | checkpoint | 0 | 0 | 1 | 1.19 | 0 | 3792 | 0.28 | 0 | requeue |
| dispatched | journal | 4 | 461 | 2 | 1.93 | 0 | 0 | 0.29 | 0 | pause_unknown_write |
| dispatched | checkpoint | 0 | 0 | 1 | 1.02 | 0 | 3792 | 0.40 | 1 | rerun_from_start |
| completion | journal | 5 | 645 | 3 | 2.57 | 0 | 0 | 0.32 | 0 | continue |
| completion | checkpoint | 0 | 0 | 1 | 2.08 | 0 | 3792 | 0.29 | 1 | rerun_from_start |
| paused | journal | 809 | 131936 | 403 | 197.47 | 35202 | 0 | 2.43 | 0 | restore_paused |
| paused | checkpoint | 0 | 0 | 3 | 3.60 | 0 | 7777 | 0.50 | 0 | rerun_c_gate_state_lost |
| loop | journal | 9 | 1182 | 4 | 4.71 | 0 | 0 | 0.32 | 0 | retry_unknown_read |
| loop | checkpoint | 0 | 0 | 2 | 2.17 | 0 | 3799 | 0.38 | 200 | rerun_loop_from_start |

## 读法

- `journal` 是 G2 模型：journal 唯一权威，事件到 step/attempt/item；
`snapshot` 每 N 条事件落一次，恢复时 replay 尾部。
- `checkpoint` 是对照组：每 step 结算后落一个全量 JSON；loop 中途崩溃时
最后一个 checkpoint 仍在 loop 之前，因此丢失整段 loop。
- `dispatched` / `completion` 场景模拟非幂等写：journal 能识别「有 intent、
无 result」并暂停同一 run；checkpoint 只能从上一个已完成 step 重跑。
- `paused` 场景：journal 恢复 `paused`；checkpoint 只有 a/loop 的落盘，c 前
的暂停状态不在 checkpoint 里。
- 数字是单机文件系统上的量级参考；fsync 受磁盘、杀进程时机影响，不做绝对结论。
- snapshot 现在每 N 条事件存全量 loop outputs；1000 项时 snapshot 比 journal 还大。
  T1 应改成紧凑状态（状态位 + output 引用），或只在 step 边界 snapshot。
- 每个 item 现在 4 条事件（admitted/dispatched/completed/settled）；completed 与
  settled 可合并，item admitted 可省，事件数还有约一半空间。
- gate.paused / gate.approved 不在 G2 Q5 的强制 fsync 列表里；进程崩溃不丢页缓存，
  断电会。T1 要补 fsync，或暂停前先 snapshot，否则恢复可能绕过审批。
