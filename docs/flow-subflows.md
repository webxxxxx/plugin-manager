# 子流（`subflow` 节点）

flow 用 `subflow` 节点跑另一条 flow：

```json
{"id": "digest", "kind": "subflow", "flow": "nightly", "version": "1.2.0",
 "in": {"$from": "/input"}, "out": {"$from": "/reply"}}
```

子流不是注册表里的服务，也不是 `uses` 绑定：节点直接写目标 flow id（`version?` 是版本 pin），
引擎从 `FlowCatalog` 读文档、校验后起一条**独立子 run**。可以继续嵌套；深度由
`contract.limits.max_depth`（部署档）与 `contract.recursion` 的声明约束，见
[ADR-0044](adr/0044-subflow-admission-and-depth.md)。

## 记录

子 run 有自己的 journal 与 `RunView`；父子关系由父 run 的 `children` 映射记录：

| 字段 | 含义 |
|---|---|
| `children[node]` | `{attempt, run_id}`：父节点这次派发对应的 child run |
| `pause_node` / `child_run` / `child_wait_id` | 子 run 暂停时父 run 的暂停投影 |

父节点派发前先生成 child run id 并写进 `children`；恢复按同一 `(node, attempt)` 找 child，
不再新建一条。删除/清空父 run 的运行数据不删子 run（各自独立）。

## 暂停

子 run 停在 `gate` / `wait_input` / `wait` / `interrupted` 时，父 run 也进入 `paused`，但
`pause_node` 指向父节点、`child_run`/`child_wait_id` 指向子 run。控制动作（submit / approve /
signal / recover）按 `child_wait_id` 路由到子 run；子 run 终态后父节点结算，父 run 自动继续。
父 run 取消会级联取消子 run；子 run 被取消不反推父 run 状态。

## 失败

| 子 run 终态 | 父节点 |
|---|---|
| succeeded | succeeded，output = 子 run 的 output（再走父节点的 `out` 映射） |
| failed | failed，`error.class`/`detail` 继承子 run 的失败 |
| cancelled（父取消） | cancelled，沿父取消路径 |
| cancelled（外部取消子 run） | failed(`cancelled`)，detail 带子 run id；父 run 按 `on_error` 收口 |

## 崩溃恢复与重试

- child 已终态：恢复时直接结算父节点，不重派。
- child 还活着（journal 里有 `children` 指向它）：父 run 重新接上（reattach），等它终态。
- child 从未创建：用同一个 child id 重派，不新增 attempt。
- 读不回 child：父 run 停在 `paused(interrupted)`，由操作员用 `flow.runs.recover` 裁决；
  已有 child 绑定的节点拒绝 `retry`，避免再建一条。
- 父节点 `policy.retry` 重放时新建 child；`attempt` 区分是哪一次派发。

帧坐标（`region` 的 item、`recursion` 的 round/depth）见
[ADR-0062](adr/0062-frame-coordinates-and-child-pause.md)。
