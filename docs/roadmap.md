# 路线图与待办

本文记录当前发布状态、已知限制与后续计划。README 只保留结论，细节以本文为准。

## 当前状态

- 本地人机对局闭环已完成：规则、计分、时间制、SGF、复盘/教练、棋谱库、自动存档、GUI/TUI 双入口。
- 纯 Rust 档位 30k–10k 离线可用；Windows full 包随附 KataGo v1.15.3 Eigen + b6c96，5k–`max` 开箱可用。
- 局域网对战（M4）可用：内嵌 `weiqi host` 或独立 `weiqi-server` + 手动 IP；M5 互联网冻结。
- 质量门（2026-12-03，Windows x64）：`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace`（951 passed / 0 failed / 8 ignored）通过；full/lite 交付脚本 `pass=15 fail=0`，安装器 `pass=14 fail=0`。
- 2026-12-03 已发布 v0.1.0：Windows full / lite / 安装器 + Linux / macOS 便携包，全部附带 `.sha256` 与 `SHA256SUMS.txt`。已实测下载的 full 包：`engine setup --verify` 15 个文件通过、`weiqi-gui --version` 正常，干净配置下 `dan_1d`/`max` 显示 available。
- 2026-12-03 已发布 [v0.1.1](https://github.com/31i45/Weiqi/releases/tag/v0.1.1)：新增独立的 Human SL 扩展资产 `weiqi-human-sl-addon-windows-x64-v0.1.1.zip`（99,098,382 字节，约 94.5 MiB）。用户只需解压合并到 full 包根目录，`human_5k`–`human_9d` 自动可用，无需命令行。Release 工作流中的 `assemble-human-sl.ps1 -Verify` 已在合并后的官方 full 包上验证 `human_5k`/`human_1d`/`human_9d` 均为 available；全部 15 个资产（含 full/lite/安装器/三平台便携包）与 `.sha256`、`SHA256SUMS.txt` 均已发布。本地也已下载官方 full 与 add-on 合并复验：`engine setup --verify` 15 个文件通过，`human_5k`/`human_1d`/`human_9d`、`dan_1d`/`max` 均 available。
- 2026-12-03 已发布 [v0.1.2](https://github.com/31i45/Weiqi/releases/tag/v0.1.2)：修复 `engines.json` 中失效或同名的旧记录遮住随包引擎的问题；可执行文件同目录 `engines/` 下的随包引擎同名优先，`engines.json` 仅用于补充随包没有的引擎。full / lite / 安装器 / 三平台便携包 / Human SL add-on 共 15 个资产与 `.sha256`、`SHA256SUMS.txt` 均已发布，Actions 全部通过。

## 发布与分发

- [ ] **Windows 代码签名证书**：安装器与两个 exe 仍未签名，SmartScreen 会提示「未知发布者」。需要 OV/EV Authenticode 证书，并把签名步骤接入 Release workflow；证书与口令只能放在 GitHub Secrets。
- [ ] **macOS 公证**：`weiqi-gui` 需要 Developer ID 证书 + notarytool，否则 Gatekeeper 会拦截。
- [ ] **Linux 分发**：当前只有便携 ZIP；后续可提供 AppImage / `.deb`。
- [ ] **三平台实机验收**：Windows x64 已实机验证；Linux/macOS 由 GitHub Actions 首次构建后还需实机跑一局。
- [ ] **发布可复现性**：KataGo v1.15.3 Eigen zip 与 b6c96 模型均固定 URL + SHA-256（见 `.github/workflows/release.yml`），升级时同步更新 README。

## 棋力与校准

- [x] **Human SL 分发**：模型不再塞进 full zip，而是作为独立 Release 资产；`engines/*/manifest.json` 自动发现，解压合并即可用。
- [ ] **Human SL 档位顺序**：2026-12-03 实测 9 路 3 对 × 20 局胜率为 40.0% / 75.0% / 40.0%，顺序非单调；需要更多对局与参数校准，暂不映射人类段位。
- [ ] **纯 Rust 上限**：诚实估算约 10k，且没有段位锚点表；`kyu_5k` 及以上需要 KataGo/Human SL。
- [ ] **更大的模型 / GPU**：full 包只带 CPU/Eigen 与小模型；GPU 用户自行准备 CUDA/cuDNN 或通过 `weiqi engine setup` 导入。

## 功能

- [ ] 自动更新（检查新版本并下载）未实现；当前由用户手动下载 Release 资产。
- [ ] 局域网 mDNS 自动发现未实现；仍使用手动 IP。
- [ ] M5 互联网对战冻结：TLS、账号、限流、Docker、公网指标均未实现。
- [ ] 跨平台安装器：目前只有 Windows NSIS；Linux/macOS 仍为便携 ZIP。

## 工程

- [ ] 定期运行 `cargo deny check licenses bans sources` 与 RustSec advisories。
- [x] 为发布资产生成 SHA-256 汇总文件（Release 附带 `SHA256SUMS.txt`，每个资产旁另有 `.sha256`）。
- [ ] 安装器卸载后残留目录/注册表项的长期回归（当前脚本已覆盖一次静默安装/卸载）。
