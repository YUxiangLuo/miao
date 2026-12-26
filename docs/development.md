# 开发指南

Harbor 日常在 Linux 开发、测试与发布，通过 GitHub Actions 统一产出 Linux / OpenWrt（`amd64`、`arm64`）单二进制与 Windows 桌面 NSIS 安装包。Workspace 包含：

- `crates/harbor-core`：配置、REST API、内置 AI 进程/插件托管、内核编排与运行状态机（默认成员）
- `crates/harbor-cli`：CLI 入口（默认成员）
- `desktop/src-tauri`：Windows 窗口、托盘与 UAC 提权外壳（非默认成员，Linux 开发无需 WebKitGTK）
- `frontend-rsbuild`：SolidJS 2.0 控制台，构建到 `public/` 后由 Rust 嵌入
- `ai-agent`：可选按需下载的 `harbor-ai` 伴生引擎（`Bun 1.5 AoT` + `@earendil-works/pi-durable` + `bun:sqlite`）

## 开发入口

全部开发命令经根目录 `./dev.sh` 执行（`./dev.sh help` 查看完整参数）；`scripts/lib/` 为内部构建发布实现，`scripts/tests/` 为脚本单测与 `netns` 验收，`scripts/sing-box/` 为固定内核补丁与 Go 回归。

| 命令 | 用途 |
| --- | --- |
| `./dev.sh test [过滤]` | 无资源纯 Rust 核心测试（无需 Bun / 内核资源） |
| `./dev.sh test --embedded [过滤]` | 构建前端、按需创建临时测试桩并运行带资源测试 |
| `./dev.sh check [all\|core\|rust\|frontend\|ai\|scripts\|windows\|desktop]` | 按范围执行检查；默认 `all`（scripts + frontend + ai + 双资源模式 Rust fmt/Clippy/test） |
| `./dev.sh audit` | 前端、`ai-agent` 与 Rust 依赖审计（需联网与 `cargo-audit`） |
| `./dev.sh types` | 从 Rust serde 模型重新生成 `frontend-rsbuild/src/types/api.ts` |
| `./dev.sh build [native\|amd64\|arm64\|windows-amd64\|desktop\|ai\|all]` | 构建前端与 release 产物（`ai` 编译本机 `harbor-ai` AoT 二进制及 `.zst` 包），缺失或过期时自动准备内核/规则 |
| `./dev.sh kernel [amd64\|arm64\|windows-amd64\|all]` | 重建固定内核与规则（`--kernel-only` 跳过规则） |
| `./dev.sh netns [程序路径]` | Linux 命名空间真实内核隔离验收（默认 `target/release/harbor-cli`） |
| `./dev.sh version vX.Y.Z` | 离线更新 `Cargo.toml`、`Cargo.lock` 与 `ai-agent/package.json`，失败时一起还原 |
| `./dev.sh release [--push]` | 校验发版状态；加 `--push` 后打 tag 并推送触发 GitHub Actions 发布 |

- `check ai` 用仓库根目录的相对输出路径编译、压缩并核对版本。`check all` 还会用真实压缩包跑一次隔离安装和对话测试。单独重跑时先执行 `./dev.sh build ai`，再在 Linux 执行 `HARBOR_AI_TEST_ARCHIVE="$PWD/ai-agent/dist/harbor-ai.zst" ./dev.sh test compiled_companion_roundtrip -- --ignored`。模拟下载源和模型仅监听回环，测试数据全部写入临时目录，无需真实 API Key。
- `check scripts` 需 Bun、ShellCheck、jq（使用临时目录和假命令，不触碰本机服务）。
- 不带 `embedded-assets` 特性时面板返回 503、内核提取返回明确错误；`test --embedded` 仅为缺失内核/规则生成临时桩并自动清理，绝不覆盖已有真实资源。

## GitHub Actions CI 与发布流程

- **快速 CI（[ci.yml](../.github/workflows/ci.yml)）**：推送或 PR 到 `master` 时并行运行 `scripts`、`frontend`、`ai-agent`（含本机 Bun AoT 编译冒烟）、`rust-linux` 与 `rust-windows-cross`（MinGW-w64 交叉 Clippy）。
- **定时审计（[audit.yml](../.github/workflows/audit.yml)）**：每周一 UTC 03:00（及手动触发）运行 `./dev.sh audit`。
- **多平台发布（[release.yml](../.github/workflows/release.yml)）**：推送 `vX.Y.Z` tag 或手动 `workflow_dispatch`（支持 `draft` 与 `expected_version` 校验）触发。

标准发版命令：

```bash
./dev.sh version vX.Y.Z
git commit -am "chore: bump version to vX.Y.Z"
./dev.sh release --push
```

发布前校验标签、版本和现有 Release 状态，锁定 Go 版本及规则集提交。脚本、前端和 Rust 检查通过后才能发布。

1. 在对应平台编译 Linux 双架构静态主程序、Windows NSIS 安装包及五个 AI 伴生包。AI 构建统一从仓库根目录执行 `bun ai-agent/build.ts`，输出在 `dist/ai-bin/`。
2. 所有伴生包都要通过版本检查。Windows 在原生 Runner 上执行安装和对话回归。Linux 的 amd64 和 arm64 各自使用静态测试程序，在宿主和 Alpine 容器中分别检测运行库，安装 glibc 和 musl 包。回归覆盖校验失败后的原程序可用性、工具返回字段、休眠唤醒和会话清空。
3. 组装时解压并检查 ELF 架构与解释器或 PE 架构，核对内核规则、全部 8 个包和 8 个校验文件。先将资源上传至草稿，再逐一比对 [GitHub 资源](https://docs.github.com/en/rest/releases/assets) 的名称、上传状态与 SHA-256 摘要，全部匹配后按 `draft` 选项保留草稿或公开。已有正式 Release 时终止，需使用新版本。清单 `release-manifest.json` 作为工作流产物保留 90 天。

## 本地构建与生产部署

本机构建默认产出 `target/release/harbor-cli`；musl 交叉产物在 `target/{x86_64,aarch64}-unknown-linux-musl/release/harbor-cli`（固定使用仓库 `target/`，需安装 `zig`、`cargo-zigbuild` 及对应 Rust target）。内核构建细节见[内核维护](kernel.md)。

### Arch 生产实例

**本机 systemd `harbor` 是系统出网依赖，普通开发不得停服、重启或裸跑 `cargo run` / 编译产物**（会争用 TUN、Clash API 与面板端口）。

- 路径：程序 `/usr/local/bin/harbor`，配置 `/etc/harbor/config.yaml`，运行目录 `/tmp/harbor-sing-box`，面板 `http://localhost:6161`。
- 只读排查：`systemctl status harbor`、`sudo pgrep -x harbor`、`sudo ss -tlnp 'sport = :6161'`（`/api/status` 的 `data.pid` 为内核子进程）。
- 部署须明确授权（会短暂断网）：

```bash
./dev.sh build
sudo cp /usr/local/bin/harbor "/tmp/harbor.$(date +%s).backup"
sudo bash install.sh ./target/release/harbor-cli
```

## Windows 交叉检查与桌面打包

- **Linux 下交叉检查**：安装 `mingw-w64-gcc` 并执行 `rustup target add x86_64-pc-windows-gnu`，即可运行 `./dev.sh check windows` 完成 Windows 条件编译与 Clippy 校验。
- **Windows 本地打包**：安装 Git for Windows、Rust（MSVC）与 VS C++ 生成工具、Bun、Go 后，在仓库根目录执行 `.\desktop\package.cmd`（PowerShell/CMD）或 `./dev.sh build desktop`（Git Bash，可加 `--refresh-kernel`），产物固定输出到 `dist/harbor-windows-amd64-setup.exe` 及 `.sha256`。覆盖安装前先从托盘退出运行中的 `harbor.exe`。
- **桌面端维护约束**：
  - 参数先校验再提权；`Global\` 互斥量（无权限回退 `Local\`）防多开，已有实例不触发 UAC。
  - 默认以 `1240×800` 居中无边框窗口（`decorations(false)` + `shadow(true)` + `resizable(true)`）启动；窗口初始隐藏并预填 `#F2F4F7` 画布底色，等页面加载完成后单次 `show()` 消除白屏与放大跳变，`--minimized` 保持隐藏至首次托盘唤出。
  - 内核运行于独立进程组并绑定 `KILL_ON_JOB_CLOSE` Job Object；停止先发 `CTRL_BREAK_EVENT`，超时强杀并清理 `sing-tun`；配置变更走停止/启动回滚。
  - 面板仅监听 loopback，端口冲突可回退随机端口；仅通过运行期 `CapabilityBuilder` 针对当前实例精确 origin 开放 6 个内置窗口控制原语（拖动/最小化/最大化/关闭/最大化状态查询），不注册自定义 Tauri 命令；不编入 VPS 部署、自替换升级与 OpenWrt 安装逻辑（路由保持 404），仅允许白名单内的本仓库 HTTPS Release 页经 `explorer.exe` 在默认浏览器打开。
  - 升级 `@tauri-apps/cli` 时同步核对 [installer.nsi](../desktop/src-tauri/nsis/installer.nsi) 中的定制钩子。

## 测试隔离与维护约定

修改 `harbor-core` 前先读[状态与事务](runtime-state.md)与[Profile 路径](profiles.md)；前端约定见[前端开发](../frontend-rsbuild/README.md)。业务路径只能取自已解析的 `AppState`。前端开发服务器默认关闭 API 和 WebSocket 代理。请显式设置 `HARBOR_API` 指向隔离的后端或模拟服务。

- **单元测试**：Linux 下直接跑不带 `--workspace` 的 `cargo test` / `cargo clippy`。测试通过 `spawn_server`（`skip_extract: true`）注入临时配置、运行目录与假内核，严禁读写生产路径或创建真实 TUN。
- **服务端 HTTP 客户端**：统一使用 `no_proxy()`；VPS 凭据走 stdin，主机密钥用 `accept-new`，Hysteria2 固定版本按官方清单校验。
- **`netns` 隔离验收**：需先构建待测程序并通过 `./dev.sh kernel` 准备 `embedded/sing-box-host`（依赖 Bun、curl、OpenSSL、iproute2、util-linux、sysctl 与 sudo）。在独立网络/挂载/PID 命名空间内（总超时 120s，退出即毁，不触公网）验证启停、热重载、订阅故障恢复、面板来源限制、独立代理端口认证，以及双客户端 + 真实 VLESS/SOCKS5 服务端下的直连优先、来源 IP 绑定、TCP/UDP、每节点 DoH 与 `rule`/`global` 热切换。
- **状态投影微基准**：`cargo test -p harbor-core --locked --no-default-features --release benchmark_status_projection -- --ignored --nocapture`（测 0 / 100 / 10000 节点与规则的内存投影，不含 HTTP/内核调用）。
