<div align="center">

  <img src="crates/tbrain-desktop/icons/icon.png" alt="Tbrain Logo" width="84" height="84">

  <h1>Tbrain</h1>

  <p><strong>面向编程 Agent 的本地会话记忆工具</strong></p>
  <p>默认零大模型依赖 · 原话块只存不改 · 规则带出处校验 · Hook 跳过子任务归档</p>

  <p>
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/main-2.8.1-2563eb?style=flat-square" alt="main 源码 2.8.1"></a>
    <a href="https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0"><img src="https://img.shields.io/badge/Release-v2.4.0-0F4D92?style=flat-square" alt="Release v2.4.0"></a>
    <img src="https://img.shields.io/badge/Engine-Pure%20Rust-1E293B?style=flat-square&logo=rust&logoColor=white" alt="Pure Rust">
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-3775BA?style=flat-square" alt="Windows x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-2E8B57?style=flat-square" alt="Apache-2.0"></a>
  </p>

  <p>
    <a href="https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0"><strong>下载 v2.4.0</strong></a> ·
    <a href="#quick-start--快速开始">快速开始</a> ·
    <a href="#comparison--benchmarks--对比与评测">对比与评测</a> ·
    <a href="docs/BENCHMARKS.md">完整评测报告</a> ·
    <a href="https://github.com/Denis-Tang/tbrain/issues">问题反馈</a>
  </p>

</div>

---

## Overview | 产品介绍

> **版本说明：** 本页介绍 `main` 分支的 **2.8.1 源码**。GitHub 最新公开安装包仍为 [v2.4.0](https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0)，使用该安装包请看 [v2.4.0 使用说明](https://github.com/Denis-Tang/tbrain/blob/v2.4.0/README.md)。要使用下列新功能，请[从源码构建](#build-from-source)。

Tbrain 是一款面向多会话编程开发者的本地记忆工具，挂载在 Claude Code、Codex、Antigravity、Pi、DSH 的标准 Hook 上，解决编程 Agent 跨会话失忆、摘要失真和记忆污染问题。

通过纯 Rust 确定性存储、BM25 检索与规则出处校验，你可以在不接入任何外部大模型、不配置 API 密钥的情况下，把主会话原话与长期约束稳定带进每一次新会话。

### 从 v2.4.0 到 2.8.1，使用上有什么变化？

- **新会话先看现行约束。** 2.7 起移除后台 Dreaming，不再每轮推送历史片段。Agent 通过 `tbrain flag` 引用原话记录变更，需要背景时再搜索。[规则如何生效](docs/MEMORY_RULES.md)
- **搜索先看你说过什么。** 2.8 起按单条消息展示，用户原话排在助手回复之前。可以按[时间线](docs/TIMELINE.md)查找；[本地向量模型](docs/VECTOR.md)仅作可选兜底。
- **压缩上下文后恢复约束。** 2.8.1 还处理了会话文件被移动或删除时，搜索和规则引用找不到已保存原话的问题。这里指已归档的内容，不是任意文件恢复工具。

### 为什么需要它？

- **问题一：跨会话失忆与旧决定回流。** 新开会话后，Agent 经常忘记你昨天敲定的架构约束，甚至把已经推翻的方案重新写一遍。
- **问题二：LLM 摘要失真与子代理污染。** 依赖大模型做二手摘要的记忆插件容易丢掉关键参数且无法溯源；Agent 派出的 Worker 子进程产生的中间噪声一旦写入记忆，会把后续会话一起带偏。
- **解决方案：** Tbrain 在默认流程中完全不调用大模型，直接把主会话原话块落盘为本地 Markdown，Hook 入口自动跳过子进程归档，要求长期规则绑定原话出处，Agent 通过 `tbrain flag` 记录你提出、修改或撤销的长期要求，立即生效；每个会话开头都能看到当前的项目硬约束及其原话，规则一变，下一轮就会收到变化。

---

## Features | 核心功能

### 1. 原话块只存不改，拒绝二手摘要失真

已保存的会话对话块写入 `sessions/` 后永不修改，检索结果直接给出磁盘上的原话和出处，没有摘要或整理副本。搜索时你的原话排在助手的长篇回复前面，不会被顶掉。

### 2. 规则带出处校验，Hook 跳过子任务归档

每条长期规则都指回某场会话中你的原话（如 `#U6`），写入时程序核对：出处必须是你本人的消息、引用片段必须逐字出现在其中、被修改的规则必须仍然有效且版本对得上。硬约束只能凭你的新话语被撤销、降级或缩小范围。你不需要审批或整理任何记忆。Hook 入口自动区分主会话与 Worker 子进程，子进程不写入记忆，但同样能看到项目硬约束。你在 Agent 干活途中补发的话也会存下来；宿主自动插入的通知不会被当成你说的话。

### 3. 规则自动更新，旧规则不会冒充现行要求

规则分三档：硬约束（每个会话开头连同原话一起显示）、长期原则（显示标题）、决定与经验（按需搜索）。Agent 用 `tbrain flag --op add|supersede|retire` 记录新增、修订或撤销，立即生效；你又强调一遍的规则用 `--op repeat` 计数，次数多的排在最前；每条修订保留完整历史，搜索到旧版本的原话时会标出“不是现行要求”。同一仓库的所有工作树共享项目规则，也可以把规则限定在某个工作树。详细规格见 [docs/MEMORY_RULES.md](docs/MEMORY_RULES.md)。

---

## Comparison & Benchmarks | 对比与评测

### 1. 与常见方案相比有什么不同？

相比手写规则文件、LLM 摘要型记忆插件和普通检索方案，Tbrain 把重点放在**本地确定性**与**抗污染护栏**上。

![Tbrain 与常见记忆方案的机制对比](docs/figures/comparison_matrix.png)

### 2. 历史评测结果（v2.4）

以下成绩不代表 2.8.1。当前版本已移除 Dreaming，历史推送回放也不衡量今天的按需搜索。评测方法和可运行的检查见 [bench/README.md](bench/README.md)。

我们在冻结提交 `64f0306`（`tbrain.exe` SHA-256 前缀 `ef25fecb7e812aae`）上完成了 **4 个维度** 的系统评测：公开长记忆基准、对抗防污染专项、真实工程时间回放与大规模冷查询性能。主要计数与统计汇总已公开在 [`docs/eval/v24_summary.json`](docs/eval/v24_summary.json)，图表可由 [`docs/figures/make_figures.py`](docs/figures/make_figures.py) 一键重绘。

| 评测维度 | 测试规模与方法 | V2.4 实测表现 | 怎么看这个表现 |
|---|---|---|---|
| **对抗防污染专项** | 4 类污染、每类 6 题、每题 24 场干扰会话 + 3 类专属防线 | **23/24 正确，0 次被带偏**（专属防线：出处 6/6、存储 5/6、问答 6/6、打标 6/6） | 本轮比无保护普通记忆（18/24，4 次被带偏）多答对 5 题；每类仅 6 题且由开发方编写 |
| **LoCoMo 公开基准** | 全量 **1,986 题**，双模型盲判 + 抽检复核 | 全量 **82.93%**（`V2.4 + Dreaming + P2`）；**默认无 Dreaming 100 题抽测 82.0%**（开启 79.0%） | 不胡编（96.0%）、单条原话找回（91.3%）与时间推理（81.0%）表现扎实；跨会话多跳（50.7%）为纯本地检索的已知短板 |
| **真实工程回放** | 3 个真实项目、77 场会话按时间防泄露回放 + 100 条盲审 | 71 探针召回 **64.8%**（朴素 BM25 83.1%），均摊注入 **297 字符/轮**（朴素 645） | 注入体积省一半以上，但剔除回声/模板后的干净探针召回 **41.4%（12/29）** 偏保守（未单测朴素基线） |
| **性能与成本底线** | 500 场会话、50 次交替冷查询 + 全量自动化测试 | **113.6 ± 13.6 ms**（p95 127.1 ms）· 默认记忆层 **\$0 维护费** · **48/48 测试零警告** | 纯 Rust 本地检索百毫秒级响应，不产生额外 LLM API 费用 |

![防污染专项评测](docs/figures/anti_pollution.png)

![LoCoMo 公开长记忆基准分能力表现](docs/figures/locomo_by_category.png)

**怎么读懂 LoCoMo 这组数字：** LoCoMo 是公开的多会话长对话记忆基准，用来考察记忆系统在几十场历史对话后能否准确回忆细节、理清时间线并拒绝胡编。

- **强项（>80%）：** 对抗拒答 **96.0%**（历史没说过就不胡编）、单跳检索 **91.3%**（精准找回原话事实）、时间推理 **81.0%**（分清先后顺序）。这三项对应日常编程里最常遇到的“别忘了之前定过的规矩、别把旧方案当新的用”。
- **短板（~50%）：** 多跳推理 **50.7%** 与开放推断 **50.0%** 需要把分散在多场会话里的线索拼在一起再联想，在不调用外部大模型做语义整理的前提下，纯关键词检索天然较弱。
- **默认模式只做了配对抽测：** V2.4 全量 1,986 题仅完成了开启 Dreaming 一组的完整盲判（无 Dreaming 全量批次当时因接口失败未完整判分）；在同二进制 100 题配对抽测中，**默认关闭 Dreaming 为 82/100（82.0%）**（开启为 79/100），平均每题带入约 **6,682 tokens** 记忆上下文（相比直接塞入全量原文省约 74%），且记忆写入与检索全程 **0 额外 LLM 费用**。

> 查看内部历史版本回归对比、推送召回纯净度拆分、100 条真实输入盲审、Dreaming 消融实验与完整局限说明，请阅读 [完整评测报告（docs/BENCHMARKS.md）](docs/BENCHMARKS.md)。

---

## Quick Start | 快速开始

### 1. 安装

**使用公开安装包**：前往 [Release v2.4.0](https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0) 下载 `Tbrain_2.4.0_x64-setup.exe`。安装后按 [v2.4.0 文档](https://github.com/Denis-Tang/tbrain/blob/v2.4.0/README.md) 操作。

- 程序按当前用户安装到 `%LOCALAPPDATA%\Tbrain`（含桌面端与命令行 `tbrain.exe`），不需要管理员权限。
- 安装包未使用商业代码签名证书。如遇 Windows 安全提示，请先核实下载来源。
- 后续版本可在桌面端 **设置 → 关于** 中一键更新，更新过程经签名校验，不影响已有项目与记忆。

**使用 2.8.1 源码**：按[构建说明](#build-from-source)生成桌面端与 CLI。下面的步骤和命令以源码版为准，不要混用旧版 CLI。

### 2. 接通 Agent

打开 Tbrain 桌面工作台，进入 **Agent** 页打开对应开关。关闭开关时仅移除 Tbrain 自身的 Hook 配置块，不影响其他插件。

| Agent | 开启后生效方式 |
|---|---|
| Claude Code | 新开会话生效 |
| Codex | 重开 Codex；首次接入需在 Codex 中运行 `/hooks` 信任 |
| Antigravity | 下一轮新会话生效 |
| Pi | 新开会话或执行 `/reload` |
| DSH | 完整退出并重开 |

### 3. 添加项目

进入桌面端 **项目** 页，点击 **新增项目** 并选择你的代码仓库根目录。此后在该目录下开启的 Agent 会话都会归入该项目，记忆默认保存在 `D:\TbrainMemory\<项目 ID>`（例如项目 `Tbrain` 对应 `D:\TbrainMemory\tbrain`，可在设置中修改）。

### 4. 日常使用与常用命令

常规开发中不需要手动干预：Hook 会在新会话启动和上下文压缩后注入当前的项目硬约束，之后只在规则变化时提示变化；历史原话不主动推送，由 Agent 按需搜索。需要主动检索或纠偏时，运行以下命令：

```powershell
# 对应下方源码构建目录；项目 ID、会话路径和原话请替换为实际值
$tbrain = "$env:LOCALAPPDATA\tbrain-cargo-target\release\tbrain.exe"

# 跨会话搜索原话与长期规则
& $tbrain search --project Tbrain --query "推送阈值"

# 按 search 返回的相对路径或会话 ID 与块编号展开完整上下文
& $tbrain read   --project Tbrain --target "sessions/2026-12-08_example.md" --around-block U12

# 用户提出、修改或取消长期要求时记录，立即生效（--host-key 见本会话 Tbrain 提示；规格见 docs/MEMORY_RULES.md）
& $tbrain flag   --project Tbrain --host-key "codex:<会话 ID>" --op add --level constraint --scope project --title "禁止外部 API" --quote "禁止使用任何外部 API"
& $tbrain flag   --project Tbrain --host-key "codex:<会话 ID>" --op supersede --target R1 --base-version 1 --title "仅放开地图 API" --quote "可以使用地图 API"

# 查看当前生效的长期规则及其原话
& $tbrain rules  --project Tbrain
```

---

## Architecture | 技术架构

### 技术栈

| 层级 | 技术 |
|---|---|
| 核心引擎与 CLI | Rust（workspace：`tbrain-core`、`tbrain-cli`） |
| 检索算法 | 纯 Rust BM25，以单条消息为单位，中文按相邻双字切分；可选的本地向量模型只在一个词都搜不到时兜底 |
| 桌面工作台 | Tauri 2 + 原生 HTML / CSS / JavaScript |
| 本地存储 | Markdown 原始底稿（`sessions/`）+ JSON 状态元数据（`state/`） |

### 系统架构

![Tbrain 本地记忆闭环架构](docs/figures/architecture.png)

Tbrain 默认在本地存储、检索和校验证据，不额外调用外部大模型。注入或检索到的内容会进入宿主 Agent 的上下文；若宿主使用云端模型，这部分内容可能发送到云端。搜索以单条消息为单位，先放你的原话，再用剩下的篇幅放助手的回复，并写明命中几条、显示几条（见 [docs/SEARCH.md](docs/SEARCH.md)）。`tbrain flag` 把每次规则变化作为一条决定记录写进会话的变更区，`state/index_meta.json` 是由这些记录回放得到的当前规则；索引删掉或写坏了，会自动从会话文件重建。

---

## Project Structure | 项目结构

```text
Tbrain/
├── AGENTS.md              # 开发入口，指向 agent.md 和 rules.md
├── bench/                 # 评测脚本、样本清单和运行说明
├── crates/
│   ├── tbrain-core/       # 存储、BM25 检索、规则写入与回放、Hook 注入
│   ├── tbrain-cli/        # tbrain.exe：Agent Hook 入口与命令行工具
│   └── tbrain-desktop/    # tbrain-desktop.exe：Tauri 2 桌面工作台
├── docs/
│   ├── MEMORY_RULES.md    # 规则与记录的行为规格；SEARCH / TIMELINE / VECTOR 同理
│   ├── BENCHMARKS.md      # 完整评测、消融与审计记录
│   ├── eval/              # 冻结评测汇总数据（v24_summary.json）
│   └── figures/           # README 与评测图表及生成脚本（make_figures.py）
├── scripts/
│   └── release.ps1        # 测试、构建、签名安装包与发版脚本
└── LICENSE                # Apache-2.0 协议
```

开发前请阅读[技术路线](agent.md)与[开发及验收规则](rules.md)。

<a id="build-from-source"></a>

### 从源码构建

在已配置 Rust 和 Tauri 2 构建环境的 Windows 上，从仓库根目录执行：

```powershell
# 本地测试与 Release 构建
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

构建不会更新已安装的程序，也不会发布 GitHub Release。**启动桌面端可能把已接入的 Hook 指向同目录下的 `tbrain.exe`**，请在现有任务结束后再切换：

```powershell
& "$env:CARGO_TARGET_DIR\release\tbrain-desktop.exe"
```

<details>
<summary><strong>维护者：构建安装包与发布</strong></summary>

发布新版本时，先修改根目录 `Cargo.toml` 中的 `version`，再运行：

```powershell
# 仅构建与签名
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明"

# 构建并发布到 GitHub Release
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明" -Publish
```

安装包使用 `%USERPROFILE%\.tauri\tbrain-updater.key` 签名，公钥写在 `crates/tbrain-desktop/tauri.conf.json`。请妥善备份私钥，丢失后已安装客户端将无法校验后续更新包。

</details>

---

## Roadmap | 开发计划

目标是让用户少重复要求，让已经纠正的问题少复发。以下是研究与验证计划，不是已交付功能：

- [ ] **验证跨会话证据组合**：区分消息时间与事件时间，检查新旧决定冲突时能否找全证据、识别现行要求。
- [ ] **评估原话渐进式披露**：在相同上下文预算下对比准确率、旧决定回流和额外开销，未证明有效前不采用。

- [ ] **扩充真实回放评测（最高优先级）**：`bench/replay_flag_eval.py` 让全新的 Agent 处理真实用户消息，检查它是否正确记录规则；扩充场景、覆盖更多宿主，并对比“有无 Tbrain”的接手效果。
- [ ] **补跑 V2 架构的 LongMemEval_S 公开基准**：在纯 Rust V2 引擎上完成 LongMemEval_S 评测并公开结果（早期 0.7.x Python 版成绩不混入 V2）。
- [ ] **扩充独立评测集**：将真实工程回放扩充至至少 100 个去重干净探针，并引入第三方编写的防污染非数字语义篡改场景。

---

## FAQ | 常见问题

**Q：旧版 `0.7.x` 会自动升级到 V2 吗？**

A：不会。V2 是纯 Rust 完全重写，安装路径与程序标识均独立，也不读取 0.7.x 知识库。旧版可直接卸载；若本机 PATH 仍指向旧版 `tbrain`，调用 V2 命令行请使用 `& "$env:LOCALAPPDATA\Tbrain\tbrain.exe"`。

**Q：Dreaming 夜间整理去哪了？**

A：2.7 起已移除。V2.4 消融实验显示，开启 Dreaming 一次全量整理约耗费 254 万 tokens，但在 100 题配对问答中未带来净收益（详见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md#5-dreaming-夜间整理消融实验)）；模型二次加工原话还会带来语义漂移。现在规则由正在工作的 Agent 通过 `tbrain flag` 引用你的原话记录，立即生效，不需要后台模型，也不需要你审批。

**Q：Windows 上运行安装包报 `Error writing temporary file` 怎么办？**

A：⚠️ 这是系统开启“Beta 版：使用 Unicode UTF-8 提供全球语言支持”（代码页 65001）时，安装包位于含中文路径下触发的 NSIS 已知问题。将安装包移至纯英文路径（例如 `Downloads` 文件夹）再运行即可，应用内自动更新不受影响。

---

## License | 开源协议

本项目采用 [Apache-2.0](LICENSE) 协议开源。

---

如果这个项目对你的日常开发有帮助，欢迎给它一个 Star。
