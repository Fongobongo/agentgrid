//! Speech-to-text model catalog (local models running on nodes).

use anyhow::Result;

use super::Store;

#[derive(Debug, Clone)]
pub struct SttModel {
    pub id: i64,
    pub name: String,
    pub hf_id: String,
    pub engine: String,
    pub label: String,
    pub size_hint: String,
    pub enabled: bool,
}

impl SttModel {
    pub fn public_view(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "name": self.name,
            "hf_id": self.hf_id,
            "engine": self.engine,
            "label": self.label,
            "size_hint": self.size_hint,
            "enabled": self.enabled,
        })
    }
}

/// Handy-style presets plus the GigaAM model the operator asked for.
const PRESETS: &[(&str, &str, &str, &str, &str)] = &[
    ("whisper-small", "openai/whisper-small", "faster-whisper", "Whisper Small — fast, good", "~500 MB"),
    ("whisper-medium", "openai/whisper-medium", "faster-whisper", "Whisper Medium — balanced", "~500 MB"),
    ("whisper-large-v3", "openai/whisper-large-v3", "faster-whisper", "Whisper Large v3 — best", "~1.1 GB"),
    ("whisper-large-v3-turbo", "openai/whisper-large-v3-turbo", "faster-whisper", "Whisper Turbo", "~1.6 GB"),
    ("sensevoice", "FunAudioLLM/SenseVoiceSmall", "faster-whisper", "SenseVoice — fast, 5 languages", "~160 MB"),
    ("moonshine", "moonshine-ai/moonshine-base", "faster-whisper", "Moonshine — fastest English", "~400 MB"),
    ("parakeet", "nvidia/parakeet-tdt-0.6b-v2", "faster-whisper", "Parakeet TDT — fast", "~600 MB"),
    ("gigaam-v4", "ai-sage/GigaAM-v4", "gigaam", "GigaAM-v4 — Russian/English, WER 6%", "~1 GB"),
];

impl Store {
    pub async fn seed_stt_models(&self) -> Result<()> {
        for (name, hf, engine, label, size) in PRESETS {
            let exists: Option<(i64,)> =
                sqlx::query_as("SELECT id FROM stt_models WHERE name = ?")
                    .bind(name)
                    .fetch_optional(&self.pool)
                    .await?;
            if exists.is_none() {
                self.create_stt_model(name, hf, engine, label, size).await?;
            }
        }
        Ok(())
    }

    pub async fn list_stt_models(&self) -> Result<Vec<SttModel>> {
        let rows: Vec<(i64, String, String, String, String, String, i64)> = sqlx::query_as(
            "SELECT id, name, hf_id, engine, label, size_hint, enabled \
             FROM stt_models ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SttModel {
                id: r.0,
                name: r.1,
                hf_id: r.2,
                engine: r.3,
                label: r.4,
                size_hint: r.5,
                enabled: r.6 != 0,
            })
            .collect())
    }

    pub async fn stt_model(&self, id: i64) -> Result<Option<SttModel>> {
        let row: Option<(i64, String, String, String, String, String, i64)> = sqlx::query_as(
            "SELECT id, name, hf_id, engine, label, size_hint, enabled \
             FROM stt_models WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|r| SttModel {
            id: r.0,
            name: r.1,
            hf_id: r.2,
            engine: r.3,
            label: r.4,
            size_hint: r.5,
            enabled: r.6 != 0,
        }))
    }

    pub async fn create_stt_model(
        &self,
        name: &str,
        hf_id: &str,
        engine: &str,
        label: &str,
        size_hint: &str,
    ) -> Result<SttModel> {
        self.write_one(
            sqlx::query(
                "INSERT INTO stt_models (name, hf_id, engine, label, size_hint, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(name)
            .bind(hf_id)
            .bind(engine)
            .bind(label)
            .bind(size_hint)
            .bind(super::now_iso()),
        )
        .await?;
        let id: (i64,) = sqlx::query_as("SELECT id FROM stt_models WHERE name = ?")
            .bind(name)
            .fetch_one(&self.pool)
            .await?;
        Ok(SttModel {
            id: id.0,
            name: name.to_string(),
            hf_id: hf_id.to_string(),
            engine: engine.to_string(),
            label: label.to_string(),
            size_hint: size_hint.to_string(),
            enabled: true,
        })
    }

    pub async fn delete_stt_model(&self, id: i64) -> Result<()> {
        self.write_one(sqlx::query("DELETE FROM stt_models WHERE id = ?").bind(id))
            .await?;
        self.write_one(
            sqlx::query(
                "UPDATE stt_selection SET model_id = NULL WHERE model_id = ?",
            )
            .bind(id),
        )
        .await?;
        self.write_one(
            sqlx::query("DELETE FROM telegram_chat_stt WHERE model_id = ?").bind(id),
        )
        .await?;
        Ok(())
    }

    pub async fn stt_selection(&self) -> Result<(Option<i64>, String)> {
        let row: Option<(Option<i64>, String)> = sqlx::query_as(
            "SELECT model_id, node_id FROM stt_selection WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.unwrap_or((None, String::new())))
    }

    pub async fn set_stt_selection(&self, model_id: Option<i64>, node_id: &str) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO stt_selection (id, model_id, node_id) VALUES (1, ?, ?) \
                 ON CONFLICT(id) DO UPDATE SET \
                    model_id = excluded.model_id, node_id = excluded.node_id",
            )
            .bind(model_id)
            .bind(node_id),
        )
        .await?;
        Ok(())
    }

    pub async fn chat_stt_model(&self, chat_id: i64) -> Result<Option<i64>> {
        let row: Option<(i64,)> =
            sqlx::query_as("SELECT model_id FROM telegram_chat_stt WHERE chat_id = ?")
                .bind(chat_id)
                .fetch_optional(&self.pool)
                .await?;
        Ok(row.map(|r| r.0))
    }

    pub async fn set_chat_stt_model(&self, chat_id: i64, model_id: i64) -> Result<()> {
        self.write_one(
            sqlx::query(
                "INSERT INTO telegram_chat_stt (chat_id, model_id) VALUES (?, ?) \
                 ON CONFLICT(chat_id) DO UPDATE SET model_id = excluded.model_id",
            )
            .bind(chat_id)
            .bind(model_id),
        )
        .await?;
        Ok(())
    }
}
