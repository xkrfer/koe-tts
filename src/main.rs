mod api;
mod audio;
mod config;
mod engine;
mod models;
mod native;
mod segment;

use anyhow::{Result, bail};
use std::{env, path::PathBuf};

#[tokio::main]
async fn main() -> Result<()> {
    if std::path::Path::new(".env").try_exists()? {
        dotenvy::from_path(".env")?;
    }
    let dir = PathBuf::from(env::var_os("MODEL_DIR").unwrap_or_else(|| "./models".into()));
    let langs = env::var("SUPPORTED_LANGUAGES").unwrap_or_else(|_| "zh,en,ja,ko".into());
    let langs: Vec<_> = langs.split(',').map(|s| s.trim().to_owned()).collect();
    let japanese = langs.iter().any(|lang| lang == "ja");
    match env::args().nth(1).as_deref() {
        Some("fetch") => models::prepare(&dir, japanese, true),
        Some("verify") => models::prepare(&dir, japanese, false),
        Some("serve") => {
            let cfg = std::sync::Arc::new(config::Config::load(dir, langs)?);
            models::prepare(&cfg.models, japanese, false)?;
            let pool = engine::Pool::start(&cfg)?;
            let listener = tokio::net::TcpListener::bind(cfg.addr).await?;
            eprintln!("koe-tts listening on {}", listener.local_addr()?);
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
            axum::serve(listener, api::router(cfg, pool))
                .with_graceful_shutdown(async move {
                    tokio::select! { _ = tokio::signal::ctrl_c() => (), _ = term.recv() => () }
                })
                .await?;
            Ok(())
        }
        _ => bail!("usage: koe-tts fetch | verify | serve"),
    }
}
