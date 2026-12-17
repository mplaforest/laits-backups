#!/usr/bin/env bash
# End-to-end check of key generation, key install and ssh login.
# Starts a throwaway sshd on 127.0.0.1:2222 with its own host key and
# authorized_keys, and points HOME/XDG_CONFIG_HOME at a scratch directory so
# the real ~/.config/laits-backup and ~/.ssh are never touched.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
WORK="${WORK:-$(mktemp -d)}"
PORT="${E2E_PORT:-2222}"
SSHD="${SSHD:-/usr/sbin/sshd}"
mkdir -p "$WORK/home/.config"
chmod 700 "$WORK"

ssh-keygen -q -t ed25519 -N "" -f "$WORK/hostkey"
: > "$WORK/authorized_keys"
chmod 600 "$WORK/authorized_keys"

cat > "$WORK/sshd_config" <<CFG
Port $PORT
ListenAddress 127.0.0.1
HostKey $WORK/hostkey
PidFile $WORK/sshd.pid
AuthorizedKeysFile $WORK/authorized_keys
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
PermitRootLogin yes
CFG

"$SSHD" -t -f "$WORK/sshd_config"
"$SSHD" -D -e -f "$WORK/sshd_config" > "$WORK/sshd.log" 2>&1 &
SSHD_PID=$!
trap 'kill $SSHD_PID 2>/dev/null || true' EXIT

for _ in $(seq 1 50); do
  (exec 3<>"/dev/tcp/127.0.0.1/$PORT") 2>/dev/null && break
  sleep 0.1
done

cd "$ROOT"
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$WORK/home" XDG_CONFIG_HOME="$WORK/home/.config"
export LAITS_E2E_HOST=127.0.0.1
export LAITS_E2E_PORT="$PORT"
export LAITS_E2E_USER="$(id -un)"
export LAITS_E2E_AUTHKEYS="$WORK/authorized_keys"
cargo test -q -- --ignored e2e_key_install_then_connect

# Directory index tests need the database and the sshd above.
if [ -n "${LAITS_TEST_DB_URL:-}" ]; then
  cargo test -q --test store --test scan
fi
echo "e2e OK (work dir: $WORK)"
