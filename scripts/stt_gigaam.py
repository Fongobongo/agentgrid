#!/usr/bin/env python3
"""Local transcription with ai-sage/GigaAM-v4 (Transformers, CPU)."""
import argparse
import os
import tempfile

# GigaAM's loader shells out to `ffmpeg`, which is not installed on every
# node. imageio-ffmpeg ships a self-contained static binary; expose it under
# the expected name without touching the host's PATH or packages.
try:
    import imageio_ffmpeg

    _bin = os.path.join(tempfile.gettempdir(), "agentgrid-stt-bin")
    os.makedirs(_bin, exist_ok=True)
    _ffmpeg = os.path.join(_bin, "ffmpeg")
    if not os.path.exists(_ffmpeg):
        os.symlink(imageio_ffmpeg.get_ffmpeg_exe(), _ffmpeg)
    os.environ["PATH"] = _bin + os.pathsep + os.environ.get("PATH", "")
except Exception:
    # Fall back to a system ffmpeg if the optional wheel is unavailable.
    pass

from transformers import AutoModel

p = argparse.ArgumentParser()
p.add_argument("--model", required=True)
p.add_argument("--audio", required=True)
a = p.parse_args()

model = AutoModel.from_pretrained(
    a.model, revision="rnnt", trust_remote_code=True, device_map="cpu"
).eval()
result = model.transcribe(a.audio)
text = (result.get("e2e").text or result.get("raw").text or "").strip()
print(text)
