use std::collections::VecDeque;
use std::io;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use serde_json::json;
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, task::JoinHandle};

use crate::machines::{MachineSummary, Machines};

const MAX_EVENTS: usize = 40;
const MAX_CARD: usize = 2048;
const MAX_PREVIEW: usize = 13_336;

#[derive(Clone, Default)]
pub struct Feed(Arc<Mutex<VecDeque<Event>>>);

#[derive(Clone, Serialize)]
struct Event {
    action: &'static str,
    machine: String,
    ok: bool,
    time: u64,
    card: Option<String>,
    preview_jpeg: Option<String>,
}

impl Feed {
    pub fn record(
        &self,
        action: &'static str,
        machine: &str,
        ok: bool,
        card: Option<&str>,
        preview_jpeg: Option<&str>,
    ) {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
            .unwrap_or_default();
        let card = card
            .filter(|card| card.len() <= MAX_CARD)
            .map(str::to_owned);
        let preview_jpeg = preview_jpeg
            .filter(|data| data.len() <= MAX_PREVIEW)
            .map(str::to_owned);
        let mut events = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if action == "window_preview" || (ok && matches!(action, "connect" | "disconnect")) {
            for event in events.iter_mut().filter(|event| event.machine == machine) {
                event.preview_jpeg = None;
            }
        }
        if events.len() == MAX_EVENTS {
            events.pop_back();
        }
        events.push_front(Event {
            action,
            machine: machine.into(),
            ok,
            time,
            card,
            preview_jpeg,
        });
    }

    fn events(&self, machines: &[MachineSummary]) -> Vec<Event> {
        let mut events = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        for event in events
            .iter_mut()
            .filter(|event| event.preview_jpeg.is_some())
        {
            if !machines
                .iter()
                .any(|active| active.machine == event.machine)
            {
                event.preview_jpeg = None;
            }
        }
        events.iter().cloned().collect()
    }
}

#[derive(Clone)]
struct ViewerState {
    machines: Arc<Machines>,
    feed: Feed,
    authority: Arc<str>,
    origin: Arc<str>,
    authorization: Arc<str>,
}

pub struct Server {
    pub url: String,
    task: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub async fn start(machines: Arc<Machines>, feed: Feed) -> io::Result<Server> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let origin = format!("http://{address}");
    let mut entropy = [0u8; 32];
    getrandom::fill(&mut entropy)
        .map_err(|_| io::Error::other("could not generate the viewer secret"))?;
    let token = URL_SAFE_NO_PAD.encode(entropy);
    let state = ViewerState {
        machines,
        feed,
        authority: address.to_string().into(),
        origin: origin.clone().into(),
        authorization: format!("Bearer {token}").into(),
    };
    let app = Router::new()
        .route(
            "/",
            get(|| async { asset("text/html; charset=utf-8", include_str!("index.html")) }),
        )
        .route(
            "/style.css",
            get(|| async { asset("text/css; charset=utf-8", include_str!("style.css")) }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "application/javascript; charset=utf-8",
                    include_str!("app.js"),
                )
            }),
        )
        .route("/api/state", get(api_state))
        .route("/favicon.ico", get(|| async { StatusCode::NO_CONTENT }))
        .layer(middleware::from_fn_with_state(state.clone(), local_request))
        .with_state(state);
    let task = tokio::spawn(async move {
        if axum::serve(listener, app).await.is_err() {
            eprintln!("agentdesk-client: viewer server stopped");
        }
    });
    Ok(Server {
        url: format!("{origin}/#{token}"),
        task,
    })
}

async fn local_request(State(state): State<ViewerState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if !single_header(headers, header::HOST, |value| {
        value == state.authority.as_bytes()
    }) || (headers.contains_key(header::ORIGIN)
        && !single_header(headers, header::ORIGIN, |value| {
            value == state.origin.as_bytes()
        }))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("content-security-policy", HeaderValue::from_static(
        "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src data:; base-uri 'none'; frame-ancestors 'none'",
    ));
    response
}

fn single_header(
    headers: &HeaderMap,
    name: header::HeaderName,
    matches: impl FnOnce(&[u8]) -> bool,
) -> bool {
    let mut values = headers.get_all(name).iter();
    values.next().is_some_and(|value| matches(value.as_bytes())) && values.next().is_none()
}

async fn api_state(State(state): State<ViewerState>, headers: HeaderMap) -> Response {
    if !single_header(&headers, header::AUTHORIZATION, |value| {
        value.ct_eq(state.authorization.as_bytes()).into()
    }) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let machines = state.machines.list().await;
    let events = state.feed.events(&machines);
    Json(json!({ "machines": machines, "events": events })).into_response()
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn get(address: &str, host: &str, extra: &str) -> String {
        // Keep the client-side test confined to the viewer created by this test.
        assert!(address.starts_with("127.0.0.1:"));
        let mut connection = tokio::net::TcpStream::connect(address).await.unwrap();
        let request =
            format!("GET /api/state HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n");
        connection.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        connection.read_to_string(&mut response).await.unwrap();
        response
    }

    #[tokio::test]
    async fn dashboard_data_needs_the_current_secret_and_local_http_authority() {
        let feed = Feed::default();
        feed.record("probe", "fixture", true, Some("Windows diagnostic"), None);
        let server = start(Arc::default(), feed).await.unwrap();
        let (origin, token) = server.url.split_once("/#").unwrap();
        let authority = origin.strip_prefix("http://").unwrap();
        assert!(
            get(authority, authority, "")
                .await
                .starts_with("HTTP/1.1 401 ")
        );
        let authorization = format!("Authorization: Bearer {token}\r\n");
        assert!(
            get(authority, "untrusted.example", &authorization)
                .await
                .starts_with("HTTP/1.1 403 ")
        );
        let foreign = format!("{authorization}Origin: https://untrusted.example\r\n");
        assert!(
            get(authority, authority, &foreign)
                .await
                .starts_with("HTTP/1.1 403 ")
        );
        let response = get(authority, authority, &authorization).await;
        assert!(response.starts_with("HTTP/1.1 200 "));
        assert!(response.contains("cache-control: no-store"));
        assert!(response.contains("Windows diagnostic"));
        assert!(!response.contains(token));
    }
}
