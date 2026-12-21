use std::fs;
use std::io::{IsTerminal, Read};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::catalog::{self, Model};

pub fn home() -> PathBuf {
    if let Some(p) = std::env::var_os("VOX_HOME") {
        return PathBuf::from(p);
    }
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("vox")
}

pub fn models_dir() -> PathBuf {
    home().join("models")
}

pub fn model_path(m: &Model) -> PathBuf {
    models_dir().join(m.archive)
}

pub fn is_installed(m: &Model) -> bool {
    model_path(m).join(".complete").exists()
}

pub fn socket_path() -> PathBuf {
    home().join("vox.sock")
}

#[derive(Serialize, Deserialize, Debug, Clone)]
#[serde(default)]
pub struct Config {
    pub model: String,
    pub voice: Option<String>,
    pub speed: f32,
    pub threads: i32,
    /// Global key that speaks the selected text; empty turns it off.
    pub hotkey_speak: String,
    /// Global key that stops speech; empty turns it off.
    pub hotkey_stop: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            model: "kokoro".into(),
            voice: None,
            speed: 1.0,
            // 8 threads measured fastest on an M4 Pro (10 performance cores).
            threads: 8,
            hotkey_speak: "ctrl+alt+s".into(),
            hotkey_stop: "ctrl+alt+x".into(),
        }
    }
}

impl Config {
    fn path() -> PathBuf {
        home().join("config.json")
    }

    pub fn load() -> Result<Self> {
        match fs::read_to_string(Self::path()) {
            Ok(s) => serde_json::from_str(&s).context("config.json is not valid"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("cannot read config.json"),
        }
    }

    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(home())?;
        let tmp = Self::path().with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        fs::rename(tmp, Self::path())?;
        Ok(())
    }

    pub fn check_speed(s: f32) -> Result<f32> {
        if !(0.25..=4.0).contains(&s) {
            bail!("speed must be between 0.25 and 4.0");
        }
        Ok(s)
    }

    pub fn model(&self) -> Result<&'static Model> {
        catalog::find(&self.model)
            .with_context(|| format!("unknown model '{}' in config; run `vox models`", self.model))
    }
}

/// Download and unpack a model archive into the models directory.
pub fn install(m: &Model) -> Result<PathBuf> {
    let dest = model_path(m);
    if is_installed(m) {
        return Ok(dest);
    }
    let root = models_dir();
    fs::create_dir_all(&root)?;
    let staging = root.join(format!(".{}.partial", m.archive));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir_all(&staging)?;

    if m.family == crate::catalog::Family::Phonon {
        eprintln!("downloading {} (~{} MB) from Hugging Face", m.id, m.size_mb);
        crate::phonon::download(&staging.join(m.archive))?;
        return finish_install(m, &staging, &dest);
    }
    eprintln!("downloading {} (~{} MB) from {}", m.id, m.size_mb, m.url());
    let resp = ureq::get(&m.url())
        .call()
        .with_context(|| format!("download failed: {}", m.url()))?;
    let total = resp.body().content_length();
    let reader = Progress {
        inner: resp.into_body().into_reader(),
        read: 0,
        total,
        last_pct: u64::MAX,
    };
    tar::Archive::new(bzip2::read::BzDecoder::new(reader))
        .unpack(&staging)
        .context("cannot unpack the model archive")?;
    eprintln!();
    finish_install(m, &staging, &dest)
}

fn finish_install(m: &Model, staging: &std::path::Path, dest: &std::path::Path) -> Result<PathBuf> {
    let unpacked = staging.join(m.archive);
    if !unpacked.is_dir() {
        bail!("archive did not contain the folder {}", m.archive);
    }
    if dest.exists() {
        fs::remove_dir_all(dest)?;
    }
    fs::rename(&unpacked, dest)?;
    fs::remove_dir_all(staging)?;
    fs::write(dest.join(".complete"), "")?;
    Ok(dest.to_path_buf())
}

pub fn remove(m: &Model) -> Result<()> {
    let p = model_path(m);
    if !p.exists() {
        bail!("{} is not installed", m.id);
    }
    fs::remove_dir_all(p)?;
    Ok(())
}

struct Progress<R> {
    inner: R,
    read: u64,
    total: Option<u64>,
    last_pct: u64,
}

impl<R: Read> Read for Progress<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read += n as u64;
        if let Some(t) = self
            .total
            .filter(|t| *t > 0 && std::io::stderr().is_terminal())
        {
            let pct = self.read * 100 / t;
            if pct != self.last_pct {
                self.last_pct = pct;
                eprint!(
                    "\r  {pct:3}%  {:.0} / {:.0} MB",
                    self.read as f64 / 1e6,
                    t as f64 / 1e6
                );
            }
        }
        Ok(n)
    }
}
