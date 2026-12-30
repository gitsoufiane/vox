use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::audio::Output;
use crate::catalog;
use crate::engine::{Engine, Request};
use crate::store::{self, Config};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Msg {
    Say {
        text: String,
        voice: Option<String>,
        speed: Option<f32>,
        model: Option<String>,
        /// Reply only after the audio has finished playing.
        #[serde(default)]
        wait: bool,
    },
    Stop,
    Status,
    Shutdown,
    Ui,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Reply {
    pub ok: bool,
    pub msg: String,
}

struct Job {
    text: String,
    voice: Option<String>,
    speed: Option<f32>,
    model: Option<String>,
    epoch: u64,
    /// First message: the first audio chunk (or the final result). Second: the final result.
    done: Sender<Result<(), String>>,
}

pub fn serve() -> Result<()> {
    let cfg = Config::load()?;
    let sock = store::socket_path();
    std::fs::create_dir_all(store::home())?;
    if UnixStream::connect(&sock).is_ok() {
        // Exit 0 so launchd (KeepAlive on failure only) does not restart us in a loop.
        eprintln!("vox daemon: already running at {}", sock.display());
        return Ok(());
    }
    // Load before binding, so a failed load never leaves a socket nobody answers.
    let engine = match Engine::load(cfg.model()?, cfg.threads) {
        Ok(e) => e,
        Err(e) => {
            // Exit 0: retrying every 10 s cannot install the model. `vox use` fixes it.
            eprintln!("vox daemon: {e:#}; not starting");
            return Ok(());
        }
    };
    let _ = std::fs::remove_file(&sock);
    let listener =
        UnixListener::bind(&sock).with_context(|| format!("cannot bind {}", sock.display()))?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    eprintln!(
        "vox daemon: {} loaded, listening on {}",
        engine.model.id,
        sock.display()
    );

    let (tx, rx) = mpsc::channel::<Job>();
    let shared = Arc::new(Shared {
        cancel: Arc::new(AtomicU64::new(0)),
        speaker: Output::default(),
        current: Mutex::new(engine.model.id.to_string()),
        tx,
        hotkeys: Mutex::new(String::new()),
        working: AtomicU64::new(0),
        open_ui: AtomicBool::new(false),
        last_error: Mutex::new(None),
    });

    {
        let shared = shared.clone();
        // Only launchd starts us again, so only its daemon may exit to pick up an upgrade.
        let exe = std::env::var("XPC_SERVICE_NAME")
            .is_ok_and(|n| n == crate::LAUNCHD_LABEL)
            .then(std::env::current_exe)
            .and_then(Result::ok);
        let started = exe.as_deref().and_then(identity);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                shared.speaker.release_if_idle();
                let now = exe.as_deref().and_then(identity);
                if replaced(started.as_ref(), now.as_ref()) && !shared.is_talking() {
                    eprintln!("vox daemon: vox was upgraded; restarting");
                    // A failed exit status makes launchd start the new binary.
                    std::process::exit(1);
                }
            }
        });
    }

    {
        let shared = shared.clone();
        let cfg = cfg.clone();
        std::thread::spawn(move || worker(Some(engine), cfg, rx, &shared));
    }

    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(conn) = conn else { continue };
                let shared = shared.clone();
                std::thread::spawn(move || {
                    if let Err(e) = handle(conn, &shared) {
                        eprintln!("vox daemon: {e:#}");
                    }
                });
            }
        });
    }

    // Carbon hotkeys fire only on the main thread while its app event loop runs.
    crate::hotkeys::run_main_loop(&cfg, shared)
}

/// Start an in-process speech worker for standalone `vox ui` when no daemon is running.
pub fn start_local(cfg: Config) -> Arc<Shared> {
    let (tx, rx) = mpsc::channel::<Job>();
    let shared = Arc::new(Shared {
        cancel: Arc::new(AtomicU64::new(0)),
        speaker: Output::default(),
        current: Mutex::new(String::new()),
        tx,
        hotkeys: Mutex::new(String::new()),
        working: AtomicU64::new(0),
        open_ui: AtomicBool::new(false),
        last_error: Mutex::new(None),
    });
    {
        let shared = shared.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(1));
                shared.speaker.release_if_idle();
            }
        });
    }
    {
        let shared = shared.clone();
        std::thread::spawn(move || worker(None, cfg, rx, &shared));
    }
    shared
}

pub struct Shared {
    cancel: Arc<AtomicU64>,
    speaker: Output,
    current: Mutex<String>,
    tx: Sender<Job>,
    pub hotkeys: Mutex<String>,
    /// Epoch of the job the worker is on; 0 when it has none.
    working: AtomicU64,
    open_ui: AtomicBool,
    last_error: Mutex<Option<String>>,
}

impl Shared {
    pub fn stop(&self) {
        self.cancel.fetch_add(1, Ordering::SeqCst);
        self.speaker.stop();
    }

    /// Audio is playing, or a request that was not stopped is still being generated.
    pub fn is_talking(&self) -> bool {
        talking(
            self.speaker.is_idle(),
            self.working.load(Ordering::SeqCst),
            self.cancel.load(Ordering::SeqCst),
        )
    }

    /// Stop speaking and end the daemon.
    pub fn quit(&self) -> ! {
        self.stop();
        let _ = std::fs::remove_file(store::socket_path());
        std::process::exit(0);
    }

    /// Queue text and return the receiver that reports the first chunk and the end.
    fn start(
        &self,
        text: String,
        voice: Option<String>,
        speed: Option<f32>,
        model: Option<String>,
    ) -> Result<(u64, mpsc::Receiver<Result<(), String>>)> {
        let epoch = self.cancel.fetch_add(1, Ordering::SeqCst) + 1;
        self.speaker.stop();
        let (done, drx) = mpsc::channel();
        self.tx
            .send(Job {
                text,
                voice,
                speed,
                model,
                epoch,
                done,
            })
            .context("the speech worker stopped")?;
        Ok((epoch, drx))
    }

    /// Speak with the default model and voice; errors are logged by the worker.
    pub fn say(&self, text: String) -> Result<()> {
        self.say_with(text, None, None, None)
    }

    /// Speak with explicit overrides (used by the setup UI to demo a voice).
    pub fn say_with(
        &self,
        text: String,
        voice: Option<String>,
        speed: Option<f32>,
        model: Option<String>,
    ) -> Result<()> {
        if let Ok(mut e) = self.last_error.lock() {
            *e = None;
        }
        self.start(text, voice, speed, model).map(|_| ())
    }

    pub fn request_ui(&self) {
        self.open_ui.store(true, Ordering::SeqCst);
    }

    pub fn take_ui_request(&self) -> bool {
        self.open_ui.swap(false, Ordering::SeqCst)
    }

    pub fn take_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|mut e| e.take())
    }
}

/// The file behind `exe`, which `brew upgrade` repoints to another one.
fn identity(exe: &Path) -> Option<(PathBuf, u64)> {
    let path = std::fs::canonicalize(exe).ok()?;
    let inode = std::fs::metadata(&path).ok()?.ino();
    Some((path, inode))
}

/// A missing file is not an upgrade: it can be half-way through one.
fn replaced(started: Option<&(PathBuf, u64)>, now: Option<&(PathBuf, u64)>) -> bool {
    matches!((started, now), (Some(a), Some(b)) if a != b)
}

fn talking(speaker_idle: bool, working: u64, current: u64) -> bool {
    !speaker_idle || (working != 0 && working == current)
}

fn handle(conn: UnixStream, shared: &Shared) -> Result<()> {
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    let reply = match serde_json::from_str::<Msg>(&line) {
        Err(e) => Reply {
            ok: false,
            msg: format!("bad request: {e}"),
        },
        Ok(Msg::Stop) => {
            shared.stop();
            Reply {
                ok: true,
                msg: "stopped".into(),
            }
        }
        Ok(Msg::Status) => Reply {
            ok: true,
            msg: format!(
                "model={} speaking={} hotkeys={}",
                shared.current.lock().map(|c| c.clone()).unwrap_or_default(),
                !shared.speaker.is_idle(),
                shared.hotkeys.lock().map(|h| h.clone()).unwrap_or_default(),
            ),
        },
        Ok(Msg::Shutdown) => {
            shared.stop();
            write_reply(
                &conn,
                &Reply {
                    ok: true,
                    msg: "bye".into(),
                },
            )?;
            shared.quit();
        }
        Ok(Msg::Ui) => {
            shared.request_ui();
            Reply {
                ok: true,
                msg: "opening".into(),
            }
        }
        Ok(Msg::Say {
            text,
            voice,
            speed,
            model,
            wait,
        }) => {
            let (epoch, drx) = shared.start(text, voice, speed, model)?;
            match drx.recv() {
                Ok(Err(e)) => Reply { ok: false, msg: e },
                _ if wait => {
                    if let Ok(Err(e)) = drx.recv() {
                        return write_reply(&conn, &Reply { ok: false, msg: e });
                    }
                    let current = || shared.cancel.load(Ordering::SeqCst) == epoch;
                    // shortcut: rodio has no "drained" callback, so poll; 30 ms adds at most
                    // that much to the reply after speech ends.
                    while !shared.speaker.is_idle() && current() {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    let lost = current() && shared.speaker.was_lost();
                    Reply {
                        ok: !lost,
                        msg: match (lost, current()) {
                            (true, _) => "the audio device was lost",
                            (false, true) => "done",
                            (false, false) => "interrupted",
                        }
                        .into(),
                    }
                }
                _ => Reply {
                    ok: true,
                    msg: "speaking".into(),
                },
            }
        }
    };
    write_reply(&conn, &reply)
}

fn write_reply(mut conn: &UnixStream, r: &Reply) -> Result<()> {
    conn.write_all((serde_json::to_string(r)? + "\n").as_bytes())?;
    Ok(())
}

fn worker(mut engine: Option<Engine>, cfg: Config, rx: mpsc::Receiver<Job>, shared: &Shared) {
    for job in rx {
        let cfg = match Config::load() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("vox daemon: {e:#}; using the config from start-up");
                cfg.clone()
            }
        };
        shared.working.store(job.epoch, Ordering::SeqCst);
        let result = run_job(&mut engine, &cfg, &job, shared);
        shared.working.store(0, Ordering::SeqCst);
        match &result {
            Ok(()) => {
                if let Ok(mut last) = shared.last_error.lock() {
                    *last = None;
                }
            }
            Err(e) => {
                let msg = format!("{e:#}");
                eprintln!("vox daemon: {msg}");
                if let Ok(mut last) = shared.last_error.lock() {
                    *last = Some(msg);
                }
            }
        }
        // The client may have gone away; nothing to report to then.
        let _ = job.done.send(result.map_err(|e| format!("{e:#}")));
    }
}

fn run_job(engine: &mut Option<Engine>, cfg: &Config, job: &Job, shared: &Shared) -> Result<()> {
    let cancel = &shared.cancel;
    if cancel.load(Ordering::SeqCst) != job.epoch {
        return Ok(());
    }
    let wanted = job.model.as_deref().unwrap_or(&cfg.model);
    let engine = match engine {
        Some(e) if e.model.id == wanted => e,
        slot => {
            let m = catalog::find(wanted).with_context(|| format!("unknown model '{wanted}'"))?;
            let loaded = Engine::load(m, cfg.threads)?;
            if let Ok(mut c) = shared.current.lock() {
                *c = m.id.to_string();
            }
            slot.insert(loaded)
        }
    };
    let voice = job.voice.as_deref().or(if wanted == cfg.model {
        cfg.voice.as_deref()
    } else {
        None
    });
    let speed = Config::check_speed(job.speed.unwrap_or(cfg.speed))?;
    let sr = engine.sample_rate();
    let mut first = true;
    let mut device_error = None;
    engine.synth(
        &Request {
            text: &job.text,
            voice,
            speed,
        },
        cancel,
        job.epoch,
        |samples| {
            if let Err(e) = shared.speaker.push(samples, sr) {
                device_error = Some(e);
                // Nothing can play it, so stop generating.
                let _ = cancel.compare_exchange(
                    job.epoch,
                    job.epoch + 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                return;
            }
            // A stop between synth's cancel check and this push would leave old audio queued.
            if cancel.load(Ordering::SeqCst) != job.epoch {
                shared.speaker.stop();
                return;
            }
            if first {
                first = false;
                let _ = job.done.send(Ok(()));
            }
        },
    )?;
    device_error.map_or(Ok(()), Err)
}

/// Send one request to a running daemon. Returns None when no daemon answers.
pub fn send(msg: &Msg) -> Result<Option<Reply>> {
    let Ok(mut conn) = UnixStream::connect(store::socket_path()) else {
        return Ok(None);
    };
    conn.write_all((serde_json::to_string(msg)? + "\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(&conn).read_line(&mut line)?;
    Ok(Some(
        serde_json::from_str(&line).context("bad reply from daemon")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    // An old daemon keeps running after `brew upgrade` until it restarts, so the wire
    // format must stay readable in both directions.
    #[test]
    fn talking_while_playing_or_generating_a_live_request() {
        assert!(!talking(true, 0, 0), "nothing has happened yet");
        assert!(talking(false, 0, 3), "audio is still playing");
        assert!(talking(true, 3, 3), "generating before the first audio");
        assert!(
            !talking(true, 3, 4),
            "stopped, even if the engine is still busy"
        );
    }

    #[test]
    fn only_another_existing_binary_counts_as_an_upgrade() {
        let old = (PathBuf::from("/Cellar/vox/1/bin/vox"), 1);
        let new = (PathBuf::from("/Cellar/vox/2/bin/vox"), 2);
        assert!(replaced(Some(&old), Some(&new)));
        assert!(!replaced(Some(&old), Some(&old.clone())));
        assert!(!replaced(Some(&old), None));
        assert!(!replaced(None, Some(&new)));
    }

    #[test]
    fn wire_format_is_stable() {
        let say = Msg::Say {
            text: "hi".into(),
            voice: None,
            speed: Some(1.5),
            model: None,
            wait: true,
        };
        assert_eq!(
            serde_json::to_string(&say).unwrap(),
            r#"{"cmd":"say","text":"hi","voice":null,"speed":1.5,"model":null,"wait":true}"#
        );
        assert_eq!(
            serde_json::from_str::<Msg>(r#"{"cmd":"say","text":"hi"}"#).unwrap(),
            Msg::Say {
                text: "hi".into(),
                voice: None,
                speed: None,
                model: None,
                wait: false
            }
        );
        assert_eq!(
            serde_json::from_str::<Msg>(r#"{"cmd":"stop"}"#).unwrap(),
            Msg::Stop
        );
        assert_eq!(serde_json::to_string(&Msg::Ui).unwrap(), r#"{"cmd":"ui"}"#);
        assert_eq!(
            serde_json::from_str::<Msg>(r#"{"cmd":"ui"}"#).unwrap(),
            Msg::Ui
        );
    }
}
