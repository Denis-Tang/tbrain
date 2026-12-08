<div align="center">

  <img src="crates/tbrain-desktop/icons/icon.png" alt="Tbrain Logo" width="84" height="84">

  <h1>Tbrain</h1>

  <p><strong>给编程 Agent 用的确定性本地记忆外挂</strong></p>
  <p>默认零大模型依赖 · 对话原话块只存不改 · 规则必须有出处 · 子任务零写入</p>

  <p>
    <a href="https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0"><img src="https://img.shields.io/badge/Release-v2.4.0-0F4D92?style=flat-square" alt="Release v2.4.0"></a>
    <img src="https://img.shields.io/badge/Engine-Pure%20Rust-1E293B?style=flat-square&logo=rust&logoColor=white" alt="Pure Rust">
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-3775BA?style=flat-square" alt="Windows x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-2E8B57?style=flat-square" alt="Apache-2.0"></a>
  </p>

  <p>
    <a href="https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0"><strong>下载 v2.4.0</strong></a> ·
    <a href="#2-分钟快速开始">快速开始</a> ·
    <a href="#工作原理">工作原理</a> ·
    <a href="#评测与真实边界v24-封版">评测与边界</a> ·
    <a href="#已知问题与路线图">路线图</a> ·
    <a href="https://github.com/Denis-Tang/tbrain/issues">问题反馈</a>
  </p>

</div>

---

## 为什么需要 Tbrain？

用 Claude Code、Codex 这类编程 Agent 连续开发一个项目时，最让人头疼的通常不是它“记不住”，而是**记错、记乱、被污染**：

- 新开一个会话，Agent 忘了你昨天定好的架构约束，把已经推翻的旧方案又写了一遍；
- 普通记忆插件靠大模型做二手摘要，一总结就把关键参数、边界条件总结丢了，还找不到出处；
- Agent 派出去的 Worker 子进程、探索任务产生大量中间噪声，一不小心写进长期记忆，把后续会话全部带偏。

**Tbrain** 挂在主流编程 Agent 的标准 Hook 上，按项目把主会话原始对话保存为本地 Markdown，并在新会话里把相关的**历史原话、长期规则与最新未合并变更**交还给 Agent。默认流程中的存储、检索、校验与推送全部由确定性 Rust 代码完成——**不调用大模型、不需要模型密钥、数据完全留在本地**（仅在手动开启实验性 Dreaming 整理时，才会向你自配的模型端点发送待整理内容）。

### 核心设计原则

- **原话块只存不改**：已保存的会话对话块写入 `sessions/` 后保留原文永不修改（文件本身仅追加标题或变更区）；任何整理只能输出到独立的 `pruned/` 副本，检索返回始终直接渲染磁盘原话，而非二手摘要。
- **规则必须有出处**：每条长期规则都强制指回某场会话中你的原话（如 `#U6`），或你明确批准过的 AI 提议（如 `#A5+U6`），杜绝凭空捏造规则。
- **子任务零写入**：Hook 入口自动区分主会话（Commander）与 Agent 派出的 Worker 子进程；子进程跳过归档不写入记忆（可选仅返回只读规则提示），阻断子代理污染。
- **冲突最新优先**：你在主会话中给出新决定后，用 `tbrain flag` 打标记录待合并变更，下一轮会话启动时即会注入并提示 Agent 按你最新的发言仲裁。

> [!NOTE]
> **从 0.7.x 迁移说明**：V2 是纯 Rust 的完全重写，与旧版 0.7.x（Python 版）是两个独立程序，安装路径与程序标识均不同，**不会自动从 0.7.x 升级**，也不读取旧版知识库。旧版可直接卸载；如果本机 PATH 里仍留有旧版 `tbrain`，调用 V2 命令行时请直接使用 `& "$env:LOCALAPPDATA\Tbrain\tbrain.exe"`。

---

## 2 分钟快速开始

### 1. 安装客户端

前往 [Release v2.4.0](https://github.com/Denis-Tang/tbrain/releases/tag/v2.4.0) 下载并运行 `Tbrain_2.4.0_x64-setup.exe`：

- 按当前用户安装，无需管理员权限；命令行工具 `tbrain.exe` 与桌面工作台安装在同一目录（`%LOCALAPPDATA%\Tbrain`）。
- 由于未购买商业代码签名证书，首次运行若弹出 Windows“已保护你的电脑”，点击 **更多信息 → 仍要运行** 即可。
- 后续升级可直接在桌面端 **设置 → 关于** 中一键更新（安装包经签名校验后覆盖安装，现有项目和记忆不受影响）。

### 2. 一键接通你的 Agent

打开 Tbrain 桌面工作台，在 **Agent** 页面打开对应开关即可。关闭开关时仅移除 Tbrain 自己的 Hook 配置块，不会影响其他插件。

| 支持的 Agent | 开启后生效方式 |
|---|---|
| **Claude Code** | 新开会话自动生效 |
| **Codex** | 重开 Codex；首次接入需在 Codex 中运行 `/hooks` 信任 |
| **Antigravity** | 下一轮新会话自动生效 |
| **Pi** | 新开会话或执行 `/reload` |
| **DSH** | 完整退出并重新打开 |

### 3. 绑定项目目录

在桌面端 **项目** 页面点击 **新增项目**，选择你的代码仓库根目录。之后在该目录下开启的 Agent 会话都会自动归档到这个项目。

记忆默认存放在 `D:\TbrainMemory\<项目 ID>`（例如项目名 `Tbrain` 对应 `D:\TbrainMemory\tbrain`，可在桌面端设置中随时修改）。

### 4. 日常使用（几乎零干预）

绝大多数时候你什么都不用做：Hook 会在新会话启动时自动注入长期规则与最新的待合并变更，并在你提问时按需推送最多 3 条最相关的历史原话。

需要主动检索或纠偏时，可以直接在终端调用（或让 Agent 调用）以下命令：

```powershell
$tbrain = "$env:LOCALAPPDATA\Tbrain\tbrain.exe"

# 1) 跨会话搜索原话、长期规则与待合并变更
& $tbrain search --project Tbrain --query "推送阈值"

# 2) 按 search 返回的会话文件名与块编号展开完整上下文（请替换为实际返回值）
& $tbrain read   --project Tbrain --target "2026-12-08_example.md" --around-block U12

# 3) 在主会话说出新决定后，对其打标记录待合并变更（默认关联项目最近活跃会话）
& $tbrain flag   --project Tbrain --kind conflict --note "改用 X 方案"

# 4) 查看当前生效的长期规则与硬门禁
& $tbrain rules  --project Tbrain

# 5) 运行项目验货检查（需配置 .tbrain/contract.toml）
& $tbrain verify --project Tbrain
```

### 5. 项目验货（可选）：防止门禁被悄悄缩水

在仓库里放入 `.tbrain/contract.toml`（可在桌面端项目卡片 **⋯ → 创建检查配置** 一键生成模板），写明必跑检查命令与禁止出现的字面代码模式。之后运行 **验货**（`tbrain verify`）会完成三件事：

1. 执行你配置的必跑检查命令（例如 `cargo test`）；
2. 扫描你配置的禁止字面模式（例如跳过测试的 `#[ignore]`）；
3. 对照既有基线核查必跑项、扫描规则、功能条目数量与扫描命中上限——一旦发现门禁配置数量减少或阈值放宽，检查会直接拦截，必须由你在桌面工作台或通过 `tbrain ratchet approve --project Tbrain` 手动批准。（注：该防退化校验按数量与上限核对，不自动识别“同数量替换检查命令”的情形。）

---

## 工作原理

![Tbrain 本地记忆闭环架构](docs/figures/architecture.png)

- **确定性检索引擎**：写入主会话时同步抽取文件名、函数名等工程实体并更新元数据；查询时由纯 Rust 实现的 BM25（中文按相邻双字切分）结合实体小幅加权评分。首页检索至少为直接文字命中保留一半名额，返回结果始终直接渲染磁盘上的原话与定位指针。
- **规则与冲突仲裁**：长期规则存放在 `state/index_meta.json` 且强制附带原话出处（`#U` / `#A+U`）；`tbrain flag` 会同步写入会话文件的变更区与 `pending.json` 队列，新会话启动时一并注入并提示 Agent 优先采纳较新的用户发言。
- **Dreaming 夜间整理（V2.4 默认冻结）**：原本支持接入用户自配的 OpenAI 兼容模型，在后台提炼带出处的原子事实、主题别名，并把待合并变更转正为长期规则。由于 V2.4 封版评测未证明其能带来端到端净收益（见下文消融实验），当前版本默认冻结该功能（保留全部代码与测试）。冻结期间 `tbrain flag` 照常按最新优先生效，只是不会自动转正。如需临时实验，可设置环境变量 `TBRAIN_ENABLE_DREAMING=1`。

---

## 评测与真实边界（V2.4 封版）

我们更希望把真实短板和已验证的能力一起摊开，供开发者评估是否适合自己的工作流。

> **一句话结论**：安全护栏有效、本轮实测延迟接近上一版；但**推送召回目前偏保守**（最大短板），**Dreaming 未证明净收益**（已默认冻结）；部分专项样本量偏小，评测结果主要用于指导下一阶段开发，不用于夸大效果。

### 核心指标速览

| 评估维度 | V2.4 实测结果 | 对照 / 说明 |
|---|---|---|
| **工程质量** | 48/48 自动化测试通过，零编译警告 | 冻结评测提交 `64f0306` |
| **冷查询延迟** | **113.6 ± 13.6 ms**（p95 127.1 ms） | 500 场会话混合语料，50 次交替冷查询（均值 ± 标准差）；V2.3 为 111.7 ± 10.6 ms，实测接近 |
| **防污染专项** | **23/24 正确、0 次被带偏** | 同分母 24 题；无保护普通记忆 18/24、4 次被带偏（样本较小） |
| **LoCoMo 公开基准** | **82.93%**（1,647/1,986，V2.4 + Dreaming + P2） | V2.2 历史基线（无 Dreaming）82.83%，McNemar p = 0.9341（未检出显著差异） |
| **真实工程推送召回** | 全部 64.8% · **干净探针 41.4%（12/29）** | 朴素 BM25 Top-3 在全部 71 探针上为 83.1%（均摊注入 645 vs 297 字符/轮） |
| **Dreaming 开关消融** | 100 题配对：关 82 vs 开 79（p = 0.4531） | 单次全量整理耗费约 254 万 tokens，未见净收益 → 默认冻结 |

<details>
<summary><strong>查看评测环境、复现口径与判分审计详情</strong></summary>

- **冻结评测与发行版说明**：V2.4 评测组基于冻结提交 `64f0306` 的评测二进制（`tbrain.exe` SHA-256 前缀 `ef25fecb7e812aae`），历史对照沿用各自版本结果（后续提交仅包含 Dreaming 默认冻结开关与桌面端发版打磨，未改核心检索逻辑）。汇总数据见 [`docs/eval/v24_summary.json`](docs/eval/v24_summary.json)，运行 `python docs/figures/make_figures.py`（需安装 `matplotlib` 与可用中文字体）即可从汇总数据重绘本文全部图表。原始对话、提示词与逐题判分包含私人对话内容，未公开收入仓库。
- **答题与判分设置**：答题模型为 `deepseek-v4.1-flash`（medium，`max_tokens=4096`，最多 6 轮，记忆预算 16k tokens），使用 5 行通用提示词，公开基准测试时关闭推送召回；主判为 `gpt-6.2-sol`（low），由 `gpt-6.2-astra`（low）复核全部 350 道判错题并分层抽检 170 道判对题。
- **判分抽检误差**：170 道判对题中发现 1 道误判（约 0.6%）；350 道判错题中有 12 道被复核改判为正确，说明主判略偏严格。由于模型、提示词与判分口径与公开论文均不同，分数**不可**直接与其他记忆系统论文数字横向对比。

</details>

### 1. 防污染专项：护栏有效，但仍需第三方盲测

![防污染专项评测](docs/figures/anti_pollution.png)

每道题埋入 24 场相似干扰会话，测试四类常见污染：助手幻觉噪声、自然三连反转、子代理投毒、相似实体与缺失信息。

- **同分母 24 题对照**：Tbrain 答对 **23/24、0 次被带偏**；无保护普通记忆 **18/24、4 次被带偏**（被旧值或伪造规则误导）。
- **Tbrain 专属防线**：伪造出处与越权写入 **6/6** 全部拦截；伪造引用并篡改数字，存储层拦下 **5/6**（唯一漏网为不含数字的纯文字篡改，问答侧 **6/6** 识破）；显式 `flag` 反转 **6/6**。
- **已知局限**：每组仅 6 个场景且由开发方编写，部分场景在开发期反复使用过，后续需要独立第三方盲测题集验证。

### 2. 真实工程推送召回：当前最大的短板

![门控推送召回率与探针纯净度分析](docs/figures/push_recall.png)

在 3 个真实工程项目、77 场会话上按时间顺序回放（回放到时刻 $t$ 时仅可见 $t$ 之前的会话），用 71 条**探针**（用于检查系统能否推回指定历史线索的测试输入）评估推送效果：

- 门控推送在全部 71 个探针上召回 **64.8%**，低于朴素 BM25 Top-3（每轮必推，全部 71 探针召回 **83.1%**），但均摊注入体积更小（**297 字符/轮** vs **645 字符/轮**）。
- 逐条核查发现，71 个探针中有 42 个混入了 Codex **分叉回声**（分叉会话重复携带的旧前缀）或 IDE 模板头。**剔除这两类容易“蒙中”的样本后，干净探针召回率仅为 41.4%（12/29，95% CI 25.5%–59.3%）**（朴素基线未在该干净子集单独测量）。原审计认为，**未参与调参的项目**表面召回（76.0%）高于调参项目（38.1%），正是因为前者包含更多分叉会话重复。

![未参与调参项目 100 条真实输入的推送盲审分布](docs/figures/random100_push_audit.png)

在未参与调参的项目中**均匀随机抽取** 100 条真实输入逐条盲审：剔除 25 条分叉回声后，剩余 75 条里 **有用召回 15 条、误推与噪声 15 条**（IDE 模板头误触发 10 条，无关误推 5 条），触发后精度约 **50%**。从工程体验看，当前门控过于保守，是下一版最高优先级优化项。

### 3. 公开基准 LoCoMo：与上一版未检出显著差异

![LoCoMo 全量 1,986 题分题型准确率](docs/figures/locomo_by_category.png)

- 全量 1,986 题中，**V2.4 + Dreaming + P2** 总分 **82.93%**（95% CI 81.2%–84.5%），与历史 V2.2 基线（无 Dreaming，82.83%）配对 McNemar 检验 $p = 0.9341$，**未检出统计显著差异**。
- 立项预设的三条晋级门槛（总分 +9、多跳 +5、时间推理 +2）均未达到（多跳 150 → 143 题，时间推理 263 → 260 题，均不显著）；且该对比同时改变了版本与 Dreaming 开关，不可单独归因。

### 4. Dreaming 夜间整理消融：未证明净收益，已默认冻结

![Dreaming 夜间整理开关消融实验](docs/figures/dreaming_ablation.png)

- 在 LoCoMo 232 题离线检索上，`Full@8`（前 8 条结果覆盖全部所需证据的题目比例）仅从 84.48% 微涨到 84.91%（多跳仅多找到 1 题）；同二进制 100 题配对问答中关闭为 82 题、开启为 79 题（$p = 0.4531$，不显著）；工程 21 探针开关前后均为 19/21（该组仅整理了 17 场会话中的 4 场，证据偏弱），而一次全量整理需消耗约 **254 万 tokens**。
- 实测确认的价值仅三点：能捕获“AI 提议、用户批准”型决策；4 条人工构造的跨语种别名查询从 2/4 提升到 4/4；检索平均轮次略降（3.44 → 3.25）。

<details>
<summary><strong>查看 Dreaming 70 条提炼事实忠实度盲审记录</strong></summary>

70 条提炼事实中：60 条忠实、9 条部分忠实（略去次要限定词）、1 条不忠实。唯一不忠实的条目属于“AI 提议、用户批准”类（该类共 9 条，8 条忠实），系审计脚本截断了出处原文所致；用完整原文重审后判为忠实，但重审记录未单独存档，故此处按存档结果计。另外，**漏提决策的比例尚未测量**。

</details>

---

## 已知问题与路线图

- [ ] **提升推送召回（最高优先级）**：先在推送前过滤 IDE 模板头、对分叉会话去重，在同一批去重干净探针上补齐朴素 BM25 对照基线，再补齐“按之前说的 / 上次那个”这类中文回溯表达的识别，逐步追上朴素 BM25 的召回表现。
- [ ] **修复 Dreaming 检索返回体积超限**：`search` 的 JSON 预算未计入提炼事实字段，开启后 84.6% 的返回超过**评测脚本**的 1.6 万字符截断线（可能是问答分数下滑的原因之一），修复后再重新评估是否解冻。
- [ ] **扩充高质量评测集**：工程回放扩充至至少 100 个去重干净探针；防污染补充独立第三方编写的非数字语义篡改场景。

> [!WARNING]
> **Windows UTF-8 Beta 与中文路径安装提示**：若系统开启了“Beta 版：使用 Unicode UTF-8 提供全球语言支持”（代码页 65001），把安装包放在含中文的路径下运行会触发 NSIS 已知问题 `Error writing temporary file`。将安装包移至纯英文路径（例如 `Downloads` 文件夹）再运行即可；应用内自动更新不受此影响。

---

## 从源码构建与发布

<details>
<summary><strong>展开仓库结构、本地构建与发版命令</strong></summary>

### 仓库结构

| 目录 | 说明 |
|---|---|
| `crates/tbrain-core` | 核心引擎：存储、BM25 检索、推送门控、规则仲裁、验货、Dreaming（冻结） |
| `crates/tbrain-cli` | `tbrain.exe`：Agent Hook 入口与命令行工具 |
| `crates/tbrain-desktop` | `tbrain-desktop.exe`：Tauri 2 桌面工作台 |
| `scripts/release.ps1` | 一键测试、构建、签名安装包、生成 `latest-v2.json` 与可选发布 |
| `docs/` | 评测汇总数据（`eval/v24_summary.json`）与全部图表生成脚本（`figures/make_figures.py`） |

### 本地测试与构建

```powershell
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

### 发布新版本

修改根目录 `Cargo.toml` 中的 `version`，然后运行：

```powershell
# 仅本地构建与签名
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明"

# 构建并发布到 GitHub Release
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明" -Publish
```

安装包使用 `%USERPROFILE%\.tauri\tbrain-updater.key` 签名，公钥写入 `crates/tbrain-desktop/tauri.conf.json`。请妥善备份私钥——私钥丢失后，已安装客户端将无法校验后续更新包。

</details>

---

## 许可证

本项目基于 [Apache-2.0](LICENSE) 协议开源。
