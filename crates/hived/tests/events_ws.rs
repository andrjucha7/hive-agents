//! F1: live event stream over `/api/ws/events` with sequence numbers and replay.

use futures_util::StreamExt;
use hived::incus::FakeRuntime;
use hived::passkey::AuthConfig;
use hived::store::Store;
use hived::supervisor::{RestartPolicy, Supervisor};
use serde_json::{Value, json};

mod common;
use common::{next_json, serve, supervisor};
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test]
async fn replays_events_after_since_then_streams_live_without_gap_or_duplicate() {
    let sup = supervisor(None);
    for i in 1..=3 {
        sup.events.publish(json!({"type": "test", "n": i}));
    }
    let addr = serve(sup.clone()).await;
    let boot = sup.events.boot_id().to_string();

    let url = format!("ws://{addr}/api/ws/events?since=1&boot={boot}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();

    let hello = next_json(&mut ws).await;
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["boot"], boot.as_str());
    assert_eq!(hello["seq"], 3);

    let a = next_json(&mut ws).await;
    let b = next_json(&mut ws).await;
    assert_eq!((a["seq"].as_u64(), a["n"].as_u64()), (Some(2), Some(2)));
    assert_eq!((b["seq"].as_u64(), b["n"].as_u64()), (Some(3), Some(3)));

    sup.events.publish(json!({"type": "test", "n": 4}));
    let c = next_json(&mut ws).await;
    assert_eq!((c["seq"].as_u64(), c["n"].as_u64()), (Some(4), Some(4)));
}

#[tokio::test]
async fn unknown_boot_or_seq_older_than_the_buffer_gets_resync() {
    let sup = supervisor(None);
    sup.events.publish(json!({"type": "test"}));
    let addr = serve(sup.clone()).await;

    // A client from a previous daemon run must refetch state.
    let url = format!("ws://{addr}/api/ws/events?since=99&boot=old-boot");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    assert_eq!(next_json(&mut ws).await["type"], "resync");

    // A fresh client (no boot) only gets live events.
    let url = format!("ws://{addr}/api/ws/events");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    sup.events.publish(json!({"type": "test", "n": 7}));
    assert_eq!(next_json(&mut ws).await["n"], 7);
}

#[tokio::test]
async fn seq_older_than_the_replay_buffer_gets_resync() {
    let sup = supervisor(None);
    let cap = hived::events::REPLAY_CAPACITY as u64;
    for _ in 0..cap + 5 {
        sup.events.publish(json!({"type": "test"}));
    }
    let addr = serve(sup.clone()).await;
    let boot = sup.events.boot_id().to_string();
    let url = format!("ws://{addr}/api/ws/events?since=1&boot={boot}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    assert_eq!(next_json(&mut ws).await["type"], "resync");
}

#[tokio::test]
async fn events_socket_requires_auth_and_accepts_cookie_or_bearer() {
    let store = Arc::new(Store::memory().unwrap());
    let cfg = AuthConfig {
        require_auth: true,
        ..AuthConfig::disabled_for_tests()
    };
    let sup = Arc::new(
        Supervisor::new(
            store.clone(),
            Arc::new(FakeRuntime::default()),
            RestartPolicy::default(),
        )
        .with_auth_config(cfg),
    );
    let addr = serve(sup).await;
    let url = format!("ws://{addr}/api/ws/events");

    let err = tokio_tungstenite::connect_async(&url).await.unwrap_err();
    assert!(err.to_string().contains("401"), "{err}");

    let token = common::passkey::register_first(&store, &AuthConfig::disabled_for_tests());

    let mut req = url.as_str().into_client_request().unwrap();
    req.headers_mut()
        .insert("Authorization", format!("Bearer {token}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");

    let mut req = url.as_str().into_client_request().unwrap();
    req.headers_mut()
        .insert("Cookie", format!("hive_session={token}").parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
}

#[tokio::test]
async fn a_subscriber_that_falls_behind_reconnects_with_since_and_loses_nothing() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let boot = sup.events.boot_id().to_string();
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/events"))
        .await
        .unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");

    // The test runtime is single-threaded: the server task cannot drain its live
    // receiver while this loop publishes, so it lags past the live buffer.
    let total = (hived::events::LIVE_CAPACITY * 2) as u64;
    for n in 1..=total {
        sup.events.publish(json!({"type": "test", "n": n}));
    }
    let mut seen = Vec::new();
    while let Ok(Some(Ok(msg))) = tokio::time::timeout(Duration::from_secs(3), ws.next()).await {
        if let Message::Text(t) = msg {
            let v: Value = serde_json::from_str(&t).unwrap();
            assert_ne!(
                v["type"], "resync",
                "lag inside the replay buffer needs no refetch"
            );
            seen.push(v["seq"].as_u64().unwrap());
        }
    }
    assert!(
        (seen.len() as u64) < total,
        "the subscriber should have lagged"
    );

    let since = seen.last().copied().unwrap_or(0);
    let url = format!("ws://{addr}/api/ws/events?since={since}&boot={boot}");
    let (mut ws, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    while (seen.len() as u64) < total {
        let v = next_json(&mut ws).await;
        seen.push(v["seq"].as_u64().unwrap());
    }
    assert_eq!(seen, (1..=total).collect::<Vec<_>>());
}

#[tokio::test]
async fn closing_the_socket_ends_the_subscription_without_waiting_for_an_event() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/events"))
        .await
        .unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    ws.close(None).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(2), ws.next()).await;
    assert!(
        matches!(reply, Ok(None) | Ok(Some(Ok(Message::Close(_))))),
        "server did not answer the close: {reply:?}"
    );
}

/// A browser hides the pings of the socket itself, so its page cannot tell a dead socket from a quiet one.
#[tokio::test]
async fn the_ping_is_also_an_event_that_takes_no_number() {
    let sup = supervisor(None);
    let addr = serve(sup.clone()).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/ws/events"))
        .await
        .unwrap();
    assert_eq!(next_json(&mut ws).await["type"], "hello");
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert_eq!(next_json(&mut ws).await, json!({"type": "ping"}));
    assert_eq!(sup.events.last_seq(), 0);
}
