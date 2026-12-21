use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::audio::Speaker;
use crate::catalog;
use crate::engine::{Engine, Request};
use crate::store::{self, Config};

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Msg {
    Say {
        text: String,
        voice: Option<String>,
        speed: Option<f32>,
        model: Option<String>,
        /// Reply only after the audio has finished playing.
        wait: bool,
    },
    Stop,
    Status,
    Shutdown,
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
    done: Option<Sender<Result<(), String>>>,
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
    let _ = std::fs::remove_file(&sock);
    let listener =
        UnixListener::bind(&sock).with_context(|| format!("cannot bind {}", sock.display()))?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;

    let engine = Engine::load(cfg.model()?, cfg.threads)?;
    eprintln!(
        "vox daemon: {} loaded, listening on {}",
        engine.model.id,
        sock.display()
    );

    let shared = Arc::new(Shared {
        cancel: Arc::new(AtomicU64::new(0)),
        speaker: Arc::new(Speaker::open()?),
        current: Arc::new(Mutex::new(engine.model.id.to_string())),
        tx: Mutex::new(None),
        hotkeys: Mutex::new(String::new()),
    });
    let (tx, rx) = mpsc::channel::<Job>();
    *shared
        .tx
        .lock()
        .map_err(|_| anyhow::anyhow!("lock poisoned"))? = Some(tx);

    {
        let cancel = shared.cancel.clone();
        let speaker = shared.speaker.clone();
        let current = shared.current.clone();
        let cfg = cfg.clone();
        std::thread::spawn(move || worker(engine, cfg, rx, cancel, speaker, current));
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

    // Carbon hotkeys fire only on the main thread while its run loop runs.
    crate::hotkeys::run_main_loop(&cfg, shared)
}

pub struct Shared {
    cancel: Arc<AtomicU64>,
    speaker: Arc<Speaker>,
    current: Arc<Mutex<String>>,
    tx: Mutex<Option<Sender<Job>>>,
    pub hotkeys: Mutex<String>,
}

impl Shared {
    pub fn stop(&self) {
        self.cancel.fetch_add(1, Ordering::SeqCst);
        self.speaker.stop();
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
        let (dtx, drx) = mpsc::channel();
        let tx = self
            .tx
            .lock()
            .map_err(|_| anyhow::anyhow!("lock poisoned"))?
            .clone()
            .context("worker is not running")?;
        tx.send(Job {
            text,
            voice,
            speed,
            model,
            epoch,
            done: Some(dtx),
        })?;
        Ok((epoch, drx))
    }

    /// Speak with the default model and voice; errors are logged by the worker.
    pub fn say(&self, text: String) -> Result<()> {
        self.start(text, None, None, None).map(|_| ())
    }
}

fn handle(conn: UnixStream, shared: &Shared) -> Result<()> {
    let (cancel, speaker) = (&shared.cancel, &shared.speaker);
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
                !speaker.is_idle(),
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
            let _ = std::fs::remove_file(store::socket_path());
            std::process::exit(0);
        }
        Ok(Msg::Say {
            text,
            voice,
            speed,
            model,
            wait,
        }) => {
            let (epoch, drx) = shared.start(text, voice, speed, model)?;
            // The first message arrives with the first audio chunk, or as the final result
            // when the job fails, is cancelled, or has nothing to say.
            match drx.recv() {
                Ok(Err(e)) => Reply { ok: false, msg: e },
                _ if wait => {
                    // The worker sends a second message when synthesis ends; it can be an error.
                    if let Ok(Err(e)) = drx.recv() {
                        return write_reply(&conn, &Reply { ok: false, msg: e });
                    }
                    while !speaker.is_idle() && cancel.load(Ordering::SeqCst) == epoch {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    let msg = if cancel.load(Ordering::SeqCst) == epoch {
                        "done"
                    } else {
                        "interrupted"
                    };
                    Reply {
                        ok: true,
                        msg: msg.into(),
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

fn worker(
    mut engine: Engine,
    cfg: Config,
    rx: mpsc::Receiver<Job>,
    cancel: Arc<AtomicU64>,
    speaker: Arc<Speaker>,
    current: Arc<Mutex<String>>,
) {
    for mut job in rx {
        let done = job.done.take();
        let cfg = match Config::load() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("vox daemon: {e:#}; using the config from start-up");
                cfg.clone()
            }
        };
        let result = run_job(
            &mut engine,
            &cfg,
            &job,
            &cancel,
            &speaker,
            &current,
            done.as_ref(),
        );
        if let Err(e) = &result {
            eprintln!("vox daemon: {e:#}");
        }
        if let Some(d) = done {
            // The client may have gone away; nothing to report to then.
            let _ = d.send(result.map_err(|e| format!("{e:#}")));
        }
    }
}

fn run_job(
    engine: &mut Engine,
    cfg: &Config,
    job: &Job,
    cancel: &Arc<AtomicU64>,
    speaker: &Speaker,
    current: &Mutex<String>,
    done: Option<&Sender<Result<(), String>>>,
) -> Result<()> {
    if cancel.load(Ordering::SeqCst) != job.epoch {
        return Ok(());
    }
    let wanted = job.model.as_deref().unwrap_or(&cfg.model);
    if wanted != engine.model.id {
        let m = catalog::find(wanted).with_context(|| format!("unknown model '{wanted}'"))?;
        *engine = Engine::load(m, cfg.threads)?;
        if let Ok(mut c) = current.lock() {
            *c = m.id.to_string();
        }
    }
    let voice = job.voice.as_deref().or(if wanted == cfg.model {
        cfg.voice.as_deref()
    } else {
        None
    });
    let speed = Config::check_speed(job.speed.unwrap_or(cfg.speed))?;
    let sr = engine.sample_rate();
    let mut first = true;
    engine.synth(
        &Request {
            text: &job.text,
            voice,
            speed,
        },
        cancel,
        job.epoch,
        |samples| {
            speaker.push(samples, sr);
            // A stop between synth's cancel check and this push would leave old audio queued.
            if cancel.load(Ordering::SeqCst) != job.epoch {
                speaker.stop();
                return;
            }
            if first {
                first = false;
                if let Some(d) = done {
                    let _ = d.send(Ok(()));
                }
            }
        },
    )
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
