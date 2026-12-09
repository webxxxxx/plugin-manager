# flow 参数 / 语义 / 嵌套 / 恢复 测试矩阵

> 票 #819。本文件盘点 flow v4 的**节点参数、边参数、运行语义、限制、恢复、
> prune/blob、嵌套结构**七个维度各自由哪条测试覆盖；空白的补表驱动测试。
> 断言口径：结果用精确值，恢复用 `paused` 原因/坐标、`attempts` /
> `node.started` 计数与 child run id；拒绝类断言具体 `class` / issue code /
> `EngineError` 变体。

## 0. 覆盖策略与图例

- **覆盖策略**：全笛卡尔不可行（节点字段 × 边取值 × 恢复点 × 保留策略是组合
  爆炸）。采用 **pairwise（每个维度两两组合至少一格）+ 高风险全组合**：
  - 高风险全组合 1：嵌套结构（N1–N9）× 暂停/崩溃恢复（human / wait /
    interrupted / journal_limit）；
  - 高风险全组合 2：嵌套结构 × prune/blob（N12–N16）；
  - 高风险全组合 3：限制（`contract.limits`、递归深度、journal 上限）在暂停点
    附近先于/后于 prune 发生的顺序。
- **图例**：`现有` = #819 之前已有、矩阵直接引用；`新增` = 本票新增；`不支持`
  = 参数存在但 v4 不执行/未定义，附依据与拒绝测试。没有“未知/待补”格。
- 文件路径省略公共前缀：`engine/` = `src/flow/engine/`，`tests/http/` 为 HTTP
  集成；`flow_nesting` = `tests/http/flow_nesting.rs`。

**实际 pairwise 样本**（全笛卡尔不可行；下面是按高风险优先实际落地的组合，
不是只写策略声明）：

| 组合 | 测试 | 断言要点 |
|---|---|---|
| task `retry + timeout` | `engine/tests.rs::retry_and_timeout_policies_compose_on_one_task` | 两次派发都拿同一 timeout deadline；瞬态失败重试后成功 |
| edge `port + join(quorum) + when` | `engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results`（第 5 个子例） | 三条入边中 1 条 when=false，quorum(2) 只数 armed 边后仍准入 |
| `map + subflow + prune` | `engine/nesting_retention_tests.rs::a_map_of_subflows_prunes_parent_items_not_child_runs` | 父 map item 输出被 `loop_items=none` 释放；子 run blob 仍可读 |
| `nested loop + loop_items=failed` | `engine/nesting_retention_tests.rs::n15_a_shared_digest_survives_until_every_nested_reference_is_pruned` | 同一 digest 被内外 item 引用；失败 item 保留、其余 prune 后文件仍在 |
| 嵌套结构 × 恢复 | N1/N5/N6/N8 的暂停→重开→继续用例 | 帧前缀/child run id 不变；已完成节点 started=1 |
| 限制 × 暂停/prune 顺序 | `engine/nesting_retention_tests.rs::n14_prune_committed_before_the_parent_settles_recovers_without_null`；`journal_limit_tests.rs::a_settled_iteration_prunes_before_the_boundary_pauses` | 先包装结算→prune→边界暂停；重开不产生 Null |

- 新增文件：`engine/nesting_tests.rs`（N1–N10 引擎）、
  `engine/nesting_retention_tests.rs`（N12–N16 引擎）、
  `engine/parameter_matrix_tests.rs`（参数/边/限制表驱动）、
  `tests/http/flow_nesting.rs`（真实 daemon）。前三个模块由
  `engine/tests.rs` 用 `#[path]` 声明（避免 `engine/mod.rs` 生产行预算增长），
  所以完整测试名是 `flow::engine::tests::nesting_tests::…` /
  `flow::engine::tests::nesting_retention_tests::…` /
  `flow::engine::tests::parameter_matrix_tests::…`；按文件过滤用 `flow::`。

## 1. 节点参数维度（`src/flow/doc.rs` 逐字段）

### 1.1 `task`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `uses` 解析到唯一 provider | `engine/tests.rs::run_start_resolves_bindings_and_persists_them`；`engine/scheduler_tests.rs::a_task_calls_the_router_and_maps_the_reply` | `run.bound` 持久化 provider；节点输出映射精确 | 现有 |
| `uses` 缺失/未注册 | `engine/tests.rs::a_missing_binding_fails_before_any_event`；`engine/tests.rs::an_unregistered_provider_does_not_fall_back_to_a_default` | 在任何事件前拒绝，run 留 `queued` | 现有 |
| `uses` 主版本必须整数 | `validate.rs::uses_must_carry_an_integer_major` | issue 指向 `uses` | 现有 |
| `in` 表达式 | `engine/scheduler_tests.rs::a_task_calls_the_router_and_maps_the_reply`；`engine/tests.rs::a_permanent_failure_is_not_retried_even_with_a_retry_policy` | 派发入参是求值后的对象 | 现有 |
| `out` 映射 / `reply` 作用域 | `engine/scheduler_tests.rs::a_task_calls_the_router_and_maps_the_reply`；`engine/tests.rs::the_same_ir_runs_against_a_different_provider_unchanged` | 映射值精确；`/reply` 只在映射里可见 | 现有 |
| `policy.timeout_secs` 传递 | `engine/tests.rs::the_timeout_is_passed_to_the_provider_as_a_deadline` | provider 收到绝对 deadline | 现有 |
| 返回时已过 deadline | `engine/tests.rs::a_call_that_returns_after_its_deadline_fails_as_timeout` | 失败 class=`timeout` | 现有 |
| `policy.timeout_secs = 0` 拒绝 | `validate.rs::a_zero_timeout_is_rejected` | 加载期 issue | 现有 |
| `policy.retry.attempts` | `engine/tests.rs::a_transient_failure_is_retried_until_success`；`engine/tests.rs::a_permanent_failure_is_not_retried_even_with_a_retry_policy` | 瞬态重试、永久失败不重试；attempts 递增 | 现有 |
| `policy.retry.backoff_ms` | `engine/tests.rs::retry_backoff_waits_on_the_clock`；`policy.rs::retry_attempts_and_backoff_are_compiled` | FakeClock 精确前进 | 现有 |
| `policy.cache` 命中/过期 | `engine/tests.rs::a_cached_reply_skips_the_dispatched_provider`；`engine/tests.rs::a_zero_ttl_cache_expires_immediately`；`policy.rs::a_cached_value_expires_at_its_deadline` | provider 调用次数 / 时钟边界 | 现有 |
| `policy.cache` + 写 | `policy.rs::caching_a_write_is_rejected` | 策略编译拒绝 | 现有 |
| `policy.gate` | `engine/tests.rs::a_gate_policy_pauses_the_run`；`engine/pause_tests.rs::a_gate_pauses_before_dispatch_and_approves_once` | 派发前暂停、批准一次；批准后不重停 | 现有 |
| `policy.stream = collect` | `engine/tests.rs::stream_collect_replaces_the_reply_with_the_chunks`；`stream.rs::collect_gathers_chunks_into_an_array` | 分片聚合为精确数组 | 现有 |
| `policy.stream = fold` | `engine/tests.rs::stream_fold_sums_the_chunks`；`stream.rs::fold_sums_the_mapped_chunks` | `/acc` + `/chunk` 精确结果 | 现有 |
| stream 需要 provider 声明 | `engine/tests.rs::stream_needs_a_provider_that_declares_it` | 拒绝理由明确 | 现有 |
| stream + cache 同开 | `policy.rs::cache_and_stream_together_are_rejected`；`validate.rs::cache_and_stream_together_are_rejected_at_load` | 加载/编译期拒绝 | 现有 |
| `effect=write` 非幂等 + retry | `engine/tests.rs::a_non_idempotent_write_rejects_a_retry_policy_at_run_start`；`engine/tests.rs::an_idempotent_write_may_be_retried` | 非幂等拒绝策略；幂等允许 | 现有 |
| 运行后 provider 变更 | `engine/tests.rs::a_provider_changed_after_binding_is_rejected` | 恢复使用冻结的绑定 | 现有 |
| `on_error = fail/continue` | `engine/scheduler_tests.rs::a_failure_edge_runs_cleanup_but_the_run_still_fails`；`engine/scheduler_tests.rs::on_error_continue_tolerates_a_failure_as_partial` | fail → run failed；continue → `partial` 且 run succeeded | 现有 |

### 1.2 `value`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `out` 字面量/数组/对象 | `expr/tests.rs::scalars_arrays_and_objects_evaluate_structurally`；`engine/scheduler_tests.rs::a_value_chain_runs_to_the_sink` | 结构化求值精确值 | 现有 |
| `$from`（`/input`、`/nodes/x/out`） | `expr/tests.rs::from_reads_input_and_nodes_out`；`validate.rs::a_minimal_document_parses` | 指针越界报错、正常读取 | 现有 |
| `/params` 作用域 | `params.rs::a_supplied_value_overrides_the_default`；`params.rs::a_parameter_without_a_value_or_default_is_missing` | 参数解析、默认值与缺参拒绝 | 现有 |
| `/const` 作用域 | `engine/parameter_matrix_tests.rs::value_reads_the_const_scope` | 文档顶层 `const` 参与求值，输出精确 `42` | 新增 |
| `/reply` 作用域 | `expr/tests.rs::reply_is_only_visible_when_in_scope`；`engine/pause_tests.rs::human_output_mapping_reads_reply_scope` | 只在有 reply 的映射里可见 | 现有 |
| `/item`、`/index` | `engine/scheduler_tests.rs::a_map_body_can_read_index`；`engine/nesting_tests.rs::n3_a_map_of_loops_projects_each_item` | 每项精确投影 | 现有 / 新增 |
| `/state` | `engine/scheduler_tests.rs::a_loop_region_stops_at_until_with_state`；`engine/nesting_tests.rs::n3_a_loop_of_maps_resumes_from_the_paused_round` | 每轮 state 与帧前缀 | 现有 / 新增 |
| `/frame/input`、`/frame/output`、`/frame/depth` | `engine/scheduler_tests.rs::iterate_recursion_polls_until`；`engine/frame_tests.rs::an_iterate_body_resumes_from_the_paused_round` | 递归帧值与暂停轮次 | 现有 |
| `/result`、`/child/out` | `engine/scheduler_tests.rs::recurse_computes_with_base_and_combine`；`engine/scheduler_tests.rs::iterate_recursion_stops_on_self_edge_when` | combine 读 child、out 读 result | 现有 |
| `/acc`、`/chunk`（fold） | `stream.rs::fold_sums_the_mapped_chunks`；`engine/tests.rs::stream_fold_sums_the_chunks` | 折叠累加值精确 | 现有 |
| 集合算子 `$map/$filter/$reduce/$flatten/$join/$split` | `expr/tests.rs::collection_operators_cover_the_v1_shapes`；`expr/tests.rs::split_cuts_text_on_a_non_empty_separator` | 每类精确值 + 上限 | 现有 |
| 未知算子/类型错误 | `expr/tests.rs::unknown_operators_are_rejected_at_parse_time`；`engine/tests.rs::other_expression_errors_stay_eval_failed` | 解析/执行期明确分类 | 现有 |

### 1.3 `region`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `mode=sequence` | `engine/scheduler_tests.rs::a_sequence_region_runs_its_body_once`；`engine/nesting_tests.rs::n1_nested_sequence_regions_return_the_inner_value` | body 只跑一次、输出精确 | 现有 / 新增 |
| `mode=parallel` | `engine/scheduler_tests.rs::a_parallel_region_runs_every_root`；`engine/nesting_tests.rs::n2_nested_parallel_regions_keep_each_branch_result` | 每个 root 结算、聚合对象精确 | 现有 / 新增 |
| `mode=map` + `over` | `engine/scheduler_tests.rs::a_map_region_projects_each_item`；`validate.rs::a_map_region_needs_over` | 每项投影 / 缺 over 拒绝 | 现有 |
| `mode=loop` + `until/state/next` | `engine/scheduler_tests.rs::a_loop_region_stops_at_until_with_state`；`engine/nesting_tests.rs::n3_a_loop_of_maps_resumes_from_the_paused_round` | 精确 state、轮次帧、恢复后继续 | 现有 / 新增 |
| `max`（loop 轮数上限） | `engine/scheduler_tests.rs::a_loop_that_never_stops_fails_the_region` | 超限 class=`implementation_error` | 现有 |
| `max`（map 项数上限） | `engine/parameter_matrix_tests.rs::map_over_max_fails_the_region_instead_of_truncating` | 不截断，region failed、detail 含 `超过 max` | 新增 |
| `max_failures` | `engine/scheduler_tests.rs::map_tolerates_up_to_max_failures` | 容忍 1 项失败，输出 `[1,null,3]` + partial | 现有 |
| `body/out` | `engine/scheduler_tests.rs::nested_regions_see_their_own_body_scope`；`engine/nesting_tests.rs::n2_nested_parallel_regions_keep_each_branch_result` | body scope 与 out 映射 | 现有 / 新增 |
| `parallel`（并发度） | `engine/parameter_matrix_tests.rs::unsupported_region_parameters_are_rejected_before_dispatch` | 加载可过、执行期 `EngineError::Unsupported`（归 ENG-9） | 不支持（依据：`mod.rs` prepare_graph；测试见左） |
| `interval_ms`（loop 定时器） | `engine/parameter_matrix_tests.rs::unsupported_region_parameters_are_rejected_before_dispatch` | 执行期 `EngineError::Unsupported`（归 ENG-9） | 不支持（依据：同上） |
| `filter` | `engine/parameter_matrix_tests.rs::unknown_or_invalid_parameter_values_are_rejected_at_load` | `doc.rs::RegionNode` 没有该字段；加载期 issue `flow.schema`（未知字段不静默丢弃） | 不支持（字段不存在） |

### 1.4 `subflow`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `flow` 解析 + 独立子 run | `engine/scheduler_tests.rs::a_subflow_runs_a_child_run_from_the_catalog`；`engine/nesting_tests.rs::n4_a_sequence_region_around_a_subflow_returns_its_reply` | 父节点输出 = 子 run 输出；child run 精确 id | 现有 / 新增 |
| `version` pin | `engine/parameter_matrix_tests.rs::subflow_version_pin_and_missing_target_fail_the_node`；`catalog.rs::a_catalog_resolves_a_flow_without_a_pin`；`loader/tests.rs::a_version_pin_must_resolve_to_its_version` | 版本不匹配/缺失 → `subflow_not_found` | 现有 / 新增 |
| `in` | `engine/nesting_tests.rs::n9_a_map_starts_one_subflow_per_item`；`engine/nesting_tests.rs::n9_a_parallel_region_of_subflows_joins_each_reply` | 每项/每分支入参不同、child 输出精确 | 新增 |
| `out`（`/reply` 映射） | `engine/scheduler_tests.rs::a_subflow_runs_a_child_run_from_the_catalog`；`tests/http/flow_nesting.rs::a_parallel_region_of_subflows_joins_each_reply` | 父节点映射精确 | 现有 / 新增 |
| `policy.timeout_secs` | `engine/scheduler_tests.rs::a_subflow_timeout_cancels_the_child` | 超时取消 child、父节点 failed | 现有 |
| `policy.retry` | `engine/scheduler_tests.rs::a_subflow_retries_after_failure`；`engine/scheduler_tests.rs::a_subflow_retry_exhaustion_fails_the_node` | 重试成功 / 耗尽失败 | 现有 |
| 非幂等写不能重试 | `engine/scheduler_tests.rs::a_non_idempotent_write_subflow_cannot_retry`；`loader/tests.rs::a_write_target_needs_idempotency_or_retry_zero` | 加载/运行期拒绝 | 现有 |
| `policy.cache/gate/stream` | `validate.rs::a_subflow_cache_is_rejected`；`engine/parameter_matrix_tests.rs::unknown_or_invalid_parameter_values_are_rejected_at_load`（gate / stream 子例） | 加载期 issue `flow.subflow.policy`（只允许 timeout/retry） | 不支持（依据：`doc.rs::SubflowNode` 注释 + validate） |
| 父暂停/崩溃路由 | `engine/frame_tests.rs::a_subflow_pause_propagates_to_the_parent`；`frame_tests.rs::a_subflow_pause_survives_a_parent_reopen`；`frame_tests.rs::a_nested_subflow_pause_routes_through_each_run` | 父视图 child_run/wait_id；重开复用 child | 现有 |
| child 丢失/终态 | `engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision`；`tests/http/flow_nesting.rs::clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery` | 读不回 child → 父 paused(interrupted)；已有 child 绑定时 retry conflict，只允许 fail/success | 新增 |

### 1.5 `recursion`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `mode=iterate` + `until/next/in/max` | `engine/scheduler_tests.rs::iterate_recursion_polls_until`；`scheduler_tests.rs::iterate_recursion_stops_on_self_edge_when` | 精确轮次与输出 | 现有 |
| iterate 用尽 `max` | `engine/scheduler_tests.rs::iterate_recursion_max_exhaustion_fails` | class=`limit` | 现有 |
| `mode=recurse` + `base/base_out/combine` | `engine/scheduler_tests.rs::recurse_computes_with_base_and_combine` | 递归结果精确（求和） | 现有 |
| `max_depth` | `engine/scheduler_tests.rs::recurse_depth_limit_is_a_limit_failure`；`scheduler_tests.rs::the_profile_depth_cap_clamps_a_declared_recursion` | 超限 class=`limit`，档位夹取值写进 detail | 现有 |
| `max_calls` | `engine/scheduler_tests.rs::recurse_max_calls_is_shared_across_frames` | 整棵递归树共享计数 | 现有 |
| `measure` 严格递减 | `engine/scheduler_tests.rs::recurse_measure_must_strictly_decrease` | class=`implementation_error` | 现有 |
| `body` 中的暂停/帧恢复 | `engine/frame_tests.rs::an_iterate_body_resumes_from_the_paused_round`；`frame_tests.rs::a_recurse_body_resumes_from_the_paused_frame` | 帧前缀、恢复不重跑 | 现有 |
| 自环边唯一、非调度边 | `validate.rs::a_recursion_node_needs_exactly_one_self_edge`；`validate.rs::a_self_edge_must_be_a_success_edge`；`engine/nesting_tests.rs::n8_a_map_item_can_run_an_iterate_recursion` | 加载期拒绝；引擎消费自环 | 现有 / 新增 |
| `out`（`/result`） | `engine/scheduler_tests.rs::a_recursion_node_can_feed_a_downstream_node`；`iteration_retention_tests.rs::recursion_iterate_items_failed_keeps_the_failed_round` | out 映射精确 / 与保留策略交互 | 现有 |
| 递归 `out` 读 `/result` 而非 body 节点 | `engine/parameter_matrix_tests.rs::recursion_out_reads_result_scope_not_body_nodes` | 正向 `{"sum":3}`；反向读 `/nodes/hold` 得 eval_failed（不静默 Null） | 新增 |

### 1.6 `human` / `wait` / `opaque`

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `form.schema` 校验 | `engine/pause_tests.rs::a_human_node_pauses_until_a_valid_submission`；`form.rs::required_and_extra_fields_are_enforced` | 非法提交 `invalid_input`、wait_id 不变 | 现有 |
| 不支持的 schema 在起跑前拒绝 | `engine/pause_tests.rs::an_unsupported_form_schema_is_rejected_at_the_start`；`validate.rs::a_human_node_needs_a_schema_object` | 写任何事件前拒绝 | 现有 |
| `timeout_secs` + `on_timeout=fail` | `engine/pause_tests.rs::a_human_timeout_can_fail_the_node` | 到点节点 failed | 现有 |
| `on_timeout=cancel` | `engine/pause_tests.rs::a_human_timeout_can_cancel_the_run` | run cancelled、error detail 精确 | 现有 |
| `on_timeout` 其它取值（如 continue） | `engine/parameter_matrix_tests.rs::unknown_or_invalid_parameter_values_are_rejected_at_load` | `doc.rs::OnTimeout` 枚举只有 `fail` / `cancel`；`continue` 在加载期 issue `flow.schema` | 不支持（枚举未定义） |
| `out` 映射读 `/reply` | `engine/pause_tests.rs::human_output_mapping_reads_reply_scope`；`engine/blob_tests.rs::a_human_output_mapping_reads_the_full_blob_value` | 提交值映射精确、blob 读全量 | 现有 |
| `wait.for.duration_ms` | `engine/pause_tests.rs::a_duration_wait_resumes_after_the_deadline` | FakeClock 到点自动继续、输出 `waited_ms` | 现有 |
| `duration_ms = 0` 拒绝 | `validate.rs::a_zero_duration_wait_is_rejected` | 加载期 issue | 现有 |
| `wait.for.signal` + payload | `engine/pause_tests.rs::a_signal_wait_resumes_with_the_payload`；`tests/http/flow_nesting.rs::a_wait_inside_a_subflow_region_survives_a_restart` | payload 原样成节点输出；重启后 wait_id/signal 不变 | 现有 / 新增 |
| 嵌套帧里的 wait_id | `engine/frame_tests.rs::wait_and_gate_in_a_loop_body_use_frame_qualified_ids`；`engine/nesting_tests.rs::n10_a_signal_wait_inside_a_subflow_region_keeps_its_frame_id` | 帧限定 id、父 child_wait_id 路由 | 现有 / 新增 |
| `opaque` 能加载 | `engine/scheduler_tests.rs::opaque_nodes_are_rejected_before_any_event`（同一文档成功 parse/compile 后才到执行拒绝） | 加载不丢字段 | 现有 |
| `opaque` 不能执行 | `engine/scheduler_tests.rs::opaque_nodes_are_rejected_before_any_event` | `EngineError::Unsupported`，只写 `run.queued` | 不支持（执行器未实现，测试见左） |
| `opaque.origin` 字段 | `engine/parameter_matrix_tests.rs::unknown_or_invalid_parameter_values_are_rejected_at_load`（opaque 缺 origin 子例） | 缺 `format/type` 在加载期 issue `flow.schema` | 新增 |

## 2. 边参数维度

| 参数/取值 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `from/to` 正常 | `engine/scheduler_tests.rs::a_value_chain_runs_to_the_sink`；`engine/scheduler_tests.rs::a_join_all_waits_for_every_branch` | 依赖顺序与 join 汇总 | 现有 |
| 指向缺失节点 | `validate.rs::an_edge_to_a_missing_target_is_rejected` | 加载期 issue | 现有 |
| `on=success`（默认） | `engine/scheduler_tests.rs::a_join_all_waits_for_every_branch` | 成功源才准入 | 现有 |
| `on=failure` | `engine/scheduler_tests.rs::a_failure_edge_runs_cleanup_but_the_run_still_fails` | 失败源触发 cleanup，run 仍 failed | 现有 |
| `on=skipped` | `engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results`（`on=skipped` 子例） | 源 skipped 时目标准入并成功 | 新增 |
| `on=settled` | `engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results`（`on=settled` 子例）；`scheduler_tests.rs::subflow_recursion_runs_a_base_case` | 失败源（continue）也触发 | 新增 / 现有 |
| `when` 为假 | `engine/scheduler_tests.rs::a_false_when_skips_the_node_and_its_downstream`；`scheduler_tests.rs::no_failure_join_accepts_skipped_sources` | 节点 skipped、下游 no_failure 仍准入 | 现有 |
| `when` 只在 `on` 命中时求值 | `engine/scheduler_tests.rs::a_failure_edge_runs_cleanup_but_the_run_still_fails` | 失败源上 success 边不读 `/out` | 现有 |
| `port` 标签 | `engine/scheduler_tests.rs::a_port_label_does_not_change_admission`；`engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results`；`tests/http/flow_nesting.rs::a_port_join_and_human_flow_runs_end_to_end` | 准入不变、端到端聚合精确 | 现有 / 新增 |
| `join=all` | `engine/scheduler_tests.rs::a_join_all_waits_for_every_branch` | 所有入边 armed 才准入 | 现有 |
| `join=any` | `engine/scheduler_tests.rs::join_any_admits_when_one_branch_armed`；`scheduler_tests.rs::a_root_with_join_any_is_skipped` | 一条 armed 即准入；根节点 any 跳过 | 现有 |
| `join=quorum(n)` | `engine/scheduler_tests.rs::quorum_needs_enough_armed_edges`；`engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results` | armed 数达到 n 才准入 | 现有 / 新增 |
| `join=best_effort` | `engine/parameter_matrix_tests.rs::edge_on_when_port_and_join_matrix_has_exact_results`（best_effort 子例） | 入边全 settle 即准入（失败源也放行） | 新增 |
| `join=no_failure` | `engine/scheduler_tests.rs::no_failure_join_accepts_skipped_sources` | skipped 不算 failure、失败源不放行 | 现有 |
| `join` 序列化回写 | `validate.rs::join_serializes_back_into_the_form_that_parses`；`validate.rs::quorum_join_is_accepted` | 读写对称 | 现有 |
| recursion self-edge | `validate.rs::a_recursion_node_needs_exactly_one_self_edge`；`validate.rs::a_self_edge_must_be_a_success_edge`；`engine/nesting_tests.rs::n8_a_map_item_can_run_an_iterate_recursion` | 唯一、不参与准入；引擎消费终止条件 | 现有 / 新增 |
| 环（普通边成环） | `validate.rs::a_cycle_is_rejected`；`validate.rs::a_self_edge_on_a_task_is_rejected` | 加载期拒绝 | 现有 |

## 3. 运行语义维度

| 语义 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| bindings 起点解析一次 | `engine/tests.rs::run_start_resolves_bindings_and_persists_them`；`binding.rs::resolving_records_the_provider_contract` | 飞行中不换 provider | 现有 |
| 同一 IR 换 provider 结果不变 | `engine/tests.rs::the_same_ir_runs_against_a_different_provider_unchanged` | 精确输出一致 | 现有 |
| retry / backoff | `engine/tests.rs::a_transient_failure_is_retried_until_success`；`tests.rs::retry_backoff_waits_on_the_clock` | provider 调用次数、时钟前进 | 现有 |
| cache 命中/过期 | `engine/tests.rs::a_cached_reply_skips_the_dispatched_provider`；`policy.rs::a_cached_value_expires_at_its_deadline` | 跳过派发 / 到点重派 | 现有 |
| stream collect/fold | `engine/tests.rs::stream_collect_replaces_the_reply_with_the_chunks`；`tests.rs::stream_fold_sums_the_chunks` | 精确聚合 | 现有 |
| gate 批准一次 | `engine/pause_tests.rs::a_gate_pauses_before_dispatch_and_approves_once` | `t#gate`、批准后 loop 第 2 轮不再停 | 现有 |
| timeout | `engine/tests.rs::a_call_that_returns_after_its_deadline_fails_as_timeout`；`scheduler_tests.rs::a_subflow_timeout_cancels_the_child` | 节点/child 超时路径 | 现有 |
| cancel 级联 | `engine/frame_tests.rs::a_cancelled_parent_cancels_the_paused_child`；`run/tests.rs::cancel_settles_started_nodes_and_closes_the_wait`；`tests/http/flows.rs::a_cancelled_paused_run_is_terminal` | child 逐层 cancelled、父终态 | 现有 |
| 并发 admission/join | `engine/scheduler_tests.rs::a_parallel_region_runs_every_root`；`engine/nesting_tests.rs::n2_a_human_in_an_inner_parallel_branch_resumes_alone` | 各分支结果 / 暂停只影响对应分支已结算节点不重跑 | 现有 / 新增 |
| `on_error` 两轴（失败边 + 节点策略） | `engine/scheduler_tests.rs::a_failure_edge_runs_cleanup_but_the_run_still_fails`；`scheduler_tests.rs::on_error_continue_tolerates_a_failure_as_partial`；`scheduler_tests.rs::quorum_needs_enough_armed_edges` | run 终态由节点 `on_error` 决定 | 现有 |
| attempts / `node.started` 不重跑 | `engine/frame_tests.rs::a_human_in_a_loop_body_resumes_from_the_same_round`；`engine/nesting_tests.rs::n1_a_human_inside_two_sequence_regions_resumes_without_rerunning_outer_nodes`；`nesting_tests.rs::n8_a_loop_inside_a_loop_resumes_at_the_inner_round` | 已完成节点 started 次数恰 1 | 现有 / 新增 |
| 操作员 manual pause | `engine/pause_tests.rs::an_operator_pause_stops_before_the_next_dispatch_and_resumes`；`pause_tests.rs::an_operator_pause_between_attempts_does_not_dispatch_the_next_attempt` | 不新派发、continue 不重跑 | 现有 |
| 父暂停停在子 run 派发边界 | `engine/pause_tests.rs::a_parent_pause_stops_the_shared_child_at_its_dispatch_boundary` | child 在边界停下 | 现有 |
| 恢复预算不复位 | `engine/tests.rs::a_recovery_redispatch_does_not_reset_the_retry_budget` | 重派沿用 attempts | 现有 |
| 子 run 重复派发防护 | `engine/frame_tests.rs::a_subflow_inside_a_map_body_gets_one_child_per_item`；`engine/nesting_tests.rs::n9_a_map_starts_one_subflow_per_item` | 每项一条 child run | 现有 / 新增 |

## 4. 限制维度

| 限制 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| `contract.limits.max_nodes` | `validate.rs::the_node_budget_is_enforced`；`engine/parameter_matrix_tests.rs::contract_limits_count_expanded_nodes_and_depth` | 展开后计数超过即 issue `flow.limit.nodes` | 现有 / 新增 |
| `contract.limits.max_depth`（图嵌套深度） | `engine/parameter_matrix_tests.rs::contract_limits_count_expanded_nodes_and_depth` | issue `flow.limit.depth` | 新增 |
| 部署档 `Caps.max_nodes` / `max_depth` | `deployment.rs::a_node_claim_above_the_profile_is_rejected_with_the_cap`；`deployment.rs::nested_region_bodies_count_toward_the_node_cap`；`deployment.rs::a_document_over_the_profile_node_cap_is_rejected` | 档位夹取/拒绝路径精确 | 现有 |
| 递归 `measure` 严格递减 | `engine/scheduler_tests.rs::recurse_measure_must_strictly_decrease`；`scheduler_tests.rs::subflow_recursion_measure_must_decrease_across_calls` | class=`implementation_error` | 现有 |
| 递归深度（文档 / 档位取小） | `scheduler_tests.rs::recurse_depth_limit_is_a_limit_failure`；`scheduler_tests.rs::the_profile_depth_cap_clamps_a_declared_recursion`；`engine/nesting_tests.rs::n7_mutual_recursion_over_the_depth_budget_fails` | detail 带夹取后的 `max_depth=N` | 现有 / 新增 |
| 递归调用数 | `scheduler_tests.rs::recurse_max_calls_is_shared_across_frames`；`scheduler_tests.rs::subflow_recursion_shares_the_depth_budget` | 跨帧/跨 flow 共享 | 现有 |
| 跨 flow 递归组边界 | `loader/tests.rs::a_group_mismatch_is_rejected`；`loader/tests.rs::a_member_without_contract_recursion_is_rejected`；`engine/parameter_matrix_tests.rs::a_pause_inside_a_cross_flow_recursion_group_is_rejected_at_admission` | 组声明/暂停边界（ADR-0062 §7） | 现有 / 新增 |
| journal `max_events`（pause） | `engine/journal_limit_tests.rs::a_small_event_limit_pauses_at_the_node_settle_and_compact_finishes_the_run`；`journal_limit_tests.rs::a_map_journal_limit_pause_inside_the_iteration_compacts_and_prunes` | paused(journal_limit) → compact 完成 | 现有 |
| journal `max_bytes` | `journal_limit_tests.rs::a_map_journal_limit_by_bytes_pauses_inside_the_iteration_and_compacts_to_success` | 字节上限同一边界 | 现有 |
| journal `on_exceed=compact` | `journal_limit_tests.rs::on_exceed_compact_inside_iterations_finishes_without_pausing` | 自动 compact、不 pause | 现有 |
| journal `on_exceed=fail` | `journal_limit_tests.rs::on_exceed_fail_writes_a_limit_terminal_and_keeps_the_journal`；`journal_limit_tests.rs::on_exceed_fail_inside_a_map_iteration_lands_a_limit_terminal` | class=`limit`、保留现场 | 现有 |
| 单事件字节上限 | `journal/tests.rs::an_oversized_event_is_rejected`；`blob_tests.rs::a_small_event_limit_forces_blob_and_shrinks_preview` | 拒绝或转 blob | 现有 |
| 求值步数/集合/累加字节 | `engine/tests.rs::an_expression_that_exceeds_the_budget_fails_as_limit`；`expr/tests.rs::limits_come_from_the_caller_defaulting_to_the_documented_values`；`expr/tests.rs::split_stops_at_the_limit_without_collecting_every_slice` | 每类预算独立 | 现有 |
| 输出内联/blob 阈值 | `blob_tests.rs::the_inline_limit_is_measured_on_the_serialized_value`；`blob_tests.rs::a_zero_inline_limit_projects_every_output`；`blob_tests.rs::an_inline_candidate_that_would_overflow_the_event_limit_becomes_a_blob` | 阈值边界精确 | 现有 |
| 节点预算（profile 实际节点数） | `deployment.rs::a_document_over_the_profile_node_cap_is_rejected`；`deployment.rs::exactly_max_nodes_is_accepted` | 边界值接受/拒绝 | 现有 |

## 5. 恢复维度

| 恢复场景 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| human `wait_input` | `engine/pause_tests.rs::a_human_node_pauses_until_a_valid_submission`；`engine/frame_tests.rs::a_human_in_a_loop_body_resumes_from_the_same_round`；`tests/http/flows.rs::a_human_gate_pauses_until_the_submit_arrives` | pause 原因/节点/wait_id；提交后精确输出 | 现有 |
| gate | `engine/pause_tests.rs::a_gate_pauses_before_dispatch_and_approves_once`；`tests/http/flows.rs::a_stale_wait_id_is_a_conflict` | `#gate` 一次性、过期冲突 | 现有 |
| wait(duration) | `engine/pause_tests.rs::a_duration_wait_resumes_after_the_deadline` | deadline 精确、到点自动继续 | 现有 |
| wait(signal) | `engine/pause_tests.rs::a_signal_wait_resumes_with_the_payload`；`tests/http/flow_nesting.rs::a_wait_inside_a_subflow_region_survives_a_restart` | payload 精确、重启后 wait_id 不变 | 现有 / 新增 |
| interrupted（in-flight 崩溃） | `engine/pause_tests.rs::a_non_idempotent_in_flight_crash_waits_for_a_decision`；`engine/tests.rs::a_non_idempotent_in_flight_crash_stays_paused`；`tests/http/flow_samples.rs::a_killed_daemon_reports_an_in_flight_call_as_interrupted` | 只读自动重派、非幂等等裁决；attempts 保留 | 现有 |
| 崩溃窗口：暂停事件前/后 | `engine/frame_tests.rs::a_crash_before_the_pause_event_repauses_the_human_node`；`frame_tests.rs::a_malformed_binding_view_cannot_resume_a_paused_run` | 重放不丢暂停、坏绑定 fail closed | 现有 |
| 操作员 manual pause → continue | `engine/pause_tests.rs::an_operator_pause_stops_before_the_next_dispatch_and_resumes`；`tests/http/flows.rs::an_operator_pause_and_continue_round_trip_over_http` | 不新派发、continue 不重跑 | 现有 |
| journal_limit → compact/continue | `engine/journal_limit_tests.rs::compact_refuses_a_run_that_is_not_paused_at_the_journal_limit`；`journal_limit_tests.rs::a_three_level_subflow_chain_compacts_the_deepest_journal_first`；`tests/http/flows.rs::a_journal_limit_pause_compacts_over_http_and_finishes` | 最深 journal 先 compact、逐层继续 | 现有 |
| recovery `retry` | `engine/pause_tests.rs::a_non_idempotent_in_flight_crash_waits_for_a_decision`（普通节点 retry）；`engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision`（已有 child 绑定 → conflict） | 普通节点重派、attempts 递增；child 绑定节点拒绝 retry（class=conflict） | 现有 / 新增 |
| recovery `fail` | `engine/pause_tests.rs::recover_fail_settles_the_interrupted_node`；`run/tests.rs::recovery_decisions_settle_an_interrupted_node` | 节点 failed、run 按 on_error 收口 | 现有 |
| recovery `success`（显式 output，含 null） | `engine/pause_tests.rs::recover_success_uses_the_operator_output`；`pause_tests.rs::recover_success_accepts_an_explicit_null_output` | 操作员输出原样结算 | 现有 |
| 裁决前等待所有不安全节点 | `engine/pause_tests.rs::recovery_waits_until_every_unsafe_node_is_decided` | 未裁决完仍 paused | 现有 |
| daemon 重启（暂停中） | `tests/http/flows.rs::a_killed_daemon_recovers_the_paused_run`；`tests/http/flow_samples.rs::a_killed_daemon_recovers_the_aggregate_at_the_human_gate`；`tests/http/flow_samples.rs::a_killed_daemon_resumes_the_chunked_read_loop`（200k 分块循环读的 1s wait 里硬杀）；`tests/http/flow_nesting.rs::a_killed_daemon_resumes_a_three_level_subflow_at_the_deepest_human` | 重启后 human/subflow 的 wait_id 与 child 引用不变、输出与基线一致；循环读的 duration wait 没有 wait_id，接口把它报成 `running` + `deadline_ms`（#861），断言 `deadline_ms` 存在与已结算 `numbers#N/read` 的 attempts 仍为 1 | 现有 / 新增 |
| 重开 journal 的 seed/帧前缀 | `engine/frame_tests.rs::a_view_projection_keeps_the_pause_ledger`；`engine/blob_tests.rs::a_restart_seeds_the_full_blob_value_not_the_preview`；`blob_tests.rs::a_region_frame_restart_reads_the_full_blob_value` | seed 读全量、帧 id 不串 | 现有 |
| 父 run 恢复复用同一 child | `engine/frame_tests.rs::a_subflow_pause_survives_a_parent_reopen`；`frame_tests.rs::a_nested_subflow_pause_routes_through_each_run`；`tests/http/flow_nesting.rs::a_killed_daemon_resumes_a_three_level_subflow_at_the_deepest_human` | children 映射、child run id 不变 | 现有 / 新增 |
| 删掉 child journal 的恢复 | `engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision`；`tests/http/flow_nesting.rs::clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery` | 父 paused(interrupted)；已有 child 绑定时 retry=conflict（ADR-0055），只允许 fail/success；不崩 | 新增 |

## 6. prune / blob 生命周期维度（N12–N16）

| 结构/窗口 | 测试名（文件::名） | 断言要点 | 状态 |
|---|---|---|---|
| N12 嵌套循环 + `loop_items=none/failed` | `engine/nesting_retention_tests.rs::n12_nested_loops_prune_inner_items_and_resume_with_the_outer_result`；`iteration_retention_tests.rs::map_items_none_releases_every_item_output`；`iteration_retention_tests.rs::recursion_iterate_items_failed_keeps_the_failed_round` | 内层 item 先 prune；重开后外层结果精确、内层 `node.started` 各 1 | 新增 / 现有 |
| N12 内层已 prune 不破坏外层结果 | 同上 `n12`；`engine/nesting_tests.rs::n8_a_loop_inside_a_loop_resumes_at_the_inner_round` | 外层 state 不被内层帧污染；恢复后无 Null | 新增 / 现有 |
| N12 失败 item 保留 / 成功 item 释放 | `iteration_retention_tests.rs::map_items_failed_keeps_the_failed_item_and_never_deletes_a_shared_digest`；`engine/nesting_retention_tests.rs::n15_a_shared_digest_survives_until_every_nested_reference_is_pruned` | 失败 item 的 blob 保留、其余释放 | 现有 / 新增 |
| N13 父 `step_output=drop` | `engine/nesting_retention_tests.rs::n13_parent_step_output_drop_keeps_the_child_run_output_readable` | 父节点 pruned + preview；子 run 输出 blob 仍可读；父目录 blob 清空 | 新增 |
| N13 子 run 自己的终态策略 | 同上 `n13`；`blob_tests.rs::step_output_drop_releases_node_blobs_at_the_terminal_state` | 子 run 节点释放、run 最终输出永远保留 | 新增 / 现有 |
| N13 父子目录互不误删 | 同上 `n13`；`tests/http/flow_nesting.rs::clearing_a_terminal_child_removes_its_blobs_but_not_the_parent` | 子 run 目录 blob 与父 run 目录独立 | 新增 |
| N14 prune 已提交、外层未结算 | `engine/nesting_retention_tests.rs::n14_prune_committed_before_the_parent_settles_recovers_without_null`；`journal_limit_tests.rs::a_settled_iteration_prunes_before_the_boundary_pauses`；`journal_limit_tests.rs::a_settled_and_pruned_map_recovers_without_null_outputs` | 先包装结算后 prune；重开 compact 后输出精确、不重进 | 新增 / 现有 |
| N14 最坏只是多留 blob | `journal_limit_tests.rs::a_settled_and_pruned_recursion_recovers_without_null_outputs`；同上 `n14` | 不产生悬空引用/Null；安全方向 | 新增 / 现有 |
| N15 共享 digest 不提前删 | `engine/nesting_retention_tests.rs::n15_a_shared_digest_survives_until_every_nested_reference_is_pruned`；`journal/tests.rs::gc_removes_a_blob_only_after_its_last_owner_is_pruned`；`blob_tests.rs::the_run_output_keeps_a_digest_that_a_pruned_node_also_referenced` | 最后一个引用 prune 后才删文件 | 新增 / 现有 |
| N15 全部 prune 后删除 | 同上 `n15`；`journal/tests.rs::gc_removes_a_blob_only_after_its_last_owner_is_pruned` | `step_output=drop` 后 blob 文件为空、视图全部 pruned | 新增 / 现有 |
| N15 blob 端点 404 + preview 保留 | `tests/http/flows.rs::a_pruned_output_is_flagged_in_the_view_and_its_blob_is_a_404`；`tests/http/flows.rs::iteration_pruned_outputs_are_flagged_in_the_view_and_their_blobs_are_404` | 404、`pruned=true`、preview 仍在 | 现有 |
| N15 `delete`/`clear` 删除 run journal+blobs | `tests/http/flows.rs::deleting_or_clearing_a_run_removes_its_blobs`；`tests/http/flows.rs::clearing_runs_deletes_terminal_ones_and_skips_active_ones`；`tests/http/flow_nesting.rs::clearing_a_terminal_child_removes_its_blobs_but_not_the_parent` | 目录消失、blob 404、活动 run 留在 skipped | 现有 / 新增 |
| N16 父子生命周期（clear 不删活动 child） | `tests/http/flow_nesting.rs::clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery`（先断言 clear 对暂停 child 进 skipped）；`engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision` | 活动 child 不删；读不回 child → interrupted；已有 child 绑定时 retry 409 conflict，success 裁决后 run 收口 | 新增 |
| N16 读不回 child 的裁决语义 | `engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision`；`blob_tests.rs::a_missing_subflow_reply_pauses_the_parent_for_recovery` | paused(interrupted)；已有 child 绑定 retry 冲突（class=conflict），success 输出直接结算父节点、children 不被改写 | 新增 / 现有 |
| retention=off | `blob_tests.rs::retention_off_keeps_every_output`；`iteration_retention_tests.rs::retention_off_keeps_map_and_recursion_outputs` | 不写 prune 事件、blob 全留 | 现有 |
| 迭代构造失败/取消不 prune | `iteration_retention_tests.rs::failed_iteration_constructs_keep_all_outputs`；`iteration_retention_tests.rs::a_cancelled_iteration_construct_keeps_its_item_outputs` | 失败现场保留供恢复 | 现有 |

## 7. 嵌套结构维度（N1–N11）

| # | 结构 | 现有 / 新增测试 | 恢复还是仅结构 | 断言要点 |
|---|---|---|---|---|
| N1 | `region(sequence)×region(sequence)` | 现有 `engine/scheduler_tests.rs::nested_regions_see_their_own_body_scope`；新增 `engine/nesting_tests.rs::n1_nested_sequence_regions_return_the_inner_value`、`nesting_tests.rs::n1_a_human_inside_two_sequence_regions_resumes_without_rerunning_outer_nodes` | 结构 + 恢复 | 内层值 6、暂停坐标 `ask`；外层 `pre`/内层 `mark` started=1 |
| N2 | `region(parallel)×region(parallel)` | 现有 `scheduler_tests.rs::a_parallel_region_runs_every_root`；新增 `nesting_tests.rs::n2_nested_parallel_regions_keep_each_branch_result`、`nesting_tests.rs::n2_a_human_in_an_inner_parallel_branch_resumes_alone` | 结构 + 恢复 | 嵌套输出对象精确；暂停只影响内层分支，兄弟 `a_done` started=1 |
| N3 | map×loop 双向 | 现有 `scheduler_tests.rs::a_map_region_projects_each_item`；新增 `nesting_tests.rs::n3_a_map_of_loops_projects_each_item`、`nesting_tests.rs::n3_a_loop_of_maps_resumes_from_the_paused_round` | 结构 + 恢复 | map→loop `[5,6,6]`；loop→map 暂停在 `rounds#2/m#2/ask`，恢复后 `{"n":2}` |
| N4 | `region(*)` 内嵌 subflow | 现有 `engine/scheduler_tests.rs::a_subflow_runs_a_child_run_from_the_catalog`；新增 `nesting_tests.rs::n4_a_sequence_region_around_a_subflow_returns_its_reply`；父恢复复用 child 见 `frame_tests.rs::a_subflow_pause_survives_a_parent_reopen` | 结构 + 恢复 | 父输出 7、child run 精确 id；child 已终态直接结算 |
| N5 | subflow 内嵌 `region(*)` | 现有 `frame_tests.rs::a_subflow_pause_propagates_to_the_parent`；新增 `nesting_tests.rs::n5_a_subflow_region_human_pauses_only_its_parallel_branch` | 结构 + 恢复 | 父 `pause_node=s` + child_run/wait_id；重开同一 child；child 内 `ask`/`done` started=1 |
| N6 | subflow 链 3 层 A→B→C | 现有 `frame_tests.rs::a_nested_subflow_pause_routes_through_each_run`（2 层）、`journal_limit_tests.rs::a_three_level_subflow_chain_compacts_the_deepest_journal_first`（3 层 compact）；新增 `nesting_tests.rs::n6_a_three_level_subflow_chain_resumes_at_the_deepest_human`、`tests/http/flow_nesting.rs::a_killed_daemon_resumes_a_three_level_subflow_at_the_deepest_human` | 结构 + 恢复 | 最深 `ask#1`；重开 3 条 journal 不变；逐层 attempts=1；硬杀重启后 wait_id 不变 |
| N7 | 相互嵌套 + `contract.recursion` 组 | 现有 `scheduler_tests.rs::subflow_recursion_runs_a_base_case`、`subflow_recursion_shares_the_depth_budget`、`the_profile_depth_cap_applies_to_cross_flow_groups`；新增 `nesting_tests.rs::n7_mutual_recursion_through_regions_returns_the_base_value`、`nesting_tests.rs::n7_mutual_recursion_over_the_depth_budget_fails`、`parameter_matrix_tests.rs::a_pause_inside_a_cross_flow_recursion_group_is_rejected_at_admission` | 结构 + 恢复边界 | A→B→A region 内互调输出 `{"v":0}`、4 条 run；越界 class=`limit`/`max_depth=2`；组内暂停加载期拒绝 |
| N8 | 内外循环（loop 内 region(loop)；map 内 recursion） | 新增 `nesting_tests.rs::n8_a_loop_inside_a_loop_resumes_at_the_inner_round`、`nesting_tests.rs::n8_a_map_item_can_run_an_iterate_recursion`；帧前缀既有 `frame_tests.rs::an_iterate_body_resumes_from_the_paused_round` | 结构 + 恢复 | 内层 `outer#2/inner#2/ask`；外层 `{"n":2,"inner":30}`；map→iterate `[1,2,3]` 帧 id 精确 |
| N9 | 内外并发（parallel 内 subflow 再 parallel；map 每项起 subflow） | 现有 `frame_tests.rs::a_subflow_inside_a_map_body_gets_one_child_per_item`；新增 `nesting_tests.rs::n9_a_map_starts_one_subflow_per_item`、`nesting_tests.rs::n9_a_parallel_region_of_subflows_joins_each_reply`、`nesting_tests.rs::n5_a_subflow_region_human_pauses_only_its_parallel_branch`（暂停只影响对应分支）、`tests/http/flow_nesting.rs::a_parallel_region_of_subflows_joins_each_reply` | 结构 + 结果 + 分支暂停 | 每项 child run id `r-1.m#N%2Fs.1.leaf`；每分支 reply 精确；child 各 attempts=1 |
| N10 | 嵌套内 wait/human（depth≥2、subflow 内 region、loop body） | 现有 `frame_tests.rs::wait_and_gate_in_a_loop_body_use_frame_qualified_ids`、`pause_tests.rs::a_human_in_a_sequence_region_can_pause_and_resume`；新增 `nesting_tests.rs::n10_a_signal_wait_inside_a_subflow_region_keeps_its_frame_id`、`frame_tests.rs::a_human_timeout_inside_two_regions_fails_the_nested_node`、`frame_tests.rs::a_human_timeout_inside_two_regions_cancels_the_run`、`frame_tests.rs::a_duration_wait_inside_two_regions_resumes_after_the_deadline`、`tests/http/flow_nesting.rs::a_deep_human_inside_nested_regions_resumes_over_http`、`tests/http/flow_nesting.rs::a_wait_inside_a_subflow_region_survives_a_restart` | 恢复 | 帧限定 wait_id；超时 fail/cancel 与 wait(duration) 的 deadline/状态；深度 2 human 输出精确；wait 重启后 signal/wait_id 不变 |
| N11 | 嵌套内崩溃/断点恢复 | 现有 `tests/http/flows.rs::a_killed_daemon_recovers_the_paused_run`、`tests/http/flow_samples.rs::a_killed_daemon_recovers_the_aggregate_at_the_human_gate`、`flow_samples.rs::a_killed_daemon_reports_an_in_flight_call_as_interrupted`；新增 `tests/http/flow_nesting.rs::a_killed_daemon_resumes_a_three_level_subflow_at_the_deepest_human`、`tests/http/flow_nesting.rs::a_killed_daemon_reports_a_nested_in_flight_call_as_interrupted`（嵌套 region 内慢调用）、`tests/http/flow_nesting.rs::a_killed_daemon_reattaches_an_in_flight_subflow_run`（subflow 内慢调用硬杀 → reattach，父/子都走暂停路由、clear 收尾）、`daemon::flow_runtime::recovery_tests::a_root_run_freezes_its_document_before_writing_the_journal`（仅测试失败注入停在两步之间，断言快照先于 journal）、`tests/http/flow_nesting.rs::a_restarted_subflow_uses_the_pinned_document_after_the_definition_is_deleted`（子流定义起跑后删除，恢复仍用冻结文档）、`tests/http/flow_nesting.rs::clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery`；引擎 `engine/reattach_tests.rs::a_terminal_child_is_reattached_and_settles_the_parent` / `a_live_child_is_reattached_and_keeps_the_pause_routing`；`daemon::flow_runtime::recovery_tests`（旧 journal 无 parent 字段、compact 后靠 `<run>.parent` 旁注、父终态孤儿子 run、父活着不单独起 worker）；引擎重开见 N1/N2/N5/N6/N8 | 恢复 | 暂停/运行中硬杀 → 重启后 paused 状态与 wait_id 一致；已完成 attempts=1；嵌套 in-flight 落 interrupted 且 recover success 后输出精确；subflow in-flight 硬杀后按确定性 child id **reattach**（父视图带 `child_run`，不新开 attempt/不重派 child），子 run 不会永远 running；根 run 先 pin 后写 journal（单测用仅测试失败注入停在两步之间证明顺序，不依赖进程级 kill 时序）；孤儿子 run 落 `failed(parent_gone)` 可被 `clear` 收尾；旧 journal（无 `parent` 字段）与 compact 后（只剩 `<run>.parent` 旁注）都能正确判父子 |

## 8. 跨 flow 递归组与深度上限边界

- **组声明**：`contract.recursion = {group, measure, max_depth: 1..=64, max_calls, on_exhausted}`；
  组成员必须都声明同一 group 且 measure 严格递减（`loader/tests.rs` 的
  `a_group_mismatch_is_rejected` / `a_member_without_measure_or_max_depth_is_rejected` /
  `subflow_recursion_measure_must_decrease_across_calls`）。
- **深度夹取**：运行期上限 = `min(文档 max_depth, Drive::recursion_max_depth)`；
  `the_profile_depth_cap_applies_to_cross_flow_groups` 断言 detail 带夹取后的值，
  `nesting_tests.rs::n7_mutual_recursion_over_the_depth_budget_fails` 断言相互递归
  在 `max_depth=2` 时于第 3 层失败（class=`limit`）。
- **暂停边界**：跨 flow 递归组内的暂停在加载/起跑前拒绝（ADR-0062 §7：
  calls/measure 不落 journal，组上下文无法恢复）；测试
  `parameter_matrix_tests.rs::a_pause_inside_a_cross_flow_recursion_group_is_rejected_at_admission`。
  组外 subflow 的暂停正常传播（N5/N6）。
- **图深度 vs 递归深度**：`contract.limits.max_depth` 是**文档图嵌套深度**（加载期
  计数，`contract_limits_count_expanded_nodes_and_depth`）；递归 `max_depth` 是
  **运行期帧深度**，两者上限/错误类别不同，不要混用。

## 9. 覆盖统计

| 维度 | 行数 | 现有 | 新增 | 不支持 |
|---|---:|---:|---:|---:|
| 节点参数（1.1–1.6） | 76 | 64 | 18 | 6 |
| 边参数 | 17 | 15 | 6 | 0 |
| 运行语义 | 15 | 15 | 3 | 0 |
| 限制 | 15 | 14 | 4 | 0 |
| 恢复 | 16 | 15 | 5 | 0 |
| prune/blob | 16 | 13 | 13 | 0 |
| 嵌套结构 | 11 | 10（有现有测试引用） | 11（有新增测试） | 0 |
| pairwise 样本（§0） | 6 | 0 | 6 | 0 |

统计方法：前六个维度按“状态”列子串计数，`现有 / 新增` 同格的行在两列各计
一次，因此现有+新增可能大于行数；“不支持”按行计。嵌套结构按“现有测试列 /
新增测试列是否出现测试名”计数。新增测试函数共 43 条：

- `src/flow/engine/nesting_tests.rs`：16 条（N1–N10 引擎）；
- `src/flow/engine/parameter_matrix_tests.rs`：9 条（边/limit/不支持/非法取值/
  subflow 版本/跨 flow 组暂停拒绝/region.max/const/recursion out）；
- `src/flow/engine/nesting_retention_tests.rs`：6 条（N12–N16 引擎 + map/subflow/prune pairwise）；
- `tests/http/flow_nesting.rs`：8 条（深度 human、三层 subflow 硬杀、嵌套
  in-flight 硬杀、并发子流、嵌套 wait 重启、参数端到端、N15/N16 生命周期）；
- `src/flow/engine/frame_tests.rs`：3 条（N10 嵌套 human timeout fail/cancel、
  wait duration）；
- `src/flow/engine/tests.rs`：1 条（task retry+timeout pairwise）。

**暴露并修复的 bug**：父 run 暂停在子 run 上、且子 run 的 journal 已被
`flow.runs.clear` / 外部删除时，原来把 `JournalError::NotFound` 当成基础设施错误
抛出。现按 ADR-0055“读不回 child”在 `limit::advance_child_or_interrupt` 里只打开
一次 child journal：`NotFound` 落 `paused(interrupted)` 并把 child 绑定记进
`children`；`recover --retry` 对已有 child 绑定的父节点返回 conflict（HTTP 409），
只允许 `fail` / `success` 裁决。由
`engine/nesting_retention_tests.rs::n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision`
与 `tests/http/flow_nesting.rs::clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery`
覆盖。
