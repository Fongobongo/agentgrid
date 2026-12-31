//! Health check and functional probe for the model catalog.
//!
//! `GET {base_url}/models` answers "is this model still offered?"; a
//! successful answer without the model retires it with a reason and a date.
//! Transport/HTTP failures are recorded but never retire (an outage is not a
//! removal). Unverified models enter a review queue except explicit `:free`
//! variants, which are promoted to the free catalog and individually probed
//! before Telegram can select them.
//!
//! `probe_catalog` additionally sends a tiny `chat/completions` request to
//! prove the model actually answers. The daily job can enable this for the
//! free tier; paid entries are opt-in per tier via `check_settings`.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::Result;
use futures_util::StreamExt;
use serde::Serialize;

use crate::{
    store::model_catalog::{CatalogEntry, CatalogEntryPatch},
    AppState,
};

#[derive(Debug, Default, Clone, Serialize)]
pub struct CheckSummary {
    pub checked: i64,
    pub available: i64,
    pub retired: i64,
    pub discovered: i64,
    pub promoted: i64,
    pub failed: i64,
    pub probed: i64,
    pub probe_ok: i64,
    pub probe_failed: i64,
}

#[derive(Debug, Default, Clone, Serialize)]
pub struct ProbeSummary {
    pub probed: i64,
    pub ok: i64,
    pub failed: i64,
}

#[derive(Debug, Clone, Copy)]
pub struct CheckOptions {
    pub free: bool,
    pub paid: bool,
    pub probe: bool,
}

/// Some gateways only accept requests that look like a known coding client.
/// AgentRouter (a new-api gateway) rejects plain reqwest calls and serves
/// most Claude models on the Responses API instead of chat/completions.
fn client_headers(builder: reqwest::RequestBuilder, provider: &str) -> reqwest::RequestBuilder {
    let mut out = builder;
    for (name, value) in agentgrid_common::provider_identity_headers(provider) {
        out = out.header(name, value);
    }
    if agentgrid_common::needs_roo_identity(provider) {
        out = out.header("anthropic-version", agentgrid_common::ANTHROPIC_VERSION);
    }
    out
}

fn scrub(err: &str, token: &str) -> String {
    if token.is_empty() {
        err.to_string()
    } else {
        err.replace(token, "[REDACTED]")
    }
}

fn client_with_timeout(secs: u64) -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(secs))
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

fn client() -> Result<reqwest::Client> {
    client_with_timeout(10)
}

fn model_ids(value: &serde_json::Value) -> HashSet<String> {
    let list = value
        .get("data")
        .or_else(|| value.get("result"))
        .or_else(|| value.get("models"))
        .or_else(|| value.as_array().map(|_| value))
        .and_then(|v| v.as_array());
    list.map(|rows| {
        rows.iter()
            .filter_map(|r| r.get("id").and_then(|id| id.as_str()))
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// A `:free` suffix explicitly identifies a no-cost variant. Other entries
/// returned by provider `/models` endpoints can be paid, so only promote
/// these variants automatically into AgentGrid's free-model catalog.
fn is_auto_promotable_free(provider: &str, model: &str) -> bool {
    !provider.eq_ignore_ascii_case("a6api")
        && (model.eq_ignore_ascii_case("openrouter/free")
            || model.to_ascii_lowercase().ends_with(":free"))
}

fn token_for(state: &AppState, entry: &CatalogEntry) -> String {
    crate::telegram_secret::open_catalog(&state.jwt_secret, &entry.token).unwrap_or_default()
}

/// Send a minimal OpenAI-compatible completion request; return latency, a
/// boolean and an optional (already redacted, bounded) error string.
async fn probe_one(
    http: &reqwest::Client,
    provider: &str,
    base_url: &str,
    token: &str,
    model: &str,
) -> (i64, bool, Option<String>) {
    let started = Instant::now();
    // AgentRouter is a RooCode-facing new-api gateway: its Anthropic-style
    // /messages endpoint is the one RooCode actually uses, with the identity
    // headers below. Responses/chat endpoints are not reliable there.
    let is_messages = agentgrid_common::needs_roo_identity(provider);
    let url = format!(
        "{}/{}",
        base_url.trim_end_matches('/'),
        if is_messages { "messages" } else { "chat/completions" }
    );
    let body = if is_messages {
        serde_json::json!({
            "model": model,
            "max_tokens": 16,
            "messages": [{"role": "user", "content": "Reply with the single word: ok"}],
        })
    } else if provider.eq_ignore_ascii_case("agentrouter") {
        serde_json::json!({
            "model": model,
            "input": "Reply with the single word: ok",
            "max_output_tokens": 16,
        })
    } else {
        serde_json::json!({
            "model": model,
            "messages": [{"role": "user", "content": "Reply with the single word: ok"}],
            "max_tokens": 16,
        })
    };
    let out = async {
        let mut request = client_headers(
            http.post(&url).bearer_auth(token).json(&body),
            provider,
        );
        // Let NVIDIA finish its server-side poll before the ordinary
        // 30-second inference probe deadline.
        if provider.eq_ignore_ascii_case("nvidia") {
            request = request.header("NVCF-POLL-SECONDS", "25");
        }
        let response = request
        .send()
        .await?
        .error_for_status()?;
        response.json::<serde_json::Value>().await
    }
    .await;
    let latency = started.elapsed().as_millis() as i64;
    let value = match out {
        Ok(v) => v,
        Err(e) => {
            let detail = if e.is_timeout() { format!("request timed out: {e}") } else { e.to_string() };
            let msg: String = scrub(&detail, token).chars().take(500).collect();
            return (latency, false, Some(msg));
        }
    };
    // A 200 with a non-empty `choices` array means the model actually answered.
    // Some reasoning models return `content: null` and put the answer in
    // `reasoning_content`, so requiring `content` would produce false negatives.
    let answered = if is_messages {
        value
            .get("content")
            .and_then(|c| c.as_array())
            .is_some_and(|rows| {
                rows.iter()
                    .any(|r| r.get("text").and_then(|t| t.as_str()).is_some_and(|s| !s.trim().is_empty()))
            })
    } else {
        value
            .get("choices")
            .and_then(|c| c.as_array())
            .is_some_and(|rows| !rows.is_empty())
    };
    if answered {
        (latency, true, None)
    } else {
        (latency, false, Some("provider returned no completion choices".into()))
    }
}

/// Run one full pass. Used by the daily scheduler and `POST /check`.
pub async fn check_models(state: &Arc<AppState>, options: CheckOptions) -> Result<CheckSummary> {
    let run_id = state.store.start_check_run().await?;
    let mut summary = CheckSummary::default();
    let entries: Vec<CatalogEntry> = state
        .store
        .list_model_catalog()
        .await?
        .into_iter()
        .filter(|e| {
            e.enabled
                && ((e.tier == "free" && options.free) || (e.tier == "paid" && options.paid))
        })
        .collect();

    let mut groups: HashMap<String, (String, String, String, Vec<CatalogEntry>)> = HashMap::new();
    for entry in entries {
        let key = format!("{}\0{}", entry.provider, entry.base_url);
        let token = token_for(state, &entry);
        let group = groups
            .entry(key)
            .or_insert_with(|| (entry.provider.clone(), entry.base_url.clone(), token, Vec::new()));
        group.3.push(entry);
    }

    let http = client()?;
    let now = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut to_probe: Vec<CatalogEntry> = Vec::new();
    let mut free_discoveries: HashSet<(String, String)> = HashSet::new();

    for (_, (provider, base_url, token, group)) in groups {
        summary.checked += group.len() as i64;
        if base_url.trim().is_empty() {
            let msg = "no base URL configured for this provider";
            for entry in &group {
                state.store.record_model_check(entry.id, Some(msg)).await?;
            }
            summary.failed += group.len() as i64;
            continue;
        }
        let url = format!("{}/models", base_url.trim_end_matches('/'));
        let result = async {
            let response = client_headers(http.get(&url).bearer_auth(&token), &provider)
                .send()
                .await?
                .error_for_status()?;
            response.json::<serde_json::Value>().await
        }
        .await;
        let value = match result {
            Ok(v) => v,
            Err(e) => {
                let msg: String = scrub(&e.to_string(), &token).chars().take(500).collect();
                tracing::warn!("model check {provider}: {msg}");
                for entry in &group {
                    state.store.record_model_check(entry.id, Some(&msg)).await?;
                }
                summary.failed += group.len() as i64;
                continue;
            }
        };
        let available_ids = model_ids(&value);
        if available_ids.is_empty() {
            let msg = "provider /models returned no model list";
            for entry in &group {
                state.store.record_model_check(entry.id, Some(msg)).await?;
            }
            summary.failed += group.len() as i64;
            continue;
        }

        let catalog_ids: HashSet<String> = group.iter().map(|e| e.model.clone()).collect();
        for id in &available_ids {
            if is_auto_promotable_free(&provider, id) {
                free_discoveries.insert((provider.clone(), id.clone()));
            }
        }
        for entry in &group {
            let present = available_ids.contains(&entry.model)
                || available_ids
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&entry.model));
            if present {
                if entry.status == "retired" {
                    state.store.reactivate_model(entry.id).await?;
                    tracing::info!("model {} available again on {}", entry.model, provider);
                } else {
                    state.store.record_model_check(entry.id, None).await?;
                }
                summary.available += 1;
                if options.probe && entry.status != "retired" {
                    to_probe.push(entry.clone());
                }
            } else {
                let reason =
                    format!("not present in {provider} /models list on {now} (checked {url})");
                if state.store.record_check_failure(entry.id, &reason).await? {
                    summary.retired += 1;
                    tracing::info!("retired {}/{}: 3 misses in provider list", provider, entry.model);
                } else {
                    tracing::info!("deferring {}/{}: model missing (failure 1-2 of 3)", provider, entry.model);
                }
            }
        }
        for id in available_ids {
            if catalog_ids.contains(&id)
                || catalog_ids.iter().any(|m| m.eq_ignore_ascii_case(&id))
            {
                continue;
            }
            if state
                .store
                .upsert_discovered(
                    &provider,
                    &id,
                    &base_url,
                    &group.first().map(|e| e.token.clone()).unwrap_or_default(),
                )
                .await?
            {
                summary.discovered += 1;
            }
        }
    }

    // Automatically promote advertised free variants, including previously
    // discovered entries, then probe them below. Paid and otherwise ambiguous
    // discoveries stay in the review queue. This makes daily discovery update
    // the CP catalog without exposing unverified models to Telegram's picker.
    if options.free {
        let discovered = state.store.list_discovered().await?;
        let catalog = state.store.list_model_catalog().await?;
        for item in discovered {
            if !free_discoveries.contains(&(item.provider.clone(), item.model_id.clone()))
                || !is_auto_promotable_free(&item.provider, &item.model_id)
            {
                continue;
            }
            if catalog.iter().any(|entry| {
                entry.provider.eq_ignore_ascii_case(&item.provider)
                    && entry.model.eq_ignore_ascii_case(&item.model_id)
            }) {
                state.store.delete_discovered(item.id).await?;
                continue;
            }
            let id = state
                .store
                .upsert_model_catalog(
                    None,
                    CatalogEntryPatch {
                        tier: Some("free".into()),
                        provider: Some(item.provider.clone()),
                        base_url: Some(item.base_url.clone()),
                        // Discovery tokens already use the catalog's AEAD.
                        token: Some(item.token.clone()),
                        model: Some(item.model_id.clone()),
                        label: Some(format!("{} (free)", item.model_id)),
                        enabled: Some(true),
                    },
                )
                .await?;
            state.store.delete_discovered(item.id).await?;
            summary.promoted += 1;
            if options.probe {
                if let Some(entry) = state.store.model_catalog_entry(id).await? {
                    to_probe.push(entry);
                }
            }
        }
    }

    if options.probe {
        let probe = run_probes(state, to_probe, true).await?;
        summary.probed = probe.probed;
        summary.probe_ok = probe.ok;
        summary.probe_failed = probe.failed;
    }

    state
        .store
        .finish_check_run(
            run_id,
            summary.checked,
            summary.available,
            summary.retired,
            summary.discovered,
            summary.failed,
            summary.probed,
            summary.probe_ok,
            summary.probe_failed,
        )
        .await?;
    Ok(summary)
}

async fn run_probes(
    state: &Arc<AppState>,
    entries: Vec<CatalogEntry>,
    enforce_failures: bool,
) -> Result<ProbeSummary> {
    // Inference is much slower than /models (some NVIDIA models take >15 s).
    let http = client_with_timeout(30)?;
    let mut summary = ProbeSummary::default();
    let total = entries.len() as i64;
    let results: Vec<(i64, (i64, bool, Option<String>))> = futures_util::stream::iter(entries)
        .map(|entry| {
            let http = http.clone();
            let state = Arc::clone(state);
            async move {
                let token = token_for(&state, &entry);
                let result = if entry.base_url.trim().is_empty() {
                    (0, false, Some("no base URL configured".to_string()))
                } else {
                    probe_one(&http, &entry.provider, &entry.base_url, &token, &entry.model).await
                };
                (entry.id, result)
            }
        })
        .buffer_unordered(8)
        .collect()
        .await;
    for (id, (latency, ok, error)) in results {
        state
            .store
            .record_probe(id, ok, error.as_deref(), latency, enforce_failures)
            .await?;
        if ok {
            summary.ok += 1;
        } else {
            summary.failed += 1;
            if let Some(err) = error {
                tracing::info!("inference probe failed for catalog entry {id}: {err}");
            }
        }
    }
    summary.probed = total;
    Ok(summary)
}

/// The leader owns probing. No worker, SQLite transaction or Telegram
/// connection is held while providers answer.
pub(crate) async fn retry_waiting_routes(state: &Arc<AppState>) -> Result<()> {
    let Some(check) = state.store.claim_route_check().await? else { return Ok(()) };
    let summary = run_probes(state, check.entries.clone(), false).await?;
    let mut target = None;
    if summary.ok > 0 {
        for entry in &check.entries {
            if state.store.model_catalog_entry(entry.id).await?.is_some_and(|latest|
                latest.probe_status == "ok" && latest.provider == entry.provider
                && latest.model == entry.model && latest.base_url == entry.base_url) {
                target = Some(entry.id);
                break;
            }
        }
    }
    if state.ha.is_leader() && state.store.finish_route_check(&check, target).await? {
        state.assignment_notify.notify_waiters();
    }
    Ok(())
}

/// Recheck the tier after the recovery transaction released its lock.
pub(crate) async fn probe_free_fallbacks(state: &Arc<AppState>, ids: &[i64]) -> Result<()> {
    let mut entries = Vec::new();
    for &id in ids {
        if let Some(entry) = state.store.model_catalog_entry(id).await? {
            if entry.enabled && entry.tier == "free" && entry.probe_status == "error" {
                entries.push(entry);
            }
        }
    }
    run_probes(state, entries, false).await?;
    Ok(())
}

/// Manual probe of chosen (or all enabled) catalog entries, independent of
/// the daily settings and of the `/models` availability state.
pub async fn probe_catalog(
    state: &Arc<AppState>,
    ids: Option<Vec<i64>>,
) -> Result<ProbeSummary> {
    let entries: Vec<CatalogEntry> = state
        .store
        .list_model_catalog()
        .await?
        .into_iter()
        .filter(|e| {
            e.enabled && ids.as_ref().is_none_or(|ids| ids.contains(&e.id))
        })
        .collect();
    run_probes(state, entries, false).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_provider_model_shapes() {
        let data = serde_json::json!({
            "data": [{"id": "gpt-5-nano"}, {"id": "o3"}]
        });
        assert_eq!(
            model_ids(&data),
            ["gpt-5-nano", "o3"]
                .into_iter()
                .map(str::to_string)
                .collect()
        );

        let result = serde_json::json!({
            "result": [{"id": "deepseek-v4-flash-free"}]
        });
        assert!(model_ids(&result).contains("deepseek-v4-flash-free"));

        let bare = serde_json::json!([{"id": "llama-3.3-70b"}]);
        assert!(model_ids(&bare).contains("llama-3.3-70b"));

        assert!(model_ids(&serde_json::json!({"error": "rate limited"})).is_empty());
    }

    #[test]
    fn scrub_never_leaks_the_token() {
        assert_eq!(
            scrub("request to sk-secret-token failed", "sk-secret-token"),
            "request to [REDACTED] failed"
        );
        assert_eq!(scrub("timeout", ""), "timeout");
    }
}
