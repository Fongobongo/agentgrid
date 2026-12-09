#!/usr/bin/env python3
"""Local transcription with faster-whisper (CTranslate2)."""
import argparse
from faster_whisper import WhisperModel

p = argparse.ArgumentParser()
p.add_argument("--model", required=True)
p.add_argument("--audio", required=True)
a = p.parse_args()

model = WhisperModel(a.model, device="cpu", compute_type="int8")
segments, _info = model.transcribe(a.audio, beam_size=5)
print(" ".join(seg.text.strip() for seg in segments).strip())
