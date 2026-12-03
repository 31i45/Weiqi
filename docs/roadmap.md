# 路线图与待办

本文记录当前发布状态、已知限制与后续计划。README 只保留结论，细节以本文为准。

## 当前状态

- 本地人机对局闭环已完成：规则、计分、时间制、SGF、复盘/教练、棋谱库、自动存档、GUI/TUI 双入口。
- 纯 Rust 档位 30k–10k 离线可用；Windows full 包随附 KataGo v1.15.3 Eigen + b6c96，5k–`max` 开箱可用。
- 局域网对战（M4）可用：内嵌 `weiqi host` 或独立 `weiqi-server` + 手动 IP；M5 互联网冻结。
- 质量门（2026-12-03，Windows x64）：`cargo fmt --check`、`cargo clippy -D warnings`、`cargo test --workspace`（949 passed / 0 failed / 8 ignored）通过；full/lite 交付脚本 `pass=15 fail=0`，安装器 `pass=14 fail=0`。

## 发布与分发

- [ ] **Windows 代码签名证书**：安装器与两个 exe 仍未签名，SmartScreen 会提示「未知发布者」。需要 OV/EV Authenticode 证书，并把签名步骤接入 Release workflow；证书与口令只能放在 GitHub Secrets。
- [ ] **macOS 公证**：`weiqi-gui` 需要 Developer ID 证书 + notarytool，否则 Gatekeeper 会拦截。
- [ ] **Linux 分发**：当前只有便携 ZIP；后续可提供 AppImage / `.deb`。
- [ ] **三平台实机验收**：Windows x64 已实机验证；Linux/macOS 由 GitHub Actions 首次构建后还需实机跑一局。
- [ ] **发布可复现性**：KataGo v1.15.3 Eigen zip 与 b6c96 模型均固定 URL + SHA-256（见 `.github/workflows/release.yml`），升级时同步更新 README。

## 棋力与校准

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
- [ ] 为发布资产增加 GitHub Actions 产物的 SHA-256 汇总文件（当前每个资产旁带 `.sha256`）。
- [ ] 安装器卸载后残留目录/注册表项的长期回归（当前脚本已覆盖一次静默安装/卸载）。
