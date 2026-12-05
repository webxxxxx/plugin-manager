# 失败权威：`on_error` 是唯一的失败开关

## Decision

- 一条 run 失败，当且仅当**入口步骤失败，或任一 `on_error: "fail"` 的步骤失败**。入口只决定 run 的返回值是哪个步骤的输出，不再决定 run 的成败。
- `on_error: "continue"` 是唯一让失败不传播到 run 的方式；失败步骤仍记 Failed、输出仍缺席、下游 join 仍按 Failed 判、`partial` 仍为 true。
- 入口步骤仍不得使用 `continue`：入口失败若被容忍，调用方会拿到 `null` 答案而不自知，等于用成功掩盖缺失的值。
- run 的失败类别与 detail 取「按步骤 id 排序的第一个 `fail` 失败步骤」的失败；入口被跳过时不再只写 `entry step was skipped`，而是聚合各前驱的结局（`a=skipped, b=failed(timeout)`）。
- `partial` 仍是记录标志而不是终态；`succeeded + partial` 的子 run 对父步骤仍是 `succeeded`（[flow-subflows](flow-subflows.md)）。

## Consequences

- 同一行 `on_error` 在所有流里含义一致：加不加 `capability` 块不改变其它步骤的失败语义。此前的实现让入口成功赦免一切 `fail`，属于「动作在远处」，且与 #569 的决议矛盾。
- 依赖「入口成功即可」的既有流必须给容忍的分支补 `on_error: "continue"`。迁移是显式的，而且写在失败真正发生的那一步。
- `flow.resume` 能重跑「入口成功但某步失败」的 run：失败步骤与它的下游都还在，checkpoint 有落点。
- 入口被跳过只剩两种成因：`when` 为假，或前驱全部 skipped。前驱 failed 的情形已经由失败权威处理，不会再被「entry was skipped」掩盖。
- 调用方无法从 `tools/call` 的 reply 里看到 `partial`；需要区分「部分成功」的流，必须让入口的输出映射自己带上这个判据。
