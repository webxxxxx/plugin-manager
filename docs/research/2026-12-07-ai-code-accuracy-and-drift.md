# 让 AI 写代码更准确、不漂移：2025–2026 研究与实践

> 调研日期：2026-12-07（Asia/Shanghai）。外部来源访问日期同日。
>
> 关联：[通用测试用例与一致性套件](2026-12-07-conformance-test-suite.md)、
> [语言无关的运行时](2026-12-07-language-agnostic-runtime.md)。
>
> 问题：**最新研究里，怎么让 AI 写代码更准确、不漂移？**
>
> 先把“漂移”拆开：**准确（correctness）**、**约束（scope/constraints）**、
> **长程一致（progress/spec）** 是三个问题；没有单一“防漂移”技术。

---

## 0. 摘要

2025–2026 的研究集中在五条线：

1. **规格/合同优先**：spec 作为可验证合同，需求→计划→任务→实现→验证有 traceability；
2. **形式验证 / vericoding**：LLM 生成可机器检查的证明（Dafny/Verus/Lean），AlphaVerus 用验证器反馈做树搜索；
3. **执行语义对齐 / RLVR**：不只 binary pass/fail，用执行语义/中间状态做奖励（CODERL+）；
4. **测试时扩展 + 验证器**：采样多个候选，用执行或执行无关 verifier 选（V1、Candidate-aware）；
5. **长程 agent 的漂移治理**：context drift / constraint drift / progress drift 的度量与证据链（ProgressBench、Progress Ledger）。

工程上最有效的组合仍是：**spec + 可执行测试/一致性套件 + 类型/编译器 + 小步验证 + 证据链**。
形式验证是“高价值核心”的加强项，不是默认全量。

---

## 1. 漂移不是一种

| 漂移 | 表现 | 2026 研究/做法 |
|---|---|---|
| **Context drift** | 上下文里噪声/无关输出越积越多，行为偏移 | 上下文工程/context linker；检索、摘要、权限、工具定义稳定化 |
| **Constraint drift** | 用户约束（只用标准库、范围、格式）在长链步骤中丢失 | 约束分类/度量；把约束变成机器可检查的规则，而不是只写在 prompt |
| **Progress drift** | agent 报告“已完成”，但没有证据/里程碑 | ProgressBench：claim 级对齐；Progress Ledger：证据指针/时间/验证状态/风险 |
| **Spec drift** | 实现与规格/意图偏离 | Spec-Driven AI：spec 作为合同 + traceability |
| **Test drift** | 测试随实现改，失去 oracle 作用 | conformance/数据用例；断言可观察行为，不改断言迁就实现 |

来源：
[Progress Drift / ProgressBench（AACL 2026）](https://aclanthology.org/2026.aacl-short.22/)、
[Constraint Drift（2026 预印本）](https://www.zenodo.org/records/20834503/files/constraint_drift_paper%20(1).pdf?download=1)、
[Context Drift（2026 工程报告）](https://zenodo.org/records/18965251)、
[Context Engineering（CACM 2026）](https://cacm.acm.org/blogcacm/ai-context-engineering-the-missing-linker-in-the-agentic-stack/)。

---

## 2. 规格/合同优先（Spec-Driven）

### 2.1 研究

- **Spec-Driven AI: A Multiagent Framework for Specification-Centric SDLC Automation**
  （IEEE 2026）：把 spec 当**可验证合同**，多 agent 协作 discovery/spec/design/plan/
  implementation/test/review，并保留 traceability。
  来源：<https://ieeexplore.ieee.org/document/11756433>
- **From Vibe Coding to Specification-Driven Agentic Development**（2026 预印本）：
  以 GitHub Spec Kit 为例，生命周期是 constitution → specification → plan → tasks →
  implementation → verification，traceability 把原则→需求→验收→任务→代码→测试串起来。
  来源：<https://zenodo.org/records/20849295>

### 2.2 要点

- 先写**可验收的 spec/acceptance criteria**，再让 AI 写代码；
- 每个任务/测试/case 都链到 spec 条款；
- spec 变更要显式，代码不能“顺手改需求”；
- 对 AI 来说，spec 是**稳定上下文**，比“再解释一遍”更抗漂移。

---

## 3. 形式验证 / Vericoding

### 3.1 研究

- **AlphaVerus**（ICML 2025）：探索候选翻译 → **Treefinement** 用 verifier 反馈做树搜索 →
  过滤错配的 spec/program，防止 reward hacking；LLaMA-3.1-70B 无人工干预生成 verified code。
  来源：<https://proceedings.mlr.press/v267/aggarwal25a.html>
- **Vericoding benchmark**（POPL 2026）：为 Lean、Rust/Verus、Dafny 提供形式规格套件，
  评估“从形式规格生成可验证代码”。
  来源：<https://popl26.sigplan.org/details/dafny-2026-papers/13/A-benchmark-for-vericoding-formally-verified-program-synthesis>
- **AlgoVeri**（ICML 2026）：77 个经典算法，Dafny/Verus/Lean 同一功能契约，暴露验证能力差距。
  来源：<https://proceedings.mlr.press/v306/zhao26bm.html>

### 3.2 要点

- 形式验证能把“正确性”变成**机器可检查**，但前提是**人有 spec**；
- 适合核心不变量（并发、恢复、权限、钱、序列化），不适合全量业务；
- Rust 生态：Verus（deductive）、Kani（model checking）、Creusot/Prusti（Rust 验证）；
- LLM 的角色：生成候选 + 用 verifier 反馈搜索，而不是“一次生成就信”。

---

## 4. 执行语义对齐 / RLVR

- **CODERL+**（ACL 2026）：仅用 binary pass/fail 的 RLVR 不够；它对齐**执行语义**
  （中间状态/语义表示），提升细微逻辑错误的修复。
  来源：<https://aclanthology.org/2026.acl-long.164/>
- 启示：训练/评测不能只看“测试过没过”，要看**为什么过/为什么错**；
  对 agent 来说，执行 trace/中间断言比最终 pass 更有信息量。

---

## 5. 测试时扩展 + 验证器

- **V1**（2026）：统一生成与自验证，训练一个模型同时做 generator 和 pairwise self-verifier，
  在 LiveCodeBench/CodeContests/SWE-Bench 上提升。
  来源：<https://scixplorer.org/abs/2026arXiv260304304S/abstract?fromADS=true&ads_compat=1>
- **Candidate-aware verification for agent test-time scaling**（NeurIPS 2026）：
  执行无关 verifier（See/Read/Compare）从候选提交里选，降低执行/测试成本。
  来源：<https://neurips.cc/virtual/2026/loc/sydney/poster/152566>

要点：

- 采样 + 验证器（执行或执行无关）比单次生成稳；
- 执行 verifier 更可靠但贵；执行无关 verifier 便宜但会误判；
- 高价值任务用“执行 + 形式验证”双保险。

---

## 6. 仓库级上下文

- **RepoFuse**（FSE 2026 Industry）：把跨文件上下文分成 **semantic**（轻量静态分析的
  结构依赖）与 **similar**（相似代码检索），在 <200ms 内做仓库级补全。
  来源：<https://conf.researchr.org/details/fse-2026/fse-2026-industry-papers/28/RepoFuse-A-Dual-Context-Approach-to-Repository-Level-Code-Completion-at-Industrial-S>
- **LLM4KG/KG4LLM**（2026）：框架特定知识图谱，减少 API 幻觉、库替换、状态/数据流误用。
  来源：<https://ceur-ws.org/Vol-4316/pd-short-2.pdf>
- **Context linker**（CACM 2026）：把检索、摘要、工具定义、权限作用域做成中间层；
  这些每次运行漂移，行为就漂移。
  来源：<https://cacm.acm.org/blogcacm/ai-context-engineering-the-missing-linker-in-the-agentic-stack/>

要点：

- 不要“把仓库塞进上下文”；用 **repo map + 静态分析 + 检索**；
- 类型/编译器/linter 是硬约束，比 prompt 可靠；
- 上下文中间层要版本化、可复现。

---

## 7. 长程 agent 的漂移治理

### 7.1 Progress Ledger

- ProgressBench 把“进度报告”与里程碑、工具观测、产物对齐；
- Progress Ledger 要求每个实质进度 claim 带：**证据指针、时间、验证状态、未解决风险**；
- 没有证据的“已完成”不算完成。

### 7.2 Constraint Ledger

- 把用户约束（只用标准库、不改某目录、预算、格式）写成**机器可检查规则**：
  CI/lint/diff 检查，而不是只写 prompt；
- 每步/每子 agent 重新注入约束摘要；
- 违反约束直接失败，不允许“事后解释”。

### 7.3 小步 + 检查点 + 隔离

- 小步提交、diff review、worktree/subagent 隔离；
- 每个子任务有独立上下文和验收；
- 失败回滚到检查点，不在坏上下文里继续。

---

## 8. 工程落地清单（按收益排序）

1. **Spec + acceptance criteria**：先写可验收的，再写代码；case 链到 spec。
2. **Conformance/回归套件**：数据用例 + harness；断言可观察行为。
3. **类型/编译器/静态分析**：Rust 类型、clippy、dep-lint、schema 校验；硬门。
4. **小步验证**：每次改动跑测试/金样例；失败即停。
5. **Progress Ledger**：每个 claim 带证据（文件/行/测试输出/命令）。
6. **Constraint Ledger**：范围/依赖/格式/预算写成 CI 规则。
7. **上下文工程**：repo map + ADR/GLOSSARY + 检索；不塞全仓库。
8. **子 agent/worktree 隔离**：独立任务、独立验收、diff review。
9. **Verifier-guided TTS**：高价值任务多候选 + 执行/形式验证。
10. **形式验证选择性使用**：核心不变量用 Verus/Kani/Dafny，不追求全量。

---

## 9. 对本项目的组合

- **IR/规格**：IR + 语义文档 + ADR 是 stable spec；
- **Conformance**：把行为写成 case，AI 产出 case 而不是只写 Rust 单测；
- **Rust 类型/编译器**：所有权/类型/clippy 是第一道硬门；
- **Progress Ledger**：AI 每次说“完成”必须给测试/case/命令证据；
- **Constraint Ledger**：`AGENTS.md` 规则、dep-lint、check.mjs、范围约束；
- **形式验证**：只对 journal/recovery/join/权限/计费核心做 Kani/Verus 级验证；
- **评测**：conformance 套件 + 真实 run 事件；不用“模型自评”。

---

## 10. 结论

- 没有单一“防漂移”技术；有效的是 **spec + 可执行验证 + 硬约束 + 证据链 + 小步隔离**。
- 2025–2026 的新进展主要在：spec-driven、vericoding/形式验证、执行语义 RLVR、
  verifier-guided TTS、长程漂移度量（Progress/Constraint/Context Drift）。
- 对工程团队：先做 1/3/5/6（spec、类型、证据、约束），再考虑形式验证与 TTS；
  不要指望模型“记住约束”。
- 漂移无法归零，只能**可检测、可阻断、可回滚**。

---

## 11. 来源

- Progress Drift / ProgressBench：<https://aclanthology.org/2026.aacl-short.22/>
- Constraint Drift：<https://www.zenodo.org/records/20834503/files/constraint_drift_paper%20(1).pdf?download=1>
- Context Drift：<https://zenodo.org/records/18965251>
- Spec-Driven AI（IEEE 2026）：<https://ieeexplore.ieee.org/document/11756433>
- Spec Kit / spec-driven（2026）：<https://zenodo.org/records/20849295>
- Vericoding benchmark（POPL 2026）：<https://popl26.sigplan.org/details/dafny-2026-papers/13/A-benchmark-for-vericoding-formally-verified-program-synthesis>
- AlphaVerus（ICML 2025）：<https://proceedings.mlr.press/v267/aggarwal25a.html>
- AlgoVeri（ICML 2026）：<https://proceedings.mlr.press/v306/zhao26bm.html>
- CODERL+（ACL 2026）：<https://aclanthology.org/2026.acl-long.164/>
- V1（2026）：<https://scixplorer.org/abs/2026arXiv260304304S/abstract?fromADS=true&ads_compat=1>
- Candidate-aware verifier（NeurIPS 2026）：<https://neurips.cc/virtual/2026/loc/sydney/poster/152566>
- RepoFuse（FSE 2026）：<https://conf.researchr.org/details/fse-2026/fse-2026-industry-papers/28/RepoFuse-A-Dual-Context-Approach-to-Repository-Level-Code-Completion-at-Industrial-S>
- 框架知识图谱（2026）：<https://ceur-ws.org/Vol-4316/pd-short-2.pdf>
- Context Engineering（CACM 2026）：<https://cacm.acm.org/blogcacm/ai-context-engineering-the-missing-linker-in-the-agentic-stack/>
