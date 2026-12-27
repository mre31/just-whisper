#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.10,<3.12"
# dependencies = ["openwakeword==0.6.0", "onnxruntime", "numpy"]
# ///
"""Uygulamadan bağımsız openWakeWord denemesi.

Mikrofonu (PipeWire/Pulse varsayılan girişi) FFmpeg ile 16 kHz mono okur,
her 80 ms'de modelin skorunu canlı gösterir ve eşik aşılınca tetiklenir.

    uv run tools/wakeword/listen.py                      # hazır "hey_jarvis" modeli
    uv run tools/wakeword/listen.py --model pablo.onnx   # kendi modeliniz
    uv run tools/wakeword/listen.py --file kayit.wav     # dosya üzerinde dene
"""

import argparse
import shutil
import subprocess
import sys
import time
import urllib.request
import wave
from pathlib import Path

import numpy as np
import openwakeword
from openwakeword.model import Model
from openwakeword.vad import VAD

CHUNK = 1280  # 80 ms @ 16 kHz
RATE = 16_000
BAR = 40
CACHE = Path.home() / ".cache/just-whisper/wakeword"


def fetch(url: str) -> Path:
    """ONNX dosyasını önbelleğe indirir; yarım kalan indirme kullanılmaz."""
    url = url.replace(".tflite", ".onnx")
    target = CACHE / url.rsplit("/", 1)[1]
    if not target.is_file():
        CACHE.mkdir(parents=True, exist_ok=True)
        print(f"İndiriliyor: {target.name}", file=sys.stderr)
        part = target.with_suffix(".part")
        with urllib.request.urlopen(url, timeout=60) as response, open(part, "wb") as out:
            shutil.copyfileobj(response, out)
        part.rename(target)
    return target


def load(model: str, vad: float) -> Model:
    path = Path(model)
    if path.suffix == ".onnx":
        if not path.is_file():
            sys.exit(f"Model bulunamadı: {path}")
        source = path.resolve()
    else:
        if model not in openwakeword.MODELS:
            names = ", ".join(sorted(openwakeword.MODELS))
            sys.exit(f"Bilinmeyen hazır model '{model}'. Seçenekler: {names}")
        source = fetch(openwakeword.MODELS[model]["download_url"])
    features = {name: fetch(info["download_url"]) for name, info in openwakeword.FEATURE_MODELS.items()}
    result = Model(
        wakeword_models=[str(source)],
        inference_framework="onnx",
        melspec_model_path=str(features["melspectrogram"]),
        embedding_model_path=str(features["embedding"]),
    )
    if vad > 0:
        result.vad_threshold = vad
        result.vad = VAD(model_path=str(fetch(openwakeword.VAD_MODELS["silero_vad"]["download_url"])))
    return result


def bar(score: float, threshold: float) -> str:
    filled = int(round(min(score, 1.0) * BAR))
    mark = int(round(threshold * BAR))
    cells = ["█" if i < filled else ("│" if i == mark else "·") for i in range(BAR)]
    return "".join(cells)


def run_file(model: Model, path: str, threshold: float) -> None:
    with wave.open(path, "rb") as f:
        if f.getframerate() != RATE or f.getnchannels() != 1 or f.getsampwidth() != 2:
            sys.exit("WAV 16 kHz, mono, 16 bit olmalı (ffmpeg -i in -ar 16000 -ac 1 out.wav)")
        audio = np.frombuffer(f.readframes(f.getnframes()), dtype=np.int16)
    for frame, scores in enumerate(model.predict_clip(audio)):
        name, score = max(scores.items(), key=lambda kv: kv[1])
        if score >= threshold:
            print(f"{frame * CHUNK / RATE:6.2f} sn  {name}  {score:.3f}")
    print("Bitti.")


def run_live(model: Model, threshold: float, patience: int, cooldown: float, device: str) -> None:
    if not shutil.which("ffmpeg"):
        sys.exit("ffmpeg bulunamadı")
    proc = subprocess.Popen(
        ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
         "-f", "pulse", "-fragment_size", "1024", "-i", device,
         "-ac", "1", "-ar", str(RATE), "-f", "s16le", "-"],
        stdout=subprocess.PIPE,
        start_new_session=True,  # Ctrl+C yalnızca bu betiğe gitsin
    )
    names = list(model.models)
    print(f"Dinleniyor: {', '.join(names)}  eşik={threshold}  sabır={patience} kare. Çıkış: Ctrl+C\n")
    last_fire = 0.0
    streak = 0
    peak = 0.0
    peak_at = time.monotonic()
    try:
        while True:
            data = proc.stdout.read(CHUNK * 2)
            if len(data) < CHUNK * 2:
                sys.exit("Mikrofon akışı kesildi")
            pcm = np.frombuffer(data, dtype=np.int16)
            name, score = max(model.predict(pcm).items(), key=lambda kv: kv[1])
            now = time.monotonic()
            if score > peak or now - peak_at > 2.0:
                peak, peak_at = score, now
            level = float(np.sqrt(np.mean((pcm.astype(np.float32) / 32768) ** 2)))
            db = 20 * np.log10(max(level, 1e-5))

            streak = streak + 1 if score >= threshold else 0
            if streak >= patience and now - last_fire >= cooldown:
                last_fire = now
                streak = 0
                sys.stdout.write("\r\033[K")
                print(f"\a[{time.strftime('%H:%M:%S')}] TETİKLENDİ  {name}  skor={score:.3f}")
                model.reset()

            sys.stdout.write(
                f"\r\033[K{bar(score, threshold)} {score:5.3f}  tepe {peak:5.3f}  ses {db:6.1f} dB"
            )
            sys.stdout.flush()
    except KeyboardInterrupt:
        print()
    finally:
        proc.kill()  # SIGTERM ile ffmpeg kapanış hatası basıyor
        proc.wait()


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--model", default="hey_jarvis", help="Hazır model adı (hey_jarvis, alexa, ...) veya .onnx yolu")
    p.add_argument("--threshold", type=float, default=0.5, help="Tetikleme eşiği (0-1)")
    p.add_argument("--patience", type=int, default=1, help="Eşiğin üstünde art arda kaç 80 ms kare gereksin")
    p.add_argument("--cooldown", type=float, default=2.0, help="İki tetikleme arası en az saniye")
    p.add_argument("--vad", type=float, default=0.0, help="Silero VAD eşiği; 0 kapalı")
    p.add_argument("--device", default="default", help="Pulse giriş aygıtı")
    p.add_argument("--file", help="Canlı dinlemek yerine bu WAV dosyasını tara")
    args = p.parse_args()

    model = load(args.model, args.vad)
    if args.file:
        run_file(model, args.file, args.threshold)
    else:
        run_live(model, args.threshold, args.patience, args.cooldown, args.device)


if __name__ == "__main__":
    main()
