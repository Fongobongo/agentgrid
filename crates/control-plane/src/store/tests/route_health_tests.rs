//! Route health: real adapter/provider/model outcomes, temporary blocks,
//! error history and the automatic recheck after a cooldown expires.

use super::*;

#[tokio::test]
async fn route_failure_blocks_and_success_unblocks() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;

    assert!(!s
        .route_is_blocked(
            "dsh",
            "agentrouter",
            "deepseek-v4.1-flash",
            "https://agentrouter.org/v1"
        )
        .await
        .unwrap());

    s.record_route_outcome(
        "dsh",
        "agentrouter",
        "deepseek-v4.1-flash",
        "https://agentrouter.org/v1",
        false,
        Some("auth"),
        Some("dsh: AUTH: 401: unauthorized client detected"),
        1200,
    )
    .await
    .unwrap();

    let routes = s.list_route_health().await.unwrap();
    let route = routes
        .iter()
        .find(|r| r.adapter == "dsh" && r.model == "deepseek-v4.1-flash")
        .expect("route was recorded");
    assert_eq!(route.adapter_probe_status, "error");
    assert_eq!(route.failures, 1);
    assert_eq!(route.probe_latency_ms, Some(1200));
    assert!(route.blocked_until.is_some());
    assert!(s
        .route_is_blocked(
            "dsh",
            "agentrouter",
            "deepseek-v4.1-flash",
            "https://agentrouter.org/v1"
        )
        .await
        .unwrap());
    let errors = s.route_health_errors(route.id, 5).await.unwrap();
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].kind, "auth");
    assert!(errors[0].error.contains("401"));

    s.record_route_outcome(
        "dsh",
        "agentrouter",
        "deepseek-v4.1-flash",
        "https://agentrouter.org/v1",
        true,
        None,
        None,
        800,
    )
    .await
    .unwrap();
    let route = s
        .list_route_health()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.adapter == "dsh" && r.model == "deepseek-v4.1-flash")
        .unwrap();
    assert_eq!(route.adapter_probe_status, "ok");
    assert_eq!(route.failures, 0);
    assert!(route.blocked_until.is_none());
    assert!(route.last_ok_at.is_some());
    // History is deliberately retained after recovery.
    assert_eq!(s.route_health_errors(route.id, 5).await.unwrap().len(), 1);
}

#[tokio::test]
async fn blocked_route_is_skipped_recheck_restores_it() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;
    let first = super::fallback_tests::catalog(s, "route-model").await;
    let second = super::fallback_tests::catalog(s, "other-model").await;
    s.set_role_fallbacks("front", &[first, second])
        .await
        .unwrap();

    s.record_route_outcome(
        "dsh",
        "test",
        "route-model",
        "",
        false,
        Some("rate_limit"),
        Some("RATE_LIMIT: 429: free usage limit"),
        0,
    )
    .await
    .unwrap();
    assert_eq!(
        s.next_fallback("front", Some("test/unknown"), "dsh")
            .await
            .unwrap()
            .unwrap()
            .id,
        second,
        "a blocked route must not be selected for the retry"
    );

    let route = s
        .list_route_health()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.model == "route-model")
        .unwrap();
    assert!(s.recheck_route(route.id).await.unwrap());
    assert!(!s
        .route_is_blocked("dsh", "test", "route-model", "")
        .await
        .unwrap());
    assert_eq!(
        s.next_fallback("front", Some("test/unknown"), "dsh")
            .await
            .unwrap()
            .unwrap()
            .id,
        first,
        "recheck makes the route eligible again"
    );
}

#[tokio::test]
async fn expired_block_becomes_untested_for_the_next_task() {
    let state = crate::AppState::open_temp_fresh().await.unwrap();
    let s = &state.store;
    s.record_route_outcome(
        "opencode",
        "test",
        "expiring-model",
        "",
        false,
        Some("rate_limit"),
        Some("429"),
        0,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE model_route_health SET blocked_until = ? WHERE model = 'expiring-model'")
        .bind(crate::store::iso_plus_secs(-60))
        .execute(&s.pool)
        .await
        .unwrap();

    assert_eq!(s.expire_route_blocks().await.unwrap(), 1);
    let route = s
        .list_route_health()
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.model == "expiring-model")
        .unwrap();
    assert_eq!(route.adapter_probe_status, "untested");
    assert!(route.blocked_until.is_none());
    assert!(!s
        .route_is_blocked("opencode", "test", "expiring-model", "")
        .await
        .unwrap());
}
