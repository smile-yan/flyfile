#!/usr/bin/env bash
# 构建 macOS 安装包（FlyFile.app + DMG）以及命令行便携 tar.gz。
#
# 用法：
#   ./packaging/macos/build-dmg.sh [版本号] [输出目录]
#
# 可选环境变量：
#   FLYFILE_BIN        直接使用指定的 flyfile 二进制（跳过 lipo，便于本地单架构调试）
#   CLOUDFLARED_BIN    直接使用指定的 cloudflared 二进制（跳过下载与 lipo）
#   BUILD_TARGETS      是否执行 cargo build（默认 1；CI 已预编译时设为 0）
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/../.." && pwd)"
cd "${ROOT_DIR}"

VERSION="${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)}"
OUT_DIR="${2:-dist}"
BUILD_TARGETS="${BUILD_TARGETS:-1}"
if [[ -z "${VERSION}" ]]; then
    echo "错误：无法确定版本号" >&2
    exit 1
fi

mkdir -p "${OUT_DIR}"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

ARM64_TRIPLE="aarch64-apple-darwin"
AMD64_TRIPLE="x86_64-apple-darwin"
FLYFILE_UNIVERSAL="${WORK_DIR}/flyfile"
CLOUDFLARED_UNIVERSAL="${WORK_DIR}/cloudflared"

# 1. 准备 flyfile 通用二进制
if [[ -n "${FLYFILE_BIN:-}" ]]; then
    cp "${FLYFILE_BIN}" "${FLYFILE_UNIVERSAL}"
else
    if [[ "${BUILD_TARGETS}" == "1" ]]; then
        cargo build --release --locked --target "${ARM64_TRIPLE}" --target "${AMD64_TRIPLE}"
    fi
    lipo -create \
        "target/${ARM64_TRIPLE}/release/flyfile" \
        "target/${AMD64_TRIPLE}/release/flyfile" \
        -output "${FLYFILE_UNIVERSAL}"
fi
chmod 755 "${FLYFILE_UNIVERSAL}"

# 2. 准备 cloudflared 通用二进制
if [[ -n "${CLOUDFLARED_BIN:-}" ]]; then
    cp "${CLOUDFLARED_BIN}" "${CLOUDFLARED_UNIVERSAL}"
else
    echo ">> 下载 cloudflared (macOS arm64 + amd64)..."
    curl -fsSL --retry 3 \
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-arm64.tgz" \
        -o "${WORK_DIR}/cloudflared-arm64.tgz"
    curl -fsSL --retry 3 \
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-amd64.tgz" \
        -o "${WORK_DIR}/cloudflared-amd64.tgz"
    mkdir -p "${WORK_DIR}/cf-arm64" "${WORK_DIR}/cf-amd64"
    tar -xzf "${WORK_DIR}/cloudflared-arm64.tgz" -C "${WORK_DIR}/cf-arm64"
    tar -xzf "${WORK_DIR}/cloudflared-amd64.tgz" -C "${WORK_DIR}/cf-amd64"
    lipo -create \
        "${WORK_DIR}/cf-arm64/cloudflared" \
        "${WORK_DIR}/cf-amd64/cloudflared" \
        -output "${CLOUDFLARED_UNIVERSAL}"
fi
chmod 755 "${CLOUDFLARED_UNIVERSAL}"

# 3. 生成 AppIcon.icns
ICONSET="${WORK_DIR}/AppIcon.iconset"
mkdir -p "${ICONSET}"
for size in 16 32 128 256 512; do
    sips -z "${size}" "${size}" packaging/icon.png --out "${ICONSET}/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "${double}" "${double}" packaging/icon.png --out "${ICONSET}/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "${ICONSET}" -o "${WORK_DIR}/AppIcon.icns"

# 4. 组装 FlyFile.app 并进行 ad-hoc 签名（Apple Silicon 运行未签名子进程会被系统终止）
APP_DIR="${WORK_DIR}/FlyFile.app"
mkdir -p "${APP_DIR}/Contents/MacOS" "${APP_DIR}/Contents/Resources"
sed "s/__VERSION__/${VERSION}/g" packaging/macos/Info.plist > "${APP_DIR}/Contents/Info.plist"
cp "${FLYFILE_UNIVERSAL}" "${APP_DIR}/Contents/MacOS/flyfile"
cp "${CLOUDFLARED_UNIVERSAL}" "${APP_DIR}/Contents/MacOS/cloudflared"
cp "${WORK_DIR}/AppIcon.icns" "${APP_DIR}/Contents/Resources/AppIcon.icns"
chmod 755 "${APP_DIR}/Contents/MacOS/flyfile" "${APP_DIR}/Contents/MacOS/cloudflared"

codesign --force --sign - "${APP_DIR}/Contents/MacOS/cloudflared"
codesign --force --sign - "${APP_DIR}/Contents/MacOS/flyfile"
codesign --force --sign - "${APP_DIR}"
codesign --verify --strict --verbose=2 "${APP_DIR}"

# 5. 生成 DMG（含 /Applications 拖拽快捷方式）
DMG_STAGE="${WORK_DIR}/dmg-stage"
mkdir -p "${DMG_STAGE}"
cp -R "${APP_DIR}" "${DMG_STAGE}/FlyFile.app"
ln -s /Applications "${DMG_STAGE}/Applications"

DMG_PATH="${OUT_DIR}/FlyFile-${VERSION}-macos-universal.dmg"
rm -f "${DMG_PATH}"
hdiutil create \
    -volname "FlyFile" \
    -srcfolder "${DMG_STAGE}" \
    -ov -format UDZO \
    "${DMG_PATH}" >/dev/null

# 6. 生成命令行便携 tar.gz
CLI_STAGE="${WORK_DIR}/cli-stage"
mkdir -p "${CLI_STAGE}"
cp "${FLYFILE_UNIVERSAL}" "${CLI_STAGE}/flyfile"
cp "${CLOUDFLARED_UNIVERSAL}" "${CLI_STAGE}/cloudflared"
cp README.md "${CLI_STAGE}/README.md"
TAR_PATH="${OUT_DIR}/flyfile-${VERSION}-macos-universal.tar.gz"
tar -czf "${TAR_PATH}" -C "${CLI_STAGE}" flyfile cloudflared README.md

echo "已生成:"
echo "  ${DMG_PATH}"
echo "  ${TAR_PATH}"
