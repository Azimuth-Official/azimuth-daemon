//! Reading the server's per-minute ceiling out of a 429 body (`ceiling_from_error`).
//! Child module of `api_client`; every test drives the real `submit_observations_detailed`
//! against a local fake API.

use super::*;

/// Local axum server answering every request with a fixed status, headers and body.
async fn spawn_reply(status: u16, headers: Vec<(&'static str, &'static str)>, body: &'static str) -> String {
    let code = axum::http::StatusCode::from_u16(status).unwrap();
    let app = axum::Router::new().fallback(move || {
        let headers = headers.clone();
        async move {
            let mut h = axum::http::HeaderMap::new();
            for (k, v) in &headers {
                h.insert(axum::http::HeaderName::from_static(k), axum::http::HeaderValue::from_static(v));
            }
            (code, h, body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    format!("http://{}", addr)
}

fn client_for(base: &str) -> ApiClient {
    let key = std::sync::Arc::new(std::sync::RwLock::new("test-key".to_string()));
    ApiClient::new(base, key)
}

fn empty_req() -> SubmitObservationsRequest {
    SubmitObservationsRequest { node_id: "n".to_string(), observations: vec![] }
}

async fn submit_err(status: u16, headers: Vec<(&'static str, &'static str)>, body: &'static str) -> anyhow::Error {
    let base = spawn_reply(status, headers, body).await;
    client_for(&base)
        .submit_observations_detailed(&empty_req())
        .await
        .expect_err("a non-2xx answer is an error")
}

const BODY_60: &str = r#"{"error":"Rate limit exceeded: max 60 observations per minute for this node","max_observations_per_minute":60,"retry_after_seconds":30,"current_window_count":12}"#;

#[tokio::test(flavor = "multi_thread")]
async fn ceiling_is_read_from_a_429_body() {
    let err = submit_err(429, vec![], BODY_60).await;
    assert_eq!(ceiling_from_error(&err), Some(60));
    assert!(!is_unauthorized(&err));
}

#[tokio::test(flavor = "multi_thread")]
async fn ceiling_is_ignored_on_other_statuses() {
    for status in [400, 403, 413, 500, 503] {
        let err = submit_err(status, vec![], BODY_60).await;
        assert_eq!(ceiling_from_error(&err), None, "status {status}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ceiling_ignores_missing_zero_negative_string_float_and_nonjson() {
    let bodies: [&'static str; 7] = [
        r#"{}"#,
        "slow down",
        r#"{"max_observations_per_minute":0}"#,
        r#"{"max_observations_per_minute":-3}"#,
        r#"{"max_observations_per_minute":"60"}"#,
        r#"{"max_observations_per_minute":60.5}"#,
        r#"{"max_observations_per_minute":1e30}"#,
    ];
    for body in bodies {
        let err = submit_err(429, vec![], body).await;
        assert_eq!(ceiling_from_error(&err), None, "body {body}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ceiling_saturates_an_absurdly_large_integer() {
    let err = submit_err(429, vec![], r#"{"max_observations_per_minute":5000000000}"#).await;
    assert_eq!(ceiling_from_error(&err), Some(u32::MAX));
}

#[tokio::test(flavor = "multi_thread")]
async fn ceiling_coexists_with_retry_after() {
    let err = submit_err(429, vec![("retry-after", "30")], BODY_60).await;
    let http = err.downcast_ref::<HttpStatusError>().expect("a status error");
    assert_eq!(http.status, 429);
    assert_eq!(http.retry_after_secs, Some(30));
    assert_eq!(ceiling_from_error(&err), Some(60));
}

#[test]
fn ceiling_of_a_non_status_error_is_none() {
    assert_eq!(ceiling_from_error(&anyhow::anyhow!("connection refused")), None);
}
