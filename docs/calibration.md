# 纯 Rust 引擎校准

纯 Rust 对手是**零安装、离线、确定性可复现的保底后端**，不是专业棋力承诺。
本文记录校准方法、可复现命令与已知限制；任何未在本机实际运行的数字都不得写成
已测结果。

## 目标与诚实边界

- 纯 Rust 只做行为完整：会 Pass/Resign、避开自打吃与填真眼、有基础提子/打吃/
  连接/分断与官子意识，19 路单次决策目标 < 500 ms（release）。
- 估算上限约 **10k**（`kyu_10k`），`kyu_5k` 及以上需要 KataGo / Human SL。
- 不做 MCTS/神经网络军备竞赛；浅层战术检查只有 1–2 层，用来避免明显崩盘。

## 口径结论（2026-12-02）

双轨处理，不把纯 Rust 与 KataGo 的等级问题混为一谈：

1. **纯 Rust（30k–10k）永久定性为「相对强度」**，不映射人类段位。证据：对 50 visits
   KataGo 为 0/20 且 20 局全部 500 手触顶；9 路 1/5 visits 同样 0%。既然连极低
   visits 的 KataGo 都赢不了一局，任何人类段位换算都没有依据。UI 用 `~` 前缀与
   「等级与校准」弹窗明确说明。
2. **KataGo 档位（5k–5d、Max）** 的强度由 KataGo 提供；**Human SL 档位**遵循官方
   Human SL 等级定义，但模型不随包分发，需用户从官方下载后通过「引擎…」导入，
   未安装时显示「需要模型」。
3. **不宣称任何档位等同于权威人类段位**。真正的人类段位锚定需要真实人类对局样本，
   不在单机软件的能力范围内；继续伪造锚点只会损害可信度。

## 校准一：纯 Rust 档位自对弈单调性

- 棋盘：9 路，贴目 7.5。
- 对局：相邻档位每对 40 局，交替黑白，固定种子，最多 120 手后按区域法分数判胜。
- 目标：强档对相邻弱档胜率落在 **55%–75%**，整条阶梯单调。
- 可复现：

  ```bash
  cargo test -p weiqi-bot --test calibration -- --ignored --nocapture
  ```

- 结果状态：**已重跑**（2026-11-28，release，Task 8 战术安全改动后）：

  | 强档 | 相邻弱档 | 胜率 |
  | --- | --- | --- |
  | `beginner_25k` | `beginner_30k` | 55.0% |
  | `novice_20k` | `beginner_25k` | 62.5% |
  | `kyu_15k` | `novice_20k` | 67.5% |
  | `kyu_10k` | `kyu_15k` | 60.0% |

  为保持单调且落入 55%–75%，Task 8 后把 `beginner_25k` 调整为失误 75% /
  温度 3.0 / 池 8，`novice_20k` 为 65% / 2.4 / 7，`kyu_15k` 为 38% / 1.6 / 6；
  `beginner_30k` 与 `kyu_10k` 不变。固定种子下结果可复现。

- 结果状态：**2026-11-29 复跑通过**（计分死子建议与进入计分自动预填改动后，
  release，同一固定种子）：四对 160 局、总耗时 **138.40 s**；胜率与上表完全一致
  （55.0% / 62.5% / 67.5% / 60.0%），阶梯仍单调且全部落在 55%–75%。说明本轮
  改动只影响计分建议，不影响纯 Rust 落子质量；该阶梯仍是**内部相对强度**，
  不是人类段位锚定。

## 校准二：纯 Rust vs KataGo 固定 visits 锚点

- 棋盘：默认 19 路，贴目 7.5；可用 `CALIBRATION_BOARD` 改为 5–19 路。
- 引擎：本机 KataGo GTP，固定 `maxVisits`（默认 50），单线程。
- 对局：每个档位默认 20 局（`CALIBRATION_GAMES`），交替黑白，最多 500 手
  （`CALIBRATION_MAX_MOVES`）；终局按结果或当前分数判胜。
- 档位：`CALIBRATION_BOTS` 为逗号分隔的纯 Rust 档位 id（默认 `kyu_10k`），
  按顺序逐个对 KataGo；遇到未知 id 会打印可用档位并跳过该 id。
- 环境变量一览：

  | 变量 | 默认值 | 含义 |
  | --- | --- | --- |
  | `KATAGO_CMD` / `KATAGO_BIN` | 未设置则跳过 | KataGo 启动命令（`KATAGO_BIN` 自动追加 `gtp`） |
  | `KATAGO_VISITS` | 50 | KataGo 每手 visits |
  | `CALIBRATION_GAMES` | 20 | 每个档位的局数 |
  | `CALIBRATION_BOARD` | 19 | 棋盘尺寸 |
  | `CALIBRATION_MAX_MOVES` | 500 | 单手数上限 |
  | `CALIBRATION_BOTS` | `kyu_10k` | 逗号分隔的纯 Rust 档位 id |

- 运行：

  ```bash
  # 方式 A：完整命令（按空白拆分）
  KATAGO_CMD="katago gtp -model /path/to/net.bin.gz" \
  KATAGO_VISITS=50 CALIBRATION_GAMES=20 \
  cargo test -p weiqi-bot --test calibration pure_rust_vs_katago_fixed_visits \
    -- --ignored --nocapture

  # 方式 B：只给二进制，自动追加 gtp
  KATAGO_BIN=/path/to/katago KATAGO_VISITS=200 \
  cargo test -p weiqi-bot --test calibration pure_rust_vs_katago_fixed_visits \
    -- --ignored --nocapture
  ```

  PowerShell 示例（小棋盘低 visits 矩阵）：

  ```powershell
  $env:KATAGO_CMD = 'D:\...\katago.exe gtp -model D:\...\kata1-b6c96-...txt.gz -config D:\...\default.cfg'
  $env:KATAGO_VISITS='1'; $env:CALIBRATION_GAMES='4'
  $env:CALIBRATION_BOARD='9'; $env:CALIBRATION_MAX_MOVES='120'
  $env:CALIBRATION_BOTS='kyu_10k,kyu_15k'
  cargo test -p weiqi-bot --test calibration pure_rust_vs_katago_fixed_visits \
    --release -- --ignored --nocapture
  ```

- 输出：每局手数、胜者，以及每个档位一行「bot × visits × size × games」汇总
  （胜率、总耗时、触顶手数局数）。等级估算依赖硬件、模型与固定的 visits
  锚点，脚本不会虚构段位；需要人工对照锚点表解读。
- 结果状态：**2026-11-28 20 局锚点校准已完成**。Windows x64、KataGo v1.15.3
  Eigen（CPU，4 线程）+ b6c96 模型、固定 50 visits、19 路：纯 Rust `kyu_10k`
  **0/20**，总耗时 **1392.93 s**，20 局全部到 500 手上限。该结果说明 50 visits
  的 KataGo 已远超纯 Rust 上限；由于全部触顶且无锚点表，**仍不据此估算段位**。
- 结果状态：**2026-11-29 小矩阵相对锚点已完成**（9 路、120 手、每档 4 局、
  `kyu_10k` 与 `kyu_15k`）：1 visit 与 5 visits 下两个档位均 **0.0%**，8/8 局
  触顶 120 手（详见结果记录）。这是**小棋盘、低 visits 的相对锚点**，只用于
  观察纯 Rust 与不同 visits 的差距，**不映射段位**。

## 校准三：Human SL 档位（2026-12-03）

### 已验证事实

- 模型：官方 `b18c384nbt-humanv0.bin.gz`（v1.15.0 release 资产），大小
  **99,066,230** 字节，SHA-256
  `637746e44f0efe00ad1245a50aa9bbf0716efe364c43965ead97bd6835d84ab5`，
  MD5（官方 `x-goog-hash`，base64）`3HziQUEbBe8qVBbWQGMTpA==`；gzip 可完整解压
  （107,185,997 字节）。
- 引擎：随包 KataGo v1.15.3（Eigen CPU）+ `kata1-b6c96-s175395328-d26788732.txt.gz`。
  同时传 `-model` 与 `-human-model` 可正常加载，启动日志确认
  `Loaded human SL model` 与 `Human SL model name: b18c384nbt-humanv0`。
- 运行期切换：`kata-set-param humanSLProfile rank_10k|rank_5k|rank_1k|rank_5d`
  全部返回成功，`kata-get-param humanSLProfile` 回读值一致；`genmove` 正常。
- 应用路径：`weiqi engine add --human-sl-profile <profile> ...`
  （argv 内含 `-human-model`）后，`weiqi engine test --size 9 --komi 7.5`
  四个档位均握手成功并落子（分别返回 `(5,5)`/`(6,5)`），无需绕过参数层。

### 9 路相邻档位阶梯（实测，未达单调）

- 棋盘 9 路、贴目 7.5，每手 50 visits，手数上限 120；每对 20 局、交替黑白；
  两个真实 KataGo 进程各带一个 `humanSLProfile`。
- 结果：

  | 强档（按官方档位名） | 相邻弱档 | 强档胜率 | 耗时 | 黑胜局数 |
  | --- | --- | --- | --- | --- |
  | `rank_5k` | `rank_10k` | **40.0%** | 226.56 s | 12 / 20 |
  | `rank_1k` | `rank_5k` | **75.0%** | 218.42 s | 11 / 20 |
  | `rank_5d` | `rank_1k` | **40.0%** | 1018.35 s | 8 / 20 |

- 三对共 60 局全部在 120 手内分胜负，无触顶。9 路下 20 局的标准误约 ±11%，
  40% 与 50% 的差异不显著；结论是 **9 路不能证明 Human SL 档位单调**，
  `rank_5d` 对 `rank_1k` 甚至与 `rank_5k` 对 `rank_10k` 同向偏低。

### 结论与口径

- Human SL 档位来自官方模型定义，**加载、切换、落子链路已实测可用**；
  这部分从此不再是 NOT RUN。
- **不把 9 路 Human SL 档位当作强度阶梯**：官方 Human SL 面向 19 路人类棋谱
  训练，9 路属于分布外；本机 19 路单局参考（`rank_5k` 执黑 221 手负于
  `rank_10k`，158 s）样本为 1，不足以判读。19 路完整阶梯成本约每对 5–8 小时，
  未在本轮执行。
- 因此产品继续沿用既有口径：Human SL 表示「官方档位定义」，**不宣称**相邻档位
  的强弱已被验证，也不映射到权威人类段位；建议在 19 路使用 Human SL。

### 复现命令

```powershell
$env:KATAGO_CMD='<katago.exe> gtp -model <b6c96 模型> -config <default.cfg> -override-config logDir='
$env:HUMAN_SL_MODEL='<b18c384nbt-humanv0.bin.gz 的绝对路径>'
$env:HUMAN_SL_GAMES='20'; $env:HUMAN_SL_VISITS='50'
$env:HUMAN_SL_PROFILES='rank_10k,rank_5k,rank_1k,rank_5d'
$env:HUMAN_SL_BOARD='9'; $env:HUMAN_SL_MAX_MOVES='120'
cargo test -p weiqi-bot --test calibration human_sl_ladder_calibration -- --ignored --nocapture
```

## 方法说明与限制

- **分数估计**：`estimate_score(state, color)` 复用规则层的区域法/数目法计分，
  含贴目与提子；日本规则下未标记死子，因此对含死子的终局只是近似。
- **Pass/Resign**：对手 Pass 后按己方视角重新评估；不落后或最大增值 ≤ 2 目时
  Pass；仅在接近填满且目差远超可追范围时保守 Resign。
- **战术安全**：对启发式前 8 个候选模拟落子，再让对手走一手最佳启发式应手，
  惩罚自打吃、己方被叫吃与对手直接提子；同时奖励有气数的连接/分断。
- **阶段判断**：手数达到棋盘面积一半后视为官子；官子阶段一二线仅在确实得目时
  不被惩罚，开局/中盘的无效单官会被降权。
- **可复现**：固定种子 + 坐标第二排序键，同一局面输出确定。
- **不是专业棋力**：以上只降低低级错误，无法替代 KataGo/Human SL；强棋力请使用
  官方 full 包或 `weiqi engine setup`。

## 结果记录模板

实测后在本节追加，注明日期、平台、CPU/GPU、KataGo 版本、模型、visits 与局数：

| 日期 | 平台 | 对手（visits） | 局数 | 纯 Rust 胜率 | 备注 |
| --- | --- | --- | --- | --- | --- |
| 2026-11-28 | Windows x64 / CPU | KataGo v1.15.3 Eigen + b6c96（50） | 20 | 0.0% | 20 局均到 500 手上限，1392.93 s；不定级 |
| 2026-11-29 | Windows x64 / CPU | KataGo v1.15.3 Eigen + b6c96（9 路 / 1 visit） | 4 / 档位（2 档） | `kyu_10k` 0.0%，`kyu_15k` 0.0% | 各档 4/4 局触顶 120 手；2.65 s / 3.96 s；小棋盘低 visits 相对锚点，不映射段位 |
| 2026-11-29 | Windows x64 / CPU | KataGo v1.15.3 Eigen + b6c96（9 路 / 5 visits） | 4 / 档位（2 档） | `kyu_10k` 0.0%，`kyu_15k` 0.0% | 各档 4/4 局触顶 120 手；9.84 s / 9.50 s；小棋盘低 visits 相对锚点，不映射段位 |
| 2026-12-03 | Windows x64 / CPU | Human SL v0 + b6c96（9 路 / 50 visits） | 3 对 × 20 | —（无纯 Rust） | 强档胜率 40.0% / 75.0% / 40.0%，**档位顺序非单调**；加载与切换 PASS，不映射段位 |
| 待测 | — | KataGo（200） | 100 | — | 需完整统计 |

表中 2026-11-29 两行是**小棋盘（9 路）、低 visits（1 / 5）的相对锚点**，只用于
观察纯 Rust 与不同 visits 的差距，**不映射段位**；且所有对局均触顶 120 手，
只能说明该配置下 KataGo 仍全面占优，无法据此区分 `kyu_10k` 与 `kyu_15k`。
