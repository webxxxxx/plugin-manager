# flow v4 运行期预算实测（2026-12-09）

对象是 P4 之后 daemon 的 v4 生产路径（`POST /api/v1/runs` 起真的 run），不是测试 harness。
目的是校准两处 provisional 数值：`docs/specs/2026-12-07-flow-ir-and-runtime.md` §23.3 的档位表，
以及 `src/platform/profile.rs` 里 `Caps::table` 的同一组数（注释写明「校准由 #747 的实测负责」）。

## 1. 结论

1. **§23.3 的八行里有五行在 v4 没有消费方**：单 run 调用数、loop items、并行 step、cache 条目、
   事件缓冲都是 v1 执行器的概念。v4 单 run 内串行执行（`region.parallel` 在加载期直接
   `Unsupported`），真正并发的只有并发「根 run」（`flow_max_runs`）。表要按 v4 重写，不是调整数字。
2. **内存不是节点数、递归深度、并发数的约束**。edge 档 64 节点峰值约 10.5 MB、depth 64 约
   10.7 MB、4 条并发 run 约 21.7 MB，都只占 128 MiB 目标的个位数百分比。给这三个维度定上限的
   理由只能是产品语义、控制面帧大小和吞吐，不是内存。
3. **两处真实越界，都是「上限存在但不生效」**：
   - `max_nodes` / `max_depth` 只在加载期比对 `contract.limits` 的**声明值**，不约束文档实际规模。
     实测 pc 上 8192 节点的流照常跑完（101.6 MB，60 s），edge 上 4096 节点跑到 journal 上限才停，
     edge（`max_depth = 8`）上 depth 32 的递归照常成功。
   - `output_inline_bytes` 的内联输出会原样进 `RunView`，而视图上限是 1 MiB 本机管理帧。
     pc 档上限 16 KiB × 128 节点 = 2 MiB，实测 `GET /api/v1/runs/{id}` 返回 500
     （`svcd unreachable: empty response frame`）。默认 8 KiB × 128 节点 = 1.03 MB，距帧上限
     只剩 20 KB。
4. **journal 上限是磁盘预算，不是内存预算**。journal 是落盘 segment + fsync + compact，进程内
   不保留历史事件；同一份 4096 节点文档，edge 在 4704 条事件停住（journal 1.05 MB，峰值 40.5 MB），
   pc 跑完（8196 条事件，1.83 MB，50.2 MB）——峰值跟着处理过的事件数走，不跟文件字节走。
5. **建议**：视图投影按总预算裁内联输出（与 preview 同一套账），保留 pc/server 的 16 KiB / 64 KiB；
   在修好之前把两者降到 4 KiB，与 edge 对齐。节点/深度上限补运行期强制。

## 2. 方法

- 机器：Windows 11 x86_64，i7-1260P（16 逻辑核），16 GB；release 构建。
- 每个场景起一个**全新的 daemon**：独立 `data_dir`、独立端口（18801 起）、`profile` 写死在
  `svcd.conf`；流文档直接写 `<data>/flows/<id>.json`，run 走 `POST /api/v1/runs`
  （`bindings` 为空，只使用 `value` 节点，不依赖 provider）。
- 终态从 run 的 journal 文件末行读（`run.succeeded` / `run.paused` / …）。**不轮询 run 视图**：
  视图本身可能超过 1 MiB 帧，那是被测对象之一，不能当测量通道。
- 峰值取 Win32 `PeakWorkingSet64`（Linux 取 `/proc/<pid>/status` 的 `VmHWM`），常驻取
  `WorkingSet64`；journal 字节与事件数由 segment 文件统计。
- 复跑：

  ```sh
  cargo build --release
  node tools/perf/flow_bench.mjs --out tmp/flow-bench.json       # 全矩阵，约 5 分钟
  node tools/perf/flow_bench.mjs --only nodes,frame --out tmp/x.json
  ```

  输出是 JSON `{host, results:[...]}`；`tmp/` 已被 git 忽略。

## 3. 数据

### 3.1 节点数（pc，链式 `value` 节点，输出 4 B）

| 展开节点 | journal 事件 | journal 字节 | 仅解析文档峰值 | 跑完峰值 | 跑完常驻 | 墙钟 |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 64 | 132 | 28 KB | — | 10.5 MB | 10.4 MB | 70 ms |
| 512 | 1028 | 226 KB | — | 16.6 MB | 15.0 MB | 520 ms |
| 2048 | 4100 | 913 KB | — | 32.1 MB | 25.7 MB | 4.0 s |
| 4096 | 8196 | 1.83 MB | 25.2 MB | 50.2 MB | 33.7 MB | 14.0 s |
| 8192 | 16388 | 3.68 MB | 40.9 MB | 101.6 MB | 48.5 MB | 60.1 s |

- 空 daemon 峰值 9.1 MB。
- 文档解析 ≈ **3.9 KB/节点**（(25.2−9.1)/4096、(40.9−9.1)/8192 一致）；跑起来再多
  ≈ **6 KB/节点**，合计 ≈ 10 KB/节点。
- 墙钟从 4096 到 8192 节点翻了 2 倍节点、4.3 倍时间（3.4 → 7.3 ms/节点），是超线性的；
  机制见 §4。

### 3.2 内联输出与 blob（1024 节点 × 7000 B 输出）

| 内联上限 | 峰值 | 常驻 | journal 字节 | `GET /runs/{id}` | 视图字节 |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0（一律 blob） | 87.9 MB | 60.0 MB | 7.74 MB | 200 | 407 KB |
| 8192（默认） | 88.7 MB | 64.0 MB | 7.63 MB | **500** | — |

- 仅解析文档：42.1 MB（7.2 MB 载荷 → 约 4.5×，serde 树 + `FlowDoc` 各存一份）。
- 跑起来再加约 46 MB：载荷无论内联还是 blob 都会留在内存里（表达式要求值可用），
  blob 只影响**视图**大小，不影响峰值。
- 512 节点的同组：内联 50.2 MB / blob 49.5 MB，差异在噪声内。

### 3.3 递归深度（自递归 `recursion`，每层 1 个节点）

| 深度 | 峰值 | 事件 | journal 字节 |
| ---: | ---: | ---: | ---: |
| 8 | 9.8 MB | 22 | 3.9 KB |
| 32 | 10.2 MB | 70 | 13.1 KB |
| 64 | 10.7 MB | 134 | 25.4 KB |
| 32（edge 档） | 10.2 MB | 70 | 13.1 KB |

每层约 16 KB；edge 档的 `max_depth = 8` 不阻止 depth 32 跑完。

### 3.4 并发根 run（pc，256 节点链）

| 并发 run | 峰值 | 常驻 | journal 字节 | 备注 |
| ---: | ---: | ---: | ---: | --- |
| 1 | 13.3 MB | 12.7 MB | 113 KB | |
| 2 | 16.7 MB | 15.5 MB | 226 KB | |
| 4 | 21.7 MB | 20.1 MB | 452 KB | |
| 8 | — | — | — | 第 5 条起 `409 conflict`：`flow_max_runs = 4` |

每多一条 256 节点的并发 run 约 **2.8–3.4 MB**（≈ 11–13 KB/节点，与 §3.1 同量级）。

### 3.5 journal 上限（edge，4096 节点，上限 5000 事件 / 1 MiB）

- 在 seq 4704 处 `run.paused(journal_limit)`；journal 1.05 MB；峰值 40.5 MB、常驻 37.7 MB。
- 同一份文档在 pc 上跑完 8196 条事件（1.83 MB journal，50.2 MB 峰值）。
  两个档位的峰值差来自**处理过的事件数**，不是 journal 文件大小。

### 3.6 run 视图与 1 MiB 本机帧

`RunView` 走本机管理帧，帧上限 `LOCAL_FRAME_MAX = 1 MiB`（`src/wire/message/ipc.rs:30`）。

| 场景 | 视图字节 | HTTP | 说明 |
| --- | ---: | ---: | --- |
| pc 128 节点 × 4 KiB | 537 KB | 200 | |
| pc 192 节点 × 4 KiB | 804 KB | 200 | |
| pc 256 节点 × 4 KiB | ~1.07 MB | **500** | 越过 1 MiB |
| pc 128 节点 × 15 KiB（内联上限抬到 16 KiB） | ~2 MB | **500** | pc 档上限的组合 |
| pc 128 节点 × 7.9 KiB（默认 8 KiB） | 1,028,165 B | 200 | 只剩 20 KB 余量 |
| edge 64 节点 × 3.9 KiB（默认 8 KiB / 上限 4 KiB） | 258 KB | 200 | |

- 500 的响应体是 `{"error":{"code":"internal","message":"svcd unreachable: empty response frame"}}`；
  控制通道写帧失败，客户端看到空帧。
- `trim_previews` 只裁 `preview`（blob 投影的 8 KiB 前缀，总预算 256 KiB），不裁 `output`。

## 4. 机制（读代码确认）

- **每 run 重新解析并编译文档**：`FlowRuntime::start_doc` 对同一份文档 `validate::parse` +
  `compile::compile`。8192 节点文档 0.7 MB JSON，解析成 `FlowDoc` 峰值 40.9 MB（约 3.9 KB/节点）。
- **每次 append 克隆整份视图**：`RunLog::append` 先 `self.view.clone()` 再 `apply`
  （`src/flow/runlog.rs:160`），事务校验通过后才落盘。视图里带着每个节点的内联 `output`，
  所以 run 期间内存约 2× 视图，且墙钟随节点数超线性（§3.1 的 4.3 倍）。
- **视图只裁 preview**：`RunView::trim_previews`（`src/flow/run.rs:251-266`）按 256 KiB 预算
  去掉 `preview`；`output` 不参与预算，直接进帧。
- **journal 落盘**：segment 追加 + `flow_journal_fsync`（默认 tick）+ compact；`max_bytes`
  只算 segment，不含 blob。进程内不保留历史事件，所以 journal 字节不是 RSS 预算。
- **递归是帧不是子 run**：每层一个 `Frame` + 2 条事件，约 16 KB。
- **单 run 内没有并行**：`prepare_graph` 对 `region.parallel` 与 `region.interval_ms` 直接
  `Unsupported`（`src/flow/engine/mod.rs:1335-1346`）；并发只有 `max_runs`。

## 5. 对照 §23.3

| §23.3 行 | 表值（edge/pc/server） | v4 现状 | 实测依据 |
| --- | --- | --- | --- |
| 展开节点数 | 64 / 128 / 128 | 只比 `contract.limits.max_nodes` **声明**；实际节点数不查、不夹取 | 8192 节点在 pc 跑完；edge 4096 节点跑到 journal 上限 |
| 单 run 调用数 | 256 / 1024 / 1024 | **无**；v4 没有「调用数」，递归用 `max_calls` | — |
| loop items | 100 / 1000 / 1000 | **无** items 上限；`region` 的 parallel/interval 未实现 | — |
| 并行 step | 2 / 8 / 32 | 单 run 内**串行**；并发只有 `flow_max_runs`（默认 4） | 8 条并发被 409 拒绝；4 条峰值 21.7 MB |
| journal 事件/字节 | 1 MiB / 16 MiB / 可配 | 已实现并强制（`pause`） | edge 4704 条事件暂停；字节是磁盘预算 |
| cache 条目 | 100 / 1000 / 10000 | **无** run cache（v1 已删） | — |
| 事件缓冲 | 64 KiB / 1 MiB / 可配 | v1 概念；v4 是视图 preview 预算 + journal writer 缓冲 | — |
| 递归深度 | 8 / 32 / 64 | 引擎按 `contract.recursion.max_depth`（≤64）停；档位值不生效 | edge 档 depth 32 成功 |

`Caps::table` 里另有三个求值预算（`eval_max_ops` / `eval_max_collection_items` /
`eval_max_reduce_bytes`），§23.3 没有对应行；本次未测（见 §7）。

## 6. 校准建议

| 项 | 现值 | 依据 | 建议 |
| --- | --- | --- | --- |
| `max_nodes` | 64 / 128 / 128 | 10 KB/节点：64 → 0.6 MB，128 → 1.3 MB | **保留数值**；补加载期按实际节点数强制（现在只查声明） |
| `max_depth` | 8 / 32 / 64 | 16 KB/层：64 → 1 MB | **保留数值**；补运行期按档位夹取 `recursion.max_depth` |
| `journal_max_events` | 5000 / 50k / 200k | 每事件约 3 KB 峰值（含视图克隆）；5000 → 15 MB | **保留**；与 `max_nodes` 挂钩（≥ 2×节点），并写明是磁盘预算 |
| `journal_max_bytes` | 1 / 16 / 64 MiB | 磁盘，不进 RSS | **保留**；文档里改成磁盘预算的口径 |
| `output_inline_bytes` | 4 / 16 / 64 KiB | 视图帧 1 MiB：128×16 KiB = 2 MiB（实测 500），默认 8 KiB 只剩 20 KB | 优先**修视图投影**（按总预算裁内联输出，blob + preview），保留现值；修好前 pc/server 降到 4 KiB |
| `max_runs` | 4（配置） | 每 run 2.8–3.4 MB | **保留**；限制理由是 CPU/延迟，不是内存 |
| 并行 step / 调用数 / loop items / cache / 事件缓冲 | — | v4 无消费方 | 从 §23.3 删除或改写成 v4 维度 |

> 2026-12-09 落地（#814）：投影按 `VIEW_INLINE_BUDGET_BYTES`（512 KiB）把超出的
> 内联输出转 blob + preview，`flow.runs.list` 改为摘要投影（不含输出）。
> `output_inline_bytes` 因此保持现值，不需要降。

## 7. 未测与限制

- 只测 Windows x86_64 release；WSL/Linux 未跑（本机没有可用的 Linux release 二进制）。
- 单次采样：峰值有 ±10% 波动（8192 节点两次 91.0 / 101.6 MB），表内数字按同一次矩阵取。
- 未覆盖：provider 调用（script/bin/plugin）、human wait 暂停、subflow 展开、journal compact 与
  崩溃恢复重放。
- 墙钟含 fsync 与视图克隆，未分离 CPU 与磁盘；「单核」目标没有量化。
- `eval_*` 三个预算与表达式内存未测；#826 只按 aggregate 样例校准了 pc 档（见 §7.1），
  更大集合、表达式峰值内存与 Linux 侧仍未实测。

### 7.1 #826：pc 档求值预算

`pc` 档的 `eval_max_ops` / `eval_max_collection_items` 原来是 1 000 000 / 10 000（#747 时
未实测的保守估计）。用 `samples/flows/aggregate.flow.json`（1 MiB 文本、131 072 行）复现：
`$split` 在 pc 档 10 000 项上限处失败。

同一份样例在 `tests/http/flow_samples.rs` 的「pc 档 + `flow_eval_max_collection_items = 200000`
+ `flow_eval_max_ops = 5000000`」用例跑通后，pc 档调整为 **200 000 项 / 5 000 000 步**；
edge（1 000 / 50 000）与 server（1 000 000 / 10 000 000）不变。`$reduce` 累加字节保持
16 MiB。表达式峰值内存与更大集合的线性度仍未实测。

## 8. 复跑

```sh
cargo build --release
node tools/perf/flow_bench.mjs --out tmp/flow-bench.json
```

每个场景独立 daemon（端口 18801 起，`bind = 127.0.0.1`），结束后立即杀进程。
`--only nodes,inline,frame` 可只跑子集；结果写 `--out` 指定的 JSON。
