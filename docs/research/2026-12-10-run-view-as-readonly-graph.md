# 只读运行图：主流编排产品的运行详情是怎么画的

> 调研日期：2026-12-10（Asia/Shanghai）。
>
> 关联：`docs/specs/2026-12-07-flow-ir-and-runtime.md`、
> `docs/adr/0060-editor-canvas-and-interaction.md`、
> `docs/flow-semantics.md`。
>
> 触发需求：编排列表的流名称进入**只读运行图**（不再直接进可写编辑器），
> 节点与连线按当前 run 的状态着色，点节点看该节点的输入/输出；运行详情里
> 的暂停/恢复/审批/重试也要能在图里完成。

## 0. 摘要

主流产品在这件事上已经收敛成同一个形状：

1. **运行视图复用编排画布**，不是另画一张图。节点位置、连线和分组都用
   定义里保存的布局，只把编辑态样式换成状态色。
2. **节点颜色 + 图标**表示状态（成功 ✓、失败 !、跳过/未执行灰），不靠颜色
   单通道；运行中的节点用呼吸/流动动画表示“还在走”。
3. **连线是二等的状态载体**：走过的路径绿、失败路径红、在途虚线流动、
   没走到的灰。大多产品不做逐条连线的独立状态机，只按源节点/目标节点推导。
4. **点节点出输入/输出**，不跳页。n8n 是双栏 NDV（Input / Output，Schema /
   Table / JSON 三视图），Azure Logic Apps 是右侧面板（Inputs / Outputs /
   Errors），Kestra 是任务详情（logs / replay）。
5. **运行级动作放在图页顶部**：暂停/恢复/取消/重试/审批，和状态徽标在同一
   行；运行中的视图自动刷新，终态停止。
6. **只读就是只读**：没有节点列表、属性检查器、拖线和删除；想改定义要显式
   点「编辑」。

我们的对齐结论见 §4，数据缺口见 §5，票拆分见 §6。

## 1. 对照

| 产品 | 入口 | 画布 | 节点状态 | 连线 | 点节点 | 运行动作 | 实时 |
|---|---|---|---|---|---|---|---|
| **n8n** | 工作流的 Executions 页 → 打开一次执行 | 同一张工作流画布，只读 | 执行过的节点打绿色 ✓；失败红；脏节点换成黄色三角/不同边框 | 连线跟着执行路径显示 | 双击节点开 NDV：Input / Output，Schema / Table / JSON 三种视图 | Executions 列表里重试/复制到编辑器 | 执行时画布实时更新 |
| **Temporal** | Workflow Execution 页 | 事件图（Compact / Timeline / Full History） | 圆点/线着色：绿=完成、红=失败、虚线红=重试中、虚线紫=挂起 | 挂起的连线虚线并向前流动 | 点事件组展开 summary；再进完整事件历史 | 终止/取消/重置等在工作流页顶部 | Liveness：新事件实时推入 |
| **Airflow** | DAG → Graph 视图 | 同一张 DAG 图 | 任务格按状态着色（success 绿、running 黄绿、failed 红、up_for_retry 金、upstream_failed 橙、skipped 粉） | 不单独着色，靠节点色 + tooltip | 点任务格看日志、标记成功/失败/清除 | 任务级动作在任务实例页 | 自动刷新 |
| **Prefect** | Flow Run 页 | 运行 DAG | 状态类型（Scheduled / Pending / Running / Paused / Completed / Failed / Crashed / Cancelled）各有配色 | 跟随任务状态 | 点任务 run 看详情与结果 | 取消/暂停/重试 | 轮询/自动刷新 |
| **Kestra** | Executions → 一次执行 | Topology / Gantt | 任务节点绿=SUCCESS、红=FAILED | 跟随任务状态 | 点任务节点看日志、replay、改状态 | Replay / kill 在详情页 | 执行中自动刷新 |
| **Azure Logic Apps** | Run History → 一次运行 | 运行历史里的步骤列表（可切图） | 每步：成功/失败/跳过/运行中/等待/取消/超时/重试成功，各有图标 | 步骤顺序 | 点步骤开右侧窗格：Inputs / Outputs / Errors | 重跑、取消 | Run History 刷新 |
| **Camunda Operate** | Process Instance | BPMN 图，叠加状态 | 活动节点按状态着色（完成/失败/取消/进行中） | BPMN 顺序流 | 点活动看变量、事件 | 取消/迁移等 | 运行中刷新 |

引用：

- n8n：[Work with data（NDV 输入/输出与 Schema/Table/JSON）](https://docs.n8n.io/build/work-with-data)；
  [Understand dirty nodes（脏节点黄色三角）](https://docs.n8n.io/build/understand-workflows/understand-executions/understand-dirty-nodes.md)；
  [View executions for a single workflow](https://docs.n8n.io/build/understand-workflows/understand-executions/view-executions-for-a-single-workflow.md)。
- Temporal：[Improving the Workflow experience: Temporal's new UI](https://temporal.io/blog/the-dark-magic-of-workflow-exploration)。
- Airflow：[UI Overview（Graph 视图按颜色识别失败/重试，点任务看日志）](https://airflow.apache.org/docs/apache-airflow/stable/ui.html)；
  [`airflow.utils.state` 的 `state_color`](https://airflow.apache.org/docs/apache-airflow/2.11.1/_modules/airflow/utils/state.html)。
- Prefect：[States（状态类型与配色）](https://www.prefect.io/docs/v3/concepts/states)。
- Kestra：[Executions（topology 绿/红，点节点看日志/replay）](https://kestra.io/docs/ui/executions)。
- Azure Logic Apps：[查看工作流状态和运行历史记录（步骤状态表、Inputs/Outputs/Errors 窗格）](https://learn.microsoft.com/zh-cn/azure/logic-apps/view-workflow-status-run-history)。
- Camunda：[BPMN 图上叠加运行状态（Operate API）](https://camunda.com/blog/2023/09/monitor-process-instance-progress-bpmn-diagram-operate-api/)。

## 2. 六条共性

### 2.1 复用画布，不重写布局

所有产品都把运行态画在同一张图上：位置来自定义（或 BPMN 的布局信息），
运行视图只换样式。这样“我上次看到的那条流”和“它这次怎么跑的”是同一个
空间记忆，不用重新认路。

### 2.2 状态 = 颜色 + 图标 + 文字

- 颜色给“一眼”，图标给色弱用户和第二眼，文字（状态徽标/悬浮提示）给精确值。
- 失败不能只靠红色：Airflow 有 tooltip，n8n 有红色边框 + 图标，Logic Apps
  每一步都有状态图标。
- “未执行/跳过”必须和“运行中”区分开：前者是灰/淡，后者是蓝/绿并有动画。

### 2.3 连线只做路径状态

没有产品让用户手工给连线上色。连线颜色是**推导**出来的：

- 源节点成功 → 绿；
- 源节点失败 → 红；
- 源节点还在跑 → 蓝色虚线流动；
- 源/目标没执行 → 灰。

Temporal 把“挂起”做成虚线流动，是这里唯一需要动画的状态。

### 2.4 点节点看输入/输出

n8n 是 Input/Output 双栏 + Schema/Table/JSON 三视图；Logic Apps 是
Inputs/Outputs/Errors；Kestra 是 logs。共同点：

- 面板贴着画布，不跳页；
- 默认先给最有用的一栏（失败的节点先看输入，成功的节点先看输出）；
- 大内容可展开，列表里只给预览。

### 2.5 运行级动作与状态同处

暂停/恢复/取消/重试/审批和状态徽标在同一行，不需要先回列表再进详情。
暂停中的表单/审批在详情面板里完成。

### 2.6 实时到终态

运行中的图随事件更新；到终态后停止自动刷新，避免无意义的请求。

## 3. 我们现状

- 编排列表的流名称直接进**可写编辑器**（`openFlowDocument`），没有运行图。
- 运行详情是弹框里的**表格**（节点状态、尝试、输出），没有画布。
- 节点状态已有：`started / succeeded / failed / skipped / pending / cancelled`，
  颜色只用在文字徽标上；连线没有状态。
- **节点输入没有进 journal / RunView**：只有 `node.started.admission`
  （每条入边的 on/when/armed）与节点输出。要看真实输入，引擎需要在派发时
  把 `task.in` / `subflow.in` 求值结果记下来（§5）。

## 4. 对齐后的设计

### 4.1 入口

| 入口 | 行为 |
|---|---|
| 编排列表 · 流名称 | **不变**：仍进可写编辑器（现有功能保留） |
| 运行记录 · 图图标 | 打开只读运行图，定位到该 run |
| 运行记录 · 眼睛 | **不变**：运行详情弹框（暂停/恢复/审批/逐次执行表） |
| 运行图顶部 · 运行详情 | 打开同一弹框；图不开第二条事件流，切过去时先停图页的流 |

只读图是**多出来的一个查看入口**，不替代编辑器，也不替代运行详情弹框。

「只读」的边界：没有节点列表、属性检查器、拖线、删除、保存；画布可缩放/
平移，节点可点选。想改定义必须显式点「编辑定义」。

### 4.2 颜色与图标

状态色沿用现有 token，不新增一套品牌色：

| 节点状态 | 节点底色 | 边框 | 图标 | 连线 |
|---|---|---|---|---|
| `succeeded` | `--ok-soft` | `--ok` 实线 | ✓ | 绿实线 |
| `failed` | `--danger-soft` | `--danger` 实线 | ! | 红实线 |
| `started` | `--brand-soft` | `--brand` 实线 + 呼吸 | ● | 蓝虚线流动 |
| `pending` | `#fff8e6` | `#b45309` 实线 | ◷ | 琥珀实线 |
| `skipped` | `#f8fafc` | `#c3ccda` 虚线 | – | 灰虚线 |
| 未执行 | 白 | `#d9e1ee` 虚线 | · | 灰虚线 |
| `cancelled` | 白 | `#c3ccda` 虚线 | × | 灰虚线 |

图例固定在画布左下角（成功/失败/运行中/待重试/跳过/未执行），和颜色一一对应。

### 4.3 节点抽屉（点节点）

右侧 388px 抽屉，不遮住整张画布：

```
check_address   [任务]                    ×
[失败]  第 2 次尝试 · 共 3 次
[timeout：provider 超过 30s 未返回]
[输入] [输出] [执行]
<JSON 原文，等宽、可滚动>
[查看完整输入]            [从这个节点重试]
```

- 默认栏：失败节点先开「输入」，其它节点先开「输出」（对齐 n8n 的排障习惯）；
- 错误横幅在标签页上方，优先级最高；
- `truncated`/`blob` 输出复用现有「查看完整输出」；
- 失败节点 + 失败 run 才显示「从这个节点重试」（现有 `retryNodeButton`）。

### 4.4 顶部运行条

```
order-sync  v1.2.0  run_01JCK7R4M2  [失败]  12-10 12:41:07 · 8.4s     [定位] [运行详情] [关闭]
```

- 图页是**查看器**：暂停/恢复/取消/审批/删除记录都不在这里做，点「运行详情」
  进现有弹框；弹框关闭后回到运行记录列表。
- 不在图页做运行选择器：从哪条运行进来就看哪条；换一条回运行记录列表再点。
- 顶部只显示状态、时间/耗时与暂停原因；暂停时「运行详情」是处理入口。

### 4.5 实时

沿用现有 run SSE（`startRunStream` + `Last-Event-ID` 续传）：

- `snapshot` 帧直接替换图上的 run 投影；
- 普通事件 350ms 防抖后拉一次权威投影；
- 终态停止事件流；
- 切 run 时先停旧流再开新流。

### 4.6 非目标（本轮不做）

- 子流/递归的跨 run 下钻（先只显示本层节点；子流节点的 `child_run` 用
  徽标提示，后续票再做）；
- 逐条边的独立状态机（按源/目标节点推导已经足够，和主流一致）；
- 编辑能力（图页只读）。

## 5. 数据缺口：节点输入

`RunView.nodes[id]` 目前只有 `state / attempts / output / blob / preview /
error`。要显示「输入」，引擎必须在派发时把输入记下来：

- `task`：`eval_mapping(task.in)` 的结果（provider 实际收到的 payload）；
- `subflow`：`eval(subflow.in)` 的结果；
- `recursion`：首轮 `in`（缺省是调用方帧的 input）；
- 其它节点（`value` / `human` / `wait` / `region`）没有统一 `in`，显示
  「该节点类型没有输入映射」。

落盘位置沿用现有输出投影：`node.started` 增加可选 `input`，超预算时走
`<journal-root>/<run>/blobs/<sha256>` + preview；`RunView` 与 SSE 都带同一份
投影。这样不需要新事件类型，也不会把 1 MiB 本机管理帧撑破。

## 6. 票拆分

1. **#897**（后端，已合入）节点输入记入 journal 与 RunView：
   `node.started.input`、blob 投影、`NodeView.input/input_blob/input_preview`、
   视图预算、恢复路径；
2. **#898**（前端）运行记录的图图标进入只读运行图：状态着色、连线推导、
   节点输入/输出抽屉、图例、SSE 实时；运行详情弹框与编辑器保持原样；
3. 后续票（按需）：子流下钻。

## 7. 2026-12-11 更新：查看图跟编辑器对齐

三件事落进了 `run-canvas.js` / `flows.js`：

- **按保存的状态显示**：查看图读定义里的 `layout.folded`。保存时是展开的，
  这里也展开（画框、子节点直接画在画布上、连线接框边）；保存时是折叠的，这里
  就只有一张卡片，双击照旧下钻。位置一直用的 `layout.positions`，这回把折叠也
  算进来，等于「我上次看到的那张图」在查看页原样复现。画布上因此可能同时有好
  几层的节点，`render()` 额外交出 `paths`（节点 → 它所在那一层的路径），抽屉要
  按那层路径取运行数据，否则递归里的子节点会读成「未执行」。
  展开的框和折叠的卡片交互一致：都能双击进去；内联展开的递归也拿到自己的帧
  选择器（选择器覆盖「看得见的」产帧容器，不只是下钻路径上的祖先），否则展开
  的体只能看「全部帧」合并出来的状态。
- **导航地图**：右下角一张小地图（节点小矩形 + 当前视口高亮框），点一下就跳到
  那里。和编辑器的小地图同一套数学（`xMidYMid meet` 的逆映射），只挪视口不改
  缩放。
- **缩放更跟手**：滚轮按 `deltaMode` 归一（行/页/像素三种设备），缩放锚在指针
  上；工具条给 ＋ / － / 适应，键盘 ＋ / － / 0 同样可用。上限 2.5、下限 0.25。

和 §2.1 的关系：这条共性现在是真的「复用同一张图」—— 同一个定义、同一份
layout，编辑器怎么摆，查看图就怎么摆。
