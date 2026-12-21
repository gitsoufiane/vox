use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};

/// Whether this process may post key events (System Settings > Privacy & Security > Accessibility).
pub fn accessibility_trusted() -> bool {
    // SAFETY: plain query with no arguments.
    unsafe { objc2_application_services::AXIsProcessTrusted() }
}

pub fn open_accessibility_settings() -> Result<()> {
    let st = Command::new("open")
        .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility")
        .status()?;
    if !st.success() {
        bail!("could not open System Settings");
    }
    Ok(())
}

pub fn pbpaste() -> Result<String> {
    let out = Command::new("pbpaste")
        .output()
        .context("cannot run pbpaste")?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Press Cmd+C in the front app and return the copied text.
/// Returns None when nothing new reached the clipboard.
pub fn copy_selection() -> Result<Option<String>> {
    if !accessibility_trusted() {
        bail!(
            "vox needs Accessibility access to copy the selection: \
             run `vox hotkeys` and turn on vox in the list"
        );
    }
    let before = pbpaste()?;
    // Use a marker so the same text copied twice still counts as a new copy.
    set_clipboard("\u{2063}vox\u{2063}")?;
    press_cmd_c();
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(20));
        let now = pbpaste()?;
        if now != "\u{2063}vox\u{2063}" {
            return Ok(Some(now));
        }
    }
    // Nothing was selected: put the old clipboard back.
    set_clipboard(&before)?;
    Ok(None)
}

fn set_clipboard(text: &str) -> Result<()> {
    use std::io::Write;
    let mut child = Command::new("pbcopy")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .context("cannot run pbcopy")?;
    child
        .stdin
        .take()
        .context("pbcopy has no stdin")?
        .write_all(text.as_bytes())?;
    if !child.wait()?.success() {
        bail!("pbcopy failed");
    }
    Ok(())
}

fn press_cmd_c() {
    const KEY_C: u16 = 8; // kVK_ANSI_C
    for down in [true, false] {
        let ev = CGEvent::new_keyboard_event(None, KEY_C, down);
        CGEvent::set_flags(ev.as_deref(), CGEventFlags::MaskCommand);
        CGEvent::post(CGEventTapLocation::HIDEventTap, ev.as_deref());
    }
}
