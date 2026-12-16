#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../gnome-extension"
extension="${XDG_DATA_HOME:-$HOME/.local/share}/gnome-shell/extensions/just-whisper@local"

case "${1:-}" in
    --install) mkdir -p "$extension" ;;
    "")
        if ! cmp -s extension.js "$extension/extension.js" ||
           ! cmp -s metadata.json "$extension/metadata.json"; then
            echo "Yükleyiciyi güncellemek için bash scripts/reload-extension.sh --install çalıştırıp oturumu yeniden açın." >&2
            exit 1
        fi ;;
    *) echo "Kullanım: $0 [--install]" >&2; exit 2 ;;
esac

exec 9<"$extension"
flock 9
stage=$(mktemp -d "$extension/.stage-XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT
mkdir "$stage/runtime"
install -m644 overlay.js animation.js card.js markdown.js stylesheet.css "$stage/runtime/"
digest=$(cd "$stage/runtime" && sha256sum -- * | sha256sum)
revision="runtime-${digest%% *}"
previous=$(readlink "$extension/current" || true)
if [[ ! -d "$extension/$revision" ]]; then
    mv -T "$stage/runtime" "$extension/$revision"
fi
ln -s "$revision" "$stage/current"

if [[ "${1:-}" == --install ]]; then
    install -m644 extension.js metadata.json "$extension/"
    # Older installations let Shell load this CSS automatically.
    rm -f -- "$extension/stylesheet.css"
else
    if ! result=$(gdbus call --session --dest io.github.justwhisper.Overlay \
        --object-path /io/github/justwhisper/Overlay \
        --method io.github.justwhisper.Overlay.Reload "$revision" 2>&1); then
        if [[ "$revision" != "$previous" ]]; then
            rm -rf -- "$extension/$revision"
        fi
        echo "$result" >&2
        if [[ "$result" == *".ReloadFailed"* ]]; then
            echo "Yeni sürüm yüklenemedi. Önceki sürüm korunuyor." >&2
        else
            echo "Yükleyiciye ulaşılamadı. Eklentinin etkin olduğunu kontrol edin. İlk kurulumdan sonra oturumu bir kez yeniden açın." >&2
        fi
        exit 1
    fi
fi

# Only promote a live update after Shell has acknowledged it.
mv -Tf "$stage/current" "$extension/current"
if [[ "$previous" =~ ^runtime-[a-f0-9]{64}$ && "$previous" != "$revision" ]]; then
    rm -rf -- "$extension/$previous"
fi
if [[ "${1:-}" == --install ]]; then
    echo "GNOME eklentisi kuruldu."
else
    echo "Just Whisper eklentisi güncel (${revision:8:12})."
fi
