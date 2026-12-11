#!/usr/bin/env bash
set -euo pipefail
MODEL="${1:-base}"
[[ "$MODEL" != large ]] || MODEL=large-v3
case "$MODEL" in tiny|base|small|medium|large-v3|large-v3-turbo|tiny.en|base.en|small.en|medium.en) ;; *) printf 'Geçersiz Whisper modeli: %s\n' "$MODEL" >&2; exit 1;; esac
# SHA-256 of the files published at huggingface.co/ggerganov/whisper.cpp.
case "$MODEL" in
    tiny) SHA256=be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21;;
    tiny.en) SHA256=921e4cf8686fdd993dcd081a5da5b6c365bfde1162e72b08d75ac75289920b1f;;
    base) SHA256=60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe;;
    base.en) SHA256=a03779c86df3323075f5e796cb2ce5029f00ec8869eee3fdfb897afe36c6d002;;
    small) SHA256=1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b;;
    small.en) SHA256=c6138d6d58ecc8322097e0f987c32f1be8bb0a18532a3f88f734d1bbf9c41e5d;;
    medium) SHA256=6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208;;
    medium.en) SHA256=cc37e93478338ec7700281a7ac30a10128929eb8f427dda2e865faa8f6da4356;;
    large-v3) SHA256=64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2;;
    large-v3-turbo) SHA256=1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69;;
esac
DEST="${XDG_DATA_HOME:-$HOME/.local/share}/just-whisper/models"
mkdir -p "$DEST"
FILE="$DEST/ggml-$MODEL.bin"
if [[ -f "$FILE" ]]; then printf 'Model mevcut: %s\n' "$FILE"; exit 0; fi
curl --fail --location --proto =https --proto-redir =https --retry 2 --continue-at - --connect-timeout 20 --max-time 1800 \
    --output "$FILE.part" "https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-$MODEL.bin"
ACTUAL="$(sha256sum -- "$FILE.part")"
if [[ "${ACTUAL%% *}" != "$SHA256" ]]; then
    rm -f -- "$FILE.part"
    printf 'Model doğrulanamadı (SHA-256 uyuşmuyor). İndirme silindi; tekrar deneyin.\n' >&2
    exit 1
fi
mv -- "$FILE.part" "$FILE"
printf 'Model indirildi: %s\n' "$FILE"
