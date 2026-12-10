# HTTP 并发基线实测（2026-12-11）

对象是 ADR-0066 的验收口径：**固定内存预算下的最大并发**。这份文档只给基线，
不设通过线；通过线等容量模式实现后再定。

## 1. 结论

1. **512 MiB 预算下，连接与流的上限都是 421**（`profile = auto → pc`，
   `workload = auto → interactive`）。第 422 条连接被服务端 reset（`ECONNRESET`），
   不是 503。
2. **限制并发的是每连接预留，不是内存实测值**：`max_complete_body = 1 MiB`、
   `stream_buffer = 32 KiB`，每连接约 1.07 MiB，421 × 1.07 MiB ≈ 450 MiB，
   正好把 512 MiB 预算花完。
3. **峰值 RSS 约 10 MiB，远低于预算**。预算是最坏情况预留，不是实测占用；空闲
   连接不分配那 1 MiB 的 body 缓冲。所以这个基准量的是「允许的并发」，RSS 只用来
   确认没超预算。
4. 保持 421 条连接时，新请求的 p99 仍在 1 ms 量级，没有因为连接数出现排队。
5. **容量模式实测已补**（§5）：body 钉到 73728、stream 8192 之后每连接约
   88 KiB，512 MiB 预算排到 4096 天花板，实测 accept 4094 条，约为基线的 9.7 倍。

## 2. 方法

- 脚本：[tools/perf/http_concurrency.mjs](../../tools/perf/http_concurrency.mjs)；
  每个 level 起一个全新的 release daemon（独立 `data_dir` 与端口）。
- 连接：keep-alive 握 `GET /api/v1/version` 的连接，不读 body；
  流：握 `GET /api/v1/flows/events` 的 SSE，并持续读掉事件（不读会被 TCP 背压
  顶住，量到的就不是上限）。
- 每档记录：accepted / refused、拒绝原因、峰值工作集、握满后的 p50/p99，
  以及 `GET /api/v1/settings` 报出来的生效值。
- 机器：Windows 11 x86_64，i7-1260P（16 逻辑核），16 GB。
- 配置：`mem_budget_bytes = 536870912`，`profile` / `workload` 留空（auto）。

```sh
cargo build --release
node tools/perf/http_concurrency.mjs --budget 536870912 --levels 128,512 --out tmp/conn.json
node tools/perf/http_concurrency.mjs --kind streams --budget 536870912 --levels 16,64,256,512 --out tmp/streams.json
```

## 3. 数据

生效值（两个 level 相同）：

| 键 | 值 |
|---|---|
| `profile` | pc（auto） |
| `workload` | interactive（auto） |
| `mem_budget_bytes` | 536870912 |
| `max_connections` | 421 |
| `max_streams` | 421 |
| `max_complete_body_bytes` | 1048576 |
| `stream_buffer_bytes` | 32768 |
| `max_body_bytes` | 67108864 |

连接：

| level | accepted | refused | 峰值 RSS | p50 | p99 |
|---:|---:|---:|---:|---:|---:|
| 128 | 128 | 0 | 9.6 MiB | 0.71 ms | 1.16 ms |
| 512 | 419 | 93（`ECONNRESET`） | 10.0 MiB | 0.52 ms | 0.74 ms |

流：

| level | accepted | refused | 峰值 RSS |
|---:|---:|---:|---:|
| 16 | 16 | 0 | 9.5 MiB |
| 64 | 64 | 0 | 9.5 MiB |
| 256 | 256 | 0 | 9.7 MiB |
| 512 | 419 | 93（`ECONNRESET`） | 9.8 MiB |

## 4. 已知局限

- 空闲连接不分配预留缓冲，**RSS 不能证明「预留被用满时也不会超预算」**。要覆盖
  这一点，需要一个「带着实际 body 握连接」的场景（例如每条连接发一个 1 MiB 的
  POST 并暂停），后续再加。
- 拒绝原因是 reset 而不是 503：admission 目前在 accept 之后直接关连接，客户端
  看到的是 `ECONNRESET`。ADR-0066 若要让客户端可解释，可能需要一个明确的 503
  （单独决定，不在基线范围）。
- `max_streams` 与 `max_connections` 解出来相同（421），所以流场景和连接场景在同
  一档触顶。容量模式（§5）后两者仍同步到 4096，两者都还没被单独压到更低。

## 5. 容量模式实测（同日，实现之后）

同一脚本、同一台机器、同一份 512 MiB 预算，只换了实现（ADR-0066 §2 落地）：
`profile = auto → pc`，`workload = auto → interactive`，`max_complete_body_bytes`
钉到 73728（80 KiB 地板 − 8 KiB stream），`stream_buffer_bytes` 8192。

生效值：

| 键 | 值 |
|---|---|
| `profile` | pc（auto） |
| `workload` | interactive（auto） |
| `mem_budget_bytes` | 536870912 |
| `max_connections` | **4096**（天花板） |
| `max_streams` | **4096** |
| `max_complete_body_bytes` | 73728 |
| `stream_buffer_bytes` | 8192 |
| `max_body_bytes` | 67108864 |

连接：

| level | accepted | refused | 峰值 RSS | p50 | p99 |
|---:|---:|---:|---:|---:|---:|
| 128 | 128 | 0 | 10.3 MiB | — | — |
| 512 | 512 | 0 | 10.6 MiB | — | — |
| 1024 | 1024 | 0 | 11.9 MiB | — | — |
| 2048 | 2048 | 0 | 13.9 MiB | — | — |
| 4096 | 4094 | 2（`ECONNRESET`） | 18.2 MiB | 12.8 ms | 15 ms |

流（`GET /api/v1/flows/events`）：

| level | accepted | refused | 峰值 RSS |
|---:|---:|---:|---:|
| 128 | 128 | 0 | 9.7 MiB |
| 512 | 512 | 0 | 10.4 MiB |
| 1024 | 1024 | 0 | 11.4 MiB |
| 2048 | 2048 | 0 | 13.6 MiB |
| 4096 | 4094 | 2（`ECONNRESET`） | 18.1 MiB |

结论：

1. **同一预算下并发从 421 提到 4094，约 9.7 倍**，触顶原因从「每连接预留」变成
   「4096 天花板」——这正是 ADR-0066 的目标。
2. 峰值 RSS 18.2 MiB，仍远低于 512 MiB 预算：空闲连接不分配预留缓冲，预算是
   最坏情况的上界，不是实测占用。
3. 4096 档有 2 条被 reset（4094/4096）。批量开连接时服务端在 accept 之后按
   `max_connections` 关掉越界的那些，客户端看到 `ECONNRESET`；这是 admission 的
   既有行为（见 §4），不是这一档独有的。
4. 握满 4096 条之后新请求的 p99 从 1 ms 量级涨到 15 ms：这一档的瓶颈已经不是
   内存，而是 server loop 与 accept 的调度。4096 天花板是否要抬（fd / epoll /
   IOCP）是 ADR-0066 Open questions 里的独立决定，这次没有动。

合并前用最终二进制复跑（level 512 / 2048 / 4096）：512 / 2048 全接受，4096 档
4094 接受、峰值 18.3 MiB——与上表一致（差异在测量噪声内）。

复跑：

```sh
cargo build --release
node tools/perf/http_concurrency.mjs --budget 536870912 --levels 128,512,1024,2048,4096 --out tmp/conn.json
node tools/perf/http_concurrency.mjs --kind streams --budget 536870912 --levels 128,512,1024,2048,4096 --out tmp/streams.json
```

## 6. 两种模式并存（同日补测）

上面的 §3 是形状表口径、§5 是容量模式口径。两种模式现在**同时存在**，由 `profile` 选：`edge` 走形状表（受限设备），`pc` / `server` 走容量模式（资源充足设备）。为了横向比，同一份 512 MiB 预算各跑一次：

```sh
node tools/perf/http_concurrency.mjs --profile edge --workload interactive --budget 536870912 --levels 128,512 --out tmp/edge.json
node tools/perf/http_concurrency.mjs --budget 536870912 --levels 128,512,2048,4096 --out tmp/capacity.json
```

| 模式 | 生效值 | level 512 | 峰值 RSS |
|---|---|---:|---:|
| `profile = edge`、`workload = interactive` | `max_connections = 421`，body 1 MiB，stream 32 KiB | 419 接受 / 93 拒绝（`ECONNRESET`） | 10.0 MiB |
| `profile = auto → pc`（容量模式） | `max_connections = 4096`，body 73728，stream 8192 | 512 全接受（同预算到 4094） | 18.2 MiB |

顺带量了受限设备常见的小预算：`--profile edge --budget 134217728`（128 MiB）时形状表派生出
`max_connections = 1211`（`workload = tiny`，body 64 KiB、stream 8 KiB），level 256 全接受，
峰值 9.6 MiB。

结论：形状表不是「旧版本」，它买的是「每个形状都有可算的上界」；容量模式买的是「固定预算下并发最大」。
同一预算下容量模式的每连接预留是形状表的 1/12（88 KiB vs 1.07 MiB）。
