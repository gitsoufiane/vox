use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};
use objc2_foundation::NSArray;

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

/// The clipboard's text. Read through AppKit, not `pbpaste`, which decodes by locale and
/// garbles non-ASCII text under launchd (no LANG there).
pub fn clipboard_text() -> String {
    string_of(&NSPasteboard::generalPasteboard()).unwrap_or_default()
}

fn string_of(pb: &NSPasteboard) -> Option<String> {
    // SAFETY: AppKit's constant, valid for the life of the process.
    let ty = unsafe { NSPasteboardTypeString };
    pb.stringForType(ty).map(|s| s.to_string())
}

/// Press Cmd+C in the front app and return the copied text, then put the user's clipboard
/// back as it was (every item and type, not only text). None when nothing was copied.
pub fn copy_selection() -> Result<Option<String>> {
    if !accessibility_trusted() {
        bail!(
            "vox needs Accessibility access to copy the selection: \
             run `vox hotkeys` and turn on vox in the list"
        );
    }
    // Two hotkey presses must not interleave their snapshot and restore.
    static COPY: Mutex<()> = Mutex::new(());
    let _one = COPY.lock().unwrap_or_else(|e| e.into_inner());
    let pb = NSPasteboard::generalPasteboard();
    let before = pb.changeCount();
    let saved = snapshot(&pb);
    press_cmd_c();
    let start = Instant::now();
    let mut copied = false;
    while start.elapsed() < Duration::from_millis(500) {
        std::thread::sleep(Duration::from_millis(20));
        // A copy always clears the pasteboard first, which bumps the count; the text can
        // land a moment later, so keep reading until it is there.
        copied |= pb.changeCount() != before;
        if copied && let Some(text) = string_of(&pb) {
            restore(&pb, &saved);
            return Ok(Some(text));
        }
    }
    if copied {
        restore(&pb, &saved);
    }
    Ok(None)
}

/// A copy of every item on the pasteboard, with all of its types.
fn snapshot(pb: &NSPasteboard) -> Vec<Retained<NSPasteboardItem>> {
    let Some(items) = pb.pasteboardItems() else {
        return Vec::new();
    };
    items
        .to_vec()
        .iter()
        .map(|item| {
            let copy = NSPasteboardItem::new();
            for ty in item.types().to_vec() {
                if let Some(data) = item.dataForType(&ty) {
                    copy.setData_forType(&data, &ty);
                }
            }
            copy
        })
        .collect()
}

fn restore(pb: &NSPasteboard, items: &[Retained<NSPasteboardItem>]) {
    pb.clearContents();
    let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> = items
        .iter()
        .map(|i| ProtocolObject::from_retained(i.clone()))
        .collect();
    if !objects.is_empty() {
        pb.writeObjects(&NSArray::from_retained_slice(&objects));
    }
}

fn press_cmd_c() {
    const KEY_C: u16 = 8; // kVK_ANSI_C
    for down in [true, false] {
        let ev = CGEvent::new_keyboard_event(None, KEY_C, down);
        CGEvent::set_flags(ev.as_deref(), CGEventFlags::MaskCommand);
        CGEvent::post(CGEventTapLocation::HIDEventTap, ev.as_deref());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_foundation::{NSData, NSString};

    // A private, named pasteboard: the test never touches the user's clipboard.
    fn scratch() -> Retained<NSPasteboard> {
        NSPasteboard::pasteboardWithName(&NSString::from_str("dev.vox.test"))
    }

    #[test]
    fn snapshot_restores_text_and_binary_types() {
        let pb = scratch();
        pb.clearContents();
        let item = NSPasteboardItem::new();
        // SAFETY: AppKit's constant.
        let text_ty = unsafe { NSPasteboardTypeString };
        let png_ty = NSString::from_str("public.png");
        item.setString_forType(&NSString::from_str("café 你好"), text_ty);
        item.setData_forType(&NSData::with_bytes(&[1, 2, 3]), &png_ty);
        pb.writeObjects(&NSArray::from_retained_slice(&[
            ProtocolObject::from_retained(item),
        ]));

        let saved = snapshot(&pb);
        pb.clearContents();
        pb.setString_forType(&NSString::from_str("selection"), text_ty);
        restore(&pb, &saved);

        assert_eq!(string_of(&pb).as_deref(), Some("café 你好"));
        let png = pb.dataForType(&png_ty).expect("binary type restored");
        assert_eq!(png.to_vec(), vec![1, 2, 3]);
    }
}
