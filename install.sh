#!/usr/bin/env bash
# Local installer for GDPR Hunter (Rust native v2.0.0).
# Installs exclusively into ~/Programmi/gdpr_hunter without duplicating binaries in ~/.local/bin.

set -Eeuo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
cd "${SCRIPT_DIR}"

export PATH="${HOME}/.cargo/bin:${PATH}"

if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo/rustc not found. Install Rust via rustup." >&2
    exit 1
fi

echo "=== Installing GDPR Hunter (Rust native) ==="
echo "[1/3] Building optimized release binary..."
cargo build --release --locked

INSTALL_DIR="${INSTALL_DIR:-${HOME}/Programmi/gdpr_hunter}"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"

echo "[2/3] Installing binary in ${INSTALL_DIR} (with icon and desktop entry)..."
mkdir -p "${INSTALL_DIR}" "${APP_DIR}" "${ICON_DIR}"
install -m 755 "${SCRIPT_DIR}/target/release/gdpr-hunter" "${INSTALL_DIR}/gdpr-hunter"
install -m 644 "${SCRIPT_DIR}/assets/gdpr-hunter.svg" "${ICON_DIR}/gdpr-hunter.svg"

cat > "${APP_DIR}/gdpr-hunter.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=GDPR Hunter
Comment=Local-first GDPR privacy control and case manager
Exec=${INSTALL_DIR}/gdpr-hunter
Icon=gdpr-hunter
Terminal=false
Categories=Utility;Security;
StartupWMClass=gdpr-hunter
EOF

echo "[3/3] Running core smoke benchmark..."
"${INSTALL_DIR}/gdpr-hunter" --bench-core >/dev/null

echo "Installation complete. Launch with: ${INSTALL_DIR}/gdpr-hunter"
