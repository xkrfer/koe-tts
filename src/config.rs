use anyhow::{Context, Result, ensure};
use std::{env, net::SocketAddr, path::PathBuf, time::Duration};

pub struct Config {
    pub addr: SocketAddr,
    pub key: String,
    pub runtime: PathBuf,
    pub models: PathBuf,
    pub voice_dir: Option<PathBuf>,
    pub langs: Vec<String>,
    pub default_voice: String,
    pub threads: i32,
    pub concurrency: usize,
    pub max_chars: usize,
    pub timeout: Duration,
}

fn get(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn limit(key: &str, fallback: usize, max: usize) -> Result<usize> {
    let n = get(key, &fallback.to_string())
        .parse::<usize>()
        .context(key.to_owned())?;
    ensure!((1..=max).contains(&n), "{key} must be 1..={max}");
    Ok(n)
}

impl Config {
    pub fn load(models: PathBuf, langs: Vec<String>) -> Result<Self> {
        let key = env::var("TTS_API_KEY").context("missing TTS_API_KEY")?;
        ensure!(
            (16..=256).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic()),
            "invalid TTS_API_KEY"
        );
        Ok(Self {
            key,
            addr: SocketAddr::new(
                get("HOST", "127.0.0.1").parse()?,
                get("PORT", "8001").parse()?,
            ),
            runtime: get("RUNTIME_DIR", "./runtime").into(),
            models,
            voice_dir: (get("TTS_ENABLE_CLONING", "false") == "true")
                .then(|| get("TTS_VOICE_DIR", "./custom-voices").into()),
            langs,
            default_voice: get("DEFAULT_VOICE", "mei"),
            threads: limit("TTS_THREADS", 2, 128)? as i32,
            concurrency: limit("TTS_MAX_CONCURRENCY", 1, 16)?,
            max_chars: limit("TTS_MAX_CHARS", 4096, 32768)?,
            timeout: Duration::from_secs(limit("TTS_REQUEST_TIMEOUT_SECONDS", 120, 3600)? as u64),
        })
    }
}
