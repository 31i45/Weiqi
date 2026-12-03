# Weiqi — 纯 Rust 本地优先围棋

一个用纯 Rust 实现的本地优先围棋（Go）程序：**零安装、断网可玩、无需账号**。内置从 30k 到 `max` 的对手档位，30k–10k 由纯 Rust 引擎提供、不依赖任何外部组件；本地 KataGo 与 Human SL 模型是可选增强。身份密钥与引擎配置都保存在本机，没有遥测。联网采取**局域网优先**：M4 已可用（内嵌 `weiqi host` 或独立服务端 + 手动 IP），M5（互联网）仍冻结。

## 下载与安装

发布资产在 [GitHub Releases](https://github.com/31i45/Weiqi/releases/latest)：

| 资产 | 适用平台 | 说明 |
| --- | --- | --- |
| `weiqi-full-cpu-windows-x64-v0.1.1.zip` | Windows x64 | **推荐**。解压后双击 `weiqi-gui.exe` 即可下棋；随包 KataGo CPU/Eigen + b6c96，5k–`max` 开箱可用 |
| `weiqi-human-sl-addon-windows-x64-v0.1.1.zip` | Windows full 包附加 | **Human SL 可选扩展**（99,098,382 字节 / 约 94.5 MiB）。解压合并到 full 包根目录，重启后 `human_5k`–`human_9d` 可用 |
| `weiqi-setup-windows-x64-v0.1.1.exe` | Windows x64 | 当前用户安装器（无需管理员），自带引擎与模型，含开始菜单/桌面快捷方式 |
| `weiqi-lite-windows-x64-v0.1.1.zip` | Windows x64 | 仅终端版 `weiqi.exe`，零安装、断网保底（纯 Rust 档位） |
| `weiqi-portable-<platform>-v0.1.1.zip` | Linux / macOS | 终端版 + 图形界面，不含 KataGo；纯 Rust 档位可玩 |

> **full 包里有什么？** 15.58 MiB 是 ZIP 压缩后的大小，解压约 30.91 MiB（32,416,251 字节 / 20 个文件）：`weiqi-gui.exe`（9.16 MiB）+ `weiqi.exe`（5.66 MiB）+ KataGo Eigen CPU 可执行文件与运行库（约 11.35 MiB）+ b6c96 小模型（4.74 MiB）。它**不包含 Human SL 大模型**（`b18c384nbt-humanv0.bin.gz`，约 94.5 MiB）。需要人类风格档位时，请另外下载 `weiqi-human-sl-addon-windows-x64-v0.1.1.zip`，解压合并到 full 包根目录，最终得到 `engines/human-sl/b18c384nbt-humanv0.bin.gz`；重启应用即自动生效，无需命令行。

每个资产旁都有 `.sha256`，另附 `SHA256SUMS.txt`。Windows 校验：`certutil -hashfile <file> SHA256`；Linux/macOS：`sha256sum -c <file>.sha256`。下文记录的尺寸与 SHA-256 即来自 v0.1.1 Release 资产。安装器未签名，SmartScreen 会提示「未知发布者」，详见 [docs/roadmap.md](docs/roadmap.md)。

### 两步开始（无需命令行）

1. 下载 `weiqi-full-cpu-windows-x64-v0.1.1.zip`，解压后双击 `weiqi-gui.exe`；5k–`max` 直接可玩。
2. 需要人类风格档位时，再下载 `weiqi-human-sl-addon-windows-x64-v0.1.1.zip`，解压到 full 包根目录并合并，重启应用即可。

合并后的相对目录固定为：

```text
Weiqi\
├─ weiqi-gui.exe
├─ weiqi.exe
└─ engines\
   └─ human-sl\
      ├─ manifest.json
      └─ b18c384nbt-humanv0.bin.gz
```

应用会自动发现 `engines/*/manifest.json`，不需要 `engine add`，不需要终端。请让 full 包与 add-on 使用同一版本；manifest 会逐文件校验。

## 产品模型

```text
用户（你） ⇄ weiqi 交互界面（TUI/CLI） ⇄ 对手
                                      ├─ 本地棋力引擎：纯 Rust 保底 + 已准备的 KataGo
                                      ├─ 局域网用户：weiqi host / connect（简单，手动 IP）
                                      └─ 互联网用户：M5 冻结
```

当前优先级是**把本地人机打磨到可靠、高效**：随包 KataGo 已准备好，`kyu_5k`…`max`
开箱可用；局域网保持简单可用；互联网能力不扩展。

## 30 秒上手

**双击优先**：解压 full 包（`weiqi-full-cpu`）后双击 `weiqi-gui.exe` 即可下棋——原生窗口，不需要终端、浏览器或 WebView，也不会弹出控制台窗口。启动后在设置页选对手与棋盘，点「开始对局」，鼠标点击交叉点落子。

想用终端（lite 包只含终端版 `weiqi.exe`，不含图形界面）：

```bash
cargo run -p weiqi-client -- local --opponent novice_20k
```

终端界面按键：方向键移动、`Enter` 落子、`p` 停一手、`r` 认输（终局后 `r` 复盘）、`s` 存档、`c` 切换坐标、`m` 切换手数、`h` 提示（只展示候选）、`1/2/3` 直接落提示里的候选、`u` 悔棋（本地，回退人类与 AI 各一手，不退还已用时间）、`n` 再来一局（终局后）、`?` 帮助、`q` 退出。首次启动会自动打开帮助浮层（含续局、棋谱库与档案命令提示），任意键关闭后用 `?` 再次打开。无需注册、无需配置文件。想要强棋力可下载 Release 的 full 包，解压后在解压目录运行 `.\weiqi.exe local --opponent dan_1d`（或直接双击 `weiqi-gui.exe`）。

## 图形界面（原生窗口）

full 包同时带两个入口：终端版 `weiqi.exe` 与原生窗口 `weiqi-gui.exe`。双击后者即可下棋，不需要终端、浏览器或 WebView；release 构建为 Windows GUI 子系统，双击不会弹出控制台。

一次完整对局：启动 → 在设置页选对手档位（支持 `15k` / `5d` / `k` / `d` 筛选）与棋盘、规则、贴目、让子、执黑/执白、时间制 → 点「开始对局」→ 鼠标点击交叉点落子 → 用按钮或快捷键 Pass / 认输 / 悔棋 / 提示 / 保存 → 双方 Pass 后点击棋块标记死子（点「建议死子」：有 KataGo 用归属图，无引擎用本地保守检查，结果可手动修正）并确认计分 → 结果页选择「再来一局」、「复盘」，或直接「复盘并分析」：自动打开教练并整局扫描，完成后就能看到准确率、问题手与错误分布。对局中标题栏右上角始终有「设置页」：点击会先写入自动存档再返回设置页，首页的「继续上一局」立即出现，当前局面不会丢失。

对局内快捷键：

| 操作 | 快捷键 |
| --- | --- |
| Pass | `P` |
| 暂停/继续（冻结时钟与操作） | `空格` |
| 认输（需确认）；终局后进入复盘 | `R` |
| 悔棋（回退人类与 AI 各一手，不退还时间） | `U` |
| 再来一局（终局后，需确认） | `N` |
| 保存棋谱（原生文件对话框） | `S` |
| 提示（只标候选，不自动落子） | `H` |
| 落提示候选 1/2/3 | `1` `2` `3` |
| 显示/隐藏坐标 | `T` |
| 显示/隐藏手数 | `M` |
| 计分时标记/取消死子（光标处） | `D` |
| 移动光标 / 确认 / 取消 | 方向键 / `Enter` / `Esc` |
| 帮助 | `?` |

复盘与棋谱库：

- 设置页「战绩」展示本机统计：总对局/胜负平、胜率、最近一局，按对手档位分组的战绩，以及复盘累计手数、平均准确率（只统计真实引擎分析的手数，纯 Rust 启发复盘不计入）、错题重练改对率与错误类型分布；数据来自 `profile.json`，不联网、不上传。
- 设置页「棋谱库」列出 `games/` 下所有归档对局，可直接「打开 SGF…」、点条目的「复盘」，或点「删除」并二次确认后移除归档文件；列表支持搜索（对手、日期、结果，不区分大小写）与排序（最新/最早/手数多少），过滤时显示 `n / 总数`。
- 复盘页右栏顶部显示 SGF 的双方名称（有 `PB`/`PW` 时；缺失一侧只显示一侧），并在其下显示本地化的 `RE` 结果与 `DT` 日期；复盘侧栏的「对局信息」可展开编辑黑白棋手、日期、结果、贴目与规则（保存时写回 SGF 的 `PB`/`PW`/`DT`/`RE`/`KM`/`RU`）。分析卡紧接注释之后，标题下先给出整局胜率/目差走势图（80 pt 高，可切换、点击或拖动跳转；纯 Rust 启发分析时只显示「启发分」走势并说明不提供胜率曲线），再接胜率/损失/目差摘要、候选与最大损失；语言/主题与 Ownership、Coordinates、自动播放、删除、重练、保存等同属低频设置，统一排在分析之后，宽屏首屏无需滚动即可同时看到走势图、摘要与候选；中央为棋盘，右侧为手数滑杆、分析面板（胜率、损失、目差、前三候选、胜率/目差双曲线）、归属热图、教练面板与完整棋谱（教练报告的前三问题手可直接点击跳转，跳转后按「错题重练」即重下这一手；准确率下方用彩色分布条与图例展示错误类型构成）；完整棋谱固定在右栏底部、两列列出当前线路全部手数（长局可滚动、当前手高亮并自动滚入视野，行边界对齐、末尾预留滚动余量，不会出现半截行），点击任意一手即可跳转；每手右侧显示该手损失的胜率（10% 起深红、5% 起橙），失误手按传统批注加 `?!` / `?` / `??` 后缀，标题显示整局准确率，悬停可看本手准确率；「自动播放 (Space)」按 0.7 秒节奏逐手前进、末手自动停止，任何手动导航或注释输入都会暂停，从末手开始会自动回到开局；同一位置存在多条变化时，侧栏「同位置变化 / Variations」列出每条分支的首手（当前分支加粗，悬停显示该分支注释），点击即切换，无需盲按 `[`/`]`；「重点手」列出亏损最大的三手（≥2% 胜率），「分支手」列出整条线路的分叉手数，点击均可直达；对局页同样在右栏底部显示只读完整棋谱（4 列、末手高亮，24 手内完整可见，更长自动滚动）；前三候选以带编号的棋块列出、可直接点击落子变化，棋盘同步标出 1/2/3；点击任意问题手后按「错题重练」即重练当前这一手，当前手不是问题手时自动回退到最大失误；错题重练时自动隐藏候选，避免直接看到答案。`O` 切换归属热图，`E` 教练面板，`P` 错题重练，`M` 显示/隐藏棋盘手数；800×600 紧凑布局把规则/贴目元数据放到右侧栏顶部，标题栏保持单行不裁切，右栏棋谱面板随窗口高度与棋谱长度收缩，短棋谱不再留白，注释卡与分析入口在首屏可见。
- 进入复盘后自动选择当前最强分析引擎（KataGo Analysis），后台低预算扫描整局并显示 `扫描 x/y`；顶栏「分析强度」可在快（1s）/ 标准（3s）/ 深（8s）间切换，选择写入 `settings.json`，切换后当前节点立即按新强度重算；分析卡标题右侧「深扫」按当前强度逐手重扫整局并显示 `已完成/总数`，可随时「停止」，结束或中断后已写入的结果保留；手动换手会中断深扫、优先分析当前局面；SGF 局面标记（三角 `TR`、方块 `SQ`、圆 `CR`、叉 `MA`、文字 `LB`）按当前节点读取并在棋盘上反色绘制，节点之间不继承，保存时原样写回；复盘右栏「标记」提供 △ □ ○ × 文 五种工具，选中后左键在棋盘添加/切换该点标记（同型再点删除、异型替换），右键清除，Esc 退出；文字工具可先输入最多 4 个字（如 A、1、劫）再点击棋盘放置，标记只作用于当前节点，不影响局面、曲线或分析缓存；自动播放旁的速度按钮在 0.5× / 1× / 2× 间循环并持久化，慢速细看、快速扫谱；任意未终局局面可「从这手续弈」，以当前手数、贴目与规则（含复盘内刚改过的贴目/规则）开始一局不限时的本地人机对弈（你执当前行棋方，AI 用设置页选中的对手），复盘中的未保存变化不会带入；探索出有价值的变化后可「设为主线」，把当前线路在最早分叉点提升为棋谱主线，当前局面、曲线与分析缓存保持不变，保存时按新主线写出；未配置外部分析引擎时使用纯 Rust 浅层分析，只提供启发分与候选，所有跳转与保存仍可用。
- 关闭复盘窗口时会询问「保存并退出 / 直接退出 / 继续复盘」，避免误关丢失分支。
- 设置页「引擎…」打开引擎管理：列出随包与自定义引擎的路径、SHA-256、许可/来源与可用性；「导入引擎包…」对本地目录逐文件校验 SHA-256、展示包内容，确认后后台握手试走并写入 `engines.json`。随包引擎只读，自定义引擎可启用、停用或移除；同名时随包引擎优先，`engines.json` 中同名记录会被忽略并提示；应用不会自动联网下载引擎或模型。

| 复盘操作 | 快捷键 |
| --- | --- |
| 前一手 / 后一手 | `←` / `→` |
| 自动播放 / 暂停（末手自动停） | `Space` |
| 首手 / 末手 | `Home` / `End` |
| 移动分析光标 | `Shift` + 方向键 |
| 显示/隐藏手数 | `M` |
| 从当前节点下一手变化 | 棋盘点击选点后 `Enter`（或双击交叉点） |
| 切换兄弟分支 | `[` / `]` |
| 跳到最大失误手 | `B` |
| 归属热图 / 教练面板 / 错题重练 | `O` / `E` / `P` |
| 保存带分支的 SGF | `S` |
| 显示/隐藏坐标、手数 | `T` |
| 帮助 | `?` |
| 返回（棋谱库 / 设置页） | `Q` |

- release 构建为 **Windows GUI 子系统**：双击只出窗口、不弹控制台；debug 构建仍保留控制台，便于排错。
- `weiqi-gui.exe --version` 只打印 `weiqi-gui 0.1.1 (protocol 3)` 并退出，不打开窗口，便于安装后自检；`--help` 输出用法。PowerShell 7 不会等待 GUI 子系统进程，`& .\weiqi-gui.exe --version` 可能取不到输出，建议用 `& .\weiqi-gui.exe --version | Out-String`，或 `Start-Process -Wait -RedirectStandardOutput`。
- 应用图标（exe 资源、窗口标题栏、任务栏）为围棋图标：源文件为 `crates/weiqi-gui/assets/weiqi.ico`（16/24/32/48/64/128/256）；`crates/weiqi-gui/build.rs` 与 `crates/weiqi-client/build.rs` 在 Windows 下把图标写入两个 exe，运行时通过 `egui::ViewportBuilder::with_icon()` 设置窗口图标。
- 中文默认；`weiqi-gui.exe --lang en` 强制英文界面。系统找不到可用中文字体时会自动切到英文并提示「未找到中文字体，已切换 English」，不显示方框乱码。
- 视觉：暖纸底色、墨色文字、玉绿强调色与统一圆角/间距；棋盘带投影、外框、细木纹与棋子体积感。设置页与对局侧栏可切换「高对比」「无色」主题与落子音效；灰度下仍用高光点/内圈区分黑白。落子音效由纯 Rust 实时合成（约 90 ms 的木质敲击），不携带音频资源文件，无音频设备时静默降级并在设置页标注「不可用」。
- 终端 TUI `weiqi` 仍然保留且行为不变（`.\weiqi.exe local --opponent novice_20k`），两者共用同一套规则、AI、计分、设置与存档格式，可交替使用。
- 包内容：full 包（`weiqi-full-cpu`）含 `weiqi.exe`、`weiqi-gui.exe`、KataGo 与 `engines/`；lite 包只含 `weiqi.exe`（终端版），不含图形界面。GUI 与 TUI 都从 exe 同目录的 `engines/manifest.json` 发现随包引擎。

## 当前能力（M1–M4；M5 冻结）

- **本地对局闭环**：AI 回合锁与思考态、轮 AI 时侧栏显示「AI 思考中 + 已用时长」、玩家行显示双方大号时钟与当前阶段进度条（主时限 ≤ 30 秒或读秒 ≤ 10 秒转为警示色，读秒时标注 `byoyomi`）、语言/主题/音效/手数等显示设置收拢成一组放在侧栏末尾（首屏先给时钟、胜率与规则）、侧栏底部只读完整棋谱（4 列、末手高亮，长局滚动贴底）、提示（只展示候选）、悔棋、认输确认、局中换对手（保留当前局面，后台准备新引擎）、可选执黑/执白（执白时 AI 先行）、终局结果页、`n` 再战、死子协商（手动点击，或用 KataGo 归属图一键「建议死子」/「清除死子」，棋盘实时着色双方地域）、自动存档/续局与棋谱归档；棋盘支持合法点悬停预览、180 ms 落子弹出与 280 ms 提子淡出，落子伴随可关闭的音效。
- **本地零安装可玩**：不配置任何外部引擎即可完成对局、提示、悔棋、复盘；纯 Rust 档位固定种子可复现。
- **本地档案与棋谱库（M2.1）**：完成的对局自动归档为 SGF（`games/`），`weiqi library list/show/delete` 浏览与清理；`weiqi profile` 查看胜率与各档位战绩；热座对局归档但不计入战绩。
- **自动存档与续局（M2.1）**：每次落子/悔棋/退出写入 `autosave.json`（含棋盘、时间制、双方剩余时间、对手与执子颜色），`weiqi local --continue` 原样恢复；终局归档后自动删除。
- **错题重试（M2.2）**：复盘按 `b` 定位最大失误手后，`weiqi library retry <id> --at <N>` 从该手之前重下；练习局不写自动存档、不归档、不计战绩。
- **对手档位 30k→max**：纯 Rust 覆盖 30k–10k（零外部依赖）；KataGo 覆盖 5k–`max`（Windows full 包已随附 b6c96，可直接用；也可自备更强模型）；Human SL 覆盖名义 20k–9d（可选）。`local --opponent <id>` 选择档位，`local --list-opponents` 列出档位、估算等级、后端与可用状态；`local --select-opponent [--rank <15k|5d|k|d>]` 可在进入界面前交互选择并按等级筛选。
- **本地引擎管理**：`weiqi engine discover/list/add/test/remove` 管理 `engines.json`；`discover` 在 `WEIQI_ENGINE_PATH` → `<配置目录>/engines/` → `PATH` 中查找，`add` 解析程序路径并展示 SHA-256 与许可提示；配置原子写入（临时文件 + 重命名），损坏时备份为 `.bak` 并回退默认值。对局前会预检请求档位：外部引擎不可用时 TTY 下三选一（设置/导入、降级纯 Rust、取消），非 TTY 自动降级；状态栏常驻「当前最强」后端。
- **对局内学习辅助**：`h` 请求当前局面分析，只展示前 3 个候选、不自动落子；KataGo 显示胜率/目差，纯 Rust 显示启发式分数标签。`u` 回退人类与 AI 各一手，棋盘/提子/劫/手数一致，已用时间不退还；仅本地模式可用。
- **A12 已解决**：`weiqi-core` 提供单点模拟 API，`weiqi-ai` 候选评分不再为每个候选克隆整局 `GameState`；固定配置与种子的走子结果保持不变。
- **性能与稳定性门（M3.1）**：19 路满盘渲染实测 avg 0.24ms / max 0.39ms（预算 16ms）；复盘整局常驻内存 400 手 966 KiB、722 手 2530 KiB（预算 4 MiB）。复盘快照改用 `GameState::position_snapshot`，只丢弃超级劫集合；引擎线程内 panic 先由 `FallbackEngine` 接管并永久降级到纯 Rust，`EngineService` 作为第二层保险，不拖垮对局进程。
- **离线分发（M3.3）**：默认 release 单二进制（Windows x64 本轮实测 5.63 MiB / 5,907,968 字节）无运行时依赖，复制即可在断网机器运行；`engine discover` 支持把引擎直接放进 `<配置目录>/engines/`。详见下文「离线分发与断网验收」。
- **规则与计分**：中国区域法（默认）与日本数目法（地域 + 提子 + 死子 + 贴目）；5–19 路；让子 2–9 子与自由摆子（白先、贴目正确）；双 Pass 在本地进入死子协商，服务端仍立即结算。进入计分时先用本地保守检查预填死子并在状态栏说明数量；「建议死子」优先使用 KataGo 归属图，没有外部引擎时退回 `GameState::suggest_dead_stones()` 的本地保守检查（无眼、被单色围住且对方气数占优），结果始终可手动修正。
- **时间制**：不限时 / 绝对限时 / 读秒（主时限 + 每手读秒 + 次数）/ Fischer / 加拿大；时钟快照 v2，自动存档 v1→v2 迁移。
- **SGF 全量兼容**：`weiqi-sgf` 支持中国/日本、让子（HA/AB）、摆子（AB/AW/AE）、`PL`、`KM`、`RU`、2–52 路、分支与注释；棋谱库与复盘统一使用该层。`weiqi-core::sgf` 只保留写端（`from_state`/`write`/`write_with_metadata`）与测试用解析，避免两套解析器漂移。
- **单向数据流 AppCore**：`Event` / `Effect` / `App` / `ViewModel` 统一下面三种模式；渲染只消费 `ViewModel`，终端、网络、文件与引擎都由 `main` 执行。
- **复盘分析面板**：胜率、本手损失、前三候选、胜率曲线与目差曲线（`Winrate / Score` 切换，目差以 0 为中轴、正黑负白）；前三候选以带编号的可点击棋块列出，点击即在棋盘上下一手变化，棋盘同步标出 1/2/3，错题重练时隐藏候选；当前局面即使已有后台扫描结果也会升级为完整 3 秒分析，避免面板停留在浅层扫描的单一候选。曲线覆盖全部已分析节点（独立历史，不受 64 条详细分析缓存淘汰影响）、横轴为真实手数、缺口不画假线，可点击或拖动跳到对应手数，悬停显示手数与数值气泡，胜率图带 `100% / 50% / 0%` 刻度；分析开启后后台以低预算扫描整局（标题显示 `scan x/y`），按 `b` 一键跳到当前最大失误手；按 `(节点, 预算)` 缓存 64 个节点，导航时取消过期请求；配置 `--analysis-cmd` 时接入 KataGo，否则以导航模式运行。后台扫描按 10 个节点一批提交，KataGo 用单次 `analyzeTurns` 请求完成一批，导航可在批次之间抢占。
- **时间显示**：双方时钟常驻、当前方高亮，剩余比例用 `Gauge` 展示；服务端每秒广播时钟，超时判负。
- 终端 TUI：棋盘坐标（`c` 可隐藏，设置会持久化）、宽屏棋谱侧栏、`?` 帮助浮层，无颜色也可读。
- **联网能力（M4 局域网可用；M5 冻结）**：协议 v3、FIFO 匹配、断线 30s 宽限与自动重连、心跳、有界通道与慢消费者隔离、权威服务端均保留。`weiqi host` 在客户端进程内启动共享 `weiqi-session` 服务并支持房主 `y/n` 确认；也可继续使用独立 `weiqi-server`（自动匹配）。不修改协议消息语义，不实现账号、TLS/限流/Docker/公网指标（M5）。

## 目录结构

```
.
├── crates/
│   ├── weiqi-core/      # 围棋规则引擎（纯逻辑，无 IO）、单点模拟 API
│   ├── weiqi-ai/        # 启发式 AI：候选排名、评分与可复现走子
│   ├── weiqi-bot/       # 对手档位目录、弱棋力策略、预算映射与校准
│   ├── weiqi-engine/    # Engine 端口、Budget/Analysis、MockEngine、监督者
│   ├── weiqi-engine-remote/ # 可选：GTP / KataGo Analysis 子进程适配
│   ├── weiqi-engine-http/   # 可选：远程引擎 HTTP 适配
│   ├── weiqi-sgf/       # 外部 SGF FF[4] 导入（sgf-parse）
│   ├── weiqi-protocol/  # 版本化客户端/服务端消息（v3，M4 复用）
│   ├── weiqi-identity/  # 设备密钥、PlayerId、机器码
│   ├── weiqi-session/   # 可嵌入的权威会话（认证/匹配/对局/恢复/出站投递）
│   ├── weiqi-server/    # weiqi-session 的 CLI 薄壳（独立服务端）
│   ├── weiqi-gui/       # 原生窗口 GUI（二进制名 weiqi-gui，复用 weiqi-client 状态机）
│   └── weiqi-client/    # CLI/TUI 客户端（二进制名 weiqi，可内嵌 host）
├── .github/workflows/ci.yml
├── .github/workflows/release.yml
├── rust-toolchain.toml
└── rustfmt.toml
```

## 构建与检查

```bash
cargo build --workspace --all-targets
cargo build -p weiqi-client
cargo build -p weiqi-gui
cargo build -p weiqi-client --no-default-features          # lite：不含引擎/HTTP 适配器
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --features weiqi-client/external-engine -- -D warnings
cargo test --workspace
cargo test --workspace --features weiqi-client/external-engine
cargo check -p weiqi-client --no-default-features
cargo bench -p weiqi-ai
cargo bench -p weiqi-client --bench render
cargo test -p weiqi-client --test memory_budget -- --nocapture
cargo deny check licenses bans sources
```

依赖红线（CI 会校验）：`weiqi-core` 不依赖任何 workspace crate；`weiqi-engine` 与 `weiqi-engine-remote` 不依赖 protocol/server/client/ai/sgf；`weiqi-server` 不依赖 client/ai/engine；`weiqi-client` 的正常依赖不包含 server（仅在测试中使用）。

架构与验收文档：`docs/architecture-v2.md`（分层与数据流）、`docs/tui-design.md`（布局/按键/无色模式）、`docs/engine-distribution.md`（lite/full 与 setup）、`docs/calibration.md`（档位校准方法与限制）、`docs/roadmap.md`（已知限制与后续计划）。

## 对手档位与校准

内置约 40 个档位（11 个主阶梯 + 20 个 Human SL 级位 + 9 个 Human SL 段位）。所有等级均为**估算**，不承诺精确段位；`max` 只表示当前设备允许的最大预算，不是字面“无限”。纯 Rust 是**零安装、离线的保底后端**，不是专业棋力：它只保证行为完整（会 Pass/Resign、避开自打吃与填真眼、有基础提子/打吃/连接/分断与官子意识），诚实估算上限约 10k（`kyu_10k`，实际可能更低），不能与 KataGo 等专业引擎相提并论。`kyu_5k` 及以上档位需要用户自备 KataGo / Human SL 引擎，未配置时 `--list-opponents` 标记 `needs engine` 并降级到 `kyu_10k`。

| 档位 | 估算 | 后端 | 走子策略 |
| --- | --- | --- | --- |
| `beginner_30k` | 30k | 纯 Rust | 合法随机；避开单点真眼与明显自杀循环 |
| `beginner_25k` | 25k | 纯 Rust | 1 层提子/打吃感知 + 高失误率 |
| `novice_20k` | 20k | 纯 Rust | 启发式 + 约 30% 失误 |
| `kyu_15k` | 15k | 纯 Rust | 启发式 + 约 25% 失误 |
| `kyu_10k` | 10k | 纯 Rust | 启发式；不额外注入失误 |
| `kyu_5k` | 5k | KataGo（可选） | 低 visits（约 50） |
| `kyu_1k` | 1k | KataGo（可选） | 约 200 visits |
| `dan_1d` | 1d | KataGo（可选） | 约 800 visits |
| `dan_3d` | 3d | KataGo（可选） | 约 2000 visits |
| `dan_5d` | 5d | KataGo（可选） | 约 5000 visits |
| `max` | 设备上限 | KataGo（可选） | 设备允许的最大 visits/时间 |
| `human_20k`…`human_9d` | 名义人类档 | KataGo Human SL（可选） | `humanSLProfile` |

纯 Rust 档位校准（9 路、固定种子、每对 40 局、交替黑白、最多 120 手后按区域法判胜）：

| 强档 | 相邻弱档 | 胜率（release，Task 8 后） |
| --- | --- | --- |
| `beginner_25k` | `beginner_30k` | 55.0% |
| `novice_20k` | `beginner_25k` | 62.5% |
| `kyu_15k` | `novice_20k` | 67.5% |
| `kyu_10k` | `kyu_15k` | 60.0% |

目标区间为相邻档位胜率 55%–75%，且整体顺序单调。上表是加入浅层战术安全检查后
在 release 下重跑的固定种子结果。参数为：`beginner_30k` 失误 85% + 温度 4.0 +
候选池 6；`beginner_25k` 失误 75% + 温度 3.0 + 池 8；`novice_20k` 失误 65% +
温度 2.4 + 池 7；`kyu_15k` 失误 38% + 温度 1.6 + 池 6；`kyu_10k` 失误 12% +
温度 0.8 + 池 5。

```bash
cargo test -p weiqi-bot --test calibration -- --ignored --nocapture
```

KataGo 固定 visits 锚点校准（19 路，需本机引擎；CI 不执行、本仓库未记录胜率）：

```bash
KATAGO_CMD="katago gtp -model <net>" KATAGO_VISITS=50 \
  cargo test -p weiqi-bot --test calibration pure_rust_vs_katago_fixed_visits \
  -- --ignored --nocapture
```

方法与限制见 `docs/calibration.md`；等级估算依赖硬件与锚点表，脚本不会虚构段位。

## 运行

本地热座对局：

```bash
cargo run -p weiqi-client -- local --size 19
# 限时：10 分钟主时限 + 30 秒读秒 × 3 次
cargo run -p weiqi-client -- local --size 19 --main-time 600 --byoyomi 30 --periods 3
```

本地人机对弈（推荐用 `--opponent` 选择档位）：

```bash
cargo run -p weiqi-client -- local --size 9 --opponent novice_20k --ai-seed 1
cargo run -p weiqi-client -- local --size 9 --opponent dan_1d --human-color white --save out.sgf
cargo run -p weiqi-client -- local --list-opponents
```

- `--opponent <id>`：选择内置档位；未知 id 会提示可用的列出命令。
- `--list-opponents`：打印档位、估算等级、后端与 `available` / `needs engine` 状态，然后退出。
- `--select-opponent [--rank <15k|5d|k|d>]`：进入界面前用纯文本列表交互选档（按序号或 id；`k`/`d` 为全部级位/段位）；非交互终端会报错并提示改用 `--list-opponents` 或 `--opponent <id>`。
- `--human-color black|white`：默认 `black`；执白时 AI 先手。
- `--save <path>`：按 `s` 时的存档路径；未指定则写入当前目录 `weiqi-<unix秒>.sgf`。

### 旧版 `--ai` 参数（兼容保留）

`--ai`、`--ai-level`、`--ai-seed` 仍可用，并映射到内置档位：

- `easy` → `beginner_25k`
- `normal` → `novice_20k`
- `hard` → `kyu_10k`

```bash
cargo run -p weiqi-client -- local --size 9 --ai --ai-level normal --ai-seed 1
```

`--opponent` 优先于旧的 `--engine-cmd`；同时传入时以 `--opponent` 为准并打印警告。

外部 GTP 引擎直连（旧路径，需 `external-engine`；命令按 argv 重复传参，不经过 shell）：

```bash
cargo run -p weiqi-client --features external-engine -- local --size 19 --ai \
  --engine-cmd katago --engine-cmd gtp \
  --engine-cmd -model --engine-cmd model.bin.gz
```

- 传入 `--engine-cmd` 即视为人机对局，未显式 `--ai` 也会让外部引擎执一方。
- 握手超时 5 秒；单次请求超时为预算 + 2 秒；超时/崩溃会重启一次并重放局面，再失败则回退纯 Rust 档位并提示。
- 未编译 `external-engine` 时传入该参数会立即报错并提示重新编译。
- 长期使用建议改用下文的 `weiqi engine` 管理。

复盘 SGF：

```bash
cargo run -p weiqi-client -- review --file out.sgf
```

复盘按键：`←/→` 前后一步，`g` 首手，`G` 末手，`b` 跳到最大失误手，`[` / `]` 切换兄弟分支，`Shift+方向键` 移动分析光标，`Enter` 从当前节点下变化，`s` 保存带分支的 SGF，`o` 切换归属热图，`e` 教练面板，`p` 错题重练，`q` 退出。非法或不存在的文件会打印错误并以非零码退出，不进入备用屏幕。

复盘接入 KataGo Analysis（同样需要 `external-engine`）：

```bash
cargo run -p weiqi-client --features external-engine -- review --file out.sgf \
  --analysis-cmd katago --analysis-cmd analysis \
  --analysis-cmd -config --analysis-cmd analysis.cfg \
  --analysis-cmd -model --analysis-cmd model.bin.gz
```

- 分析请求按 id 关联，导航后迟到的响应会被丢弃；节点结果按 `(节点, 预算)` 缓存。
- 后台扫描每批 10 个节点，使用一次 `analyzeTurns` 请求；单批超时按 `time_ms × 节点数 + 2s` 计算，超时/崩溃会重启一次并重试整批。
- 引擎启动失败时打印警告并回退导航模式，复盘仍可使用。
- 默认分发不包含 KataGo 二进制与模型，也不会自动下载；许可证审计由 `cargo deny` 保证。

## 本地引擎管理

`weiqi engine` 把本地 GTP 引擎写入 `engines.json`，本地对局再按档位解析后端。

```bash
# 先在 WEIQI_ENGINE_PATH 与 PATH 中查找可用程序（不执行、不下载）
weiqi engine discover
weiqi engine discover --name katago

# 添加 KataGo（--cmd 重复传入完整 argv）
weiqi engine add --name katago --cmd katago --cmd gtp --cmd -model --cmd <net> \
  --visits 800 --time-ms 2000 --threads 4 --playout-doubling 1.5

# 握手 + boardsize + komi + 一次 genmove
weiqi engine test --name katago

# full 包：只校验 manifest/哈希，或校验后握手试走并写入
weiqi engine setup --verify <full 包目录>
weiqi engine setup --from-dir <full 包目录>

# 显式 HTTPS 下载 full 包归档（仅本次命令联网；强制 SHA-256）
weiqi engine setup --url https://example.com/weiqi-full-cpu.zip \
  --sha256 <64-hex> --name weiqi-full-cpu --dest ~/weiqi-downloads
weiqi engine licenses

weiqi engine list
weiqi engine remove --name katago
```

图形界面在设置页「引擎…」提供同一套能力的可视版本：随包引擎自动发现；选择本地引擎包目录后逐文件校验 SHA-256、展示包大小/许可/来源/第三方声明，确认后后台握手试走并写入 `engines.json`。随包记录只读，自定义记录可启用、停用或移除；应用不会自动联网下载。

- **同名优先级**：随包引擎（可执行文件同目录 `engines/` 下已校验的 manifest）优先；`engines.json` 中同名记录会被忽略并打印警告。`engines.json` 仅用于补充随包没有的引擎（lite 包或自定义名称）。
- `engine add` 会先解析 `--cmd` 的第一个参数：绝对路径直接检查，裸程序名依次在 `WEIQI_ENGINE_PATH`、`PATH` 中查找；成功后打印解析路径、SHA-256 指纹与许可提示，找不到则拒绝写入。`engine list` 额外显示 `resolved` 路径或 `MISSING`。指纹只用于与官方发布值比对，不是可信签名。
- `engine setup --url` 只接受 `https://`，必须同时给 64 位十六进制的 `--sha256` 与单层目录名 `--name`；调用系统 `curl` 下载后校验哈希，再解包（`tar`，zip 回退 `unzip`）并复用 `--from-dir` 的清单校验、握手试走与写配置。下载默认落在 `<配置目录>/downloads/<name>`，可用 `--dest` 改根目录；找不到 curl 或校验失败会给出离线导入指引。除该命令外客户端不会联网下载引擎。
- 可选参数：`--visits`、`--time-ms`、`--threads`、`--playout-doubling`、`--backend cpu|gpu`、`--disable`；`--model` 仅用于校验与展示，不会自动追加到 argv。
- Human SL（推荐，无需命令行）：下载 `weiqi-human-sl-addon-windows-x64-v0.1.1.zip`，解压到 full 包根目录（与 `weiqi-gui.exe` 同级），合并后的相对路径固定为：

  ```text
  <Weiqi>\engines\human-sl\manifest.json
  <Weiqi>\engines\human-sl\b18c384nbt-humanv0.bin.gz
  ```

  应用会自动发现 `engines/*/manifest.json`；重启后 `human_5k`…`human_9d` 直接可用。删除 `engines/human-sl` 即可恢复。请与同版本 full 包搭配使用；manifest 会逐文件校验，版本混用会提示哈希不一致。

  2026-12-03 实测：官方 `v0.1.1` full + add-on 合并后，`human_5k` / `human_1d` / `human_9d` 均为 `available`，`engine setup --verify` 15 个文件通过。
- Human SL（高级，手工接入）：引擎命令必须包含 `-human-model <human-net>`，并在记录中写入 `--human-sl-profile`，例如：

  ```bash
  weiqi engine add --name katago-human \
    --cmd katago --cmd gtp --cmd -model --cmd <net> \
    --cmd -human-model --cmd <human-net> \
    --human-sl-profile rank_5k
  ```

  之后选择 `human_5k` 等档位即可使用对应 profile。
- 配置位置：`$WEIQI_CONFIG_DIR/engines.json`；未设置时使用平台配置目录（Windows `%APPDATA%`、Unix `$XDG_CONFIG_HOME`、macOS `Application Support`）。
- 写入采用同目录临时文件 + 重命名；非法 JSON 会先备份为 `engines.json.bak`，再使用默认配置并提示，不 panic。
- 客户端自身不自动联网下载；Release 的 full 包与 Human SL 扩展是预打包资产，由用户主动下载。不打包/不链接 GPL 引擎（GNU Go/Pachi/Leela Zero 等只能由用户自备并通过通用 GTP 接入）。KataGo 代码为 MIT，模型权重需在下载前核对并记录其许可。
- 低配设备建议先用小模型（如 b6c96 级别，数 MB 到十几 MB）配低 visits；换更大模型前先确认内存、显存与许可。Human SL 模型体积较大，只在使用人类风格档位时下载。
- 未安装或握手失败时，KataGo/Human SL 档位自动降级到最近的纯 Rust 档位并提示；对局前 TTY 下先提供三选一（设置/降级/取消），`--list-opponents` 会标记 `needs engine`。
- 本项目**不自动下载**任何引擎或模型；M3.2 只增强本地发现与导入校验（可执行性、哈希指纹、许可展示），网络获取仍由用户自行完成。

## 本地设置

本地对局会把最近使用的对手档位、棋盘尺寸、贴目与执子颜色写入 `$WEIQI_CONFIG_DIR/settings.json`；未设置时使用平台配置目录（Windows `%APPDATA%\weiqi\settings.json`）。解析优先级为「显式 CLI > 最近设置 > 默认（19 路 / 贴目 7.5 / 执黑）」。

- 首次启动（尚无 `settings.json`、终端可交互且未传显式棋盘/对手/时间/规则参数）会进入首启向导：棋盘 5–19 奇数档、对手（标注可用性或需引擎）、时间制（不限时/绝对/读秒/Fischer）与规则（中国 7.5 / 日本 6.5）；Enter 逐步确认，Esc 任意步跳过并用默认直接开局。选择写入 `settings.json`。
- 重新打开向导：`weiqi local --reset-settings`（删除设置后进入），或 `weiqi settings reset [--no-wizard] [--lang en]`。

- `--ai` 未指定 `--opponent` 时，会复用最近一次 AI 对手；热座对局不会覆盖已保存的对手。
- 写入采用临时文件 + 重命名；非法 JSON 会先备份为 `settings.json.bak`，再回退默认值并提示。
- 本地设置只在磁盘读写，不联网、不采集遥测。

```bash
weiqi settings show                                   # 设置、games 目录与棋谱数、profile/autosave 路径
weiqi settings set --coordinates off                  # 隐藏棋盘坐标（on/off）
weiqi settings set --size 13 --komi 6.5 --opponent novice_20k
```

- `--coordinates` 分别写入 `show_coordinates`；旧版 `settings.json` 缺少该字段时默认开启。
- 复盘分析强度保存为 `review_seconds`（1 / 3 / 8），缺省 3；手写其他值会吸附到最近的档位并提示。
- 复盘自动播放速度保存为 `review_speed`（50 / 100 / 200 百分比），缺省 100；同样吸附非档位手写值。
- `--opponent` 必须是 `--list-opponents` 中的内置档位 id；无参数时拒绝写入。

## 本地档案、棋谱库与续局（M2.1）

完成的对局会自动归档，无需手动保存；全部数据在本机，无账号、无遥测。

```bash
weiqi library list            # 从新到旧列出已归档棋谱
weiqi library show <id>       # 摘要 + SGF 文本
weiqi library delete <id>     # 删除一局
weiqi library review <id>     # 直接打开归档棋谱复盘（可加 --analysis-cmd / --lang）
weiqi library retry <id> --at <手数>   # 错题重试：从该手之前重下
weiqi profile                 # 本机总战绩与各档位战绩
weiqi local --continue        # 恢复上次未完成的对局
```

- 错题重试：`weiqi review --file <sgf>` 中按 `b` 跳到最大失误手（分析面板显示手数），再用 `library retry <id> --at <手数>` 从该手之前重下；人类执该手颜色，对手默认沿用最近使用的 AI 档位（`--opponent` 可覆盖）。练习局不写自动存档、不归档、不计入档案，避免污染棋谱库与战绩。

- 归档位置：`$WEIQI_CONFIG_DIR/games/<UTC时间戳>.sgf`（未设置时为平台配置目录）。文件是标准 FF[4] SGF，`DT` / `RE` / `PB` / `PW` 记录日期、结果与双方名称，可直接用 `weiqi review --file` 或其他工具打开。
- 结果写法：`B+3.5`、`W+R`（认输）、`W+T`（超时）、`0`（平局）；人类一侧记为 `Human`。
- 档案：`$WEIQI_CONFIG_DIR/profile.json`，只在人机对局结束时累计胜负与各档位战绩；热座对局只归档、不计入档案。
- 自动存档：`$WEIQI_CONFIG_DIR/autosave.json`，在落子、悔棋与退出时写入，包含棋盘尺寸/贴目、时间制、双方剩余时间、行棋方、执子颜色、对手档位与完整走子序列。`--continue` 会忽略棋盘/对手/时间参数并原样恢复；对手档位不可用时降级为热座并提示。
- 所有文件采用临时文件 + 重命名原子写入；损坏文件先备份为 `.bak` 再回退，不 panic、不阻塞启动；终局归档后删除自动存档。

## KataGo 配置提示

- `-model` 必须指向本机已下载的模型文件；`-config` 可选，未提供时使用 KataGo 默认配置。
- 客户端在握手后通过 `kata-set-param` 下发 `maxVisits`、`maxTime`（秒）、`numSearchThreads`、`playoutDoublingAdvantage`、`humanSLProfile`；未设置的参数不下发。
- 预算写入请求时 `maxVisits` 优先；配置文件中的 `maxVisits` / `maxTime` 上限不应低于客户端预算，否则后台扫描会被配置截断。
- 建议为分析单独配置 `numAnalysisThreads = 1`，与客户端单进程批处理保持一致，避免与对局引擎争抢 GPU。

时间制参数（`local` 与 `connect` 通用）：

- `--time-system none|absolute|byoyomi|fischer|canadian`：显式选择时间制；省略时按参数推断（报错优先）。
- `--main-time <秒>`：主时限，默认 `0` 表示不限时。
- `--byoyomi <秒>`：读秒每次时长；加拿大制下为每周期时长。
- `--periods <次>`：读秒次数（读秒制专用）。
- `--increment <秒>`：Fischer 每手加秒。
- `--stones-per-period <手>`：加拿大制每周期手数。
- 各时间制的必填/互斥校验由 CLI 完成，非法组合会直接报错。联网双方需使用相同时间制才会匹配。

## TUI 按键（本地 / 联网）

| 按键 | 作用 |
| --- | --- |
| 方向键 / 鼠标 | 移动光标（鼠标点击棋盘，再点同一点落子） |
| `Enter` | 落子 |
| `p` | 停一手（Pass，Enter 确认） |
| `r` | 认输（Enter 确认）；终局后改为复盘 |
| `s` | 保存 SGF（本地，Enter 确认） |
| `c` | 切换棋盘坐标显示（本地/复盘） |
| `m` / `#` | 切换手数显示（本地/复盘） |
| `v` | 切换复盘分析视角（黑/白；胜率、目差、候选与曲线同步翻转） |
| `h` | 提示前 3 个候选，不落子（仅本地） |
| `1/2/3` | 直接落提示面板对应候选（仅本地） |
| `u` | 悔棋，回退人类与 AI 各一手，不退还时间（仅本地） |
| `n` | 终局后再战（Enter 确认；本地/联网） |
| `?` | 打开帮助浮层（任意键关闭） |
| `q` | 退出 |

`h` / `u` 只在本地对局可用；联网模式不响应这两个按键，避免作弊。提示使用独立预算，不阻塞主循环，迟到的分析结果会被丢弃。鼠标仅在本地对局捕获：首次点击移动光标，再次点击同一点落子；计分阶段点击直接标记/取消死子，AI 回合与终局忽略点击；键盘路径始终可用。

## 发布构建与安装

```bash
cargo build --release -p weiqi-client --features external-engine
cargo build --release -p weiqi-gui
cargo build --release -p weiqi-server
```

产物为 `target/release/weiqi`（Windows 下 `weiqi.exe`）、`target/release/weiqi-gui`（Windows 下 `weiqi-gui.exe`）与 `target/release/weiqi-server`。`[profile.release]` 已启用 thin LTO、单 codegen unit 与符号剥离，便于分发。

也可直接安装到 Cargo 的 bin 目录：

```bash
cargo install --path crates/weiqi-client --features external-engine
cargo install --path crates/weiqi-server
```

### 两种官方产物（lite / full-cpu）

| 产物 | 构建方式 | 内容 | 体积 |
| --- | --- | --- | --- |
| `weiqi-lite` | `cargo build --release -p weiqi-client --no-default-features` | 单个 `weiqi` TUI 二进制，零安装、断网保底（不含 GUI） | 5.37 MiB 二进制（5,631,210 字节）/ 2.23 MiB ZIP（2,339,819 字节） |
| `weiqi-full-cpu` | `packaging/assemble-full.{ps1,sh}` | `weiqi`（TUI）+ `weiqi-gui`（原生窗口）+ KataGo CPU/Eigen + 小模型 + 默认 cfg + 运行库 + `LICENSES/` + `engines/manifest.json` | 32,416,251 字节解包（20 个文件）/ 15.58 MiB ZIP（16,338,094 字节；b6c96 + GUI；换大模型更大） |
| `weiqi-setup` | `packaging/build-installer.ps1`（NSIS 3） | 上述 full 目录的单文件安装器，当前用户安装、含快捷方式与卸载器 | 12,830,339 字节（12.23 MiB）EXE |

- 默认 features（`external-engine` / `http-engine`）只是接入代码，不会打包任何引擎或模型；lite 单文件仍无运行时依赖。
- full 包必须用官方 release 与模型现场组装，脚本校验 SHA-256 并记录来源；仓库与 CI 不提交引擎文件，也不打包 CUDA/cuDNN。
- Release workflow 已用 **KataGo v1.15.3 Eigen（Windows x64）+ b6c96 模型**组装并发布 v0.1.1 full 包（32,416,251 字节 / 20 个文件，约 30.91 MiB），并通过 `engine setup --verify`、`--from-dir` 握手试走与干净配置下的 `local --list-opponents` 冒烟；本仓库不保留 `local-engine/` 与 `dist/` 的本地副本。需要本地复现时运行 `packaging/assemble-full.ps1`，输出到 `local-engine/weiqi-full-cpu`。Linux/macOS full 包仍待对应平台的官方资产与 CI 构建。

使用 Release 的 Windows full 包（无需安装）：

```powershell
# 解压 weiqi-full-cpu-windows-x64-v0.1.1.zip 后，在解压目录运行
.\weiqi.exe local --opponent dan_1d
```

客户端会从 exe 同目录的 `engines/manifest.json` 自动发现 KataGo，`kyu_5k`…`max` 直接可用。`dist/` 与 `local-engine/` 仅作为脚本输出目录并已加入 `.gitignore`，本仓库不保留其本地副本；发布资产只在 GitHub Release。

- 详情与 manifest 示例见 `docs/engine-distribution.md` 与 `packaging/README.md`。

### Windows 安装器（未签名）

```powershell
pwsh -NoProfile -File packaging/deliver-full.ps1      # 先刷新 full 目录与 ZIP
pwsh -NoProfile -File packaging/build-installer.ps1   # 再产出安装器并自检
```

安装器脚本从 `local-engine/weiqi-full-cpu`（需先用 `deliver-full.ps1` 生成）打包，产出 `dist/weiqi-setup-windows-x64-v0.1.1.exe`（12,830,339 字节 / 12.23 MiB，SHA-256 `7e3cddf9…b3a7`）与 `.sha256`。安装为当前用户（`%LOCALAPPDATA%\Programs\Weiqi`，无需管理员），创建桌面/开始菜单快捷方式与卸载项，自带 KataGo 与模型——首次使用不必再敲 CLI。脚本会静默安装到 `target/installer-verify`、验证两个 exe / 引擎清单 / HKCU 卸载项 / `version` / `engine setup --verify` / `weiqi-gui --version` / 安装文件哈希与源包一致，再静默卸载并确认目录与注册表项消失（14 项全过）；`-SkipVerify` 可跳过。

安装器**未签名**，SmartScreen 会显示「未知发布者」；代码签名需要组织证书（外部条件，尚未提供）。静默安装：`weiqi-setup-…exe /S /D=C:\path`（`/D` 必须是最后一个参数且不加引号）；静默卸载：`uninstall.exe /S`。

### 离线分发与断网验收（M3.3）

默认构建包含引擎/HTTP 适配器，但仍可完全离线使用：单个二进制、无运行时依赖，不需要 Python/Node/Java，也不自带任何引擎或模型。lite 构建（`--no-default-features`）连适配器也不编入，体积更小。Windows x64 实测 `weiqi.exe` 为 **5.64 MiB**（5,909,504 字节，2026-12-03 本轮 release；含内嵌 `weiqi-session` host 与本轮功能）。该体积**超过**早期 5 MiB 目标；按 `deliver-lan-session-host` 的约定，需记录超限并决定是否用 feature gate/裁剪，本阶段未静默放宽。`external-engine` 只增加 KataGo 适配器，离线可玩不依赖它。Linux/macOS 产物体积由 Release workflow 首次构建后记录。

分发方式：把 `target/release/weiqi`（或 `weiqi.exe`）复制到断网机器即可运行，无需安装步骤；数据写入平台配置目录（Windows `%APPDATA%\weiqi`、Unix `$XDG_CONFIG_HOME/weiqi`、macOS `Application Support/weiqi`），可用 `WEIQI_CONFIG_DIR` 覆盖。Windows 用户也可用 `packaging/build-installer.ps1` 产出的单文件安装器，一条命令完成安装。

断网新机验收清单（全部不联网）：

1. `weiqi version` → 打印 `weiqi 0.1.1 (protocol 3)`。
2. `weiqi local --list-opponents` → `beginner_30k`…`kyu_10k` 为 `available`；`kyu_5k` 及以上为 `needs engine`。
3. `weiqi settings show` → 设置、`games/`、`profile.json`、`autosave.json` 路径均落在配置目录。
4. `weiqi local --size 9 --opponent novice_20k` → 落子、`h` 提示、`u` 悔棋、`q` 退出；再执行 `weiqi local --continue` 能恢复。
5. `weiqi library list` 与 `weiqi profile` → 终局归档与战绩可读。
6. `weiqi engine discover` → 无引擎时给出明确提示；把 `katago` 放入 `<配置目录>/engines/`（或设置 `WEIQI_ENGINE_PATH`）后即可被发现，全程不下载。

可选强引擎（离线）：自行复制 KataGo 二进制与模型到断网机器，放入 `<配置目录>/engines/` 或设置 `WEIQI_ENGINE_PATH`，再执行：

```bash
weiqi engine add --name katago --cmd katago --cmd gtp --cmd -model --cmd <net>
weiqi engine test --name katago
```

`engine add` 会解析程序路径、打印 SHA-256 指纹与许可提示；不联网、不自动下载、不执行未校验文件。之后 `kyu_5k`…`max` 档位可用。

`.github/workflows/release.yml` 的发布流程：

- **标签发布**：推送 `v*` 标签后自动执行：
  1. Ubuntu/macOS/Windows 构建 `weiqi`（TUI）与 `weiqi-gui`，打成 `weiqi-portable-<平台>-<版本>.zip`（含两个可执行文件与 `README.md`）并生成 `.sha256`；
  2. Windows 用固定 URL + SHA-256 下载官方 KataGo v1.15.3 Eigen 与 b6c96 模型，调用 `packaging/assemble-full.ps1` 组装并校验 manifest，产出 `weiqi-full-cpu-windows-x64-<版本>.zip`；
  3. 用 NSIS 构建 `weiqi-setup-windows-x64-<版本>.exe` 并做静默安装/卸载自检；
  4. `release` job 汇总全部资产与 `SHA256SUMS.txt`，用 `gh release create/upload` 创建 Release；重复跑同一标签会覆盖资产。
- **手动触发**：`workflow_dispatch` 需要提供已有标签名，用于重跑发布，不会创建新标签。
- KataGo 与模型不进入仓库；workflow 中固定 `KATAGO_URL` / `KATAGO_SHA256` / `MODEL_URL` / `MODEL_SHA256`，任一哈希不匹配即失败。

发布资产只需要：`weiqi.exe`/`weiqi`、`weiqi-gui.exe`/`weiqi-gui`、`README.md`，以及 full 包内的 KataGo 可执行文件、运行库、模型、`default.cfg`、`engines/manifest.json`、`LICENSES/`。不需要进包的是：`*.pdb`、`*.d`、`*.rlib`、`target/*/.fingerprint`、`incremental/`、`deps/`、`target/{debug,agent-*}` 等构建中间产物。

### 三平台验证现状

- **Windows x64**：本地实际构建并验证；默认 release 单二进制为 5,909,504 字节（约 5.64 MiB，2026-12-03，含内嵌 `weiqi-session` host），**超过**早期 5 MiB 目标，已记录待决策 feature gate/裁剪。full 包、lite 包与安装器均已实测。
- **Linux / macOS**：由 Release workflow 在对应 runner 上构建 GUI + TUI 便携包；尚未做实机对局验收。
- **三平台产物**：`release.yml` 已改为标签自动发布；`v0.1.1` 的 Actions 已全部通过（full/lite/setup、三平台 portable 与 Human SL add-on），资产及 `.sha256` 均已发布。
- **CI 触发方式**：推送 `v*` 标签触发构建 + Release；`workflow_dispatch` 用已有标签重跑。需要 Actions 写权限（`contents: write`，`GITHUB_TOKEN` 自带）。

## 局域网对战（M4；内嵌 host 与手动 IP）

M4 用协议 v3 与本机 Ed25519 设备身份完成局域网对局，不需要账号或中心服务器。两条路径任选：**内嵌 host**（推荐，带房主确认）或**独立服务端 + 手动 IP**（自动匹配）。

### 主路径：内嵌 host 与房主确认

在**房主机器**上启动内嵌 host（`--bind` 缺省为 `0.0.0.0:8080`，可按需改写）：

```bash
cargo run -p weiqi-client -- host --bind 0.0.0.0:8080 --size 19 --main-time 600 --byoyomi 30 --periods 3
```

启动后会打印对手可直接执行的连接命令（形如 `weiqi connect --server 192.168.1.5:8080`）；房主同时通过回环地址进入同一对局。对手在**自己的机器**上执行打印出的命令，例如：

```bash
cargo run -p weiqi-client -- connect --server 192.168.1.5:8080 --size 19 --main-time 600 --byoyomi 30 --periods 3
```

**房主确认**：内嵌 host 要求房主放行加入。对手入队后，房主状态栏显示 `join request from <name> — y accept / n decline`：按 `y` 放行并进入正常匹配；按 `n` 拒绝，对手收到 `Busy`/`host declined` 并结束入队（连接不断开，可再次尝试）。房主自己的入队不会被询问。该确认只作用于内嵌 host；独立 `weiqi-server` 仍按 FIFO 自动匹配。

监听与会话运行在后台 runtime，TUI 保持可响应；按 `q`/Ctrl-C 退出时优雅关闭监听。`--bind 127.0.0.1:0` 由系统分配端口，便于本机联调。

### 手动 IP：独立服务端（无房主确认）

也可以单独启动 `weiqi-server`，双方连接后自动匹配：

```bash
cargo run -p weiqi-server -- --bind 0.0.0.0:8080
# 或：WEIQI_BIND=0.0.0.0:8080 cargo run -p weiqi-server
```

日志会提示对端应使用的地址形状（`ws://<本机局域网IP>:8080`）。健康检查：

```bash
curl http://127.0.0.1:8080/health
```

双方客户端连接到房主的局域网 IP；`--server` 可直接写裸 `host:port`，客户端自动补 `ws://` 与 `/ws`（也可写完整的 `ws://host:port`）：

```bash
# 一方
cargo run -p weiqi-client -- connect --server 192.168.1.5:8080 --size 19 --name alice --main-time 600 --byoyomi 30 --periods 3
# 另一方
cargo run -p weiqi-client -- connect --server 192.168.1.5:8080 --size 19 --name bob --main-time 600 --byoyomi 30 --periods 3
```

双方棋盘尺寸、贴目与时间制一致才会匹配。联网模式支持断线自动重连：连接断开或 20s 收包静默都会触发重连，应用层按 `resume_token` 自动恢复；重连期间状态栏显示 `reconnecting` 与 30s 宽限倒计时，落子被禁用。服务端保留完整历史，宽限内可恢复并轮换令牌；超时判负。终局后按 `n` 重新入队开始下一局。

> 局域网流量未加密、未做连接限流，只应在可信网络中临时使用；公网暴露属于 M5，当前不支持。

## 身份方案与风险

- 首次运行客户端时在平台配置目录生成 `weiqi/identity.json`（Ed25519 密钥对，Unix 下权限 0600）。
- `PlayerId` 为公钥哈希截断，默认显示名 `player-<player_id>`；服务端通过一次性 nonce 挑战应答验签。
- 机器码由系统信息派生，仅用于本机展示与辅助识别。**它是客户端自报数据，不参与鉴权安全判定。**
- 更换硬件、重装系统或删除身份文件都会导致身份变化（视为新玩家）。因此身份**只用于对局匹配与展示，不绑定任何资产**。
- 本地对局不需要账号；除用户显式配置外部引擎或联网外，不发网络请求，也没有遥测。

## 已知限制与待办

作为**本地人机围棋应用**，功能闭环已经完整，但仍不是「完美」：

- 纯 Rust 档位上限约 10k，且没有段位锚点表；`kyu_5k` 及以上必须使用 KataGo / Human SL。
- Human SL 档位顺序尚未校准到单调（2026-12-03 实测 40.0% / 75.0% / 40.0%），只标名义档位。
- 安装器与 exe **未做代码签名**，SmartScreen 会提示未知发布者；需要 Authenticode 证书。
- Linux/macOS 产物由 CI 构建，尚未实机对局验收；自动更新、mDNS 自动发现未实现。
- M5 互联网对战（TLS、账号、限流、公网指标）仍冻结。

完整清单与后续计划见 [docs/roadmap.md](docs/roadmap.md)。

## 阶段路线

| 里程碑 | 内容 | 状态 |
| --- | --- | --- |
| M0 本地骨架 | 规则、TUI、SGF、复盘、启发式 AI、可选 KataGo 适配、设备身份、服务端骨架 | 已完成 |
| **M1 本地棋力平台** | 对手档位、`weiqi-bot`、弱棋力策略、KataGo 强度参数与引擎管理、提示、悔棋、校准、A12 | 已完成（2026-11-28） |
| M2 学习与消遣闭环 | 本地档案/统计、棋谱库、自动存档/续局、错题重试、首次引导、设置、可读性 | 已完成（M2.1/M2.2/M2.3，2026-11-28） |
| M3 本地完美与分发 | 性能与稳定性门、本地引擎发现/导入校验、跨平台打包、离线文档 | 已完成（Windows x64 实测；Linux/macOS 由 CI 构建） |
| M4 局域网对战 | M4.1：现有服务端临时 host + 手动 IP + 免注册身份；M4.2：共享 `weiqi-session`、客户端内嵌 host、房主确认 | 已完成（M4.1 + M4.2；mDNS 自动发现未做） |
| M5 互联网对战 | 现有服务端、匹配、TLS、限流、Docker、指标与压测 | 冻结 |

M1–M3 冻结网络：不修改 `weiqi-server` / `weiqi-protocol` 的协议语义，不实现 TLS/限流/容器/公网指标。M2.1（本地档案、棋谱库、自动存档/续局）、M2.2（错题重试）与 M2.3（首次引导、设置命令、坐标可读性）已完成；M3.1（渲染/内存性能门、复盘快照内存与引擎 panic 演练）、M3.2a（本地引擎发现、导入解析与 SHA-256/许可展示）与 M3.3（默认 release 单二进制、离线发现目录、断网验收清单、release 工作流）已完成；跨平台产物待 CI 首轮验证。M4 自 ADR 019 起解冻且局域网优先：M4.1（服务端 `--bind`、客户端裸 `host:port`、两客户端整局与断线恢复 e2e）与 M4.2（共享 `weiqi-session`、客户端内嵌 host、房主 `y/n` 确认，见 ADR 020）已完成；mDNS 自动发现未做，M5 冻结。

## 许可

MIT
