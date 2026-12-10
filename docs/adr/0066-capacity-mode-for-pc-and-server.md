# 容量模式：edge 走形状表，pc/server 按机器容量

## Status

Accepted（2026-12-11）。已实现，见文末「实现记录」；§6 的通过线与 Open questions
里的校准项仍未定稿。P1（安装包 ≤ 安装开始时可用空间的 90%）已落地，不在本 ADR
范围内；这里只借用同一句「90%」口径，不重复定义。

## Context

现在的派生链是（ADR-0026 + ADR-0063）：

1. 探测 → 预算：`auto` = 25% 可用内存，按 64 MiB 台阶量化，下限 64 MiB，再被
   编译期 `MEM_LEVEL` 封顶（128 MiB / 512 MiB / 8 GiB）；
2. `workload`（tiny / interactive / streaming）决定这份预算**怎么花**：约 30 个
   派生键按份额分配；
3. `profile`（edge / pc / server / auto）只夹 flow 侧的五类上限（节点/深度、
   journal、求值预算），**不碰 HTTP 侧，也不碰预算本身**；
4. 连接数由内存不变式求解：`预算 / max(每请求预留 + stream, 80 KiB) + …`。

2026-12-11 定了三件事：

1. `MEM_LEVEL` 只限制嵌入式（edge）设备；
2. pc/server 不使用 workload 归预算/分份额的逻辑，按机器能力发挥；`workload`
   只区分 `streaming` / `interactive` 两种模式；
3. 验收口径：**固定内存预算下的最大并发**。

现状与这三条冲突的地方：

- **循环依赖**：`profile = auto` 由预算推导（<256 MiB → edge），而预算的 cap
  又取决于档位。现在的代码是先算预算、再推档位，档位无法反过来影响 cap。
- **pc/server 的预算被双重卡住**：25% 可用内存 + `MEM_LEVEL`。一台 64 GiB 的
  服务器最多规划 8 GiB，且形状表在这个预算下已经低于协议天花板。
- **形状表在 pc/server 上不起作用**：预算 ≥350 MiB 时，4096 连接天花板先于内存
  触顶（每连接地板 80 KiB → 4096 × 84 KiB ≈ 344 MiB）；再往上加预算只改变
  每请求 body 的份额，不增加并发。
- **默认 body 份额反而压并发**：streaming 的 `max_complete_body` 是预算的
  1/1024、interactive 是 1/512；512 MiB 预算下只有约 900 / 480 个连接，远低于
  内存能容纳的数量。这是「大请求优先」的取舍，不是并发目标。
- **`profile` 名不副实**：叫「部署档」，却只夹 flow；设备档的直觉（小设备省、
  大机器放）没有落到预算与 HTTP 上限上。
- 实测支撑（[flow 预算实测](../perf/2026-12-09-flow-profile-budgets.md)）：
  v4 单 run 内串行，并发只有根 run；节点数/深度/并发数不是内存的约束。pc/server
  的性能瓶颈在线程池、流与每连接预留，不在 flow 的节点上限。

## Decision

### 1. 档位优先，预算 cap 按档位

- 解析顺序改成：**先算不带 cap 的 auto 预算**（25% 可用内存、量化）→ 用显式
  `profile` 或由该预算推导档位 → **只有 edge** 套 `MEM_LEVEL`。
- pc/server 的预算上限改为运行时事实：`可用内存 − 保留`，保留量取可用内存的
  25%（pc）/ 50%（server），这是 provisional 值；探测不到内存时退回编译期上限
  （没有依据的预算不放行）。
  显式写了更大的 `mem_budget_bytes` 也被这条夹住，并记一条 `memory-limit` 覆盖
  说明，而不是让不变式证明一个物理上放不下的数。
  （初稿给保留量加了 `max(…, 1 GiB)` 的绝对值下限，实测在 1 GiB 机器上会把上限
  压到 0；已去掉，见 Open questions 的校准项。）
- 受限构建（`MEM_LEVEL=low|middle`）在生成配置时写入 `profile = edge`，让构建
  承诺与部署声明对齐；不靠「内存恰好小于 256 MiB」来猜它是不是嵌入式。

### 2. 容量模式（pc/server）

- 不再按 workload 分份额：一张单一表，值取 `min(协议天花板, 预算对应值)`；
  连接数仍由内存不变式求解。
- 目标函数是「固定预算下并发最大」，但每连接成本有一个 80 KiB 的地板：

  ```
  per       = max(max_complete_body + stream_buffer, 80 KiB)
  per_slot  = per + stream_buffer + 128 B
  ```

  所以 body 压到地板以下**不会**增加连接数，只会缩小功能上限：

  | body / stream | per_slot | 每 MiB 预算的连接数 | 备注 |
  |---|---|---|---|
  | 16 KiB / 4 KiB | 84.1 KiB | ≈ 12 | 与 64 KiB 组相同，但 Complete 路由被砍 |
  | 64 KiB / 16 KiB | 96.1 KiB | ≈ 10.6 | 仍在 80 KiB 地板内 |
  | 512 KiB / 32 KiB（现 streaming，512 MiB 预算） | 576 KiB | ≈ 1.8 | 默认份额把并发压到约 900 |
  | 8 MiB / 512 KiB（现 streaming，8 GiB 预算） | 8.5 MiB | ≈ 0.12 | 默认份额把并发压到约 1000 |

- 取值：`max_complete_body = 80 KiB − stream_buffer`（`stream_buffer = 16 KiB`
  时就是 64 KiB），这是「不抬高地板的最大值」；`stream_buffer` 取 16 KiB
  （streaming）/ 8 KiB（interactive），它在地板里被计两次，16 KiB 仍只占 32 KiB。
  不把它压到 4 KiB：那只多出约 24 KiB/连接，而 pc/server 的连接数本来就被 4096
  天花板截住，换来的是每次写多几倍 syscall。
- 功能性约束：`max_complete_body` 不是「内存阈值」，而是 `Body::Complete` 路由的
  **硬上限**。它现在唯一的使用者是 blob / file 分片上传的 `complete`（body 是分片
  清单），所以 64 KiB 不能直接套上去：16 GiB 文件按 1 MiB 分片时清单可达约 1 MB。
- **分片清单改走 `Body::Json`**：blob / file 的 `complete` 本来就是 JSON
  （`{"parts":[{"partNumber","etag"}]}`），把它从 `Body::Complete` 换成 `Body::Json`，
  上限就是 `max_json_body`（预算 1/2048，4 KiB–64 MiB）：
  - 预算 ≥2 GiB 时 ≥1 MiB，10,000 个分片的清单（约 1 MB）放得下；
  - 512 MiB 预算的 PC 上是 256 KiB，需要分片 ≥8 MiB（16 GiB → 2048 片 ≈ 200 KB）；
  - 仍不够时显式调大 `max_json_body`（它是策略值，不按连接数计费）。
  这样 `max_complete_body` 留在 64 KiB 服务并发，而不是被迫放大去接清单。
- 两个 `complete` 路由改走 JSON 之后，`Body::Complete` 策略没有使用者，应删除；
  `max_complete_body` 保留为**不变式的缓冲体上界**（JSON 上限在每个形状下都
  ≤ 它，所以它仍然覆盖所有缓冲请求体），不再对应某条路由。
- `max_json_body`（预算 1/2048，4 KiB–64 MiB）与 `max_body`（wire 上限）**不参与**
  容量模式的下调：JSON API 的请求体（flow 定义、设置）走它们，与每连接预留无关。
- 4096 天花板在约 344–400 MiB 预算处先触顶；**抬天花板是独立决定**（fd / epoll /
  内核参数要单独验证），本 ADR 不承诺。容量模式先保证「在 4096 以内不因内存或
  默认份额提前截断」。
- `blocking_threads` 是 HTTP 工作线程池的大小（[server.rs](../../src/server/http/server.rs)
  直接拿它建池），容量模式下按核数取（夹在 2..32），不再按形状给 4/8/16。

### 3. workload 在 pc/server 只作模式

- 只接受 `streaming` / `interactive`；切换面限定为：
  `blocking_threads`、`max_streams`、`http_idle_timeout_secs`、
  `stream_buffer_bytes`、`ws_inflight_bytes`、`max_connections_per_ip`。
  `max_complete_body` 由 `stream_buffer` 决定（80 KiB 地板减去它，见 §2：72 KiB /
  64 KiB），`max_json_body` / `max_body` 跟随预算，都不随模式变化。
- `workload = tiny` 在 pc/server 上不改变派生（按 interactive 走），启动报告记一条
  覆盖说明；不给 pc/server 增加第三种模式，也不因为小内存主机就自动降级。
- 自动推导时：edge 档按预算与核数挑形状；pc/server「长流多 / 交互多」无法从内存
  判断，默认 `interactive`，由 `svc config tune` 给出建议。

### 4. edge 保持现状

- 形状表、`MEM_LEVEL`、`tiny` 归 edge；存储规则（P1 的 90%）不区分档位。
- edge 的验收目标仍是「可预测的上界」，不是并发最大。

### 5. 安全底线（不可删）

- 内存不变式（worst case ≤ 预算）保留；容量模式只改「预算多大 / 份额怎么分」，
  不改「最坏情况必须可证明」。丢掉它就只是随机 OOM，不是性能优化。
- 显式值被夹取仍要记 `Override`；默认值被压低不记改写（沿用 ADR-0026 的口径）。

### 6. 验收

- 新增 HTTP 并发基准（仓库目前只有 flow 的
  [flow_bench](../../tools/perf/flow_bench.mjs)）：固定 `mem_budget_bytes`，
  逐步加压（连接 / 流），记录最大并发连接、最大并发流、在途请求、峰值 RSS、p99，
  以及**触顶原因**（4096 / 每连接预留 / 内存）。
- 通过标准（provisional，实测后写死）：峰值 RSS ≤ 预算；固定预算下并发连接数
  不低于现基线；无预期外的 5xx；edge 档的派生值不变。

## Considered options

- **维持单一模型**（预算 cap 全局、workload 三档）：现状。实现简单，但就是上面
  列的几条冲突。
- **闭环自适应**（按运行期指标动态调份额）：能追负载，但破坏「同一文档 + 同一
  机器 = 同一派生」的确定性（测试依赖它），且动态上调会破坏最坏情况的证明；
  要另开 ADR。
- **档位变成编译期 feature**：构建组合爆炸，且同一二进制不能跨档（ADR-0063 已否）。
- **只抬 `MEM_LEVEL`、不拆形状表**：pc/server 的预算变大，但每连接预留仍按形状
  份额走，并发依旧被 body 压住，等于没解决。

## Consequences

- **ADR-0026 要修订**：`MEM_LEVEL` 从「所有档的预算上限」收窄为「edge 的预算
  上限」；pc/server 的上限变成运行时的 `可用内存 − 保留`。
- **ADR-0063 要修订**：`profile` 从「只夹 flow」扩大为「决定预算策略与派生表」；
  flow 上限仍是它的职责之一。
- `svc config tune`、控制台的 `effective` 列、`docs/architecture.md` 的资源段要同步；
  `svcd.conf.example` 的派生表按新模型重写。
- 已有显式配置不改写、不做历史迁移；`workload = tiny` 在 pc/server 上的行为变化
  写进启动报告的覆盖说明。
- 测试面：`limits` 派生矩阵、`profile` 推导、`svc config tune` 输出、HTTP 并发
  基准；edge 的现有断言保持不变，作为「没改坏」的证据。
- 路由面：`routes.rs` 里 `BlobComplete` / `FileComplete` 的 body 策略从
  `Complete` 改为 `Json`，`Body::Complete` 删除；blob / file 的分片上传测试
  （含「大量分片」的清单）要补一条超过 64 KiB 的用例，证明它不再被
  `max_complete_body` 挡住。

## Open questions

- pc/server 的保留比例与最小值（provisional，待基准校准）。
- 4096 连接天花板的验证与是否抬（fd / epoll / Windows IOCP 各自的上限）。
- `blocking_threads` 上限 16 与核数的关系；单线程 server loop 是否成为下一个瓶颈。
- 不变式对「缓冲请求体」的计费只算 `max_complete_body × 连接数`；JSON body 的驻留
  实际受「工作线程池里同时在飞的请求数」约束，不与连接数成比例。把分片清单挪到
  JSON 之后这条欠账更明显，应单独开票修正（所有 JSON 路由都受影响，不是本 ADR
  引入的）。
- 基准跑在哪些机器上、通过线怎么定（当前仓库的 perf 文档只覆盖 flow）。

## 实现记录（2026-12-11）

- **档位优先**（§1）：`derive_with` 先算不带 cap 的 `auto` 预算定档，再按档位
  取 cap（`deployment_cap`：edge 用 `BUDGET_CAP`，pc/server 用 `可用内存 −
  保留`，无探测退回 `BUDGET_CAP`），最后用 cap 重算预算；超限记 `memory-limit`。
- **容量模式**（§2）：`limits/specs.rs` 新增派生口径 `Mode::{Shape, Capacity}`
  与行内取值 `Capacity::{InteractiveColumn, Cores, Modes}`。pc/server 上只有
  四行与形状表不同：`max_complete_body_bytes`（72 KiB / 64 KiB = 80 KiB 地板减
  `stream_buffer`）、`stream_buffer_bytes`（8 KiB / 16 KiB）、
  `http_idle_timeout_secs`（60 / 120）、`blocking_threads`（按核数，夹 2..32）；
  其余行沿用 interactive 列并继续按预算缩放。
- **显式值的上界**：只有定制过容量取值的四行在容量模式下放宽到绝对上限（抬高
  body 是拿功能换并发，压到地板以下无效）；其余行继续按 interactive 列的份额取
  上界——它们的宽窄与每连接预留无关，放宽只会让运维以为预算不用管。不变式仍会在
  最坏情况放不下时把它收回来并记 `invariant-shrink`。
- **分片清单**：`Body::Complete` 已删除，blob / file 的 `complete` 走 `Body::Json`，
  上限是 `max_json_body_bytes`（单独一封提交：`feat(routes)`）。
- **模式**（§3）：pc/server 的自动推导固定为 `interactive`（两种模式无法从内存
  判断，建议由 `svc config tune` 给）；`tiny` 在 pc/server 上按 interactive 派生，
  并在启动报告记一条 `workload: tiny -> interactive (workload-mode)`，该行在日志里
  渲染成名字而不是序号。核数在 pc/server 上不再参与模式推导，改为直接决定
  `blocking_threads`；edge 仍保留「单核 → tiny」的建议规则。
- **两处连带修正**（评审发现，都是既有不一致）：
  `blocking_queue` 与 `max_connections_per_ip` 的绝对上限从 1024 抬到 4096——
  求解器本来就能解到 4096，旧上限让「把 `svc config tune` 输出写回 `svcd.conf`」
  被判成超上界并回退（tune 的往返不变量测试因此红）；edge 的**派生默认值**不变，
  变的只是显式值能写到多大。`svc config tune` 不再把 `max_package_bytes`
  （无固定上限时的 `u64::MAX` 哨兵）当数值写进文档，改为一行注释。
- **测试**：`capacity_mode_fills_a_fixed_budget_with_connections`（固定预算下每
  连接预留贴住 80 KiB 地板、预算越大连接越多、512 MiB 触到 4096）与
  `pc_and_server_fold_the_shape_into_a_mode`（tiny 折成 interactive + 覆盖说明）；
  edge 的三列断言原样保留，作为「没改坏」的证据。基准见
  [2026-12-11-http-concurrency-baseline.md](../perf/2026-12-11-http-concurrency-baseline.md)。
- **§6 通过线（实测后写死）**：固定预算（512 MiB）下并发连接与流都不低于基线
  421，实测 4094（§5）；峰值 RSS 18.2 MiB ≤ 预算；无预期外 5xx（越界连接仍是
  accept 后 reset，见基线 §4）；edge 的派生值一字未变。
