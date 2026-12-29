use crate::{
    api::{Error, Shared, error},
    models::ENCODER,
};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::{Multipart, Path as Param, State, multipart::MultipartRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    io::Cursor,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

const BAD: Error = (
    StatusCode::BAD_REQUEST,
    "Expected name, audio_sample (mono PCM16 WAV, 1-20 s), transcript, language and consent=speaker_authorized",
);
const OFF: Error = (StatusCode::FORBIDDEN, "Voice enrollment is disabled");
const MISSING: Error = (StatusCode::NOT_FOUND, "Custom voice not found");
const FAILED: Error = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "Voice storage unavailable",
);
const MAX_VOICES: usize = 32;

#[derive(Serialize, Deserialize, Clone)]
pub struct Custom {
    pub id: String,
    name: String,
    pub language: String,
    pub transcript: String,
    created_at: u64,
}

impl Custom {
    fn public(&self) -> Value {
        json!({"id":self.id,"object":"audio.voice","name":self.name,"language":self.language,"created_at":self.created_at,"custom":true})
    }
}

pub fn init(dir: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    ensure!(dir.is_dir(), "invalid voice directory");
    Ok(())
}

fn valid(id: &str) -> bool {
    id.strip_prefix("voice_")
        .is_some_and(|s| s.len() == 24 && s.bytes().all(|c| c.is_ascii_alphanumeric()))
}

pub fn get(dir: Option<&Path>, id: &str) -> Option<(PathBuf, Custom)> {
    if !valid(id) {
        return None;
    }
    let folder = dir?.join(id);
    let meta: Custom =
        serde_json::from_slice(&fs::read(folder.join("metadata.json")).ok()?).ok()?;
    (meta.id == id).then(|| (folder.join("sample.mtv"), meta))
}

pub fn list(dir: &Path) -> Result<Vec<Value>> {
    let mut result = vec![];
    for item in fs::read_dir(dir)? {
        let entry = item?;
        if let Some((_, voice)) = get(Some(dir), &entry.file_name().to_string_lossy()) {
            result.push(voice.public());
        }
    }
    Ok(result)
}

pub async fn detail(State(app): State<Shared>, Param(id): Param<String>) -> Response {
    match get(app.cfg.voice_dir.as_deref(), &id) {
        Some((_, v)) => Json(v.public()).into_response(),
        None => error(MISSING),
    }
}

pub async fn remove(State(app): State<Shared>, Param(id): Param<String>) -> Response {
    let Some(root) = &app.cfg.voice_dir else {
        return error(OFF);
    };
    if get(Some(root), &id).is_none() {
        return error(MISSING);
    }
    if fs::remove_dir_all(root.join(&id)).is_err() {
        return error(FAILED);
    }
    Json(json!({"object":"audio.voice.deleted","id":id,"deleted":true})).into_response()
}

pub async fn create(
    State(app): State<Shared>,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let Ok(form) = form else { return error(BAD) };
    enroll(app, form)
        .await
        .map(|v| Json(v).into_response())
        .unwrap_or_else(error)
}

fn samples(bytes: &[u8]) -> Result<(Vec<f32>, i32)> {
    let reader = hound::WavReader::new(Cursor::new(bytes))?;
    let spec = reader.spec();
    ensure!(
        spec.channels == 1
            && spec.bits_per_sample == 16
            && spec.sample_format == hound::SampleFormat::Int
            && (8000..=48000).contains(&spec.sample_rate),
        "invalid WAV"
    );
    ensure!(
        (spec.sample_rate..=spec.sample_rate * 20).contains(&reader.duration()),
        "invalid duration"
    );
    let data = reader
        .into_samples::<i16>()
        .map(|x| x.map(|s| s as f32 / 32768.))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((data, spec.sample_rate as i32))
}

async fn enroll(app: Shared, mut form: Multipart) -> Result<Value, Error> {
    let root = app.cfg.voice_dir.clone().ok_or(OFF)?;
    let mut fields = std::collections::HashMap::new();
    while let Some(field) = form.next_field().await.map_err(|_| BAD)? {
        let key = field.name().ok_or(BAD)?.to_owned();
        if !matches!(
            key.as_str(),
            "name" | "language" | "consent" | "type" | "transcript" | "audio_sample"
        ) || fields.contains_key(&key)
        {
            return Err(BAD);
        }
        fields.insert(key, field.bytes().await.map_err(|_| BAD)?);
    }
    let text = |key: &str| {
        fields
            .get(key)
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::trim)
            .unwrap_or("")
    };
    let name = text("name");
    let language = text("language").to_owned();
    let transcript = text("transcript");
    if text("consent") != "speaker_authorized"
        || !matches!(text("type"), "" | "audio_sample")
        || !app.cfg.langs.contains(&language)
        || !(1..=80).contains(&name.chars().count())
        || name.chars().any(char::is_control)
        || !(1..=1024).contains(&transcript.chars().count())
        || transcript.contains('\0')
    {
        return Err(BAD);
    }
    let _guard = app
        .enrollment
        .try_lock()
        .map_err(|_| (StatusCode::TOO_MANY_REQUESTS, "Enrollment busy"))?;
    if list(&root).map_err(|_| FAILED)?.len() >= MAX_VOICES {
        return Err((StatusCode::CONFLICT, "Custom voice limit reached"));
    }
    let (sample, rate) = samples(fields.get("audio_sample").ok_or(BAD)?).map_err(|_| BAD)?;
    let staging = tempfile::Builder::new()
        .prefix(".pending-")
        .rand_bytes(24)
        .tempdir_in(&root)
        .map_err(|_| FAILED)?;
    let id = format!(
        "voice_{}",
        staging
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .trim_start_matches(".pending-")
    );
    if !valid(&id) {
        return Err(FAILED);
    }
    let meta = Custom {
        id,
        name: name.into(),
        language,
        transcript: transcript.into(),
        created_at: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| FAILED)?
            .as_secs(),
    };
    let encoder = app.cfg.models.join(ENCODER);
    let (result, rx) = tokio::sync::oneshot::channel();
    app.pool
        .schedule(move |model| {
            let path = staging.path().join("sample.mtv");
            let ok = model
                .create(&encoder, &sample, rate, &meta, &path)
                .and_then(|_| model.load_custom(&path, &meta))
                .is_ok();
            if ok {
                model.unload_custom(&meta.id);
            }
            let _ = result.send((ok, meta, staging));
        })
        .ok_or((StatusCode::TOO_MANY_REQUESTS, "All models busy"))?;
    let (ok, meta, staging) = rx.await.map_err(|_| FAILED)?;
    if !ok {
        return Err((
            StatusCode::BAD_REQUEST,
            "Voice sample rejected; check speech and transcript",
        ));
    }
    fs::write(
        staging.path().join("metadata.json"),
        serde_json::to_vec(&meta).map_err(|_| FAILED)?,
    )
    .map_err(|_| FAILED)?;
    fs::rename(staging.path(), root.join(&meta.id)).map_err(|_| FAILED)?;
    Ok(meta.public())
}

pub const ALIASES: [&str; 13] = [
    "alloy", "ash", "ballad", "coral", "echo", "fable", "onyx", "nova", "sage", "shimmer", "verse",
    "marin", "cedar",
];

pub fn alias(name: &str, lang: &str) -> Option<&'static str> {
    if !ALIASES.contains(&name) {
        return None;
    }
    let low = matches!(
        name,
        "ash" | "ballad" | "echo" | "fable" | "onyx" | "verse" | "cedar"
    );
    let pair = match lang {
        "zh" if name == "onyx" || name == "cedar" => return Some("hao"),
        "zh" => ("mei", "wei"),
        "en" => ("amelia", "oscar"),
        "ko" => ("minji", "junho"),
        "ja" => ("haruka", "kenji"),
        "fr" => ("camille", "louis"),
        "de" => ("lena", "felix"),
        "es" => ("lucia", "diego"),
        "it" => ("giulia", "marco"),
        "pt" => ("beatriz", "rafael"),
        _ => return None,
    };
    Some(if low { pair.1 } else { pair.0 })
}

pub fn guess(input: &str) -> &'static str {
    if input.contains(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) {
        "ja"
    } else if input.contains(|c| ('\u{ac00}'..='\u{d7af}').contains(&c)) {
        "ko"
    } else if input.contains(|c| ('\u{3400}'..='\u{9fff}').contains(&c)) {
        "zh"
    } else {
        "en"
    }
}
