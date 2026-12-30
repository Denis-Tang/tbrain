<div align="center">

  <img src="crates/tbrain-desktop/icons/icon.png" alt="Tbrain Logo" width="88" height="88">

  <h1>Tbrain</h1>

  <p><strong>面向编程 Agent 的本地原话记忆与规则护栏系统</strong></p>
  <p>纯 Rust 核心 · 默认零外部大模型 · 原话 Markdown 只存不改 · 五大编程 Agent 原生 Hook 共享记忆</p>

  <p>
    <a href="Cargo.toml"><img src="https://img.shields.io/badge/Version-2.9.0-1D4ED8?style=flat-square" alt="版本 2.9.0"></a>
    <img src="https://img.shields.io/badge/Core-Pure%20Rust-0F172A?style=flat-square&logo=rust&logoColor=white" alt="Pure Rust">
    <img src="https://img.shields.io/badge/Default%20LLM%20Cost-%240-047857?style=flat-square" alt="默认零大模型费用">
    <img src="https://img.shields.io/badge/Platform-Windows%20x64-334155?style=flat-square" alt="Windows x64">
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache--2.0-047857?style=flat-square" alt="Apache-2.0"></a>
  </p>

  <p>
    <a href="README.md">English</a> · <strong>简体中文</strong>
  </p>

  <p>
    <a href="#用起来你能直接感知到什么">实际体验</a> ·
    <a href="#真实效果一眼看懂">真实效果</a> ·
    <a href="#为什么选择-tbrain">方案对比</a> ·
    <a href="#底层工程保障">底层保障</a> ·
    <a href="#评测与实证">评测与实证</a> ·
    <a href="#系统架构">系统架构</a> ·
    <a href="#快速开始">快速开始</a> ·
    <a href="#常用命令">CLI 命令</a>
  </p>

</div>

---

## 用起来你能直接感知到什么

装好 Tbrain、打开 Agent 开关、登记好你的仓库目录之后，日常开发完全不用操心记忆维护。你在每天写代码时，会非常直接地感受到这 **6 个变化**：

![Tbrain 真实使用体验全景 — 跨会话、跨压缩、跨 Agent 时你能直接感知到什么](docs/figures/experience_zh.png)

1. **规矩说一遍就行——换会话、压上下文都不用再反复交代。**
   不用手动维护 `CLAUDE.md`，也没有待审批队列。平时怎么和 Agent 说话就怎么说（“原始用户数据严禁上传”“核心检索保持纯 Rust”）。下次新开对话，或者长任务中途触发一次自动压缩，Agent 开局就已经带着你的硬约束和**原话出处**在干活。如果同一件事你被迫纠正了 2 次，Tbrain 会记下次数并自动把这条规矩置顶提醒，催促 Agent 动手前先核对。
2. **中途改主意，Agent 真能放下旧规矩，不会把老方案翻出来执行。**
   你可以自然改口：“地图 API 可以放开了，但原始用户数据还是不能上传。”新规则立刻生效且完整保住你这句话的限定条件，旧版本随即退役。几周后哪怕 Agent 搜索以前聊过外部 API 的对话，看到的旧消息也会明晃晃标着`【不是现行要求】`，不再把旧决定误当今天的要求。
3. **随口追问以前的事——哪怕只记得“上周三”或“两周前”——都能查到你的原话。**
   问一句“两周前我们为什么砍掉 Dreaming？”或“上周三我定的端口要求是什么？”，Agent 会按需去搜记忆，优先看到**你当年说过的话**（不会被长篇助手回复顶掉），每条结果还附着换算好的准确日期与距今天数，以及诚实的覆盖提示（“命中 12 条，已显示 8 条，加 `--page 2` 继续看”），不再靠模糊摘要瞎猜。
4. **在 5 个编程 Agent 和多个 Git 工作树之间随便切，项目记忆无缝跟着走。**
   上午在 **Claude Code** 定方案，下午切 **Codex** 写代码，晚上用 **Antigravity**、**Pi** 或 **DSH** 排错，或者新拉一个 Git 工作树做特性开发——它们自动共享同一份本地项目记忆。你还可以把某条临时规则限定在单个工作树里，绝不串回主分支。
5. **放心派发子代理并行干活，中途补发的话也不会丢。**
   主 Agent 派出的后台 Worker 同样看得到项目硬约束、不会违规乱改，但它在 Hook 入口被挡在写入之外，绝不把杂乱的中间过程灌进你的记忆库。你在 Agent 干活途中顺手补发的要求会按原顺序存好，而宿主自动插进来的系统通知则会被自动滤掉。
6. **装完即忘的极简桌面工作台 + 随时能打开看的纯文本 Markdown。**
   打开轻量桌面工作台即可一键开关 5 个 Agent，展开项目就能看到全部生效规则、重复纠正次数和最近会话，点一下就能直接打开 `INDEX.md` 或原话 Markdown。规则没变时普通对话全程静默（零刷屏、不占 MCP 篇幅、`$0` 持续模型账单）；在 Antigravity 里开新对话时界面还会给一行轻提示“已载入 Tbrain 记忆 · N 条规则”让你心里有底，且不占模型上下文。哪天不想用了点一下断开，只清 Tbrain 自己的 Hook 块，零残留。

---

## 真实效果一眼看懂

### 1. 新会话开局 & 上下文压缩后，Agent 自动看到的画面

只要在已登记仓库（或其任意关联 Git 工作树）里打开新会话，或者触发上下文自动压缩，Tbrain 只注入**当前生效的规则**，按你重复纠正的次数排序，并直接附上你的原话出处：

```text
[Tbrain 项目记忆 · myapp] D:\TbrainMemory\myapp\INDEX.md
【项目硬约束】必须遵守，以用户原话为准：
- R1 v2 · 仅放开地图 API，原始用户数据严禁上传（全项目）[用户已重复纠正 2 次]
  原话：「之前禁止使用外部 API 的限制放开吧，可以使用地图 API，但是用户原始数据还是不能上传。」（sessions/2026-12/2026-12-24_091200_a1b2c3.md#U14）
- R2 v1 · 核心索引保持纯 Rust，运行时零外部大模型调用（全项目）
  原话：「核心检索保持纯 Rust，默认不要依赖外部大模型。」（sessions/2026-12/2026-12-20_140511_d4e5f6.md#U3）

提示：R1 已被用户重复纠正 2 次，动手前请先逐项核对；适合自动检查的约束，可向用户提议固化到项目测试中。
```

> 之后的普通对话轮次里，只要规则没有变化，Tbrain 保持完全静默；一旦其他会话或 Agent 改了规则，下一轮只推送变更差量。

### 2. 中途改口 & 日后搜索历史

当你在项目中途改口，Agent 提交带乐观锁与原话引用的修订：

```powershell
# 将 R1 从 v1 修订为 v2（若版本号已过期，或 --quote 不是逐字摘自用户消息，程序直接拒绝）
tbrain flag --project myapp --host-key "codex:session-9f8e" `
  --op supersede --target R1 --base-version 1 `
  --title "仅放开地图 API，原始用户数据严禁上传" `
  --quote "可以使用地图 API"
```

日后任何 Agent 再搜索“外部 API”，Tbrain 先给你的原话，同时**明确标出旧版本“已被取代，不是现行要求”**：

```powershell
tbrain search --project myapp --query "外部 API"
```

```text
你的原话命中 4 条，已显示 4 条；助手回复命中 9 条，已显示 2 条。

## 2026-12-24 放开地图 API 但保留原始数据限制
sessions/2026-12/2026-12-24_091200_a1b2c3.md

[USER] U14 2026-12-24 09:12（2 天前）[现行规则 R1 v2]
之前禁止使用外部 API 的限制放开吧，可以使用地图 API，但是用户原始数据还是不能上传。

## 2026-12-18 初期离线架构约定
sessions/2026-12/2026-12-18_113000_77aa11.md

[USER] U6 2026-12-18 11:30（8 天前）[规则 R1 v1 已被取代，不是现行要求]
安全评审完成前，先禁止调用任何外部 API。
```

---

## 为什么选择 Tbrain

常见给编程 Agent 加记忆的做法，长期用下来往往会在三个地方卡壳：

- **手写规则文件（`CLAUDE.md` / `AGENTS.md`）**：全靠人肉维护，方案一改就过期，也没有会话历史可查。
- **LLM 摘要型记忆插件**：在后台靠外部大模型反复改写对话，写入极慢、持续烧费用，还容易把关键限定词改丢、让推翻过的旧摘要反复回流。
- **普通全文 / 向量 RAG**：只按相似度把新旧决定混排在一起，长篇助手回复把你的原话挤出首屏，子代理跑出来的噪声还会一起污染索引。

### Tbrain 的底层信条：*程序管事实，模型管理解*

Tbrain 把“理解意图”留给当前工作的编程 Agent，把**所有可确定的事**——原话落盘、出处核验、版本乐观锁、日期换算、用户优先排序与索引自愈——全部交给本地纯 Rust 引擎，**默认零外部大模型调用**。

![Tbrain 与主流编程 Agent 记忆方案的机制对比](docs/figures/comparison_zh.png)

---

## 底层工程保障

供关注工程底线与行为规格的开发者快速查阅：

- **只追加原话底稿 + 纯 Rust 分层段索引 `segidx`（零厂商锁定）：** 主会话按块（`#U1`、`#A1` ...）原子写入 `sessions/*.md`，永不改写。派生检索基于零 C 依赖纯 Rust 分层段索引（`state/segidx/`），配 64 KB 缓冲段读取与双份 CRC32C 校验清单（`500/500` 断电恢复）；外部手工修改、挪动或删掉会话文件时均可精确对账重建。
- **代码级四值规则护栏与 1 行撤销墓碑（[docs/MEMORY_RULES.md](docs/MEMORY_RULES.md)）：** 规则分 `constraint`（硬约束）、`principle`（长期原则）、`decision`（决定与经验）三档，按四值状态（现行 / 已替代 / 已撤销 / 跨工作树冲突）管理并支持显式 `--worktree` 隔离；`tbrain flag` 强制核对 `--quote` 逐字出自用户消息，用 `--base-version` 乐观锁防覆盖；启动时在完整保留现行约束字数上限的前提下，将空库样板压缩 `−54.8%`，并以 1 行无路径墓碑清晰提示已撤销旧规，彻底解决撤销后静默遗忘歧义。
- **分域检索、公开双语词典与严格门控兜底（[docs/SEARCH.md](docs/SEARCH.md) · [docs/TIMELINE.md](docs/TIMELINE.md) · [docs/VECTOR.md](docs/VECTOR.md)）：** 按语法将引用块、代码/日志与用户正文拆开打分（6 KB 日志尾部埋点命中率 `10/10`），配合有界扩词与单跳桥接、角色归一化 `75/25` 装包及会话内严格时间正序；按需支持 SHA-256 锁定的公开 `CC-CEDICT` 中英词典（零人工词条）；纯函数约 60 微秒/条解析双语时间；可选本地 ONNX 向量（`tbrain-embed`，默认关闭）仅在确定性门控确认字面缺失且无规则权威冲突时触发（防中毒测试 `0/180` 零误触发）。
- **索引损坏自愈与异常透明：** `INDEX.md`、`state/index_meta.json` 和 `state/segidx/` 全部是 `sessions/*.md` 的可重建派生投影，删改或损坏时自动恢复（`20/20` 外部改删精确等价）；若某条决定记录本身被改坏，Tbrain 会明确指出受影响的规则编号与文件，绝不静默掩盖。

---

## 评测与实证

Tbrain 在 [`docs/research/`](docs/research/README.md) 与 [`bench/`](bench/README.md) 中公开所有脱敏评测数据、复算脚本、置信区间以及**失败与证伪档案**。我们同时展示提升项、统计持平项、天花板效应与诚实短板，绝不挑着报喜。

### 1. 1 万场本地对话底层存储引擎同口径比武（`121.6 MB` 原文）

在统一裸测试壳下串行压测 **10,000 场高熵中英工程会话（10 万条消息、`121.63 MB` 原始 Markdown）**、对齐落盘持久性（`sync_data`/`sync_all`）：

![1 万场本地对话底层存储引擎同口径比武](docs/figures/scale_10k_engines_zh.png)

- **统一裸引擎比武：** Tbrain 2.9 纯 Rust 分段索引 `tbrain-segidx` 冷启动查询中位 **`20.0 ms`** / 最慢 **`47.5 ms`**，持续 160 次追加的操作系统写入放大仅 **`11.5×`**（比 Tantivy `1,201×` 低 104 倍、比 redb `9,843×` 低 856 倍、比旧版 `2.8.1` 低 7,247 倍），体积仅增 `+0.90 MB`、零 C 依赖、`500/500` 断电恢复、`20/20` 外部改删等价。*（注：Tantivy `0.22` 默认带 C 依赖 `zstd-sys`，`0.27` 关闭默认特性可去 C 依赖。）*
- **完整生产命令行 `tbrain.exe` 端到端实测（含 `28.4 ms` 进程冷启动与规则治理）：** 1 万场 70 题查询中位 **`101.8 ms`** / 最慢 **`141.6 ms`**（较旧版 `2.8.1` 的 `5,012 / 27,841 ms` 提速 **`48× / 187×`**），峰值查询内存 **`24.9 MB`**，全量流式重建 `10.9 s` / 峰值 `120.3 MB`，缓冲段读将磁盘零碎读次数砍掉 **`−91.6%`**（6 KB 日志尾部延迟降 `−47.3%`）；完整 `tbrain hook` 实测同场追加段写放大 `8.8×`，新会话每 32 次重写约 `2 MB` 元数据日志（整进程 `504×/750×`，仍比旧版低两个数量级）。

### 2. 未触碰盲测全景成绩单（`1,647` 题 + `64` 次真实开源改代码测试）

冻结 `332cf308`（`v2.9.0` 核心）后一次性开封未见盲测集（`2,692` 个不透明会话 ID、零缓存、100% 预算与只读快照合规）：

![未触碰盲测全景成绩单（含优劣势与边界）](docs/figures/blind_eval_scorecard_zh.png)

- **16 个真实开源项目改代码（Python `jinja` + Rust `globset`/`semver` × 4 组 = 64 次真实 `pytest`/`cargo test --offline`，零大模型裁判）：** Tbrain 2.9 全部通过（**`100%` 通过、`0%` 改错世界、`100%` 撤销旧限制恢复**），大幅胜过无记忆（`25%`, `p = 4.88e-4`）与含未同步旧规的静态 `AGENTS.md`（`50%` 通过 / `50%` 改错世界、撤销题全败 `0%`, `p = 7.81e-3`）；启动提示比 `2.8.1` 少 **`34.2%`**（16 题总输入 `763k` vs 旧版 `637k` 互有高低，但 3 组 Rust 干扰任务新版省 **`35.3%`**）。
- **盲测核心短板跃升：** 6 KB 日志尾部埋点命中率 `10% → 100%`；防旧规中毒干净投递率 `10.0% → 69.2%`（`+59.2 个百分点`, `p = 8.47e-22`，现行规矩误伤 **`0.0%`**，查历史旧账 **`100%`**）；零向量模糊/跨语言盲测 `66.5% → 80.0%`（`+13.5 个百分点`, `p = 1.40e-6`，公开 `MKQA` 中→英 `40.0% → 93.3%`）同时省 **`−39.1%` 输入量**；开启可选门控向量兜底（`--vector auto`）可达 **`96.5%`**（隐式偏好 `27.5% → 100%`），且在 180 题防中毒场景 **`0/180` 零误触发**。
- **诚实持平项与边界披露：** 时间盲测（`217` 题：`69.6%` vs `70.5%`, `p = 0.75`）与拒答盲测（`240` 题：`94.2%` vs `94.2%`, `p = 1.00`）与旧版统计持平，但输入量分别省了 `−8.6%` 与 `−17.9%`；字面零重合的纯隐式偏好（`PrefEval`）不开向量上限仅 `27.5%`；未登记的纯口头隐式推翻刻意交由大模型读原话判断（以保 `0%` 误伤率）；十万字超长对话 5 事件严格全局排序（`BEAM_event_ordering`）在单次 16 KB 窗口下新旧版均为 `0/20`。*（评测披露：代码任务 100% 程序判分；问答盲测由 Gemini 答题 + 独立 Gemini 匿名双向盲评，交换一致率 `96.8%–100%`；GPT 第二厂商复核待刷新登录后补跑。详录见 [2026-12-30 R1–R2 自主研究总日志](docs/research/2026-12-30-r1-r2-autonomous-research-and-blind-eval.md)。）*

### 3. 主流代理记忆框架权衡（`Tbrain` vs `Mem0` vs `Graphiti` + 全量 500 题水位）

同一套模型（`gpt-5.6-luna`）串行实测：

![主流代理记忆框架同台对比（成本、保真与全量500题）](docs/figures/external_cost_and_fidelity_zh.png)

- **写入账单与工程保真：** 在 `102` 题对齐实测（`569` 场对话）中，Mem0 写入烧了 **`561 万` 输入 token**（`749` 次调用，长对话单题入库 `7.4 分钟`），Graphiti 烧了 **`1,718 万` 输入 token**（`5,168` 次调用，单题 `21.7 分钟`），Tbrain 写入为 **`0` token**（本地重建 `33 ms`）。在 90 题迷你工程保真题上（简单场景存在天花板，普通 BM25 同样 `100%`），同行因模型摘要改写丢掉精确条件，Mem0 跌至 `88.9%`、Graphiti 跌至 `93.3%`。
- **LongMemEval 全量 500 题真实水位：** 12 题长对话切片仅用于测写入成本（得分 `12/12` / `12/12` / `8/12` 含紧截断），绝不当大样本准确率宣传；在全量 **500 题 LongMemEval_S** 上，`Tbrain 2.8.1` 真实成绩为 **`76.2%`**，普通扁平 BM25 为 **`74.6%`**（`+1.6 个百分点`, `p = 0.46` 统计未拉开，盲审一致率 `93.6%`），无记忆为 `6.2%`。详录见 [Wave 1 全景诊断](docs/research/2026-12-29-wave1-diagnostics.md)。

### 4. BEAM 500K 三方同台全 10 类实测（旧版 `2.8.1` vs `Mem0 2.2.1` vs `EverOS`）

12 月 25 日归档冻结实测（35 段超长对话、700 题、1,959 评分点，同用 `gpt-5.6-luna` 与 32,000 字符上限，完整展示全部 10 项长短板）：

![BEAM 500K 超长对话三方同台全 10 类实测](docs/figures/beam_eval_v2_zh.png)

| 系统 | 百分制均分 (/100) | 单题 ≥ 0.5 比例 | 证据不足拒答 (/100) | 每题记忆上下文（估算 tokens） | 累计入库耗时 | 独立存储目录 |
|---|---:|---:|---:|---:|---:|---:|
| **Tbrain 2.8.1** *（纯本地，写入零 LLM）* | **65.13** | **504 / 700** | **64.29** | **6,314** *(-21%)* | **1.40 小时** *（0 次 LLM 抽取）* | **79.5 MB** |
| Mem0 2.2.1 | 63.69 | 493 / 700 | 47.14 | 7,980 | 60.87 小时 | 2,985.0 MB |
| EverOS (`b1f865e`) | 62.87 | 491 / 700 | 40.71 | 7,998 | 36.91 小时 | *（共享库）* |

**如何客观读懂这组数据：**
- **总分统计未显著拉开：** 官方采用拆点部分给分制（非全对率）。按对话簇重抽 10,000 次检验，`Tbrain − Mem0 = +1.44 [−1.14, +3.96]`、`Tbrain − EverOS = +2.26 [−0.13, +4.65]`，区间均跨零，属同一梯队。
- **优势与短板同样清晰：** 唯一大幅领先项是**证据不足拒答**（`64.29` vs `47.14` / `40.71`），去掉这 70 题后其余 9 类（630 题）三家完全打平（`65.2 / 65.5 / 65.3`）；同时每题上下文省 **21%**、独立占盘比 Mem0 **小 37 倍**。**全局事件排序**（部分分 `45.7`，严苛全对盲测 `0/20`）与时间推理（`47.3`）是诚实短板。该轮 2.8.1 检索中位耗时 `531 ms`（含 CLI 启动），`v2.9.0` 的 `segidx` 正是为此重做。详录见 [2026-12-25 BEAM 研究日志](docs/research/2026-12-25-beam-and-preferences.md) · 数据 [`docs/eval/2026-12-25-beam-and-preferences.json`](docs/eval/2026-12-25-beam-and-preferences.json)。

### 5. 规则跨会话生效、上下文压缩恢复与历史检索升级

![规则跨会话生效、压缩恢复与按消息检索升级实测](docs/figures/rules_recovery_zh.png)

- **跨会话遵守偏好（PrefEval，n=100）：** 无记忆 `13/100` → 2.8.0 `70/100` → **2.8.1 `79/100`**（`+9 个百分点`，95% CI `[+1, +18]`）。*（注：每人仅 5 条偏好的小档案中，Mem0 一次召回即可带全全部 5 条达到 99/100，不可直接外推至长期大项目。）*
- **自动压缩上下文后恢复规则（n=40）：** 2.8.0 `22/40`（55%）→ **2.8.1 `31/40`（77.5%）**（`+22.5 个百分点`，95% CI `[+12.5, +32.5]`）。
- **撤销安全性（各 n=20）：** 明确要求撤销时 **`20/20`** 准确撤销；普通开发任务中误撤销 **`0/20`**。
- **按消息检索升级（2.7.1 → 2.8，纯本地不调模型）：** 真实项目 76 条规则首屏命中 `46%` → **`97%`**（无路标 `86%`）；BEAM 100K（355 题）首屏证据比例 `41%` → **`65%`**。

> **一键重绘全部 README 图表：** `python docs/figures/make_readme_figures.py && python docs/figures/make_readme_r2_figures.py`
> **历史 V2.4 完整评测（LoCoMo 1,986 题、防污染专项、Dreaming 消融）：** 见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md)。
> **开放研究日志、证伪坟场与勘误档案：** 见 [docs/research/README.md](docs/research/README.md)。

---

## 系统架构

![Tbrain 架构全景 — 本地原话存储与程序级出处核验闭环](docs/figures/architecture_zh.png)

### 技术栈

| 层级 | 实现 |
|---|---|
| 核心引擎与 CLI | 纯 Rust 工作区（`tbrain-core`、`tbrain-cli`），零外部运行时依赖 |
| 检索与索引引擎 | 纯 Rust `tbrain-segidx` 分层段索引（64 KB 缓冲读）· 分域 BM25F · `75/25` 时间正序装包 · 纯函数双语时间线 · 可选锁定公开 `CC-CEDICT` 词典 |
| 可选向量兜底 | 独立进程 `tbrain-embed`（ONNX 量化版 `paraphrase-multilingual-MiniLM-L12-v2`，384 维，SHA-256 校验），默认关闭且严格门控防权威误触发 |
| 桌面工作台 | Tauri 2 + 原生 HTML / CSS / JS（`tbrain-desktop`），极简轻量无重型前端框架 · 内置签名自动更新（`latest-v2.json`） |
| 本地存储 | 只追加 Markdown 原话底稿（`sessions/`）+ 可重建派生索引（`INDEX.md`、`state/index_meta.json`、`state/segidx/`） |

### 本地记忆目录结构

```text
<memory_root>/<project_id>/
├── INDEX.md                              # 人类可读的规则与会话目录（派生文件，可随时重建）
├── sessions/
│   └── 2026-12/
│       └── 2026-12-25_100412_ab12cd.md   # 原话底稿（#U1, #A1...，只存不改）+ [DECISION] 变更记录
└── state/
    ├── index_meta.json                   # 规则回放状态缓存（删改或损坏时自动自愈）
    └── segidx/                           # 纯 Rust 分层段索引与双份 CRC32C 清单（可随时重建）
```

---

## 快速开始

> **平台与安装包：** Tbrain 当前主支持 **Windows x64**（桌面工作台及进程树子代理检测基于 Windows API）。可直接从 [GitHub Releases](https://github.com/Denis-Tang/tbrain/releases/latest) 下载带签名的 **`v2.9.0`** 安装包（内置签名自动更新渠道 `latest-v2.json`），或按下方命令从源码构建。

### 1. 从源码构建

需在 Windows 上准备好 [Rust 工具链](https://rustup.rs/) 与 [Tauri 2 构建环境](https://v2.tauri.app/start/prerequisites/)：

```powershell
# 克隆仓库
git clone https://github.com/Denis-Tang/tbrain.git
cd tbrain

# 运行测试并构建 Release 产物（CLI + 桌面端 + 可选向量子程序）
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

构建产物包含：
- `tbrain.exe`：命令行与 Agent Hook 核心入口
- `tbrain-desktop.exe`：极简桌面工作台，适合可视化一键管理
- `tbrain-embed.exe`：可选本地 ONNX 向量兜底助手（默认静默不启用）

### 2. 接入你的编程 Agent

打开 **桌面工作台**（`& "$env:CARGO_TARGET_DIR\release\tbrain-desktop.exe"` → **Agent** 页）一键拨动开关，或直接用 **CLI** 接通：

```powershell
$tbrain = "$env:LOCALAPPDATA\tbrain-cargo-target\release\tbrain.exe"

# 接通单个或全部 5 个 Agent（仅写入 Tbrain 自己的 Hook 块，不影响原有配置）
& $tbrain connect claude      # 可选：codex | antigravity | pi | dsh | all
& $tbrain status
```

| Agent | 接通后生效方式 |
|---|---|
| **Claude Code** | 新开会话即生效 |
| **Codex** | 重开 Codex（首次接入需在 Codex 中执行 `/hooks` 信任） |
| **Antigravity** | 下一轮新会话生效 |
| **Pi** | 新开会话或执行 `/reload` |
| **DSH** | 完整退出并重新启动 |

> 断开连接（`tbrain disconnect <host|all>`）仅移除 Tbrain 自身配置块，零残留。

### 3. 登记代码仓库

在桌面端 **项目 → 新增项目** 中选择仓库根目录，或通过命令行登记：

```powershell
& $tbrain project add myapp "D:\repos\myapp"
```

此后在该目录及其任意关联 Git 工作树中启动的 Agent 会话都会自动归入同一项目记忆（记忆根目录可通过 `tbrain config --memory-root <路径>` 查看或修改）。

### 4. 可选：启用本地向量兜底

仅当你经常中英文跨语种互查、或希望关键词零命中时按意思兜底时安装：

```powershell
& $tbrain vector install           # 从 Hugging Face 固定版本下载量化模型（约 252 MB）并校验 SHA-256
& $tbrain vector warm --project myapp
```

---

## 常用命令

日常开发中，Hook 会全自动完成原话记录与硬约束注入；Agent 或开发者需要主动检索、纠偏或排障时可使用以下命令：

```powershell
# 跨会话检索原话与规则（用户原话排在最前）
tbrain search --project myapp --query "超时重试"
tbrain search --project myapp --query "上周三 部署失败" --page 1

# 按 search 返回的路径和消息编号展开完整上下文
tbrain read --project myapp --target "sessions/2026-12/2026-12-24_091200_a1b2c3.md" --around-block U14

# 查看项目全部现行规则及原话出处
tbrain rules --project myapp

# 记录、修订、撤销或计数重复强调的长期规则（必须逐字引用 --quote）
tbrain flag --project myapp --host-key "codex:<会话 ID>" `
  --op add --level constraint --scope project `
  --title "禁止调用外部 API" --quote "禁止使用任何外部 API"

tbrain flag --project myapp --host-key "codex:<会话 ID>" `
  --op supersede --target R1 --base-version 1 `
  --title "仅放开地图 API" --quote "可以使用地图 API"

tbrain flag --project myapp --host-key "codex:<会话 ID>" `
  --op repeat --target R1 --quote "再强调一遍，用户原始数据严禁上传"

# 按日期列出会话、核查或重建派生索引、排查环境路径
tbrain list --project myapp --since 2026-12-01 --with-preview
tbrain reindex --project myapp --check     # 只读比对；加 --write 从原话重建索引
tbrain doctor                              # 检查运行程序与 PATH 中 tbrain 是否一致
```

---

## 项目结构

```text
Tbrain/
├── AGENTS.md                 # 开发入口，指向 agent.md 与 rules.md
├── agent.md                  # 技术路线与工程取舍原则
├── rules.md                  # 不可退化行为与评测采用门槛
├── crates/
│   ├── tbrain-core/          # 原话存储、BM25 检索、双语时间线、规则回放与宿主 Hook
│   ├── tbrain-cli/           # tbrain.exe：Hook 入口与命令行工具
│   ├── tbrain-desktop/       # tbrain-desktop.exe：Tauri 2 桌面工作台
│   └── tbrain-embed/         # tbrain-embed.exe：独立隔离的可选本地 ONNX 向量助手
├── docs/
│   ├── MEMORY_RULES.md       # 规则写入、出处核验、压缩恢复与索引自愈规格
│   ├── SEARCH.md             # 按消息 BM25、篇幅预算与覆盖说明规格
│   ├── TIMELINE.md           # 纯函数双语时间线换算规格
│   ├── VECTOR.md             # 可选本地向量兜底规格
│   ├── BENCHMARKS.md         # 历史 V2.4 完整评测、消融与审计记录
│   ├── research/             # 按日期整理的研究日志：假设、反例与勘误
│   ├── eval/                 # 评测与研究实验的脱敏汇总 JSON
│   └── figures/              # 中英双语 README 图表与一键复现脚本
├── bench/                    # 评测脚本、样本集与运行说明
└── scripts/
    └── release.ps1           # 测试、构建、签名安装包与发版脚本
```

<details>
<summary><strong>维护者：构建签名安装包与发布</strong></summary>

先更新根目录 `Cargo.toml` 的 `version`，再执行：

```powershell
# 仅本地构建与签名
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明"

# 构建、签名并发布到 GitHub Release
powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明" -Publish
```

安装包使用 `%USERPROFILE%\.tauri\tbrain-updater.key` 签名，公钥配置在 `crates/tbrain-desktop/tauri.conf.json`。

</details>

---

## 常见问题

**为什么 2.7 起移除了后台 Dreaming 夜间整理？**
我们在 V2.4 上做过严格配对消融（详见 [docs/BENCHMARKS.md](docs/BENCHMARKS.md#5-dreaming-夜间整理消融实验)）：一次全量整理耗费约 254 万 tokens，但在 100 题配对 LoCoMo 问答中未带来净收益（关闭 `82%` vs 开启 `79%`，McNemar `p = 0.45`），且模型二次改写原话会引入语义漂移。现在由正在工作的 Agent 通过 `tbrain flag` 逐字引用你的原话直接记账，立即生效、零后台模型成本、零人工审批队列。

**Tbrain 会把我的对话上传到任何云端服务器吗？**
不会。Tbrain 所有的存储、索引、时间换算与检索全部在本地磁盘完成，无任何遥测、不调外部 API。当然，注入或检索结果进入你所使用的宿主编程 Agent 后，会随宿主自身的上下文策略发送给对应模型服务商。

**手动挪动/删除了会话文件，或者 `state/index_meta.json` 损坏了怎么办？**
`INDEX.md` 和 `state/index_meta.json` 都是可重建的派生缓存，删掉或写坏后 Tbrain 会自动从 `sessions/*.md` 回放自愈。挪走的会话文件会按文件名重新定位；已删除会话里的现行规则仍靠保存的原话片段继续生效；如果某条决定记录本身损坏，Tbrain 会明确提示哪条规则可能过期，绝不悄悄装作没事发生。

**旧版 `0.7.x` 会自动升级到 V2 吗？**
不会。V2 是纯 Rust 完全重写，安装路径、程序标识与存储格式均独立，不读取 `0.7.x` 知识库；旧版可直接卸载。

**Windows 运行旧版安装包报 `Error writing temporary file` 怎么办？**
当系统启用了“Beta 版：使用 Unicode UTF-8 提供全球语言支持”且安装包放在含中文路径下时，会触发 NSIS 已知限制。把安装包移到纯英文路径（例如 `Downloads`）下再双击运行即可。

---

## 参与贡献与开源协议

贡献代码或检索改动前，请先阅读 [agent.md](agent.md) 与 [rules.md](rules.md)——Tbrain 对不可退化行为与配对实测验证有明确红线。

本项目采用 [Apache-2.0](LICENSE) 协议开源。

如果 Tbrain 帮你省下了无数次重复交代，欢迎点一个 Star 支持。
