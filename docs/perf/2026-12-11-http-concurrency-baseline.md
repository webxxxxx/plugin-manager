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
5. **预期**（未验证）：容量模式把 body 压到 64 KiB、stream 16 KiB 后，每连接约
   96 KiB，512 MiB 预算能排到 4096 天花板，约为现在的 10 倍；实现后再跑同一脚本
   验证。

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
  一档触顶；容量模式后要分别看两者是否还同步。
