# 架构（v2）— 本地优先、单向数据流

本文描述重构后的实际分层，替代 `architecture-v1`。原则：**纯状态机可测试、副作用集中在入口层、纯 Rust 保底永远可用**。

## Crate 边界（依赖红线）

```
weiqi-core       规则内核（无 IO、无 workspace 依赖）
weiqi-ai         启发式候选评分 / 可复现走子
weiqi-bot        对手档位目录、弱棋力策略、Pass/Resign、预算映射
weiqi-engine     Engine 端口、Budget/Analysis、MockEngine、监督者
weiqi-engine-remote  可选：GTP / KataGo 子进程（external-engine）
weiqi-engine-http    可选：本机自建 HTTP provider（http-engine）
weiqi-sgf        外部 SGF FF[4] 导入 / 分支树 / 写出
weiqi-protocol   版本化协议消息（v3）
weiqi-identity   设备密钥与 PlayerId
weiqi-session    可嵌入权威会话（匹配/对局/恢复/出站）
weiqi-server     weiqi-session 的 CLI 薄壳
weiqi-client     CLI/TUI（二进制 weiqi，可内嵌 host）
weiqi-gui        原生窗口 GUI（二进制 weiqi-gui，仅表现层）
```

CI 用 `awk` 检查各 crate 的 `[dependencies]`：`weiqi-core` 不依赖任何 `weiqi-*`；`weiqi-engine*` 不依赖 protocol/server/client/ai/sgf；`weiqi-server` 不依赖 client/ai/engine；`weiqi-client` 正常依赖不含 server（仅测试）。

## 客户端目录

```
crates/weiqi-client/src/
├── main.rs        入口：mod cli; mod run; main / dispatch（<120 行）
├── cli.rs         clap 参数与命令定义
├── run/           终端生命周期与 IO：local / engine / library / settings / profile / online / review
├── app_core.rs    Event / Effect / App / ViewModel / Key / EngineRequest
├── local/         本地对局纯状态机
│   ├── mod.rs     会话/回合/计分状态机与测试
│   ├── view.rs    状态栏、球员栏、分数/计分/结果面板
│   ├── ai.rs      走子请求、提示、失败重试与纯 Rust 回退
│   └── persist.rs SGF 保存、终局归档、自动存档快照
├── app_local.rs   兼容层：`pub use crate::local::LocalApp`
├── app_online.rs  联网对局状态机
├── app_review.rs  复盘/分支/分析缓存/教练/错题重练
├── ui.rs          ratatui 渲染（只消费 ViewModel）
├── engine_*       引擎配置、发现、sidecar manifest、后台服务、回退
├── autosave.rs    自动存档 v1/v2 迁移与原子写入
├── local_settings.rs / profile.rs / library.rs   本地数据
└── coach.rs       确定性错误分类与解释模板
```

## 数据流

1. 终端把按键/时间/网络/引擎事件转为 `Event`。
2. `App::update` 只改状态并返回 `Vec<Effect>`；不读系统时间、不碰文件与网络。
3. `run/*` 执行 `Effect`：引擎线程、SGF 写盘、自动存档、归档、退出。
4. `run/*` 把结果以 `EngineEvent` / `SaveCompleted` / `Notice` 回填。
5. `ui` 只读取 `App::view()` 的 `ViewModel`。

因此同一状态机可在单测、集成测试与 TUI 中复用；不许在 `local/`、`app_*.rs` 内直接写盘或起线程。

## 引擎请求语义

`EngineRequest { id, kind, purpose, profile, states, budget }`：

- `kind`：Genmove / Analyze / AnalyzeBatch，决定调用哪个端口方法。
- `purpose`：Genmove / Hint / Review，用于后端选择与展示，不改变执行语义。
- `profile`：强度档位 id（如 `kyu_10k`）；热座提示与复盘为 `None`。
- `budget`：由档位下发，`LocalApp` 不再使用 `Budget::default()` 走子。

迟到的响应按 `id` 丢弃；失败先同预算重试一次，再回退纯 Rust，并只在状态栏提示一次。

## SGF 单一实现

- 读写产品路径统一走 `weiqi-sgf`（主线、分支、让子、摆子、日本规则、`PL`）。
- `weiqi-core::sgf` 保留写端（`from_state` / `write` / `write_with_metadata` / `GameMetadata`）与测试用解析；`parse` / `parse_with_metadata` 及解析辅助函数均为 `#[cfg(test)]`，避免两套解析器行为漂移。
- 复盘保存整棵 `GameTree`，再导入必须得到相同的节点数与分支。

## 可靠性与原子性

- 设置、档案、自动存档、引擎配置：同目录临时文件 + 重命名；损坏文件先备份 `.bak` 再回退默认值。
- 自动存档 v1 缺字段按默认迁移；未知版本忽略但保留文件。
- 终局只归档一次；归档后删除自动存档。
- 用户路径不做 `unwrap`/`expect`；状态机内部不变量也不 panic（例如扫描/教练缓存用 `if let`）。

## GUI 入口

`crates/weiqi-gui` 是同一套状态机的第二个表现层，二进制名 `weiqi-gui`；TUI 的 `weiqi` 不受影响。

- 只做表现：`egui`/`eframe` 负责窗口、棋盘绘制、对话框与键鼠映射；`Event` / `Effect` /
  `ViewModel` / `App` 与 `LocalApp` 全部来自 `weiqi-client`（`local/` 纯状态机），没有第二套规则、
  计分、AI 预算或存档格式。
- 副作用仍集中在入口层：`session.rs` 执行 `LocalApp` 返回的 `Effect`（保存、归档、自动存档），
  并把 AI 请求交给既有 `EngineService` 后台线程；迟到的引擎结果按请求 id 丢弃。
- `main.rs` 只解析 `--lang zh|en` / `--version` / `--help` 并启动窗口；无中文字体时切英文。
- 不改 `weiqi-core` 规则、`weiqi-sgf`、协议或 TUI 行为；打包时 `weiqi-gui.exe` 与 `weiqi.exe`
  并列放入 full 包，lite 包仍只含 TUI。
