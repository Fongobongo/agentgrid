//! Regression: `/model <id>` used to bind a catalog entry only to chats
//! created afterwards, so a live conversation kept the old (rate-limited)
//! model and the next message failed with the provider's free-limit error.

use super::*;

use crate::routes::conversations::{
    append_conversation_message, set_conversation_model, ConversationModelRequest,
};
use agentgrid_common::AppendMessageRequest;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};

#[tokio::test]
async fn conversation_model_can_be_switched_and_cleared_live() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;

    let conv = s.create_conversation("dsh", "").await.unwrap();
    assert_eq!(s.conversation_catalog(&conv.id).await.unwrap(), None);

    let catalog_id = s
        .upsert_model_catalog(
            None,
            crate::store::model_catalog::CatalogEntryPatch {
                tier: Some("free".into()),
                provider: Some("tokenharbor".into()),
                base_url: Some("https://tokenharbor.ai/v1".into()),
                token: Some("test-token".into()),
                model: Some("deepseek-v4.1-flash:free".into()),
                label: Some("DeepSeek Free".into()),
                enabled: Some(true),
            },
        )
        .await
        .unwrap();
    // The route accepts only probe-verified free entries.
    sqlx::query("UPDATE model_catalog SET probe_status = 'ok' WHERE id = ?")
        .bind(catalog_id)
        .execute(&s.pool)
        .await
        .unwrap();

    let _ = set_conversation_model(
        State(state.clone()),
        Path(conv.id.clone()),
        Json(ConversationModelRequest {
            catalog_id: Some(catalog_id),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        s.conversation_catalog(&conv.id).await.unwrap(),
        Some(catalog_id),
        "the live chat must see the new model immediately"
    );

    let secondary = s
        .upsert_model_catalog(
            None,
            crate::store::model_catalog::CatalogEntryPatch {
                tier: Some("free".into()),
                provider: Some("other".into()),
                base_url: Some("https://other.example/v1".into()),
                token: Some("other-token".into()),
                model: Some("vendor/model:free".into()),
                label: None,
                enabled: Some(true),
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE model_catalog SET probe_status = 'ok' WHERE id = ?")
        .bind(secondary)
        .execute(&s.pool)
        .await
        .unwrap();
    s.set_role_fallbacks("front", &[catalog_id, secondary])
        .await
        .unwrap();

    // Exercise the real next turn, including task creation and worker defaults.
    let send = || {
        append_conversation_message(
            State(state.clone()),
            Path(conv.id.clone()),
            Json(AppendMessageRequest {
                role: "user".into(),
                content: "Hi".into(),
            }),
        )
    };
    let (_, Json(reply)) = send().await.unwrap();
    let task = s
        .show_task(reply["task_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.adapter, "dsh");
    assert!(!serde_json::to_string(&task).unwrap().contains("test-token"));
    let route = task.opencode_override.unwrap();
    let provider = format!("agentgrid-{catalog_id}");
    let model = format!("{provider}/deepseek-v4.1-flash:free");
    assert_eq!(route.model.as_deref(), Some(model.as_str()));
    assert_eq!(route.small_model, route.model);
    let config = &route.config.as_ref().unwrap()["provider"][&provider];
    assert_eq!(config["options"]["baseURL"], "https://tokenharbor.ai/v1");
    assert_eq!(
        config["options"]["apiKey"],
        "{env:AGENTGRID_CATALOG_API_KEY}"
    );
    assert!(config["models"]["deepseek-v4.1-flash:free"].is_object());
    let scope = route.catalog_scope().unwrap();
    assert!(!s.ensure_catalog_key(&scope, "test-token").await.unwrap());
    let mut tx = s.write_txn().await.unwrap();
    s.rotate_task_model(&task.id, &mut tx)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    let retry = s
        .show_task(&task.id)
        .await
        .unwrap()
        .unwrap()
        .opencode_override
        .unwrap();
    assert_eq!(
        retry.model,
        Some(format!("agentgrid-{secondary}/vendor/model:free"))
    );
    assert_eq!(retry.model, retry.small_model);
    let next_scope = retry.catalog_scope().unwrap();
    assert_ne!(scope, next_scope);
    assert!(!s
        .ensure_catalog_key(&next_scope, "other-token")
        .await
        .unwrap());

    sqlx::query("UPDATE model_catalog SET enabled = 0 WHERE id = ?")
        .bind(catalog_id)
        .execute(&s.pool)
        .await
        .unwrap();
    assert_eq!(send().await.unwrap_err(), StatusCode::CONFLICT);

    s.clear_conversation_catalog(&conv.id).await.unwrap();
    assert_eq!(s.conversation_catalog(&conv.id).await.unwrap(), None);
}

#[tokio::test]
async fn project_history_persists_both_roles_without_scheduling_tasks() {
    use crate::routes::conversations::record_conversation_message;
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let store = &state.store;
    let conv = store.create_conversation("dsh", "test").await.unwrap();
    let record = |role: &str, content: &str| {
        record_conversation_message(
            State(state.clone()),
            Path(conv.id.clone()),
            Json(AppendMessageRequest {
                role: role.into(),
                content: content.into(),
            }),
        )
    };
    let (status, Json(first)) = record("user", "Which plan?").await.unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(first["seq"], 1);
    let (_, Json(second)) = record("assistant", "docs/PLAN.md").await.unwrap();
    assert_eq!(second["seq"], 2);
    assert_eq!(
        record("system", "bad").await.unwrap_err(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        record("user", " ").await.unwrap_err(),
        StatusCode::BAD_REQUEST
    );
    let messages = store
        .list_conversation_messages(&conv.id, 0, 32)
        .await
        .unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].role, "user");
    assert_eq!(messages[1].role, "assistant");
    assert_eq!(messages[1].content, "docs/PLAN.md");
    assert!(messages.iter().all(|m| m.task_id.is_none()));
    assert!(store.list_tasks().await.unwrap().is_empty());
}
