# Tbrain V2

纯 Rust 重写的极简本地记忆外挂与桌面工作台。独立于任何开发工作流（可与 `pstack` 等自由搭配），按项目将原始聊天记录与长期规则隔离存放在 `D:\TbrainMemory`。

## 核心机制

- **五端零残留接入**：支持 Antigravity、Codex、Claude Code、Pi、DSH 一键接通与清爽断开；断开仅精准移除 Tbrain 钩子块，不碰其他插件。
- **Commander / Worker 自动隔离**：通过环境变量、非交互模式与 Windows 父进程链自动区分主会话与子任务，只记录 Commander 决策与原话，Worker 零污染。
- **按需召回历史原话**：写入时提取工程实体，搜索时小幅加权。提示词有足够的跨会话证据时，Hook 返回最多三条原话摘录和对应的 `tbrain read --around-block` 指针，同一会话已推送的块自动去重。设置 `TBRAIN_DISABLE_PUSH_RECALL=1` 可关闭推送。
- **跨会话搜索**：Dreaming 将主题写入事实索引，并在项目的 `state/topics.toml` 中维护主题别名。`tbrain search` 可通过主题找到原话出处，第一页至少为直接文字命中保留半数名额（命中充足时向上取整）。用 `--group-by session` 为每场会话只展开一个窗口，用 `--page 2` 查看后续命中。
- **确定性冲突打标 + 空窗期立即生效**：`tbrain flag` 自动绑定当前会话与真实轮号，同步写入会话《变更区》与 `pending.json`；在夜间整理前开启的新会话会立即收到总目录路径与最新未合并变更，严格按用户发言时间**最新优先**仲裁。
- **内置统一 Dreaming 整理管线（已冻结）**：V2.4 评测未证明净收益（LoCoMo 离线检索 +0.43%、100 题配对 82→79、工程探针持平），单轮全量约耗 254 万 tokens，因此暂时冻结：`tbrain dream` / `tbrain schedule --enable true` 与桌面端“整理”页均已关闭，代码与测试保留待后续打磨。冻结期间 `flag` 产生的待合并变更照常按最新优先生效，只是不会自动转正为长期规则。临时实验可设置 `TBRAIN_ENABLE_DREAMING=1`。原设计：用户自配 OpenAI 兼容模型（支持本机 `lite-relay`），默认按 55 KB 批次先走单轮结构化提炼（支持 `#U` 与 `#A+U` 提议+批准复合出处、摘录锚与数字保真校验、L2 规则分级审批），仅在存在未解 `pending` 变更时按需升级 5 工具微代理循环（最多 6 轮，`--mode fast-batch` 可跳过升级）。原文**物理级只删不改**（仅在独立 `pruned/` 精简阅读版中执行删除并插入确定性接续标记，原始底稿永不动，硬保护所有用户块及被规则/事实引用的 `#A` 块）。
- **Rust 桌面工作台**：控制五端 Hook 开关、内置预览各项目《长期规则》与待合并变更（Dreaming 整理页与夜间定时在冻结期间隐藏）。

## 构建与测试

```powershell
$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\tbrain-cargo-target"
cargo test --workspace -j 4
cargo build --workspace --release -j 4
```

生成产物：
- `tbrain.exe`：极速 Hook、打标、Dreaming 与 CLI 管理工具
- `tbrain-desktop.exe`：Rust (Tauri 2.0) 桌面工作台

## 安装、更新与发布

- **安装**：运行 `Tbrain_<版本>_x64-setup.exe`，按当前用户安装（无需管理员），`tbrain.exe` 与桌面工作台装在同一目录。重复运行新版安装包即覆盖升级，项目、规则与会话记录（`D:\TbrainMemory`）不受影响。
- **已知限制**：系统开启“Beta: 使用 Unicode UTF-8 提供全球语言支持”（代码页 65001）时，安装包放在含中文的路径下运行会报 `Error writing temporary file`（NSIS 的已知问题）。把安装包放到纯英文路径（如“下载”文件夹）再运行即可；应用内自动更新下载到临时目录，不受影响。
- **单实例**：重复打开只会激活已在运行的窗口。
- **自动更新**：启动时静默检查 GitHub Release 上的 `latest.json`，在“设置 → 关于”里一键下载、校验签名并覆盖安装。
- **安装位置变化**：若 Agent 钩子仍指向旧的 `tbrain.exe`，Agent 页会提示并提供“一键修复”。
- **发布新版本**：只改根目录 `Cargo.toml` 的 `version`，然后运行

  ```powershell
  powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明"            # 只构建
  powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -Notes "更新说明" -Publish   # 构建并发布到 GitHub Release
  ```

  安装包用 `%USERPROFILE%\.tauri\tbrain-updater.key` 签名，公钥写在 `tauri.conf.json`。私钥务必备份：丢失后已安装的客户端无法再验证新版本。
