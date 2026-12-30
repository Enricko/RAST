//! Resource monitor API: latest snapshot, bounded history series and container
//! resource samples.
//!
//! These endpoints are available to every authenticated user (the dashboard is
//! read-only monitoring data); no administrative role is required.

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::{AdminUser, AuthUser},
    error::{AppError, AppResult},
    monitor::{store::Range, MonitorView, DEFAULT_HISTORY_POINTS, MAX_HISTORY_POINTS},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/monitor/snapshot", get(snapshot))
        .route("/api/monitor/history", get(history))
        .route("/api/monitor/containers", get(containers))
        .route("/api/monitor/programs", get(programs))
}

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    pub metric: Option<String>,
    pub points: Option<String>,
    /// `gpuN`, only with `metric=gpu`.
    pub device: Option<String>,
    /// `live` (default), `1h`, `24h`, `7d` or `30d`; not with `metric=gpu`.
    pub range: Option<String>,
}

/// May this account see host-wide container inventory?
///
/// Only administrators and accounts allowed to use Applications may see
/// container names/ids; everyone else still gets host metrics (the monitor
/// itself stays available by default).
pub async fn can_see_containers(state: &AppState, user: &AuthUser) -> bool {
    if user.is_admin() {
        return true;
    }
    crate::access::app_access(&state.db, user, "applications")
        .await
        .map(|access| access.allowed)
        .unwrap_or(false)
}

/// What an account sees of the monitor: administrators the GPUs' identity,
/// accounts with Applications access the container inventory.
pub async fn view_for(state: &AppState, user: &AuthUser) -> MonitorView {
    MonitorView {
        admin: user.is_admin(),
        containers: can_see_containers(state, user).await,
    }
}

/// Validate the requested history metric. Kept separate so it can be unit
/// tested without building an `AppState`.
pub fn parse_metric(metric: Option<&str>) -> AppResult<&'static str> {
    match metric.unwrap_or("cpu").trim().to_ascii_lowercase().as_str() {
        "cpu" => Ok("cpu"),
        "mem" | "memory" => Ok("mem"),
        "net" | "network" => Ok("net"),
        "io" | "diskio" => Ok("io"),
        "gpu" | "gpus" => Ok("gpu"),
        other => Err(AppError::bad_request(format!(
            "unsupported monitor metric {other:?} (expected cpu, mem, net, io or gpu)"
        ))),
    }
}

/// `device` is `gpu` and one or two digits, and only for `metric=gpu`.
pub fn parse_device<'a>(metric: &str, device: Option<&'a str>) -> AppResult<Option<&'a str>> {
    let Some(device) = device else {
        return Ok(None);
    };
    let digits = device.strip_prefix("gpu").unwrap_or_default();
    if metric != "gpu" {
        return Err(AppError::bad_request("device is only for metric=gpu"));
    }
    if !(1..=2).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AppError::bad_request(
            "device must be gpu0, gpu1, … (gpu and one or two digits)",
        ));
    }
    Ok(Some(device))
}

/// GET /api/monitor/snapshot — latest sample, sampling on demand if the
/// maintenance timer has not produced one yet.
pub async fn snapshot(State(state): State<AppState>, user: AuthUser) -> Json<Value> {
    let view = view_for(&state, &user).await;
    state.monitor.look();
    let snapshot = match state.monitor.latest() {
        Some(snapshot) => snapshot,
        None => state.monitor.sample().await,
    };
    Json(crate::monitor::redact_for(&view, &snapshot))
}

/// `range`: `live` (the default), `1h`, `24h`, `7d` or `30d`. GPUs have the
/// live history only.
pub fn parse_range(metric: &str, range: Option<&str>) -> AppResult<Range> {
    let parsed = Range::parse(range)
        .ok_or_else(|| AppError::bad_request("range must be live, 1h, 24h, 7d or 30d"))?;
    if metric == "gpu" && parsed != Range::Live {
        return Err(AppError::bad_request("GPUs have the live history only"));
    }
    Ok(parsed)
}

/// GET /api/monitor/history?metric=cpu|mem|net|io|gpu&range=live|1h|24h|7d|30d&points=120[&device=gpu0]
pub async fn history(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<HistoryQuery>,
) -> AppResult<Json<Value>> {
    let metric = parse_metric(query.metric.as_deref())?;
    let device = parse_device(metric, query.device.as_deref())?;
    let range = parse_range(metric, query.range.as_deref())?;
    let points = crate::api::parse_bounded(
        query.points.as_deref(),
        DEFAULT_HISTORY_POINTS,
        MAX_HISTORY_POINTS,
    );
    if metric == "gpu" {
        // Every account with Resource Monitor access; labels follow the role.
        return Ok(Json(state.monitor.gpu_history(
            device,
            points,
            user.is_admin(),
        )));
    }
    let series = state
        .monitor
        .history_range(&state.db, metric, range, points)
        .await?
        .ok_or_else(|| AppError::bad_request("unsupported monitor metric"))?;
    Ok(Json(series))
}

/// GET /api/monitor/programs — what each service, container and account uses
/// now (administrators).
async fn programs(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(crate::monitor::programs::view(&state).await)
}

/// GET /api/monitor/containers — container resource samples. Returns an empty
/// list (with a reason) when Docker is disabled or the worker is unavailable.
pub async fn containers(State(state): State<AppState>, user: AuthUser) -> Json<Value> {
    let view = view_for(&state, &user).await;
    state.monitor.look();
    let mut body = state.monitor.containers();
    if let Some(snapshot) = state.monitor.latest() {
        if let Some(object) = body.as_object_mut() {
            object.insert("ts".to_string(), snapshot["ts"].clone());
            object.insert(
                "docker".to_string(),
                snapshot["components"]
                    .as_array()
                    .and_then(|components| {
                        components
                            .iter()
                            .find(|component| component["id"] == "docker")
                            .cloned()
                    })
                    .unwrap_or(Value::Null),
            );
        }
    }
    Json(crate::monitor::redact_for(&view, &body))
}

/// Small endpoint summary used by tests and documentation tooling.
pub fn endpoint_list() -> Value {
    json!([
        "GET /api/monitor/snapshot",
        "GET /api/monitor/history?metric=cpu|mem|net|io&range=live|1h|24h|7d|30d&points=120",
        "GET /api/monitor/history?metric=gpu&points=60[&device=gpu0]",
        "GET /api/monitor/containers"
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use http_body_util::BodyExt;

    fn test_config(dir: &std::path::Path) -> crate::config::Config {
        let mut cfg =
            crate::config::Config::from_parts(None, crate::config::FileConfig::default(), |_| None)
                .unwrap();
        cfg.data_dir = dir.join("data");
        cfg.storage_dir = dir.join("storage");
        cfg.worker_socket = dir.join("worker.sock");
        cfg.docker_enabled = false;
        cfg.monitor_interval_secs = 1;
        cfg.db_max_connections = 2;
        cfg.job_concurrency = 1;
        cfg
    }

    fn normal_user() -> AuthUser {
        AuthUser {
            id: 2,
            username: "alice".into(),
            display_name: "Alice".into(),
            role: crate::auth::Role::User,
            session_id: "test".into(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        }
    }

    fn admin() -> AuthUser {
        AuthUser {
            id: 1,
            username: "admin".into(),
            display_name: "Admin".into(),
            role: crate::auth::Role::Admin,
            session_id: "test".into(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        }
    }

    async fn body_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn metric_parsing_is_strict() {
        assert_eq!(parse_metric(None).unwrap(), "cpu");
        assert_eq!(parse_metric(Some("CPU")).unwrap(), "cpu");
        assert_eq!(parse_metric(Some("mem")).unwrap(), "mem");
        assert_eq!(parse_metric(Some("memory")).unwrap(), "mem");
        assert_eq!(parse_metric(Some("network")).unwrap(), "net");
        assert_eq!(parse_metric(Some("gpu")).unwrap(), "gpu");
        assert_eq!(parse_metric(Some("GPUs")).unwrap(), "gpu");
        let err = parse_metric(Some("disk")).unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);
        assert!(
            err.to_string().contains("gpu"),
            "the message lists gpu: {err}"
        );

        // `device`: gpu and one or two digits, only with metric=gpu.
        assert_eq!(parse_device("gpu", None).unwrap(), None);
        for ok in ["gpu0", "gpu1", "gpu15", "gpu99"] {
            assert_eq!(parse_device("gpu", Some(ok)).unwrap(), Some(ok));
        }
        for bad in [
            "",
            "gpu",
            "gpu123",
            "GPU0",
            "gpu-1",
            "gpu0 ",
            "card0",
            "gpu0/../x",
            "0",
            "gpua",
        ] {
            let err = parse_device("gpu", Some(bad)).unwrap_err();
            assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST, "{bad:?}");
        }
        for metric in ["cpu", "mem", "net"] {
            assert!(parse_device(metric, Some("gpu0")).is_err(), "{metric}");
        }

        assert_eq!(parse_metric(Some("io")).unwrap(), "io");
        assert_eq!(parse_metric(Some("diskio")).unwrap(), "io");
        assert_eq!(parse_range("cpu", None).unwrap(), Range::Live);
        assert_eq!(parse_range("cpu", Some("7d")).unwrap(), Range::Week);
        assert_eq!(parse_range("io", Some("30d")).unwrap(), Range::Month);
        assert_eq!(parse_range("gpu", Some("live")).unwrap(), Range::Live);
        for (metric, bad) in [("cpu", "1y"), ("mem", "-1"), ("gpu", "24h")] {
            let err = parse_range(metric, Some(bad)).unwrap_err();
            assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn snapshot_history_and_containers_respond() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(test_config(dir.path())).await.unwrap();

        let response = snapshot(State(state.clone()), admin())
            .await
            .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = body_json(response).await;
        assert!(body["host"].is_object());
        assert!(body["host"]["cpuCores"].as_u64().unwrap() >= 1);
        assert_eq!(body["unavailable"], false);
        // Administrators keep the full container inventory payload.
        assert!(body.get("containersRestricted").is_none(), "{body}");

        // A regular account (no Applications grant) gets host metrics only.
        let response = snapshot(State(state.clone()), normal_user())
            .await
            .into_response();
        let body = body_json(response).await;
        assert!(body["host"].is_object());
        assert_eq!(body["containers"], json!([]));
        assert_eq!(body["containersRestricted"], json!(true));

        let response = history(
            State(state.clone()),
            admin(),
            Query(HistoryQuery {
                metric: Some("mem".into()),
                points: Some("5".into()),
                device: None,
                range: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["metric"], "mem");
        assert!(!body["points"].as_array().unwrap().is_empty());

        // A saved range answers for every account (empty on a new server).
        let response = history(
            State(state.clone()),
            normal_user(),
            Query(HistoryQuery {
                metric: Some("io".into()),
                points: Some("500".into()),
                device: None,
                range: Some("7d".into()),
            }),
        )
        .await
        .unwrap()
        .into_response();
        let body = body_json(response).await;
        assert_eq!(body["range"], "7d");
        assert_eq!(body["intervalSecs"], 900);
        assert!(body["points"].is_array());

        let err = history(
            State(state.clone()),
            admin(),
            Query(HistoryQuery {
                metric: Some("disk".into()),
                points: None,
                device: None,
                range: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);

        // `gpu` answers 200 for every account; no GPU: available false.
        for user in [admin(), normal_user()] {
            let response = history(
                State(state.clone()),
                user,
                Query(HistoryQuery {
                    metric: Some("gpu".into()),
                    points: None,
                    device: None,
                    range: None,
                }),
            )
            .await
            .unwrap()
            .into_response();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let body = body_json(response).await;
            assert_eq!(body["metric"], "gpu");
            assert_eq!(body["available"], false);
            assert_eq!(body["devices"], json!([]));
        }

        let response = containers(State(state.clone()), admin())
            .await
            .into_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = body_json(response).await;
        assert_eq!(body["available"], false);
        assert!(body["containers"].as_array().unwrap().is_empty());
        assert!(body["reason"].as_str().is_some());
        assert!(body.get("containersRestricted").is_none(), "{body}");

        // Restricted accounts get an empty inventory plus the marker.
        let response = containers(State(state.clone()), normal_user())
            .await
            .into_response();
        let body = body_json(response).await;
        assert_eq!(body["containers"], json!([]));
        assert_eq!(body["containersRestricted"], json!(true));
    }

    #[tokio::test]
    async fn gpu_history_for_every_gpu_and_one() {
        use crate::monitor::gpu::{GpuView, State as GpuState, Vendor};
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::new(test_config(dir.path())).await.unwrap();
        let view = |id: &str, pci: &str, vendor: Vendor, label: &str, load: f64| {
            let mut v = GpuView::new(id.into(), pci, vendor, label.into());
            v.state = GpuState::Awake;
            v.load_percent = Some(load);
            v
        };
        let gpu = state.monitor.gpu();
        for load in [4.0, 8.0] {
            gpu.store(
                vec![
                    view(
                        "gpu0",
                        "0000:00:02.0",
                        Vendor::Intel,
                        "UHD Graphics 630",
                        load,
                    ),
                    view(
                        "gpu1",
                        "0000:01:00.0",
                        Vendor::Nvidia,
                        "GeForce GTX 1660 Ti",
                        load + 1.0,
                    ),
                ],
                crate::monitor::now_ms(),
            );
        }
        let ask = |user: AuthUser, device: Option<&str>, points: Option<&str>| {
            let state = state.clone();
            let device = device.map(str::to_string);
            let points = points.map(str::to_string);
            async move {
                history(
                    State(state),
                    user,
                    Query(HistoryQuery {
                        metric: Some("gpu".into()),
                        points,
                        device,
                        range: None,
                    }),
                )
                .await
            }
        };

        let all = body_json(
            ask(admin(), None, Some("60"))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(all["available"], true);
        assert_eq!(all["retention"], 720);
        assert_eq!(all["devices"].as_array().unwrap().len(), 2);
        assert_eq!(all["devices"][1]["label"], "GeForce GTX 1660 Ti");
        assert_eq!(all["devices"][1]["points"].as_array().unwrap().len(), 2);
        assert_eq!(all["devices"][1]["points"][1]["value"], 9.0);

        let one = body_json(
            ask(admin(), Some("gpu1"), Some("1"))
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(one["device"], "gpu1");
        assert_eq!(one["vendor"], "nvidia");
        assert_eq!(one["points"].as_array().unwrap().len(), 1);
        assert_eq!(one["points"][0]["loadPercent"], 9.0);

        // Other accounts get the vendor labels, in both forms.
        let other = body_json(
            ask(normal_user(), None, None)
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(other["devices"][0]["label"], "Intel GPU");
        assert_eq!(other["devices"][1]["label"], "NVIDIA GPU");
        assert!(!other.to_string().contains("GeForce"));
        let other = body_json(
            ask(normal_user(), Some("gpu1"), None)
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(other["label"], "NVIDIA GPU");

        // A well-formed id without a GPU: 200, nothing available.
        let none = body_json(
            ask(admin(), Some("gpu7"), None)
                .await
                .unwrap()
                .into_response(),
        )
        .await;
        assert_eq!(none["available"], false);
        assert_eq!(none["points"], json!([]));

        // A malformed device, or a device with another metric: 400.
        for bad in ["gpu", "gpu100", "x", "gpu0;"] {
            let err = ask(admin(), Some(bad), None).await.unwrap_err();
            assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST, "{bad}");
        }
        let err = history(
            State(state.clone()),
            admin(),
            Query(HistoryQuery {
                metric: Some("cpu".into()),
                points: None,
                device: Some("gpu0".into()),
                range: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::BAD_REQUEST);

        // The snapshot carries the same GPUs after the next sample.
        let sample = state.monitor.sample().await;
        assert_eq!(sample["gpus"].as_array().unwrap().len(), 2);
        let non_admin = snapshot(State(state.clone()), normal_user())
            .await
            .into_response();
        let body = body_json(non_admin).await;
        assert_eq!(body["gpus"][1]["label"], "NVIDIA GPU");
        assert!(body["gpus"][1].get("pciAddress").is_none());
    }
}
