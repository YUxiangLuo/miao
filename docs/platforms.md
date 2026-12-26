# 平台与运行说明

Harbor 随 GitHub Release 统一发布 Linux / OpenWrt 单文件二进制与 Windows 桌面安装包。由于需创建 TUN 网卡，运行时均需 root 或管理员权限。

| 项目 | Linux / OpenWrt | Windows 桌面版 |
| --- | --- | --- |
| 分发产物 | `harbor-linux-{amd64,arm64}`（静态 musl） | `harbor-windows-amd64-setup.exe`（NSIS 安装包） |
| 默认监听 | `127.0.0.1:6161`（可指定管理设备） | `127.0.0.1:6161`（端口冲突自动回退） |
| 权限与单实例 | root / `sudo`；TUN 与端口互斥 | 启动经 UAC 提权；命名互斥量防多开并唤出已有窗口 |
| 开机自启 | systemd 服务（OpenWrt 按系统方式配置） | 托盘勾选「开机自启」（最高权限登录计划任务，免 UAC） |
| 更新与 VPS 部署 | 支持应用内自升级与 SSH 部署 VPS | 支持检查更新并在浏览器打开 Release 下载页；不含 VPS 部署 |

## 访问与持久化

**升级前先确认管理通道。** v0.58.0 起各平台默认仅监听 IPv4 回环地址。之前通过局域网 IP 访问的用户，升级后需改用下列方式之一。控制面没有独立登录，任何获准访问的程序均有管理权限，包括读取本地配置和确认 AI 操作。独立代理端口的认证只保护对应代理入口。

- **推荐用 SSH 隧道。** 在管理机上执行 `ssh -N -L 127.0.0.1:16161:127.0.0.1:6161 user@gateway`，然后打开 `http://127.0.0.1:16161`。将主机、用户和远端端口换成实际值。
- **局域网直连。** 在 Linux / OpenWrt 为 Harbor 进程设置 `HARBOR_PANEL_CLIENTS=192.168.1.10,192.168.1.11`，重启后用设备的 IPv4 地址访问。列表填写管理机的源 IPv4 地址，逗号分隔，不支持网段或通配符。配置后监听 `0.0.0.0`，仅接受回环与列出的对端。直连 HTTP 为明文，限受控管理网络，需配合防火墙与固定地址。systemd 可在服务覆盖文件的 `[Service]` 节写入 `Environment="HARBOR_PANEL_CLIENTS=192.168.1.10"`，OpenWrt 可在 procd 实例中使用 `procd_set_param env HARBOR_PANEL_CLIENTS=192.168.1.10`。
- **受信反向代理。** Linux / OpenWrt 可设置 `HARBOR_PANEL_ORIGIN=https://panel.example.com`，有非默认端口时写明端口，末尾不加斜杠。代理需验证用户身份，保留原始 `Host` 与 `Origin`，支持 SSE 与 WebSocket。推荐代理和 Harbor 同机，仅监听回环。跨机时只允许代理的源 IP，禁止客户端绕过代理直连后端。

来源检查覆盖面板、HTTP API、事件流与 WebSocket。服务按 TCP 对端校验，忽略转发地址头。默认接受 `localhost` 或 IPv4 字面量作为主机名，浏览器应同源访问。设置 `HARBOR_PANEL_ORIGIN` 本身不会开放监听或验证身份。访问审计只记录对端 IP、匹配的路由模板、操作方法和状态码，不记录请求正文和查询参数。代理后的真实用户身份由代理审计。Windows 桌面版始终使用回环地址，不读取以上环境变量。

AI 伴生进程与内部工具回调只监听 `127.0.0.1` 随机端口，用每次启动生成的独立令牌校验。配置、凭据、会话和日志位置见 [Profile 文件位置](profiles.md#文件位置)。

## 下载与校验

使用 `gh` 下载并校验（`arm64` 替换文件名即可；也可浏览器下载二进制与同名 `.sha256` 后执行 `sha256sum -c`）：

```bash
repo=YUxiangLuo/miao
asset=harbor-linux-amd64
tag=$(gh release view --repo "$repo" --json tagName -q .tagName) &&
gh release download "$tag" --repo "$repo" --pattern "$asset" --pattern "$asset.sha256" &&
sha256sum -c "$asset.sha256"
```

校验通过后按 [README](../README.md#安装与启动) 启动。注意：`install.sh` 自动下载与应用内升级使用匿名 GitHub 请求，不继承本机 `gh` 登录态。

## Linux（systemd）与 OpenWrt

- **systemd 安装 / 升级**：在仓库目录执行 `sudo bash install.sh [本地二进制]`（不传路径则自动下载最新 Release 并按 GitHub 摘要校验 SHA-256，需 `curl`/`wget`、`jq`、`sha256sum`）。脚本先在旧服务运行时完成校验，再短暂停止服务原子替换并重启，等待面板就绪，升级前内核已就绪时还需恢复代理。探测失败或启动超时会尝试恢复原服务。离线安装缺少 `jq` 时只能检查面板 HTTP 响应，缺少 HTTP 客户端时只能检查 systemd 状态。若操作本机生产实例，请遵循[生产部署流程](development.md#arch-生产实例)。
- **systemd 卸载**：`sudo bash remove.sh`（非交互加 `-y`）。会删除服务单元、`/usr/local/bin/harbor` 及升级残留、`/etc/harbor`、`/tmp/harbor-sing-box` 以及残留内核与 `sing-tun`，**执行前先备份配置**。默认保留 `/var/lib/harbor/ai` 中的伴生引擎和历史会话。加 `--purge-ai` 会在卸载时同时删除整个目录。其他路径下的命名 Profile 数据需分别核对。
- **OpenWrt**：以 root 直接运行二进制（不使用 `install.sh`）；启动时自动检测并安装内核依赖。易变状态与日志默认位于 tmpfs（进程重启保留、系统重启清空，避免写穿闪存），稳定配置与节点绑定持久保存。

## Windows 桌面版

直接从 Release 下载 `harbor-windows-amd64-setup.exe` 安装（本地从源码打包见[开发指南](development.md#windows-交叉检查与桌面打包)）：

- **安装与提权**：安装到 `%LOCALAPPDATA%\Harbor`（无需管理员，缺 WebView2 时自动引导下载）；启动时校验参数后通过 UAC 提权，已有实例运行时直接唤出原窗口而不重复弹窗。
- **托盘与自启**：关闭窗口自动收起驻留托盘，左键点击立即唤出并聚焦窗口，右键「退出」才停止内核。勾选「开机自启」注册 `Harbor` 登录计划任务（带 `--minimized`），启动时自动修正迁移后的旧路径；「打开日志」定位 `%LOCALAPPDATA%\io.github.yuxiangluo.harbor\harbor.log`（2 MiB 封顶，单份 `.old` 轮转）。
- **更新与卸载**：版本检测优先走 GitHub Release 页面重定向（不消耗 `api.github.com` 匿名限流配额），并在内核就绪后自动检查与定时巡检；在「系统设置」检查新版本后点击「前往下载」会通过默认浏览器打开 GitHub Release 页面。覆盖升级或卸载前请先从托盘右键「退出」；卸载勾选删除数据时一并清理 `%LOCALAPPDATA%\io.github.yuxiangluo.harbor` 与 `%TEMP%\harbor-sing-box`。

## PWA

Chrome / Edge 访问 `http://localhost:6161` 可安装为独立应用窗口（局域网 HTTP IP 非安全上下文，不支持 PWA 安装）。若 Linux 桌面启动器缺图标，确认 `~/.local/share/icons/hicolor/index.theme` 声明对应尺寸目录后刷新启动器即可。
