# 引擎分发、setup 与纯 Rust 保底

本文件是 `packaging/README.md` 的上层索引；打包细节与 manifest 示例以该文件为准。

## 两种官方产物

| 产物 | 内容 | 体积 | 获取方式 |
| --- | --- | --- | --- |
| `weiqi-lite` | 单个 Rust 二进制（默认含 `external-engine` + `http-engine` 接入代码） | 约 4–6 MB | 直接下载/复制，零安装、断网可玩 |
| `weiqi-full-cpu` | lite + KataGo CPU/Eigen + 小模型 + 默认 cfg + 运行库 + `LICENSES/` + `engines/manifest.json` | 解包 32,416,251 字节（约 30.91 MiB） | `packaging/assemble-full.{ps1,sh}` 用官方 release 现场组装 |

- 仓库与 CI **不提交** KataGo 二进制或模型；Release workflow 在 tag 发布时用固定 URL + SHA-256 下载官方 KataGo 与 b6c96 模型并现场组装 full 包。
- Human SL 模型（`b18c384nbt-humanv0.bin.gz`，约 94.5 MiB）不放进 full zip，而是作为独立资产 `weiqi-human-sl-addon-windows-x64-v*.zip` 发布；用户解压合并到 full 包根目录，最终路径为 `engines/human-sl/manifest.json` 与 `engines/human-sl/b18c384nbt-humanv0.bin.gz`。应用会自动发现 `engines/*/manifest.json`。
- 任何包都不打包 CUDA/cuDNN/OpenCL 运行时；GPU 用户自行安装或通过 setup 导入自带构建。
- 不打包 GNU Go / Leela Zero / Pachi 等 GPL 引擎。

## 发现顺序与同名优先级

1. 可执行文件同目录 `engines/manifest.json` 与 `engines/*/manifest.json`（随包引擎，同名优先）。
2. 配置目录 `engines/manifest.json`（`$WEIQI_CONFIG_DIR` 或平台目录）。
3. 显式 `engines.json`（`weiqi engine add`，只补充随包没有的引擎）。
4. `WEIQI_ENGINE_PATH` → `PATH`（仅 `engine discover`，不执行）。

任一 SHA-256 不匹配、JSON 损坏、路径含 `..` 或绝对路径时，整份清单被忽略并打印警告；**绝不执行未通过校验的文件**。**同名冲突时随包引擎优先**，`engines.json` 中同名记录会被忽略并打印警告。`engines.json` 仅用于补充随包没有的引擎（lite 包或自定义名称）。

## 安装与校验

```bash
weiqi engine setup --verify <full 包目录>   # 只校验 manifest 与全部哈希
weiqi engine setup --from-dir <full 包目录> # 校验 + 握手试走 + 写入 engines.json
weiqi engine licenses                             # 许可、来源、LICENSES/ 路径
weiqi engine test --name katago-cpu               # 握手 + 一次 genmove
```

- `engine add` 解析 `--cmd`、打印 SHA-256 指纹与许可提示，找不到程序则拒绝写入。
- Human SL：命令包含 `-human-model` 且写入 `--human-sl-profile`；随包 manifest 可带 `"human_sl_profile"`。
- 不自动下载、不静默联网；只有显式 `engine setup --url` 会联网：要求 HTTPS、强制 SHA-256 校验，下载后解压并复用 `--from-dir` 的校验/握手/写入流程；`--verify` 不联网。

## HTTP provider（可选，默认关闭）

- 仅支持用户自建的 **localhost** 端点（`http://127.0.0.1:<port>`）；跨机器请用 SSH 端口转发或本机 TLS 反向代理。明文 HTTP 不会发往非本机地址，也不内置公共免费 API。
- 请求：`/v1/genmove`、`/v1/analyze`；Token、超时与预算由配置下发。
- 成功：解析走子/候选；超时映射为超时错误；非法 JSON 映射为协议错误；失败按引擎失败路径重试一次后回退纯 Rust。
- 覆盖测试见 `weiqi-engine-http` 单元测试（success / timeout / bad JSON / 远程主机拒绝）。

## 降级与诚实标注

- 档位后端不可用或引擎启动失败：自动降级到最近的纯 Rust 档位，状态栏只提示一次。
- 纯 Rust 是**离线保底**，不是专业棋力；只标注实测估算（约 10k 上限），不虚构段位。
- `max` 表示设备当前允许的最大预算（默认 10s 级），不是字面无限。
- 锚定校准脚本见 `docs/calibration.md`；真实 KataGo 对局校准未在 CI 运行。
