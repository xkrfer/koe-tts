use crate::engine::{Event, RATE};
use anyhow::{Result, ensure};
use serde::Deserialize;
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::mpsc,
    time::{Instant, timeout_at},
};

#[derive(Deserialize, Default, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Mp3,
    Pcm,
    Wav,
    Flac,
    Aac,
    Opus,
}

impl Format {
    pub fn mime(self) -> &'static str {
        match self {
            Self::Mp3 => "audio/mpeg",
            Self::Pcm => "audio/pcm",
            Self::Wav => "audio/wav",
            Self::Flac => "audio/flac",
            Self::Aac => "audio/aac",
            Self::Opus => "audio/ogg; codecs=opus",
        }
    }

    fn codec(self) -> &'static [&'static str] {
        match self {
            Self::Pcm | Self::Wav => &["-f", "s16le"],
            Self::Mp3 => &["-c:a", "libmp3lame", "-b:a", "96k", "-f", "mp3"],
            Self::Flac => &["-c:a", "flac", "-f", "flac"],
            Self::Aac => &["-c:a", "aac", "-b:a", "96k", "-f", "adts"],
            Self::Opus => &[
                "-c:a",
                "libopus",
                "-b:a",
                "48k",
                "-page_duration",
                "100000",
                "-f",
                "opus",
            ],
        }
    }
}

// Only fixed local presets are allowed into the filter graph. Text from the
// request is never interpreted as a command or an FFmpeg expression.
pub fn effects(speed: f64, instructions: &str) -> Result<String, &'static str> {
    if !(0.25..=4.).contains(&speed) {
        return Err("speed must be between 0.25 and 4.0");
    }
    if instructions.chars().count() > 4096 {
        return Err("instructions too long");
    }
    let instruction = instructions
        .trim()
        .trim_end_matches(['。', '.', '!', '！'])
        .to_lowercase();
    let mut factor = 1.;
    let mut pitch = 1.;
    let mut gain = 1.;
    let mut rate_set = false;
    let mut style_set = false;
    let phrases = instruction
        .replace(" and ", ",")
        .replace(['，', '、', ';', '；'], ",");
    for phrase in phrases.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let phrase = phrase
            .strip_prefix("please ")
            .or_else(|| phrase.strip_prefix('请'))
            .unwrap_or(phrase);
        let phrase = phrase
            .strip_prefix("speak in a ")
            .and_then(|s| s.strip_suffix(" tone"))
            .or_else(|| {
                phrase.strip_prefix('用').and_then(|s| {
                    s.strip_suffix("的语气朗读")
                        .or_else(|| s.strip_suffix("的语气说话"))
                })
            })
            .unwrap_or(phrase);
        let (rate, hz, volume) = match phrase {
            "" | "normal" | "natural" | "自然" | "正常" => (1., 1., 1.),
            "slow" | "slowly" | "speak slowly" | "慢一点" | "慢一些" | "慢速" | "语速慢一点" => {
                (0.8, 1., 1.)
            }
            "fast" | "quickly" | "speak quickly" | "快一点" | "快一些" | "快速" | "语速快一点" => {
                (1.25, 1., 1.)
            }
            "gentle" | "soft" | "speak softly" | "温柔" | "轻声" => (0.94, 1.02, 0.74),
            "cheerful" | "happy" | "欢快" | "开心" => (1.08, 1.06, 1.),
            "calm" | "平静" | "沉稳" => (0.92, 0.96, 0.92),
            "deep" | "低沉" => (1., 0.9, 1.),
            "high pitch" | "高音" => (1., 1.1, 1.),
            _ => {
                return Err(
                    "Unsupported instructions: use natural, slow, fast, gentle, cheerful, calm, deep or high pitch",
                );
            }
        };
        if hz == 1. && volume == 1. && rate != 1. {
            if rate_set {
                return Err("Select one speech rate");
            }
            factor = rate;
            rate_set = true;
        } else {
            if style_set {
                return Err("Select one voice style");
            }
            style_set = true;
            if !rate_set {
                factor = rate;
            }
            pitch = hz;
            gain = volume;
        }
    }
    if !style_set && !rate_set && !instructions.trim().is_empty() {
        return Err("Empty instructions");
    }
    let mut filters = Vec::new();
    if pitch != 1. {
        filters.push(format!(
            "asetrate={},aresample={RATE}",
            (RATE as f64 * pitch).round() as usize
        ));
    }
    // Chaining 0.5..2.0 stages avoids atempo's sample-skipping fast path.
    let mut tempo = (speed * factor).clamp(0.25, 4.) / pitch;
    while tempo > 2. {
        filters.push("atempo=2".into());
        tempo /= 2.;
    }
    while tempo < 0.5 {
        filters.push("atempo=0.5".into());
        tempo *= 2.;
    }
    if tempo != 1. {
        filters.push(format!("atempo={tempo:.8}"));
    }
    if gain != 1. {
        filters.push(format!("volume={gain}"));
    }
    Ok(filters.join(","))
}

pub fn wav(pcm: &[u8]) -> Vec<u8> {
    let size = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend(b"RIFF");
    out.extend((size + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // linear PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend((RATE as u32).to_le_bytes());
    out.extend((RATE as u32 * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

// One encoder per request, including across sentence boundaries. Dropping the
// HTTP body closes both pipes, kills FFmpeg and cancels the inference worker.
pub fn encode(
    format: Format,
    filters: String,
    input: mpsc::Receiver<Event>,
    deadline: Instant,
) -> mpsc::Receiver<Event> {
    if matches!(format, Format::Pcm | Format::Wav) && filters.is_empty() {
        return input;
    }
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        let end = tokio::select! {
            () = tx.closed() => return,
            result = timeout_at(deadline, transcode(format, filters, input, &tx)) => match result {
                Ok(Ok(event)) => event,
                _ => Event::Failed,
            },
        };
        let _ = timeout_at(deadline, tx.send(end)).await;
    });
    rx
}

async fn transcode(
    format: Format,
    filters: String,
    mut input: mpsc::Receiver<Event>,
    tx: &mpsc::Sender<Event>,
) -> Result<Event> {
    // Do not emit a container header for a request rejected before its first segment.
    let first = match input.recv().await {
        Some(Event::Audio(data)) => data,
        Some(end) => return Ok(end),
        None => return Ok(Event::Failed),
    };
    let mut command = Command::new("ffmpeg");
    command.args([
        "-nostdin",
        "-loglevel",
        "error",
        "-probesize",
        "32",
        "-analyzeduration",
        "0",
        "-f",
        "s16le",
        "-ar",
        "24000",
        "-ac",
        "1",
        "-i",
        "pipe:0",
    ]);
    if !filters.is_empty() {
        command.arg("-af").arg(filters);
    }
    let mut child = command
        .args(format.codec())
        .args(["-flush_packets", "1", "pipe:1"])
        .env_remove("TTS_API_KEY")
        .env_remove("HF_TOKEN")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let write = async move {
        stdin.write_all(&first).await?;
        while let Some(event) = input.recv().await {
            match event {
                Event::Audio(data) => stdin.write_all(&data).await?,
                end => return Ok::<_, anyhow::Error>(end),
            }
        }
        Ok(Event::Failed)
    };
    let read = async {
        let mut buf = [0; 16384];
        loop {
            let n = stdout.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            ensure!(
                tx.send(Event::Audio(buf[..n].to_vec())).await.is_ok(),
                "receiver closed"
            );
        }
        Ok::<_, anyhow::Error>(())
    };
    let (end, ()) = tokio::try_join!(write, read)?;
    let status = child.wait().await?;
    ensure!(
        status.success() || !matches!(end, Event::Done),
        "encoding failed"
    );
    Ok(end)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tempo_and_instructions() {
        assert_eq!(effects(1., "").unwrap(), "");
        assert_eq!(effects(0.25, "").unwrap(), "atempo=0.5,atempo=0.50000000");
        assert_eq!(effects(4., "").unwrap(), "atempo=2,atempo=2.00000000");
        assert!(effects(1., "慢一些").unwrap().contains("0.8000"));
        assert_eq!(
            effects(1., "请用温柔的语气朗读，慢一点。").unwrap(),
            effects(1., "Speak in a gentle tone and slowly.").unwrap()
        );
        assert!(effects(1., "slow,fast").is_err());
        for speed in [0.24, 4.01, f64::NAN] {
            assert!(effects(speed, "").is_err());
        }
        assert!(effects(1., "volume=10").is_err());
    }
}
