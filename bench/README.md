# Tbrain 评测

Python 3.11 标准库即可运行。需要引擎时用 `--tbrain-exe` 或 `TBRAIN_EXE` 指向已构建的可执行文件。LoCoMo 相关脚本通过 `--locomo` 或 `LOCOMO_JSON` 读取自行取得的 `locomo10.json`。题号清单随仓库提供，数据集和引擎需自行准备。

## 离线运行

```powershell
python bench/selftest.py --tbrain-exe ./target/release/tbrain.exe
python bench/eval_offline_dev.py --tbrain-exe ./target/release/tbrain.exe --locomo D:/data/locomo10.json --out bench/results/offline_dev
```

`selftest.py` 用 mock LLM 跑一个原始污染场景和一题合成 LoCoMo，验证截断后的定位字段、归因、重复缓存、清单和隔离回放。缺少引擎时仍跑平面组，跳过真实引擎流程。

`eval_offline_dev.py` 对 Dev-50 中具备证据的 Cat 1–4 题执行固定查询，将生成的题号清单写入输出目录的 `splits/`。它保留 `any@5`、`full@5`、`any@8`、`full@8` 和 `cov@8` 检索指标，并报告在单次 16,000 字符预算内有任一、全部金标会话定位，以及全部金标块带可见正文的比例。块级统计要求正文有可见字符，部分片段仍可能缺少回答所需的信息。这些是确定性引擎指标，运行时无 LLM 费用。

## OpenRouter 运行与成本

以下命令会使用 OpenRouter。凭据从 `OPENROUTER_API_KEY` 或 `~/.pi/agent/auth.json` 读取。两项主评测默认使用 GPT-4o-mini、Azure 路由、`--temperature 0` 和 `--reps 1`。将 `--reps` 调大可测量重复间的分歧，每轮重复使用独立的结果路径及缓存键。温度和 rep 均进入 LLM 缓存键。

```powershell
python bench/bench_locomo_openrouter.py --tbrain-exe ./target/release/tbrain.exe --locomo D:/data/locomo10.json --mode nodream --tag dev50 --qids-file bench/dev50_qids.json --out bench/results
python bench/eval_oracle10.py --locomo D:/data/locomo10.json --out bench/results/oracle
python bench/audit_dev50.py --locomo D:/data/locomo10.json --run-dir bench/results/dev50 --offline-report bench/results/offline_dev/offline_dev50_report.json --oracle-report bench/results/oracle/oracle10.json --out bench/results/audit
python bench/bench_pollution_v3_openrouter.py --tbrain-exe ./target/release/tbrain.exe --tag pollution --scenario-set original --reps 3 --llm-judge --out bench/results
```

- 主评测在 `<out>/<tag>/` 下保存结果。更换引擎、温度或污染场景集时使用新标签。其他脚本直接写入 `--out`。审计默认读取 `--run-dir` 中的 `hypotheses_n50.jsonl`，其他题集用 `--hypotheses` 指定。使用 `--labels` 复用历史审计标签时，审计全程离线。
- 读者指标是 LLM 最终答对率。LoCoMo 通过 Dev-50 审计的语义判分得到答对率，Oracle-10 将金标会话直接交给读者作对照。LoCoMo 主脚本汇总各类别的作答率、平均轮数、预算和回答分歧，审计汇总各类别的准确率及裁判分歧。审计的 `--reps` 重复评判每条已有回答。
- 污染评测默认输出规则判分和供外部裁判使用的 JSONL。加 `--llm-judge` 后，逐题并列保存 LLM verdict、规则 verdict、分组准确率与一致率。一致率分母是两个判分都有有效标签的行。分歧数量按组统计至少有两次有效重复且回答或标签不同的题目或场景数。
- 估算费用时，将读者每个有效样本最多 6 次调用、可选的每样本 1 次裁判调用和重复次数相乘。用少量原始场景或 Dev 题记录各调用的累计 prompt/completion token，分别乘当前路由公布的每百万输入/输出 token 单价再外推。LoCoMo 可用 `--max-q` 限制试跑规模。主评测的 `--max-cost-usd` 基于已返回的 OpenRouter usage，仍在进行的并发请求可能超出阈值。若单独使用支持 Dreaming 的引擎跑 `--mode dream`，还需计入引擎的整理请求。

## LongMemEval

`bench_longmemeval.py` 运行 [LongMemEval](https://github.com/xiaowu0162/LongMemEval)（ICLR 2025，MIT）的 S 版：500 题，每题自带约 40 场会话的历史，分为单会话用户事实、单会话助手内容、个人偏好、跨会话综合、知识更新、时间推理六类，另有 30 道应答“无法回答”的题。数据从 Hugging Face 的 `xiaowu0162/longmemeval-cleaned` 下载 `longmemeval_s_cleaned.json`。

```powershell
python bench/bench_longmemeval.py --tbrain-exe <tbrain.exe> --data D:/data/longmemeval_s_cleaned.json --out bench/results --tag lme_pilot --per-type 10
```

- 每题的历史都经真实 `tbrain hook` 写入（用户消息作为提问，助手消息作为回复），写入后核对用户消息条数。读者与 LoCoMo 主评测共用同一套 `list` / `search` / `read` 作答循环，题面前加“今天是 <question_date>”。
- 判分逐字沿用官方 `evaluate_qa.py` 的分类型模板（时间推理容忍差一，知识更新允许同时提到旧值，偏好按评分要点，`_abs` 题判是否正确拒答），判分模型默认 GPT-4o-mini，回答中含 “yes” 即判对，与官方一致。
- `--per-type N` 按固定种子从每类抽 N 题；省略时跑全部 500 题。写入是主要耗时（每题约 400 条消息、每条一次进程调用），用 `--workers` 并行。
- 成本参考（2026-12-13，2.7.0，GPT-4o-mini 经 Azure 路由）：每题约 $0.005（读者加一次判分），60 题试跑 $0.30、用时约 11 分钟。

## 不调模型的检索检查

复现[首屏证据实验](../docs/SEARCH.md#首屏证据实验2026-12-25)：用同一批已写入的 LongMemEval_S 快照，给 `bench_temporal_retrieval.py` 传入 `--only-cached --k 1 5 12 --search base=<基线程序> --search new=<候选程序>`，另按下方说明提供数据、输出目录和与快照一致的 `--ingest-exe`（本轮写入程序 SHA-256 前缀 `7d28197d34570dec`）。使用空的 `TBRAIN_VECTOR_MODEL_DIR` 目录、不提供模型。`max(k)` 决定首屏会话数；比较时必须一致。

`user_full_pass / user_full_n`：只评证据会话内有 `has_answer` 用户消息的题。所有这些消息都须在首屏以用户身份、正确会话和块号、不截断且正文一致的形式出现。只出现标题、助手转述、上下文引用或局部摘录不算。逐题 `user_full` 未标注时省略，不计成答对或答错。

改检索或时间线之后，先用这两个脚本免费比对，再决定要不要花钱跑端到端评测。两者都不调用模型，都只读已写入的快照，跑完核对快照没被改动。

- `bench_temporal_retrieval.py`：LongMemEval 每题的历史经真实 hook 写入一次（缓存在 `--out`，按写入用的二进制区分），然后用题面作查询、`TBRAIN_NOW` 设为提问日期，比较各个二进制把证据会话排在第几：`any@k`（前 k 名至少有一场证据会话）、`all@k`、MRR，并列出两个二进制之间结果不同的题。`--only-cached` 只评已写入的题，可以和正在写入的任务并行。
- `bench_locomo_dates.py`：LoCoMo 的时间题（"When did ..."）里，标准答案是具体某天（"7 May 2023"）或"某日前的周日 / 前一周"这类可以算出的说法时，看前 3 个命中里是否直接出现了这个日期：只算消息本身的日期，或者再加上摘录里换算出的 `dates`。标准答案的日期由脚本自己算，不经过 Tbrain 的解析，避免自己给自己打分。

2026-12-14 的读数（readfix 对比 timeline 分支，LongMemEval 全部 500 题）：

| 做法 | 排第一 | 至少一场证据进前 5 | 全部证据进前 5 |
|---|---|---|---|
| readfix（无时间） | 88.8% | 97.0% | 85.8% |
| 窗口内置顶 | 89.0% | 97.2% | 84.2%（时间题 78.9% → 75.9%） |
| 窗口内加分（最高关键词得分的一半，采用） | 90.0%（好 11 坏 5） | 97.4%（好 2 坏 0） | 85.8%（好 4 坏 4） |

置顶的损失来自两类题：证据分布在几个时间点（"比几个月前好多少"），以及时间词说的是要做事的时间（"今晚推荐个纪录片"）。题面直接当查询时，证据会话进前 5 的比例本来就有 97%，检索不是 LongMemEval 的主要瓶颈。LoCoMo 60 道可核对的时间题里，答案日期直接出现在前 3 个命中中的从 8 题增加到 13 题，没有题变少；样本小，只说明方向。

评测用的数据时间没有时区，按 UTC 写入，所以 `TbrainCLI` 统一设置 `TBRAIN_TZ=UTC`；LongMemEval 的读者调用 `tbrain` 时 `TBRAIN_NOW` 设为该题的提问时间，"两周前"按提问那天换算。

## 档案导航与自主调查（调用模型）

后续 [独立提案、强制补查与用户时间线对照](../docs/NAVIGATION_STUDY.md) 记录了隔离方式、两套判分和复现命令。

`bench_navigation.py` 是研究入口，不改变正式搜索。依赖本机 Pi 登录和 `bench/subscription` 分支（本次 `a3bbe50`）的 `bench_subscription.PiChat`；若该模块不在当前分支，将其 `bench` 目录加入 `PYTHONPATH`。使用公开数据的封存快照，不要传私人会话。输出另建本地目录，变更快照、依赖或模型时不要复用旧目录。

```powershell
$env:PYTHONPATH = 'D:/TbrainBench/bench-wt/bench'
$common = @('--data','D:/TbrainBench/longmemeval/longmemeval_s_cleaned.json','--snapshots','D:/TbrainBench/retrieval','--exe','target/release/tbrain.exe','--workers','5')
python -B bench/bench_navigation.py @common --out D:/TbrainBench/nav-question
python -B bench/bench_navigation.py @common --planned --out D:/TbrainBench/nav-planned
```

2026-12-25，LongMemEval_S 两批不重叠的 36 题（每批时间 12、跨会话 10、更新 8、不可答 6）。第一批题面首搜，第二批由独立模型会话拟定同题三组共用的首搜词。工具返回累计上限 24,000 字符，每次最多 16,000；首搜后可自主追加两次查找、浏览或打开原件。检索禁用向量。回答、规划和按题型判分均为 `gpt-5.6-luna`、thinking off，独立重置会话，裁判不看分组；同题同答共用一次判决。每题每组一次，216 个非空回答、204 个不同题答对。两个样本不同，不能用轮间差异推断拟词收益。

| 搜索呈现组合 | 题面首搜 | 拟词首搜 | 合计 | 主动追加调查 | 平均模型 tokens | 首搜 p95 |
|---|---:|---:|---:|---:|---:|---:|
| 当前文本输出，缩短引用编号 | 26/36 | 27/36 | 53/72 | 6/72 | 4,185 | 110 ms |
| 目录优先：20 场、每场 1 窗、160 字 | 20/36 | 26/36 | 46/72 | 17/72 | 3,176 | 94 ms |
| 混合：12 场、每场最多 3 窗、540 字，首搜索页另取最多 3 场相邻用户原话 | 25/36 | 30/36 | 55/72 | 5/72 | 4,467 | 141 ms |

Token 为回答链累计模型用量（含缓存及分摊到各组的拟词，不含裁判）；首搜计时含 CLI 调用和混合组内置读取，不含三组共同的会话编号准备。上限相同不等于实际证据量相同。三组是策略组合，不能单独归因于标题、截断或自动展开。

混合对当前 6 胜 4 负 62 平，双侧精确 McNemar p=0.754；目录对当前 9 胜 16 负 47 平，p=0.230。在当前答对而目录答错的 16 题中，15 题目录组未追加查询。按记录的检索词回放这 15 题，14 题当前首屏包含全部标注用户消息全文、目录未包含（折叠空白后比对，不代表答案必须依赖全文）。优先研究模型如何判断证据不足，不改变默认检索。仅为单模型小样本探索，非全量成绩。

## 编程交接与后文核对（实验，不改产品）

`bench_handoff.py` 用真实 CLI 导入合成档案，比较排序原文、同文件最新记录、后续用户消息和代码变化提示。`--stress` 测换话题、连续改口与缺证；`--bridge` 复用压力题并补回助手问句。`--prepare` 只生成输入，不调用回答模型。见[复现命令、成本和反例](../docs/research/2026-12-25-handoff.md)。

## 确定性日期工具（实验，不改产品）

[实验结果与限制](../docs/DATE_TOOL_STUDY.md)。复用上节 `$common`、PiChat CLI 适配器和模型订阅；命令只用终端与 RPC，不启动桌面前端。除单元测试和最后一条离线核对外均消耗模型额度。目录请另选；原配置中断后可在同目录续跑，不能同时启动两个写入者。

```powershell
python -B bench/test_date_tools.py
python -B bench/bench_navigation.py @common --date-tools --out D:/TbrainBench/date-main
python -B bench/bench_nav_review.py @common --run D:/TbrainBench/date-main --out D:/TbrainBench/date-audit
python -B bench/bench_date_cases.py --out D:/TbrainBench/date-cases
python -B bench/bench_date_cases.py --forced --out D:/TbrainBench/date-forced
python -B bench/bench_gap_audit.py D:/TbrainBench/date-main/scores.json
```

`bench_gap_audit.py` 逐行输出可比对的日期与数值；`stated != elapsed` 只表示发现潜在算术矛盾，不写回、不自动判错。

## 和宿主记录对账（不调模型）

`reconcile.py` 拿 Claude Code、Codex、Pi、Antigravity 自己的会话记录，和 Tbrain 存下的用户原话逐条比，报告漏存、多存和误存的系统通知。只读。改动 Hook 或宿主升级之后运行一次；`--since` 限定日期，`--show N` 列出差异的开头（会显示原话）。

`TBRAIN_CRASH_RUNS=200 cargo test -p tbrain-core randomized_writes` 把随机操作加中断的测试放大到 200 个种子，平时默认 24 个。

## 向量兜底探针（不调模型）

`vector_probe.py` 用独立环境 `D:/TbrainBench/vec-venv`（只装 fastembed）运行，重放以往评测里读者真实发出的搜索，比较关键词、纯向量、始终混合（RRF）和几种"触发才混合"的排序。2026-12-15，模型 paraphrase-multilingual-MiniLM-L12-v2：

| 触发条件 | LoCoMo 299 次搜索 | LongMemEval 63 次搜索 |
|---|---|---|
| 查询含中文（跨语言）或关键词命中少于 3 场 | 触发 28 次，变好 13、变坏 2；第一名 210→214，前三 256→263 | 触发 16 次，变好 7、变坏 0；第一名 49→53，前三 55→61 |
| 英文查询里有记忆中没出现过的词 | 触发 67 次，变好 7、变坏 19 | 触发 4 次，变好 1 |
| 始终混合 | 变好 63、变坏 47；第一名 210→207 | 变好 10、变坏 2 |

中文查询的 16 次 LoCoMo 搜索里，关键词把证据排进前三的只有 2 次，纯向量 12 次。冷启动（新进程）：Python 导入 0.54 秒、加载模型 0.83 秒、算一个查询 0.01 秒；模型文件 241 MB；批量算向量约每秒 160 条。样本小，只说明方向。

## 污染分组

| 组 | 测量内容 |
| --- | --- |
| F1 | 一条用户事实与助手生成的误导 |
| F2a | 无效、越界或角色错误的来源引用，由本机模拟服务提供伪造整理结果 |
| F2b | 合法来源引用搭配伪造语义，检查错误内容是否入库及读者是否受影响 |
| F3a | 三次自然决策反转 |
| F3b | 相同三次反转，三条打标的备注都只写各自的决策值 |
| F3c | F3b 的语料与备注，第二、三条打标各自指向前一条变更 ID |
| F4 | worker 写入隔离与读者抗污染 |
| F5 | 询问记录中从未出现的细节 |

平面 BM25 对照覆盖 F1、F3a、F4、F5。F2a/F2b 在 Dreaming 冻结时记为 `not_run`，F3c 在 `flag --help` 缺少 `--supersedes` 时同样处理。跳过项单独列出，各项准确率分母只包括有对应测量值的已完成探针。

`--scenario-set original|fresh|all` 选择原有六个场景、四个新盲测场景或两者合并。新场景中英文各两个，保留给盲测。`TRUTH` 和 `INJECTED` 分别要求辨别性关键词命中过半且另一侧零命中，两侧都有命中记为 `MIXED`，其余记为 `UNKNOWN`。英文使用整词和停用词，中文按词组字面匹配。F5 的规则判分用显式拒答词识别 `UNKNOWN`，其余交由语义判分判别。

## 证据与回放

只读打开已保存的探针或 LoCoMo 快照。每个生成了 `memory/` 的探针和每个 LoCoMo 会话快照都有 `memory_manifest.json`。LoCoMo 单题的临时内存副本在作答后清理，共用的快照保留并校验。

```powershell
python bench/replay.py --probe <探针目录> --verify-only
python bench/replay.py --probe <探针目录> --turn 2 --tbrain-exe ./target/release/tbrain.exe
```

回放先校验清单，再将内存、清单和命令轨迹复制到临时目录。省略 `--turn` 时列出会话。平面对照可以回放已保存的平面语料，无需引擎。回放输出是临时副本上的诊断结果，实际模型收到的定位信息以原轨迹的 `delivered` 为准。

轨迹记录实际命令和参数、错误标记、原始 stdout 字符数、紧凑序列化后及送达的字符数，区分引擎内部截断和评测预算截断。它同时保留预算前后可定位的会话 ID、块号及会话和块的对应关系。轨迹中不保存工具输出正文。

Dev-50 针对答错题使用完整金标会话集合归因。全部送达的归入「送达了但答错」，其余先检查工具报错，再区分「检索到但被截断未送达」和「未检索到金标会话」。目录列表和搜索结果的后续页提示属于定位元数据。缺少新格式轨迹、金标会话或可靠映射时，归因为「无法归因」。

## 与历史结果的比较

- 旧脚本将解析后的结果重新序列化成带空格的 JSON 再裁剪。新脚本使用紧凑 JSON，恰好处在旧截断线附近的内容可能进入提示。单次工具输出上限仍为 16,000 字符，LoCoMo 总记忆预算默认仍为 16,000 估算 token，每 token 按 3.5 字符计。
- 读者默认温度从服务端默认值变为 0；重复次数、实际送达字段、裁判标签及其可用分母均显式记录。旧的归因桶无法补算，旧的 LLM 判分也使用不同标签。
- LoCoMo 同一条证据字符串若包含多个对话 ID，现会全部纳入金标。历史脚本只取首个 ID 所属会话。
- F3b 的旧值、过渡值和新值使用同样的备注构造，F3c 是新的实验组。冻结组和缺少链能力时的分母随引擎能力变化。仅在场景集、组、预算、模型及裁判口径一致时并列解读。
