use crate::{
    audio::{self, Format},
    config::Config,
    engine::{Event, Pool},
    voices as catalog,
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
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::json;
use std::{io, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::{
    sync::mpsc::Receiver,
    time::{Instant, timeout_at},
};

const MODEL: &str = "neutts-mini-1";
const MODELS: [&str; 6] = [
    MODEL,
    "tts-1",
    "tts-1-hd",
    "gpt-4o-mini-tts",
    "gpt-4o-mini-tts-2025-03-20",
    "gpt-4o-mini-tts-2025-12-15",
];
pub(crate) struct App {
    pub cfg: Arc<Config>,
    pub pool: Pool,
    pub enrollment: tokio::sync::Mutex<()>,
}
pub(crate) type Shared = Arc<App>;
pub(crate) type Error = (StatusCode, &'static str);
const TIMEOUT: Error = (StatusCode::REQUEST_TIMEOUT, "Request timed out");
const FAILED: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Speech generation failed",
);

pub(crate) fn error((status, msg): Error) -> Response {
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
    let app = Arc::new(App {
        cfg,
        pool,
        enrollment: tokio::sync::Mutex::new(()),
    });
    Router::new()
        .route("/v1/models", get(models))
        .route(
            "/v1/audio/voices",
            get(voices)
                .post(catalog::create)
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
        )
        .route(
            "/v1/audio/voices/{id}",
            get(catalog::detail).delete(catalog::remove),
        )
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
    Json(json!({"object":"list","data":MODELS.map(|id| json!({
        "id":id,"object":"model","created":0,"owned_by":"neuphonic","backend":MODEL
    }))}))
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
async fn voices(State(app): State<Shared>) -> Response {
    let mut voices: Vec<_> = app
        .pool
        .voices
        .iter()
        .map(|(id, v)| json!({"id":id,"language":v.language}))
        .collect();
    if let Some(dir) = &app.cfg.voice_dir {
        match catalog::list(dir) {
            Ok(custom) => voices.extend(custom),
            Err(_) => return error(FAILED),
        }
    }
    Json(json!({"object":"list","data":voices,"aliases":catalog::ALIASES,"cloning":app.cfg.voice_dir.is_some()})).into_response()
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum VoiceRef {
    Name(String),
    Id { id: String },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Speech {
    model: String,
    input: String,
    voice: Option<VoiceRef>,
    instructions: Option<String>,
    language: Option<String>,
    voice_mode: Option<String>,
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
    if !MODELS.contains(&req.model.as_str()) {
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
    let sse = match req.stream_format.as_deref().unwrap_or("audio") {
        "audio" => false,
        "sse" => true,
        _ => return Err(bad("stream_format must be audio or sse")),
    };
    let filters = audio::effects(
        req.speed.unwrap_or(1.),
        req.instructions.as_deref().unwrap_or(""),
    )
    .map_err(bad)?;
    let requested = req.voice.map(|voice| match voice {
        VoiceRef::Name(name) => name,
        VoiceRef::Id { id } => id,
    });
    let fixed = match req.voice_mode.as_deref().unwrap_or("auto") {
        "auto" => false,
        "fixed" => true,
        _ => return Err(bad("voice_mode must be auto or fixed")),
    };
    let custom = requested
        .as_deref()
        .and_then(|name| catalog::get(app.cfg.voice_dir.as_deref(), name));
    let runs = crate::language::Selection {
        requested: requested.as_deref(),
        default: &app.cfg.default_voice,
        custom_language: custom.as_ref().map(|(_, v)| v.language.as_str()),
        language: req.language.as_deref(),
        fixed,
        enabled: &app.cfg.langs,
        voices: &app.pool.voices,
    }
    .plan(&req.input)
    .map_err(bad)?;
    let mut languages = Vec::new();
    let mut ids = Vec::new();
    for run in &runs {
        if !languages.contains(&run.language.as_str()) {
            languages.push(run.language.as_str());
        }
        if !ids.contains(&run.voice.as_str()) {
            ids.push(run.voice.as_str());
        }
    }
    let voice = ids[0].to_owned();
    let voices = ids.join(",");
    let langs = languages.join(",");
    let input = app
        .pool
        .submit(runs, custom, deadline)
        .ok_or((StatusCode::TOO_MANY_REQUESTS, "All models busy"))?;
    let format = req.response_format;
    let mut rx = audio::encode(format, filters, input, deadline);
    let mut first = receive(&mut rx, deadline).await?.ok_or(FAILED)?;
    let body = if format == Format::Wav {
        while let Some(part) = receive(&mut rx, deadline).await? {
            if first.len() + part.len() > 1200 * 48000 {
                return Err(bad("WAV output exceeds 1200 seconds"));
            }
            first.extend(part);
        }
        let wav = audio::wav(&first);
        if sse {
            let frames = Bytes::from(wav);
            let events = futures_util::stream::unfold(Some(frames), |state| async move {
                let mut data = state?;
                let (output, next) = if data.is_empty() {
                    (done(), None)
                } else {
                    (delta(&data.split_to(data.len().min(16384))), Some(data))
                };
                Some((Ok::<_, io::Error>(output), next))
            });
            Body::from_stream(events)
        } else {
            Body::from(wav)
        }
    } else {
        let stream = futures_util::stream::unfold(
            Some((Some(Bytes::from(first)), rx)),
            move |state| async move {
                let (first, mut rx) = state?;
                let result = match first {
                    Some(buf) => Ok(Some(buf)),
                    None => receive(&mut rx, deadline).await.map(|v| v.map(Bytes::from)),
                };
                match result {
                    Ok(Some(mut data)) => {
                        let tail = if sse && data.len() > 16384 {
                            Some(data.split_off(16384))
                        } else {
                            None
                        };
                        Some((Ok(if sse { delta(&data) } else { data }), Some((tail, rx))))
                    }
                    Ok(None) if sse => Some((Ok(done()), None)),
                    Ok(None) => None,
                    Err((_, msg)) if sse => {
                        Some((Ok(frame(json!({"type":"error","message":msg}))), None))
                    }
                    Err((_, msg)) => Some((Err(io::Error::other(msg)), None)),
                }
            },
        );
        Body::from_stream(stream)
    };
    let mime = if sse {
        "text/event-stream"
    } else {
        format.mime()
    };
    Ok((
        [
            ("content-type", mime),
            ("x-accel-buffering", "no"),
            ("x-sample-rate", "24000"),
            ("x-tts-voice", voice.as_str()),
            ("x-tts-voices", voices.as_str()),
            ("x-tts-languages", langs.as_str()),
            ("x-tts-model", MODEL),
        ],
        body,
    )
        .into_response())
}

fn frame(value: serde_json::Value) -> Bytes {
    Bytes::from(format!("data: {value}\n\n"))
}
fn delta(data: &[u8]) -> Bytes {
    frame(json!({"type":"speech.audio.delta","delta":STANDARD.encode(data)}))
}
fn done() -> Bytes {
    frame(json!({"type":"speech.audio.done"}))
}
