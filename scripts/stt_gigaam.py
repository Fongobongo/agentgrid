#!/usr/bin/env python3
"""Local transcription with ai-sage/GigaAM-v4 (Transformers, CPU)."""
import argparse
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
