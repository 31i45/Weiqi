# 引擎打包（lite / full）

本目录只包含**组装脚本**与配置模板，不包含任何 KataGo 二进制或模型。
仓库与 CI 都不提交引擎文件；完整包由脚本用官方 release 现场组装（当前 b6c96 + GUI 包解包 32,416,251 字节 / 20 个文件、ZIP 16,338,094 字节 / 15.58 MiB）。

## 两种官方产物

| 产物 | 内容 | 体积 | 说明 |
| --- | --- | --- | --- |
| `weiqi-lite` | 单个 Rust `weiqi` 二进制（`--no-default-features` 构建，不含 `external-engine` / `http-engine` 适配器与图形界面） | 5.37 MiB 二进制（5,631,210 字节）/ 2.23 MiB ZIP（2,339,819 字节） | 零安装、断网保底，仅纯 Rust 档位；计分可用本地保守死子建议；需 KataGo 请用 full 包或自行带 feature 重建 |
| `weiqi-full-cpu` | lite（`weiqi` TUI + `weiqi-gui` 原生窗口）+ KataGo CPU/Eigen 可执行文件 + 运行库 + 小模型 + `default.cfg` + `LICENSES/` + `engines/manifest.json` | 32,416,251 字节解包（20 个文件）/ 16,338,094 字节 ZIP（15.58 MiB） | 解压即用；启动时校验 SHA-256 |
| `weiqi-setup` | 上述 full 目录的单文件 NSIS 安装器（当前用户安装、快捷方式、卸载器） | 12,830,339 字节（12.23 MiB）EXE | 未签名；脚本自检静默安装/卸载 |
| `weiqi-human-sl-addon` | 独立 Release 资产：Human SL 模型 + `engines/human-sl/manifest.json` + 许可/说明 | 99,098,382 字节（约 94.5 MiB）ZIP | 不并入 full zip；用户解压合并到 full 包根目录即可自动发现 |

GPU、Human SL 与大模型包可沿用同一布局另行组装；**任何包都不打包 CUDA/cuDNN 运行时**，
GPU 用户自行安装驱动/运行时，或通过 `weiqi engine setup` 导入自带构建。

## full 包布局

```
weiqi(.exe)              # TUI/CLI 入口（行为不变）
weiqi-gui(.exe)          # 原生窗口 GUI（双击启动，不依赖终端）
engines/
  manifest.json          # schema/name/command/model/sha256/license/source
  katago/katago(.exe)    # 仅保留 CPU/Eigen 构建
  katago/*.dll           # Windows 运行库（VC/OpenSSL/zlib/libzip），随 exe 一起校验
  katago/default.cfg
  models/<model>
LICENSES/                # KataGo、网络许可与第三方声明
README.md
```

`manifest.json` 示例：

```json
{
  "schema": 1,
  "name": "katago-cpu",
  "command": [
    "engines/katago/katago",
    "gtp",
    "-model",
    "engines/models/model.bin.gz",
    "-config",
    "engines/katago/default.cfg"
  ],
  "model": "engines/models/model.bin.gz",
  "sha256": {
    "engines/katago/katago": "<hex>",
    "engines/katago/default.cfg": "<hex>",
    "engines/models/model.bin.gz": "<hex>"
  },
  "license": "MIT + KataGo Neural Network License",
  "source": "https://github.com/lightvector/KataGo/releases"
}
```

Human SL 包可额外提供可选的 `"human_sl_profile": "rank_5k"`（或 `rank_20k`…`rank_9d`），
使随包引擎计入 Human SL 档位；`weiqi engine profiles` 会据此显示可用性。

客户端发现顺序：显式 `engines.json` → 可执行文件同目录 `engines/manifest.json`
→ 配置目录 `engines/manifest.json`。任一哈希不匹配、JSON 损坏或路径包含
`..`/绝对路径时，整份清单被忽略并打印警告，**不会执行未校验的文件**。
显式配置与随包记录重名时，随包记录优先；`engines.json` 中同名记录会被忽略并打印警告。`engines.json` 仅用于补充随包没有的引擎（lite 包或自定义名称）。

## 组装

CI 的 `Release` 工作流在手动触发时通过 `platform` 选择 `ubuntu-latest` / `macos-latest` /
`windows-latest`，再传入对应平台的 KataGo zip URL 与 SHA-256；full 包按平台上传。
`assemble-full.sh` 会依次尝试 `unzip`、`7z`、`python3 -m zipfile` 解压。

PowerShell：

```powershell
./packaging/assemble-full.ps1 `
  -KataGoUrl https://github.com/lightvector/KataGo/releases/download/v1.15.3/katago-v1.15.3-eigen-windows-x64.zip `
  -KataGoSha256 <hex> `
  -ModelUrl https://example.invalid/model.bin.gz -ModelSha256 <hex> `
  -OutputDir local-engine/weiqi-full-cpu
```

Bash（Linux/macOS）：

```bash
cargo build --release -p weiqi-client
./packaging/assemble-full.sh \
  --katago-url https://github.com/lightvector/KataGo/releases/download/v1.15.3/katago-v1.15.3-eigen-linux-x64.zip \
  --katago-sha256 <hex> \
  --model-url https://example.invalid/model.bin.gz --model-sha256 <hex> \
  --output local-engine/weiqi-full-cpu
```

脚本会：校验输入哈希 → 解压并保留 KataGo 可执行文件与运行库（Windows `.dll`、
Linux `.so*`、`cacert.pem`）→ 复制 `weiqi` 与 `weiqi-gui` 二进制、模型、`default.cfg` 与
`LICENSES/` → 生成 `engines/manifest.json` 与 `README.md`。运行库哈希一并写入
manifest，缺失或被篡改时拒绝执行。不下载、不复制 CUDA/cuDNN/OpenCL 运行时。
`-GuiBinary` 可指定 GUI 可执行文件路径，默认 `target/release/weiqi-gui(.exe)`；
缺失时脚本直接报错退出，不会静默产出缺少 GUI 的包。

`assemble-full.ps1` 组装后会重新读取 `engines/manifest.json`，逐项比对磁盘文件的
SHA-256，不一致直接报错；`assemble-full.sh` 在存在 `target/release/weiqi-gui` 时
也会一并组装 GUI（也可用 `--gui` 显式指定）。

### 组装参数与输出（2026-12-03；仓库不保留该目录）

| 项目 | 值 |
| --- | --- |
| 引擎 | KataGo v1.15.3 Eigen Windows x64 |
| 引擎 zip SHA-256 | `9f73203373b6d4795bae9ad4b5e36fb83dc3cf3f1c56ea5f086656b7a174d240` |
| 模型 | `kata1-b6c96-s175395328-d26788732.txt.gz`（官方 Networks 页） |
| 模型 SHA-256 | `48d6754de3c4754f95bf6a5ca40957a49e5e915aaaeede133a17b9ccf8fa5fcb` |
| 输出 | `local-engine/weiqi-full-cpu`（脚本默认输出可先到 `dist/` 再移入；按下方命令可重新生成），含 `weiqi.exe` 与 `weiqi-gui.exe`，32,416,251 字节 / 20 个文件 |
| 已验证 | `engine setup --verify`、`--from-dir` 握手 + genmove、`engine test`、干净配置 `local --list-opponents`、`weiqi-gui --version`（重定向输出） |

重建命令：

```powershell
cargo build --release -p weiqi-client
cargo build --release -p weiqi-gui
./packaging/assemble-full.ps1 `
  -KataGoZip <katago-v1.15.3-eigen-windows-x64.zip> -KataGoSha256 9f73... `
  -Model <kata1-b6c96-s175395328-d26788732.txt.gz> -ModelSha256 48d6... `
  -OutputDir local-engine/weiqi-full-cpu
```

## 校验与导入

```bash
weiqi engine setup --verify local-engine/weiqi-full-cpu          # 只校验清单与全部哈希，不执行
weiqi engine setup --from-dir local-engine/weiqi-full-cpu       # 校验 + 握手试走 + 写入 engines.json
weiqi engine licenses                                   # 查看随包许可、来源与 LICENSES/ 路径
```

`weiqi engine setup --url ...` 是显式联网：仅该命令调用系统 `curl`，必须同时提供
64 位十六进制的 `--sha256` 与单层目录名 `--name`；下载后校验哈希、解包，再复用
`--from-dir` 的清单校验、握手试走与写配置。不会静默重试或后台下载。

## 端到端冒烟

Windows x64 可重复运行 full 包端到端脚本（默认重建 release 并复制进包）：

```powershell
pwsh -NoProfile -File packaging/e2e-full.ps1
```

脚本在临时 `WEIQI_CONFIG_DIR` 下验证 `version`、`weiqi-gui --version`（重定向输出精确匹配，不启动窗口）、
`local --list-opponents` 发现随包引擎、`engine setup --verify`、`--from-dir`
握手/genmove/写配置、`engine test`、`library review missing-id` 与非 TTY
`--select-opponent` 的预期失败，最后输出 `RESULT pass=N fail=M`。2026-12-02
Windows x64 本轮实测 `RESULT pass=10 fail=0`（`version` 46.8/49.8 ms，`--list-opponents` 81.0/82.9 ms）。

## 交付打包

```powershell
pwsh -NoProfile -File packaging/deliver-full.ps1
```

脚本会重建 release 并刷新 full 包（TUI + GUI 两个 exe），产出：

- `dist/weiqi-full-cpu-windows-x64-v0.1.1.zip`：16,338,094 字节（15.58 MiB），含 `weiqi.exe` 与 `weiqi-gui.exe`，SHA-256 `bd1cb1077c810e99372435a99665245d2565658d1ebd4595c65600a0d619c2db`；ZIP 内 20 个文件共 32,416,251 字节
- `dist/weiqi-lite-windows-x64-v0.1.1.zip`：2,339,819 字节（2.23 MiB），仅 `weiqi.exe`，SHA-256 `0abaa47eca3629fb4d29dcc57218b93b3bde3aefbd6824933435dcbb7c11472f`；ZIP 内 2 个文件共 5,631,210 字节

每个 zip 旁生成 `.sha256`；脚本随后解压到临时目录验证两个 exe 的 version、档位可用性、
`engine setup --verify`、GUI `--version`（重定向输出精确匹配 `weiqi-gui 0.1.1 (protocol 3)`）、
两个 exe 的图标（32×32）、`weiqi-gui.exe` 的 PE subsystem=2（GUI），以及 ZIP 清单与
解压结果一致。2026-12-03 本轮实测 `RESULT pass=15 fail=0`。

## Windows 安装器

```powershell
pwsh -NoProfile -File packaging/build-installer.ps1
```

需要 NSIS 3（`winget install NSIS.NSIS`，或已在 `C:\Program Files (x86)\NSIS`）。脚本读取
`local-engine/weiqi-full-cpu`，编译 `installer.nsi`，产出
`dist/weiqi-setup-windows-x64-v0.1.1.exe`（12,830,339 字节 / 12.23 MiB，SHA-256
`7e3cddf9e450aabe57d1a25b5f0c5396642803d305d5119cc8af00ddeb95b3a7`）与 `.sha256`。

安装行为：当前用户安装（`%LOCALAPPDATA%\Programs\Weiqi`，不需要管理员），创建桌面与开始菜单
快捷方式、HKCU 卸载项与 `uninstall.exe`；静默安装（`/S`）跳过快捷方式，便于自动化验收。
安装包自带 KataGo 与模型，首次使用无需 CLI。

脚本随后做 14 项自检：静默安装退出码、两个 exe / `uninstall.exe` / `engines/manifest.json`
落地、卸载项 `DisplayVersion=0.1.1`、安装后 `weiqi version`、`engine setup --verify`、
两个 exe 的 SHA-256 与源包一致、`weiqi-gui --version`、静默卸载退出码、安装目录与注册表项移除；
`-SkipVerify` 可跳过。安装器**未签名**，SmartScreen 会提示「未知发布者」，签名需要组织证书。

## Human SL 扩展（独立资产）

Human SL 模型（约 94.5 MiB）**不放进 full zip**，由 `packaging/assemble-human-sl.ps1` 生成独立资产：

```powershell
pwsh -NoProfile -File packaging/assemble-human-sl.ps1 `
  -FullDir local-engine/weiqi-full-cpu `
  -ModelPath local-engine/human-sl/b18c384nbt-humanv0.bin.gz `
  -OutputDir dist -Verify
```

产物 `dist/weiqi-human-sl-addon-windows-x64-v0.1.1.zip` 为 99,098,382 字节，SHA-256
`02e214ade3e026ed95f4e9c5ca22e9cf23b938615d1da78ad311f3ee57d62a5a`，内含：

```text
engines/human-sl/manifest.json
engines/human-sl/b18c384nbt-humanv0.bin.gz
engines/human-sl/LICENSES/README.txt
HUMAN-SL-README.txt
```

用户把它解压到 full 包根目录（与 `weiqi-gui.exe` 同级）即可；客户端会扫描
`engines/*/manifest.json` 并自动注册。`-Verify` 会临时把扩展合并进 full 目录、用干净
`WEIQI_CONFIG_DIR` 运行 `--list-opponents`，确认 `human_5k` / `human_1d` / `human_9d`
均为 `available`，然后移除合并目录，避免被后续安装器打包。

## 许可

- KataGo 代码：[MIT](https://github.com/lightvector/KataGo/blob/master/LICENSE)
- KataGo 网络（含 Human SL）：[KataGo Neural Network License](https://katagotraining.org/network_license/)
- 官方下载：[KataGo Releases](https://github.com/lightvector/KataGo/releases)、[网络列表](https://katagotraining.org/networks/)

不要打包 GNU Go、Leela Zero、Pachi 等 GPL 引擎，也不要打包 NVIDIA CUDA/cuDNN 运行时。

## 可复现性

- 只使用官方 release 与模型，记录最终 URL、版本与 SHA-256。
- 组装脚本拒绝哈希不匹配的输入。
- 打包后在目标平台执行 `weiqi engine licenses` 与 `weiqi engine test --name katago-cpu` 冒烟。
- 不联网更新、不后台下载、无遥测。
