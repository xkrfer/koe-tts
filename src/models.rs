use anyhow::{Context, Result, ensure};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};
use tempfile::NamedTempFile;

const REV: &str = "0d00c58515ae2063ef41a9781a64005a0bab6ed0";
// Git object ID of the upstream SHA256SUMS at REV. Only the fixed set below is read.
const MANIFEST_ID: &str = "5be94ef293ad064e32d47540fd090628171b5b85";
pub const BACKBONE: &str = "neutts-backbone-q8_0.gguf";
pub const DECODER: &str = "neutts-decoder-q8_0.gguf";
pub const ENCODER: &str = "neutts-voice-encoder-q8_0.gguf";
const DICT: [&str; 9] = [
    "japanese/COPYING",
    "japanese/char.bin",
    "japanese/left-id.def",
    "japanese/matrix.bin",
    "japanese/pos-id.def",
    "japanese/rewrite.def",
    "japanese/right-id.def",
    "japanese/sys.dic",
    "japanese/unk.dic",
];

fn manifest(path: &Path) -> Result<String> {
    let text = fs::read_to_string(path)?;
    let mut id = Sha1::new();
    id.update(format!("blob {}\0", text.len()));
    id.update(text.as_bytes());
    ensure!(
        format!("{:x}", id.finalize()) == MANIFEST_ID,
        "wrong SHA256SUMS revision"
    );
    Ok(text)
}

fn verify(path: &Path, expected: &str) -> Result<()> {
    let mut sha = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut sha)?;
    ensure!(
        format!("{:x}", sha.finalize()) == expected,
        "SHA-256 mismatch"
    );
    Ok(())
}

fn download(dir: &Path, name: &str) -> Result<NamedTempFile> {
    let token = std::env::var("HF_TOKEN")
        .context("fetch requires a Hugging Face read token in HF_TOKEN")?;
    ensure!(
        !token.is_empty() && token.bytes().all(|b| b.is_ascii_graphic()),
        "invalid HF_TOKEN"
    );
    let path = dir.join(name);
    let parent = path.parent().unwrap();
    fs::create_dir_all(parent)?;
    let file = NamedTempFile::new_in(parent)?;
    eprintln!("Fetching {name}");
    let mut curl = Command::new("curl")
        .env_remove("HF_TOKEN")
        .args([
            "-q",
            "-fsSL",
            "--proto",
            "=https",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "--max-time",
            "300",
            "-H",
            "@-",
            "-o",
        ])
        .arg(file.path())
        .arg(format!(
            "https://huggingface.co/neuphonic/neutts-mini-1/resolve/{REV}/{name}"
        ))
        .stdin(Stdio::piped())
        .spawn()?;
    writeln!(curl.stdin.take().unwrap(), "Authorization: Bearer {token}")?;
    ensure!(
        curl.wait()?.success(),
        "download failed: {name}; check network and gated model access"
    );
    Ok(file)
}

pub fn prepare(dir: &Path, japanese: bool, cloning: bool, fetch: bool) -> Result<()> {
    let path = dir.join("SHA256SUMS");
    let sums = match manifest(&path) {
        Ok(sums) => sums,
        Err(_) if fetch => {
            let temp = download(dir, "SHA256SUMS")?;
            let sums = manifest(temp.path())?;
            temp.persist(&path)?;
            sums
        }
        Err(err) => return Err(err).context("check models/SHA256SUMS or run fetch"),
    };
    for name in [BACKBONE, DECODER]
        .into_iter()
        .chain(cloning.then_some(ENCODER))
        .chain(DICT.into_iter().filter(|_| japanese))
    {
        let hash = sums
            .lines()
            .find_map(|line| {
                let (hash, file) = line.split_once(char::is_whitespace)?;
                (file.trim().trim_start_matches('*').trim_start_matches("./") == name)
                    .then_some(hash)
            })
            .with_context(|| format!("missing checksum: {name}"))?;
        let path = dir.join(name);
        if let Err(err) = verify(&path, hash) {
            if !fetch {
                return Err(err).context(name);
            }
            let temp = download(dir, name)?;
            verify(temp.path(), hash).context(name)?;
            temp.persist(path)?;
        }
    }
    eprintln!("Verified NeuTTS Mini 1 ({REV})");
    Ok(())
}
