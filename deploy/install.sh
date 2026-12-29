#!/bin/sh
# Offline installation from an extracted release. Never download gated assets as root.
set -eu
cd "$(dirname "$0")/.."
test "$(id -u)" = 0 || { echo 'run as root' >&2; exit 1; }
test -x ./koe-tts && test -f runtime/libneutts.so || { echo 'extract a Linux release first' >&2; exit 1; }
for cmd in openssl ffmpeg systemctl runuser; do
    command -v "$cmd" >/dev/null || { echo "missing $cmd" >&2; exit 1; }
done
etc=/etc/koe-tts
models=/var/lib/koe-tts/models
runtime=/usr/local/lib/koe-tts
if ! id koe-tts >/dev/null 2>&1; then
    useradd --system --user-group --no-create-home --home-dir /var/lib/koe-tts --shell /usr/sbin/nologin koe-tts
fi
install -d -o root -g koe-tts -m 0750 "$etc" /var/lib/koe-tts "$models" "$runtime"
install -d -o koe-tts -g koe-tts -m 0700 /var/lib/koe-tts/custom-voices
if [ ! -f "$etc/.env" ]; then
    umask 077
    tmp=$(mktemp "$etc/.env.XXXXXXXX")
    trap 'rm -f "$tmp"' EXIT
    key=$(openssl rand -hex 32)
    printf 'TTS_API_KEY=%s\nMODEL_DIR=%s\nRUNTIME_DIR=%s\n' "$key" "$models" "$runtime" > "$tmp"
    unset key
    printf 'TTS_VOICE_DIR=/var/lib/koe-tts/custom-voices\n' >> "$tmp"
    grep -Ev '^(#|TTS_API_KEY=|MODEL_DIR=|RUNTIME_DIR=|TTS_VOICE_DIR=)' .env.example >> "$tmp"
    chown root:koe-tts "$tmp"
    chmod 0640 "$tmp"
    mv "$tmp" "$etc/.env"
    trap - EXIT
fi
umask 022
if [ -d models ]; then
    # Only copy regular files. Model downloads are private by default.
    find models -type f -exec sh -c '
        for file do install -D -o root -g koe-tts -m 0640 "$file" "/var/lib/koe-tts/$file"; done
    ' sh {} +
fi
test -f "$models/SHA256SUMS" || { echo 'place the verified models/ folder beside koe-tts' >&2; exit 1; }
install -m 0755 ./koe-tts /usr/local/bin/koe-tts
find runtime -type f -exec sh -c '
    for file do install -D -o root -g koe-tts -m 0640 "$file" "/usr/local/lib/koe-tts/${file#runtime/}"; done
' sh {} +
install -m 0644 deploy/koe-tts.service /etc/systemd/system/koe-tts.service
(cd "$etc" && runuser -u koe-tts -- /usr/local/bin/koe-tts verify)
systemctl daemon-reload
systemctl enable koe-tts.service
systemctl restart koe-tts.service
echo 'Verify /health on the configured port. Service key: /etc/koe-tts/.env (not printed).'
