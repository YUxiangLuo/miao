#!/usr/bin/env bash
# Harbor 一键安装：下载最新 release 并注册为 systemd 服务（仅 Linux + systemd）
# 重复运行即事务式升级：先下载并校验，最后才短暂停服替换；启动失败自动回滚。
set -euo pipefail

BIN_PATH=/usr/local/bin/harbor
CONFIG_DIR=/etc/harbor
UNIT_PATH=/etc/systemd/system/harbor.service
SELF_UPGRADE_BACKUP="${BIN_PATH}.bak"
SELF_UPGRADE_PENDING="${BIN_PATH}.upgrade-pending.json"
REPO=YUxiangLuo/miao
LOCAL_BIN="${1:-}"
RELEASE_API="https://api.github.com/repos/$REPO/releases/latest"
REMOVE_SH_URL="https://raw.githubusercontent.com/$REPO/master/remove.sh"

log() { echo "==> $*"; }

usage() {
  cat <<'EOF'
用法: sudo bash install.sh [本地二进制]
  不传文件时下载最新 Release；需要 curl 或 wget、jq、sha256sum。
  传入本地文件可离线安装。安装/升级会短暂停服，失败时回滚。
  -h, --help  显示帮助，无需 root。
EOF
}

self_upgrade_pending() {
  [[ -e "$SELF_UPGRADE_BACKUP" || -e "$SELF_UPGRADE_PENDING" ]]
}

resolve_panel_port() {
  local config="$CONFIG_DIR/config.yaml"
  local line raw value digits
  if [[ -f "$config" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
      line="${line%%#*}"
      if [[ "$line" =~ ^port[[:space:]]*:[[:space:]]*([+]?(0[xX][0-9a-fA-F]+|0[oO][0-7]+|0[bB][01]+|[0-9]+))[[:space:]]*$ ]]; then
        raw="${BASH_REMATCH[1]}"
        raw="${raw#+}"
        if [[ "$raw" == 0x* || "$raw" == 0X* ]]; then
          digits="${raw:2}"
          while [[ ${#digits} -gt 1 && "$digits" == 0* ]]; do digits="${digits#0}"; done
          [[ ${#digits} -le 4 ]] || continue
          value=$((16#$digits))
        elif [[ "$raw" == 0o* || "$raw" == 0O* ]]; then
          digits="${raw:2}"
          while [[ ${#digits} -gt 1 && "$digits" == 0* ]]; do digits="${digits#0}"; done
          [[ ${#digits} -le 6 ]] || continue
          value=$((8#$digits))
        elif [[ "$raw" == 0b* || "$raw" == 0B* ]]; then
          digits="${raw:2}"
          while [[ ${#digits} -gt 1 && "$digits" == 0* ]]; do digits="${digits#0}"; done
          [[ ${#digits} -le 16 ]] || continue
          value=$((2#$digits))
        else
          digits="$raw"
          while [[ ${#digits} -gt 1 && "$digits" == 0* ]]; do digits="${digits#0}"; done
          [[ ${#digits} -le 5 ]] || continue
          value=$((10#$digits))
        fi
        if (( value > 0 && value <= 65535 )); then
          printf '%s\n' "$value"
          return
        fi
      fi
    done < "$config"
  fi
  printf '6161\n'
}

# Probe loopback directly. Never pass management traffic through a proxy.
panel_status() {
  local endpoint="http://127.0.0.1:$PANEL_PORT/api/status"
  if command -v curl >/dev/null 2>&1; then
    curl --noproxy '*' --fail --silent --max-time 2 "$endpoint"
  else
    wget --no-proxy --max-redirect=0 --timeout=2 --tries=1 -qO- "$endpoint"
  fi
}

panel_ready() {
  local previous=$1 body
  body=$(panel_status) || return 1
  if command -v jq >/dev/null 2>&1; then
    jq -e --arg previous "$previous" '
      .success == true and .data.initializing == false and
      ($previous != "ready" or .data.ready == true)
    ' <<< "$body" >/dev/null
  else
    [[ -n "$body" ]]
  fi
}

wait_for_install() {
  local deadline=$((SECONDS + 45))
  if ! command -v curl >/dev/null 2>&1 && ! command -v wget >/dev/null 2>&1; then
    echo "离线安装缺少 HTTP 客户端，只检查 systemd 服务状态" >&2
    sleep 1
    systemctl is-active --quiet harbor
    return
  fi
  while (( SECONDS < deadline )); do
    systemctl is-active --quiet harbor || return 1
    if panel_ready "$1"; then return 0; fi
    sleep 1
  done
  echo "等待 Harbor 面板或原有数据面恢复超时" >&2
  return 1
}

download_release_binary() {
  local name=$1 directory=$2 destination=$3 metadata url digest expected actual tool
  for tool in jq sha256sum; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      echo "缺少 $tool，请先安装后重试" >&2
      return 1
    fi
  done
  metadata="$directory/release.json"
  download "$RELEASE_API" "$metadata"
  # Resolve URL and digest from one release to avoid racing a newer latest tag.
  url=$(jq -er --arg name "$name" '[.assets[] | select(.name == $name)] | select(length == 1) | .[0].browser_download_url | strings | select(startswith("https://"))' "$metadata") || return 1
  digest=$(jq -er --arg name "$name" '.assets[] | select(.name == $name) | .digest | strings' "$metadata") || return 1
  if [[ ! "$digest" =~ ^sha256:([[:xdigit:]]{64})$ ]]; then
    echo "Release 缺少有效的 SHA256 摘要，已中止" >&2
    return 1
  fi
  expected=${BASH_REMATCH[1],,}
  download "$url" "$destination"
  actual=$(sha256sum "$destination")
  if [[ "${actual%% *}" != "$expected" ]]; then
    echo "二进制 SHA256 校验失败，已中止" >&2
    return 1
  fi
}

# Sourcing exposes helpers without installing or touching services.
if [[ ${BASH_SOURCE[0]:-$0} != "$0" ]]; then return 0; fi

if [[ $# == 1 && ( $1 == --help || $1 == -h ) ]]; then usage; exit 0; fi
if (( $# > 1 )) || [[ "$LOCAL_BIN" == -* ]]; then usage >&2; exit 1; fi

PANEL_PORT=$(resolve_panel_port)

if [[ "$(id -u)" -ne 0 ]]; then
  echo "需要 root 权限，请用 sudo 运行：" >&2
  echo "  curl -fsSL https://raw.githubusercontent.com/$REPO/master/install.sh | sudo bash" >&2
  exit 1
fi
if [[ -n "$LOCAL_BIN" && ! -f "$LOCAL_BIN" ]]; then
  echo "本地二进制不存在: $LOCAL_BIN" >&2
  exit 1
fi
if ! command -v systemctl >/dev/null 2>&1; then
  echo "未找到 systemctl：本脚本只支持 systemd 系统（OpenWrt 请直接运行二进制）" >&2
  exit 1
fi

case "$(uname -m)" in
  x86_64|amd64) asset_arch=amd64 ;;
  aarch64|arm64) asset_arch=arm64 ;;
  *)
    echo "不支持的架构: $(uname -m)（仅支持 amd64 / arm64）" >&2
    exit 1
    ;;
esac
asset="harbor-linux-$asset_arch"

if command -v curl >/dev/null 2>&1; then
  download() { curl --fail --location --retry 3 --progress-bar "$1" -o "$2"; }
elif command -v wget >/dev/null 2>&1; then
  download() { wget -q --show-progress "$1" -O "$2"; }
elif [[ -z "$LOCAL_BIN" ]]; then
  echo "需要 curl 或 wget 来下载二进制文件" >&2
  exit 1
fi

work_dir=$(mktemp -d)
staged_bin="${BIN_PATH}.new.$$"
staged_unit="${UNIT_PATH}.new.$$"
cleanup() {
  rm -rf "$work_dir"
  rm -f "$staged_bin" "$staged_unit"
}
trap cleanup EXIT
candidate="$work_dir/$asset"

# 下载和全部校验都在旧服务仍运行时完成，避免网络依赖自身 TUN 时提前断网。
if [[ -n "$LOCAL_BIN" ]]; then
  log "校验本地二进制: $LOCAL_BIN"
  cp "$LOCAL_BIN" "$candidate"
else
  log "下载最新 release（linux-$asset_arch）..."
  download_release_binary "$asset" "$work_dir" "$candidate"
fi

if [[ "$(head -c 4 "$candidate")" != $'\x7fELF' ]]; then
  echo "下载/提供的文件不是有效的 ELF 可执行文件，已中止" >&2
  exit 1
fi
chmod 755 "$candidate"
if ! candidate_version=$("$candidate" --version 2>&1); then
  echo "二进制无法在当前系统运行: $candidate_version" >&2
  exit 1
fi
if [[ ! "$candidate_version" =~ ^harbor[[:space:]]v[0-9]+\.[0-9]+\.[0-9]+ ]]; then
  echo "二进制版本输出异常: $candidate_version" >&2
  exit 1
fi
log "候选版本校验通过: $candidate_version"

if self_upgrade_pending; then
  echo "检测到尚未完成的面板自升级，请等待其完成或重启 harbor 让其回滚后再运行安装脚本" >&2
  exit 1
fi

candidate_unit="$work_dir/harbor.service"
cat > "$candidate_unit" <<'EOF'
[Unit]
Description=Harbor transparent proxy (embedded sing-box)
# 冷启动时优先等待网络管理器完成链路/DHCP，减少第一次订阅刷新与默认路由竞速。
# Wants 而非 Requires：wait-online 超时/失败后仍启动，运行时后台重试继续兜底。
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
# systemctl restart 时 network-online.target 已是 active，不能代表当前网络可用；
# 因此这里只优化冷启动，断网恢复仍由 harbor 的后台订阅重试负责。
ExecStart=/usr/local/bin/harbor
WorkingDirectory=/etc/harbor
Restart=on-failure
RestartSec=3

[Install]
WantedBy=multi-user.target
EOF

# 停服前完成旧文件备份；即使后续预检失败，也能立即恢复原服务。
had_old_bin=no
had_old_unit=no
if [[ -f "$BIN_PATH" ]]; then
  had_old_bin=yes
  cp -a "$BIN_PATH" "$work_dir/old-harbor"
fi
if [[ -f "$UNIT_PATH" ]]; then
  had_old_unit=yes
  cp -a "$UNIT_PATH" "$work_dir/old-harbor.service"
fi

previous_state=unknown
service_was_active=no
service_was_enabled=no
if systemctl is-enabled --quiet harbor 2>/dev/null; then
  service_was_enabled=yes
fi
if systemctl is-active --quiet harbor 2>/dev/null; then
  service_was_active=yes
  if command -v jq >/dev/null 2>&1 && panel_ready ready 2>/dev/null; then
    previous_state=ready
  fi
  log "停止当前 harbor 服务以执行原子升级"
  systemctl stop harbor
fi

# 捕获第一次检查后并发发生的面板自升级。此时进程已停，不会再产生新状态；
# 保留其文件并重新启动，让内置恢复逻辑自行完成或回滚。
if self_upgrade_pending; then
  if [[ "$service_was_active" == yes ]]; then
    systemctl start harbor || true
  fi
  echo "停服期间检测到面板自升级，系统安装已中止；请待 harbor 状态稳定后重试" >&2
  exit 1
fi

# 旧 systemd 实例停止后再检查端口；此时命中的才是其他实例/程序。
listeners=
if command -v ss >/dev/null 2>&1 && ! listeners=$(ss -tlnH "( sport = :$PANEL_PORT )"); then
  if [[ "$service_was_active" == yes ]]; then
    systemctl start harbor || true
  fi
  echo "无法检查端口 $PANEL_PORT，安装已中止" >&2
  exit 1
fi
if [[ -n "${listeners:-}" ]]; then
  if [[ "$service_was_active" == yes ]]; then
    systemctl start harbor || true
  fi
  echo "端口 $PANEL_PORT 被其他进程占用，请先停止占用进程" >&2
  exit 1
fi

rollback_install() {
  echo "服务启动失败，正在回滚旧版本..." >&2
  systemctl stop harbor 2>/dev/null || true
  if [[ "$had_old_bin" == yes ]]; then
    install -m 755 "$work_dir/old-harbor" "$staged_bin"
    mv -f "$staged_bin" "$BIN_PATH"
  else
    rm -f "$BIN_PATH"
  fi
  if [[ "$had_old_unit" == yes ]]; then
    install -m 644 "$work_dir/old-harbor.service" "$staged_unit"
    mv -f "$staged_unit" "$UNIT_PATH"
  else
    rm -f "$UNIT_PATH"
  fi
  systemctl daemon-reload || true
  if [[ "$service_was_enabled" == yes && "$had_old_unit" == yes ]]; then
    systemctl enable harbor >/dev/null 2>&1 || true
  else
    systemctl disable harbor >/dev/null 2>&1 || true
  fi
  if [[ "$service_was_active" == yes ]]; then
    systemctl start harbor || echo "旧版本恢复后仍无法启动，请检查 journalctl -u harbor -e" >&2
  fi
}

log "原子安装到 $BIN_PATH"
if ! install -m 755 "$candidate" "$staged_bin" \
  || ! mv -f "$staged_bin" "$BIN_PATH" \
  || ! mkdir -p "$CONFIG_DIR" \
  || ! chmod 750 "$CONFIG_DIR" \
  || ! install -m 644 "$candidate_unit" "$staged_unit" \
  || ! mv -f "$staged_unit" "$UNIT_PATH"; then
  rollback_install
  exit 1
fi

log "启用并启动 harbor 服务"
if ! systemctl daemon-reload \
  || ! systemctl enable harbor >/dev/null \
  || ! systemctl start harbor; then
  rollback_install
  exit 1
fi
if ! wait_for_install "$previous_state"; then
  rollback_install
  exit 1
fi

log "完成！面板地址: http://localhost:$PANEL_PORT"
echo
echo "常用命令:"
echo "  systemctl status harbor    # 查看状态"
echo "  journalctl -u harbor -f    # 查看日志"
echo "  卸载: curl -fsSL $REMOVE_SH_URL | sudo bash"
