# Tbrain V2

纯 Rust 重写的极简本地记忆外挂与桌面工作台。独立于任何开发工作流（可与 `pstack` 等自由搭配），按项目将原始聊天记录与长期规则隔离存放在 `D:\TbrainMemory`。

## 核心机制

- **五端零残留接入**：支持 Antigravity、Codex、Claude Code、Pi、DSH 一键接通与清爽断开；断开仅精准移除 Tbrain 钩子块，不碰其他插件。
- **Commander / Worker 自动隔离**：通过环境变量、非交互模式与 Windows 父进程链自动区分主会话与子任务，只记录 Commander 决策与原话，Worker 零污染。
- **按需召回历史原话**：写入时提取工程实体，搜索时小幅加权。提示词有足够的跨会话证据时，Hook 返回最多三条原话摘录和对应的 `tbrain read --around-block` 指针，同一会话已推送的块自动去重。设置 `TBRAIN_DISABLE_PUSH_RECALL=1` 可关闭推送。
- **跨会话搜索**：Dreaming 将主题写入事实索引，并在项目的 `state/topics.toml` 中维护主题别名。`tbrain search` 可通过主题找到原话出处，第一页至少为直接文字命中保留半数名额（命中充足时向上取整）。用 `--group-by session` 为每场会话只展开一个窗口，用 `--page 2` 查看后续命中。
- **确定性冲突打标 + 空窗期立即生效**：`tbrain flag` 自动绑定当前会话与真实轮号，同步写入会话《变更区》与 `pending.json`；在夜间整理前开启的新会话会立即收到总目录路径与最新未合并变更，严格按用户发言时间**最新优先**仲裁。
- **内置统一 Dreaming 整理管线**：用户自配 OpenAI 兼容模型（支持本机 `lite-relay`），默认按 55 KB 批次先走单轮结构化提炼（支持 `#U` 与 `#A+U` 提议+批准复合出处、摘录锚与数字保真校验、L2 规则分级审批），仅在存在未解 `pending` 变更时按需升级 5 工具微代理循环（最多 6 轮，`--mode fast-batch` 可跳过升级）。原文**物理级只删不改**（仅在独立 `pruned/` 精简阅读版中执行删除并插入确定性接续标记，原始底稿永不动，硬保护所有用户块及被规则/事实引用的 `#A` 块）。
- **Rust 桌面工作台**：控制五端 Hook 开关、手动触发 Dreaming 并查看实时进度条与日志、同步 Windows 夜间定时与登录补跑、内置预览各项目《长期规则》与待合并变更。

## 构建与测试

```powershell
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

生成产物：
- `tbrain.exe`：极速 Hook、打标、Dreaming 与 CLI 管理工具
- `tbrain-desktop.exe`：Rust (Tauri 2.0) 桌面工作台
