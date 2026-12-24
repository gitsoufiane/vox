mod audio;
mod breeze;
mod catalog;
mod daemon;
mod engine;
mod hotkeys;
mod mac;
mod pacing;
mod phonon;
mod pick;
mod store;
mod text;

use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

use catalog::MODELS;
use daemon::Msg;
use engine::{Engine, Request};
use store::Config;

#[derive(Parser)]
#[command(name = "vox", version, about = "Fast local text-to-speech for macOS")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Speak text. Reads arguments, then stdin, then the clipboard.
    Say {
        #[arg(allow_hyphen_values = true)]
        text: Vec<String>,
        /// Copy the current selection in the front app first (needs Accessibility access).
        #[arg(long)]
        selection: bool,
        #[arg(short, long)]
        voice: Option<String>,
        #[arg(short, long)]
        speed: Option<f32>,
        #[arg(short, long)]
        model: Option<String>,
        /// Write a WAV file instead of playing.
        #[arg(short, long)]
        out: Option<PathBuf>,
        /// Return at once instead of waiting until speech ends (daemon only).
        #[arg(long)]
        no_wait: bool,
    },
    /// Stop the current speech.
    Stop,
    /// List models in the catalog and which are installed.
    Models {
        /// Print JSON: id, about, size_mb, installed, default, voices.
        #[arg(long)]
        json: bool,
    },
    /// Download a model.
    Install {
        /// Model id; omit to pick from a list.
        id: Option<String>,
    },
    /// Delete a downloaded model.
    Remove {
        /// Model id; omit to pick from a list.
        id: Option<String>,
    },
    /// Set the default model, and optionally the voice and speed.
    /// With no id, pick the model and voice from a list.
    Use {
        /// Model id; omit to pick from a list.
        id: Option<String>,
        #[arg(short, long)]
        voice: Option<String>,
        #[arg(short, long)]
        speed: Option<f32>,
    },
    /// List the voices of a model.
    Voices { id: Option<String> },
    /// Speak one sentence with a model and print timing.
    Try {
        /// Model id; omit to pick from a list.
        id: Option<String>,
        #[arg(short, long)]
        voice: Option<String>,
        text: Vec<String>,
    },
    /// Show config, daemon state and paths.
    Status,
    /// Show or set the global hotkeys (handled by the daemon).
    Hotkeys {
        /// Key that speaks the selected text, e.g. ctrl+alt+s; "" turns it off.
        #[arg(long)]
        speak: Option<String>,
        /// Key that stops speech, e.g. ctrl+alt+x; "" turns it off.
        #[arg(long)]
        stop: Option<String>,
    },
    /// Install the vox skill for the Pi coding agent.
    Skill {
        #[command(subcommand)]
        action: SkillCmd,
    },
    /// Run the background daemon that keeps the model loaded.
    Daemon {
        #[command(subcommand)]
        action: Option<DaemonCmd>,
    },
}

#[derive(Subcommand)]
enum SkillCmd {
    /// Write SKILL.md to $PI_CODING_AGENT_DIR/skills/vox (default ~/.pi/agent).
    Install,
    /// Print the skill text.
    Show,
}

/// Text may start with a dash ("- item", "-5"), but a mistyped flag must not be read aloud.
/// Returns that flag; after `--` everything is text.
fn mistyped_flag<'a>(raw: &[String], text: &'a [String]) -> Option<&'a String> {
    if raw.iter().any(|a| a == "--") {
        return None;
    }
    text.iter().find(|w| {
        w.strip_prefix('-').is_some_and(|rest| {
            rest.starts_with(|c: char| c == '-' || c.is_alphabetic())
                && !w.contains(char::is_whitespace)
        })
    })
}

const SKILL_MD: &str = include_str!("../skills/vox/SKILL.md");

#[derive(Subcommand)]
enum DaemonCmd {
    /// Run in the foreground (used by launchd).
    Run,
    /// Install a launchd agent that starts at login.
    Install,
    /// Remove the launchd agent.
    Uninstall,
    /// Stop a running daemon.
    Stop,
}

fn main() {
    if let Err(e) = run(Cli::parse()) {
        eprintln!("vox: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Say {
            text,
            selection,
            voice,
            speed,
            model,
            out,
            no_wait,
        } => {
            if let Some(s) = speed {
                Config::check_speed(s)?;
            }
            let raw: Vec<String> = std::env::args_os()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            if let Some(flag) = mistyped_flag(&raw, &text) {
                bail!("unknown option '{flag}'; put `--` before text that starts with a dash");
            }
            let text = gather_text(text, selection)?;
            if text.trim().is_empty() {
                return Ok(());
            }
            if let Some(path) = out {
                let (mut all, mut rate) = (Vec::new(), 0);
                synth_local(&text, voice.as_deref(), speed, model.as_deref(), |s, sr| {
                    rate = sr;
                    all.extend(s)
                })?;
                if all.is_empty() {
                    bail!("there is nothing to speak in that text");
                }
                audio::write_wav(&path, &all, rate)?;
                println!("{}", path.display());
                return Ok(());
            }
            let msg = Msg::Say {
                text: text.clone(),
                voice: voice.clone(),
                speed,
                model: model.clone(),
                wait: !no_wait,
            };
            match daemon::send(&msg)? {
                Some(r) if r.ok => Ok(()),
                Some(r) => bail!("{}", r.msg),
                None => {
                    let speaker = audio::Speaker::open()?;
                    synth_local(&text, voice.as_deref(), speed, model.as_deref(), |s, sr| {
                        speaker.push(s, sr)
                    })?;
                    speaker.wait();
                    Ok(())
                }
            }
        }
        Cmd::Stop => {
            match daemon::send(&Msg::Stop)? {
                Some(_) => println!("stopped"),
                None => println!("no daemon running; nothing to stop"),
            }
            Ok(())
        }
        Cmd::Models { json: true } => {
            let cfg = Config::load()?;
            let list: Vec<_> = MODELS
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "id": m.id,
                        "about": m.about,
                        "size_mb": m.size_mb,
                        "installed": store::is_installed(m),
                        "default": m.id == cfg.model,
                        "default_voice": m.default_voice(),
                        "voices": m.voices,
                    })
                })
                .collect();
            println!("{}", serde_json::to_string(&list)?);
            Ok(())
        }
        Cmd::Models { json: false } => {
            let cfg = Config::load()?;
            println!("ID               SIZE  STATE      ABOUT");
            for m in MODELS {
                let state = m.state(&cfg.model);
                println!("{:<14} {:>4}MB  {:<10} {}", m.id, m.size_mb, state, m.about);
            }
            if !store::is_installed(cfg.model()?) {
                println!(
                    "\n* the default model is not installed: run `vox install {}`",
                    cfg.model
                );
            }
            Ok(())
        }
        Cmd::Install { id } => {
            let mut cfg = Config::load()?;
            let Some(m) = pick_or_model(id, &cfg)? else {
                return Ok(());
            };
            let p = store::install(m)?;
            println!("installed {} at {}", m.id, p.display());
            // A missing default would make every `say` and the daemon fail.
            if !store::is_installed(cfg.model()?) {
                cfg.model = m.id.to_string();
                cfg.voice = None;
                cfg.save()?;
                println!("default model is now {}", m.id);
            }
            Ok(())
        }
        Cmd::Remove { id } => {
            let m = match id {
                Some(id) => model(&id)?,
                None => {
                    let installed: Vec<_> =
                        MODELS.iter().filter(|m| store::is_installed(m)).collect();
                    if installed.is_empty() {
                        bail!("no models are installed");
                    }
                    if !pick::is_interactive() {
                        bail!("no model given; run `vox models`");
                    }
                    let labels: Vec<String> = installed
                        .iter()
                        .map(|m| format!("{:<14} {:>4} MB  {}", m.id, m.size_mb, m.about))
                        .collect();
                    let Some(i) = pick::select("Remove model", &labels, 0)? else {
                        return Ok(());
                    };
                    installed[i]
                }
            };
            store::remove(m)?;
            println!("removed {}", m.id);
            if m.id == Config::load()?.model {
                println!("that was the default model; pick another with `vox use`");
            }
            Ok(())
        }
        Cmd::Use { id, voice, speed } => {
            if let Some(s) = speed {
                Config::check_speed(s)?;
            }
            let mut cfg = Config::load()?;
            let Some(m) = pick_or_model(id, &cfg)? else {
                return Ok(());
            };
            let current_voice = if m.id == cfg.model {
                cfg.voice.clone()
            } else {
                None
            };
            let voice = match voice {
                Some(v) => {
                    m.voice_index(&v)?;
                    Some(v)
                }
                None => {
                    let choices = m.voice_names();
                    if choices.is_empty() || !pick::is_interactive() {
                        current_voice
                    } else {
                        let initial = current_voice
                            .as_ref()
                            .and_then(|c| choices.iter().position(|n| n == c))
                            .or_else(|| choices.iter().position(|n| n == m.default_voice()))
                            .unwrap_or(0);
                        match pick::select(&format!("Voice ({})", m.id), &choices, initial)? {
                            Some(i) => Some(choices[i].clone()),
                            None => return Ok(()),
                        }
                    }
                }
            };
            if !store::is_installed(m) {
                store::install(m)?;
            }
            if cfg.model != m.id {
                cfg.voice = None;
            }
            cfg.model = m.id.to_string();
            if voice.is_some() {
                cfg.voice = voice;
            }
            if let Some(s) = speed {
                cfg.speed = s;
            }
            cfg.save()?;
            println!(
                "default: model={} voice={} speed={}",
                cfg.model,
                cfg.voice.as_deref().unwrap_or(m.default_voice()),
                cfg.speed
            );
            Ok(())
        }
        Cmd::Voices { id } => {
            let cfg = Config::load()?;
            let m = model(id.as_deref().unwrap_or(&cfg.model))?;
            if m.voices.is_empty() {
                println!("{} has numbered voices; pass --voice 0, 1, 2 ...", m.id);
            }
            for (i, v) in m.voices.iter().enumerate() {
                let mark = if *v == m.default_voice() {
                    "  (default)"
                } else {
                    ""
                };
                println!("{i:>3}  {v}{mark}");
            }
            Ok(())
        }
        Cmd::Try { id, voice, text } => {
            let cfg = Config::load()?;
            let Some(m) = pick_or_model(id, &cfg)? else {
                return Ok(());
            };
            if !store::is_installed(m) {
                store::install(m)?;
            }
            let text = if text.is_empty() {
                "Hello. This is a short test of this voice on your Mac.".to_string()
            } else {
                text.join(" ")
            };
            let t0 = Instant::now();
            let mut engine = Engine::load(m, cfg.threads)?;
            let load = t0.elapsed();
            let speaker = audio::Speaker::open()?;
            let t1 = Instant::now();
            let mut first: Option<Duration> = None;
            let mut total = 0usize;
            let sr = engine.sample_rate();
            engine.synth(
                &Request {
                    text: &text,
                    voice: voice.as_deref(),
                    speed: 1.0,
                },
                &Arc::new(AtomicU64::new(0)),
                0,
                |s| {
                    first.get_or_insert(t1.elapsed());
                    total += s.len();
                    speaker.push(s, sr);
                },
            )?;
            let gen_time = t1.elapsed();
            let secs = total as f32 / sr as f32;
            println!(
                "{}: load {:.2}s, first audio {:.2}s, generated {:.1}s of audio in {:.2}s ({:.0}x real time)",
                m.id,
                load.as_secs_f32(),
                first.unwrap_or_default().as_secs_f32(),
                secs,
                gen_time.as_secs_f32(),
                secs / gen_time.as_secs_f32().max(1e-3)
            );
            speaker.wait();
            Ok(())
        }
        Cmd::Status => {
            let cfg = Config::load()?;
            println!("model:   {}", cfg.model);
            println!(
                "voice:   {}",
                cfg.voice.as_deref().unwrap_or(cfg.model()?.default_voice())
            );
            println!("speed:   {}", cfg.speed);
            println!("threads: {}", cfg.threads);
            println!("home:    {}", store::home().display());
            match daemon::send(&Msg::Status)? {
                Some(r) => println!("daemon:  running ({})", r.msg),
                None => {
                    println!("daemon:  not running (each `vox say` loads the model, about 0.5s)")
                }
            }
            Ok(())
        }
        Cmd::Hotkeys { speak, stop } => {
            let mut cfg = Config::load()?;
            let changed = speak.is_some() || stop.is_some();
            if let Some(s) = speak {
                hotkeys::parse(&s)?;
                cfg.hotkey_speak = s;
            }
            if let Some(s) = stop {
                hotkeys::parse(&s)?;
                cfg.hotkey_stop = s;
            }
            if changed {
                cfg.save()?;
                if daemon::send(&Msg::Status)?.is_some() {
                    println!("restart the daemon to apply: vox daemon install");
                }
            }
            let show = |s: &str| {
                if s.is_empty() {
                    "off".to_string()
                } else {
                    s.to_string()
                }
            };
            println!("speak selection: {}", show(&cfg.hotkey_speak));
            println!("stop:            {}", show(&cfg.hotkey_stop));
            if let Some(r) = daemon::send(&Msg::Status)? {
                println!("daemon:          {}", r.msg);
            }
            if mac::accessibility_trusted() {
                println!("accessibility:   granted for this terminal");
            } else {
                println!("accessibility:   not granted for this terminal");
            }
            println!(
                "The daemon needs Accessibility access to copy the selection.\n\
                 Add {} in System Settings > Privacy & Security > Accessibility.",
                std::env::current_exe()?.display()
            );
            if !changed {
                mac::open_accessibility_settings()?;
            }
            Ok(())
        }
        Cmd::Skill { action } => match action {
            SkillCmd::Show => {
                print!("{SKILL_MD}");
                Ok(())
            }
            SkillCmd::Install => {
                let dir = pi_agent_dir()?.join("skills/vox");
                std::fs::create_dir_all(&dir)?;
                let path = dir.join("SKILL.md");
                std::fs::write(&path, SKILL_MD)
                    .with_context(|| format!("cannot write {}", path.display()))?;
                println!("installed {}; run /reload in Pi", path.display());
                Ok(())
            }
        },
        Cmd::Daemon { action } => match action.unwrap_or(DaemonCmd::Run) {
            DaemonCmd::Run => daemon::serve(),
            DaemonCmd::Install => launchd_install(),
            DaemonCmd::Uninstall => launchd_uninstall(),
            DaemonCmd::Stop => {
                match daemon::send(&Msg::Shutdown)? {
                    Some(_) => println!("daemon stopped"),
                    None => println!("no daemon running"),
                }
                Ok(())
            }
        },
    }
}

/// A model from `id`, or a picker when no id is given and the terminal is interactive.
fn pick_or_model(id: Option<String>, cfg: &Config) -> Result<Option<&'static catalog::Model>> {
    let Some(id) = id else {
        if !pick::is_interactive() {
            bail!("no model given; run `vox models` and pass an id, e.g. `vox use kokoro`");
        }
        let labels: Vec<String> = MODELS
            .iter()
            .map(|m| {
                let state = m.state(&cfg.model);
                format!("{:<12} {:>4} MB  {:<9} {}", m.id, m.size_mb, state, m.about)
            })
            .collect();
        let initial = MODELS.iter().position(|m| m.id == cfg.model).unwrap_or(0);
        return Ok(pick::select("Model", &labels, initial)?.map(|i| &MODELS[i]));
    };
    model(&id).map(Some)
}

fn model(id: &str) -> Result<&'static catalog::Model> {
    catalog::find(id).with_context(|| {
        let ids: Vec<_> = MODELS.iter().map(|m| m.id).collect();
        format!("unknown model '{id}'. Known: {}", ids.join(", "))
    })
}

fn gather_text(args: Vec<String>, selection: bool) -> Result<String> {
    if selection {
        return Ok(mac::copy_selection()?.unwrap_or_default());
    }
    if !args.is_empty() {
        return Ok(args.join(" "));
    }
    if !std::io::stdin().is_terminal() {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        return Ok(s);
    }
    Ok(mac::clipboard_text())
}

/// Synthesize in this process (no daemon); `sink` gets each chunk and the sample rate.
fn synth_local(
    text: &str,
    voice: Option<&str>,
    speed: Option<f32>,
    model_id: Option<&str>,
    mut sink: impl FnMut(Vec<f32>, u32),
) -> Result<()> {
    let cfg = Config::load()?;
    let m = match model_id {
        Some(id) => model(id)?,
        None => cfg.model()?,
    };
    let voice = voice.or(if m.id == cfg.model {
        cfg.voice.as_deref()
    } else {
        None
    });
    let mut engine = Engine::load(m, cfg.threads)?;
    let sr = engine.sample_rate();
    engine.synth(
        &Request {
            text,
            voice,
            speed: Config::check_speed(speed.unwrap_or(cfg.speed))?,
        },
        &Arc::new(AtomicU64::new(0)),
        0,
        |s| sink(s, sr),
    )
}

fn pi_agent_dir() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("PI_CODING_AGENT_DIR").filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    Ok(dirs::home_dir()
        .context("no home directory")?
        .join(".pi/agent"))
}

const LAUNCHD_LABEL: &str = "dev.vox.daemon";

fn launchd_plist_path() -> Result<PathBuf> {
    Ok(dirs::home_dir()
        .context("no home directory")?
        .join("Library/LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist")))
}

fn launchd_plist(exe: &Path, log: &Path) -> String {
    let (exe, log) = (
        xml_escape(&exe.to_string_lossy()),
        xml_escape(&log.to_string_lossy()),
    );
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key><array><string>{exe}</string><string>daemon</string><string>run</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key><string>{log}</string>
  <key>StandardOutPath</key><string>{log}</string>
</dict>
</plist>
"#
    )
}

fn launchd_install() -> Result<()> {
    let cfg = Config::load()?;
    if !store::is_installed(cfg.model()?) {
        bail!(
            "the default model '{}' is not installed; run `vox use` first",
            cfg.model
        );
    }
    // Keep symlinks: with Homebrew this is /opt/homebrew/bin/vox, which survives `brew upgrade`.
    let exe = std::env::current_exe()?;
    let log = store::home().join("daemon.log");
    std::fs::create_dir_all(store::home())?;
    let plist = launchd_plist(&exe, &log);
    let path = launchd_plist_path()?;
    let domain = gui_domain()?;
    std::fs::create_dir_all(path.parent().context("bad plist path")?)?;
    // Not loaded yet is the normal case on first install.
    let _ = launchctl(&["bootout", &domain, &path.to_string_lossy()]);
    std::fs::write(&path, plist)?;
    launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
    println!("daemon starts at login: {}", path.display());
    // Breeze loads 7.6 GB into memory before the daemon answers.
    let tries = if cfg.model == "breeze" { 1200 } else { 50 };
    for _ in 0..tries {
        if daemon::send(&Msg::Status)?.is_some() {
            println!("daemon running");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    bail!(
        "daemon did not answer within {}s; see {}",
        tries / 10,
        log.display()
    )
}

fn launchd_uninstall() -> Result<()> {
    let path = launchd_plist_path()?;
    // Not loaded is fine: the goal is that it is gone.
    let _ = launchctl(&["bootout", &gui_domain()?, &path.to_string_lossy()]);
    if path.exists() {
        std::fs::remove_file(&path)?;
    }
    println!("daemon removed from login items");
    Ok(())
}

fn gui_domain() -> Result<String> {
    // SAFETY: getuid has no arguments and cannot fail.
    Ok(format!("gui/{}", unsafe { libc::getuid() }))
}

fn launchctl(args: &[&str]) -> Result<()> {
    let out = Command::new("launchctl").args(args).output()?;
    if !out.status.success() {
        bail!(
            "launchctl {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plist_escapes_paths_and_restarts_only_after_failure() {
        let p = launchd_plist(Path::new("/a&b/vox"), Path::new("/l<og>"));
        assert!(p.contains("<string>/a&amp;b/vox</string>"));
        assert!(p.contains("<string>/l&lt;og&gt;</string>"));
        assert!(p.contains("<key>SuccessfulExit</key><false/>"));
    }

    #[test]
    fn mistyped_flags_are_errors_and_dash_text_is_not() {
        let rejected = |args: &[&str]| {
            let raw: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            mistyped_flag(&raw, &raw).is_some()
        };
        assert!(rejected(&["--sped", "2", "hi"]));
        assert!(rejected(&["hi", "-x"]));
        assert!(!rejected(&["- first item"]));
        assert!(!rejected(&["-5", "degrees"]));
        assert!(!rejected(&["--", "--verbose"]));
    }

    #[test]
    fn npm_version_matches_cargo() {
        let pkg: serde_json::Value = serde_json::from_str(include_str!("../package.json")).unwrap();
        assert_eq!(pkg["version"], env!("CARGO_PKG_VERSION"));
    }
}
