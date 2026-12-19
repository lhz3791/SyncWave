#!/usr/bin/env bash
# 把 scripts/logo.svg 安装成系统主题图标（桌面 / 应用列表的 syncwave 图标），
# 与托盘、窗口用的二进制内嵌图标同源同款，避免出现两套样式。
#
# 用法：scripts/install-linux-icon.sh   （写入 /usr/share/icons，需要 sudo）
#
# 说明：`.desktop` 里是 `Icon=syncwave`，GNOME 从 hicolor 主题按名字查找；
#       而托盘/窗口图标来自 Rust 嵌入二进制的那份，两者互不影响，改 logo 时都要更新。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SVG="$ROOT/scripts/logo.svg"
THEME="/usr/share/icons/hicolor"

[ -f "$SVG" ] || { echo "找不到 $SVG" >&2; exit 1; }
command -v rsvg-convert >/dev/null || { echo "缺少 rsvg-convert（apt install librsvg2-bin）" >&2; exit 1; }

echo "==> 从 $SVG 渲染系统主题图标"
# hicolor 目录约定：256x256@2 对应 512 物理像素
while read -r dir size; do
  tmp="$(mktemp /tmp/syncwave-icon-XXXXXX.png)"
  rsvg-convert -w "$size" -h "$size" "$SVG" -o "$tmp"
  sudo install -D -m 644 "$tmp" "$THEME/$dir/apps/syncwave.png"
  rm -f "$tmp"
  echo "    $THEME/$dir/apps/syncwave.png  (${size}x${size})"
done <<'SIZES'
32x32 32
128x128 128
256x256@2 512
512x512 512
SIZES

echo "==> 刷新图标缓存"
sudo gtk-update-icon-cache -f "$THEME"
echo "完成。桌面若仍显示旧图标：注销/重启会话，或重新打开应用列表（Super 键）。"