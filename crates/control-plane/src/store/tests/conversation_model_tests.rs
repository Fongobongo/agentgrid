//! Regression: `/model <id>` used to bind a catalog entry only to chats
//! created afterwards, so a live conversation kept the old (rate-limited)
//! model and the next message failed with the provider's free-limit error.

use super::*;

use agentgrid_common::CreateTaskRequest;

#[tokio::test]
async fn conversation_model_can_be_switched_and_cleared_live() {
    std::env::set_var("AGENTGRID_DISK_CRITICAL_MB", "0");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("ag-conv-model-{nanos}.db"));
    let _ = std::fs::remove_file(&path);
    let s = Store::open(path.to_str().unwrap()).await.unwrap();

    let conv = s.create_conversation("dsh", "agentgrid").await.unwrap();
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

    s.set_conversation_catalog(&conv.id, catalog_id).await.unwrap();
    assert_eq!(
        s.conversation_catalog(&conv.id).await.unwrap(),
        Some(catalog_id),
        "the live chat must see the new model immediately"
    );

    // The next message of this conversation picks the entry up and applies it.
    let entry = s.model_catalog_entry(catalog_id).await.unwrap().unwrap();
    let mut req = CreateTaskRequest::new("continue", "agentgrid", "dsh");
    s.apply_catalog_entry(&entry, &mut req).await.unwrap();
    assert!(req
        .adapter_env_overrides
        .values()
        .any(|v| v == "deepseek-v4.1-flash:free"));

    s.clear_conversation_catalog(&conv.id).await.unwrap();
    assert_eq!(s.conversation_catalog(&conv.id).await.unwrap(), None);
}
