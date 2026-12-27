use crate::{events, model::Window, AppState};
use axum::{
    extract::{Query, State},
    http::{header, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use rust_embed::RustEmbed;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tower_http::{
    compression::CompressionLayer, set_header::SetResponseHeaderLayer, timeout::TimeoutLayer,
};

#[cfg(dash_bundle)]
#[derive(RustEmbed)]
#[folder = "web/dist"]
struct Assets;

#[cfg(not(dash_bundle))]
#[derive(RustEmbed)]
#[folder = "web/placeholder"]
struct Assets;

const CSP: &str = "default-src 'self'; img-src 'self' data:; style-src 'self' 'unsafe-inline'";

pub fn router(state: Arc<AppState>) -> Router {
    let hdr = |name, value: &'static str| {
        SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
    };
    let timed = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/snapshot", get(api_snapshot))
        .route("/api/batch", get(api_batch))
        .route("/api/route", get(api_route))
        .route("/api/bots", get(api_bots))
        .route("/api/unusual", get(api_unusual))
        .route("/api/explorer", get(api_explorer))
        .route("/api/value", get(api_value))
        .route("/api/value/series", get(api_value_series))
        .route("/api/value/tokens", get(api_value_tokens))
        .fallback(static_asset)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(10),
        ));
    // The event stream is long-lived, so it is outside the timeout.
    Router::new()
        .route("/api/events", get(events::api_events))
        .merge(timed)
        .layer(CompressionLayer::new())
        .layer(hdr(header::CONTENT_SECURITY_POLICY, CSP))
        .layer(hdr(header::X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(hdr(header::REFERRER_POLICY, "no-referrer"))
        .with_state(state)
}

async fn static_asset(uri: Uri) -> Response {
    let path = match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    };
    let Some(file) = Assets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let cache = if path.starts_with("assets/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    (
        [
            (header::CONTENT_TYPE, file.metadata.mimetype().to_string()),
            (header::CACHE_CONTROL, cache.to_string()),
        ],
        file.data.into_owned(),
    )
        .into_response()
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Public error bodies are fixed; the detail goes to the server log only.
const DB_UNAVAILABLE: &str = "database unavailable";
const INTERNAL_ERROR: &str = "internal error";

fn json_error(status: StatusCode, msg: &str) -> Response {
    (status, Json(serde_json::json!({ "error": msg }))).into_response()
}

/// `GET /api/snapshot?window=1h|6h|24h` (default `1h`).
async fn api_snapshot(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(window) = Window::parse(q.get("window").map_or("1h", String::as_str)) else {
        return json_error(StatusCode::BAD_REQUEST, "window must be 1h, 6h or 24h");
    };
    let res = tokio::task::spawn_blocking(move || snapshot_body(&state, window, unix_now())).await;
    match res {
        Ok(Ok(body)) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
            .into_response(),
        Ok(Err(e)) => {
            log::error!("snapshot {}: {e:#}", window.as_str());
            json_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE)
        }
        Err(e) => {
            log::error!("snapshot {}: {e}", window.as_str());
            json_error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR)
        }
    }
}

/// The JSON body of a snapshot response. A cached snapshot is reused, stamped with `now`.
fn snapshot_body(state: &AppState, window: Window, now: i64) -> anyhow::Result<Vec<u8>> {
    let conn = state.pool.get()?;
    let snap = state.snapshots.get(&conn, window, now)?;
    Ok(serde_json::to_vec(&snap.at(now))?)
}

/// `GET /api/batch?window=1h|6h|24h` (default `1h`). A missing or foreign `batch.sqlite` is a
/// 200 with `running: false`.
async fn api_batch(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("batch", &q, move |w, now| {
        state.batch.body(&state.pool, w, now)
    })
    .await
}

/// `GET /api/route?window=1h|6h|24h` (default `1h`). A missing or foreign `route.sqlite` is a
/// 200 with `running: false`.
async fn api_route(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("route", &q, move |w, now| {
        state.route.body(&state.pool, w, now)
    })
    .await
}

/// `GET /api/bots?window=1h|6h|24h` (default `1h`). A missing or foreign `route.sqlite` is a
/// 200 with `running: false`; without `batch.sqlite` the fees are `null`.
async fn api_bots(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("bots", &q, move |w, now| {
        state.bots.body(&state.pool, w, now)
    })
    .await
}

/// `GET /api/explorer?before=<seq>&limit=<n>`: one page of ledgers for the Explorer tab, the
/// newest when `before` is absent. Without `value.sqlite` the cards have no value.
async fn api_explorer(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let number = |key: &str| q.get(key).map(|v| v.parse::<i64>()).transpose();
    let (Ok(before), Ok(limit)) = (number("before"), number("limit")) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "before and limit must be whole numbers",
        );
    };
    let limit = limit.unwrap_or(crate::explorer::DEFAULT_LIMIT);
    let res =
        tokio::task::spawn_blocking(move || state.explorer.body(&state.pool, before, limit)).await;
    match res {
        Ok(Ok(body)) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
            .into_response(),
        Ok(Err(e)) => {
            log::error!("explorer: {e:#}");
            json_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE)
        }
        Err(e) => {
            log::error!("explorer: {e}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR)
        }
    }
}

/// `GET /api/unusual`: the last week's unusual events. A missing or foreign `events.sqlite` is a
/// 200 with `running: false`.
async fn api_unusual(State(state): State<Arc<AppState>>) -> Response {
    side_db_response("events", &HashMap::new(), move |_, now| {
        state.unusual.body(&state.pool, now)
    })
    .await
}

/// `GET /api/value?window=1h|6h|24h` (default `1h`). A missing or foreign `value.sqlite` is a
/// 200 with `running: false`.
async fn api_value(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("value", &q, move |w, now| {
        state.value.body(&state.pool, w, now)
    })
    .await
}

/// `GET /api/value/series?window=1h|6h|24h` (default `1h`): `/api/value` per bucket, for the
/// Value tab. A missing or foreign `value.sqlite` is a 200 with `running: false`.
async fn api_value_series(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("value", &q, move |w, now| {
        state.value.series_body(&state.pool, w, now)
    })
    .await
}

/// `GET /api/value/tokens?window=1h|6h|24h` (default `1h`): the top tokens paid and pairs
/// traded, for the Value tab. A missing or foreign `value.sqlite` is a 200 with `running: false`.
async fn api_value_tokens(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    side_db_response("value", &q, move |w, now| {
        state.value.tokens_body(&state.pool, w, now)
    })
    .await
}

/// Validates `window`, runs `body` on a blocking thread and serves its JSON.
async fn side_db_response(
    name: &'static str,
    q: &HashMap<String, String>,
    body: impl FnOnce(Window, i64) -> anyhow::Result<Vec<u8>> + Send + 'static,
) -> Response {
    let Some(window) = Window::parse(q.get("window").map_or("1h", String::as_str)) else {
        return json_error(StatusCode::BAD_REQUEST, "window must be 1h, 6h or 24h");
    };
    let res = tokio::task::spawn_blocking(move || body(window, unix_now())).await;
    match res {
        Ok(Ok(body)) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            body,
        )
            .into_response(),
        Ok(Err(e)) => {
            log::error!("{name} {}: {e:#}", window.as_str());
            json_error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR)
        }
        Err(e) => {
            log::error!("{name} {}: {e}", window.as_str());
            json_error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR)
        }
    }
}

async fn healthz(State(state): State<Arc<AppState>>) -> Response {
    // The hook runs on the blocking thread too: a panic there becomes a JoinError (500).
    let res = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
        let stages = state.health.as_ref().map(|h| h());
        let conn = state.pool.get()?;
        let row = conn.query_row(
            "SELECT seq, close_time FROM ledgers ORDER BY seq DESC LIMIT 1",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        );
        match row {
            Ok(v) => Ok((Some(v), stages)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok((None, stages)),
            Err(e) => Err(e.into()),
        }
    })
    .await;
    match res {
        Ok(Ok((tip, stages))) => {
            let mut body = match tip {
                Some((seq, close)) => {
                    serde_json::json!({ "tip": seq, "age_s": (unix_now() - close).max(0) })
                }
                None => serde_json::json!({ "tip": null, "age_s": null }),
            };
            if let Some(stages) = stages {
                body["stages"] = stages;
            }
            Json(body).into_response()
        }
        Ok(Err(e)) => {
            log::error!("healthz: {e:#}");
            json_error(StatusCode::SERVICE_UNAVAILABLE, DB_UNAVAILABLE)
        }
        Err(e) => {
            log::error!("healthz: {e}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_ERROR)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Window;
    use axum::{body::Body, http::Request};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    fn state(db: &std::path::Path) -> AppState {
        let hub = Arc::new(events::EventHub::new(10));
        AppState::new(db.to_path_buf(), hub).unwrap()
    }

    fn app(db: &std::path::Path) -> Router {
        router(Arc::new(state(db)))
    }

    fn temp_db(ledgers: &[(i64, i64)]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        let conn = ingest_process::db::open(&path).unwrap();
        for (seq, close) in ledgers {
            conn.execute(
                "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
                 VALUES (?1, 'h', 'r', ?2, 0, 'test', 0)",
                rusqlite::params![seq, close],
            )
            .unwrap();
        }
        (dir, path)
    }

    async fn get_req(app: Router, uri: &str) -> Response {
        app.oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn h<'a>(r: &'a Response, name: &str) -> &'a str {
        r.headers().get(name).unwrap().to_str().unwrap()
    }

    #[tokio::test]
    async fn serves_index_with_security_headers() {
        let (_d, p) = temp_db(&[]);
        let r = get_req(app(&p), "/").await;
        assert_eq!(r.status(), 200);
        assert!(h(&r, "content-type").starts_with("text/html"));
        assert_eq!(h(&r, "content-security-policy"), CSP);
        assert_eq!(h(&r, "x-content-type-options"), "nosniff");
        assert_eq!(h(&r, "referrer-policy"), "no-referrer");
        assert_eq!(h(&r, "cache-control"), "no-cache");
    }

    #[tokio::test]
    async fn hashed_assets_are_immutable() {
        let (_d, p) = temp_db(&[]);
        let Some(name) = Assets::iter().find(|n| n.starts_with("assets/")) else {
            return; // placeholder bundle has no assets/
        };
        let r = get_req(app(&p), &format!("/{name}")).await;
        assert_eq!(r.status(), 200);
        assert_eq!(
            h(&r, "cache-control"),
            "public, max-age=31536000, immutable"
        );
    }

    /// The OFL requires the licence to travel with the fonts; only a built bundle embeds them.
    #[cfg(dash_bundle)]
    #[tokio::test]
    async fn font_licences_are_served() {
        let (_d, p) = temp_db(&[]);
        for f in ["inter-OFL.txt", "jetbrains-mono-OFL.txt"] {
            let r = get_req(app(&p), &format!("/licenses/{f}")).await;
            assert_eq!(r.status(), 200, "{f}");
            assert!(h(&r, "content-type").starts_with("text/plain"), "{f}");
            let body = r.into_body().collect().await.unwrap().to_bytes();
            let text = String::from_utf8_lossy(&body);
            assert!(text.contains("SIL Open Font License, Version 1.1"), "{f}");
        }
    }

    #[tokio::test]
    async fn unknown_path_is_404() {
        let (_d, p) = temp_db(&[]);
        let r = get_req(app(&p), "/nope.js").await;
        assert_eq!(r.status(), 404);
        assert_eq!(h(&r, "x-content-type-options"), "nosniff");
        assert_eq!(h(&r, "content-security-policy"), CSP);
    }

    #[tokio::test]
    async fn healthz_includes_stages_from_hook() {
        let (_d, p) = temp_db(&[(100, 1)]);
        let mut st = state(&p);
        st.health = Some(Arc::new(
            || serde_json::json!({"fetch": {"state": "running"}}),
        ));
        let r = get_req(router(Arc::new(st)), "/healthz").await;
        assert_eq!(r.status(), 200);
        let v = json(r).await;
        assert_eq!(v["stages"]["fetch"]["state"], "running");
        assert_eq!(v["tip"], 100);
    }

    #[tokio::test]
    async fn healthz_without_hook_is_unchanged() {
        let (_d, p) = temp_db(&[(100, 1)]);
        let v = json(get_req(app(&p), "/healthz").await).await;
        assert!(v.get("stages").is_none());
    }

    #[tokio::test]
    async fn healthz_reports_tip() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let (_d, p) = temp_db(&[(100, now - 10), (101, now - 5)]);
        let r = get_req(app(&p), "/healthz").await;
        assert_eq!(r.status(), 200);
        assert_eq!(h(&r, "referrer-policy"), "no-referrer");
        let body = r.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(v["tip"], 101);
        let age = v["age_s"].as_i64().unwrap();
        assert!((5..=8).contains(&age), "age {age}");

        let (_d2, p2) = temp_db(&[]);
        let r = get_req(app(&p2), "/healthz").await;
        assert_eq!(r.status(), 200);
        let body = r.into_body().collect().await.unwrap().to_bytes();
        let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(v["tip"].is_null());
    }

    async fn json(r: Response) -> serde_json::Value {
        let body = r.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn explorer_returns_a_page() {
        let (_d, p) = temp_db(&[(5, 60), (6, 64), (7, 68)]);
        let r = get_req(app(&p), "/api/explorer?limit=2").await;
        assert_eq!(r.status(), 200);
        assert!(h(&r, "content-type").starts_with("application/json"));
        assert_eq!(h(&r, "cache-control"), "no-cache");
        let v = json(r).await;
        assert_eq!(v["newest"], 7);
        assert_eq!(v["ledgers"].as_array().unwrap().len(), 2);
        let v = json(get_req(app(&p), "/api/explorer?before=7").await).await;
        assert_eq!(v["ledgers"][0]["seq"], 6);
        // No `limit` means the default.
        let v = json(get_req(app(&p), "/api/explorer").await).await;
        assert_eq!(v["ledgers"].as_array().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn explorer_rejects_a_bad_number() {
        let (_d, p) = temp_db(&[(5, 60)]);
        for uri in [
            "/api/explorer?before=abc",
            "/api/explorer?limit=x",
            "/api/explorer?limit=1.5",
            "/api/explorer?before=",
        ] {
            let r = get_req(app(&p), uri).await;
            assert_eq!(r.status(), 400, "{uri}");
            let v = json(r).await;
            assert_eq!(v["error"], "before and limit must be whole numbers");
        }
    }

    #[tokio::test]
    async fn explorer_works_without_a_value_database() {
        let (_d, p) = temp_db(&[(5, 60)]);
        let v = json(get_req(app(&p), "/api/explorer").await).await;
        assert_eq!(v["value_running"], false);
        assert!(v["ledgers"][0]["value"].is_null());
    }

    #[tokio::test]
    async fn explorer_reads_value_from_the_value_database() {
        let (_d, p) = temp_db(&[(5, 60)]);
        let value = ingest_value::db::open(&p.with_file_name("value.sqlite")).unwrap();
        value
            .execute(
                "INSERT INTO ledgers VALUES (5, 60, 0, 2.5, 0, 0, 0.0, 0)",
                [],
            )
            .unwrap();
        drop(value);
        let v = json(get_req(app(&p), "/api/explorer").await).await;
        assert_eq!(v["value_running"], true);
        assert_eq!(v["ledgers"][0]["value"]["paid_usd"], 2.5);
    }

    #[tokio::test]
    async fn bad_window_is_400() {
        let (_d, p) = temp_db(&[(1, 60)]);
        let r = get_req(app(&p), "/api/snapshot?window=2h").await;
        assert_eq!(r.status(), 400);
        assert!(h(&r, "content-type").starts_with("application/json"));
        let v = json(r).await;
        assert_eq!(v["error"], "window must be 1h, 6h or 24h");
    }

    #[tokio::test]
    async fn snapshot_route_defaults_to_1h() {
        let (_d, p) = temp_db(&[(1, 60), (2, 64)]);
        let r = get_req(app(&p), "/api/snapshot").await;
        assert_eq!(r.status(), 200);
        assert_eq!(h(&r, "cache-control"), "no-cache");
        assert!(h(&r, "content-type").starts_with("application/json"));
        let v = json(r).await;
        assert_eq!(v["window"], "1h");
        assert_eq!(v["bucket_secs"], 60);
        assert_eq!(v["tip"]["seq"], 2);
        assert_eq!(v["series"].as_array().unwrap().len(), 60);

        let r = get_req(app(&p), "/api/snapshot?window=24h").await;
        assert_eq!(r.status(), 200);
        assert_eq!(json(r).await["bucket_secs"], 300);
    }

    #[test]
    fn snapshot_is_cached_until_tip_changes() {
        let (_d, p) = temp_db(&[(1, 60), (2, 64)]);
        let state = state(&p);
        let conn = state.pool.get().unwrap();
        let a = state.snapshots.get(&conn, Window::H1, 100).unwrap();
        let b = state.snapshots.get(&conn, Window::H1, 101).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        let other = state.snapshots.get(&conn, Window::H6, 101).unwrap();
        assert!(!Arc::ptr_eq(&a, &other));

        let w = ingest_process::db::open(&p).unwrap();
        w.execute(
            "INSERT INTO ledgers (seq, hash, tx_root, close_time, tx_count, source, minute_agg) \
             VALUES (3, 'h', 'r', 68, 0, 'light', 1)",
            [],
        )
        .unwrap();
        let c = state.snapshots.get(&conn, Window::H1, 102).unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(c.tip.as_ref().unwrap().seq, 3);

        let d = state.snapshots.get(&conn, Window::H1, 103).unwrap();
        assert!(Arc::ptr_eq(&c, &d));
        state.snapshots.invalidate();
        let e = state.snapshots.get(&conn, Window::H1, 104).unwrap();
        assert!(!Arc::ptr_eq(&d, &e));
    }

    #[test]
    fn cached_snapshot_is_stamped_with_response_time() {
        let (_d, p) = temp_db(&[(1, 60), (2, 64)]);
        let state = state(&p);
        let body = |now| -> serde_json::Value {
            serde_json::from_slice(&snapshot_body(&state, Window::H1, now).unwrap()).unwrap()
        };
        let cached = |now| {
            let conn = state.pool.get().unwrap();
            state.snapshots.get(&conn, Window::H1, now).unwrap()
        };
        let mut first = body(100);
        let a = cached(100);
        let mut second = body(200);
        assert!(Arc::ptr_eq(&a, &cached(200)), "tip unchanged: body reused");
        assert_eq!(first["server_time"], 100);
        assert_eq!(second["server_time"], 200);
        first["server_time"] = 0.into();
        second["server_time"] = 0.into();
        assert_eq!(first, second);
    }

    #[test]
    fn missing_database_is_a_clear_error() {
        let err = crate::db::open_ro(std::path::Path::new("/nonexistent/x.sqlite")).unwrap_err();
        assert!(err.to_string().contains("Start ingest-process first"));
    }

    /// A database file without the schema: every query fails with "no such table".
    fn broken_db() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.sqlite");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE unrelated (x INTEGER)")
            .unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn database_errors_are_a_fixed_503() {
        let (_d, p) = broken_db();
        for uri in ["/api/snapshot", "/healthz"] {
            let r = get_req(app(&p), uri).await;
            assert_eq!(r.status(), 503, "{uri}");
            assert!(
                h(&r, "content-type").starts_with("application/json"),
                "{uri}"
            );
            let v = json(r).await;
            assert_eq!(
                v,
                serde_json::json!({ "error": "database unavailable" }),
                "{uri}: no SQLite detail leaks"
            );
        }
    }

    #[tokio::test]
    async fn healthz_uses_the_pool() {
        let (_d, p) = temp_db(&[(100, 1)]);
        let st = Arc::new(state(&p));
        // Hold every connection the pool may open: healthz has to wait for one, not open its own.
        let held: Vec<_> = (0..4).map(|_| st.pool.get().unwrap()).collect();
        let fut = tokio::spawn(get_req(router(st.clone()), "/healthz"));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !fut.is_finished(),
            "healthz opened a connection outside the pool"
        );
        drop(held);
        let r = fut.await.unwrap();
        assert_eq!(r.status(), 200);
    }
}
