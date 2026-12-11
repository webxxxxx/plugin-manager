# 编辑器画布与交互：纯字符串视图 + 状态机，transport 留 seam

## Status

Accepted（2026-12-08），实施于 #724（P2-B）。在
[ADR-0059](0059-editor-model-and-mapping-layer.md) 的数据层之上补 UI。

## Context

P2-A 提供了 `FlowV4Doc` / `FlowV4Schema` / `FlowV4Mapping` /
`FlowV4Validate`，但没有画布、属性面板与试运行。P2-B 要交付：

- ED-1 画布：拖拽、连线、选择、删除、缩放/平移；
- ED-2 8 种节点的属性表单；
- ED-3 边属性（`on` / `when` / `join` / `port`）与非法组合提示；
- ED-4 映射 UI：字段选择、常量、表达式、默认值；
- ED-5 服务端 issue 定位到节点/字段；
- ED-7 试运行：启动 run、看事件、定位失败节点；
- layout 持久化且不改内容哈希。

约束：P4 才接 `/api/v1/flows` / `/api/v1/runs` 的 v4 投影并切换 console；
P2-B 不能等 P4，也不能用测试桩冒充真实后端。v1 编辑器在 P4 前不删除。

## Decision

### 1. 三个文件的分工

| 文件 | 职责 | 依赖 DOM |
|---|---|---|
| `view.js` | 画布/检查器/问题/运行面板的 HTML 字符串 | 否 |
| `interaction.js` | 选中、拖动、连线、视口、属性/映射写入、校验定位、run 状态机 | 否 |
| `editor.js` | DOM 外壳、事件委托、文件打开/下载、transport 调用 | 是 |

视图是纯字符串，状态机是纯方法，因此票面三条验收能在 Node guardrail 里
直接跑；`editor.js` 另有最小 fake DOM 冒烟（open/render/validate/close），
不引入浏览器或第三方 DOM 库。

### 2. 复用 v1 外壳，不复用 v1 模型

- 直接复用 `.flow-editor` / `.fe-head` / `.fe-pane` 等外壳与 CSS 变量，
  新增 `.fv4-*` 只覆盖 v4 画布/映射面板样式；v1 编辑器代码与模型不动。
- 画布是 SVG：节点 190×64，边为正交折线（出/入端口各留 26px 引线、直角处 8px
  圆角；目标在左的回边绕到两者下方，recursion 的自环走节点上方）；标签落在最长
  水平段上。跨两列以上的长边先按「直连」算；直连会切开中间节点的，改成找走廊：
  在当前画布的盒子之间挑一条离目标中线最近、整段横穿都不撞盒子的高度，换高度的
  两竖也要求是空的（源列里可能有比卡片更宽的容器框）。dagre 用 dummy 节点达到的
  是同一个效果，但按盒子找走廊不用把虚拟点写进 `layout`，手工拖乱了照样成立。
  极密的图（十几列、边又跨十几列）里找不到整段空的走廊时仍可能压到节点。
  视口 `translate + scale`，缩放夹在 0.4..2，拖空白平移，滚轮以指针为中心缩放。
- 节点/边/属性全部读写 `FlowV4Doc`，不出现 `flow.steps`。

### 3. 交互

- 顶部 palette 覆盖 8 种节点；添加时写 `layout.nodes.<id>`。
- 节点卡片：类型图标 + 节点 id 一行，第二行列输出字段（`out` 的对象键，超过三个
  折成 `+N`）；`out` 只有一个表达式时直接显示它（`out: $from /reply`、`out: $join
  [$from /a, x]`）；都没有时退到最能说明这条节点的那个字段（`uses` / `flow` /
  `mode`）。图标只用一种墨色，只表达类型、不表达状态。
- 画布右下角有小地图：节点画成小矩形、当前视口画成高亮框，点一下把视口挪过去。
- 「整理」按 dagre 的最小版：最长路径定列、层内 barycenter 排序、每层在公共中线上
  居中；**不按视口宽度换行**（换行会把本该向右的边折回来贴着别的节点走），
  装进视口交给「定位」。并行的回边在下方的绕行深度逐条错开，不会叠成一根线。
- 整理的布局是**递归**的：先把容器的 body 排好，容器再按「画布上那块区域」的尺寸
  参与父图布局 —— 展开的按框（子节点包围盒 + 16px 边距 + 42px 标题条），折叠的按
  一张 190×64 的卡片。body 的坐标整体搬进框里，兄弟节点因此会让开整块框。
- 「定位」把**看得见的**节点（含展开容器的子节点）的包围盒装进视口：只算当前图的
  卡片会漏掉容器框，子节点明明在屏外还报「已定位」。
- 节点拖动写 layout；释放后重新校验；`contentJSON()` / `contentText()` 不变。
- 右侧端口按下开始连线，释放到目标节点建 `success` 边；自连/重复边拒绝。
- 选中边可改 `on` / `port` / `when`；`join` 属于目标节点，属性面板跳过去改。
- region / recursion 双击进入 body，面包屑回根图；subflow 双击走 `enterSubflow`
  打开它引用的那份定义（跨定义下钻），面包屑上多一层「子流 <id>」。嵌套 graph
  的编辑走 `graphAt` / `addNodeAt` / `removeEdgeAt`，id 仍全定义唯一。
- 画布同时画「当前图 + 已展开容器的子图」：region/recursion 展开时画成虚线框
  （标题条带图标、id、`mode · 子节点数` 与折叠按钮），框从子节点包围盒算出来，
  拖框会带着子节点一起走；折叠后收回成一张卡片，右上角 `▸ N` 是隐藏的节点数。
  折叠态存 `layout.folded`（数组，去重、不进内容哈希），随保存写回、刷新后还在。
  容器 body 里的边只画不接选中/删除事件 —— `selection.index` 指当前图的边序；
  它们带的是负数序号，回边照样能按序错开。
- 框上照搬了卡片那对出/入端口（贴在框的竖直中点）：展开的容器同样能从框上拉线、
  也能被连入，不然「展开以后连不出线去」。
- Delete 删除选中（节点连边一起）；Escape 取消连线/关闭；文本输入里的
  Escape/Delete 不劫持。
- 无 undo/redo：P2-B 不做历史栈，交互只保留当前文档；P4 若需要再补。

### 4. 属性与映射

- 属性表单由 `FlowV4Schema` 生成：string/uses/integer/enum/boolean/json/
  object/join/wait_for/mapping/graph 十种控件；嵌套对象（policy、form、
  origin）递归渲染。
- 映射编辑器对每个键提供 `field` / `constant` / `expression` / `default`
  四种模式；`field` 模式从 `/input`、`/params`、`/const`、`/nodes/<id>/out`
  （task out 另有 `/reply`）生成字段选择器；`default` 编辑 `$default` 的
  值与兜底。
- 每次编辑后跑 `FlowV4Validate.local()`，问题面板即时更新；校验按钮可再
  接 `options.validate`（P4 的 HTTP）。问题点击调用 `locate()` 跳回节点，
  高亮对应字段（`.fv4-flagged`）。
- 画布节点按 issue/失败/运行中显示不同描边；问题在节点上打点。

### 5. 试运行 / 保存的 seam

- 试运行只接受注入的 transport：

  ```js
  { start(docJson, { onEvent, onError }), stop() }
  ```

  事件按 v4 事件 schema 消费：`run.*` 更新状态/输出/错误，`node.started`
  高亮在途节点，`node.failed` 选中失败节点并跳到它所在 graph。没有
  transport 时按钮给出「P4 接控制面后可用」，不伪造 run。
- 保存/打开在 P4 前是 **JSON 文件下载/打开**（layout 一起保存）；后端
  `/api/v1/flows` 写入在 P4 接。
- console 的 flows 页新增「v4 编辑器」入口（迁移期入口）：打开空白文档，
  可打开/下载 JSON、校验、试运行（若注入 transport）。P4 切换 console 时
  替换这个入口并删除 v1 编辑器入口。

> **2026-12-10（#892）更新**：编辑器里的「试运行」已移除。它只对当前画布做一次
> 临时 run，维护者判断不实用；运行详情、列表的「立即触发」、暂停/继续/取消保留。
> 下面 §5 的 transport seam 与 §6 的 fake transport 用例属于当时的交付记录，不再
> 存在于代码里。

### 6. 测试

`tools/check-flow-editor-v4-ui.mjs` 进 `node tools/check.mjs guardrail`：

- 从空白用 `addNode`/`connect` 画出分支 + 汇合（join any）并本地校验通过；
- 移动节点后 `contentJSON()` / `contentText()` 不变；
- 映射/图错误经 `local()` 定位，`jumpToIssue()` 选中节点并高亮字段；
- 边 on/when 编辑与 join 非法组合提示；
- 映射模式切换/默认值/增删键；
- fake transport 推 `run.*`/`node.*`，失败节点被选中；
- region body 进入/返回与嵌套编辑；
- 直角路由的五种走向、长边绕开中间节点（含源列里更宽的容器框）、整理后的前向边
  不再穿过无关节点；
- 容器框/折叠：展开画框带端口、折叠收卡片、`layout.folded` 随保存走、拖框带子节点，
  整理递归排 body 且折叠的按卡片占位，「定位」把子节点一起装进视口；
- HTML 转义；fake DOM 冒烟。
- `--self-test` 给上面每条新断言各配一条注入（改掉转义、去掉绕行、去掉容器框尺寸、
  去掉框上端口、把盒子表换成空表、整理间距、折叠尺寸、定位范围……），子进程必须
  红在对应断言上；源码按 LF 读入，Windows 检出的 CRLF 不会让注入片段匹配不上。

## Consequences

- P4 负责：`/api/v1/flows` 读写与 validate transport、`/api/v1/runs` 启动/
  事件流 transport、console 入口切换、删除 v1 编辑器；P3 的 human/wait
  事件到时在运行面板补充表单入口。
- P2-B 的 UI 在 P4 前只通过 JSON 文件与 console 迁移期入口使用；后端可写
  前不把「已保存」当作产品状态。
- 布局仍是 `layout.nodes.<id> = {x,y}`，不进内容哈希；保存/加载往返由
  P2-A 的模型测试与 P2-B 的 contentText 断言共同守住。
