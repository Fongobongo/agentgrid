use crate::helpers::*;
use axum::body::to_bytes;
use axum::http::StatusCode;

static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn body(resp: axum::response::Response) -> serde_json::Value {
    serde_json::from_slice(&to_bytes(resp.into_body(), usize::MAX).await.unwrap())
        .unwrap_or_default()
}

#[tokio::test]
async fn migration_is_disabled_by_default() {
    let _g = ENV_LOCK.lock().await;
    std::env::remove_var("AGENTGRID_MIGRATION_ENABLED");
    let app = build_router(AppState::open_temp().await.unwrap());
    let token = test_token(&app).await;
    let resp = app
        .clone()
        .oneshot(get_auth("/v1/control-plane/migration/hosts", &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let v = body(resp).await;
    assert!(v["error"].as_str().unwrap().contains("MIGRATION_ENABLED"));
}

#[tokio::test]
async fn migration_refuses_unknown_host_and_bad_mode() {
    let _g = ENV_LOCK.lock().await;
    std::env::set_var("AGENTGRID_MIGRATION_ENABLED", "1");
    let app = build_router(AppState::open_temp().await.unwrap());
    let token = test_token(&app).await;

    let unknown = serde_json::json!({
        "host": "root@evil.example",
        "mode": "systemd",
        "server_url": "https://cp.example.com",
        "stop_old": "none"
    })
    .to_string();
    let resp = app
        .clone()
        .oneshot(post_auth("/v1/control-plane/migration", unknown, &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body(resp).await["error"]
        .as_str()
        .unwrap()
        .contains("not a provisioned node"));

    let bad_mode = serde_json::json!({
        "host": "root@10.0.0.5",
        "mode": "magic",
        "server_url": "https://cp.example.com"
    })
    .to_string();
    let resp = app
        .clone()
        .oneshot(post_auth("/v1/control-plane/migration", bad_mode, &token))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    std::env::remove_var("AGENTGRID_MIGRATION_ENABLED");
}
