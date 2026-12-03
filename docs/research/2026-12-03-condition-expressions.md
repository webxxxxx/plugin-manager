# 条件表达式与数据映射：CEL / JMESPath / JSON Logic / jq 的取舍，以及自研谓词树这条路

> 调研日期：2026-12-03（Asia/Shanghai）
> 问题：#489（地图 #484「编排 v1」）。流定义是 JSON，条件分支与循环需要一套「条件表达式」和「输入输出映射」的表达方式；仓内没有先例（GLOSSARY 只定义流/汇合/触发器，ADR 也没有表达式相关条目）。
> 关联约束：ADR-0014（v1 复合服务由 root 在 `services.d` 定义、加载期静态校验）；地图 #484 已把 core 能力面与预设通用能力划出范围（预设走插件），所以表达式属于 core 的 `orchestrate`，不是插件。

**取证方式**：一手来源 —— CEL 规范原文（cel-spec `doc/langdef.md`）、cel-rust 仓库 README 与 docs.rs API 文档、JMESPath 规范原文、jsonlogic.com 官方说明与操作页、jq 官方手册（`manual.yml`）、jaq 仓库 README 与语言文档、crates.io 注册表 API（版本/特性/依赖/许可证）、docs.rs。体积与部分语义用本机实测：Windows x86_64、Rust 1.99.1、直接复制本仓 `[profile.release]`（`opt-level="z"`、`lto="fat"`、`codegen-units=1`、`panic="abort"`、`strip="symbols"`），一个 crate 多个 bin，每个 bin 只链接自己用到的代码。
**标注约定**：**[规范]**＝规范/官方文档原文；**[源码]**＝实现源码；**[实测]**＝本机跑出来的字节数或返回值；**【推断】**＝基于前两者的判断，未压测；查不到的进「未确认项」。

---

## 结论

1. **四个候选都能做布尔条件，但只有 JSON Logic 的「表达式本身就是 JSON」**；CEL、JMESPath、jq 都是在流定义里再嵌一段字符串 DSL，需要第二个解析器，也逃不开 JSON 字符串转义。对本项目「流定义是 JSON、加载期静态校验」这条主线，这是结构性差异，不是口味问题。
2. **表达力排序：jq/jaq > CEL ≈ JSON Logic > JMESPath。** JMESPath 根本没有算术运算符，也没有 `if`/三元；它的比较、`&&`/`||`、过滤投影与内建函数只够做「查询 + 断言」，`age + 1 > limit` 这种条件写不出来 [规范]。JSON Logic 有算术、字符串、`map/filter/reduce/all/some/none`；CEL 另加类型系统、正则（RE2）、日期/时长、comprehension 宏；jq 是完整函数式语言（`def`、`reduce`、`foreach`、正则、日期、路径操作）。
3. **安全边界上，只有 CEL 把「无副作用 + 可终止 + 代价模型」写进了语言规范**：`side-effect-free`、`terminating`，并给出「只用默认代价函数时时间与空间受 `O(P*I)` 限制」的推导，明确「宏是唯一的指数级来源，实现可以限制宏的递归/链式嵌套」[规范]。cel-rust 0.16 进一步提供 comprehension 迭代预算（`RuntimeOptions::with_max_iterations`，默认关）与协作式中断/截止时间（`Context::set_interrupt` + `Deadline`）[源码][docs.rs]。
4. **但 CEL 的 Rust 实现没有 cel-cpp 那种逐操作 cost limit**：docs.rs 原文说 cel-cpp 的 `CostLimit`「charges every operation an evaluation performs, not only iterations, so its limits don't carry over」，cel-go 则「has no iteration budget」；cel-rust 只有迭代预算与中断 [docs.rs]。也就是说 CEL 能防「宏爆炸/死循环」，防不了「`x + x + ...` 把内存撑爆」——规范自己就指出拼接是唯一能显著增加空间复杂度的算子 [规范]。
5. **jq/jaq 是最强的数据映射工具，但也是唯一明确「不保证资源上限」的一档**：jq 语言图灵完备、可以产生无限流 [jaq 文档]；jq 手册自己把 I/O 内建（`input`/`inputs`/`$ENV`/`env`/`debug`/`stderr`/`input_filename`）单独标为「不是引用透明的」[规范]。jaq 把内核做成 `#![no_std]`、`#![forbid(unsafe_code)]`、无 I/O，并在 README 明说「does not take countermeasures against any kind of resource exhaustion」[源码]。放进常驻 daemon 必须由宿主兜底超时/内存。
6. **体积（实测，repo release profile，baseline＝只链接 `serde_json`，247,808 B）**：JSON Logic（`jsonlogic` 0.5.1）**+47 KiB**；JMESPath 0.5.0 **+81.5 KiB**；CEL 0.16.1（关 regex/chrono、开 `json`）**+706.5 KiB**；jaq（core+std+json，std 全特性）**+1.25 MiB**；datalogic-rs 5.9.0 **+1.26 MiB**。对「二进制体积敏感、且已经链接 serde_json」的 svcd，只有前两档可以直接考虑；CEL 是「重但可解释」的一档；jaq/datalogic 是量级不符。
7. **JSON 贴合度分两派**：CEL 原生数据模型是 protobuf，JSON 要开 `json` feature，数字分 `int`/`uint`/`double`，**缺失 map key 是运行时 `NoSuchKey` 错误**（实测），靠 `has()` 判存在；JMESPath / JSON Logic / jq 都是 JSON 原生，**缺失即 `null`**（实测 JSON Logic）。前者利于排错、不利于可选字段；后者方便、但会把拼写错误静默变成 `false`。
8. **许可证全部可用，但有一个陷阱**：CEL 规范 Apache-2.0、cel-rust MIT；JMESPath 规范 Apache-2.0、`jmespath` crate MIT；JSON Logic 参考实现 MIT、`jsonlogic` crate MIT、datalogic-rs Apache-2.0；jq 的 `COPYING` 是 MIT 文本、jaq MIT。**`evalexpr` 是 AGPL-3.0-only**，与本仓 Apache-2.0 不兼容，不能选 [crates.io]。
9. **推荐：v1 自研一个很小的 JSON 谓词/映射树（采用 JSON Logic 的「算子作 key、参数是 JSON」形状，但只开封闭算子集），放在 `orchestrate` feature 内，零新依赖，显式预算（节点数/深度/步数/字符串与集合上限）+ 确定性错误（JSON Pointer + expected/actual）。现在不引入 CEL/jq/jaq。** 升级路径写死：当条件真的需要正则/日期/复杂算术，或流定义开始来自不可信来源时，再评估 CEL（唯一有语言级代价模型的候选），并接受约 +0.7 MB 的体积。

---

## 证据

### A. 四个候选是什么

| 项 | CEL | JMESPath | JSON Logic | jq |
|---|---|---|---|---|
| 表达式形态 | 字符串 DSL，C 系语法 | 字符串 DSL，查询语言 | **JSON 值本身**（`{"op":[args]}`） | 字符串 DSL，过滤器语言 |
| 缘起 | Google，为 protobuf 数据设计的非图灵完备表达式语言 | AWS 的 JSON 查询语言 | 前端/后端共享规则的 JSON AST | 命令行 JSON 处理器 |
| Rust 实现 | `cel`（cel-rust）0.16.1，MIT；旧 `cel-interpreter` 0.10.0 仍在 | `jmespath` 0.5.0，MIT | `jsonlogic` 0.5.1，MIT（2020 后未更新）；`datalogic-rs` 5.9.0，Apache-2.0 | 本体 C；Rust 侧 `jq-rs` 0.4.1 走 `jq-sys` FFI 到 libjq；**jaq** 是 Rust 重写（MIT） |
| 求值方式 | 解析→AST→解释执行；类型检查按规范可选 [规范] | 编译成 AST，再对 `Variable` 求值 [源码] | 无编译步，直接递归走 JSON AST；datalogic 会编译成 opcode [源码] | jq 解析成字节码执行；jaq 编译成 filter IR 再跑 [源码] |
| 许可证 | 规范 Apache-2.0；实现 MIT | 规范 Apache-2.0；实现 MIT | 参考实现 MIT；`jsonlogic` MIT；datalogic Apache-2.0 | `COPYING` 为 MIT 文本；jaq MIT |

### B. 表达力（v1 需要：布尔、算术、字符串、集合、空值/类型强制、映射）

| 能力 | CEL | JMESPath | JSON Logic | jq/jaq |
|---|---|---|---|---|
| 布尔/比较 | `&&`/`||`/`!`、`==`/`!=`/`<`/`<=`/`>`/`>=`，`in` [规范] | `&&`/`||`/`!`、比较；`||`/`&&` 返回操作数而非布尔 [规范] | `if`、`!`、`!!`、`==`/`===`、`!=`/`!==`、`>`/`>=`/`<`/`<=`、`and`/`or` [规范] | 全套，含 `if/then/elif/else`、`//` 默认值 |
| 算术 | `+ - * / %`，int/uint/double [规范] | **无算术运算符**（只有 `abs`/`ceil`/`floor`/`sum`/`avg` 等函数） [规范] | `+ - * / %`、`max`/`min`、区间比较（`<:[a,b,c]`） [规范] | 全套，含浮点/大数/`pow`/`sqrt` 等 |
| 字符串 | `contains`/`startsWith`/`endsWith`/`matches`（RE2）/`size`，无隐式拼接 [规范] | `contains`/`starts-with`/`ends-with`/`join`/`length`/`to-string`/`reverse` [规范] | `in`（子串）、`cat`、`substr`；**无正则、无 startsWith/endsWith** [规范] | 全套，含正则 `test/match/capture/scan/sub/gsub`、`@base64` 等 |
| 集合 | 列表/映射字面量、索引、`size`、`in`；宏 `all/exists/exists_one/map/filter` [规范] | 投影、过滤 `[?expr]`、多选列表/哈希、`map`/`sort_by`/`merge`/`keys`/`values` [规范] | `map/filter/reduce/all/some/none/merge/in` [规范] | 全套，含 `reduce`/`foreach`/`paths`/`getpath`/`to_entries` |
| 空值与类型强制 | 强类型、动态检查；**缺失 key 报错**，`has()` 判存在；数字跨类型相等（`1 == 1.0` true）；`"1" + 1` 报错 [实测] | 假值＝`false`/`null`/`""`/`[]`/`{}`；缺失字段→`null`；函数参数类型不符报 `invalid-type` [规范] | 缺失 var→`null`；`==` 做 JS 式强制、`===` 严格；空数组为假、"0" 为真 [规范]；`null >= 18` 得 false [实测] | 缺失→`null`；`==`/`<` 有明确类型序；`//` 提供默认值 |
| 自定义函数/扩展 | 宿主注册函数（cel-rust `add_function`） [源码] | 可实现自定义函数（实现层） | 可加 operator（参考实现） [规范] | `def` 定义函数；内置极多 |
| 输入输出映射 | 可构造 list/map；无对象模板语法 | 多选哈希可构造对象，但**不能做算术变换** | `cat`/`merge`/`map`/`reduce` 可组合出映射，但写起来啰嗦 | 任意 JSON 变换，最顺手 |
| 图灵完备/循环 | 否；只有 comprehension 宏，规范保证可终止 [规范] | 否；无循环 | 否；`map/filter/reduce` 只遍历输入数组 [规范] | **是**；`def f: f;`、`repeat`、`while`、`recurse` 都能写出不终止的程序 [jaq 文档] |

补充：CEL 的宏是 `has / all / exists / exists_one / map / filter`，标准环境另含 `size`、字符串函数、RE2 正则、timestamp/duration [规范]。JSON Logic 的算子表见 jsonlogic.com/operations，含 `missing`/`missing_some`/`log` [规范]。JMESPath 内建函数全集为 `abs avg contains ceil ends-with floor join keys length map max max-by merge min min-by reverse sort sort-by starts-with sum to-array to-string to-number type values` [规范]。

### C. 依赖、体积、MSRV（crates.io 元数据 + 本机实测）

crates.io 元数据（本次查询时点）：

| crate | 版本 | 许可证 | edition/MSRV | crate 包大小 | 近期下载 | 正常依赖（去重计数，含自身） |
|---|---|---|---|---|---|---|
| `cel` | 0.16.1（2026-11-24） | MIT | 2021 / 1.86.0 | 300,109 B | 6,057,018 | 34 |
| `jmespath` | 0.5.0（2026-01-19） | MIT | 2024 / — | 50,274 B | 990,148 | 12 |
| `jsonlogic` | 0.5.1（2020-03-05） | MIT | 2018 / — | 26,388 B | 5,154 | 6 |
| `datalogic-rs` | 5.9.0（2026-10-22） | Apache-2.0 | 2024 / 1.98 | 569,116 B | 149,143 | 18 |
| `jaq-core` | 3.1.2（2026-10-21） | MIT | 2021 / 1.69 | 63,549 B | 1,672,348 | 4 |
| `jaq-std` | 3.0.4（2026-10-21） | MIT | 2021 / 1.70 | 25,874 B | 1,692,195 | 19 |
| `jaq-json` | 2.0.3（2026-08-28） | MIT | 2021 / 1.70 | 28,772 B | 1,470,451 | 32 |
| `evalexpr` | 14.0.0（2026-11-21） | **AGPL-3.0-only** | 2024 / 1.85.1 | 79,185 B | 2,263,679 | 0 |

- `cel` 的正常依赖是 `antlr4rust`、`lazy_static`、`nom`、`pastey`、`serde`、`thiserror`；`json`（serde_json 绑定）、`regex`、`chrono` 都是可选特性，**默认不含 `json`** [crates.io]。`antlr4rust` 是 CEL 解析器的来源，也是体积大头之一。
- `jsonlogic` 只有 `serde_json` 一个依赖，包 26 KB，这正是「表达式即 JSON」的红利；代价是 2020 年后没再发布 [crates.io]。
- `datalogic-rs` 的 MSRV 是 **1.98**（比本仓 CI 固定的 1.99.1 只低一点），并有 `budget`/`tracing`/`tensor` 等特性开关 [crates.io]；README 明确「No `eval()`，无 I/O，核心 `#![forbid(unsafe_code)]`」，并提供 `ops_budget` 与 `evaluate_metered_report` [源码]。它其实是「JSON Logic 语义的 Rust 重实现」，不是另一个语言。
- jaq 拆成三层：`jaq-core` 是 `#![no_std]` + `#![forbid(unsafe_code)]` 的解析/编译/执行内核，只有 3 个正常依赖；`jaq-std` 提供 jq 标准库；`jaq-json` 提供 JSON 值类型 [源码]。

**体积实测**（同一 crate 六个 bin；baseline 只解析并访问一个 JSON 对象）：

| 方案 | 总大小 (B) | 相对 baseline | 说明 |
|---|---|---|---|
| baseline（`serde_json`） | 247,808 | — | 已有依赖的参照 |
| JSON Logic `jsonlogic` 0.5.1 | 295,936 | **+48,128（+47.0 KiB）** | 无额外解析器 |
| JMESPath `jmespath` 0.5.0 | 331,264 | **+83,456（+81.5 KiB）** | 含 serde_json 互操作 |
| CEL `cel` 0.16.1 | 971,264 | **+723,456（+706.5 KiB）** | `default-features=false` + `json`；开 regex/chrono 会更大 【推断】 |
| jaq（core+std+json，std 全特性） | 1,561,600 | **+1,313,792（+1.25 MiB）** | 含 regex/jiff/base64 等标准库 |
| datalogic-rs 5.9.0 | 1,565,184 | **+1,317,376（+1.26 MiB）** | `serde_json` 特性；README 主打纳秒级，代价是大小 |

实测说明：Windows PE、x86_64；数值是「最小可用程序」的整文件大小，已 `strip`，不要当成 crate 的纯增量；换 musl/Linux 可能有差异 【推断】。但同一 profile、同一 harness 下的**相对量级**可直接用于选型。

jaq 的裁剪坑（实测两次）：`jaq-std` 的 `defs.jq` 会引用各 feature 提供的原生函数（`matches`/`todateiso8601`/`encode_base64`/`pow`…），`jaq-json` 的 `defs.jq` 又依赖 `jaq-std` 定义的 `isnumber`/`isboolean`/`max`。所以「只开一部分 feature、自己拼 `defs()`+`funs()`」会在加载期编译失败；要么全开标准库（≈+1.25 MiB），要么自己维护一份裁剪版 `defs.jq`。这对「二进制敏感」是实打实的集成成本。

### D. 安全边界：副作用、终止性、预算

| 维度 | CEL | JMESPath | JSON Logic | jq | jaq |
|---|---|---|---|---|---|
| 无副作用 | **规范级承诺**：「a CEL program only computes an output from its inputs」「functions have no observable side effects」 [规范] | 是；只读输入、无 I/O | 官方称「rules only have read access to data you provide」「no side effects」 [规范]；但 `log` 算子会写 console [规范] | **否**：`input`/`inputs` 读输入流，`$ENV`/`env` 读环境，`debug`/`stderr` 写 stderr，`halt` 退出 [规范] | 内核无 I/O；README 称「does not allow input data and jq filters to initiate I/O operations（除 filter 执行前读文件）」 [源码] |
| 终止性 | **规范级承诺**：不可循环；宏可能指数级，实现可设限 [规范] | 无循环，随表达式深度终止 | 无循环；`map/filter/reduce` 随输入数组长度终止 | **图灵完备**，可写不终止程序、可产生无限流 [jaq 文档] | 同 jq |
| 预算/深度上限 | 规范给 `O(P*I)` 代价模型；cel-rust 有 comprehension 迭代预算 + deadline 中断；**无逐操作 cost limit** [docs.rs] | 规范与 crate 都没有；只能宿主兜底 | 参考实现无；`jsonlogic` crate 无；datalogic 有 `ops_budget` [源码]；若规则经 serde_json 默认解析，结构深度受 128 层上限约束 [源码] | 无 | README 明说**不做任何资源耗尽防护**（可能无限时间/内存/栈） [源码] |
| 错误可判定 | 结构化错误：`NoSuchKey`、`UnsupportedBinaryOperator` 等 [实测]；有类型检查（可选） | `invalid-type`/`unknown-function`/解析错误；规范要求函数做类型检查 [规范] | **弱**：缺失→null、`==` 强制转换，拼错字段静默为假 [实测]；算子非法时才有错误 | 错误是值：`try/catch`、`error`、`?`/`//` 可吞掉；报错带程序位置 | 同 jq |

要点：**没有一家能同时给「语言级终止保证 + 完整代价上限」**。CEL 最接近，但 cel-rust 只有迭代预算；jaq 的 `no_std`/无 I/O 很干净，却明确不防资源耗尽；JSON Logic 语义最贴 JSON，却把「错误」设计成了「null 传播」。对常驻 daemon，任何外部引擎都必须叠一层宿主预算（步数/超时/内存），这层预算本身就是我们要写的东西——那不如一开始就把它写进自己的求值器。

### E. 与 JSON 的贴合度、缺失值与类型强制（含实测）

| 场景 | CEL 0.16.1（`json` feature） | JSON Logic 0.5.1 | JMESPath 0.5.0 |
|---|---|---|---|
| 缺失字段 `payload.missing` | `Err(NoSuchKey("missing"))` [实测] | `null` [实测] | `null` [规范] |
| 判存在 | `has(data.missing)` → `false` [实测] | `{"missing":["missing"]}` 返回缺失键数组 [规范] | 与 `null` 比较，但 `null == null` 需注意 |
| 数字 | 分 `int`/`uint`/`double`，跨类型数值相等 `1 == 1.0` 为 true [实测][规范] | JSON number 统一按 double/数值处理，`==` 会强制（`1 == "1"` 为 true） [规范] | 只有 number 一种，整数/浮点不区分 [规范] |
| 隐式类型转换 | 无：`"1" + 1` 报 `UnsupportedBinaryOperator` [实测] | 有：`+`/`==` 会转（JS 式） [规范] | 有显式 `to-number`/`to-string`，函数参数类型不符报错 [规范] |
| 布尔真值 | 严格 bool，条件必须是 bool（或动态值） | 自有 truthy 规范：`[]` 假、`"0"` 真 [规范] | 假值＝`false/null/""/[]/{}` [规范] |
| 构造输出 | list/map 字面量；无「对象模板」 | 算子组合可构造，但表达映射笨重 | 多选哈希/列表可构造，不能算术 |
| 表达式里的转义 | 字符串里再写 CEL，JSON 里要转义引号 | **无需转义**（表达式就是 JSON） | 同 CEL |

CEL 规范专门解释了为什么它对 JSON 友好：运行时用 heterogeneous numeric equality，把 JSON 里可能以 double 或 int 出现的数字放在同一条数轴上比较 [规范]。但**缺失 key 报错**意味着「可选字段」必须显式 `has()`/默认值，写条件会变长；JSON Logic 的 null 传播写起来短，却会把 `status == "activ"` 这类拼写错误静默成 false。

### F. 错误可读性

- **CEL**：错误是结构化 enum，能区分「键不存在」「算子不支持该类型」；实测 `NoSuchKey("missing")`、`UnsupportedBinaryOperator("add", String("1"), Int(1))`。cel-rust 的解析错误带源码位置（`ParseErrors`）[源码]。缺点：表达式是字符串，流定义里报错定位要靠额外的行/列映射。
- **JMESPath**：解析错误带位置；运行时错误类别明确（`invalid-type` 等），但**规范要求函数自己类型检查**，错误信息取决于实现 [规范]。
- **JSON Logic**：几乎没有「错误」这个概念——缺失就是 null，类型不对就强制转换。对调试是灾难：一个拼错的字段名让整条分支永远走 else。Rust `jsonlogic` crate 的 `apply` 返回 `Result`，但错误面很窄。
- **jq/jaq**：报错质量最好（带程序位置与值），但 `try`/`?`/`//` 可以把错误吞掉；jaq 的 README 把「不 panic」列为安全承诺 [源码]。

### G. 落在 svcd 上的取舍

约束按重要性排列：

1. **流定义是 JSON，加载期静态校验（ADR-0014）**。表达式若是字符串，加载期要做「JSON 解析 + 表达式解析 + 可能还要类型检查」三段；若是 JSON AST，serde 解析完就能做算子/参数/字段的静态校验，错误可用 JSON Pointer 指到具体位置。
2. **二进制体积敏感**。svcd 已经链接 `serde_json`；`orchestrate` 又是可关的 feature（#494）。在这条约束下，+47 KiB 和 +1.25 MiB 不是同一个量级的决定。
3. **无异步运行时**。四个候选都不需要 async：cel-rust 用 `std` + `Arc`，jmespath/`jsonlogic` 纯同步，jaq-core 甚至 `no_std`。这条不构成区分度。
4. **常驻进程的安全边界**。表达式可能被控制台/插件作者写错，循环里会被反复求值；必须有硬预算，不能靠「作者不会写错」。
5. **可诊断**。条件写错要能在 run 记录里说清「哪个字段、期望什么、实际什么」，而不是静默 false。
6. **映射**。step 之间要传数据（输入映射、输出映射）。jq 最强，JMESPath 次之（只能查询/重组），JSON Logic 能算但啰嗦，CEL 能构造但同样啰嗦。

由此得到的候选结论：

| 候选 | 适配度 | 主要理由 |
|---|---|---|
| 自研 JSON 谓词/映射树 | **最高** | 零新依赖（`serde_json` 已有）；加载期可完整校验；预算与错误模型自己定；表达式即 JSON 与流定义同构；代价是要自己维护语义与测试 |
| JSON Logic（`jsonlogic` crate） | 高（但别直接依赖） | 体积最小、语义即 JSON；但 crate 2020 年后未更新、5K 近期下载、JS 式强制转换、无预算、`log` 有副作用。适合当**语义参考**，不适合当长期依赖 |
| CEL（cel-rust） | 中 | 唯一有语言级安全模型的候选，迭代预算+中断可用；但 +0.7 MB、JSON 是二等公民（protobuf 模型、缺失 key 报错）、字符串 DSL、仍无内存/逐操作上限 |
| JMESPath | 低 | 体积小、JSON 原生，但**没有算术运算符和 if**，撑不起「条件 + 循环里的计数/比较」；只适合做数据提取 |
| jq/jaq | 低（v1） | 表达力/映射最强，但图灵完备、无预算、jaq 明说不防资源耗尽；全标准库 +1.25 MiB；jq 本体是 C，Rust 集成要么 FFI libjq 要么换 jaq |
| datalogic-rs | 低 | 工程化最好（预算、无 unsafe、多语言绑定），但 +1.26 MiB、MSRV 1.98，对「默认启用的 `orchestrate`」太重 |
| evalexpr / Rhai / Rune | 排除 | evalexpr AGPL 不兼容；Rhai/Rune 是嵌入式脚本语言（图灵完备、体积更大），解决的不是「一个条件」的问题 |

---

## 推荐：自研 JSON 谓词/映射树（v1）

### 形状

刻意采用 JSON Logic 的「算子作 key、参数是 JSON」形状（不是照抄全部算子），这样语义有公开参照、以后想换成 `datalogic-rs` 或翻译成 CEL 都有路：

```json
{
  "and": [
    {"ge": [{"var": "trigger.params.age"}, {"lit": 18}]},
    {"eq": [{"var": "trigger.params.status"}, {"lit": "active"}]},
    {"in": [{"var": "trigger.params.region"}, {"lit": ["cn", "sg"]}]}
  ]
}
```

- 操作数只有三种：`{"lit": <任意 JSON>}`、`{"var": "<点分路径或 JSON Pointer>"}`、`{"step": "<step id>", "path": "<...>"}`（读前序 step 的输出）。
- v1 封闭算子集：`eq, ne, lt, le, gt, ge, in, contains, starts_with, ends_with, exists, and, or, not`；算术只保留 `add/sub/mul/div/mod` 且要求两侧都是 number（不做 JS 式强制）；**不做正则、日期、`reduce`**（循环在流层做，不在表达式层）。
- 映射用另一棵同构的树：对象/数组模板 + 叶子 `{"var": ...}`，不把「求值」和「构造」混在一个 DSL 里。

### 为什么这条路成立

1. **零新依赖**：求值器直接走 `&serde_json::Value`，比较用借用，只有映射结果分配。对 `orchestrate` feature 的体积增量可以控制在几 KiB。
2. **加载期校验**：算子集封闭 ⇒ 未知算子、参数个数、`lit` 类型、`var` 路径前缀都能在 `services.d` 解析后立刻检查，符合 ADR-0014 的「加载期静态校验」；错误可直接给 JSON Pointer（例如 `/steps/2/when/and/1/ge/0/var`）。CEL/JMESPath/jq 的字符串 DSL 做不到同样精度的静态校验（除非再写一层类型检查）。
3. **预算内建**：求值器带 `Budget { nodes, depth, steps, string_bytes, array_scan }`，每次递归/每个元素扣减，超限返回 `BudgetExceeded` 而不是把 daemon 拖死。JSON Logic/`jsonlogic`/jaq 都没有这层；CEL 只有迭代预算。
4. **错误可诊断**：`TypeMismatch { path, expected, actual }`、`UnknownField { path }`、`BudgetExceeded { kind, limit }` 直接进 run 记录；不会出现 JSON Logic 的「拼错→null→false」。
5. **语义可测试**：JSON Logic 的算子表与 truthy 规则是公开、可逐条对照的，写兼容子集 + 表驱动测试即可；不兼容处（严格类型）显式写进规范。

### 代价与边界

- 语义由我们拥有：需要一份小规范（算子表、类型规则、预算、错误码）+ 表驱动测试；以后加算子要过评审，不能像 jq 那样「什么都能写」。
- 不支持正则/日期：v1 的条件确实不需要；真需要时，先看能不能用插件能力做（地图已把预设能力划给插件），而不是往表达式里塞。
- 映射模板比 jq 啰嗦：这是为可静态校验和可预算付的价。

### 什么时候改选 CEL

满足任一条再重新评估（并接受约 +0.7 MB）：

- 条件需要正则、日期/时长、或大量算术函数；
- 流定义开始由不可信来源提供（插件/商店），需要语言级「无副作用 + 可终止」承诺，而不只是宿主预算；
- 需要在控制台做表达式编辑/补全/类型提示（CEL 有类型系统和现成生态）；
- 团队更愿意买一个规范实现而不是长期维护自己的语义。

反过来，若只是「条件里想写 `contains`/`in`/比较」，自研树足够；不要为了「以后可能」现在引入 CEL，那会让 `orchestrate` 默认构建多背 0.7 MB。

### 落地位置（只给方向，不写实现）

- `src/orchestrate/model/expr.rs`：AST 类型 + 求值（纯函数，`model → check → ops` 分层里属于 model 的纯数据/纯函数）。
- `src/orchestrate/check/expr.rs`：加载期校验与预算上限常量。
- 全部放在 `orchestrate` feature 下；lean/embedded 构建不解析、不链接求值器。构建矩阵归 #494。

---

## 未确认项

- cel-rust 是否完整实现 CEL 的可选类型检查器、optional 选择（`?.`）等较新语法；本次只验证了 `Env::stdlib()` + `add_variable(serde_json::Value)` 的主路径。
- cel-rust 的解析/执行错误是否都带源码 span（只看到 `ParseErrors` 类型，未逐类核对）。
- 各引擎在极端输入（十万元素数组、超深嵌套）下的实际耗时与峰值内存未压测。
- Linux/musl 目标下的体积未测（Windows PE 实测）；`cross` 目标可能不同 【推断】。
- jq 手册里没有 `--sandbox` 之类的选项（grep 无结果），但未进一步核对 jq 1.8 是否在别处提供沙箱模式；按「无沙箱」处理。
- `datalogic-rs` 的 `ops_budget` 默认值、计量单位与超限行为未读源码（README 只给了名字）。
- JSON Logic 的 `log` 在 Rust 参考实现里的输出通道未实测（本次没调用）。
- 没有实测 CEL 开 `regex`/`chrono` 默认特性后的体积；表中的 +706 KiB 是关掉它们的数字，默认特性只会更大。

## 来源

**规范/官方文档**

- CEL 语言定义（无副作用、可终止、代价模型、宏、标准环境、RE2、JSON 数字相等性）：https://github.com/cel-expr/cel-spec/blob/master/doc/langdef.md
- CEL 简介（protobuf/JSON Struct 关系）：https://github.com/cel-expr/cel-spec/blob/master/doc/intro.md
- cel-rust 仓库（求值、迭代预算、Deadline/Interrupt、自定义函数、conformance）：https://github.com/cel-rust/cel-rust
- cel-rust `RuntimeOptions`（`with_max_iterations`、与 cel-go/cel-cpp 的差异）：https://docs.rs/cel/latest/cel/runtime/struct.RuntimeOptions.html
- JMESPath 规范（语法、假值、函数、类型检查）：https://jmespath.org/specification.html
- JMESPath Rust 实现：https://github.com/jmespath/jmespath.rs ・ https://crates.io/crates/jmespath
- jsonlogic.com（「表达式即 JSON」、无副作用声明、truthy 规则、`log`）：https://jsonlogic.com/ ・ https://jsonlogic.com/operations.html
- JSON Logic 参考实现（MIT）：https://github.com/jwadhams/json-logic-js
- jq 手册（`input`/`$ENV`/`debug`/`stderr`、`reduce`/`foreach`、`def`、I/O 非引用透明）：https://jqlang.github.io/jq/manual/
- jq 许可证文本：https://github.com/jqlang/jq/blob/master/COPYING
- jaq README（无 I/O、不做资源耗尽防护、审计、体积/性能）：https://github.com/01mf02/jaq
- jaq 语言文档（「jq 语言图灵完备」「可产生无限流」）：https://github.com/01mf02/jaq/blob/main/docs/corelang.dj
- jaq-core 文档（`no_std`、`forbid(unsafe_code)`、嵌入示例）：https://docs.rs/jaq-core

**注册表/实现细节**

- crates.io API（版本、许可证、MSRV、特性、依赖、下载量、包大小）：`https://crates.io/api/v1/crates/{crate}` 与 `.../{crate}/{version}`；涉及 `cel`、`jmespath`、`jsonlogic`、`datalogic-rs`、`jaq-core`、`jaq-std`、`jaq-json`、`evalexpr`、`jsonata-core`、`rhai`、`rune`、`jq-rs`。
- datalogic-rs（Apache-2.0、`ops_budget`、无 I/O、`forbid(unsafe_code)`、MSRV 1.98）：https://github.com/GoPlasmatic/datalogic-rs ・ https://crates.io/crates/datalogic-rs
- `jsonlogic` crate（MIT、仅依赖 serde_json、2020 年后未更新）：https://crates.io/crates/jsonlogic
- serde_json 默认 128 层递归上限（`remaining_depth: 128`）：https://github.com/serde-rs/json/blob/master/src/de.rs

**仓内**

- ADR-0014（v1 复合服务边界、加载期静态校验）：`docs/adr/0014-composite-service-v1-boundary.md`
- `docs/architecture.md`（`orchestrate/` 目录与 `model → check → ops` 分层、`orchestrate` feature）

**实测脚本**（未入库，只在临时目录）：Windows x86_64、Rust 1.99.1、repo release profile；六个 bin 分别链接 `serde_json`、`jsonlogic 0.5.1`、`jmespath 0.5.0`、`cel 0.16.1`（`default-features=false, features=["json"]`）、`jaq-core 3.1 + jaq-std 3.0（default features）+ jaq-json 2.0`、`datalogic-rs 5.9（features=["serde_json"]）`；每个 bin 求值同一个 `age >= 18 && status == "active"` 条件并打印结果。
