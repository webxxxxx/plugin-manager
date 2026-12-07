# 通用测试用例与一致性套件：数据驱动 + Harness 协议

> 设计日期：2026-12-07（Asia/Shanghai）。
>
> 关联：[语言无关的运行时](2026-12-07-language-agnostic-runtime.md)、
> [Flow IR v2 与 Runtime](../specs/2026-12-07-flow-ir-and-runtime.md)、
> [产品需求总表](../specs/2026-12-07-product-requirements.md)。
>
> 问题：**有没有“通用测试用例语言”，Rust 写完后换其它语言也能跑同一套测试？**
>
> 答案：**没有单一标准语言；但有成熟做法：数据驱动的 conformance suite + 每语言一个薄 harness。**
> 测试用例是 JSON/YAML 数据，不是某门语言的测试代码；断言是“规范化后的事件轨迹 + 终态”。

---

## 0. 先说结论

### 0.1 不存在“万能测试语言”，存在“万能测试数据”

- 测试用例 = **数据**（输入、操作序列、期望）；
- 执行 = **harness**（每个 runtime 实现一个薄适配器）；
- 断言 = **规范化事件轨迹 + 终态 + 用量**；
- 跨语言 = 跑同一套数据，比较同一份规范化轨迹。

这就是 JSON Schema Test Suite、Test262、WebAssembly spec tests、OCI runtime-tools、
gRPC interop 的共同做法。

### 0.2 推荐形态

```
cases/<domain>/<case>.json     # 用例：given / steps / expect
fixtures/ir/*.json             # IR 样例
fixtures/providers/*.json      # provider 假实现/桩
schema/case.schema.json        # 用例格式
runner (Rust/Go/Python/…)      # 薄 harness：执行 steps，收集 trace
```

- Rust 先写 **reference runner**；
- 其它语言只实现 **harness 协议**，不重写用例；
- CI 对每个实现跑同一 suite；可选 differential 模式。

---

## 1. 先分清测试类型

| 类型 | 是否跨语言 | 形式 |
|---|---|---|
| 单元测试 | 否 | 各语言自己的框架 |
| **一致性/合同测试** | **是** | 数据用例 + harness |
| 属性测试（幂等/恢复/预算） | 部分 | 各语言属性库 + 共享不变量 |
| 差分测试 | 是 | 两个实现跑同一用例，比较 trace |
| UI 测试 | 部分 | Web 用 Playwright；Native 用各平台工具 |
| 性能基准 | 否 | 各语言 benchmark；共享场景描述 |

**不要把 UI/性能塞进 conformance suite**；它们有各自的工具和噪声源。

---

## 2. 用例格式（Flow Conformance Suite v1）

### 2.1 用例骨架

```json
{
  "suite": 1,
  "id": "join/no_failure/if-else",
  "title": "if/else 用 no_failure 汇合",
  "profile": "pc",
  "ir": "fixtures/ir/if-else.json",
  "bindings": {
    "http.get@1": {"provider": "fake:http"},
    "demo.yes@1": {"provider": "fake:yes"},
    "demo.no@1": {"provider": "fake:no"}
  },
  "given": {
    "input": {"ok": true},
    "params": {},
    "clock": "2026-01-01T00:00:00Z"
  },
  "steps": [
    {"op": "start_run"},
    {"op": "wait_event", "type": "run.succeeded"}
  ],
  "expect": {
    "run": {"status": "succeeded", "output": {"from": "yes"}},
    "events": [
      {"type": "run.started"},
      {"type": "node.succeeded", "node": "check"},
      {"type": "node.succeeded", "node": "yes"},
      {"type": "node.skipped", "node": "no", "reason": "when"},
      {"type": "run.succeeded"}
    ],
    "usage": [{"capability": "demo.yes@1", "count": 1}]
  }
}
```

### 2.2 操作（steps）

| op | 参数 | 语义 |
|---|---|---|
| `start_run` | `input` 可覆盖 | 启动 run |
| `wait_event` | `type`、超时 | 等到事件 |
| `submit_wait` | `values`、`wait_id?` | 提交人工输入 |
| `cancel` | — | 取消 run |
| `recover` | `mode` | 模拟崩溃/重启 |
| `advance_clock` | `ms` | 推进逻辑时钟 |
| `inject_fault` | provider/step/class | 让 provider 失败 |
| `snapshot` | — | 取 run 快照 |

> 所有操作是**数据**；harness 负责调用实现。

### 2.3 期望（expect）

- `run.status` / `run.output` / `run.error.class`；
- `events`：有序列表；支持 `unordered`、`subset`、`ignore`；
- `usage`：能力调用次数/单位；
- `waits`：挂起/提交状态；
- 可选 `trace`：规范化 JSONL 文件，逐事件比较。

匹配器：

| 匹配器 | 用法 |
|---|---|
| 字面量 | 精确相等 |
| `{"$any": true}` | 任意值 |
| `{"$regex": "..."}` | 字符串正则 |
| `{"$subset": {...}}` | 对象子集 |
| `{"$one_of": [...]}` | 多实现差异（谨慎） |
| `{"$ref": "fixtures/..."}` | 引用固定值 |

### 2.4 规范化（跨语言的关键）

用例/轨迹必须去掉实现差异：

- run_id、node attempt、时间戳 → 占位符（`$run_id`、`$ts`）或忽略；
- 并发事件的顺序 → `unordered` 或按 `seq` 稳定排序；
- JSON 数字：整数/浮点统一表示；避免 `-0`/`1.0` 差异；
- Unicode：NFC 规范化；字符串比较按 code point；
- 错误 detail：只断言 class + 稳定片段，不断言完整文案；
- 浮点/时间/随机：用逻辑时钟和 fixture，不用真实时钟。

---

## 3. Harness 协议

### 3.1 最小 CLI

```
flow-conformance run --case cases/join/no_failure.json \
  --runtime ./my-runtime --out trace.jsonl
```

runtime 以 `--test-harness` 模式启动，stdin/stdout 走 JSON-RPC：

```json
{"op":"start_run","ir":"...","input":{...},"bindings":{...}}
{"ok":true,"run_id":"$run_id"}
{"op":"wait_event","type":"run.succeeded"}
{"ok":true,"event":{...}}
```

或 HTTP：`POST /__test__/start`、`GET /__test__/events`、`POST /__test__/wait`。
CLI/stdin 更简单、无端口冲突，推荐先做。

### 3.2 输出

- `trace.jsonl`：每行一个事件，已规范化；
- `result.json`：`{run, usage, waits, error?}`；
- 退出码：0 通过，1 失败，2 用例/schema 错误，3 harness 错误。

### 3.3 每个语言实现什么

只实现：

1. 读 JSON；
2. 把 `op` 映射到 runtime API；
3. 收集事件/终态；
4. 按 matcher 断言（或输出 trace 交给统一比较器）。

**不需要**在每个语言重写 200 个用例。

---

## 4. Rust 先写的正确姿势

1. **用例放数据文件**，不要埋在 `#[test]` 函数里；
2. Rust 写 **reference runner**，跑完整 suite；
3. 用 `insta` 只做 Rust 内部快照，导出时转成规范 JSONL；
4. 属性测试（`proptest`）单独放，用来发现边界，不替代 conformance；
5. CI：Rust runner + 至少一个“假 runtime”验证 suite 自身；
6. 版本：`suite: 1`；用例变更走 review，不静默改断言。

参考：[insta](https://insta.rs/)、[proptest](https://proptest-rs.github.io/proptest/)。

---

## 5. 换语言怎么验证

### 5.1 最小路径

1. 新语言实现 harness（§3）；
2. 跑同一 `cases/`；
3. 比较规范化的 `result.json`；
4. 失败用例逐条修实现，不改用例（除非用例本身错）。

### 5.2 差分测试

- 同时跑 Rust reference 与新实现；
- 比较规范化 trace；
- 差异分类：实现 bug / 用例歧义 / 规范缺口；
- 差异进 issue，反哺用例与规格。

### 5.3 Wasm 场景

- provider 用 Wasm Component 时，harness 可以：
  - 把 fake provider 编译成 Wasm；
  - 或 host 侧注入 fake capability；
- 同一 suite 可跑 Wasmtime/WAMR/其它 host；
- WIT 负责类型，JSON 负责用例与断言。

---

## 6. 先例与取舍

| 方案 | 形态 | 能借鉴什么 | 不适合什么 |
|---|---|---|---|
| **JSON Schema Test Suite** | JSON 用例 + 每语言 runner | 数据驱动、每语言薄 runner | 只有输入/输出，没有操作序列 |
| **Test262**（ECMAScript） | 大量 JS 用例 + harness | 规模、元数据、负例 | 绑定 JS |
| **WebAssembly spec tests** | `.wast` + spec interpreter | 精确语义、官方 conformance | Wasm 专用语法 |
| **OCI runtime-tools** | Go 测试 + 规范 | 生命周期/状态断言 | 不是通用格式 |
| **gRPC interop** | 场景描述 + 每语言客户端 | 跨语言互操作 | 面向 RPC |
| **Cucumber/Gherkin** | 自然语言 feature + step defs | 人可读、业务沟通 | step 实现每语言重复、易漂移 |
| **TAP / JUnit XML** | 输出协议 | 报告/CI 集成 | 不是用例定义 |
| **WPT** | Web 平台测试 | 浏览器矩阵 | Web 专用 |

结论：

- **一致性用 JSON/YAML 数据 + harness**；
- **Gherkin 只做人类可读前端**，可编译成 JSON 用例，不要为每语言写 step defs；
- **TAP/JUnit 只做报告**，不是用例语言。

---

## 7. 对本产品的建议

### 7.1 建一套 `flow-conformance`

- 目录：`conformance/cases/`、`fixtures/`、`schema/`、`runner/`；
- v1 覆盖：
  - 边/join/when；分支/汇合；
  - region（map/loop）；递归（iterate/recurse）；
  - 失败/重试/超时/取消；
  - human pause/submit/timeout；
  - 事件流/快照/恢复；
  - 预算/限额；
  - bindings/fallback（P4）；
- 每条用例带 `id`、`title`、`since`、`tags`，便于筛选。

### 7.2 Rust 作为 reference

- Rust runner 是“规范的可执行版本”；
- 新语言实现 harness，跑同一 suite；
- CI 跑 Rust + 至少一个第二实现（可以是假实现/另一个 host）。

### 7.3 UI 与性能分开

- UI：Web 用 Playwright/DOM 快照；Native 用平台 UI 测试/截图；不进 conformance。
- 性能：共享场景描述（IR + 输入 + 规模），各语言用 Criterion/benchmark 跑；
  不比较绝对数值，比较同一实现前后回归。

### 7.4 版本与兼容

- `suite: 1`；新增用例不破坏旧实现；行为变更必须新增/修改用例并写 changelog；
- 实现声明支持的 suite 版本；CI 拒绝“静默跳过”。

---

## 8. AI 生成测试怎么沉淀成资产

### 8.1 问题

AI 写测试时通常直接产出**某门语言的测试代码**：

```rust
#[test]
fn test_if_else() { ... assert_eq!(internal_join(...), ...) }
```

这类测试绑定实现细节（私有函数、mock、内部结构），换语言就废；它不是资产，是消耗品。

### 8.2 资产的定义

> **测试资产 = 行为用例（数据） + 期望轨迹（规范化） + 规格条款链接；
> harness 是可替换的实现细节。**

- 用例：`given / steps / expect`；
- 期望：事件轨迹 + 终态 + 用量，断言**可观察行为**；
- 规格：`spec: flow-semantics#4.3`，说明这条用例在守护哪条规则；
- harness：每个语言一份，薄；换语言时重写 harness，不重写用例。

### 8.3 AI 工作流（写进 AGENTS/skill）

1. AI 实现行为时，先找到对应规格条款/需求 ID；
2. 产出 **case JSON**，而不是只写语言测试；
3. 用 reference runner 跑；`--record` 生成规范化 trace；
4. 人工/AI 复核 trace，确认断言的是行为而不是内部；
5. 提交 `case + fixtures + spec link`；
6. Rust 单测可以作为补充，但**不作为跨语言资产**；
7. CI 跑全套；定期用第二 harness 跑差分。

### 8.4 AI 写用例的硬规则

- **只断言可观察行为**：API 响应、run 事件、终态、用量；不断言私有函数/内部结构；
- **确定性**：注入 clock/ID/random，不用 `sleep`，不依赖真实时间；
- **一个用例一个行为**：正例 + 负例 + 边界；
- **provider 用 fixture**：fake capability，不 mock 内部模块；
- **规格链接**：`spec` 字段必填；没有规格就先补规格；
- **不许为了让新实现通过而改断言**：要么修实现，要么标记规格缺口；
- **不静默跳过**：不支持的能力显式 `unsupported`，CI 可见。

### 8.5 哪些 AI 测试不值得保留

| 类型 | 处理 |
|---|---|
| 私有函数单测 | 随实现重写；不进 conformance |
| 内部 mock 调用次数 | 价值低；改为断言 API/事件 |
| UI 像素/DOM 快照 | Web 用 Playwright；Native 用平台测试；单独层 |
| 性能绝对数值 | 只保留场景数据；各语言 benchmark |
| 依赖真实网络/时间 | 改为 fixture/逻辑时钟 |

### 8.6 工具化

- **record 模式**：runtime `--record` 输出规范化 trace，AI 起草用例；
- **case generator**：从 trace 生成 case 骨架，人补语义；
- **mutation testing**：变异 IR/provider，验证用例能抓到；
- **coverage matrix**：case → spec/feature/IR node，防漏测；
- **differential runner**：Rust reference vs 新 harness，比较 trace。

### 8.7 目录与元数据

```
conformance/
  cases/join/no_failure.json
  fixtures/ir/if-else.json
  fixtures/providers/fake-http.json
  schema/case.schema.json
  traces/join/no_failure.jsonl
  index.json            # id/title/tags/since/spec/owner
```

`index.json` 让 AI/人都能按 spec/feature 找用例，也方便迁移时划范围。

### 8.8 成本与收益（量级估算，不是承诺）

| 阶段 | 不用 conformance | 用 conformance | 差异 |
|---|---|---|---|
| 新功能开发 | 写实现 + 语言单测 | 写实现 + case + trace + spec link | 前期 **+10–25%** |
| 调试/返工 | 语义歧义靠猜 | case 先暴露歧义 | **-10–30%** |
| 重构/回归 | 靠语言测试，跨语言无效 | 同一套 case 守住行为 | 大重构少 1–3 天/次 |
| 第二语言移植 | 重写测试 + 对语义 | 只写 harness + 修实现 | 移植 **-25–40%** |
| 第三语言及以后 | 同上 | 边际成本更低 | **-35–50%** |
| AI 生成代码 | AI 改实现、测试漂移 | case 是稳定 oracle | 调试轮次 **-20–40%** |

结论：**前期会慢一点，净收益在“第二次改动/第二种语言”之后出现。**
如果只做一门语言、只做一次性原型，conformance 可能不划算；如果要做多语言、长期维护、
AI 参与开发，收益明显。

**关于 C**：conformance 省的是**测试与验证**，不是 C 的编码本身。C 没有 Rust 的
std/serde/所有权，内存/错误/字符串/JSON 都要手写，编码成本通常 **+30–60%**；
测试成本省 **25–40%**，两者相抵，**净移植速度大概持平到快 10–20%**，不会是 2×。
如果 C 只写热点/adapter（TUN、转发、驱动），Rust 保留 orchestration，收益更明显。

### 8.9 从现有 Rust 测试生成 conformance

**能转一部分，不是一键编译。** 最可靠的是 **record-first**，再加 AI/人工改写；
不要试图把每个 `#[test]` 机械导出。

#### 先分类

| Rust 测试类型 | 可转？ | 方式 |
|---|---|---|
| 行为/IR/API/事件测试 | **能** | 用 harness 跑，录 trace，生成 case |
| `insta` 快照 | 部分 | 快照转 canonical JSON；只保留行为字段 |
| `proptest` 属性 | 部分 | 保留不变式；把最小失败样例转 case |
| mock 内部模块 | 需改写 | 换成 provider fixture；断言 API/事件 |
| 私有函数/内部结构单测 | **不能** | 留在 Rust；换语言重写 |
| `trybuild`/compile-fail | **不能** | 语言/编译器特定 |
| 性能/内存基准 | **不能** | 单独 benchmark；只共享场景数据 |
| 依赖真实网络/时间 | 需改写 | 注入 clock/fixture |

#### 推荐流水线

```
1. 盘点：cargo nextest list / cargo test -- --list
2. 打标：conformance-eligible / rust-only / rewrite
3. 仪器化：测试通过 harness 驱动 runtime，recorder 捕获
   given（IR/input/bindings）、steps、events、result
4. 规范化：ID/时间戳/并发/数字/Unicode/错误文案
5. 产出：case.json + trace.jsonl + spec link
6. 用 reference runner 重新跑 case，确认与旧测试等价
7. 差分：旧 Rust 测试 vs 新 case，比较规范化 trace
8. 覆盖后再删旧测试；私有单测保留
```

#### 三种转换方式

**A. 从 runtime 录（推荐）**

在 Rust 测试里不再直接断言内部，而是通过 harness：

```rust
let mut case = ConformanceCase::new("join/no_failure/if-else")
    .ir("fixtures/ir/if-else.json")
    .bind("demo.yes@1", "fake:yes")
    .input(json!({"ok": true}))
    .clock("2026-01-01T00:00:00Z");

case.step(Step::StartRun);
case.expect_event("run.succeeded");
case.run_and_record(&mut runtime)?;   // 写 case.json + trace.jsonl
```

- recorder 记录真实事件，不需要手写期望；
- 适合已有集成测试：把 `assert` 换成 `expect_event/expect_run`。

**B. 宏/测试属性**

```rust
conformance_case! {
    id: "join/no_failure/if-else",
    spec: "flow-semantics#4.3",
    ir: "fixtures/ir/if-else.json",
    ...
}
```

宏在测试运行时导出 JSON；适合新测试，不适合大量旧测试改造。

**C. AI 改写**

- 让 AI 读旧测试 + 规格，产出 case JSON；
- 只允许断言可观察行为；内部 mock 换 fixture；
- 必须用 reference runner 跑通，人工复核；
- AI 容易“照抄实现”，要用 spec link 约束。

#### 现实预期

- **30–60%** 的行为测试可较顺地转成 case；
- 其余是内部/编译/性能测试，保留原语言或重写；
- 转换本身是一次**测试重构**，不是免费导出；
- 按域迁移（边/join、human、恢复），不要一次全转；
- 旧测试与新 case 并行一段时间，差分通过后再删。

---

## 9. 结论


- **没有通用测试语言**；有**通用测试数据 + harness 协议**。
- Rust 先写 reference runner；用例是 JSON/YAML；断言是规范化事件轨迹 + 终态。
- 换语言只实现 harness，不重写用例；差分测试帮你找规范缺口。
- Gherkin 可读但不适合做唯一 conformance；TAP/JUnit 只做报告。
- 先例：JSON Schema Test Suite、Test262、Wasm spec tests、OCI runtime-tools、gRPC interop。

一句话：**把测试写成数据，把实现写成 harness；语言就只是 harness 的实现细节。**
