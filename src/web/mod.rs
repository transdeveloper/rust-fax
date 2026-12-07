use crate::pdf::load_fax_pages;
use crate::pdf::reader::render_text_pages;
use crate::service::FaxService;
use crate::sip::SipUaStatus;
use crate::storage::{FaxDirection, FaxRecord, FaxStoreEvent};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;
use uuid::Uuid;

const INDEX_HTML: &str = include_str!("index.html");

pub fn router(service: Arc<FaxService>) -> Router {
    Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .route("/api/status", get(status_handler))
        .route("/api/sip/reregister", post(reregister_handler))
        .route("/api/faxes", get(list_faxes_handler))
        .route("/api/faxes/send", post(send_fax_handler))
        .route("/api/faxes/:id", get(get_fax_handler))
        .route("/api/faxes/:id", delete(delete_fax_handler))
        .route("/api/faxes/:id/pdf", get(get_fax_pdf_handler))
        .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(service)
}

pub async fn serve(service: Arc<FaxService>, bind_addr: &str) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    tracing::info!("Web server listening on http://{bind_addr}");
    axum::serve(listener, router(service)).await?;
    Ok(())
}

async fn index_handler() -> Html<&'static str> {
    Html(INDEX_HTML)
}

#[derive(Serialize)]
struct StatusResponse {
    sip: crate::sip::SipUaStatus,
    total_faxes: usize,
    inbound_faxes: usize,
    outbound_faxes: usize,
}

async fn status_handler(State(svc): State<Arc<FaxService>>) -> Json<StatusResponse> {
    let sip = svc.sip_status().await;
    let faxes = svc.store.list().await;
    let inbound_faxes = faxes
        .iter()
        .filter(|f| f.direction == FaxDirection::Inbound)
        .count();
    let outbound_faxes = faxes.len() - inbound_faxes;
    Json(StatusResponse {
        sip,
        total_faxes: faxes.len(),
        inbound_faxes,
        outbound_faxes,
    })
}

async fn reregister_handler(State(svc): State<Arc<FaxService>>) -> StatusCode {
    svc.trigger_reregister();
    StatusCode::ACCEPTED
}

#[derive(Deserialize)]
struct ListQuery {
    direction: Option<FaxDirection>,
}

async fn list_faxes_handler(
    State(svc): State<Arc<FaxService>>,
    Query(q): Query<ListQuery>,
) -> Json<Vec<crate::storage::FaxRecord>> {
    let mut items = svc.store.list().await;
    if let Some(dir) = q.direction {
        items.retain(|f| f.direction == dir);
    }
    Json(items)
}

async fn get_fax_handler(
    State(svc): State<Arc<FaxService>>,
    Path(id): Path<Uuid>,
) -> Result<Json<crate::storage::FaxRecord>, StatusCode> {
    svc.store
        .get(id)
        .await
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn delete_fax_handler(
    State(svc): State<Arc<FaxService>>,
    Path(id): Path<Uuid>,
) -> Result<StatusCode, (StatusCode, Json<ErrorBody>)> {
    match svc.store.delete(id).await {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(err_json(StatusCode::NOT_FOUND, "fax not found")),
        Err(e) => Err(err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())),
    }
}

#[derive(Deserialize)]
struct PdfQuery {
    download: Option<u8>,
}

async fn get_fax_pdf_handler(
    State(svc): State<Arc<FaxService>>,
    Path(id): Path<Uuid>,
    Query(q): Query<PdfQuery>,
) -> Response {
    match svc.store.read_pdf(id).await {
        Ok(Some(bytes)) => {
            let disp = if q.download.unwrap_or(0) == 1 {
                format!(r#"attachment; filename="{id}.pdf""#)
            } else {
                format!(r#"inline; filename="{id}.pdf""#)
            };
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "application/pdf".to_string()),
                    (header::CONTENT_DISPOSITION, disp),
                ],
                bytes,
            )
                .into_response()
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn send_fax_handler(
    State(svc): State<Arc<FaxService>>,
    mut multipart: Multipart,
) -> Result<(StatusCode, Json<crate::storage::FaxRecord>), (StatusCode, Json<ErrorBody>)> {
    let mut to: Option<String> = None;
    let mut text_body: Option<String> = None;
    let mut file_name: Option<String> = None;
    let mut file_bytes: Option<Vec<u8>> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "to" => {
                if let Ok(val) = field.text().await {
                    to = Some(val.trim().to_string());
                }
            }
            "text" => {
                if let Ok(val) = field.text().await {
                    if !val.trim().is_empty() {
                        text_body = Some(val);
                    }
                }
            }
            "file" => {
                file_name = field.file_name().map(|s| s.to_string());
                if let Ok(bytes) = field.bytes().await {
                    if !bytes.is_empty() {
                        file_bytes = Some(bytes.to_vec());
                    }
                }
            }
            _ => {}
        }
    }

    let target = to
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err_json(StatusCode::BAD_REQUEST, "missing 'to' destination"))?;

    let pages = if let Some(bytes) = file_bytes {
        let fname = file_name.unwrap_or_else(|| "upload.bin".to_string());
        load_fax_pages(&fname, &bytes)
            .map_err(|e| err_json(StatusCode::BAD_REQUEST, e.to_string()))?
    } else if let Some(text) = text_body {
        render_text_pages(&text)
    } else {
        return Err(err_json(
            StatusCode::BAD_REQUEST,
            "provide either 'file' or 'text' to fax",
        ));
    };

    let record = svc
        .send_fax_async(target, pages)
        .await
        .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok((StatusCode::ACCEPTED, Json(record)))
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

fn err_json(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<ErrorBody>) {
    (status, Json(ErrorBody { error: msg.into() }))
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsEvent {
    Snapshot {
        sip: SipUaStatus,
        faxes: Vec<FaxRecord>,
    },
    SipStatus {
        sip: SipUaStatus,
    },
    FaxUpsert {
        fax: FaxRecord,
    },
    FaxDeleted {
        id: Uuid,
    },
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(svc): State<Arc<FaxService>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, svc))
}

async fn send_ws_event(socket: &mut WebSocket, event: &WsEvent) -> bool {
    match serde_json::to_string(event) {
        Ok(json) => socket.send(Message::Text(json)).await.is_ok(),
        Err(_) => false,
    }
}

async fn handle_ws(mut socket: WebSocket, svc: Arc<FaxService>) {
    let mut fax_rx = svc.store.subscribe();
    let mut status_rx = svc.sip_ua.subscribe_status();

    let sip = status_rx.borrow_and_update().clone();
    let faxes = svc.store.list().await;
    if !send_ws_event(&mut socket, &WsEvent::Snapshot { sip, faxes }).await {
        return;
    }

    loop {
        tokio::select! {
            res = status_rx.changed() => {
                if res.is_err() {
                    break;
                }
                let sip = status_rx.borrow_and_update().clone();
                if !send_ws_event(&mut socket, &WsEvent::SipStatus { sip }).await {
                    break;
                }
            }
            res = fax_rx.recv() => {
                match res {
                    Ok(FaxStoreEvent::Upsert { fax }) => {
                        if !send_ws_event(&mut socket, &WsEvent::FaxUpsert { fax }).await {
                            break;
                        }
                    }
                    Ok(FaxStoreEvent::Deleted { id }) => {
                        if !send_ws_event(&mut socket, &WsEvent::FaxDeleted { id }).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let sip = status_rx.borrow_and_update().clone();
                        let faxes = svc.store.list().await;
                        if !send_ws_event(&mut socket, &WsEvent::Snapshot { sip, faxes }).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(Message::Ping(p))) => {
                        if socket.send(Message::Pong(p)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}
