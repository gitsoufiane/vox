use std::fs;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
            model: "phonon".into(),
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
            Ok(s) => serde_json::from_str::<Self>(&s)
                .map(Self::without_removed_model)
                .context("config.json is not valid"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).context("cannot read config.json"),
        }
    }

    /// vox 0.5 and older offered more models; a default that is gone becomes the standard one.
    fn without_removed_model(mut self) -> Self {
        const REMOVED: &[&str] = &[
            "kokoro-int8",
            "kitten-nano",
            "kitten-mini",
            "piper-lessac",
            "piper-ryan",
            "breeze",
        ];
        if REMOVED.contains(&self.model.as_str()) {
            self.model = Self::default().model;
            self.voice = None;
        }
        self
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
        return finish_install(m.archive, &staging, &dest);
    }
    eprintln!("downloading {} (~{} MB) from {}", m.id, m.size_mb, m.url());
    // Check the archive before unpacking it: the release assets can be replaced upstream.
    let archive = staging.join("archive.tar.bz2");
    download_checked(&m.url(), &archive, m.sha256)?;
    eprintln!();
    tar::Archive::new(bzip2::read::BzDecoder::new(fs::File::open(&archive)?))
        .unpack(&staging)
        .context("cannot unpack the model archive")?;
    fs::remove_file(&archive)?;
    finish_install(m.archive, &staging, &dest)
}

/// Download `url` to `path` and check its SHA-256; a mismatch deletes the file.
pub fn download_checked(url: &str, path: &Path, sha256: &str) -> Result<()> {
    let resp = ureq::get(url)
        .call()
        .with_context(|| format!("download failed: {url}"))?;
    let total = resp.body().content_length();
    let mut reader = Progress {
        inner: resp.into_body().into_reader(),
        read: 0,
        total,
        last_pct: u64::MAX,
    };
    let mut out = fs::File::create(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = reader
            .read(&mut buf)
            .with_context(|| format!("download interrupted: {url}"))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    out.sync_all()?;
    check_sha256(&hash.finalize(), sha256)
        .inspect_err(|_| {
            let _ = fs::remove_file(path);
        })
        .with_context(|| format!("refusing {url}"))
}

fn check_sha256(got: &[u8], want: &str) -> Result<()> {
    let got: String = got.iter().map(|b| format!("{b:02x}")).collect();
    if want.is_empty() || !got.eq_ignore_ascii_case(want) {
        bail!("SHA-256 mismatch: expected {want}, got {got}");
    }
    Ok(())
}

/// Move `staging/<archive>` to `dest` and mark it complete last, so a failed install never
/// looks installed.
fn finish_install(archive: &str, staging: &Path, dest: &Path) -> Result<PathBuf> {
    let unpacked = staging.join(archive);
    if !unpacked.is_dir() {
        bail!("archive did not contain the folder {archive}");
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vox-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Serve `body` once on a free localhost port; returns the URL.
    fn serve_once(body: &'static [u8]) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = s.read(&mut req);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(body).unwrap();
        });
        url
    }

    #[test]
    fn download_checked_keeps_good_files_and_deletes_tampered_ones() {
        let root = tmp("download");
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let ok = root.join("ok");
        download_checked(&serve_once(b"abc"), &ok, good).unwrap();
        assert_eq!(fs::read(&ok).unwrap(), b"abc");

        let bad = root.join("bad");
        let err = download_checked(&serve_once(b"abd"), &bad, good).unwrap_err();
        assert!(format!("{err:#}").contains("SHA-256 mismatch"));
        assert!(!bad.exists(), "a tampered file must not stay on disk");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_removed_default_model_becomes_the_standard_one() {
        let load = |model: &str| {
            Config {
                model: model.into(),
                voice: Some("x".into()),
                ..Config::default()
            }
            .without_removed_model()
        };
        assert_eq!(
            (load("breeze").model, load("breeze").voice),
            ("phonon".into(), None)
        );
        assert_eq!(load("kokoro").voice.as_deref(), Some("x"));
        assert_eq!(load("typo").model, "typo", "a typo still gets an error");
    }

    #[test]
    fn sha256_must_match_and_never_be_empty() {
        let got = Sha256::digest(b"abc");
        let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(check_sha256(&got, hex).is_ok());
        assert!(check_sha256(&got, &hex.to_uppercase()).is_ok());
        assert!(check_sha256(&got, &hex.replace('b', "c")).is_err());
        assert!(check_sha256(&got, "").is_err());
    }

    #[test]
    fn finish_install_replaces_stale_dest_and_marks_complete_last() {
        let root = tmp("finish");
        let (staging, dest) = (root.join(".m.partial"), root.join("m"));
        fs::create_dir_all(staging.join("m")).unwrap();
        fs::write(staging.join("m/model.onnx"), "new").unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("old.onnx"), "old").unwrap();

        finish_install("m", &staging, &dest).unwrap();
        assert!(dest.join(".complete").exists());
        assert!(dest.join("model.onnx").exists());
        assert!(!dest.join("old.onnx").exists());
        assert!(!staging.exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn finish_install_without_unpacked_folder_keeps_dest() {
        let root = tmp("missing");
        let (staging, dest) = (root.join(".m.partial"), root.join("m"));
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("keep.onnx"), "x").unwrap();

        assert!(finish_install("m", &staging, &dest).is_err());
        assert!(dest.join("keep.onnx").exists());
        assert!(!dest.join(".complete").exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
