use crate::{
    config::Config,
    native::{Model, Voices},
    segment,
};
use anyhow::{Result, ensure};
use std::{
    sync::{Arc, mpsc as blocking},
    thread,
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::{Instant, timeout_at},
};

pub const RATE: usize = 24_000;
const MAX_BYTES: usize = RATE * 2 * 1200;
pub enum Event {
    Audio(Vec<u8>),
    Done,
    Invalid,
    Failed,
}

type Job = Box<dyn FnOnce(&mut Model) + Send>;

pub struct Pool {
    pub voices: Voices,
    slots: Arc<Semaphore>,
    jobs: blocking::SyncSender<Job>,
}

// Each worker owns its model on its OS thread. Slots are released only when
// native inference has actually returned, including after client disconnects.
impl Pool {
    pub fn start(cfg: &Arc<Config>) -> Result<Self> {
        let (jobs, rx) = blocking::sync_channel::<Job>(cfg.concurrency);
        let rx = Arc::new(std::sync::Mutex::new(rx));
        let mut voices = Voices::new();
        for i in 0..cfg.concurrency {
            let (ready, result) = blocking::channel();
            let rx = rx.clone();
            let cfg = cfg.clone();
            thread::Builder::new()
                .name(format!("neutts-{i}"))
                .spawn(move || {
                    let mut model =
                        match Model::open(&cfg.runtime, &cfg.models, cfg.threads, &cfg.langs) {
                            Ok((model, voices)) => {
                                let _ = ready.send(Ok(voices));
                                model
                            }
                            Err(e) => {
                                let _ = ready.send(Err(e));
                                return;
                            }
                        };
                    loop {
                        let job = rx.lock().unwrap().recv();
                        let Ok(job) = job else { break };
                        job(&mut model);
                    }
                })?;
            voices = result.recv()??;
        }
        ensure!(
            voices.contains_key(&cfg.default_voice),
            "DEFAULT_VOICE is not enabled"
        );
        Ok(Self {
            voices,
            slots: Arc::new(Semaphore::new(cfg.concurrency)),
            jobs,
        })
    }

    pub fn schedule(&self, job: impl FnOnce(&mut Model) + Send + 'static) -> Option<()> {
        let slot = self.slots.clone().try_acquire_owned().ok()?;
        self.jobs
            .try_send(Box::new(move |model| {
                let _slot = slot;
                job(model);
            }))
            .ok()
    }

    pub fn submit(
        &self,
        text: String,
        voice: String,
        lang: String,
        custom: Option<(std::path::PathBuf, crate::voices::Custom)>,
        deadline: Instant,
    ) -> Option<mpsc::Receiver<Event>> {
        let (output, rx) = mpsc::channel(2);
        let rt = tokio::runtime::Handle::current();
        self.schedule(move |model| {
            let cancelled = || output.is_closed() || Instant::now() >= deadline;
            let send = |event| {
                rt.block_on(async { timeout_at(deadline, output.send(event)).await })
                    .is_ok_and(|r| r.is_ok())
            };
            if let Some((file, meta)) = &custom
                && model.load_custom(file, meta).is_err()
            {
                send(Event::Invalid);
                return;
            }
            let result = generate(
                &text,
                |s| {
                    ensure!(!cancelled(), "cancelled");
                    model.speak(&voice, &lang, s, &cancelled)
                },
                |buf| send(Event::Audio(buf)),
            );
            if custom.is_some() {
                model.unload_custom(&voice);
            }
            if !cancelled() {
                send(match result {
                    Ok(true) => Event::Done,
                    Ok(false) => Event::Invalid,
                    Err(_) => Event::Failed,
                });
            }
        })?;
        Some(rx)
    }
}

fn generate(
    text: &str,
    mut speak: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
    mut emit: impl FnMut(Vec<u8>) -> bool,
) -> Result<bool> {
    let mut pending = segment::chunks(text);
    pending.reverse();
    let mut total = 0;
    let mut gap = 0;
    while let Some(chunk) = pending.pop() {
        let trimmed = chunk.trim();
        if !trimmed.chars().any(char::is_alphanumeric) {
            gap = gap.max(segment::pause(chunk) * RATE * 2 / 1000);
            continue;
        }
        let Some(mut pcm) = speak(trimmed)? else {
            let Some((first, second)) = segment::smaller(chunk) else {
                return Ok(false);
            };
            pending.extend([second, first]);
            continue;
        };
        total += gap + pcm.len();
        if total > MAX_BYTES {
            return Ok(false);
        }
        if gap > 0 {
            let mut joined = vec![0; gap];
            joined.append(&mut pcm);
            pcm = joined;
        }
        ensure!(emit(pcm), "receiver closed");
        gap = segment::pause(chunk) * RATE * 2 / 1000;
    }
    Ok(total > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retries_without_replaying() {
        let input = "甲乙丙丁戊己庚辛壬癸".repeat(50);
        let mut output = Vec::new();
        let mut retries = 0;
        assert!(
            generate(
                &input,
                |s| {
                    if s.chars().count() > 4 {
                        retries += 1;
                        Ok(None)
                    } else {
                        Ok(Some(s.as_bytes().to_vec()))
                    }
                },
                |v| {
                    output.extend(v);
                    true
                }
            )
            .unwrap()
        );
        assert!(retries > 0);
        assert_eq!(output, input.as_bytes());
    }
    #[test]
    fn stops_on_cancel_or_irreducible_input() {
        assert!(!generate("字", |_| Ok(None), |_| panic!()).unwrap());
        let mut calls = 0;
        assert!(
            generate(
                &"句子。".repeat(200),
                |_| {
                    calls += 1;
                    Ok(Some(vec![0]))
                },
                |_| false
            )
            .is_err()
        );
        assert_eq!(calls, 1);
    }
}
