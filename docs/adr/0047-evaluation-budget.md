# 求值预算：按 run 计的 CPU 上界

## Decision

- 表达式求值（步骤 input/output mapping、`when`、`repeat.until`、值节点、完成通知映射）共享一份 **run 级** 工作量预算，三条上限都是配置项（`flow_` 段，省略取默认，超限即启动失败）：
  - `flow_max_eval_nodes`（默认 8,000,000，1..100,000,000）：访问过的表达式节点；
  - `flow_max_eval_walked_bytes`（默认 128 MiB，1..1 GiB；上限与 `flow_max_bytes_per_run` 对齐，armv7 的 `usize` 放不下 4 GiB）：`$reduce` 尺寸检查走过的序列化字节；
  - `flow_max_eval_scans`（默认 8,000,000，1..100,000,000）：数组元素扫描（单次求值的 `MAX_SCANS = 1,000,000` 继续独立生效）。
- 超限是 `implementation_error`（定义的问题，不可重试），detail 点名是哪一条预算。
- 预算按 **run** 计而不是按单次求值：求值同步跑在引擎线程上，一条流可以连续求值上百个节点，只给单次求值设上限挡不住整条 run。
- `$reduce` 的每轮尺寸检查（`json_bytes` 走全树）计入同一笔预算，所以「轮数 × acc 大小」的隐藏遍历也有上界。单轮的 `MAX_REDUCE_ACC_BYTES` 先判、再记账，更具体的错误不会被预算错误盖掉。
- 墙钟预算（`flow_max_run_secs`）保持既有语义，在 tick 边界检查；本决定**不**引入求值内部的墙钟中断。求值器按 ADR-0020 不读时钟，中断来自**计数**而不是时间——这样固定时钟的测试能确定地验证超限。run 内的求值总量有上界，所以 wall clock 最多被一个上界内的求值推迟；`stream.fold` 与基准走不带 run 预算的 `evaluate`，前者的边界是它自己的事件/字节上限。

## Consequences

- 引擎线程的最坏占用从「无界」变成「一个 run 的预算 + 其它 run 各自一份」；单次求值不再能无限占住 tick。
- 单次求值的 `MAX_SCANS` 与 run 级的节点 / 遍历字节 / 扫描量是四条互补的上界：前者挡一个表达式，后者挡「同一条流重复很多次」。
- 中断来自计数，所以不需要在求值里读时钟；代价是墙钟只能在求值边界生效（见 Decision 最后一条）。
- 节点预算按**实际访问**计：循环与嵌套 `$map` 会按条目数乘上去，默认的 8,000,000 覆盖到约「2×10⁴ 条 × 400 节点」的规模；再往上就是需要拆流的规模。
- acc 大 + 轮数多的 `$reduce` 会被 walked 预算拒绝，即使单轮 acc 仍在 `MAX_REDUCE_ACC_BYTES` 之下。这是有意的收紧：那正是原先账外的隐藏成本。
- 流式 `stream.fold` 的求值不在 run 的预算里（它的回调不持有 `ActiveRun`），仍由 `max_events` / `max_bytes` / `MAX_STREAM_VALUE_BYTES` 约束。要统一得先把 run 的计数传进事件 sink。
- 默认值来自时延经验（正常单次映射是千级节点）而不是别的上限推导：从「语言允许的最大值」推导预算会自指——合法的不会被拦，调大调用预算时还会自动放大。调大这三条意味着接受更长的 tick 占用；错误信息带生效值，撞上限时先看是不是该拆流。
- `flow_max_steps_per_run` 仍然只数调用；值节点不计它，值节点的成本由本预算承担。

> **2026-12-09 #792 修订（不改上面的历史决策）**：v4 由 #792 改为
> `flow_eval_max_*`（`flow_eval_max_ops` / `flow_eval_max_collection_items` /
> `flow_eval_max_reduce_bytes`），默认值沿用 v4 原先写死的 100,000 步 / 1,000 项 /
> 1 MiB，并与 `platform::settings`、`expr::Limits` 共用同一份常量。它们与本节旧的
> run 级 `flow_max_eval_*`（默认 8,000,000 节点 / 128 MiB / 8,000,000 扫描，随 v1
> 执行器删除）不是同一组键，语义与数值都不同；旧键仍按「已删除键」拒绝。本 ADR
> 保留当时的决策与理由，供追溯。
