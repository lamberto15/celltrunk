//! Local HTTP control API for driving [`MockCellularBackend`] on macOS and Linux.

use crate::{MockCellularBackend, MockSnapshot};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use gateway_core::{DisconnectCause, GatewayStatus};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::watch;
use tracing::info;

#[derive(Clone)]
pub struct HttpState {
    pub mock: Arc<MockCellularBackend>,
    pub gateway_status: watch::Receiver<GatewayStatus>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StatusResponse {
    pub gateway: GatewayStatus,
    pub mock: MockSnapshot,
}

#[derive(Debug, Deserialize)]
pub struct InboundRequest {
    pub caller_id: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct CauseRequest {
    #[serde(default)]
    pub cause: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DtmfRequest {
    pub digits: String,
}

#[derive(Debug, Serialize)]
struct OkResponse {
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    call_id: Option<String>,
}

#[derive(Debug, Serialize)]
struct ErrorResponse {
    ok: bool,
    error: String,
}

fn map_err(err: String) -> Response {
    (
        StatusCode::CONFLICT,
        Json(ErrorResponse {
            ok: false,
            error: err,
        }),
    )
        .into_response()
}

pub fn build_router(
    mock: Arc<MockCellularBackend>,
    gateway_status: watch::Receiver<GatewayStatus>,
) -> Router {
    let state = HttpState {
        mock,
        gateway_status,
    };

    Router::new()
        .route("/status", get(get_status))
        .route("/mock/inbound", post(post_inbound))
        .route("/mock/ringing", post(post_ringing))
        .route("/mock/answer", post(post_answer))
        .route("/mock/reject", post(post_reject))
        .route("/mock/hangup", post(post_hangup))
        .route("/mock/dtmf", post(post_dtmf))
        .route("/mock/bt-disconnect", post(post_bt_disconnect))
        .route("/mock/bt-reconnect", post(post_bt_reconnect))
        .with_state(state)
}

pub async fn serve(
    bind: SocketAddr,
    mock: Arc<MockCellularBackend>,
    gateway_status: watch::Receiver<GatewayStatus>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), std::io::Error> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    info!(addr = %listener.local_addr()?, "mock cellular HTTP control API listening");
    let app = build_router(mock, gateway_status);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            while !*shutdown.borrow() {
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
}

async fn get_status(State(st): State<HttpState>) -> Json<StatusResponse> {
    Json(StatusResponse {
        gateway: st.gateway_status.borrow().clone(),
        mock: st.mock.snapshot(),
    })
}

async fn post_inbound(State(st): State<HttpState>, Json(body): Json<InboundRequest>) -> Response {
    match st.mock.trigger_inbound(body.caller_id) {
        Ok(id) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: Some(id.0),
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_ringing(State(st): State<HttpState>) -> Response {
    match st.mock.trigger_ringing() {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_answer(State(st): State<HttpState>) -> Response {
    match st.mock.trigger_answer() {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_reject(State(st): State<HttpState>, body: Option<Json<CauseRequest>>) -> Response {
    let cause = body
        .and_then(|b| b.0.cause)
        .map(|c| DisconnectCause::from_str_lossy(&c))
        .unwrap_or(DisconnectCause::UserBusy);
    match st.mock.trigger_reject(cause) {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_hangup(State(st): State<HttpState>, body: Option<Json<CauseRequest>>) -> Response {
    let cause = body
        .and_then(|b| b.0.cause)
        .map(|c| DisconnectCause::from_str_lossy(&c))
        .unwrap_or(DisconnectCause::NormalClearing);
    match st.mock.trigger_hangup(cause) {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_dtmf(State(st): State<HttpState>, Json(body): Json<DtmfRequest>) -> Response {
    match st.mock.trigger_dtmf(&body.digits) {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_bt_disconnect(State(st): State<HttpState>) -> Response {
    match st.mock.trigger_bt_disconnect() {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

async fn post_bt_reconnect(State(st): State<HttpState>) -> Response {
    match st.mock.trigger_bt_reconnect() {
        Ok(()) => (
            StatusCode::OK,
            Json(OkResponse {
                ok: true,
                call_id: None,
            }),
        )
            .into_response(),
        Err(err) => map_err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use gateway_core::GatewayFsm;
    use tower::ServiceExt;

    #[tokio::test]
    async fn http_api_drives_mock_and_reports_status() {
        let mock = Arc::new(MockCellularBackend::new());
        let fsm = GatewayFsm::new();
        let (_tx, rx) = watch::channel(fsm.status());
        let app = build_router(mock.clone(), rx);

        let res = app
            .clone()
            .oneshot(Request::get("/status").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let res = app
            .clone()
            .oneshot(
                Request::post("/mock/inbound")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"caller_id":"+14155551234"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            mock.snapshot().current_call.unwrap().remote_number,
            "+14155551234"
        );

        let res = app
            .oneshot(
                Request::post("/mock/hangup")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"cause":"normal"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert!(mock.snapshot().current_call.is_none());
    }
}
