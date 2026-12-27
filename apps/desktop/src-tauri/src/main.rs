#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use futures_util::{SinkExt, StreamExt};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message as WsMessage;

#[derive(Debug, Deserialize)]
struct ProxyRequest {
    url: String,
    method: String,
    #[serde(default)]
    headers: HashMap<String, String>,
    body: Option<String>,
    cf_client_id: Option<String>,
    cf_client_secret: Option<String>,
    bearer_token: Option<String>,
}

#[derive(Debug, Serialize)]
struct ProxyResponse {
    status: u16,
    body: String,
    /// The body is base64: set for binary bodies (images), never for text or JSON.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    base64: bool,
}

/// Text and JSON pass as they are; any other body (an image) as base64 (M6-R8).
fn proxy_body(content_type: &str, bytes: &[u8]) -> (String, bool) {
    let ct = content_type.to_ascii_lowercase();
    let text = ct.is_empty()
        || ct.starts_with("text/")
        || ct.contains("json")
        || ct.contains("xml")
        || ct.contains("javascript");
    if text {
        (String::from_utf8_lossy(bytes).into_owned(), false)
    } else {
        use base64::Engine as _;
        (base64::engine::general_purpose::STANDARD.encode(bytes), true)
    }
}

/// A body that breaks off is an error, never an empty answer.
async fn read_body(resp: reqwest::Response) -> Result<Vec<u8>, String> {
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("the answer broke off: {e}"))?;
    Ok(bytes.to_vec())
}

#[tauri::command]
async fn proxy_request(req: ProxyRequest) -> Result<ProxyResponse, String> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client error: {e}"))?;

    let method = reqwest::Method::from_bytes(req.method.as_bytes())
        .map_err(|e| format!("invalid method: {e}"))?;
    let mut headers = HeaderMap::new();
    for (k, v) in req.headers {
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(&v),
        ) {
            headers.insert(name, val);
        }
    }
    if let Some(id) = req.cf_client_id.filter(|s| !s.trim().is_empty())
        && let Ok(val) = HeaderValue::from_str(id.trim())
    {
        headers.insert(HeaderName::from_static("cf-access-client-id"), val);
    }
    if let Some(sec) = req.cf_client_secret.filter(|s| !s.trim().is_empty())
        && let Ok(val) = HeaderValue::from_str(sec.trim())
    {
        headers.insert(HeaderName::from_static("cf-access-client-secret"), val);
    }
    if let Some(tok) = req.bearer_token.filter(|s| !s.trim().is_empty())
        && let Ok(val) = HeaderValue::from_str(&format!("Bearer {}", tok.trim()))
    {
        headers.insert(AUTHORIZATION, val);
    }
    if req.body.is_some() && !headers.contains_key(CONTENT_TYPE) {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    headers.insert(
        reqwest::header::ACCEPT,
        HeaderValue::from_static("application/json"),
    );

    let mut builder = client.request(method, &req.url).headers(headers);
    if let Some(body) = req.body {
        builder = builder.body(body);
    }
    let resp = builder
        .send()
        .await
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = read_body(resp).await?;
    let (body, base64) = proxy_body(&content_type, &bytes);
    Ok(ProxyResponse {
        status,
        body,
        base64,
    })
}

#[derive(Default)]
struct TerminalSessions {
    senders: Arc<Mutex<HashMap<String, mpsc::UnboundedSender<String>>>>,
}

#[derive(Debug, Deserialize)]
struct TerminalOpenRequest {
    id: String,
    url: String,
    cf_client_id: Option<String>,
    cf_client_secret: Option<String>,
    bearer_token: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct TerminalEventPayload {
    id: String,
    data: String,
}

#[derive(Debug, Clone, Serialize)]
struct TerminalPingPayload {
    id: String,
}

#[derive(Debug, Clone, Serialize)]
struct TerminalClosedPayload {
    id: String,
    /// hived's close code; none when the connection was lost.
    code: Option<u16>,
}

fn close_code(msg: &WsMessage) -> Option<u16> {
    match msg {
        WsMessage::Close(Some(frame)) => Some(frame.code.into()),
        _ => None,
    }
}

#[tauri::command]
async fn terminal_open(
    app: AppHandle,
    state: State<'_, TerminalSessions>,
    req: TerminalOpenRequest,
) -> Result<(), String> {
    let mut ws_req = req
        .url
        .as_str()
        .into_client_request()
        .map_err(|e| format!("invalid websocket URL: {e}"))?;

    if let Some(id) = req.cf_client_id.filter(|s| !s.trim().is_empty())
        && let Ok(val) = id.trim().parse()
    {
        ws_req.headers_mut().insert("cf-access-client-id", val);
    }
    if let Some(sec) = req.cf_client_secret.filter(|s| !s.trim().is_empty())
        && let Ok(val) = sec.trim().parse()
    {
        ws_req.headers_mut().insert("cf-access-client-secret", val);
    }
    if let Some(tok) = req.bearer_token.filter(|s| !s.trim().is_empty())
        && let Ok(val) = format!("Bearer {}", tok.trim()).parse()
    {
        ws_req.headers_mut().insert("authorization", val);
    }

    let (ws_stream, _) = tokio_tungstenite::connect_async(ws_req)
        .await
        .map_err(|e| format!("websocket connect failed: {e}"))?;

    let (mut ws_tx, mut ws_rx) = ws_stream.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    let senders = state.senders.clone();
    senders.lock().unwrap().insert(req.id.clone(), tx);

    let term_id_in = req.id.clone();
    let senders_in = senders.clone();
    tokio::spawn(async move {
        while let Some(msg) = rx.recv().await {
            if ws_tx.send(WsMessage::Text(msg.into())).await.is_err() {
                break;
            }
        }
        senders_in.lock().unwrap().remove(&term_id_in);
        // The reader below tells that the socket closed: only it knows the code.
        let _ = ws_tx.close().await;
    });

    let term_id_out = req.id.clone();
    tokio::spawn(async move {
        let mut code = None;
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                WsMessage::Text(t) => {
                    let _ = app.emit(
                        "terminal-data",
                        TerminalEventPayload {
                            id: term_id_out.clone(),
                            data: t.to_string(),
                        },
                    );
                }
                WsMessage::Binary(b) => {
                    let _ = app.emit(
                        "terminal-data",
                        TerminalEventPayload {
                            id: term_id_out.clone(),
                            data: String::from_utf8_lossy(&b).into_owned(),
                        },
                    );
                }
                // The app sees a dead event socket by the pings that stay away.
                WsMessage::Ping(_) => {
                    let _ = app.emit(
                        "terminal-ping",
                        TerminalPingPayload {
                            id: term_id_out.clone(),
                        },
                    );
                }
                WsMessage::Close(_) => {
                    code = close_code(&msg);
                    break;
                }
                _ => {}
            }
        }
        senders.lock().unwrap().remove(&term_id_out);
        let _ = app.emit(
            "terminal-closed",
            TerminalClosedPayload {
                id: term_id_out,
                code,
            },
        );
    });

    Ok(())
}

#[tauri::command]
fn terminal_write(
    state: State<'_, TerminalSessions>,
    id: String,
    data: String,
) -> Result<(), String> {
    if let Some(tx) = state.senders.lock().unwrap().get(&id) {
        tx.send(data).map_err(|e| format!("send failed: {e}"))?;
    }
    Ok(())
}

#[tauri::command]
fn terminal_close(state: State<'_, TerminalSessions>, id: String) {
    state.senders.lock().unwrap().remove(&id);
}

fn main() {
    tauri::Builder::default()
        .manage(TerminalSessions::default())
        .invoke_handler(tauri::generate_handler![
            proxy_request,
            terminal_open,
            terminal_write,
            terminal_close
        ])
        .run(tauri::generate_context!())
        .expect("error while running hive desktop application");
}

#[cfg(test)]
mod tests {
    use super::{TerminalSessions, WsMessage, close_code, proxy_body, read_body};
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::protocol::CloseFrame;

    #[test]
    fn the_close_code_of_hived_is_kept() {
        let frame = CloseFrame {
            code: 4000u16.into(),
            reason: "exited".into(),
        };
        assert_eq!(close_code(&WsMessage::Close(Some(frame))), Some(4000));
        assert_eq!(close_code(&WsMessage::Close(None)), None);
    }

    #[test]
    fn removing_a_closed_terminal_drops_its_writer_channel() {
        let sessions = TerminalSessions::default();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        sessions.senders.lock().unwrap().insert("t1".into(), tx);
        sessions.senders.lock().unwrap().remove("t1");
        assert!(rx.try_recv().is_err());
        assert!(sessions.senders.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_body_that_breaks_off_is_an_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut conn, _) = server.accept().await.unwrap();
            let _ = conn.read(&mut [0; 1024]).await;
            conn.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"sess")
                .await
                .unwrap();
        });
        let resp = reqwest::get(url).await.unwrap();
        assert_eq!(resp.status(), 200);
        assert!(read_body(resp).await.unwrap_err().contains("broke off"));
    }

    #[test]
    fn binary_bodies_pass_as_base64_and_text_stays_text() {
        assert_eq!(
            proxy_body("image/png", &[0x89, b'P', b'N', b'G']),
            ("iVBORw==".to_string(), true)
        );
        assert_eq!(
            proxy_body("application/json", b"{\"a\":1}"),
            ("{\"a\":1}".to_string(), false)
        );
        assert_eq!(proxy_body("", b"plain"), ("plain".to_string(), false));
    }
}
