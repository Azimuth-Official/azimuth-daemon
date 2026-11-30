//! The server's per-minute ceiling (HTTP 429 body field `max_observations_per_minute`) and the
//! retry buffer: a chunk larger than the ceiling can never be admitted, so it is resent at once
//! in pieces the ceiling allows (like a 413 split), the size is not regrown past it, and the
//! operator gets one warning naming the config fix. Child module of `pending`; the small
//! fake-API helpers below are copies of the ones in `pending_tests.rs`, which are private to it.

use super::*;
use std::sync::Arc;

use axum::http::{HeaderName, HeaderValue, StatusCode};

type Seen = Arc<Mutex<Vec<serde_json::Value>>>;

#[derive(Clone)]
struct Reply {
    code: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn ok_for(v: &serde_json::Value) -> Reply {
    let n = n_of(v);
    Reply { code: 200, headers: vec![], body: format!(r#"{{"accepted":{n},"rejected":[]}}"#) }
}

/// The 429 the server answers when a node is over its per-minute ceiling `c`.
fn ceiling_429(c: u64) -> Reply {
    Reply {
        code: 429,
        headers: vec![("retry-after", "30".to_string())],
        body: format!(
            r#"{{"error":"Rate limit exceeded: max {c} observations per minute for this node","max_observations_per_minute":{c},"retry_after_seconds":30,"current_window_count":0}}"#
        ),
    }
}

/// A 429 from an old server: no ceiling field.
fn old_429() -> Reply {
    Reply { code: 429, headers: vec![("retry-after", "30".to_string())], body: "{}".into() }
}

fn n_of(v: &serde_json::Value) -> usize {
    v["observations"].as_array().map_or(0, |a| a.len())
}

fn sizes(seen: &Seen) -> Vec<usize> {
    seen.lock().unwrap().iter().map(n_of).collect()
}

async fn fake(reply: impl Fn(usize, &serde_json::Value) -> Reply + Send + Sync + 'static) -> (String, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let (rec, reply) = (Arc::clone(&seen), Arc::new(reply));
    let app = axum::Router::new().fallback(move |body: axum::body::Bytes| {
        let (rec, reply) = (Arc::clone(&rec), Arc::clone(&reply));
        async move {
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
            let idx = {
                let mut g = rec.lock().unwrap();
                g.push(v.clone());
                g.len() - 1
            };
            let r = reply(idx, &v);
            let mut h = axum::http::HeaderMap::new();
            for (k, val) in &r.headers {
                h.insert(HeaderName::from_static(k), HeaderValue::from_str(val).unwrap());
            }
            (StatusCode::from_u16(r.code).unwrap(), h, r.body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.ok();
    });
    (format!("http://{addr}"), seen)
}

fn client_to(base: &str) -> ApiClient {
    ApiClient::new(base, Arc::new(std::sync::RwLock::new("k".to_string())))
}

fn obs_n(n: u64) -> Observation {
    Observation {
        signal_type: "fm_rds".into(),
        observed_at: chrono::Utc::now(),
        frequency_hz: Some(n),
        timestamp_ns: None,
        tdoa_offset_ns: None,
        signal_strength_dbm: None,
        snr_db: None,
        source_id: None,
        raw_data: None,
    }
}

fn many(range: std::ops::Range<u64>) -> Vec<Observation> {
    range.map(obs_n).collect()
}

fn secs(base: Instant, s: u64) -> Instant {
    base + Duration::from_secs(s)
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for LogCapture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = LogCapture;
    fn make_writer(&'a self) -> LogCapture {
        self.clone()
    }
}

fn capture_logs() -> (LogCapture, tracing::subscriber::DefaultGuard) {
    let cap = LogCapture::default();
    let sub = tracing_subscriber::fmt().with_writer(cap.clone()).with_ansi(false).with_max_level(tracing::Level::INFO).finish();
    (cap, tracing::subscriber::set_default(sub))
}

fn lines_with(cap: &LogCapture, needle: &str) -> Vec<String> {
    String::from_utf8_lossy(&cap.0.lock().unwrap()).lines().filter(|l| l.contains(needle)).map(str::to_string).collect()
}

/// The tests that reach the ceiling warning run one at a time. `tracing` caches, per callsite, whether
/// any subscriber wants it; when a test thread WITHOUT a subscriber is the first to hit the callsite
/// while another test's thread-local subscriber is the only one registered, the cached answer is
/// "nobody" and the log-capture test below would see nothing. Serializing them keeps that test
/// deterministic; nothing else in the crate reaches this callsite.
static CEILING_SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    CEILING_SERIAL.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn ceiling_429_splits_an_oversized_chunk_and_resends_at_once() {
    let _serial = serial();
    let (base, seen) = fake(|_, v| if n_of(v) > 60 { ceiling_429(60) } else { ok_for(v) }).await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    flush(&buf, &client, "n1", many(0..100), t0).await;
    let s = buf.stats();
    assert_eq!(sizes(&seen), vec![100, 60, 40], "one flush: the 429 is followed by an immediate resend in pieces of at most 60");
    assert_eq!((s.delivered, s.pending, s.parked), (100, 0, 0), "{s:?}");
}

#[tokio::test]
async fn ceiling_is_not_regrown_by_the_413_recovery() {
    let _serial = serial();
    let (base, seen) = fake(|_, v| if n_of(v) > 60 { ceiling_429(60) } else { ok_for(v) }).await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    for c in 0..12u64 {
        flush(&buf, &client, "n1", many(c * 100..c * 100 + 100), secs(t0, c)).await;
    }
    let sizes = sizes(&seen);
    assert_eq!(sizes[0], 100, "the first request is the unclamped one: {sizes:?}");
    assert!(sizes[1..].iter().all(|n| *n <= 60), "no request after the first exceeds the ceiling: {sizes:?}");
    let s = buf.stats();
    assert_eq!((s.delivered, s.pending, s.parked), (1200, 0, 0), "{s:?}");
}

#[tokio::test]
async fn ceiling_warning_is_logged_once_and_names_the_fix() {
    let _serial = serial();
    let (cap, _guard) = capture_logs();
    // The first three requests answer 429 with the ceiling whatever their size (a full window).
    let (base, _seen) = fake(|i, v| if i < 3 { ceiling_429(60) } else { ok_for(v) }).await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    flush(&buf, &client, "n1", many(0..100), t0).await;
    for c in 1..40u64 {
        if buf.len() == 0 {
            break;
        }
        flush(&buf, &client, "n1", vec![], secs(t0, c * 31)).await;
    }
    assert_eq!(buf.len(), 0, "everything is delivered in the end");
    let lines = lines_with(&cap, "max_observations_per_minute");
    assert_eq!(lines.len(), 1, "one warning for a repeated ceiling: {lines:?}; all captured: {:?}", lines_with(&cap, ""));
    assert!(lines[0].contains("60"), "{}", lines[0]);
    assert!(lines[0].contains("max_observations_per_cycle"), "names the config key to lower: {}", lines[0]);
}

#[test]
fn clamp_reports_a_change_only_when_the_ceiling_moves() {
    // The "warn once" rule without log capture: the return value is what gates the warning.
    let _serial = serial();
    let buf = PendingBuffer::default();
    assert_eq!(buf.ceiling(), None);
    assert!(buf.clamp_to_ceiling(60));
    assert!(!buf.clamp_to_ceiling(60), "the same ceiling again is not news");
    assert!(buf.clamp_to_ceiling(40), "a lower value replaces it");
    assert!(buf.clamp_to_ceiling(60), "so does a higher one");
    assert_eq!(buf.ceiling(), Some(60));
    assert!(buf.clamp_to_ceiling(0), "zero is treated as 1");
    assert_eq!(buf.ceiling(), Some(1));
}

#[tokio::test]
async fn window_occupancy_429_is_retried_after_retry_after() {
    // PIN: a chunk within the ceiling that still gets a 429 (the window is partly used) is kept
    // and retried after Retry-After, as before.
    let _serial = serial();
    let (base, seen) = fake(|_, _| ceiling_429(60)).await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    flush(&buf, &client, "n1", many(0..40), t0).await;
    assert_eq!(sizes(&seen), vec![40]);
    flush(&buf, &client, "n1", vec![], secs(t0, 1)).await;
    assert_eq!(sizes(&seen), vec![40], "still waiting");
    flush(&buf, &client, "n1", vec![], secs(t0, 31)).await;
    assert_eq!(sizes(&seen), vec![40, 40], "retried once the wait is over");
    let s = buf.stats();
    assert_eq!((s.pending, s.parked), (40, 0), "{s:?}");
}

#[tokio::test]
async fn a_429_without_the_field_behaves_as_before() {
    // PIN (old-server compatibility): no ceiling in the body, so the same 100 items are re-sent.
    let (base, seen) = fake(|_, _| old_429()).await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    flush(&buf, &client, "n1", many(0..100), t0).await;
    assert_eq!(sizes(&seen), vec![100]);
    flush(&buf, &client, "n1", vec![], secs(t0, 31)).await;
    assert_eq!(sizes(&seen), vec![100, 100], "no ceiling known: the chunk is not shrunk");
    let s = buf.stats();
    assert_eq!((s.pending, s.parked), (100, 0), "{s:?}");
}

#[tokio::test]
async fn a_raised_ceiling_is_followed() {
    // The server first says 40, then (a later 429) says 60: the request size may grow to 60 again.
    let _serial = serial();
    let (base, seen) = fake(|i, v| match i {
        0 => ceiling_429(40),
        1 => ceiling_429(60),
        _ if n_of(v) > 60 => ceiling_429(60),
        _ => ok_for(v),
    })
    .await;
    let (buf, client, t0) = (PendingBuffer::default(), client_to(&base), Instant::now());
    flush(&buf, &client, "n1", many(0..100), t0).await;
    for c in 0..8u64 {
        flush(&buf, &client, "n1", many(100 + c * 100..200 + c * 100), secs(t0, 31 + c)).await;
    }
    let sizes = sizes(&seen);
    assert_eq!(&sizes[..2], &[100, 40], "{sizes:?}");
    assert!(sizes[2..].iter().all(|n| *n <= 60), "never above the newest ceiling: {sizes:?}");
    assert_eq!(sizes[2..].iter().max(), Some(&60), "grows from 40 to the raised ceiling of 60: {sizes:?}");
    assert_eq!(buf.stats().parked, 0);
}
