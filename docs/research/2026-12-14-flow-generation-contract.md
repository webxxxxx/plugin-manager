# flow 生成契约与修复环：LLM→`flow/2.0` 的一手来源调研

> 调研日期：2026-12-14（Asia/Shanghai）。外部来源访问日期同日。
>
> 服务对象：[#929 flow 生成的契约与修复环](https://github.com/webxxxxx/plugin-manager/issues/929)（父地图 #927）。
> 本文只定「生成契约」的取舍与边界，**不写实现方案**，也不改代码。
>
> 方法：官方文档、论文原文、规范原文优先；能取到原文的标 URL，凡推断标「推断」，
> 凡没取到原文的标「未确认」。营销文、博客转述不作为结论依据。

**既有笔记的覆盖边界（一句话）**：[`2026-12-07-flow-ir-and-runtime.md`](../specs/2026-12-07-flow-ir-and-runtime.md)、
[`2026-12-07-ir-to-app-compiler-runtime.md`](2026-12-07-ir-to-app-compiler-runtime.md)、
[`2026-12-07-ai-code-accuracy-and-drift.md`](2026-12-07-ai-code-accuracy-and-drift.md)、
[`docs/flow-semantics.md`](../flow-semantics.md)、[`docs/flow-expressions.md`](../flow-expressions.md)
只定义了**目标 IR 的形状、编译期检查、封闭表达式算子，以及「AI 写代码」的泛化准确率与
漂移治理**，没有回答「LLM 用什么契约产出这份 IR、校验错误怎么回灌、生成物怎么可重放」——
那正是本文要补的缺口。

---

## 0. 结论

1. **结构化输出是地板，不是天花板。** OpenAI 官方文档原话：Structured Outputs 只把
   **「已完成且非拒绝」** 的模型输出约束到你给的 JSON Schema；应用仍然要处理 refusal、
   截断/未完成、API 错误，并自行校验 **schema 表达不了的业务规则**。schema 合规 ≠ 语义正确。
2. **约束越紧，推理越差。** 格式限制会显著削弱推理能力，且**约束越严格退化越大**
   （EMNLP 2024 industry track）；grammar-constrained decoding 会把采样拉离模型自身分布，
   产出低质量结果（NeurIPS 2024）。因此「让模型一次吐出完整 `flow/2.0`」是**最贵**的一条路：
   它同时最大化了语法约束面积和语义自由度过剩。
3. **两级生成（高层计划 → 确定性编译）在证据上更站得住。** 直接证据有三条：
   grammar prompting（模型先预测受限文法再按文法生成，PDDL/SMILES/语义解析均受益）、
   LLMCompiler（planner 产出函数调用 DAG，再交给 executor，对比 ReAct 准确率最高 +9%、
   延迟最多 3.7×、成本最多 6.7×）、PDDL 侧「校验器在环」已是成熟形态（ICAPS 综述把
   LLM↔符号工具的集成分成 No Integration / Validator / Planner 三型）。**推断**：把生成目标
   缩小到「步骤/依赖/工具名/映射意图」这一层，schema 面积和错误耦合度都下降，编译期错误
   变成可枚举、可定位的列表。
4. **修复环收益有界，且必须由校验器供反馈。** Self-Debugging：无单测时 +2~3%，
   有单测时最多 +12%，最难题 +9%，能追平 10× 采样的基线；Self-Repair（ICLR 2024）在把
   修复成本计入后**收益常常不大、子集间波动大、有时根本没有**，瓶颈被归因于「模型对自己代码
   给反馈的能力」，换更强模型给反馈才有大幅提升，且仍远落后于人类调试。**无外部反馈的自我纠错
   会让表现变差**（ICLR 2024）。所以：反馈来自 `flow.def.validate`/编译器，不来自模型自查；
   轮数封顶，无进展即停。
5. **错误反馈要带路径和类型。** JSON Schema 2020-12 的输出单元已标准化
   `instanceLocation`（文档内路径）+ `keywordLocation`（哪条约束）+ `error` + 嵌套 `errors`
   四档格式（flag/basic/detailed/verbose）。本仓库的 issues 已经是 `code @path` 形态，
   与规范同构，可以直接当反馈协议。**推断**：再附上「该位置的有效取值/最近合法值」，
   比只给错误文本收敛更快。
6. **可重放不能靠采样参数。** `seed` 官方定义就是 *best effort*、不保证确定性，要配合
   `system_fingerprint` 监测后端变更；Azure 文档进一步说明**seed 与 fingerprint 都相同仍可能
   有波动，`max_tokens` 越大越不确定**；Thinking Machines 的实验指出 temperature=0 仍不确定的
   根因是 batch 非不变的 kernel。所以可重放 = **保存输入快照 + 生成物 + hash**，而不是
   「同一个 prompt 再跑一次应该一样」。
7. **能力名幻觉只能被「封闭世界 + 引用检查」压制，不能靠提示词消灭。** Gorilla 把幻觉定义为
   「调用了一个不属于任何已知 API 的调用」并单独统计 hallucination 与 error；封闭 enum 能消灭
   「名字不存在」，但会诱导模型在合法值里**猜一个错的**（约束解码只保证形状）。因此还需要
   「无法表达」出口和「按证据给建议」的最近邻提示，而不是裸给 top-1。

---

## 1. 结构化/受限输出：可靠性边界在哪

### 1.1 OpenAI 官方口径

[Structured Outputs 文档](https://developers.openai.com/api/docs/guides/structured-outputs)：

- Structured Outputs「约束**已完成、非拒绝**的模型输出符合你提供的 JSON Schema」；
  **应用仍需处理 refusal、未完成响应与 API 错误，并校验 schema 未表达的业务规则**。
- 拒绝（refusal）**不保证遵循你给的 schema**，响应里另有 `refusal` 字段，需要程序化处理。
- 支持的是 **JSON Schema 的一个子集**：所有字段必须列入 `required`；每个 object 必须
  `additionalProperties: false`；可选参数用「与 null 的联合类型」模拟。
- 与 **JSON mode** 不同：JSON mode 只保证是合法 JSON，不保证符合某个 schema。

据此划出可靠性边界：

| 层 | 谁保证 | 备注 |
|---|---|---|
| 合法 JSON | 解码器/JSON mode | 不够 |
| 符合 schema 的形状 | Structured Outputs / 约束解码 | refusal、截断除外 |
| 业务规则（跨字段、引用完整性、类型相容、算子可求值） | **应用层** | 官方明确不保证 |

### 1.2 约束解码的代价（一手论文）

- **Tam et al., EMNLP 2024 Industry Track**（[arXiv:2408.02442](https://arxiv.org/abs/2408.02442)）：
  在多种常见任务上对比「受限格式」与「自由生成」，观察到**推理能力显著下降**，并明确
  **格式约束越严格，推理任务的退化越大**。这是「不要把整个 `flow/2.0` 当唯一输出」的直接依据：
  flow 的嵌套对象/封闭算子集越大，约束面积越大。
- **Grammar-Aligned Decoding, NeurIPS 2024**（[论文页](https://papers.neurips.cc/paper_files/paper/2024/hash/2bdc2267c3d7d01523e2e17ac0a754f3-Abstract-Conference.html)）：
  grammar-constrained decoding 会**把采样分布从模型自身分布上扭开**，从而产出低质量结果；
  提出 ASAp 近似对齐。含义：**「能解析通过」不等于「模型本来想说的」**——校验通过率会高估质量。
- **JSONSchemaBench, ICML 2025**（[arXiv:2501.10868](https://arxiv.org/abs/2501.10868)）：
  用 10K 真实 JSON Schema 评 6 个主流约束解码框架，从**效率、覆盖的约束类型、生成质量**三个维度
  拉开差距。含义：不同后端/框架对 schema 特性的支持面并不一致，**同一份 schema 在不同实现上
  的保证强度不同**；把 schema 当契约时要把「哪些关键字被真正强制」当成可测项。

**结论**：约束解码值得用，但只能用在**小、封闭、结构简单**的那一层；一旦需要语义正确性，
必须由确定性校验器兜底。

---

## 2. LLM 生成程序/IR：直接吐低层 IR，还是先吐高层 plan

### 2.1 支持「先出结构、再出细节」的一手证据

- **Grammar Prompting**（[arXiv:2305.19234](https://arxiv.org/abs/2305.19234)）：
  把 DSL 的 BNF 文法当上下文，并在推理时**先让模型预测一份「刚好够用」的子文法，再按该文法
  生成输出**；在语义解析（SMCalFlow/Overnight/GeoQuery）、PDDL 规划、SMILES 上都有效。
  对本票的含义：**上下文里给「最小可用文法/模板」比给全量 schema 更有效**；
  给了全量文法反而增加约束面积。
- **LLMCompiler**（[arXiv:2312.04511](https://arxiv.org/abs/2312.04511)）：
  把「规划」与「执行」拆成 planner（产出函数调用 DAG）→ Task Fetching Unit → Executor，
  对比 ReAct 最高 +9% 准确率、3.7× 延迟、6.7× 成本。对本票的含义：**「步骤/DAG」是模型
  表达得最好的粒度**，比让它直接写低层执行细节更稳，也天然留下可检查的中间物。
- **LLM + PDDL 的 ICAPS 综述**（[AAAI/ICAPS](https://ojs.aaai.org/index.php/ICAPS/article/download/36140/38294/40213)）：
  把 LLM 与符号规划器的集成分为 **No Integration / Validator / Planner** 三型，其中用
  VAL 之类的校验器在环是常见形态。对本票的含义：**「校验器在环」是已被系统化过的工程形态**，
  不是我们独有的做法。

### 2.2 两条路的取舍（推断，标注理由）

| 维度 | 直接吐 `flow/2.0` | 先吐高层计划再编译 |
|---|---|---|
| 生成 token 量与嵌套深度 | 大（graph/nodes/edges/映射/表达式） | 小（步骤、依赖、capability、意图） |
| 约束解码面积 | 大 → 推理退化更重（§1.2） | 小 → 退化可控 |
| 错误耦合 | 一个错误可能同时违反多条约束 | 错误多为单点（缺依赖、名字不存在、类型不匹配） |
| 反馈可定位性 | 依赖 schema 的实例路径 | 天然是「第 N 步的哪个字段」 |
| 表达能力损失 | 无 | **有**：编译层不支持的意图会被丢弃/需报错 |
| 实现成本 | 低（一层） | 高（要有计划 schema + 编译器 + 双向错误映射） |

**未确认**：在 flow 这个具体 schema 上，两级的表达损失有多大、编译器的维护成本是否值得。
这需要拿真实需求跑对照实验（计划层 vs 直出层的首次通过率、平均修复轮数、最终产物质量），
本文不给数字。**这不是营销可回答的问题，必须先有仓库内基准。**

---

## 3. 修复环：收益、上限与已知失败模式

### 3.1 收益有多大（一手数字）

- **Self-Debugging**（[arXiv:2304.05128](https://arxiv.org/abs/2304.05128)）：
  用执行结果 + 自然语言解释代码做「小黄鸭调试」。**没有单测可验证时 +2~3%**（Spider；
  最难档 +9%）；**有单测时最多 +12%**（TransCoder / MBPP）；并且能追平「采样 10× 候选」的基线。
- **Self-Repair 是否银弹**（ICLR 2024，[摘要页](https://proceedings.iclr.cc/paper_files/paper/2024/hash/9ddc141bdbf9d1db510cefff56c586ad-Abstract-Conference.html)）：
  **把修复成本计入后，收益常常不大、在数据子集间波动很大、有时根本不存在**；作者把瓶颈归因于
  「模型对自己代码给出反馈的能力」——用更强模型人为提升反馈质量后收益明显变大；
  即便如此，**最强模型仍远落后于人类级调试**。
- **无外部反馈的自我纠错会变差**（ICLR 2024，[摘要页](https://proceedings.iclr.cc/paper_files/paper/2024/hash/8b4add8b0aa8749d80a34ca5d941c355-Abstract-Conference.html)）：
  内在自我纠错（不给外部反馈）在推理任务上「挣扎，且有时自我纠错后表现下降」。
- **自我纠错综述**（TACL 2024，[PDF](https://aclanthology.org/2024.tacl-1.78.pdf)）：
  把「外部工具/执行器反馈」列为能否有效自我纠错的关键分轴。

**结论**：修复环的价值主要来自**确定性校验器提供的外部信号**，而不是「再想一遍」。
在没有测试/校验器可用的场景（如「这个 flow 是否满足用户意图」），自修复的收益要按最小估计。

### 3.2 迭代次数、停止条件（推断，但每条都有对应证据）

| 规则 | 依据 |
|---|---|
| 轮数封顶 2–3 轮 | Self-Repair：计入成本后收益 modest；Self-Debugging 的主要增益在前几轮 |
| 无进展即停：issue 集合（`code@path` 排序集合）或错误数不下降即停 | 同上；「无外部反馈的反复自我纠错会退化」说明继续迭代可能反向 |
| 回归即回退：新一轮引入**新的** issue 就回退上一版 | Self-Repair 指出修复常是局部补丁，可能破坏已满足的约束 |
| 不把「模型认为自己对了」当收敛条件 | Huang et al.：内在自评不可靠 |
| 失败要**显式放弃**并交回人/需求澄清，不静默降级 | 结构化输出文档：refusal/未完成必须程序化处理 |

### 3.3 已知失败模式（跨来源归纳）

1. **修一个坏一个**：局部补丁破坏已通过约束（Self-Repair 的核心发现之一）。
2. **重复同一错误**：反馈不含新信息时，模型会重述同一答案（Huang et al.）。
3. **把错误改写成更模糊的表达**：为绕开类型/引用检查而删字段、删节点、把具体值换成常量。
4. **为过 schema 而编造**：封闭 enum 下，模型会在合法值里选一个语义错的（§1.2 GAD）。
5. **过拟合校验器的边角**：只满足 `flow.def.validate` 的语法，不满足用户意图——这正是
   §1.1 里「schema 表达不了的业务规则」需要人来判的部分。

---

## 4. 确定性 / 可审计：生成物是 build artifact

### 4.1 采样参数不构成可重放保证

- **OpenAI 可复现输出**（[Advanced usage 文档](https://developers.openai.com/api/docs/guides/advanced-usage)）：
  Chat Completions **默认非确定**；`seed` 让系统 *best effort* 采样，**不保证确定性**；
  需要配合 `system_fingerprint` 监测后端配置变化。
- **Azure OpenAI 可复现输出**（[文档](https://learn.microsoft.com/pt-br/ai-services/openai/how-to/reproducible-output)）：
  即使 `seed` 与 `system_fingerprint` 相同，「仍不罕见地观察到一定波动」；**`max_tokens` 越大
  通常越不确定**。
- **Defeating Nondeterminism in LLM Inference**（[Thinking Machines](https://thinkingmachines.ai/blog/defeating-nondeterminism-in-llm-inference/)）：
  temperature=0 仍然不确定的根因是 **kernel 非 batch-invariant**（同一请求在不同 batch 组合下
  归约顺序不同）；给出 batch-invariant kernel 与 vLLM deterministic 模式的路径。

**含义**：把「同一 prompt 重跑得到同一 flow」当可审计性承诺是不成立的。可审计性必须建立在
**留下输入与产物**上。

### 4.2 规范化与哈希

- **RFC 8785 JCS**（[rfc-editor](https://www.rfc-editor.org/rfc/rfc8785.html)）：为哈希/签名定义
  JSON 的规范表示——按 ECMAScript 规则序列化基本类型、**确定性属性排序**、UTF-8 输出；
  遇到 lone surrogate / NaN / Infinity 必须报错终止。跨语言实现可互验。
  → `flow/2.0` 要做「稳定 hash」，必须先有规范化（否则 key 顺序/数字格式一变 hash 就变）。
  注：本仓库 IR 已有 `layout` 不参与哈希的例外（见 `2026-12-07-flow-ir-and-runtime.md` §1），
  规范化时必须显式剔除这类字段。

### 4.3 证据包（按 SLSA provenance 的字段思路，[spec](https://slsa.dev/spec/v1.0/provenance)）

生成物要能回答「这份 flow 是谁、用什么输入、什么时候产出的」。**推断**最小证据包：

- 模型 id + 可得的版本标识 + 采样参数；
- prompt 模板版本 + 注入的**目录/schema 快照 hash**（catalog snapshot）；
- 原始模型输出（未修补的原文）+ 每一轮 issue 快照与修复后的产物；
- 最终 `flow/2.0` 的 canonical hash + 通过 `flow.def.validate` 的校验器版本；
- 人是否改过（改过则不再是「生成物」，而是「生成 + 人工编辑」，要区分 provenance）。

**未确认**：主流模型是否提供可长期锁定、可回查的版本标识；各家目前都只给「模型名 + 日期式
快照」，不承诺语义稳定。所以证据包必须容忍「同一 id 之后行为变化」——这只能靠保存原始输出
兜底，不能靠 id。

---

## 5. 能力名幻觉：closed-world enum、schema 约束与最近邻建议

- **Gorilla**（NeurIPS 2024，[PDF](https://proceedings.neurips.cc/paper_files/paper/2024/file/e4c61f578ff07830f5c37378dd3ecb0d-Paper-Conference.pdf)）：
  明确把**幻觉**定义为「一次不属于 API 库中任何 API 子树的调用」，与「调用错 API」
  （error）分开统计；用 AST 准确率评；并用检索器 + retriever-aware 训练压幻觉。
  → 对本票：**「名字不存在」和「名字存在但选错」是两个不同指标**，校验层要分开报，
  修复策略也不同（前者给候选，后者给差异）。
- **封闭 enum 的取舍**：schema 里把 capability 写成 enum，能结构性消灭「编造不存在的名字」
  （形状约束），但**不保证选对**——GAD 的结论说明约束解码只会让模型在合法集合里挑一个，
  语义正确性仍需编译期/运行期检查。另据 §1.2，enum 越长、约束越硬，推理退化风险越高。
  → **推断**：catalog 大时不要塞全量 enum，用「检索 top-k + 显式 unknown/无法表达出口」更稳。
- **最近邻建议的取舍**：裸给 top-1 会被模型当命令盲抄（尤其当它与用户意图相近但 effect 不同，
  比如 read vs write）。**推断**给出建议时应带**差异证据**（effect、输入 schema 差异、
  缺失的必填参数），并允许多候选；这与 Gorilla「检索 + AST 校验」的组合思路一致。
- **三层防御（推断，综合上述）**：
  1. 形状层：schema/enum 限制名字空间；
  2. 编译层：引用完整性 + 类型相容 + effect/幂等约束（本仓库 `flow.def.validate` 已在此层）；
  3. 运行层：早失败 + 明确 `TypeMismatch`/`Limit` 等分类（`docs/flow-expressions.md` 已列）。

---

## 6. 对 #929 的直接结论

票面五问，逐条给结论（**建议 + 依据 + 置信度**）：

1. **直接吐 `flow/2.0` 还是先吐高层计划再编译？**
   **建议两级：LLM 只产出「步骤/依赖/capability 名/映射意图」的高层计划，`flow/2.0` 由确定性
   编译器产出。** 依据：语法约束面积越大推理退化越重（Tam et al.）、GCD 扭分布（GAD）、
   planner→DAG 是模型擅长的粒度（LLMCompiler）、校验器在环已被系统化（ICAPS）。
   **置信度高，但「两层 vs 一层」的净收益需仓库内对照实验确认（未确认）。**
   补充：若做一层，也要把 schema 收到「节点类型 + capability enum + 映射」这些**封闭小面**，
   把开放面留给编译器补全。
2. **flow schema / 工具目录 / 样例与约束怎么进上下文？**
   **推断建议：模板/最小文法优先，catalog 检索 top-k，全量 schema 只给校验器不给模型。**
   依据：grammar prompting 用「刚好够用的子文法」并让模型先产出文法；Gorilla 用检索压幻觉；
   Tam et al. 说明格式/约束越多越伤推理。全量 schema 进上下文还会挤掉需求理解。
3. **validate issues 怎么回灌？几轮？何时放弃？如何避免修一个坏一个？**
   **建议：把 issues 按 `code @path`（现成形态）原样回灌，附「该位置合法取值/最近合法值」，
   轮数封顶 2–3，无进展或出现新 issue 即停/回退，放弃时交回人。** 依据：Self-Debugging 的
   有/无单测增益差（2–3% vs 12%）、Self-Repair 的成本计入后收益 modest 且会出现回归、
   Huang et al. 的内在自评不可靠。**置信度高（方向），具体轮数需实测。**
4. **生成物怎么保证可重放/可审计？**
   **建议：不承诺「重跑一致」；承诺「可追溯」——保存 prompt 模板版本、catalog/schema 快照 hash、
   模型 id+参数、每轮原始输出与 issue 快照；对规范化后的 `flow/2.0` 取 hash（RFC 8785 思路，
   剔除 `layout` 等不参与哈希字段）；按 build artifact 对待（不可变、可回滚、带 provenance）。**
   依据：seed 仅 best effort + system_fingerprint（OpenAI）、同 seed/fingerprint 仍有波动（Azure）、
   temperature=0 亦不确定（Thinking Machines）、JCS 规范。**置信度高。**
5. **模型幻觉的 capability/字段怎么给可执行修复提示？**
   **建议：形状层用封闭 enum + `additionalProperties: false` 先消灭「名字不存在」；错分两类
   （不存在 / 选错）；对「不存在」给 top-k 候选 + 差异证据 + unknown 出口；对「选错」给
   effect/输入 schema 的具体差异；不要静默替换。** 依据：Gorilla 的幻觉 vs error 区分与
   检索+AST 验证；GAD 说明约束只保证形状。**置信度高（分类与方向），top-k 的具体形式未确认。**

**一句话总纲**：把 LLM 的输出面收到最小、把正确性交给确定性校验器、把反馈做成带路径的
结构化数据、把产物当 build artifact 存证——四条都不依赖具体模型，因此不会随模型换代失效。

---

## 7. 未确认 / 需要实验的点

1. 两层（计划→编译）在 flow 上的**净收益**：首次通过率、平均修复轮数、最终产物质量 vs 直出层；
   以及编译器对需求的**表达损失**有多大。
2. 具体**轮数上限**与「无进展」的判定阈值（issue 集合不变？错误数不降？加权？）需要真实样本分布。
3. 各推理后端对 JSON Schema 关键字的**实际强制面**（JSONSchemaBench 已提示实现差异）；
   我们若自建约束/校验，哪些关键字是硬保证需要在 CI 里做成可测项。
4. 主流模型是否提供可长期锁定、可回查的版本标识（当前各家均不承诺）。
5. 「最近合法值建议」的形式（top-k + 差异 vs 单条 + 解释）对修复成功率的影响，无一手对照数据。
6. 本仓库 `flow.def.validate` 的 issues 是否已覆盖「编译期」全部可判定的问题
   （跨节点引用、effect/幂等、表达式求值上限）——需要对照 `flow-semantics.md` 逐条核。

---

## 8. 来源清单

| # | 来源 | 用途 |
|---|---|---|
| 1 | [OpenAI Structured Outputs](https://developers.openai.com/api/docs/guides/structured-outputs) | schema 保证范围、refusal、子集限制、JSON mode 区别 |
| 2 | [OpenAI Advanced usage（可复现输出）](https://developers.openai.com/api/docs/guides/advanced-usage) | `seed` 仅 best effort、`system_fingerprint` |
| 3 | [Azure OpenAI 可复现输出](https://learn.microsoft.com/pt-br/ai-services/openai/how-to/reproducible-output) | 同 seed/fingerprint 仍有波动；`max_tokens` 影响 |
| 4 | [Tam et al., EMNLP 2024 Industry — Let Me Speak Freely?](https://arxiv.org/abs/2408.02442) | 格式约束削弱推理，越严越差 |
| 5 | [Grammar-Aligned Decoding, NeurIPS 2024](https://papers.neurips.cc/paper_files/paper/2024/hash/2bdc2267c3d7d01523e2e17ac0a754f3-Abstract-Conference.html) | GCD 扭曲分布、产出低质量 |
| 6 | [JSONSchemaBench, ICML 2025](https://arxiv.org/abs/2501.10868) | 10K schema、6 框架、效率/覆盖/质量三维 |
| 7 | [Grammar Prompting, NeurIPS 2023](https://arxiv.org/abs/2305.19234) | 先出子文法再生成；最小文法优于全量 |
| 8 | [LLMCompiler, ICML 2024](https://arxiv.org/abs/2312.04511) | planner→DAG→executor；+9% 准确率、3.7× 延迟 |
| 9 | [LLM+PDDL 集成综述（ICAPS）](https://ojs.aaai.org/index.php/ICAPS/article/download/36140/38294/40213) | Validator/Planner 三类集成形态 |
| 10 | [Self-Debugging（Chen et al.）](https://arxiv.org/abs/2304.05128) | 执行反馈增益：2–3% / 最多 12% |
| 11 | [Is Self-Repair a Silver Bullet? ICLR 2024](https://proceedings.iclr.cc/paper_files/paper/2024/hash/9ddc141bdbf9d1db510cefff56c586ad-Abstract-Conference.html) | 成本计入后收益 modest、瓶颈在自我反馈、仍有回归 |
| 12 | [LLMs Cannot Self-Correct Reasoning Yet, ICLR 2024](https://proceedings.iclr.cc/paper_files/paper/2024/hash/8b4add8b0aa8749d80a34ca5d941c355-Abstract-Conference.html) | 无外部反馈的自我纠错会退化 |
| 13 | [A Critical Survey of Self-Correction of LLMs, TACL 2024](https://aclanthology.org/2024.tacl-1.78.pdf) | 外部反馈是关键分轴 |
| 14 | [Gorilla, NeurIPS 2024](https://proceedings.neurips.cc/paper_files/paper/2024/file/e4c61f578ff07830f5c37378dd3ecb0d-Paper-Conference.pdf) | 幻觉 vs 调用错误的定义与指标；检索+AST |
| 15 | [RFC 8785 JSON Canonicalization Scheme](https://www.rfc-editor.org/rfc/rfc8785.html) | 规范化与 hash 的前置条件 |
| 16 | [JSON Schema 2020-12 output schema](https://json-schema.org/draft/2020-12/output/schema) | `instanceLocation` / `keywordLocation` / `error` / 四档输出 |
| 17 | [Defeating Nondeterminism in LLM Inference（Thinking Machines）](https://thinkingmachines.ai/blog/defeating-nondeterminism-in-llm-inference/) | temperature=0 仍不确定的 kernel 原因；batch-invariant |
| 18 | [SLSA v1.0 Provenance](https://slsa.dev/spec/v1.0/provenance) | 证据包字段思路（参考，未逐条引用） |
