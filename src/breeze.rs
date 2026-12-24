//! Breeze TTS 2 through `mlx-audio`, in a Python worker that `uv` runs (Apple Silicon only).

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

// Pinned commit so an install is reproducible. Research and non-commercial use only.
const MODEL_URL: &str = "https://huggingface.co/mlx-community/Breeze-TTS-2-mlx/resolve/3c8829fb7fd335818f085cd2ef49b4100c0e46c8";
/// (file, sha256) at the pinned commit.
const MODEL_FILES: &[(&str, &str)] = &[
    (
        "LICENSE",
        "2a143ae167cb0253d95bafa694e415570dcce336d712230d205c538523bbd855",
    ),
    (
        "NOTICE",
        "70bc248b98e5bb527f160c86be56d60ef8c63776c43051273643db036ebee40d",
    ),
    (
        "audio_tokenizer/config.json",
        "ee65bb901c876664ab8707c487157aa1a6ee57c65969b28fb5ec9dc211e68167",
    ),
    (
        "audio_tokenizer/configuration.json",
        "6bc26d64eb5024b4d1dab5a52371958b429256d6c9d59787f1f5294a54e0cebd",
    ),
    (
        "audio_tokenizer/model.safetensors",
        "836b7b357f5ea43e889936a3709af68dfe3751881acefe4ecf0dbd30ba571258",
    ),
    (
        "audio_tokenizer/preprocessor_config.json",
        "fcb3805e597e786d4067706e602f6688524640f8d3396790e2e09b5942fcbdfb",
    ),
    (
        "config.json",
        "11f40bae4cb68c87638d3998c78926f7b5143c4ca7aa782e50c02209dbb072c0",
    ),
    (
        "generation_config.json",
        "2ef3f2c0ab8d9ad241059138a795433c5410fd9954efb9625674ecd2a9529434",
    ),
    (
        "model-00001-of-00002.safetensors",
        "06c0acb9057e13659aa297a889001dcf86f181d1355ef84c1134ba8b72313572",
    ),
    (
        "model-00002-of-00002.safetensors",
        "83e7d3a903b70a0be2a1f3dc1b37c4605678536efe9e1a45b86fd70599f5bf77",
    ),
    (
        "model.safetensors.index.json",
        "b2b8ad998777f80440a51b8504d22c44575623e8bae3a76a925bccc59725ad02",
    ),
    (
        "special_tokens_map.json",
        "194f265bb588d142a16f27d9576104eb3dab3d7ba9961541d2d6e3d5e77e6470",
    ),
    (
        "tokenizer.json",
        "d3ec9ac3eb2392389b9f5112e85d8b43316494addb587ba7b7a9d61eac23af96",
    ),
    (
        "tokenizer_config.json",
        "2c084fd6725c2284e8aa6da095a8d036d48fe79665595bfcd50371821b620e44",
    ),
];

const MLX_AUDIO: &str = "mlx-audio==0.6.13";
const WORKER: &str = include_str!("breeze_worker.py");
pub const SAMPLE_RATE: u32 = 24_000;

const ERROR: u32 = u32::MAX;
const READY: u32 = u32::MAX - 1;
/// Largest frame the worker can send (10 minutes of audio); more means a broken stream.
const MAX_SAMPLES: u32 = SAMPLE_RATE * 600;

pub const VOICE_NAMES: &[&str] = &["woman", "man"];
/// Voice design prompts, in `VOICE_NAMES` order.
const INSTRUCTIONS: [&str; 2] = [
    "A warm young woman with a clear, calm voice and a natural pace.",
    "A warm middle-aged man with a deep, clear, calm voice and a natural pace.",
];
const REF_TEXT: &str =
    "Hello there. This is the voice I will use to read your text aloud, clearly and calmly.";

/// `uv` on PATH, or where Homebrew and the uv installer put it: launchd has a short PATH.
fn uv() -> PathBuf {
    let home = dirs::home_dir().unwrap_or_default();
    [
        PathBuf::from("/opt/homebrew/bin/uv"),
        PathBuf::from("/usr/local/bin/uv"),
        home.join(".local/bin/uv"),
    ]
    .into_iter()
    .find(|p| p.exists())
    .unwrap_or_else(|| "uv".into())
}

fn python(offline: bool) -> Command {
    let mut c = Command::new(uv());
    c.args(["tool", "run", "--python", "3.12", "--from", MLX_AUDIO]);
    if offline {
        c.arg("--offline");
    }
    // -I: never import modules from the current directory.
    c.args(["python", "-I", "-c"]);
    c
}

/// Fetch the Python packages and the model into `dir`, checking each file's SHA-256.
pub fn download(dir: &Path) -> Result<()> {
    eprintln!("preparing {MLX_AUDIO} with uv");
    let status = python(false)
        .arg("import mlx_audio")
        .status()
        .context("cannot run uv; install it with `brew install uv`")?;
    if !status.success() {
        bail!("uv could not install {MLX_AUDIO}");
    }
    std::fs::create_dir_all(dir.join("audio_tokenizer"))?;
    for (i, (file, sha)) in MODEL_FILES.iter().enumerate() {
        eprintln!("\r  file {}/{}: {file}", i + 1, MODEL_FILES.len());
        crate::store::download_checked(&format!("{MODEL_URL}/{file}"), &dir.join(file), sha)?;
    }
    eprintln!();
    Ok(())
}

struct Worker {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    pid: i32,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Already gone is fine.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, PartialEq)]
enum Frame {
    Audio(Vec<f32>),
    Done,
    Ready(i32),
    Failed(String),
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)
        .context("the Breeze worker stopped; see its messages above")?;
    Ok(u32::from_le_bytes(b))
}

fn read_frame(r: &mut impl BufRead) -> Result<Frame> {
    Ok(match read_u32(r)? {
        0 => Frame::Done,
        READY => Frame::Ready(read_u32(r)? as i32),
        ERROR => {
            let mut msg = vec![0; read_u32(r)?.min(1024) as usize];
            r.read_exact(&mut msg)?;
            Frame::Failed(String::from_utf8_lossy(&msg).into_owned())
        }
        n if n <= MAX_SAMPLES => {
            let mut bytes = vec![0; n as usize * 4];
            r.read_exact(&mut bytes)?;
            let samples = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| f32::from_le_bytes(*c));
            Frame::Audio(samples.collect())
        }
        n => bail!("bad frame of {n} samples from the Breeze worker"),
    })
}

fn spawn(dir: &Path) -> Result<Worker> {
    let mut child = python(true)
        .arg(WORKER)
        .arg(dir)
        .env("HF_HUB_OFFLINE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .context("cannot run uv; install it with `brew install uv`")?;
    let stdin = child.stdin.take().context("no worker stdin")?;
    let stdout = BufReader::new(child.stdout.take().context("no worker stdout")?);
    let mut w = Worker {
        child,
        stdin,
        stdout,
        pid: 0,
    };
    match read_frame(&mut w.stdout)? {
        Frame::Ready(pid) if pid > 0 => w.pid = pid,
        f => bail!("unexpected first frame from the Breeze worker: {f:?}"),
    }
    Ok(w)
}

pub struct Breeze {
    dir: PathBuf,
    /// None after a broken stream; the next request starts a new worker.
    worker: Option<Worker>,
}

impl Breeze {
    pub fn load(dir: &Path) -> Result<Self> {
        Ok(Self {
            dir: dir.to_path_buf(),
            worker: Some(spawn(dir)?),
        })
    }

    /// `voice` is an index into `VOICE_NAMES`.
    pub fn synth(
        &mut self,
        text: &str,
        voice: usize,
        cancel: &Arc<AtomicU64>,
        epoch: u64,
        sink: &mut impl FnMut(Vec<f32>),
    ) -> Result<()> {
        let mut w = match self.worker.take() {
            Some(w) => w,
            None => spawn(&self.dir)?,
        };
        let req = serde_json::json!({
            "voice": VOICE_NAMES[voice],
            "instruct": INSTRUCTIONS[voice],
            "ref_text": REF_TEXT,
            "text": text,
        });
        writeln!(w.stdin, "{req}").context("the Breeze worker stopped")?;
        let mut signalled = false;
        loop {
            let frame = read_frame(&mut w.stdout)?;
            let stop = cancel.load(Ordering::SeqCst) != epoch;
            if stop && !signalled {
                // SAFETY: kill only sends a signal; the pid is our own live worker.
                unsafe { libc::kill(w.pid, libc::SIGUSR1) };
                signalled = true;
            }
            match frame {
                Frame::Audio(pcm) if !stop => sink(pcm),
                Frame::Audio(_) => {}
                Frame::Done => break,
                Frame::Failed(e) => {
                    self.worker = Some(w);
                    bail!("breeze could not speak a sentence: {e}");
                }
                Frame::Ready(_) => bail!("the Breeze worker restarted unexpectedly"),
            }
        }
        self.worker = Some(w);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_decoded_and_bad_ones_rejected() {
        let mut bytes = Vec::new();
        bytes.extend(READY.to_le_bytes());
        bytes.extend(42u32.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(0.5f32.to_le_bytes());
        bytes.extend(ERROR.to_le_bytes());
        bytes.extend(3u32.to_le_bytes());
        bytes.extend(b"Bad");
        bytes.extend(0u32.to_le_bytes());
        bytes.extend((MAX_SAMPLES + 1).to_le_bytes());
        let mut r = &bytes[..];
        assert_eq!(read_frame(&mut r).unwrap(), Frame::Ready(42));
        assert_eq!(read_frame(&mut r).unwrap(), Frame::Audio(vec![0.5]));
        assert_eq!(read_frame(&mut r).unwrap(), Frame::Failed("Bad".into()));
        assert_eq!(read_frame(&mut r).unwrap(), Frame::Done);
        assert!(read_frame(&mut r).is_err());
        assert!(read_frame(&mut r).is_err(), "end of stream is an error");
    }

    #[test]
    fn every_voice_has_an_instruction_and_files_are_pinned() {
        assert_eq!(VOICE_NAMES.len(), INSTRUCTIONS.len());
        assert!(!MODEL_FILES.is_empty());
        for (_, sha) in MODEL_FILES {
            assert_eq!(sha.len(), 64);
        }
    }
}
