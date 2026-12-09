//! Local speech-to-text on the node. Runtime install and model download stay
//! on the node; CP only carries the catalog, selections and base64 audio.

use std::{path::PathBuf, process::Command};

use agentgrid_common::SttModelSpec;
use base64::Engine as _;

use crate::config::Config;

fn stt_root(cfg: &Config) -> PathBuf {
    std::env::var("AGENTGRID_STT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            cfg.credential_path
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."))
                .join("stt")
        })
}

fn model_dir(cfg: &Config, model: &SttModelSpec) -> PathBuf {
    stt_root(cfg).join(&model.name)
}

const WHISPER_SCRIPT: &str = include_str!("../../../scripts/stt_faster_whisper.py");
const GIGAAM_SCRIPT: &str = include_str!("../../../scripts/stt_gigaam.py");

fn run(cmd: &mut Command) -> bool {
    match cmd.status() {
        Ok(s) => s.success(),
        Err(e) => {
            tracing::warn!(error = %e, "stt command failed to start");
            false
        }
    }
}

/// Install the Python runtime in a private venv and write the embedded script.
/// The HF weights are fetched lazily on the first transcription.
pub async fn setup(model: SttModelSpec, cfg: &Config) -> Result<(), String> {
    let cfg = cfg.clone();
    tokio::task::spawn_blocking(move || {
        let dir = model_dir(&cfg, &model);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let python = dir.join("venv/bin/python");
        if !python.exists() {
            run(Command::new("python3").args(["-m", "venv", "venv"]).current_dir(&dir));
        }
        let pip = |args: &[&str]| {
            let mut cmd = Command::new(&python);
            cmd.arg("-m").arg("pip").args(args);
            run(&mut cmd)
        };
        let ok = if model.engine == "gigaam" {
            std::fs::write(
                dir.join("stt.py"),
                GIGAAM_SCRIPT,
            )
            .map_err(|e| e.to_string())?;
            pip(&[
                "install", "-q", "numpy", "transformers<5", "onnx", "onnxruntime",
                "hydra-core", "omegaconf", "sentencepiece", "tqdm",
            ])
        } else {
            std::fs::write(
                dir.join("stt.py"),
                WHISPER_SCRIPT,
            )
            .map_err(|e| e.to_string())?;
            pip(&["install", "-q", "faster-whisper"])
        };
        if !ok {
            return Err("pip install failed".into());
        }
        tracing::info!(model = %model.name, engine = %model.engine, "STT runtime installed");
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Decode audio, run the node's local model, return plain text.
pub async fn transcribe(
    model: SttModelSpec,
    audio_b64: String,
    filename: String,
    cfg: &Config,
) -> Result<String, String> {
    let cfg = cfg.clone();
    tokio::task::spawn_blocking(move || {
        use base64::engine::general_purpose::STANDARD;
        let bytes = STANDARD.decode(&audio_b64).map_err(|e| e.to_string())?;
        let dir = model_dir(&cfg, &model);
        let audio = dir.join(format!(
            "voice-{}.{}",
            uuid::Uuid::new_v4(),
            filename.rsplit('.').next().unwrap_or("ogg")
        ));
        std::fs::write(&audio, &bytes).map_err(|e| e.to_string())?;
        let python = dir.join("venv/bin/python");
        let output = Command::new(&python)
            .arg(dir.join("stt.py"))
            .arg("--model")
            .arg(&model.hf_id)
            .arg("--audio")
            .arg(&audio)
            .output()
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&audio);
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(err.chars().take(500).collect());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}
