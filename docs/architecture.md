# svcd 架构总图

> 状态：v1.0（2026-11-16）。命名已定，见第 15 节与 ADR-0011 / ADR-0012。
> 这份文档是全组唯一的「总图」：加模块、加协议、判断一处改动该落在哪一层，先看它。
> 词表见 [GLOSSARY.md](../GLOSSARY.md)；已定决策见 [docs/adr/](adr/)；测试分层见 [testing.md](testing.md)。

## 0. 一句话

svcd 是一个**服务的运行时**：把定义或 `.spk` 变成服务，让服务在本机活着，把多个服务组合成新服务，并能决定它们在多台机器上怎么摆放。

「服务」是唯一的名词（`kind` 有 core 与 plugin 两种），其余都是动词。

## 1. 两个轴

**横向**是系统对服务做的四件事；**纵向**是代码的六个层。

| 层 | 管理 manage | 监督 supervise | 编排 flow | 集群 cluster |
|---|---|---|---|---|
| 装配点 | `daemon.rs` / `main.rs`：把下面所有层装起来，不含业务 | | | |
| **L5 对外面** | 命令 | 状态查询 | 流的定义 | 节点列表 |
| **L4 服务器** | `control`（命令行通道）· `http` · `mcp` · 准入——**一行共用** | | | |
| **L3 领域** | `manage` | `supervise` | `flow` | `cluster` |
| **L2 内核** | 契约 · 目录 · 调用 · 失败 · 投影——**一行共用** | | | |
| **L1 线格式** | 消息信封 · 契约线（stdio/raw）· 控制线 · WS 帧——**一行共用** | | | |
| **L0 平台** | 路径 · 日志 · 配置 · 进程/线程 · 设备兼容 · 内容存储——**一行共用** | | | |

三个直接推论：

1. **只有 L3 被切成四块**，其余行整行共用。所以顶层目录约 11 个，不是 4×6 个——共用的东西只该有一份。
2. **越往下越稳定**：路径解析十年不变，编排语法一定会改。所以依赖只能从上往下。
3. **L4 只有一行**：命令行、网页、MCP 都从这一层进。加一种协议只动 L4 和 L5。

### 1.1 依赖方向

```mermaid
flowchart TB
    compose["装配点 L6<br/>daemon.rs / main.rs"]

    subgraph L5["L5 对外面"]
        face["face"]
        cli["cli"]
        desktop["desktop（gui）"]
    end

    server["L4 服务器<br/>control · http · mcp · auth"]
    domain["L3 领域<br/>manage · supervise · flow · cluster"]
    kernel["L2 内核<br/>契约 · 目录 · 调用 · 失败 · 投影"]
    wire["L1 线格式<br/>消息 · 契约线 · 控制线 · WS"]
    platform["L0 平台<br/>路径 · 日志 · 配置 · 进程/线程 · 存储"]

    compose --> face
    compose --> cli
    compose --> desktop
    compose --> server
    face --> server
    cli --> server
    cli --> desktop
    face -.->|允许跨层向下| domain
    cli -.->|允许跨层向下| domain
    server --> domain
    domain --> kernel
    domain --> wire
    domain --> platform
    kernel --> wire
    kernel --> platform
    wire --> platform
```

图里只画**允许的依赖方向**，实际边是它的子集；任何向上的边都是 `dep-lint` 违规。跨层向下（虚线）允许，不要求逐层经过。

## 2. 六层：知道什么，不知道什么

| 层 | 知道 | **不知道**（更重要） |
|---|---|---|
| L0 平台 | 文件在哪、怎么起进程、配置文本长什么样 | 「服务」这个词 |
| L1 线格式 | 字节怎么切成一条消息、消息怎么写成字节 | 这条消息是什么意思 |
| L2 内核 | 服务契约、能力、一次调用、失败类别、预算 | 进程、socket、HTTP、文件 |
| L3 领域 | 怎么把定义变成服务、怎么让它活着、怎么组合、怎么摆放 | HTTP 头，JSON 字节 |
| L4 服务器 | 连接、协议握手、鉴权、流式 | 插件是什么 |
| L5 对外面 | 哪个 URL 或哪条命令对应哪个能力 | 不拥有连接、不持有资源（`desktop` 的客户端例外见 §7） |

**依赖**：A 调用 B 就叫「A 依赖 B」，箭头指向 B。单向 = 只能 A→B。

**为什么必须单向**：今天 `api.rs` 同时是 L4 的引擎、L5 的端点、L1 的帧机，3719 行；改一个协议要动三层。如果 L3 也去读 HTTP 头，将来加 gRPC 就要再改一次业务。

## 3. 四个动词

| 动词 | 做什么 | 今天 |
|---|---|---|
| **管理** manage | `.spk` 或定义 → 服务；改配置、卸载 | 有 |
| **监督** supervise | 让服务在本机活着：启停、崩溃重启、daemon 重启后接管 | **有（唯一跑通的）** |
| **编排** flow | 工作流：`flow/2.0` 定义、DAG 调度、触发器与 journal 恢复；run 不是注册表里的服务 | v4 控制面运行时（ADR-0065）：`flow.defs` / `flow.runs.*` 控制方法、控制台编排页与 v4 编辑器；durable activity（ADR-0083）的 WorkView 与 `flow.worker.*` / `flow.requests.*` 控制面；v1 `orchestrate` 实现已删除（#726） |
| **集群** cluster | 决定服务在哪台机器上运行 | 无 |

`storage` 不是动词，也不是一个领域：它是这四件事共用的**调用基础设施**——大参数不进帧、只传引用（`$blob`），真正的字节存在平台层的内容存储里。见第 5、6 节。

### 3.1 监督状态机

```mermaid
stateDiagram-v2
    [*] --> Stopped
    Stopped --> Starting: Start / Spawn
    Failed --> Starting: Start
    Backoff --> Starting: BackoffElapsed
    Backoff --> Stopped: Stop
    Starting --> Running: Ready（无 started 动作）
    Starting --> Starting: Ready 被门控，started 运行中
    Starting --> Running: started 退出 0
    Starting --> Stopping: started 失败或超时
    Starting --> Backoff: SpawnFailed / 未就绪退出（可重试）
    Starting --> Failed: 同上且达到失败上限
    Starting --> Stopping: StartTimeout
    Running --> Stopping: Stop
    Running --> Backoff: 崩溃且可重试
    Running --> Failed: 崩溃且达到失败上限
    Running --> Stopped: clean exit（on-failure / never）
    Running --> Running: clean exit + remain_after_exit
    Stopping --> Stopping: StopTimeout（升级为强杀）
    Stopping --> Stopped: StopSettled
    Stopping --> Failed: KillTimeout
```

`Failed` 不是终点：显式 `Start` 仍可重新进入 `Starting`。`lifecycle.started` 声明后，Ready 不再直接进 `Running`：它被门控到钩子退出 0，钩子失败或超时走 `StartTimeout` 同一条停止路径。daemon 重启后的接管直接把状态恢复到 `Running`，不是上面任何一条事件边。

## 4. 契约：全系统唯一的连接点

**服务契约** = 一个服务对外承诺的东西：能力面、调用信封、生命周期义务、健康语义、它可能给出的失败类别。

只要实现契约，就是服务。于是：

| 实现方式 | 谁负责 | 状态 |
|---|---|---|
| 本机进程（stdio） | `supervise` | 有 |
| 内置（svcd 自己的 core 服务） | `supervise` | 有 |
| 工作流（一条 flow） | `flow` | 有（ADR-0057 / ADR-0065；v4 不再是注册表里的复合服务，ADR-0052 已 superseded） |
| 远程节点 | `cluster` | 无 |

由此得到三条免费的性质：

- **v1 的复合服务模型已删除**：flow 不再注册成服务、没有 launcher 与生命周期；run 由 `FlowRuntime` 自己推进（ADR-0065）。
- **递归由 `subflow` 节点表达**：子 run 与父 run 各自有 journal，父子关系由事件记录（见 `docs/flow-subflows.md`）。
- **远程对编排透明仍是方向**：flow 只认 `uses`/绑定，背后是本机还是远程由绑定解析决定。

### 4.1 接口形状（ADR-0013）

契约是一个**值**（`Contract`）+ **两个入口**（`call` 完成回调、`lifecycle(Ensure|Quiesce|Probe)`），实现由 `ImplRef{tag}` 交给装配点注册的 adapter——所以新增运行载体只加一个 adapter，不改内核。能力面显式声明并带 `effect` / `idempotent` / `stream`；失败是 `{class, retry: Now|Never|After(t), detail}`，`detail` 不可被上层解析；死亡与超时按**判定时刻的客观状态**归类。

完整决定见 [ADR-0013](adr/0013-service-contract-interface.md)；复合服务的 v1 边界（root 定义、0 或 1 个能力、单机执行、加载期校验）见 [ADR-0014](adr/0014-composite-service-v1-boundary.md)。

槽是所有 `exec` 服务的默认载体：`exec` 存在即由监督槽唯一拥有，调用点在每次能力调用（builtin 与 `<id>.start` 工具除外）构造 `SlotWire`。`ImplRef` 只用于槽之外的载体（内置 `svc`；未来的复合/远程）；因此没有 `tag=process` —— process 不是第二种载体，只是槽里的一个进程。互斥由注册表边界强制（`Service::carrier` + `Registry::insert` / `replace`），一致性断言按入口划分：`SlotWire` 过调用面，生命周期用委托断言。见 [ADR-0015](adr/0015-exec-services-default-to-slot.md)。

### 4.2 一次 `tools/call` 的路径

```mermaid
sequenceDiagram
    autonumber
    participant C as MCP 客户端
    participant D as Daemon
    participant I as Instance
    participant SW as SlotWire
    participant S as Slot
    participant P as 插件进程

    C->>D: tools/call
    D->>I: call(Invocation, done)
    I->>SW: Wire::call
    SW->>S: SlotHandle::submit
    S->>P: tools/call 帧
    P-->>S: notifications/progress
    S-->>C: progress（原通道）
    P-->>S: final response
    S->>SW: done(outcome)
    SW->>I: done（类别归一）
    I->>D: done
    D-->>C: tools/call result
```

daemon 只递交调用，不等待；slot 事件循环在完成/超时时调用 `done`，所以慢插件占 pending 表而不是线程。progress 走原客户端通道，最终结果走 `done`。flow step 没有控制通道：它把 `EventSink` 交给 `Wire::call`，事件按 `(step, attempt)` 记进 run 记录，结果仍是单值（#523）。

所有能力调用都先进入调用作业（call job）内核（ADR-0070）：作业带 id、owner
（插件 / flow run / 插件页面作用域 / 管理面操作者）、状态、等待预算、执行预算、取消令牌与结果
或失败。同步的 `tools/call`、`svcd.call` 与 flow step 是「提交并等待」：等待
窗口到期返回原 `Timeout` 并终止工作；通过 `svcd.job_*` 提交的作业等待窗口到期
只返回 `running + job_id`，工作继续到执行预算到期或显式取消。插件页面另经
`/plugin-ui/{id}/{token}/rpc` 的显式 `jobs.start` / `jobs.wait` / `jobs.get` /
`jobs.cancel` 使用同一内核（ADR-0072），owner 是页面 token 绑定的 `JobOwner::Ui`
作用域，`tools/call` 契约不变。三类载体统一：
等待到期不终止工作，只有执行预算到期或显式取消才终止（slot 发
`notifications/cancelled` 并丢弃迟到结果，hook 杀进程树，builtin 按自己的取消
语义）。普通同步调用与带 `purpose` 的内部作业只在 daemon 内存留临时记录；只有 job API
提交的非内部作业写 `<data>/run/jobs/index.json`（元数据）与 `<id>.result.json`（结果，
按需读取），daemon 重启把运行中的标 `interrupted` 且不自动续跑。

## 5. 目录

```
src/
  main.rs                     多入口分派（argv[0]）
  daemon/                     装配点：装配所有模块 + 事件循环 + 关停（#228–#230）
    mod.rs                    Daemon 宿主：字段、构造、Api 句柄
    bootstrap.rs              启动序列：配置、日志、通道、服务加载
    assembly.rs               HTTP 面装配与 bind 解析
    driver.rs                 控制通道循环：drain / handle / dispatch
    tools.rs                  tools/list 快照、分页与 tools/call 投影
    jobs.rs                   调用作业表（ADR-0070）：状态、等待者、TTL/容量与持久化
    job_api.rs                svcd.job_* 能力：owner 隔离、执行预算、载体取消
    plugins.rs                install / uninstall / enable 的跨域编排
    events.rs                宿主与插件事件适配器：白名单、已知插件命名空间、进程身份、通知投递、reset 与插件发布
    shutdown.rs               多调用入口的 stop 客户端
    tests.rs                  装配点的行为测试（只在 cfg(test) 下编译）

  kernel/                     L2 内核（四动词共用，只有定义与判定）
    mod.rs
    contract.rs                 服务契约：能力面、调用信封（含 $blob 引用）、生命周期义务、健康
    registry.rs                 注册表：定义、能力索引、依赖与环检测
    invoke.rs                   一次调用：超时、重试、取消、预算
    failure.rs                  失败类别 + 可重试性 + 汇合聚合
    events.rs                   宿主与插件事件总线：有界环、seq、实时订阅、reset 与插件发布（ADR-0074/0078）
    job.rs                      调用作业的状态/owner/视图类型（ADR-0070）
    projection.rs               状态与运行面 → 各对外面的唯一来源（值投影；协议投影在面）
    script.rs                   脚本动作与重启策略的文本判定（manage 与 supervise 共用）
    layout.rs                   插件目录与 manifest 路径规则（manage 与 supervise 共用）
    peer.rs                     通道对端判定（manifest 校验与监督加载共用）
    hook.rs                     hook 端口：manage 声明、supervise 执行

  manage/                     L3 领域·管理
    mod.rs                      唯一对外接口
    model/  manifest.rs  ustar.rs  layout.rs  hooks.rs
    check/  verify.rs  trust.rs  compat.rs  interpreter.rs
    ops/    install.rs  uninstall.rs  import.rs  export.rs  bundle.rs  scan.rs

  supervise/                  L3 领域·监督
    mod.rs
    model/  entry.rs  machine.rs  record.rs  definition.rs
    check/  restart.rs  backoff.rs  oneshot.rs  reconcile.rs
    ops/    host.rs  lifecycle.rs  rescan.rs  probe.rs  invoke.rs  factory.rs  slot.rs  hook.rs  restart.rs

  flow/                       L3 领域·编排（ADR-0057 / ADR-0065；P4 #726 起唯一实现）
    mod.rs
    doc.rs  validate.rs  compile.rs  loader.rs  store.rs  catalog.rs  deployment.rs
    binding.rs  provider.rs  policy.rs  params.rs  expr.rs  form.rs
    event.rs  run.rs  runlog.rs  stream.rs  worker.rs
    journal/  mod.rs  store.rs  reader.rs  config.rs
    feed/     mod.rs  live.rs                run 事件的 SSE 重放与实时订阅
    engine/   mod.rs  scheduler / pause / frame 测试
    run/      mod.rs 与 run 投影测试
    loader/   定义加载测试

  cluster/                    L3 领域·集群（同上）
    model/  node.rs  placement.rs
    check/  eligibility.rs
    ops/    remote.rs  heartbeat.rs  failover.rs

  wire/                       L1 线格式：字节 ↔ 消息
    mod.rs
    message/  rpc.rs  envelope.rs        共享消息信封
    contract/ stdio.rs  raw.rs           daemon ↔ 插件实例
    control/  channel.rs  client.rs      daemon ↔ 命令行
    ws/       frame.rs  accept.rs

  server/                     L4 服务器：协议会话
    mod.rs
    handle.rs       服务器循环的停止/唤醒句柄（两种宿主共用）
    control/  listener.rs  client.rs   命令行通道与出站管理流也是服务器（#124）
    http/     contract.rs  dispatch.rs  engine.rs  server.rs  stream.rs  driver.rs  pool.rs  budget.rs  wire.rs
    mcp/      session.rs  transport.rs  progress.rs
    auth/     gate.rs  token.rs  session.rs

  face/                       L5 对外面：端点与投影
    mod.rs
    api.rs           /api/v1；处理函数按域拆在同目录（api/{call,config,disk,dispatch,flow,installs,logs,settings,tests,upgrade}）
    plugin_ui.rs     /plugin-ui 静态资源与实时路由的入口（#115/#122）
    static_site.rs   /static 静态站点：配置根、目录重定向、点文件与越界拒绝
    asset.rs         静态资源文件的 sans-IO 响应（ETag/304、file send；plugin UI 与 static 共用）
    console.rs       控制台内嵌资产表（构建期递归清单；`/` 与 `/assets/*`）
    console_tree.rs  `src/assets/static/` 的构建期遍历器（build.rs 与测试共用）
    console_events.rs 控制台快照总线：`ConsoleHub`（`/api/v1/ws` 的订阅来源，SSE 已于 #567 删除）
    console_ws.rs    `/api/v1/ws` 的 sans-IO handler（#564）：同一条总线上的 WebSocket 推流
    plugin_streams/  /plugin-ui SSE · WS · raw 的 sans-IO handler（#122）
    mcp_tools.rs     能力面 → tools/list；MCP 的 envelope 投影（工具结果、拒绝）；`svcd.*` 管理工具表在 `wire/control/management.rs`（控制方法、MCP 拼写与 flow 事实的唯一来源）
    mcp.rs           `mcp` 入口：MCP 客户端 ↔ svcd 的 stdio 桥（era 装饰、分页渲染、legacy 握手、管理工具→控制方法翻译）
    routes.rs        method/path → owner、405 Allow、body policy 的唯一来源
    blob.rs  blob_upload.rs  export.rs
    install.rs       /api/v1/plugins 与 /api/v1/import 的入口与共享响应（#121）
    install/         upload.rs  install_flow.rs  import_flow.rs  backup.rs（#235）

  cli/                        L5 对外面：命令行
    mod.rs  svc.rs  plugin.rs  flow.rs  status.rs  upgrade.rs  svcd.rs

  desktop/                    L5 对外面：`svc ui` 桌面客户端（`gui` feature）
    mod.rs                      `svc ui` 参数 → 分离客户端 / 打开窗口 / 快捷方式命令
    args.rs                     `--plugin`、`shortcut add|remove|list` 的语法
    relaunch.rs                 把 GUI 客户端分离到后台，等待启动状态后返回
    shell.rs                    wry/tao 主窗口、插件窗口、托盘、单实例事件循环
    shell/event.rs              事件循环的 UserEvent（托盘、IPC、单实例、后台结果）
    shell/boot.rs               daemon 启动 worker、BaseReady 与启动状态
    shell/close.rs              关窗策略、插件停止与托盘动作派发
    bootstrap.rs                daemon 未运行时异步执行 `svcd start` 并等待 loopback
    status.rs                  父/子进程的一次性启动状态文件
    plugins.rs                  从已安装 manifest 读托盘菜单与单选组
    traycmd.rs                  托盘动作：能力调用计划、后台投递、状态轮询与 shell 逃生口
    assets.rs                   manifest `icons` 的本地路径与 RGBA 解码
    watch.rs                    轮询控制通道，插件停止后关闭它的窗口
    instance.rs                 每用户单实例：instance.lock + 私有状态文件 + loopback 转发
    shortcut.rs                 快捷方式命令、每用户索引、命名与图标入口
    shortcut/format.rs          Windows `.lnk` / Linux `.desktop` / macOS `.app` 写出与外壳通知
    shortcut/prune.rs           索引与 daemon 服务列表对账：probe、plan、apply
    base.rs  http.rs            daemon 端口发现与唯一的 loopback GET
    window.rs  native.rs        主/插件窗口构建、控制台隐藏、外部链接
    tray.rs  ipc.rs             托盘菜单枚举、主窗口 IPC 信封
    page.rs  paths.rs  icon.rs  启动/不可达页、用户目录与托盘图标

  platform/                   L0 平台：宿主资源与 OS 能力
    mod.rs
    paths.rs  config.rs  config_file.rs  log.rs  compat.rs
    settings/  env.rs  values.rs  close_action.rs  配置键解析与环境覆盖
    locations.rs  插件位置索引（ADR-0030：多根下每个插件在哪个根上）
    host/  proc.rs  threads.rs  wake.rs  zerocopy.rs  notify.rs  signal.rs
    storage/  meta.rs  path.rs  upload.rs  part.rs  gc.rs    内容寻址存储（原 blob）

  selfinstall/                特例：宿主领域（注册服务、PATH、卸载器）
    mod.rs  plan.rs  plan/scm.rs  execute.rs  service_win.rs
    upgrade.rs               检查更新、下载/校验/解包（#264）；CLI 与 /api/v1/upgrade 共用
    upgrade/swap.rs          归档里的四个名字装进安装目录 + Windows 自替换与其 .old 残留（#440）
```

**step 6（#170）已按本树整文件搬迁**：文件进了对应目录但内容没切。`api.rs` 已在 #173 拆完端点、#205 整文件溶解（连接驱动与每连接循环 → `server/http/thread_loop.rs`，装配 → `daemon.rs`，目标树里不再有它）；`platform/storage` 的五文件已在 #175 拆完（`meta` / `path` / `upload` / `part` / `gc`）；`supervise` 的 `model/` 与 `ops/` 已整文件落位（#176）；`check/` 已落 `backoff` / `restart`（#178）、`oneshot`（#191）与 `reconcile` 的纯判定（#192）；`manage` 的 `check/` 与 `ops/` 已整文件落位（#177）；`plugin.rs` 的第一、二切片已落地（扫描 → `manage/ops/scan.rs` #186；布局 → `manage/model/layout.rs`、config → `manage/ops/config.rs` #187；安装生命周期 → `manage/ops/install_plugin.rs` #188；check 段 → `manage/check/plugin.rs` #189；导出与 uninstall → `manage/ops/{export_plugin,uninstall}.rs` #190）；`package.rs` 三段已拆完：清单类型 → `model/manifest.rs`（#181）、tar 编解码 → `model/ustar.rs`（#182）、校验与 manifest 解析 → `check/verify.rs`（#184）、staging 与导出计划 → `ops/{install,export}.rs`（#185）。两个壳已在 #227 溶解：`package.rs` 与 `plugin.rs` 的 54 个测试按被测模块落回 `check/verify.rs` / `ops/install.rs` / `model/ustar.rs` / `ops/scan.rs` / `check/plugin.rs` / `ops/config.rs` / `ops/install_plugin.rs`，共用的包与插件树构造器收进 `manage/test_support.rs`（与 `platform/test_support.rs` 同构），`src/manage/{package,plugin}.rs` 不再存在。`wire/ws/{frame,accept}.rs` 已从 `server/http/wire.rs` 与 `face/uichannel.rs` 收进 L1（#206：帧与握手是字节格式，L4/L5 不再持有）。`selfinstall/` 已拆成 `plan.rs`（纯决定：`InstallPlan` / `SelfInstallPlan` 与五个平台的计划构造）与 `execute.rs`（输入构造、副作用、平台分派），`mod.rs` 只做显式再导出（#207）。装配点也不再是一个文件：#228–#230 把 4543 行的 `daemon.rs` 拆成 `daemon/` 的八个文件，监督逻辑（接管、落盘、重扫、启停、探针、载体选择）进 `supervise/ops`，`daemon/` 只剩装配、控制通道循环、MCP 投影与跨域编排，`dep-lint` V8 守住这条线。

`flow/` 是 v4 的唯一实现：定义加载/校验/编译、DAG 调度、journal（分段事件、fsync、snapshot/compact）、触发器、provider 绑定、run 投影与 durable activity 的 WorkView/恢复状态机都在这里（ADR-0057 / ADR-0065 / ADR-0083）。daemon 侧的 `flow_runtime/` 做 run 线程、宿主桥、Request/Worker 控制方法投影与 tick 租约结算；Worker 会话/租约/claim/finish 在 `daemon/flow_worker/`（`mod.rs` 与 `lease.rs`）；v1 的 `orchestrate/`、`supervise::ops::flow*`、`flow.steps` 配置与 v1 编辑器已在 #726 删除。`cluster/` 仍不建：**目录在第一个文件出现时创建**，不建空壳。

构建特性（#494）：`flow` 是独立 feature，默认与 `http` 一起开；`gui` 只加桌面壳，不隐含编排；`--no-default-features` 的 lean 构建既没有 HTTP 面也没有编排，读到 `flow` 定义时给出明确拒绝原因而不是静默接受。builtin `file` / `script` 不依赖 `flow`，lean 构建同样注册并用 `<data>/temp` + 配置追加绑定（调用方数据目录按调用时加）；`url` 服务始终注册，但整个 HTTP/TLS 客户端跟随 `flow`：lean 构建的 `tools/list` 不暴露 `url.*`，直接调用返回 `missing_dependency`（消息点名需要 `flow` feature）。`node tools/check.mjs features` 编译默认 / lean / http-only / flow-only（Windows 再加 gui），`tools/check_features.py --expect flow|no-flow` 读构建产物里的标记，矩阵与标记互补。运行时视图在 `platform/features.rs`（#527）：`svcd version` 打印它，`/api/v1/version` 以 `features` 数组返回它，设置页按它隐藏未编译特性的分组（`编排` → `flow`，`桌面` → `gui`）。

`platform/storage` 是内容寻址存储（原 `blob.rs`）：上传会话、分片、过期回收。它和 `log` 的文件轮转同类——都是技术资源，所以归平台，不归领域。领域侧只需要契约能表达「这个大参数是 `$blob` 引用」。

## 6. 四种模块种类

| 种类 | 模块 | 内部形态 | 允许依赖 |
|---|---|---|---|
| 领域 | manage · supervise · cluster | `model/` → `check/` → `ops/` | kernel、wire、platform |
| 领域 | flow | `doc` → `validate` → `compile` → `engine`（`src/flow/`）；run 线程与宿主桥在 `daemon/flow_runtime/` | kernel、wire、platform |
| 编解码 | wire | `message/` · `contract/` · `control/` · `ws/` | platform |
| 适配 | server · face · cli · desktop | 不分层，保持薄 | 全部领域 + wire + kernel |
| 内核 / 平台 | kernel · platform | 平铺，只有定义与判定 | platform（kernel）／无（platform） |

领域模块内部三段，顺序不能反：

- `model/` 类型、解析、不变量 —— 最稳定，先写
- `check/` 纯函数：校验、策略、上限 —— 不碰资源，最好测
- `ops/` 真正干活：起进程、写文件、发请求 —— 最薄，最容易变

四个特例，别硬套：

- **内核**只有定义与判定（契约、目录、失败类别、预算），不许出现进程、socket、文件。
- **平台**可以持有技术资源及其回收（日志轮转、临时文件、内容存储），但**不许出现服务、能力、调用这类领域概念**。
- **`selfinstall`** 是宿主领域（注册服务、改 PATH、卸载器），内部只有 plan（算要做什么）→ execute（做），并且把「需要重启 daemon」作为**结果返回**，不许反调装配点。
- **`flow`** 也不套三段：v4 只有一条「文档 → 校验 → 编译 → 执行」的链，对应 `src/flow/` 的 `doc` / `validate` / `compile` / `engine`；journal、trigger、run 投影是同一条链的配套模块。run 线程与宿主桥是 daemon 侧的 `flow_runtime/`（ADR-0065），不放进领域模块。

## 7. 依赖规则（五条不变量）

1. **只能从上往下。** 层由目录种类决定，不允许反向。
2. **同层领域模块之间只许「查」与「共享定义」，不许「替对方做」。** 监督可以读目录里有没有这个服务，不能替 manage 执行安装。
3. **L4 不认识 L3 的领域概念；L5 不拥有连接。**
4. **`platform` 可以持有技术资源及其回收，但不许出现领域概念；`kernel` 不许出现进程、socket、文件。**
5. **客户端例外（`desktop`）**：`desktop` 是 L5 的桌面客户端入口，不服务外部请求；它只为「每用户一个 `svc ui`」持有一个 loopback 单实例监听、私有 state 与窗口资源，退出时释放。daemon 未运行时它可以通过安装目录里的 `svcd start` **拉起** daemon；`close_action = quit` 时主窗口关闭会请求 `svcd shutdown`。它只发起启动/停止请求、不接管 daemon 生命周期（daemon 仍是独立进程）。它不是服务器面，不改变前四条；除它之外 L5 仍不拥有连接。

前四条由 `dep-lint` 守着（0 违规）；第 5 条是 `desktop` 客户端例外，见上，属于人工边界。下表记最近抓到的真实反例，用来证明规则不是空话：**修好一行就把它翻成「已修于 #N」**，表里可以全是已修。新反例只在实现或评审里自然碰到时补一行，不为填表去找。修过的几类重复已接成 `dep-lint` 的 V7「单点组装」：同一份组合在第二个函数里再拼一遍就红。

| 反例 | 落点 | 状态 |
|---|---|---|
| **组合根反向持有对外面的数据类型** | 组合根曾 `use crate::cli::status::Status`（rank 6 持有 rank 5 的类型，层方向检查抓不到，因为 6 ≥ 5） | **已修于 #212**：`Status` 与 `Live` 进 `kernel/projection.rs`，`cli/status.rs` 只剩 `table` / `text` |
| **想象中的 seam** | `Slot::set_projector` 的唯一注入点在组合根，而读它的 `Slot::project` 与 `CallSink::Client` 当时都标着 `#[cfg(test)]` | **已修于 #209**：那套机制连同 `CallSink` 枚举一起删掉，槽的完成回调直接就是调用方给的 `ReplySink` |
| **同一份值转换实现两次，护栏只有一处** | `daemon.rs` 的 `persist_states` 自己算 `now.epoch_of(machine.since_ms)`，而 `kernel/projection.rs` 的 `epoch_secs` 另有 `ms == 0 → None` 保护 | **已修于 #215**：`persist_states` 改吃 `Machine::live()`，锚定只走内核唯一的 `anchored_secs`（`ms == 0 → None`）；`since_ms == 0` 时记录里不再有 `since`，新增的模块级测试同时断言记录与 `Status::live` 一致 |
| **同一份反向换算写两遍，缺失值被回落成 `now`** | `daemon.rs` 的 `adopt_runtime` 两个分支各写一遍 `now.mono_of(record.since.unwrap_or(now.epoch_secs))`：记录缺 `since` 时被回落成本次 daemon 启动时刻，`Status::live` 会给出一个合理但错误的 `since` | **已修于 #216**：反向换算收进 `kernel/projection.rs` 的 `anchored_mono_ms`，`adopt_runtime` 两个分支都调它；缺失 `since` 落到 `since_ms == 0`（`Status::live` 为 `null`），有值的记录仍与记录里的 epoch 秒一致 |
| **装配点重新长出业务** | `daemon.rs` 一度装着状态机、落盘、依赖分层与进程派生；层方向检查抓不到，因为 compose 在最上面，调谁都算向下 | **已修于 #229/#230**：监督进 `supervise/ops`，`daemon/` 只剩装配与协议投影；`dep-lint` V8 盯住 `src/daemon/**` 的 `State::` / `Slot::new` / `start_layers` / `runtime::*` / `Command::spawn` |
| **同一份 slot 组装抄了四遍** | 启动、rescan、install、staged install 各自手写一遍「12 个 setter」；漏一个 setter 只让某条路径少掉通知或调用预算，编译与测试都不报 | **已修于 #229**：`SlotFactory::build` 是唯一的组装点，四条路径都走它；`Supervisor` 下沉到 L3 后由它持有工厂 |
| **同一份「还是同一个进程」判定写两遍** | `adopt_runtime` 用 `alive(pid)` + `starttime` 比对决定是否接管，`sweep_runtime_records` 又把同一判据写一遍才决定是否 `terminate_tree`；两处的组合方式已经不同（早退 vs 合成 `fresh`） | **已修于 #217**：判据收进 `supervise/model/runtime.rs` 的 `pid_state`（返回 `PidState::{Gone, Same, Reused, Unknown}`），接管与清理都调它；任一侧缺 `starttime` 时仍是 `Unknown`（「不能证明复用」），动作与日志不变 |
| **同一份静态资源条件请求投影写两遍** | `face/fallback.rs` 的 `serve_web_file` 与 `face/plugin_ui.rs` 的静态资源分支各自组装 `metadata.modified → webui::etag → webui::web_headers → not_modified → 304`；`webui` 只共享单步函数 | **已修于 #218**：投影收进 `face/webui.rs` 的 `asset_validators`（返回带 `headers()` / `matches_if_none_match()` 的 `AssetValidators`），两个面只决定 200/304 与 body 形状，200 与 304 带同一组头 |
| **同一份未认证插件 UI 的登录重定向写两遍，判定已经分叉** | `fallback.rs` 的 `respond` 自己判 `GET` + `/plugin-ui/` + `Accept` 含 `text/html`，再拼 `303 Location: /?next=…`；`plugin_ui.rs` 的 `unauthenticated` 写同一份重定向，判定走 `webui::wants_html`（先小写化） | **未修，见 #219**：同一个浏览器导航，`Accept: TEXT/HTML` 在 `/plugin-ui/…/rpc`（回退面）落 401、在静态资源（流式面）落 303；`Location` 字符串也各拼一遍 |

（历史：原文那三条与上表第三条的前身都已修掉，核实记录见 [ADR-0025](adr/0025-projection-is-a-face-neutral-value.md) 的 Context。#210 把「同一份协议 envelope 在两个面各写一次」也修了：分页包改成控制通道传面中立的 `next`、由 MCP 面渲染成 `nextCursor`；auth 四键收敛到 `LanStatus` 一个值，两面各自渲染并加跨面一致性测试。）

## 8. seam 地图

**seam** = 一个可以整体换掉实现、调用方不用改的位置；判断标准是**今天有几个真实实现**（一个 = 想象中的 seam）。

| # | seam | 两侧 | 今天几个 adapter | 状态 |
|---|---|---|---|---|
| **S1** | **服务契约** | 内核 ↔ 四种运行实现 | 1 个显式 adapter（内置）+ 槽（exec）→ 未来 4 | **已完成**（ADR-0013/0015；#102/#103/#104 交付 Contract/Wire/conformance/Launchers；#148 把 `Contract` 收进 `registry::Service`，删掉 runtime Capability DTO） |
| S2 | 调用传输 | 内核 ↔ 载体 | 1（本机 stdio） | 暂不开，但信封必须先定 |
| S3 | 线格式实现 | 线格式 ↔ 平台 | 2（Unix poll(2) / Windows WSAPoll） | **已完成**（#139 把 Windows 连接驱动收进 `server/http/{thread_loop,fallback}.rs`、端点经 `hooks` 反注入；#140 起 `trait ConnectionDriver` + `poll` / `threaded` 两个实现，`entry.rs` 只剩一行平台别名；**#205 让两个驱动吃同一份 `StartInput`：线程驱动自己起线程、`Connection` 是数据不是闭包，`api.rs` 删除**；**#206 把 WS 帧与握手收进 `wire/ws/`，`server/http` 不再有 `wire` 子模块**；**ADR-0027 让 Windows 也跑同一个 server loop（`WSAPoll` 后端）；#259 删掉线程驱动，所有宿主都有 wait set**） |
| S4 | 请求交接 | 服务器 ↔ 对外面 | 6+（两种结果：内存响应 / sans-IO stream handler） | **接口已定**（ADR-0016；#113 契约）；**server-loop 已接管 Unix listener / 连接 / pending 表（#114）**；**stream handler 事件/动作面与插件 UI 静态资源已接入（#115）**，`server/http/driver.rs` 管 deadline/文件发送/`max_streams`，静态资源走 `SendFile` 且不占 `max_streams`；**阻塞池已接线（#116）**：固定 `blocking_threads`（默认 2，clamp 2..8），队列有界 64，每连接最多一个任务，满队列/重复任务 503 + `Retry-After`，首个 `Blocking` 路由是 `/api/v1/services`；**剩余管理 JSON / login / 控制台已走 face（#117）**，除 version/console 外共用 2 条阻塞 worker（饱和时 503 + `Retry-After`），public route 跳过 transport auth，CSRF 与 plugin-token 留在 face；**blob/file 下载已走 stream handler（#118）**：Range/条件请求线路不变，多分片按 `SendFile` 续传，下载占共享 `max_streams` 预算且 Unix 不再有下载 takeover 线程；**blob/file 上传已走 stream handler（#119）**：simple/chunked/multipart/可恢复分片与 `Expect: 100-continue` 线路不变，body 经 `SubmitBlocking` 进阻塞池，排队/运行期间暂停读取（背压），断开清理 staging；上传占共享 `max_streams`，Unix 不再有上传 takeover 线程；**export spk/spkb 已走 stream handler（#120）**：布局留在 `package::TarPlan` / `plugin::plan_export_spkb`，`face/export.rs` 的 `ExportStream` 只把「小字节段 + 服务端文件发送」的计划投影成响应，产出与旧实现逐字节相同的 tar（backup/plugin.spk/config/trailer），拿到 `max_streams` 槽之后才构建 plan，headers 与文件名不变，导出不再有 takeover 线程、不写临时归档；**MCP SSE 进度流已走 stream handler（#123）**：`POST /mcp` 的 header/bearer 校验不变，进度事件先于最终结果，`McpSseStream` 占共享 `max_streams`（满时 503 + `Retry-After`，不启动插件调用），旧 `ConnState::McpSse` 与独立 64/429 计数已删除；**控制通道与出站管理流已并入 server-loop（#124）**：CLI 连接、outbound streaming client 与 HTTP/流共用一个 poll 集，`server::control` 拥有 listener/连接/进度 socket，`PendingCall` 队列有界 256（满时该连接 -32000 并关闭），两条 reactor 线程删除，默认空载 12→10；shutdown 由 daemon 停 loop 后排空 control 回包；插件 UI 的 SSE / WS / raw 已走 stream handler（#122）；**import/install 已走 stream handler（#121）**：`face/install.rs` 认领 `POST /api/v1/plugins` 与 `POST /api/v1/import`，body 经阻塞池喂给 `package::StagingInstaller`（sans-IO tar），签名/trust/compat/sha256 与 staging 校验不变，`.spkb` 外层 tar 与裸 config 分流，断开/失败清理 staging，上传占共享 `max_streams`，Unix 不再有 import/install takeover 线程；**#125 删除 legacy bridge / 4 条 HTTP worker 与独立 temp-cleaner 线程**：face 之外的剩余路由走共享阻塞池，temp 清理归 supervisor 定时器；**#126 把插件 stdio reactor 并入 supervisor-loop**：`reactor.rs` 只是被动 poll set，由 supervisor loop 的 `poll_once` 驱动，独立 `svcd-reactor` 线程删除，插件 stdout/stderr、exec-ready 日志与协议 3 raw 线路不变；默认空载 4 条（supervisor、server loop、2 条阻塞 worker）；**#131 给 Blocking 控制往返加 `control_timeout_secs` deadline（超时 504；断开取消按轮询周期生效），并把 face→api helper 下沉到 `face/support.rs`（`api` 记为 compose）**；**#132 把下载的 locate/metadata/touch/open/manifest 读移进阻塞池**：首个 `Writable` 提交 job，304/404/412/416 在 job 内渲染、头先于 body，队列满时 GET/HEAD 回 503 `busy` + `Retry-After`（HEAD 无 body），分片 open 与 export 的 loop 读保持现状；**#133 把 route + transport auth 前移到读 body 之前**：face 每请求只 route 一次，body limit 由 `Route.body` 的 `BodyPolicy` 唯一决定，`server/http/mod.rs` 的 path 限流表删除，401/413 不读未声明的 body（带 body 的早拒 `Connection: close`，bodyless 401 保持 keep-alive），Buffered 路由按需回 `100 Continue`，Windows 回退同步；**#136 把同一预算扩到 install/import 的 stream job**（`JobBudget` + `transfer_timeout`，Linux `POLLRDHUP` 发现暂停连接的 FIN）；**#135 让 Windows 的 MCP SSE 在客户端断开时取消控制读、丢弃迟到回包并释放 `max_streams` 与连接线程（Unix 路径不变）** |
| S5 | 失败投影 | 领域 ↔ 对外面 | 3（HTTP / CLI / MCP） | **已完成**（#149/#150 控制通道 `Problem`/`data` 与 HTTP 投影；#151 把 face-local 的安装/导入/配置/trust/blob 错误改成 typed，`package/plugin/trust/transfer/blob/interpreter/hook/bundle` 在抛出处给类别，face 只按类型投影（管理失败一张 `Problem → HTTP` 表，存储/请求体/阻塞池各自带窄类别），不再按 message 猜状态） |
| S6 | 进程与管道 | 监督/线格式 ↔ 平台 | 2（unix / windows） | **已完成**：**#141 把进程宿主收进 `platform/host/process`**（unix 进程组 / Windows Job，服务与 hook 的组、父死保护都在 `configure` 里；**#332 / ADR-0031 让 Unix 的停止不止于进程组：`request_stop` 先按 `/proc` 父链快照 `setsid` 出去的子孙，polite / kill 两段一起发信号**）；**ADR-0028 让插件 stdio 在 Windows 也走反应器（IOCP，每插件零线程）**；**#142 起管道也是一个真 seam：`stdio`（`Plan` / `Target`）按 `Ready`/`protocol` 开管道（Unix 匿名、Windows overlapped 命名）、把父端交给反应器或读线程**，宿主差异只在 `wire/contract/stdio/platform/{unix,windows}.rs`（`O_CLOEXEC`/`O_NONBLOCK` 与 `CreatePipe`/句柄继承），`supervise/ops/{slot,hook}.rs` 的 stdio 段无平台 cfg；**#143 把控制通道收进 `ControlChannel` seam**：`wire/control/channel/platform/{unix,windows}.rs`，`wire/control/channel.rs` 无平台 cfg，`daemon.rs` 只剩一条 `bind_server`；**#144 删掉 `svcd.token`，控制通道按端点 ACL 分两档**：Unix `svcd.sock` 0660 / `svcd-admin.sock` 0600，Windows 两条管道各自显式 protected DACL（当前用户或 `svcd` 组），`install-service` 建组，客户端按方法选端点、未知方法 fail closed 到 admin；**#342 的能力钩子登记为这条 seam 的第二个直接 stdio 用户：只把 stdin 接管道，stdout/stderr 落临时文件（`supervise/ops/hook_proc.rs`），`dep-lint` 的 V5 为此多了一条注入用例** |
| S7 | 配置来源 | 所有模块 ↔ 配置 | 1 生产 + 测试 | **设计已定**（ADR-0019：`Config{settings, settings_path, paths, limits, resources}` 在组合根派生一次；ADR-0023：三个根与 `config_file` 物化，daemon 的 `ensure_conf` 让生成/补齐的文档本次生效；ADR-0026：内存预算探测只在 bootstrap，`with_paths`/`with_resources` 注入 profile；env 只在 bootstrap 读，`SVCD_<KEY>` 覆盖所有键） |
| S8 | 时钟 | 监督/flow ↔ 时间 | 1 生产 + 测试（`Clock::boot()`；测试直接构造 `Now`） | **已完成（#160）**（[ADR-0020](adr/0020-time-is-a-parameter-not-a-trait.md)）：时刻成对 `Now{mono_ms, epoch_secs, epoch_frac_ms}`（`src/platform/clock.rs`；#561 起带亚秒，换算只在最后取整一次），`Clock::boot()` 在组合根构造一次、以参数进 `event_loop`；`Clock::epoch_ms()` 同一实例给日志行提供毫秒时间（[ADR-0022](adr/0022-log-lines-carry-time-level-and-source.md)）；`event_loop` 拆成 `drain` / `tick(now)` / `next_wait(now)`；`Status::live`、`persist_states`、`adopt_runtime` 改吃同一对，删掉 `now_epoch_secs` / `epoch_of` / `ms_of` 的实时重读；`rescan_interval_ms` 进 `Settings`（env 覆盖只在 bootstrap；`boot_scan_wait_ms` 已于 2026-11-22 删除，见 ADR-0005 修订）；循环定时器改为模块级单测，`tests/daemon.rs` 的 11 秒睡眠删除 |
| S9 | 准入 | 服务器 ↔ 认证 | 4（token / bearer / cookie / 本机免认证） | **已完成（#171）**（[ADR-0021](adr/0021-admission-is-one-decision-point.md)）：server → face 之间只有一个判断点 `server/auth/admission.rs` 的 `Admission`（`admit` / `admit_plugin`），拒绝按 `Rejected::{Unauthorized, Unavailable}` 类别投影；本机免认证是一条真实 adapter；`lan` 退回会话与限速；`plugin_token_valid` 走进同一个 `Admission`；两个入口（`server/http/server.rs` 的 poll loop 与 `server/http/thread_loop.rs` 的线程驱动）不再各自 `match authenticate` |

开 seam 的顺序：**S1（含 S5 失败类别）→ S4 → S3 → S6 → S7/S8**；**S1 / S3 / S4 / S5 / S6 / S7 / S8 / S9 已完成；§12 step 6 也已完成。** 剩下的都是后续拆分票与产品线；S2 等集群真正开始再开。

S4 的最终线程预算（#126 合并插件 stdio 反应器后：两条循环 + 两条阻塞线程，默认 4 条）是 **Unix 的默认拓扑**。迁移期：legacy HTTP worker（4 条）和 takeover 仍在时默认 12 条；#124 把控制 listener 与出站客户端并入 server-loop、删掉两条 reactor 后为 10 条；**#125 删除 legacy bridge、4 条 worker 与独立 temp-cleaner 线程后为 5 条（supervisor、server loop、插件 stdio reactor、2 条阻塞 worker）；#126 把插件 reactor 并入 supervisor loop 后为 4 条（supervisor——同时 poll 插件 stdio、server loop、2 条阻塞 worker）**。Windows 曾保留每连接一条线程的回退（`max_connections` 是它的线程上限）；ADR-0027 之后改跑同一个 loop，见句末。该回退仍执行 `max_connections` / `max_connections_per_ip` / `http_idle_timeout_secs`。**#140 之后这条线固定为：Unix 空载 4 条。** **#551 之后再加 `host_blocking_threads` 条宿主阻塞 worker（默认 2，tiny 形状 1，配置键独立）与 1 条看门狗采样线程（tiny 形状默认不启动，`watchdog = on` 可开），空载 7 条；宿主池只跑不碰 `Supervisor` / `Engine` 的纯 I/O（日志、配置、verify/bundle/export）。#554 起 install 的 verify/落盘走宿主池，install 与 start/stop/restart 的等待都由事件循环的 pending 表推进。** **ADR-0027 之后 Windows 也跑同一个 server loop（`WSAPoll` 后端）：空载同样 4 条，连接是 wait set 条目而不是线程，`max_connections` 不再是线程上限。Windows 仍按连接起线程的只剩控制通道的命名管道连接和有界的 MCP-SSE 交接（受 `max_streams` 约束），都不计入连接的线程记账；插件 stdio 由 ADR-0028 的 IOCP 后端驱动，同样不增加线程。**

## 9. 新文件放哪：三个问题

```
1. 它在「说协议」还是在「做事」？
   说协议 → server/（会话）或 wire/（字节）
   做事   → 问 2

2. 它是「四种运行载体的公共规则」还是「某一种载体的做法」？
   公共规则   → kernel/
   某一种载体 → manage/ supervise/ flow/ cluster/
   技术资源   → platform/（例如内容存储、日志文件）

3. 在动词目录里，它是类型解析、纯判定，还是流程？
   类型解析 → model/   纯判定 → check/   流程 → ops/
   （flow/ 例外：按 doc → validate → compile → engine 放，见 §6）
```

```mermaid
flowchart TD
    N["新文件"] --> Q1{"说协议，还是做事？"}
    Q1 -->|说协议| Q2{"字节还是会话？"}
    Q2 -->|字节| W["wire/"]
    Q2 -->|会话| S["server/"]
    Q1 -->|做事| Q3{"公共规则、某载体，还是技术资源？"}
    Q3 -->|公共规则| K["kernel/"]
    Q3 -->|某载体| Q4{"类型解析、纯判定，还是流程？"}
    Q4 -->|类型解析| M["model/"]
    Q4 -->|纯判定| C["check/"]
    Q4 -->|流程| O["ops/"]
    Q3 -->|技术资源| P["platform/"]
    Q3 -.->|宿主领域特例| SI["selfinstall/"]
```

对外面额外一条：**`face/` 与 `cli/` 只做「URL 或命令 → 能力」的翻译，不写流程**；有流程就回第 2 问。

## 10. 扩展剧本

| 要加的东西 | 改哪里 | 不需要动 |
|---|---|---|
| 一个 HTTP 端点 | `face/routes.rs` 一行 + handler | 引擎、领域、其他面 |
| 一个流式端点 | 同上，返回 sans-IO stream handler（连接仍归 server） | 引擎（今天要改两个引擎） |
| 一种新协议（gRPC / MQTT / WS 控制面） | 新建 `server/xxx/` + `face/xxx_*.rs` | supervision、manage、编排、集群 |
| 一种汇合策略 | `flow/validate` + `compile` | 执行器、契约、监督 |
| 一种触发器 | `flow/trigger` + `flow_runtime` 的调度 tick | 流模型、定义存储 |
| 一种运行载体（WASM / 容器） | 新模块实现契约 | 管理、编排、集群、对外面 |

## 11. 今天的文件怎么进这棵树

> **step 6（#170）已按此表整文件搬迁**：下表每行的「已搬」指文件内容未经改动地进了 §5 的目录；「今天」列是搬迁前的路径，留作对照；「拆点」列是后续票的线索（多数已完成，见 §12）。

| 状态 | 今天 | 将来 | 拆点 |
|---|---|---|---|
| 已拆完（#227） | `package.rs` `bundle.rs` `trust.rs` `interpreter.rs` | `manage/` | 按 model / check / ops 三段拆；`package.rs` 整文件溶解，测试按被测模块落回 |
| 已拆完（#227） | `plugin.rs` | `manage/`（布局与扫描）+ `kernel/contract.rs`（能力声明） | 声明与操作分开；`plugin.rs` 整文件溶解，测试按被测模块落回 |
| 已搬（#170） | `slot.rs` `supervisor.rs` `runtime.rs` `hook.rs` `script.rs` `definition.rs` | `supervise/` | 运行载体留监督 |
| 已搬（#170） | `blob.rs` | `platform/storage/`：`meta`（值类型与 `$blob` 引用）/ `path`（内容寻址与布局）/ `upload`（会话与两种 commit 模式）/ `part`（分片）/ `gc`（过期回收）——#175 已拆完 | `$blob` 引用语义的目标在 `kernel/contract`（仍是后续票） |
| 已搬（#170） | `ipc.rs` `rpc.rs` `rawhub.rs` `reactor.rs` | `wire/contract/` + `wire/message/` | 帧、消息、连接分开 |
| 已搬（#170） | `channel.rs` | `wire/control/` + `server/control/` | 字节在线格式与客户端轮次在 wire；控制会话已在 `server/control/`（#124） |
| 已搬（#170） | `api.rs` | 拆完（#173）：端点投影与谓词 → `face/fallback.rs`；读 body 之前的路由 → `face/prebody.rs`；MCP 的回退 SSE → `server/mcp/fallback.rs`；body 预算 → `server/http` | **已溶解（#205）**：每连接循环 → `server/http/thread_loop.rs`，装配 → `daemon.rs`，`src/api.rs` 与 arch-map 的 `api` 模块删除 |
| 已搬（#170） | `mcp.rs` `mcp_http.rs` `catalog.rs` | `server/mcp/` + `face/mcp_tools.rs` | 传输契约与能力投影分开 |
| 已搬（#170） | `blob_http.rs` `ui_http.rs` `webui.rs` | `face/` 下同名词，去掉 `_http` | 只留投影（export 已在 #120 落到 `face/export.rs`，install 已在 #121 落到 `face/install.rs`，`install_http.rs` 已删除） |
| 已搬（#170） | `svc.rs` `plugin_cli.rs` `status.rs` | `cli/` | — |
| 已搬（#170） | `install.rs` `service_win.rs` | `selfinstall/` | plan / execute |
| 已搬（#170） | `paths.rs` `log.rs` `settings.rs` `limits.rs` `proc.rs` `threads.rs` `wake.rs` `zerocopy.rs` `compat.rs` `auth.rs` | `platform/` | 技术底座 |
| 新增（#161） | `platform/resources.rs` | 原地 | 启动探测 + 内存预算 + 形状（[ADR-0026](adr/0026-the-memory-budget-is-the-truth.md)）；OS 读只经注入的 `Machine`，派生仍在 `limits.rs` |
| 已搬（#170） | `main.rs` `daemon.rs` | 原地 | 装配点；`daemon.rs` 于 #228 变为 `daemon/` |

## 12. 迁移顺序

| 步 | 动作 | 验收 | 状态 |
|---|---|---|---|
| 0 | `tools/dep-lint` 只观察，先报出当前所有违规 | 得到基线红线清单 | 完成（基线） |
| 1 | 砍向上边：`is_privileged`→platform、`target()`→platform、`MAX_SCHEMA`/`MAX_PROTOCOL`→kernel、`Restart`/`Status`→kernel、`definition→registry` 归位 | lint 少 6 条红线，测试全绿 | 完成（#137/#138） |
| 2 | 契约从 `slot`/`package`/`registry` 抽出（S1 + S5 失败类别，形状见 ADR-0013） | 编排可以用 fake 契约开始写 | **S1 完成（#148）；S5 完成（#149/#150/#151）** |
| 3 | 抽 `server/http` + `server/mcp` + 请求交接（S4） | `api.rs` 降到 1500 行以下 | 完成（#112–#136） |
| 4 | 线格式与进程（S3 / S6） | Windows 支持变成「加一个 adapter」 | 完成（#139–#144） |
| 5 | 配置与时钟（S7 / S8） | 模块级测试不再起 daemon | **S7 完成（#157/#158）**：`Config`/`Paths` 注入 + contract，`Settings`/`Limits` 收口、无进程级缓存；**S8 完成（#160）**：`Now`/`Clock` + 循环拆壳，时间只从参数来，两个 cadence 进 `Settings` |
| 6 | 目录按本文件重排（纯搬家） | 编译与测试全绿 | **完成（#170）**：三批把 40+ 个顶层文件整搬进 `platform/` `wire/` `manage/` `supervise/` `selfinstall/` `server/` `face/` `cli/`；文件内容不切，`model/check/ops` 等拆分仍是后续票 |

当前：0 / 1 / 2 / 3 / 4 / 5 / 6 全部完成；`cluster/` 等第一个文件出现时再建。

```mermaid
flowchart LR
    S0["0 dep-lint 基线"] --> S1["1 砍向上边"]
    S1 --> S2["2 契约抽取"]
    S2 --> S3["3 server/http + server/mcp"]
    S3 --> S4["4 wire + process"]
    S4 --> S5["5 配置 + 时钟"]
    S5 --> S6["6 目录纯搬家"]
    S6 --> DONE["目标树"]

    NOW["当前：0/1/3/4 完成；2（S1+S5）S1 完成、S5 核心完成<br/>S1 已回调化<br/>S1 契约收尾（#148）<br/>S5 失败投影（#149/#150）<br/>S4 契约已定（#113）<br/>server-loop 已接管 HTTP（#114）<br/>stream handler 与插件 UI 静态资源（#115）<br/>阻塞池与首个 Blocking 路由（#116）<br/>管理 API / login / 控制台走 face（#117）<br/>blob/file 下载走 stream handler（#118）<br/>blob/file 上传走 stream handler（#119）<br/>export spk/spkb 走 stream handler（#120）<br/>import/install 走 stream handler（#121）<br/>插件 UI SSE/WS/raw 走 stream handler（#122）<br/>MCP SSE 进度流走 stream handler（#123）<br/>控制通道与出站管理流并入 server-loop（#124）<br/>删除 legacy bridge / workers / temp-cleaner（#125）<br/>插件 stdio 并入 supervisor-loop；默认 4（#126）<br/>Blocking 控制往返 deadline + face/support 拆环（#131）<br/>下载 open/metadata 进阻塞池（#132）<br/>install/import stream job 控制往返预算 + 断开取消（#136）<br/>Windows MCP 断开取消（#135）<br/>清掉 7 条向上边与 _http 后缀，dep-lint 四类归零（#137/#138）<br/>Windows 连接驱动收进 server/http，api.rs 无平台 cfg（#139）<br/>连接驱动成为一等 seam（#140）<br/>进程宿主收进 platform/host/process（#141）<br/>控制通道成为一等 seam（#143）<br/>插件与 hook 的 stdio 收进 stdio seam（#142）<br/>控制通道删 token、按端点 ACL 分两档（#144）<br/>时钟成对捕获 + 监督循环拆壳（#160）<br/>rescan / boot-scan cadence 进 Settings（#160）"]:::current
    NOW -.->|下一步：step 6 目录纯搬家| S6

    classDef current fill:#ffe08a,stroke:#b8860b,stroke-width:3px,color:#000
```

## 13. 不做什么

- **不切多个 crate**：36k 行、单二进制、交叉编译目标多；目录 + lint 已经给到九成收益。
- **不做通用 HTTP 框架**：`server/http` 只认两种结果（内存响应、sans-IO stream handler）、三个动作（接连接、派发、交出 handler）。
- **不给每个模块硬套三层**：`wake`(48 行)、`rpc`(88)、`paths`(252) 就是单文件。
- **不统一现有事件流，也不引入通用 DI 容器**：配置用显式参数；调用期 `EventKind`、flow journal/事件环、ConsoleHub 与插件 UI 通知保留各自语义。保留宿主域与插件通知的进程内事件总线（ADR-0074/0078），不把以上机制收编成同一条广播。
- **不动 ADR 已定的语义**：接管、oneshot、重启前清理、未签名安装、token 校验时机。

## 14. 既有 ADR 落在哪

| ADR | 落点 |
|---|---|
| 0001 单一 multicall 守护进程 | 装配点 `daemon.rs` / `main.rs` |
| 0002 生命周期与解释器 | `manage/model`（声明）+ `manage/check`（解释器解析） |
| 0003 密码与配置目录 | `platform/config` + `server/auth` |
| 0004 只读根文件系统上的 install_dir | `selfinstall/plan` + `platform/paths` |
| 0005–0007 接管 / 一次性服务 / 重启前清理 | `supervise/model` + `supervise/check` + `supervise/ops` + `manage/check`（manifest 校验）+ `kernel/peer`（共用判定） |
| 0008 设备兼容标识 | `platform/compat` |
| 0009 未签名安装 | `manage/check` |
| 0010 bind 与插件 UI token | `server/auth` |
| 0023 目录收敛与配置物化 | `platform/paths` + `platform/config_file` + `selfinstall/execute` |
| 0027 Windows 跑同一个 server loop | `platform/host/poll` + `platform/host/wake_pipe` + `server/http/{engine,server}` |
| 0028 Windows 插件 stdio 反应器 | `wire/contract/reactor/{iocp,dispatch}` + `stdio/platform/windows` |
| 0029 静态站点挂在 `/static/` | `face/static_site` + `face/asset` + `platform/settings` |
| 0030 插件根与位置索引 | `platform/paths` + `platform/locations` + `kernel/layout` + `manage/ops/scan` |
| 0031 停止的树不只是进程组 | `platform/host/process` + `supervise/ops/slot/{tree,stop}` |
| 0032 厂商后台免登录 | `face/vendor_login` + `face/fallback` + `server/auth/lan` |
| 0034 插件配置 schema | `manage/model/config_schema` + `manage/ops/config_form` + `face/api/config` |
| 0035 配置 schema v2 | `manage/model/config_schema/{tree,v2}` + `manage/ops/config_form` + `assets/console` |
| 0036 桌面壳 wry + tao | `desktop/`（`gui` feature）+ 复用 `assets/console/index.html` 控制台 |
| 0037 控制台 / 商店 / 安装/更新事务的 seam | `assets/console` + `face/api/{call,services,upgrade,installs}` + `face/install_job` + `selfinstall/upgrade`（商店侧在 webxxxxx/plugins） |
| 0038 管理工具是控制面的投影 | `wire/control/management`（表）+ `face/mcp`（翻译）+ `daemon/tools`（并进 tools/list）；flow 的 `svcd.*` 目标走 `daemon/flow` 的控制队列（ADR-0054） |
| 0039 插件管理动词进控制面 | `face/control`（方法）+ `daemon/plugins`（复用 manage）+ `manage/check/report`（verify 投影） |
| 0041 控制通道 User 端点对本地用户开放 | `platform/host/acl`（Windows DACL）+ `wire/control/channel/platform`（Unix mode） |
| 0042 插件声明宿主最低版本 `minSvcd` | `manage/model/manifest`（字段）+ `manage/check/verify/manifest`（preflight） |

## 15. 已定的命名与决策

命名（2026-11-16 定）：

1. 四个动词：**管理 / 监督 / 编排 / 集群**（manage / supervise / flow / cluster；编排的目录名是 `flow`）。
2. 内核层：**kernel**；技术底座：**platform**。
3. 内容存储不是独立领域，归 `platform/storage`；`$blob` 引用语义归 `kernel/contract`。

两条 ADR：

- [ADR-0011](adr/0011-service-contract-is-the-only-composition-point.md) **服务契约是唯一组合点**：管理生产契约实例，监督 / 编排 / 集群是实现契约的三种运行载体，复合与远程靠「实现同一契约」获得，不靠特判。
- [ADR-0012](adr/0012-protocol-is-server-plus-face.md) **协议 = 服务器 + 对外面**：服务器做会话，对外面做端点投影；新增协议不改现有代码。
- [ADR-0019](adr/0019-config-is-derived-once-at-the-composition-root.md) **配置在组合根派生一次**：运行配置 `Config` 是只读值，构造器注入、函数收窄参数；env 只在 bootstrap 读。

下一步（按风险排序）：

1. **拆分**：step 6 只搬不拆；`daemon.rs` 已由 #228–#230 拆完（文件不再是单点，`supervise/ops` 接走监督、`dep-lint` V8 守住装配点），剩下的 `supervise` 内部与 `platform/storage` 五拆各开票（`api.rs` 已由 #173/#205 做完，文件已不存在；`manage` 的 `package.rs` / `plugin.rs` 已由 #227 溶解，测试跟着被测模块走）。
2. **`SVCD_*` 覆盖**：ADR-0019 留下的独立票。

已完成：`registry` 进内核（#172，`src/kernel/registry.rs`）。

已完成：**S5 失败投影**（#149/#150 控制通道 `Problem`/`data` 与 HTTP 投影；#151 face-local typed errors——S5 的 HTTP 字符串匹配归零，全仓没有按 message 选状态的代码）。
