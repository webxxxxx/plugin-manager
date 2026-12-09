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

父节点派发前先生成 child run id（`<父 run>.<节点事件>.<attempt>.<子 flow>`）；从子 run
暂停里续跑时把 `(attempt, run_id)` 记进 `children`，恢复按同一 `(node, attempt)` 找 child，
不再新建一条。删除/清空父 run 的运行数据不删子 run（各自独立）。

子 run 的 `run.queued` 带 `parent`（父 run id；根 run 不写这个字段），父 run 的
`children` / `child_run` 则记录这次派发的坐标。**子 run 的文档在起跑时冻结**：
与根 run 一样写 `<journal-root>/<run>.flow.json`；已有子 run 重开不覆盖快照。
定义在起跑后被改/删都不影响恢复——父 run 恢复时用快照编译，不再读当前
`flows/` 目录里的定义。

daemon 重启时 `FlowRuntime::recover` 只接 `parent = None` 的根 run；子 run 不单独起
worker（否则会和父 run 的引擎双写同一份子 journal），由父 run 打开并驱动。父 run
已终态、子 run 目录残留属于各自的 delete/clear 范围，不在这里扩大。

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

- 子 run 的文档在起跑时冻结（`<journal-root>/<run>.flow.json`）：恢复用快照，
  定义被改/删不影响已起的子 run。
- daemon 重启只恢复根 run；子 run 由父 run 打开并驱动，不单独起 worker。
- child 已终态：恢复时直接结算父节点，不重派。
- child 还活着（journal 里有 `children` 指向它）：父 run 重新接上（reattach），等它终态。
- child 从未创建：用同一个 child id 重派，不新增 attempt。
- 读不回 child：父 run 停在 `paused(interrupted)`，由操作员用 `flow.runs.recover` 裁决；
  已有 child 绑定的节点拒绝 `retry`，避免再建一条。
- 父节点 `policy.retry` 重放时新建 child；`attempt` 区分是哪一次派发。

帧坐标（`region` 的 item、`recursion` 的 round/depth）见
[ADR-0062](adr/0062-frame-coordinates-and-child-pause.md)。
