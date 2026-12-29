use crate::{
    audio,
    config::Config,
    engine::{Event, Pool},
};
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;
use std::{io, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::{
    sync::mpsc::Receiver,
    time::{Instant, timeout_at},
};

const MODEL: &str = "neutts-mini-1";
struct App {
    cfg: Arc<Config>,
    pool: Pool,
}
type Shared = Arc<App>;
type Error = (StatusCode, &'static str);
const TIMEOUT: Error = (StatusCode::REQUEST_TIMEOUT, "Request timed out");
const FAILED: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Speech generation failed",
);

fn error((status, msg): Error) -> Response {
    let kind = match status.as_u16() {
        401 => "authentication_error",
        429 => "rate_limit_error",
        500.. => "server_error",
        _ => "invalid_request_error",
    };
    (
        status,
        Json(json!({"error":{"message":msg, "type":kind,"param":null,"code":status.as_u16()}})),
    )
        .into_response()
}

pub fn router(cfg: Arc<Config>, pool: Pool) -> Router {
    let app = Arc::new(App { cfg, pool });
    Router::new()
        .route("/v1/models", get(models))
        .route("/v1/audio/voices", get(voices))
        .route("/v1/audio/speech", post(speech))
        .route_layer(middleware::from_fn_with_state(app.clone(), protect))
        .route("/health", get(health))
        .fallback(|| async { error((StatusCode::NOT_FOUND, "Unknown endpoint")) })
        .method_not_allowed_fallback(|| async {
            error((StatusCode::METHOD_NOT_ALLOWED, "Method not allowed"))
        })
        .layer(DefaultBodyLimit::max(512 * 1024))
        .with_state(app)
}

async fn models() -> impl IntoResponse {
    Json(json!({"object":"list","data":[{
        "id": MODEL, "object":"model", "created":0, "owned_by":"neuphonic"
    }]}))
}

async fn protect(State(app): State<Shared>, mut req: Request, next: Next) -> Response {
    let key = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "))
        .unwrap_or_default();
    if !bool::from(key.ct_eq(app.cfg.key.as_bytes())) {
        return error((StatusCode::UNAUTHORIZED, "Invalid API key"));
    }
    let deadline = Instant::now() + app.cfg.timeout;
    req.extensions_mut().insert(deadline);
    let mut response = timeout_at(deadline, next.run(req))
        .await
        .unwrap_or_else(|_| error(TIMEOUT));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn health(State(app): State<Shared>) -> impl IntoResponse {
    Json(
        json!({"status":"ok", "model":MODEL, "models_ready":true, "languages":app.cfg.langs,
        "default_voice":app.cfg.default_voice, "sample_rate":24000}),
    )
}
async fn voices(State(app): State<Shared>) -> impl IntoResponse {
    let voices: Vec<_> = app
        .pool
        .voices
        .iter()
        .map(|(id, v)| json!({"id":id,"language":v.language}))
        .collect();
    Json(json!({"object":"list","data":voices}))
}

#[derive(Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Format {
    #[default]
    Mp3,
    Wav,
    Pcm,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Speech {
    model: String,
    input: String,
    voice: Option<String>,
    language: Option<String>,
    #[serde(default)]
    response_format: Format,
    speed: Option<f64>,
    stream_format: Option<String>,
}

async fn speech(
    State(app): State<Shared>,
    Extension(deadline): Extension<Instant>,
    body: Result<Json<Speech>, JsonRejection>,
) -> Response {
    let req = match body {
        Ok(Json(req)) => req,
        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return error((e.status(), "Request too large"));
        }
        Err(_) => {
            return error((
                StatusCode::BAD_REQUEST,
                "Invalid JSON, fields or response_format",
            ));
        }
    };
    synthesize(app, req, deadline).await.unwrap_or_else(error)
}

async fn receive(rx: &mut Receiver<Event>, deadline: Instant) -> Result<Option<Vec<u8>>, Error> {
    if Instant::now() >= deadline {
        return Err(TIMEOUT);
    }
    match timeout_at(deadline, rx.recv()).await {
        Ok(Some(Event::Audio(data))) => Ok(Some(data)),
        Ok(Some(Event::Done)) => Ok(None),
        Ok(Some(Event::Invalid)) => Err((
            StatusCode::BAD_REQUEST,
            "Text cannot be synthesized or exceeds duration limit",
        )),
        Err(_) => Err(TIMEOUT),
        _ if Instant::now() >= deadline => Err(TIMEOUT),
        _ => Err(FAILED),
    }
}

async fn synthesize(app: Shared, req: Speech, deadline: Instant) -> Result<Response, Error> {
    let bad = |msg| (StatusCode::BAD_REQUEST, msg);
    if req.model != MODEL {
        return Err(bad("Unknown model"));
    }
    if req.input.trim().is_empty()
        || req.input.contains('\0')
        || !req.input.chars().any(char::is_alphanumeric)
    {
        return Err(bad("Expected speakable text"));
    }
    if req.input.chars().count() > app.cfg.max_chars {
        return Err((StatusCode::PAYLOAD_TOO_LARGE, "Text too long"));
    }
    if req.speed.unwrap_or(1.) != 1. || req.stream_format.as_deref().is_some_and(|f| f != "audio") {
        return Err(bad("Only speed=1 and stream_format=audio are supported"));
    }
    let voice = req.voice.unwrap_or_else(|| app.cfg.default_voice.clone());
    let meta = app
        .pool
        .voices
        .get(&voice)
        .ok_or_else(|| bad("Unknown voice"))?;
    let lang = req.language.unwrap_or_else(|| meta.language.clone());
    if !app.cfg.langs.contains(&lang) {
        return Err(bad("Unsupported language"));
    }
    let mut rx = app
        .pool
        .submit(req.input, voice, lang, deadline)
        .ok_or((StatusCode::TOO_MANY_REQUESTS, "All models busy"))?;
    let mut pcm = receive(&mut rx, deadline).await?.ok_or(FAILED)?;
    if req.response_format == Format::Pcm {
        // After HTTP 200 an error must abort the stream, never masquerade as a clean EOF.
        let body =
            futures_util::stream::try_unfold((Some(pcm), rx), move |(first, mut rx)| async move {
                let next = match first {
                    Some(pcm) => Some(pcm),
                    None => receive(&mut rx, deadline)
                        .await
                        .map_err(|(_, s)| io::Error::other(s))?,
                };
                Ok::<_, io::Error>(next.map(|buf| (Bytes::from(buf), (None, rx))))
            });
        return Ok((
            [
                ("content-type", "audio/pcm"),
                ("x-accel-buffering", "no"),
                ("x-sample-rate", "24000"),
            ],
            Body::from_stream(body),
        )
            .into_response());
    }
    while let Some(part) = receive(&mut rx, deadline).await? {
        pcm.extend(part);
    }
    let (mime, bytes) = if req.response_format == Format::Wav {
        ("audio/wav", audio::wav(&pcm))
    } else {
        ("audio/mpeg", audio::mp3(&pcm).await.map_err(|_| FAILED)?)
    };
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}
