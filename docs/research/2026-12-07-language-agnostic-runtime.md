# 语言无关的运行时与插件：Wasm、WIT 与可选的多语言实现

> 调研日期：2026-12-07（Asia/Shanghai）。外部来源访问日期同日。
>
> 关联：[执行模式与通用 UI 框架](2026-12-07-execution-modes-and-ui-framework.md)、
> [Flow IR v2 与 Runtime](../specs/2026-12-07-flow-ir-and-runtime.md)、
> [从 IR 到应用](2026-12-07-ir-to-app-compiler-runtime.md)。
>
> 问题：**能不能不绑定某一种开发语言，包括我们的运行时？**
> 答案：能，但不是靠“选一门万能语言”，而是靠**四层解耦**；其中 Wasm Component Model + WIT
> 是目前最接近“语言无关能力/插件 ABI”的成熟方案。

---

## 0. 先说结论

### 0.1 四个层面，分别回答

| 层 | 是否绑语言 | 方案 |
|---|---|---|
| **定义（IR）** | 不绑 | JSON；已有 |
| **能力契约** | 不绑 | WIT / JSON Schema / OpenAPI / gRPC |
| **能力实现（provider/plugin）** | 不绑 | **Wasm Component**（首选）；HTTP/gRPC/进程作为补充 |
| **Runtime 实现** | 必然用某门语言写 | 定义 **Host ABI + 一致性测试**；一个参考实现，多语言实现可选 |
| **UI** | Web 不绑；Native 绑渲染器 | UI Schema + Web/Native 渲染器；自定义组件走注册表 |

**没有“用任何语言写都自动兼容”的运行时**；有的是**语言无关的契约** + **可替换的实现**。

### 0.2 推荐栈

1. IR：JSON（已定）。
2. 能力契约：**WIT**（WebAssembly Interface Types）。
3. Provider/plugin：**Wasm Component**（Rust/Go/Python/JS/C#/C/C++/Zig…）。
4. 参考 Runtime：Rust + **Wasmtime**（组件模型）；edge 可用 **WAMR**。
5. 重型/外部能力：HTTP/gRPC/进程 provider，不强行 Wasm。
6. UI：**UI Schema** + Web 渲染器（P1）+ Native 渲染器（P3）；WebView 兜底。
7. 多 Runtime 实现：先出 **Host ABI + 一致性测试**；不要现在就写第二套。

---

## 1. 为什么 Wasm Component Model 是核心

### 1.1 它解决什么

- **语言无关接口**：WIT 定义函数/类型/资源，`wit-bindgen` 为多种语言生成绑定；
- **可组合**：组件之间通过 import/export 链接，不依赖进程/网络；
- **沙箱**：默认无文件/网络权限，能力通过 WASI/host 显式授予；
- **可移植**：同一 `.wasm` 可在 x86/ARM/浏览器/边缘运行；
- **快速冷启动**：比容器/进程更适合 serverless；
- **强类型**：比 JSON/bytes 插件协议更可校验。

来源：Bytecode Alliance
[Component Model 文档](https://component-model.bytecodealliance.org/)、
[Wasmtime 运行组件](https://component-model.bytecodealliance.org/running-components/wasmtime.html)、
[WASI releases](https://wasi.dev/releases)。

### 1.2 语言与工具链

| 语言 | 工具链 | 成熟度 |
|---|---|---|
| Rust | `cargo component`、`wasm32-wasip2` | 最好 |
| Go | TinyGo / Go WASI | 好 |
| Python | `componentize-py` | 稳定（WASI P2） |
| TypeScript/JS | `jco` + `componentize-js` | 稳定（WASI P2） |
| C/C++ | `wit-bindgen` + clang | 可用 |
| C#/.NET | `componentize-dotnet` / NativeAOT | 可用 |
| Zig / AssemblyScript / Kotlin? | 社区工具链 | 视生态 |

wasmCloud 的语言支持表把 TypeScript/JS、Python、Rust、Go 列为第一梯队；其余语言
“能编译到 Wasm，但工具链体验不一”。来源：
[wasmCloud Language Support](https://wasmcloud.website.cncfstack.com/docs/wash/developer-guide/language-support/)。

### 1.3 Runtime 选择

| Runtime | 特点 | 适合 |
|---|---|---|
| **Wasmtime** | 组件模型参考实现、WASI 0.2/0.3、Rust/C API | 服务端/桌面/平台 |
| **Wasmer** | 多语言 embedding、生态 | 通用 |
| **WAMR** | 极小（解释器 ~85K、AOT ~50K）、嵌入式 | edge/小内存 |
| **WasmEdge** | 边缘/云原生 | edge/serverless |
| **浏览器** | 原生 Wasm | Web 端 |

来源：[WAMR 文档](https://wamr.gitbook.io/document/basics/introduction/wamr_project)、
[Wasmtime](https://component-model.bytecodealliance.org/running-components/wasmtime.html)。

### 1.4 2026 的状态

- WASI 0.2 稳定；WASI 0.3/P3 正在落地（并发/async 等）；
  来源：[WASI releases](https://wasi.dev/releases)、
  [wasmCloud 2026-06 会议记录](https://wasmcloud.website.cncfstack.com/community/2026-06-17-community-meeting/)。
- 组件模型已有 `implements`、静态绑定、跨语言组合；Wasmtime 46 起跟 WASI 0.3 接口。
- 生产可用，但**线程/网络/调试/GC/生态**仍有差异；选语言要看工具链成熟度。

### 1.5 限制

- 线程/并发模型受 WASI 能力限制；不是所有语言 runtime 都支持；
- 网络/文件/时钟/随机必须经 host/WASI 显式授予；
- Python/JS 组件的体积/性能不如编译语言；
- 调试、profiling、panic 语义跨语言不一致；
- 组件模型工具链仍在演进，版本要锁。

---

## 2. 其他语言无关方案

### 2.1 Extism（更简单的插件 ABI）

- Wasm 插件 + 多语言 Host SDK / PDK：Rust、Go、JS、Python、C#、Java、C/C++、Zig、Haskell…
- 插件接口是**字节/JSON**，不是强类型 WIT；更简单，但契约校验弱。
- 适合“快速支持多语言插件”，不适合复杂类型/组合。
- 来源：[Extism Host SDK](https://extism.org/docs/quickstart/host-quickstart/)、
  [Plugin PDK](https://extism.org/docs/quickstart/plugin-quickstart/)。

### 2.2 wasmCloud

- Actor + capability provider 模型；组件语言无关；NATS 连接；分布式能力。
- 比我们需要的重；如果未来要做跨节点能力市场，可参考。
- 来源：[wasmCloud FAQ](https://wasmcloud.website.cncfstack.com/docs/0.82/reference/faq/)。

### 2.3 Fermyon Spin

- Serverless Wasm 函数/组件；多语言；HTTP 触发；组件依赖。
- 适合 serverless worker/http 入口；不是通用工作流 runtime。
- 来源：[CNCF Spin webinar](https://www.cncf.io/online-programs/cncf-on-demand-webinar-serverless-webassembly-functions-polyglot-programming-made-easy-with-spin/)。

### 2.4 OCI 容器 + HTTP/gRPC

- 任何语言都能写 provider；成熟、生态大；冷启动慢、体积大、边缘不友好。
- 适合重型/长驻 provider，不适合 edge/serverless 默认。

### 2.5 Temporal / Dapr / Serverless Workflow

- Temporal：工作流用多语言 SDK 写（Go/Java/TS/Python/.NET/PHP/Ruby），但定义是代码，不是 IR；
  server 是 Go。适合“代码即工作流”，不适合“IR 可编辑”。
- Dapr：语言无关的 service invocation/state/pubsub sidecar；不是工作流 IR。
- Open Workflow/Serverless Workflow：JSON/YAML 规范，多实现；可参考其表达式/状态模型。
- 它们证明“契约/协议语言无关”可行，但不直接给“IR + 多语言 provider + 多语言 runtime”。

### 2.6 GraalVM / JVM 多语言

- 多语言同进程，但绑定 JVM、体积/启动成本高；不适合 edge。

---

## 3. Runtime 本身能不能不绑语言？

**严格说：不能。** 运行时是一个程序，必然用某门语言写。能做的是：

1. **契约语言无关**：IR/JSON + WIT/JSON Schema；
2. **Host ABI 语言无关**：定义 host 函数（journal、capability call、event、secret、clock）的
   WIT 接口；
3. **参考实现 + 一致性测试**：先写一个高质量 runtime（Rust + Wasmtime），把 ABI 和测试固化；
4. **可选多实现**：其他语言（Go/C#/Java/C++）可以嵌入 Wasm 引擎实现同一 ABI；
   像 OCI runtime（runc Go / crun C）、LSP、WASI runtime 一样，多实现靠**规范 + 测试**，
   不靠“同一门语言”。

类比：

| 规范 | 多实现 |
|---|---|
| OCI Runtime Spec | runc（Go）、crun（C） |
| WASI | Wasmtime、Wasmer、WAMR、WasmEdge |
| LSP | VS Code、Neovim、Emacs 等 |
| Open Workflow | 多个 runtime/工具 |

**建议**：现在只做一个参考 runtime；把 **Host ABI + 一致性测试** 当产品资产。
第二套 runtime 等到有明确的部署/合规需求再做，不要为了“语言中立”先写两套。

### 3.1 Host ABI 草案（WIT 风格）

```wit
package flow:host@1.0.0;

interface journal {
  record: func(event: event) -> result<_, error>;
  snapshot: func(run-id: string) -> result<option<list<u8>>, error>;
}

interface capability {
  call: func(req: request) -> result<reply, error>;
}

interface secret {
  get: func(name: string) -> result<string, error>;
}

world runtime {
  import journal;
  import capability;
  import secret;
  // clock/random/event...
}
```

- Provider 组件导出 `flow:capability`；host 注入 journal/secret/clock。
- 任何能生成 WIT 绑定的语言都能写 provider。
- host 自己的语言不影响 ABI。

---

## 4. UI 的语言无关性

- **Web** 是最语言无关的 UI 基座：HTML/CSS/JS/Wasm；任何语言都能编译到 Wasm/JS。
- **Native** 不是语言无关的：每个平台/工具包有自己的 API；只能通过**声明式 UI Schema**
  + 多渲染器来隔离。
- 方案：
  - UI Schema（JSON）→ Web 渲染器（DOM）；
  - UI Schema → Native 渲染器（Slint/egui/iced；或代码生成）；
  - 自定义组件：Web 用沙箱组件；Native 用宿主 SDK 注册；不能任意语言直接写原生控件。
- 结论：**UI Schema 语言无关；渲染器不是**。接受这一点，比追求“任意语言写原生 UI”现实。

---

## 5. 对本产品的建议

### 5.1 分层落地

| 层 | 选择 |
|---|---|
| IR | JSON（不变） |
| 能力契约 | WIT（首选）+ JSON Schema 做数据校验 |
| Provider | Wasm Component（首选）；HTTP/gRPC/进程（重型/外部） |
| Runtime | Rust + Wasmtime 参考实现；WAMR 作为 edge 可选 |
| Serverless worker | Wasm 组件（冷启动/沙箱）；或轻量进程 |
| 长驻 service | 进程/容器；Wasm 可选 |
| UI | UI Schema + Web/Native 渲染器 |
| 多 runtime | Host ABI + 一致性测试；第二实现后置 |

### 5.2 不要做

- 不要为了“语言无关”同时写多套 runtime；
- 不要强行把所有 provider 塞进 Wasm（数据库驱动、重型 SDK、GPU 等不适合）；
- 不要让 UI Schema 变成任意 HTML/JS（安全和一致性会崩）；
- 不要把 WIT 当成运行时唯一契约：数据 schema/错误/版本仍要 JSON Schema/语义版本。

### 5.3 迁移路径

1. 定义 WIT 能力契约 + Host ABI；
2. 先接 Wasm provider（Rust/Go/Python 各一个样例）；
3. 保留 HTTP/gRPC/进程 provider 作为补充；
4. serverless worker 先支持 Wasm 组件；
5. edge 用 WAMR 的构建选项；
6. 需要第二 runtime 时，用一致性测试驱动，不靠口头兼容。

### 5.4 现有 wireguard / meow 插件能迁移吗？

**部分能，数据面不能。** 这两个插件都是系统级网络插件：真正干活的部分要碰 TUN、路由、
防火墙、DNS、进程/服务管理；Wasm 沙箱默认没有这些权限。

| 部分 | 能 Wasm？ | 说明 |
|---|---|---|
| meow 的 YACD / `web/index.html` | 已经是 Web | 不需要迁移；UI 用 UI Schema/Web 即可 |
| `meow-cfg`（配置校验/生成） | **能** | 纯逻辑；读写文件通过 host FS 能力 |
| meow 的控制 API、健康检查、状态机 | **能** | 纯逻辑/网络客户端；host 提供 socket/secret |
| `meow` 代理内核（数据面） | **不能** | 需要 TUN/raw socket/高性能转发；保持 native |
| `meow.sh` / `meow-fw.sh`（TUN、nft、iptables、DNS、进程） | **不能** | 需要 netlink/nft/进程/服务管理；改成 host 能力或 native adapter |
| WireGuard 样张的 Python NDJSON agent（控制） | **能** | 它只是控制面；可编译/重写为 Wasm 组件 |
| 真实 WireGuard 内核/TUN/路由 | **不能** | 需要内核接口/特权；native |
| 用户态 WireGuard（wireguard-go/boringtun） | 理论能，**不建议** | 需要 TUN + UDP；每包跨 Wasm 边界，吞吐差；TUN 仍要 host |

**迁移模式**（控制面 Wasm + 数据面 native）：

```
[Wasm 组件] 配置/校验/API/健康/状态/UI 后端
      │  WIT imports: net.tun, net.route, net.nft, dns.bind, proc.spawn, fs
      ▼
[Host / native adapter] 真正执行特权操作（按 OS/内核分实现）
```

- Wasm 只做**可移植逻辑**；特权操作通过 host 能力显式授予，host 做权限检查。
- 现有 `.spk` 进程插件可以继续用；插件模型新增 `runtime: wasm | native | process`，
  不强制迁移。
- Shell 脚本迁移不是“编译一下”：`nft`/`ip`/`systemctl` 这些命令要改写成 host 接口，
  这是主要工作量。
- 如果只是想让第三方写“配置转换/规则生成/健康检查”这类逻辑，Wasm 很合适；
  如果想让 Wasm 直接接管 TUN/转发，不合适。

**结论**：

- **wireguard 插件**：控制 agent 可以 Wasm；真实 WireGuard/TUN/路由保持 native。
- **meow 插件**：`meow-cfg`/控制 API/UI 后端可以 Wasm；代理内核、TUN/nft/DNS/进程保持 native。
- **不要整体迁移**；按“控制/数据”拆，Wasm 负责逻辑，native 负责特权。
- 现有插件不必重写；Wasm 是新增的 runtime 选项，不是替代品。

### 5.5 性能量级：Wasm 插件 + 多语言 Host SDK

先给结论：**计算损失通常 1.5–2×；跨边界单次几十 ns–1 µs；真正贵的是序列化/拷贝和
“每包/每 item 跨边界”。** 工作流按 step 调用，损失通常 <1%；数据面按包调用，不能用。

| 场景 | 相对 native 的损失 | 说明 |
|---|---|---|
| CPU 密集，Wasmtime JIT/AOT | **1.5–2×** | Cranelift 在 SPEC 2017 约 1.5–1.9×；优化 AOT 在算术内核接近 native |
| 解释器（WAMR interpreter / Wasmi） | **5–20×** | 迭代/分支密集可 >10×；edge 建议 AOT |
| 冷启动 | Wasm **0.1–5 ms**；native 进程 10–100 ms；容器 100 ms–s | serverless 上 Wasm 是优势 |
| 组件调用边界 | **0.1–1 µs/次** | 简单 host call 几十 ns；typed component call ~0.7–0.9 µs |
| 大 payload 跨边界 | **1 µs–ms/次** | 序列化/拷贝主导；WIT slice 热调用 250 ns vs native 5 ns |
| 多语言 Host SDK FFI | **ns–10 µs/次** | Rust/C 最小；Go cgo ~0.1–1 µs；Python/Java/.NET ~0.1–10 µs |
| Host SDK 走独立进程/HTTP | **0.1–10 ms/次** | 用 Unix socket/gRPC；不要每 step 一次 HTTP |
| IO 密集/粗粒度 | **5–10% 总体** | 调用粗、host 做 IO 时边界可忽略 |
| 每包/每 item 跨边界 | **5–50×+** | 数据面不可行；批处理/宿主侧循环 |

来源与口径：

- Cranelift ~1.5–1.9× native（社区实测，SPEC 2017）：
  <https://althacker.news/item?id=49544504>
- 组件调用/跨边界 ns–µs 级；typed component call ~0.67 µs：
  <https://bytecodealliance.github.io/zulip-archive/stream/217126-wasmtime/topic/About.20core.20module.20vs.20component.20call.20performance.html>
- WIT slice 热调用 250 ns vs native 5 ns：
  <https://bytecodealliance.github.io/zulip-archive/stream/206238-general/topic/Access.20raw.20TypedFunc.20and.20guest.20Memory.20in.20.22component.20mode.22.3F.html>
- AOT/JIT 接近 native、解释器 >10×（2026 论文，ML/算术负载）：
  <https://ieeexplore.ieee.org/document/11687771>
- Wasmi 等解释器 2.5–10.7×（wasmi-benchmarks）：
  <https://althacker.news/item?id=49521031>

**对本产品的含义**：

1. 工作流 step 的耗时通常在 ms–s 级；0.1–1 µs 的边界开销 **<0.1–1%**，可忽略。
2. serverless 冷启动是 Wasm 的主要收益（ms vs 100 ms–s）。
3. 大对象（图片/文件）不要每次跨边界 JSON；用 blob/共享内存/一次批量。
4. 多语言 Host SDK 不要把调度器放到 Python/Java；**kernal 留在 Rust**，SDK 做薄客户端；
   FFI/进程边界只发生在“调用插件”这一层。
5. 数据面（WireGuard/meow 转发、每包处理）保持 native；Wasm 只做控制/配置/健康。
6. edge 用 AOT（WAMR/Wasmtime AOT），不要用解释器跑热逻辑。

> 这些是量级，不是承诺。最终以你们的 step 耗时、payload 大小、调用频率做基准；
> 建议用 `wasmi-benchmarks` + 自己的真实插件各跑一遍。

### 5.6 核心 runtime 用什么语言？

**建议：核心 runtime 继续用 Rust；语言无关性放在 IR/契约/插件层，不是把 kernel 重写成多语言。**

| 语言 | 性能 | 体积/内存 | 边缘交叉编译 | 安全 | 结论 |
|---|---|---|---|---|---|
| **Rust** | 接近 C/C++ | 小；无 GC；可 1.5–4 MiB | musl/ARM 成熟；部分 tier 3 | 内存安全 | **核心 runtime 首选** |
| C/C++ | 最高 | 最小 | 成熟 | 手动内存 | 只做系统 adapter/驱动 |
| Go | 好 | 大（5–15 MiB+）；GC 停顿 | 很容易 | 内存安全 | 边缘 kernel 不推荐 |
| Zig | 高 | 小 | 成长中 | 手动/部分安全 | 观望；可做组件 |
| C#/Java | 中 | 大；JIT/GC | 困难 | 托管 | 不适合边缘 kernel |

Rust 的优势不是“最快”，而是**性能、体积、内存安全、交叉编译、无 GC 的组合**：

- 边缘设备最怕 GC 停顿和内存峰值；Rust 无 GC、可静态预算；
- 当前仓库的 lean 构建已经 ~1.5 MiB；Go/C# 很难做到；
- `--no-default-features` + feature flags 可以裁掉 http/gui；
- Wasmtime/WAMR 都有 Rust 绑定，host 可以继续 Rust；
- 交叉编译到 `aarch64/armv7-unknown-linux-musl` 是常规操作（CI 要覆盖）。

**但不要把“Rust”变成生态门槛**：

- IR 是 JSON，谁能生成都行；
- provider/plugin 是 Wasm Component，Rust/Go/Python/JS/C# 都能写；
- Host SDK 可以是薄客户端（Rust 核心 + Python/Go/Java 绑定）；热路径不进脚本语言；
- 系统特权 adapter（TUN/nft/进程）用 Rust/C 写，按平台分；
- 如果未来要第二 host 实现（Go/C#），用 Host ABI + 一致性测试驱动，不重写现有 kernel。

**边缘部署建议**：

- `opt-level=z`、LTO、`panic=abort`、strip、静态 musl；
- 避免 async runtime 和重型 TLS；rustls/ring 已够；
- Wasm 插件用 **AOT**（WAMR/Wasmtime AOT），不要解释器；
- 所有队列/缓存/journal 有界；profile 预算硬夹取；
- CI 覆盖真实设备/架构，不只 `cross` 编译。

---

## 6. 结论

- **没有一门“万能语言”**；有**语言无关的 IR/契约 + 可替换实现**。
- **Wasm Component Model + WIT** 是目前最成熟的语言无关 provider/plugin ABI；
  Wasmtime/WAMR/WasmEdge 覆盖服务端到 edge。
- **Runtime 实现必然绑语言**；用 Host ABI + 一致性测试把“实现”变成可替换项；
  先做一个参考实现，不要先写多套。
- **UI** 的 Web 侧语言无关；Native 侧靠 UI Schema + 渲染器隔离，自定义组件走注册表。
- 对本产品：IR JSON + WIT 契约 + Wasm provider + Rust/Wasmtime 参考 runtime + WAMR edge +
  UI Schema/Web/Native；HTTP/gRPC 作为重型 provider 的补充。

---

## 7. 来源

- Bytecode Alliance Component Model：<https://component-model.bytecodealliance.org/>
- Wasmtime 运行组件：<https://component-model.bytecodealliance.org/running-components/wasmtime.html>
- WASI releases：<https://wasi.dev/releases>
- wasmCloud 语言支持：<https://wasmcloud.website.cncfstack.com/docs/wash/developer-guide/language-support/>
- wasmCloud FAQ：<https://wasmcloud.website.cncfstack.com/docs/0.82/reference/faq/>
- Extism Host SDK：<https://extism.org/docs/quickstart/host-quickstart/>
- Extism Plugin PDK：<https://extism.org/docs/quickstart/plugin-quickstart/>
- Fermyon Spin（CNCF webinar）：<https://www.cncf.io/online-programs/cncf-on-demand-webinar-serverless-webassembly-functions-polyglot-programming-made-easy-with-spin/>
- WAMR：<https://wamr.gitbook.io/document/basics/introduction/wamr_project>
- Wasmtime 46 / WASI P3（wasmCloud 会议）：<https://wasmcloud.website.cncfstack.com/community/2026-06-17-community-meeting/>
