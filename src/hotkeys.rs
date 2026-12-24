use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

use crate::daemon::Shared;
use crate::mac;
use crate::store::Config;

pub fn parse(spec: &str) -> Result<Option<HotKey>> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Ok(None);
    }
    HotKey::from_str(spec)
        .map(Some)
        .with_context(|| format!("bad hotkey '{spec}'; use a form like ctrl+alt+s"))
}

/// Register the hotkeys on the main thread and run the app event loop forever.
pub fn run_main_loop(cfg: &Config, shared: Arc<Shared>) -> Result<()> {
    let mtm = MainThreadMarker::new().context("the hotkey loop must run on the main thread")?;
    // Carbon hotkey events arrive through the NSApplication event loop; a bare CFRunLoop never gets them.
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let menu_bar = crate::menubar::install(mtm, shared.clone());
    let manager = GlobalHotKeyManager::new().context("cannot start the hotkey manager")?;
    let speak = register(&manager, "speak", &cfg.hotkey_speak);
    let stop = register(&manager, "stop", &cfg.hotkey_stop);

    let summary = [
        ("speak", &cfg.hotkey_speak, speak),
        ("stop", &cfg.hotkey_stop, stop),
    ]
    .iter()
    .filter(|(_, spec, _)| !spec.trim().is_empty())
    .map(|(name, spec, id)| {
        format!(
            "{name}:{spec}{}",
            if id.is_some() { "" } else { "(failed)" }
        )
    })
    .collect::<Vec<_>>()
    .join(",");
    let summary = if summary.is_empty() {
        "off".to_string()
    } else {
        summary
    };
    eprintln!(
        "vox daemon: hotkeys {summary}; accessibility={}",
        mac::accessibility_trusted()
    );
    if let Ok(mut h) = shared.hotkeys.lock() {
        *h = summary;
    }

    GlobalHotKeyEvent::set_event_handler(Some(move |ev: GlobalHotKeyEvent| {
        if ev.state != HotKeyState::Pressed {
            return;
        }
        let shared = shared.clone();
        if Some(ev.id) == stop {
            shared.stop();
        } else if Some(ev.id) == speak {
            // The handler runs on the main thread; copying waits, so do it elsewhere.
            std::thread::spawn(move || match mac::copy_selection() {
                Ok(Some(text)) => {
                    if let Err(e) = shared.say(text) {
                        eprintln!("vox daemon: {e:#}");
                    }
                }
                Ok(None) => eprintln!("vox daemon: hotkey pressed but nothing was selected"),
                Err(e) => eprintln!("vox daemon: {e:#}"),
            });
        }
    }));

    app.run();
    drop(menu_bar);
    drop(manager);
    Ok(())
}

fn register(manager: &GlobalHotKeyManager, name: &str, spec: &str) -> Option<u32> {
    match parse(spec) {
        Ok(Some(hk)) => match manager.register(hk) {
            Ok(()) => Some(hk.id()),
            Err(e) => {
                eprintln!("vox daemon: cannot register {name} hotkey '{spec}': {e}");
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            eprintln!("vox daemon: {e:#}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn parses_defaults_and_empty() {
        assert!(parse("ctrl+alt+s").unwrap().is_some());
        assert!(parse("cmd+shift+F5").unwrap().is_some());
        assert!(parse("  ").unwrap().is_none());
        assert!(parse("ctrl+").is_err());
        assert!(parse("ctrl+s+alt").is_err());
    }

    #[test]
    fn same_spec_gives_same_id_and_different_specs_differ() {
        let a = parse("ctrl+alt+s").unwrap().unwrap();
        let b = parse("Control+Option+S").unwrap().unwrap();
        let c = parse("ctrl+alt+x").unwrap().unwrap();
        assert_eq!(a.id(), b.id());
        assert_ne!(a.id(), c.id());
    }
}
