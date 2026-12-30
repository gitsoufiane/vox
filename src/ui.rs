//! Native macOS Setup window: choose model (and install missing ones),
//! pick a voice with an immediate audio demo, adjust speed, and check setup status.

use std::cell::{Cell, RefCell};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSBackingStoreType, NSBezelStyle, NSBorderType, NSBox, NSBoxType, NSButton,
    NSCellImagePosition, NSColor, NSControlSize, NSControlTextEditingDelegate, NSFont,
    NSFontWeightMedium, NSImage, NSMenu, NSMenuItem, NSPopUpButton, NSPopover, NSPopoverBehavior,
    NSProgressIndicator, NSProgressIndicatorStyle, NSRunningApplication, NSScrollView,
    NSScrollerStyle, NSSearchField, NSSegmentDistribution, NSSegmentStyle, NSSegmentSwitchTracking,
    NSSegmentedControl, NSSlider, NSTableCellView, NSTableColumn, NSTableView,
    NSTableViewDataSource, NSTableViewDelegate, NSTableViewStyle, NSTextAlignment, NSTextField,
    NSUserInterfaceItemIdentification, NSView, NSViewController, NSWindow, NSWindowDelegate,
    NSWindowStyleMask,
};
use objc2_foundation::{
    NSIndexSet, NSInteger, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRectEdge,
    NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer,
};

use crate::catalog::{Family, MODELS, Model};
use crate::daemon::{self, Msg, Shared};
use crate::mac;
use crate::store::{self, Config};

const WIN_W: f64 = 460.0;
const WIN_H: f64 = 596.0;
const PAD: f64 = 20.0;
const INNER_W: f64 = WIN_W - PAD * 2.0;
const POLL_SECONDS: f64 = 0.15;

/// Convert top-down coordinates into AppKit's bottom-left coordinate system.
fn rect(x: f64, top: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, WIN_H - top - h), NSSize::new(w, h))
}

/// Short demo sentence spoken when the user selects a voice in the Setup window.
pub fn demo_text(model_id: &str, voice: &str) -> String {
    if model_id == "kokoro" {
        match voice.chars().next() {
            Some('e') => return "Hola, esta es una prueba de esta voz en tu Mac.".into(),
            Some('f') => return "Bonjour, voici un aperçu de cette voix sur votre Mac.".into(),
            Some('i') => return "Ciao, questa è un'anteprima di questa voce sul tuo Mac.".into(),
            Some('p') => return "Olá, esta é uma prévia desta voz no seu Mac.".into(),
            Some('h') => return "नमस्ते, यह इस आवाज़ का एक छोटा नमूना है।".into(),
            Some('j') => return "こんにちは、これはこの声のサンプルです。".into(),
            Some('z') => return "你好，这是这个声音的试听示例。".into(),
            _ => {}
        }
    }
    if let Some(name) = spoken_voice_name(model_id, voice) {
        format!("Hi, I'm {name}. This is how I sound on your Mac.")
    } else {
        "Hello. This is a preview of this voice on your Mac.".into()
    }
}

fn spoken_voice_name(model_id: &str, voice: &str) -> Option<String> {
    if voice == "default" || voice.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let raw = if model_id == "kokoro" {
        voice.split_once('_').map(|(_, rest)| rest).unwrap_or(voice)
    } else {
        voice
    };
    let mut chars = raw.chars();
    let first = chars.next()?;
    Some(format!("{}{}", first.to_uppercase(), chars.as_str()))
}

fn kokoro_language_label(voice: &str) -> Option<&'static str> {
    Some(match voice.chars().next()? {
        'a' => "US English",
        'b' => "British English",
        'e' => "Spanish",
        'f' => "French",
        'h' => "Hindi",
        'i' => "Italian",
        'j' => "Japanese",
        'p' => "Portuguese",
        'z' => "Chinese",
        _ => return None,
    })
}

pub fn voice_row_label(model: &Model, voice: &str) -> String {
    let mut label = voice.to_string();
    if model.family == Family::Kokoro
        && let Some(lang) = kokoro_language_label(voice)
    {
        label.push_str("  ·  ");
        label.push_str(lang);
    }
    if voice == model.default_voice() && voice != "default" {
        label.push_str("  (default)");
    }
    label
}

pub fn model_menu_label(m: &Model, installed: bool) -> String {
    let state = if installed {
        "Installed"
    } else {
        "Not installed"
    };
    format!("{} — {} MB ({state})", m.id, m.size_mb)
}

pub fn model_short_label(m: &Model) -> String {
    let mut chars = m.id.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

pub fn popover_header_summary(model: &Model, voice: &str) -> String {
    format!("{} · {voice}", model_short_label(model))
}

pub fn filter_voices(model: &Model, voices: &[String], query: &str) -> Vec<String> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return voices.to_vec();
    }
    voices
        .iter()
        .filter(|v| {
            v.to_lowercase().contains(&q) || voice_row_label(model, v).to_lowercase().contains(&q)
        })
        .cloned()
        .collect()
}

pub fn snap_speed(raw: f64) -> f32 {
    let clamped = raw.clamp(0.5, 2.5);
    ((clamped * 20.0).round() / 20.0) as f32
}

pub fn format_hotkeys(cfg: &Config) -> String {
    fn show(s: &str) -> &str {
        let t = s.trim();
        if t.is_empty() { "off" } else { t }
    }
    format!(
        "Speak: {}  ·  Stop: {}",
        show(&cfg.hotkey_speak),
        show(&cfg.hotkey_stop)
    )
}

pub fn apply_model_selection(cfg: &mut Config, model: &'static Model) -> String {
    if cfg.model != model.id {
        cfg.model = model.id.to_string();
        cfg.voice = None;
    }
    cfg.voice
        .clone()
        .filter(|v| model.voice_index(v).is_ok())
        .unwrap_or_else(|| model.default_voice().to_string())
}

pub fn apply_voice_selection(cfg: &mut Config, model: &'static Model, voice: &str) -> Result<()> {
    model.voice_index(voice)?;
    cfg.model = model.id.to_string();
    cfg.voice = Some(voice.to_string());
    Ok(())
}

struct DownloadResult {
    model_id: &'static str,
    result: Result<(), String>,
}

struct State {
    shared: Arc<Shared>,
    daemon_mode: bool,
    window: Retained<NSWindow>,
    model_popup: Retained<NSPopUpButton>,
    model_about: Retained<NSTextField>,
    install_btn: Retained<NSButton>,
    spinner: Retained<NSProgressIndicator>,
    install_status: Retained<NSTextField>,
    search_field: Retained<NSSearchField>,
    voice_table: Retained<NSTableView>,
    replay_btn: Retained<NSButton>,
    stop_btn: Retained<NSButton>,
    demo_status: Retained<NSTextField>,
    speed_value: Retained<NSTextField>,
    speed_slider: Retained<NSSlider>,
    daemon_status: Retained<NSTextField>,
    daemon_btn: Retained<NSButton>,
    hotkeys_label: Retained<NSTextField>,
    access_status: Retained<NSTextField>,

    cfg: RefCell<Config>,
    selected_model: Cell<usize>,
    filtered_voices: RefCell<Vec<String>>,
    selected_voice: RefCell<Option<String>>,
    suppress_preview: Cell<bool>,
    last_selection_change: Cell<Option<Instant>>,
    downloading: Cell<Option<&'static str>>,
    download_done: Arc<Mutex<Option<DownloadResult>>>,
    starting_daemon: Cell<bool>,
    daemon_done: Arc<Mutex<Option<Result<(), String>>>>,
    last_talking: Cell<Option<bool>>,
    last_access: Cell<Option<bool>>,
    showing_error: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and `Controller` does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Controller;

    unsafe impl NSObjectProtocol for Controller {}

    unsafe impl NSControlTextEditingDelegate for Controller {}

    unsafe impl NSTableViewDataSource for Controller {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table_view: &NSTableView) -> NSInteger {
            self.ivars().filtered_voices.borrow().len() as NSInteger
        }
    }

    unsafe impl NSTableViewDelegate for Controller {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            table_view: &NSTableView,
            _table_column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            self.build_voice_row(table_view, row)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, _notification: &NSNotification) {
            if self.ivars().suppress_preview.get() {
                return;
            }
            let row = self.ivars().voice_table.selectedRow();
            if row >= 0 {
                self.ivars().last_selection_change.set(Some(Instant::now()));
                self.select_voice_at_row(row as usize);
            }
        }
    }

    unsafe impl NSWindowDelegate for Controller {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            if !self.ivars().daemon_mode {
                self.ivars().shared.stop();
                NSApplication::sharedApplication(self.mtm()).terminate(None);
            }
        }
    }

    impl Controller {
        #[unsafe(method(modelChanged:))]
        fn model_changed(&self, _sender: Option<&AnyObject>) {
            let idx = self.ivars().model_popup.indexOfSelectedItem();
            if idx < 0 || idx as usize >= MODELS.len() {
                return;
            }
            self.on_model_picked(idx as usize);
        }

        #[unsafe(method(installModel:))]
        fn install_model(&self, _sender: Option<&AnyObject>) {
            self.start_install();
        }

        #[unsafe(method(filterChanged:))]
        fn filter_changed(&self, _sender: Option<&AnyObject>) {
            self.rebuild_voice_table(false);
        }

        #[unsafe(method(voiceClicked:))]
        fn voice_clicked(&self, _sender: Option<&AnyObject>) {
            // Clicking a new row fires both `tableViewSelectionDidChange:` and this action;
            // skip the second call so only a re-click on the same row replays the demo.
            if self
                .ivars()
                .last_selection_change
                .get()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(150))
            {
                return;
            }
            let row = self.ivars().voice_table.clickedRow();
            if row >= 0 {
                self.select_voice_at_row(row as usize);
            }
        }

        #[unsafe(method(replayDemo:))]
        fn replay_demo(&self, _sender: Option<&AnyObject>) {
            self.play_current_demo();
        }

        #[unsafe(method(stopDemo:))]
        fn stop_demo(&self, _sender: Option<&AnyObject>) {
            self.ivars().shared.stop();
            self.refresh_live_state();
        }

        #[unsafe(method(speedChanged:))]
        fn speed_changed(&self, _sender: Option<&AnyObject>) {
            let raw = self.ivars().speed_slider.doubleValue();
            let snapped = snap_speed(raw);
            self.apply_speed(snapped);
        }

        #[unsafe(method(resetSpeed:))]
        fn reset_speed(&self, _sender: Option<&AnyObject>) {
            self.ivars().speed_slider.setDoubleValue(1.0);
            self.apply_speed(1.0);
        }

        #[unsafe(method(startDaemon:))]
        fn start_daemon(&self, _sender: Option<&AnyObject>) {
            self.launch_daemon_install();
        }

        #[unsafe(method(openAccessibility:))]
        fn open_accessibility(&self, _sender: Option<&AnyObject>) {
            if let Err(e) = mac::open_accessibility_settings() {
                self.show_demo_error(&format!("{e:#}"));
            }
        }

        #[unsafe(method(standaloneTick:))]
        fn standalone_tick(&self, _timer: &NSTimer) {
            self.poll();
        }
    }
);

impl Controller {
    fn build_voice_row(
        &self,
        table_view: &NSTableView,
        row: NSInteger,
    ) -> Option<Retained<NSView>> {
        let voices = self.ivars().filtered_voices.borrow();
        let voice = voices.get(usize::try_from(row).ok()?)?;
        let model = self.current_model();
        let text = voice_row_label(model, voice);
        let mtm = self.mtm();
        let ident = NSString::from_str("VoiceCell");
        let cell: Retained<NSTableCellView> = unsafe {
            table_view
                .makeViewWithIdentifier_owner(&ident, None)
                .and_then(|v| v.downcast::<NSTableCellView>().ok())
        }
        .unwrap_or_else(|| {
            let cell = NSTableCellView::initWithFrame(
                NSTableCellView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(INNER_W - 24.0, 24.0)),
            );
            cell.setIdentifier(Some(&ident));
            let field = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            field.setFont(Some(&NSFont::systemFontOfSize(13.0)));
            field.setFrame(NSRect::new(
                NSPoint::new(6.0, 3.0),
                NSSize::new(INNER_W - 36.0, 18.0),
            ));
            cell.addSubview(&field);
            // SAFETY: `field` is a subview of `cell` on the main thread.
            unsafe { cell.setTextField(Some(&field)) };
            cell
        });
        // SAFETY: reading back the `NSTextField` outlet set above.
        if let Some(field) = unsafe { cell.textField() } {
            field.setStringValue(&NSString::from_str(&text));
            let color = if store::is_installed(model) {
                NSColor::labelColor()
            } else {
                NSColor::secondaryLabelColor()
            };
            field.setTextColor(Some(&color));
        }
        Some(cell.into_super())
    }

    fn current_model(&self) -> &'static Model {
        let idx = self.ivars().selected_model.get().min(MODELS.len() - 1);
        &MODELS[idx]
    }

    fn sync_from_disk(&self) {
        let cfg = Config::load().unwrap_or_default();
        let model_idx = MODELS
            .iter()
            .position(|m| m.id == cfg.model)
            .unwrap_or_else(|| MODELS.iter().position(|m| m.id == "phonon").unwrap_or(0));
        let model = &MODELS[model_idx];
        let voice = cfg
            .voice
            .clone()
            .filter(|v| model.voice_index(v).is_ok())
            .unwrap_or_else(|| model.default_voice().to_string());

        *self.ivars().cfg.borrow_mut() = cfg.clone();
        self.ivars().selected_model.set(model_idx);
        *self.ivars().selected_voice.borrow_mut() = Some(voice);

        self.refresh_model_popup();
        self.ivars()
            .model_popup
            .selectItemAtIndex(model_idx as NSInteger);
        self.ivars()
            .speed_slider
            .setDoubleValue(f64::from(cfg.speed.clamp(0.5, 2.5)));
        self.ivars()
            .speed_value
            .setStringValue(&NSString::from_str(&format!("{:.2}×", cfg.speed)));
        self.ivars()
            .hotkeys_label
            .setStringValue(&NSString::from_str(&format_hotkeys(&cfg)));
        self.ivars()
            .search_field
            .setStringValue(&NSString::from_str(""));

        self.refresh_model_details();
        self.rebuild_voice_table(true);
        self.refresh_daemon_status();
        self.ivars().last_access.set(None);
        self.ivars().last_talking.set(None);
        self.refresh_live_state();
    }

    fn refresh_model_popup(&self) {
        let popup = &self.ivars().model_popup;
        let selected = self.ivars().selected_model.get();
        popup.removeAllItems();
        for m in MODELS {
            let title = model_menu_label(m, store::is_installed(m));
            popup.addItemWithTitle(&NSString::from_str(&title));
        }
        popup.selectItemAtIndex(selected as NSInteger);
    }

    fn refresh_model_details(&self) {
        let s = self.ivars();
        let m = self.current_model();
        let installed = store::is_installed(m);
        let downloading = s.downloading.get();

        s.model_about.setStringValue(&NSString::from_str(m.about));

        if let Some(dl_id) = downloading {
            s.install_btn.setHidden(true);
            s.install_btn.setEnabled(false);
            unsafe { s.spinner.startAnimation(None) };
            s.install_status
                .setFrame(rect(PAD + 24.0, 100.0, INNER_W - 24.0, 18.0));
            s.install_status
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.install_status
                .setStringValue(&NSString::from_str(&format!("Downloading {dl_id}…")));
        } else if installed {
            s.install_btn.setHidden(true);
            unsafe { s.spinner.stopAnimation(None) };
            s.install_status.setFrame(rect(PAD, 100.0, INNER_W, 18.0));
            s.install_status
                .setTextColor(Some(&NSColor::systemGreenColor()));
            s.install_status
                .setStringValue(&NSString::from_str("Installed and ready"));
        } else {
            s.install_btn.setHidden(false);
            s.install_btn.setEnabled(true);
            s.install_btn.setTitle(&NSString::from_str(&format!(
                "Install {} ({} MB)",
                m.id, m.size_mb
            )));
            unsafe { s.spinner.stopAnimation(None) };
            s.install_status
                .setFrame(rect(PAD + 205.0, 100.0, INNER_W - 205.0, 18.0));
            s.install_status
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.install_status
                .setStringValue(&NSString::from_str("Not installed"));
        }

        s.voice_table.setEnabled(installed);
        s.search_field.setEnabled(installed);
        s.replay_btn.setEnabled(installed);
        if !installed && !s.showing_error.get() {
            s.demo_status
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.demo_status
                .setStringValue(&NSString::from_str("Install this model to preview voices"));
        } else if installed && !s.showing_error.get() && !s.shared.is_talking() {
            s.demo_status.setStringValue(&NSString::from_str(""));
        }
    }

    fn rebuild_voice_table(&self, scroll_to_selection: bool) {
        let s = self.ivars();
        let m = self.current_model();
        let query = s.search_field.stringValue().to_string();
        let all = m.voice_names();
        let filtered = filter_voices(m, &all, &query);
        let active = s.selected_voice.borrow().clone();
        let target_row = active
            .as_deref()
            .and_then(|v| filtered.iter().position(|item| item == v));

        *s.filtered_voices.borrow_mut() = filtered;
        s.suppress_preview.set(true);
        s.voice_table.reloadData();
        if let Some(row) = target_row {
            let idx = NSIndexSet::indexSetWithIndex(row);
            s.voice_table
                .selectRowIndexes_byExtendingSelection(&idx, false);
            if scroll_to_selection {
                s.voice_table.scrollRowToVisible(row as NSInteger);
            }
        }
        s.suppress_preview.set(false);
    }

    fn on_model_picked(&self, idx: usize) {
        let s = self.ivars();
        s.selected_model.set(idx);
        s.showing_error.set(false);
        let m = self.current_model();

        s.search_field.setStringValue(&NSString::from_str(""));
        if store::is_installed(m) {
            let voice = {
                let mut cfg = s.cfg.borrow_mut();
                let v = apply_model_selection(&mut cfg, m);
                if let Err(e) = cfg.save() {
                    self.show_demo_error(&format!("Cannot save config: {e:#}"));
                }
                v
            };
            *s.selected_voice.borrow_mut() = Some(voice);
            self.refresh_model_details();
            self.rebuild_voice_table(true);
            self.play_current_demo();
        } else {
            *s.selected_voice.borrow_mut() = Some(m.default_voice().to_string());
            self.refresh_model_details();
            self.rebuild_voice_table(true);
        }
    }

    fn select_voice_at_row(&self, row: usize) {
        let voice = {
            let list = self.ivars().filtered_voices.borrow();
            match list.get(row) {
                Some(v) => v.clone(),
                None => return,
            }
        };
        let m = self.current_model();
        if !store::is_installed(m) {
            return;
        }
        {
            let mut cfg = self.ivars().cfg.borrow_mut();
            if let Err(e) = apply_voice_selection(&mut cfg, m, &voice).and_then(|()| cfg.save()) {
                self.show_demo_error(&format!("{e:#}"));
                return;
            }
        }
        *self.ivars().selected_voice.borrow_mut() = Some(voice);
        self.play_current_demo();
    }

    fn play_current_demo(&self) {
        let s = self.ivars();
        let m = self.current_model();
        if !store::is_installed(m) {
            return;
        }
        let voice = s
            .selected_voice
            .borrow()
            .clone()
            .unwrap_or_else(|| m.default_voice().to_string());
        let speed = s.cfg.borrow().speed;
        let text = demo_text(m.id, &voice);
        s.showing_error.set(false);
        s.demo_status
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        s.demo_status
            .setStringValue(&NSString::from_str(&format!("Playing {voice}…")));
        if let Err(e) = s
            .shared
            .say_with(text, Some(voice), Some(speed), Some(m.id.to_string()))
        {
            self.show_demo_error(&format!("{e:#}"));
        } else {
            s.stop_btn.setEnabled(true);
        }
    }

    fn apply_speed(&self, speed: f32) {
        let s = self.ivars();
        s.speed_value
            .setStringValue(&NSString::from_str(&format!("{speed:.2}×")));
        let mut cfg = s.cfg.borrow_mut();
        if (cfg.speed - speed).abs() < 1e-4 {
            return;
        }
        cfg.speed = speed;
        if let Err(e) = cfg.save() {
            self.show_demo_error(&format!("Cannot save speed: {e:#}"));
        }
    }

    fn start_install(&self) {
        let s = self.ivars();
        if s.downloading.get().is_some() {
            return;
        }
        let m = self.current_model();
        if store::is_installed(m) {
            return;
        }
        s.downloading.set(Some(m.id));
        s.showing_error.set(false);
        self.refresh_model_details();
        let slot = s.download_done.clone();
        std::thread::spawn(move || {
            let result = store::install(m).map(|_| ()).map_err(|e| format!("{e:#}"));
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(DownloadResult {
                    model_id: m.id,
                    result,
                });
            }
        });
    }

    fn launch_daemon_install(&self) {
        let s = self.ivars();
        if s.daemon_mode || s.starting_daemon.get() {
            return;
        }
        s.starting_daemon.set(true);
        s.daemon_btn.setEnabled(false);
        s.daemon_status
            .setTextColor(Some(&NSColor::secondaryLabelColor()));
        s.daemon_status
            .setStringValue(&NSString::from_str("Starting…"));
        let slot = s.daemon_done.clone();
        std::thread::spawn(move || {
            let res = std::env::current_exe()
                .map_err(|e| format!("{e:#}"))
                .and_then(|exe| {
                    let out = Command::new(exe)
                        .args(["daemon", "install"])
                        .output()
                        .map_err(|e| format!("{e:#}"))?;
                    if out.status.success() {
                        Ok(())
                    } else {
                        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                        Err(if err.is_empty() {
                            "failed to start daemon".into()
                        } else {
                            err
                        })
                    }
                });
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(res);
            }
        });
    }

    fn refresh_daemon_status(&self) {
        let s = self.ivars();
        let running = if s.daemon_mode {
            true
        } else {
            daemon::send(&Msg::Status).ok().flatten().is_some()
        };
        if running {
            s.daemon_status
                .setTextColor(Some(&NSColor::systemGreenColor()));
            s.daemon_status
                .setStringValue(&NSString::from_str("Running"));
            s.daemon_btn.setHidden(true);
        } else {
            s.daemon_status
                .setTextColor(Some(&NSColor::systemOrangeColor()));
            s.daemon_status
                .setStringValue(&NSString::from_str("Not running"));
            s.daemon_btn.setHidden(false);
            s.daemon_btn.setEnabled(!s.starting_daemon.get());
        }
    }

    fn show_demo_error(&self, msg: &str) {
        let s = self.ivars();
        s.showing_error.set(true);
        s.demo_status.setTextColor(Some(&NSColor::systemRedColor()));
        s.demo_status.setStringValue(&NSString::from_str(msg));
    }

    fn poll(&self) {
        let s = self.ivars();
        if let Some(done) = s.download_done.lock().ok().and_then(|mut g| g.take()) {
            s.downloading.set(None);
            self.refresh_model_popup();
            match done.result {
                Ok(()) => {
                    if let Some(idx) = MODELS.iter().position(|m| m.id == done.model_id) {
                        s.selected_model.set(idx);
                        s.model_popup.selectItemAtIndex(idx as NSInteger);
                        let m = &MODELS[idx];
                        let voice = {
                            let mut cfg = s.cfg.borrow_mut();
                            let v = apply_model_selection(&mut cfg, m);
                            if let Err(e) = cfg.save() {
                                self.show_demo_error(&format!("Cannot save config: {e:#}"));
                            }
                            v
                        };
                        *s.selected_voice.borrow_mut() = Some(voice);
                        self.refresh_model_details();
                        self.rebuild_voice_table(true);
                        self.play_current_demo();
                    }
                }
                Err(err) => {
                    self.refresh_model_details();
                    s.install_status
                        .setTextColor(Some(&NSColor::systemRedColor()));
                    s.install_status.setStringValue(&NSString::from_str(&err));
                }
            }
        }

        if let Some(res) = s.daemon_done.lock().ok().and_then(|mut g| g.take()) {
            s.starting_daemon.set(false);
            match res {
                Ok(()) => self.refresh_daemon_status(),
                Err(err) => {
                    self.refresh_daemon_status();
                    self.show_demo_error(&err);
                }
            }
        }

        if s.window.isVisible() {
            self.refresh_live_state();
        }
    }

    fn refresh_live_state(&self) {
        let s = self.ivars();
        if let Some(err) = s.shared.take_error() {
            self.show_demo_error(&err);
        }
        let talking = s.shared.is_talking();
        if s.last_talking.replace(Some(talking)) != Some(talking) {
            s.stop_btn.setEnabled(talking);
            if talking && !s.showing_error.get() {
                s.demo_status
                    .setTextColor(Some(&NSColor::secondaryLabelColor()));
                s.demo_status
                    .setStringValue(&NSString::from_str("Speaking…"));
            } else if !talking
                && !s.showing_error.get()
                && store::is_installed(self.current_model())
            {
                s.demo_status.setStringValue(&NSString::from_str(""));
            }
        }

        let trusted = mac::accessibility_trusted();
        if s.last_access.replace(Some(trusted)) != Some(trusted) {
            if trusted {
                s.access_status
                    .setTextColor(Some(&NSColor::systemGreenColor()));
                s.access_status
                    .setStringValue(&NSString::from_str("Granted"));
            } else {
                s.access_status
                    .setTextColor(Some(&NSColor::systemOrangeColor()));
                s.access_status
                    .setStringValue(&NSString::from_str("Not granted"));
            }
        }
    }

    fn show(&self) {
        self.sync_from_disk();
        let window = &self.ivars().window;
        window.makeKeyAndOrderFront(None);
        window.orderFrontRegardless();
        NSApplication::sharedApplication(self.mtm()).activate();
        NSRunningApplication::currentApplication()
            .activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
    }
}

/// Owns the native Setup window and its AppKit controller.
pub struct SetupWindow {
    controller: Retained<Controller>,
}

impl Drop for SetupWindow {
    fn drop(&mut self) {
        let s = self.controller.ivars();
        unsafe {
            s.voice_table.setDataSource(None);
            s.voice_table.setDelegate(None);
        }
        s.window.setDelegate(None);
    }
}

impl SetupWindow {
    pub fn new(mtm: MainThreadMarker, shared: Arc<Shared>, daemon_mode: bool) -> Self {
        install_standard_menu(mtm, !daemon_mode);
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIN_W, WIN_H)),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("vox Setup"));
        // Keep the window alive when closed so `Setup…` can reopen it without crashing.
        unsafe { window.setReleasedWhenClosed(false) };
        window.center();

        let root = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIN_W, WIN_H)),
        );

        let section_font = NSFont::boldSystemFontOfSize(13.0);
        let small_font = NSFont::systemFontOfSize(11.5);
        let body_font = NSFont::systemFontOfSize(12.5);
        let mono_font =
            unsafe { NSFont::monospacedDigitSystemFontOfSize_weight(12.5, NSFontWeightMedium) };

        let add_label =
            |text: &str, frame: NSRect, font: &NSFont, color: Option<Retained<NSColor>>| {
                let lbl = NSTextField::labelWithString(&NSString::from_str(text), mtm);
                lbl.setFrame(frame);
                lbl.setFont(Some(font));
                if let Some(c) = color {
                    lbl.setTextColor(Some(&c));
                }
                root.addSubview(&lbl);
                lbl
            };

        // --- Model section ---
        let _ = add_label("Model", rect(PAD, 18.0, INNER_W, 18.0), &section_font, None);

        let model_popup = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            rect(PAD, 40.0, INNER_W, 26.0),
            false,
        );
        root.addSubview(&model_popup);

        let model_about = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
        model_about.setFrame(rect(PAD, 70.0, INNER_W, 24.0));
        model_about.setFont(Some(&small_font));
        model_about.setTextColor(Some(&NSColor::secondaryLabelColor()));
        root.addSubview(&model_about);

        let install_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Install"),
                None,
                Some(sel!(installModel:)),
                mtm,
            )
        };
        install_btn.setBezelStyle(NSBezelStyle::Push);
        install_btn.setFrame(rect(PAD, 96.0, 195.0, 26.0));
        root.addSubview(&install_btn);

        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            rect(PAD, 101.0, 16.0, 16.0),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setIndeterminate(true);
        spinner.setDisplayedWhenStopped(false);
        root.addSubview(&spinner);

        let install_status = add_label(
            "",
            rect(PAD + 24.0, 100.0, INNER_W - 24.0, 18.0),
            &small_font,
            Some(NSColor::secondaryLabelColor()),
        );

        let sep1 = NSBox::initWithFrame(NSBox::alloc(mtm), rect(PAD, 132.0, INNER_W, 1.0));
        sep1.setBoxType(NSBoxType::Separator);
        root.addSubview(&sep1);

        // --- Voice section ---
        let _ = add_label("Voice", rect(PAD, 144.0, 140.0, 18.0), &section_font, None);
        let hint = add_label(
            "Click or ↑↓ to hear a demo",
            rect(PAD + 140.0, 146.0, INNER_W - 140.0, 16.0),
            &small_font,
            Some(NSColor::secondaryLabelColor()),
        );
        hint.setAlignment(NSTextAlignment::Right);

        let search_field = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            rect(PAD, 168.0, INNER_W, 24.0),
        );
        search_field.setPlaceholderString(Some(&NSString::from_str("Filter voices…")));
        search_field.setSendsSearchStringImmediately(true);
        root.addSubview(&search_field);

        let scroll =
            NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(PAD, 204.0, INNER_W, 186.0));
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);
        scroll.setBorderType(NSBorderType::BezelBorder);

        let voice_table = NSTableView::initWithFrame(
            NSTableView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(INNER_W - 4.0, 184.0)),
        );
        let col = NSTableColumn::initWithIdentifier(
            NSTableColumn::alloc(mtm),
            &NSString::from_str("voice"),
        );
        col.setWidth(INNER_W - 20.0);
        col.setEditable(false);
        voice_table.addTableColumn(&col);
        voice_table.setHeaderView(None);
        voice_table.setRowHeight(26.0);
        voice_table.setUsesAlternatingRowBackgroundColors(true);
        voice_table.setAllowsMultipleSelection(false);
        voice_table.setAllowsColumnSelection(false);
        scroll.setDocumentView(Some(&voice_table));
        root.addSubview(&scroll);

        let replay_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Replay Demo"),
                None,
                Some(sel!(replayDemo:)),
                mtm,
            )
        };
        replay_btn.setBezelStyle(NSBezelStyle::Push);
        replay_btn.setFrame(rect(PAD, 404.0, 114.0, 26.0));
        root.addSubview(&replay_btn);

        let stop_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Stop"),
                None,
                Some(sel!(stopDemo:)),
                mtm,
            )
        };
        stop_btn.setBezelStyle(NSBezelStyle::Push);
        stop_btn.setFrame(rect(PAD + 122.0, 404.0, 68.0, 26.0));
        stop_btn.setEnabled(false);
        root.addSubview(&stop_btn);

        let demo_status = add_label(
            "",
            rect(PAD + 198.0, 408.0, INNER_W - 198.0, 18.0),
            &small_font,
            Some(NSColor::secondaryLabelColor()),
        );
        demo_status.setAlignment(NSTextAlignment::Right);

        // --- Speed section ---
        let _ = add_label("Speed", rect(PAD, 442.0, 160.0, 18.0), &section_font, None);
        let speed_value = add_label(
            "1.00×",
            rect(WIN_W - PAD - 80.0, 442.0, 80.0, 18.0),
            &mono_font,
            None,
        );
        speed_value.setAlignment(NSTextAlignment::Right);

        let speed_slider = unsafe {
            NSSlider::sliderWithValue_minValue_maxValue_target_action(
                1.0,
                0.5,
                2.5,
                None,
                Some(sel!(speedChanged:)),
                mtm,
            )
        };
        speed_slider.setContinuous(true);
        speed_slider.setFrame(rect(PAD, 466.0, INNER_W - 76.0, 22.0));
        root.addSubview(&speed_slider);

        let reset_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Reset"),
                None,
                Some(sel!(resetSpeed:)),
                mtm,
            )
        };
        reset_btn.setBezelStyle(NSBezelStyle::Push);
        reset_btn.setFrame(rect(WIN_W - PAD - 68.0, 464.0, 68.0, 26.0));
        root.addSubview(&reset_btn);

        let sep2 = NSBox::initWithFrame(NSBox::alloc(mtm), rect(PAD, 498.0, INNER_W, 1.0));
        sep2.setBoxType(NSBoxType::Separator);
        root.addSubview(&sep2);

        // --- Setup status section ---
        let _ = add_label("Daemon:", rect(PAD, 510.0, 92.0, 18.0), &body_font, None);
        let daemon_status = add_label(
            "",
            rect(PAD + 94.0, 510.0, 180.0, 18.0),
            &body_font,
            Some(NSColor::secondaryLabelColor()),
        );
        let daemon_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Start Daemon"),
                None,
                Some(sel!(startDaemon:)),
                mtm,
            )
        };
        daemon_btn.setBezelStyle(NSBezelStyle::Push);
        daemon_btn.setFrame(rect(WIN_W - PAD - 122.0, 506.0, 122.0, 24.0));
        root.addSubview(&daemon_btn);

        let _ = add_label("Hotkeys:", rect(PAD, 535.0, 92.0, 18.0), &body_font, None);
        let hotkeys_label = add_label(
            "",
            rect(PAD + 94.0, 535.0, INNER_W - 94.0, 18.0),
            &body_font,
            Some(NSColor::secondaryLabelColor()),
        );

        let _ = add_label(
            "Accessibility:",
            rect(PAD, 560.0, 92.0, 18.0),
            &body_font,
            None,
        );
        let access_status = add_label(
            "",
            rect(PAD + 94.0, 560.0, 198.0, 18.0),
            &body_font,
            Some(NSColor::secondaryLabelColor()),
        );
        let access_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Open Settings…"),
                None,
                Some(sel!(openAccessibility:)),
                mtm,
            )
        };
        access_btn.setBezelStyle(NSBezelStyle::Push);
        access_btn.setFrame(rect(WIN_W - PAD - 122.0, 556.0, 122.0, 24.0));
        root.addSubview(&access_btn);

        window.setContentView(Some(&root));

        let controller = Controller::alloc(mtm).set_ivars(State {
            shared,
            daemon_mode,
            window: window.clone(),
            model_popup: model_popup.clone(),
            model_about,
            install_btn: install_btn.clone(),
            spinner,
            install_status,
            search_field: search_field.clone(),
            voice_table: voice_table.clone(),
            replay_btn: replay_btn.clone(),
            stop_btn: stop_btn.clone(),
            demo_status,
            speed_value,
            speed_slider: speed_slider.clone(),
            daemon_status,
            daemon_btn: daemon_btn.clone(),
            hotkeys_label,
            access_status,
            cfg: RefCell::new(Config::default()),
            selected_model: Cell::new(0),
            filtered_voices: RefCell::new(Vec::new()),
            selected_voice: RefCell::new(None),
            suppress_preview: Cell::new(false),
            last_selection_change: Cell::new(None),
            downloading: Cell::new(None),
            download_done: Arc::new(Mutex::new(None)),
            starting_daemon: Cell::new(false),
            daemon_done: Arc::new(Mutex::new(None)),
            last_talking: Cell::new(None),
            last_access: Cell::new(None),
            showing_error: Cell::new(false),
        });
        // SAFETY: plain NSObject initialiser.
        let controller: Retained<Controller> = unsafe { msg_send![super(controller), init] };

        // SAFETY: `controller` implements every action and protocol and outlives the controls.
        unsafe {
            let target: &AnyObject = &controller;
            model_popup.setTarget(Some(target));
            model_popup.setAction(Some(sel!(modelChanged:)));
            install_btn.setTarget(Some(target));
            search_field.setTarget(Some(target));
            search_field.setAction(Some(sel!(filterChanged:)));
            voice_table.setDataSource(Some(ProtocolObject::from_ref(&*controller)));
            voice_table.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            voice_table.setTarget(Some(target));
            voice_table.setAction(Some(sel!(voiceClicked:)));
            replay_btn.setTarget(Some(target));
            stop_btn.setTarget(Some(target));
            speed_slider.setTarget(Some(target));
            reset_btn.setTarget(Some(target));
            daemon_btn.setTarget(Some(target));
            access_btn.setTarget(Some(target));
        }
        window.setDelegate(Some(ProtocolObject::from_ref(&*controller)));

        Self { controller }
    }

    pub fn show(&self) {
        self.controller.show();
    }

    pub fn poll(&self) {
        self.controller.poll();
    }
}

/// Run the Setup window in-process when no daemon is running (`vox ui`).
pub fn run_standalone() -> Result<()> {
    let mtm =
        MainThreadMarker::new().ok_or_else(|| anyhow::anyhow!("UI must run on main thread"))?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);

    let cfg = Config::load().unwrap_or_default();
    let shared = daemon::start_local(cfg);
    let setup = SetupWindow::new(mtm, shared, false);
    app.finishLaunching();
    setup.show();

    let timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            POLL_SECONDS,
            &setup.controller,
            sel!(standaloneTick:),
            None,
            true,
        )
    };
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };

    app.run();
    drop(setup);
    Ok(())
}

/// Give the Setup window standard Cmd+C/V/X/A, Cmd+W (and Cmd+Q in standalone mode) shortcuts.
fn install_standard_menu(mtm: MainThreadMarker, allow_quit: bool) {
    let app = NSApplication::sharedApplication(mtm);
    if app.mainMenu().is_some() {
        return;
    }
    let main_menu = NSMenu::new(mtm);

    let item = |title: &str, action: Option<Sel>, key: &str| unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };

    let app_item = item("vox", None, "");
    let app_menu = NSMenu::new(mtm);
    if allow_quit {
        app_menu.addItem(&item("Quit vox", Some(sel!(terminate:)), "q"));
    }
    app_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_item);

    let edit_item = item("Edit", None, "");
    let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
    for (title, action, key) in [
        ("Cut", sel!(cut:), "x"),
        ("Copy", sel!(copy:), "c"),
        ("Paste", sel!(paste:), "v"),
        ("Select All", sel!(selectAll:), "a"),
    ] {
        edit_menu.addItem(&item(title, Some(action), key));
    }
    edit_item.setSubmenu(Some(&edit_menu));
    main_menu.addItem(&edit_item);

    let win_item = item("Window", None, "");
    let win_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Window"));
    win_menu.addItem(&item("Close", Some(sel!(performClose:)), "w"));
    win_item.setSubmenu(Some(&win_menu));
    main_menu.addItem(&win_item);

    app.setMainMenu(Some(&main_menu));
}

const POP_W: f64 = 304.0;
const POP_H: f64 = 392.0;
const POP_PAD: f64 = 14.0;
const POP_INNER_W: f64 = POP_W - POP_PAD * 2.0;

fn pop_rect(x: f64, top: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, POP_H - top - h), NSSize::new(w, h))
}

struct PopoverState {
    shared: Arc<Shared>,
    popover: Retained<NSPopover>,
    status_label: Retained<NSTextField>,
    play_stop_btn: Retained<NSButton>,
    model_seg: Retained<NSSegmentedControl>,
    search_field: Retained<NSSearchField>,
    install_btn: Retained<NSButton>,
    spinner: Retained<NSProgressIndicator>,
    install_status: Retained<NSTextField>,
    voice_table: Retained<NSTableView>,

    cfg: RefCell<Config>,
    selected_model: Cell<usize>,
    filtered_voices: RefCell<Vec<String>>,
    selected_voice: RefCell<Option<String>>,
    suppress_preview: Cell<bool>,
    last_selection_change: Cell<Option<Instant>>,
    downloading: Cell<Option<&'static str>>,
    download_done: Arc<Mutex<Option<DownloadResult>>>,
    last_talking: Cell<Option<bool>>,
    showing_error: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and `PopoverController` does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = PopoverState]
    struct PopoverController;

    unsafe impl NSObjectProtocol for PopoverController {}

    unsafe impl NSControlTextEditingDelegate for PopoverController {}

    unsafe impl NSTableViewDataSource for PopoverController {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table_view: &NSTableView) -> NSInteger {
            self.ivars().filtered_voices.borrow().len() as NSInteger
        }
    }

    unsafe impl NSTableViewDelegate for PopoverController {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            table_view: &NSTableView,
            _table_column: Option<&NSTableColumn>,
            row: NSInteger,
        ) -> Option<Retained<NSView>> {
            self.build_voice_row(table_view, row)
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, _notification: &NSNotification) {
            if self.ivars().suppress_preview.get() {
                return;
            }
            let row = self.ivars().voice_table.selectedRow();
            if row >= 0 {
                self.ivars().last_selection_change.set(Some(Instant::now()));
                self.select_voice_at_row(row as usize);
            }
        }
    }

    impl PopoverController {
        #[unsafe(method(modelChanged:))]
        fn model_changed(&self, _sender: Option<&AnyObject>) {
            let idx = self.ivars().model_seg.selectedSegment();
            if idx < 0 || idx as usize >= MODELS.len() {
                return;
            }
            self.on_model_picked(idx as usize);
        }

        #[unsafe(method(installModel:))]
        fn install_model(&self, _sender: Option<&AnyObject>) {
            self.start_install();
        }

        #[unsafe(method(filterChanged:))]
        fn filter_changed(&self, _sender: Option<&AnyObject>) {
            self.rebuild_voice_table(false);
        }

        #[unsafe(method(voiceClicked:))]
        fn voice_clicked(&self, _sender: Option<&AnyObject>) {
            if self
                .ivars()
                .last_selection_change
                .get()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(150))
            {
                return;
            }
            let row = self.ivars().voice_table.clickedRow();
            if row >= 0 {
                self.select_voice_at_row(row as usize);
            }
        }

        #[unsafe(method(playOrStop:))]
        fn play_or_stop(&self, _sender: Option<&AnyObject>) {
            if self.ivars().shared.is_talking() {
                self.ivars().shared.stop();
                self.refresh_live_state();
            } else {
                self.play_current_demo();
            }
        }

        #[unsafe(method(openSetup:))]
        fn open_setup(&self, _sender: Option<&AnyObject>) {
            self.ivars().popover.close();
            self.ivars().shared.request_ui();
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            self.ivars().popover.close();
            self.ivars().shared.quit();
        }
    }
);

impl PopoverController {
    fn build_voice_row(
        &self,
        table_view: &NSTableView,
        row: NSInteger,
    ) -> Option<Retained<NSView>> {
        let voices = self.ivars().filtered_voices.borrow();
        let voice = voices.get(usize::try_from(row).ok()?)?;
        let model = self.current_model();
        let text = voice_row_label(model, voice);
        let mtm = self.mtm();
        let ident = NSString::from_str("PopVoiceCell");
        let cell: Retained<NSTableCellView> = unsafe {
            table_view
                .makeViewWithIdentifier_owner(&ident, None)
                .and_then(|v| v.downcast::<NSTableCellView>().ok())
        }
        .unwrap_or_else(|| {
            let cell = NSTableCellView::initWithFrame(
                NSTableCellView::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(POP_INNER_W - 8.0, 26.0)),
            );
            cell.setIdentifier(Some(&ident));
            let field = NSTextField::labelWithString(&NSString::from_str(""), mtm);
            field.setFont(Some(&NSFont::systemFontOfSize(12.5)));
            field.setFrame(NSRect::new(
                NSPoint::new(6.0, 4.0),
                NSSize::new(POP_INNER_W - 22.0, 18.0),
            ));
            cell.addSubview(&field);
            // SAFETY: `field` is a subview of `cell` on the main thread.
            unsafe { cell.setTextField(Some(&field)) };
            cell
        });
        // SAFETY: reading back the `NSTextField` outlet set above.
        if let Some(field) = unsafe { cell.textField() } {
            field.setStringValue(&NSString::from_str(&text));
            let color = if store::is_installed(model) {
                NSColor::labelColor()
            } else {
                NSColor::secondaryLabelColor()
            };
            field.setTextColor(Some(&color));
        }
        Some(cell.into_super())
    }

    fn current_model(&self) -> &'static Model {
        let idx = self.ivars().selected_model.get().min(MODELS.len() - 1);
        &MODELS[idx]
    }

    fn current_voice_name(&self) -> String {
        let m = self.current_model();
        self.ivars()
            .selected_voice
            .borrow()
            .clone()
            .unwrap_or_else(|| m.default_voice().to_string())
    }

    fn sync_from_disk(&self) {
        let cfg = Config::load().unwrap_or_default();
        let model_idx = MODELS
            .iter()
            .position(|m| m.id == cfg.model)
            .unwrap_or_else(|| MODELS.iter().position(|m| m.id == "phonon").unwrap_or(0));
        let model = &MODELS[model_idx];
        let voice = cfg
            .voice
            .clone()
            .filter(|v| model.voice_index(v).is_ok())
            .unwrap_or_else(|| model.default_voice().to_string());

        *self.ivars().cfg.borrow_mut() = cfg;
        self.ivars().selected_model.set(model_idx);
        *self.ivars().selected_voice.borrow_mut() = Some(voice);
        self.ivars()
            .model_seg
            .setSelectedSegment(model_idx as NSInteger);
        self.ivars()
            .search_field
            .setStringValue(&NSString::from_str(""));
        self.ivars().showing_error.set(false);
        self.ivars().last_talking.set(None);

        self.refresh_model_bar();
        self.rebuild_voice_table(true);
        self.refresh_live_state();
    }

    fn refresh_model_bar(&self) {
        let s = self.ivars();
        let m = self.current_model();
        let installed = store::is_installed(m);
        let downloading = s.downloading.get();

        if let Some(dl_id) = downloading {
            s.search_field.setHidden(true);
            s.install_btn.setHidden(true);
            unsafe { s.spinner.startAnimation(None) };
            s.install_status.setHidden(false);
            s.install_status
                .setFrame(pop_rect(POP_PAD + 22.0, 79.0, POP_INNER_W - 22.0, 18.0));
            s.install_status
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.install_status
                .setStringValue(&NSString::from_str(&format!("Downloading {dl_id}…")));
        } else if installed {
            s.search_field.setHidden(false);
            s.install_btn.setHidden(true);
            unsafe { s.spinner.stopAnimation(None) };
            s.install_status.setHidden(true);
        } else {
            s.search_field.setHidden(true);
            s.install_btn.setHidden(false);
            s.install_btn.setEnabled(true);
            s.install_btn.setTitle(&NSString::from_str(&format!(
                "Install {} ({} MB)",
                m.id, m.size_mb
            )));
            unsafe { s.spinner.stopAnimation(None) };
            s.install_status.setHidden(false);
            s.install_status
                .setFrame(pop_rect(POP_PAD + 178.0, 79.0, POP_INNER_W - 178.0, 18.0));
            s.install_status
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.install_status
                .setStringValue(&NSString::from_str("Not installed"));
        }

        s.voice_table.setEnabled(installed);
        s.play_stop_btn
            .setEnabled(installed || s.shared.is_talking());
        self.update_header_summary();
    }

    fn update_header_summary(&self) {
        let s = self.ivars();
        if s.showing_error.get() {
            return;
        }
        if s.shared.is_talking() {
            s.status_label
                .setTextColor(Some(&NSColor::systemGreenColor()));
            s.status_label
                .setStringValue(&NSString::from_str("Speaking…"));
        } else {
            let summary = popover_header_summary(self.current_model(), &self.current_voice_name());
            s.status_label
                .setTextColor(Some(&NSColor::secondaryLabelColor()));
            s.status_label.setStringValue(&NSString::from_str(&summary));
        }
    }

    fn rebuild_voice_table(&self, scroll_to_selection: bool) {
        let s = self.ivars();
        let m = self.current_model();
        let query = s.search_field.stringValue().to_string();
        let all = m.voice_names();
        let filtered = filter_voices(m, &all, &query);
        let active = s.selected_voice.borrow().clone();
        let target_row = active
            .as_deref()
            .and_then(|v| filtered.iter().position(|item| item == v));

        *s.filtered_voices.borrow_mut() = filtered;
        s.suppress_preview.set(true);
        s.voice_table.reloadData();
        if let Some(row) = target_row {
            let idx = NSIndexSet::indexSetWithIndex(row);
            s.voice_table
                .selectRowIndexes_byExtendingSelection(&idx, false);
            if scroll_to_selection {
                s.voice_table.scrollRowToVisible(row as NSInteger);
            }
        }
        s.suppress_preview.set(false);
    }

    fn on_model_picked(&self, idx: usize) {
        let s = self.ivars();
        s.selected_model.set(idx);
        s.showing_error.set(false);
        let m = self.current_model();
        s.search_field.setStringValue(&NSString::from_str(""));

        if store::is_installed(m) {
            let voice = {
                let mut cfg = s.cfg.borrow_mut();
                let v = apply_model_selection(&mut cfg, m);
                if let Err(e) = cfg.save() {
                    self.show_error(&format!("{e:#}"));
                }
                v
            };
            *s.selected_voice.borrow_mut() = Some(voice);
            self.refresh_model_bar();
            self.rebuild_voice_table(true);
            self.play_current_demo();
        } else {
            *s.selected_voice.borrow_mut() = Some(m.default_voice().to_string());
            self.refresh_model_bar();
            self.rebuild_voice_table(true);
        }
    }

    fn select_voice_at_row(&self, row: usize) {
        let voice = {
            let list = self.ivars().filtered_voices.borrow();
            match list.get(row) {
                Some(v) => v.clone(),
                None => return,
            }
        };
        let m = self.current_model();
        if !store::is_installed(m) {
            return;
        }
        {
            let mut cfg = self.ivars().cfg.borrow_mut();
            if let Err(e) = apply_voice_selection(&mut cfg, m, &voice).and_then(|()| cfg.save()) {
                self.show_error(&format!("{e:#}"));
                return;
            }
        }
        *self.ivars().selected_voice.borrow_mut() = Some(voice);
        self.update_header_summary();
        self.play_current_demo();
    }

    fn play_current_demo(&self) {
        let s = self.ivars();
        let m = self.current_model();
        if !store::is_installed(m) {
            return;
        }
        let voice = self.current_voice_name();
        let speed = s.cfg.borrow().speed;
        let text = demo_text(m.id, &voice);
        s.showing_error.set(false);
        if let Err(e) = s
            .shared
            .say_with(text, Some(voice), Some(speed), Some(m.id.to_string()))
        {
            self.show_error(&format!("{e:#}"));
        } else {
            s.last_talking.set(None);
            self.refresh_live_state();
        }
    }

    fn start_install(&self) {
        let s = self.ivars();
        if s.downloading.get().is_some() {
            return;
        }
        let m = self.current_model();
        if store::is_installed(m) {
            return;
        }
        s.downloading.set(Some(m.id));
        s.showing_error.set(false);
        self.refresh_model_bar();
        let slot = s.download_done.clone();
        std::thread::spawn(move || {
            let result = store::install(m).map(|_| ()).map_err(|e| format!("{e:#}"));
            if let Ok(mut guard) = slot.lock() {
                *guard = Some(DownloadResult {
                    model_id: m.id,
                    result,
                });
            }
        });
    }

    fn show_error(&self, msg: &str) {
        let s = self.ivars();
        s.showing_error.set(true);
        s.status_label
            .setTextColor(Some(&NSColor::systemRedColor()));
        s.status_label.setStringValue(&NSString::from_str(msg));
    }

    fn poll(&self) {
        let s = self.ivars();
        if let Some(done) = s.download_done.lock().ok().and_then(|mut g| g.take()) {
            s.downloading.set(None);
            match done.result {
                Ok(()) => {
                    if let Some(idx) = MODELS.iter().position(|m| m.id == done.model_id) {
                        s.selected_model.set(idx);
                        s.model_seg.setSelectedSegment(idx as NSInteger);
                        let m = &MODELS[idx];
                        let voice = {
                            let mut cfg = s.cfg.borrow_mut();
                            let v = apply_model_selection(&mut cfg, m);
                            if let Err(e) = cfg.save() {
                                self.show_error(&format!("{e:#}"));
                            }
                            v
                        };
                        *s.selected_voice.borrow_mut() = Some(voice);
                        self.refresh_model_bar();
                        self.rebuild_voice_table(true);
                        self.play_current_demo();
                    }
                }
                Err(err) => {
                    self.refresh_model_bar();
                    self.show_error(&err);
                }
            }
        }

        if s.popover.isShown() {
            self.refresh_live_state();
        }
    }

    fn refresh_live_state(&self) {
        let s = self.ivars();
        if let Some(err) = s.shared.take_error() {
            self.show_error(&err);
        }
        let talking = s.shared.is_talking();
        if s.last_talking.replace(Some(talking)) != Some(talking) {
            let (symbol, tip) = if talking {
                ("stop.circle.fill", "Stop speaking")
            } else {
                ("play.circle", "Replay voice demo")
            };
            let tip_s = NSString::from_str(tip);
            let img = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(symbol),
                Some(&tip_s),
            );
            if let Some(img) = &img {
                img.setTemplate(true);
            }
            s.play_stop_btn.setImage(img.as_deref());
            s.play_stop_btn.setToolTip(Some(&tip_s));
            s.play_stop_btn
                .setEnabled(talking || store::is_installed(self.current_model()));
            self.update_header_summary();
        }
    }
}

/// Modern minimal frosted-glass popover attached directly to the macOS menu bar icon.
pub struct MenuPopover {
    controller: Retained<PopoverController>,
    _view_controller: Retained<NSViewController>,
}

impl Drop for MenuPopover {
    fn drop(&mut self) {
        let s = self.controller.ivars();
        unsafe {
            s.voice_table.setDataSource(None);
            s.voice_table.setDelegate(None);
        }
    }
}

impl MenuPopover {
    pub fn new(mtm: MainThreadMarker, shared: Arc<Shared>) -> Self {
        install_standard_menu(mtm, false);

        // Let NSPopover draw its own native frosted glass across both the arrow and body.
        let root = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(POP_W, POP_H)),
        );

        let title = NSTextField::labelWithString(&NSString::from_str("vox"), mtm);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(13.5)));
        title.setFrame(pop_rect(POP_PAD, 14.0, 34.0, 18.0));
        root.addSubview(&title);

        let status_label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        status_label.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        status_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        status_label.setFrame(pop_rect(POP_PAD + 34.0, 15.0, POP_INNER_W - 62.0, 16.0));
        root.addSubview(&status_label);

        let play_icon = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("play.circle"),
            Some(&NSString::from_str("Replay voice demo")),
        );
        if let Some(img) = &play_icon {
            img.setTemplate(true);
        }
        let play_stop_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(""),
                None,
                Some(sel!(playOrStop:)),
                mtm,
            )
        };
        play_stop_btn.setBordered(false);
        play_stop_btn.setImage(play_icon.as_deref());
        play_stop_btn.setFrame(pop_rect(POP_W - POP_PAD - 24.0, 11.0, 24.0, 24.0));
        root.addSubview(&play_stop_btn);

        let model_seg = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(mtm),
            pop_rect(POP_PAD, 42.0, POP_INNER_W, 26.0),
        );
        model_seg.setSegmentCount(MODELS.len() as NSInteger);
        for (i, m) in MODELS.iter().enumerate() {
            model_seg
                .setLabel_forSegment(&NSString::from_str(&model_short_label(m)), i as NSInteger);
        }
        model_seg.setTrackingMode(NSSegmentSwitchTracking::SelectOne);
        model_seg.setSegmentStyle(NSSegmentStyle::Automatic);
        model_seg.setSegmentDistribution(NSSegmentDistribution::FillEqually);
        root.addSubview(&model_seg);

        let search_field = NSSearchField::initWithFrame(
            NSSearchField::alloc(mtm),
            pop_rect(POP_PAD, 76.0, POP_INNER_W, 24.0),
        );
        search_field.setPlaceholderString(Some(&NSString::from_str("Filter voices…")));
        search_field.setSendsSearchStringImmediately(true);
        root.addSubview(&search_field);

        let install_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Install"),
                None,
                Some(sel!(installModel:)),
                mtm,
            )
        };
        install_btn.setBezelStyle(NSBezelStyle::Push);
        install_btn.setControlSize(NSControlSize::Small);
        install_btn.setFrame(pop_rect(POP_PAD, 76.0, 172.0, 24.0));
        install_btn.setHidden(true);
        root.addSubview(&install_btn);

        let spinner = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            pop_rect(POP_PAD, 80.0, 16.0, 16.0),
        );
        spinner.setStyle(NSProgressIndicatorStyle::Spinning);
        spinner.setControlSize(NSControlSize::Small);
        spinner.setIndeterminate(true);
        spinner.setDisplayedWhenStopped(false);
        root.addSubview(&spinner);

        let install_status = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        install_status.setFont(Some(&NSFont::systemFontOfSize(11.5)));
        install_status.setTextColor(Some(&NSColor::secondaryLabelColor()));
        install_status.setFrame(pop_rect(POP_PAD + 22.0, 79.0, POP_INNER_W - 22.0, 18.0));
        install_status.setHidden(true);
        root.addSubview(&install_status);

        // Inset table adds 10pt horizontal padding around rounded row pills, so expand the
        // scroll view by 10pt on each side to align the pill edges flush with the controls above.
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            pop_rect(POP_PAD - 10.0, 108.0, POP_INNER_W + 20.0, 224.0),
        );
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setHasVerticalScroller(true);
        scroll.setAutohidesScrollers(true);

        let voice_table = NSTableView::initWithFrame(
            NSTableView::alloc(mtm),
            NSRect::new(
                NSPoint::new(0.0, 0.0),
                NSSize::new(POP_INNER_W + 20.0, 224.0),
            ),
        );
        let col = NSTableColumn::initWithIdentifier(
            NSTableColumn::alloc(mtm),
            &NSString::from_str("pop_voice"),
        );
        col.setWidth(POP_INNER_W - 4.0);
        col.setEditable(false);
        voice_table.addTableColumn(&col);
        voice_table.setHeaderView(None);
        voice_table.setRowHeight(26.0);
        voice_table.setStyle(NSTableViewStyle::Inset);
        voice_table.setBackgroundColor(&NSColor::clearColor());
        voice_table.setUsesAlternatingRowBackgroundColors(false);
        voice_table.setAllowsMultipleSelection(false);
        voice_table.setAllowsColumnSelection(false);
        scroll.setDocumentView(Some(&voice_table));
        root.addSubview(&scroll);

        let sep = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            pop_rect(POP_PAD, 340.0, POP_INNER_W, 1.0),
        );
        sep.setBoxType(NSBoxType::Separator);
        root.addSubview(&sep);

        let gear = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("gearshape"),
            Some(&NSString::from_str("Setup")),
        );
        if let Some(img) = &gear {
            img.setTemplate(true);
        }
        let setup_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Setup…"),
                None,
                Some(sel!(openSetup:)),
                mtm,
            )
        };
        setup_btn.setBordered(false);
        setup_btn.setImage(gear.as_deref());
        setup_btn.setImagePosition(NSCellImagePosition::ImageLeft);
        setup_btn.setImageHugsTitle(true);
        setup_btn.setAlignment(NSTextAlignment::Left);
        setup_btn.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        setup_btn.setFrame(pop_rect(POP_PAD, 350.0, 96.0, 26.0));
        root.addSubview(&setup_btn);

        let quit_btn = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Quit"),
                None,
                Some(sel!(quit:)),
                mtm,
            )
        };
        quit_btn.setBordered(false);
        quit_btn.setAlignment(NSTextAlignment::Right);
        quit_btn.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        quit_btn.setFrame(pop_rect(POP_W - POP_PAD - 44.0, 350.0, 44.0, 26.0));
        root.addSubview(&quit_btn);

        let view_controller = NSViewController::new(mtm);
        view_controller.setView(&root);

        let popover = NSPopover::new(mtm);
        popover.setBehavior(NSPopoverBehavior::Transient);
        popover.setAnimates(true);
        popover.setContentSize(NSSize::new(POP_W, POP_H));
        popover.setContentViewController(Some(&view_controller));

        let controller = PopoverController::alloc(mtm).set_ivars(PopoverState {
            shared,
            popover: popover.clone(),
            status_label,
            play_stop_btn: play_stop_btn.clone(),
            model_seg: model_seg.clone(),
            search_field: search_field.clone(),
            install_btn: install_btn.clone(),
            spinner,
            install_status,
            voice_table: voice_table.clone(),
            cfg: RefCell::new(Config::default()),
            selected_model: Cell::new(0),
            filtered_voices: RefCell::new(Vec::new()),
            selected_voice: RefCell::new(None),
            suppress_preview: Cell::new(false),
            last_selection_change: Cell::new(None),
            downloading: Cell::new(None),
            download_done: Arc::new(Mutex::new(None)),
            last_talking: Cell::new(None),
            showing_error: Cell::new(false),
        });
        // SAFETY: plain NSObject initialiser.
        let controller: Retained<PopoverController> = unsafe { msg_send![super(controller), init] };

        // SAFETY: `controller` implements every action and protocol and outlives the controls.
        unsafe {
            let target: &AnyObject = &controller;
            play_stop_btn.setTarget(Some(target));
            model_seg.setTarget(Some(target));
            model_seg.setAction(Some(sel!(modelChanged:)));
            search_field.setTarget(Some(target));
            search_field.setAction(Some(sel!(filterChanged:)));
            install_btn.setTarget(Some(target));
            voice_table.setDataSource(Some(ProtocolObject::from_ref(&*controller)));
            voice_table.setDelegate(Some(ProtocolObject::from_ref(&*controller)));
            voice_table.setTarget(Some(target));
            voice_table.setAction(Some(sel!(voiceClicked:)));
            setup_btn.setTarget(Some(target));
            quit_btn.setTarget(Some(target));
        }

        Self {
            controller,
            _view_controller: view_controller,
        }
    }

    pub fn toggle(&self, anchor: &NSView) {
        let popover = &self.controller.ivars().popover;
        if popover.isShown() {
            popover.close();
            return;
        }
        self.controller.sync_from_disk();
        NSApplication::sharedApplication(self.controller.mtm()).activate();
        NSRunningApplication::currentApplication()
            .activateWithOptions(NSApplicationActivationOptions::ActivateAllWindows);
        popover.showRelativeToRect_ofView_preferredEdge(anchor.bounds(), anchor, NSRectEdge::MinY);
    }

    pub fn close(&self) {
        let popover = &self.controller.ivars().popover;
        if popover.isShown() {
            popover.close();
        }
    }

    pub fn poll(&self) {
        self.controller.poll();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;

    #[test]
    fn demo_text_matches_english_names_numbers_and_kokoro_languages() {
        assert_eq!(
            demo_text("phonon", "Trevor"),
            "Hi, I'm Trevor. This is how I sound on your Mac."
        );
        assert_eq!(
            demo_text("phonon", "default"),
            "Hello. This is a preview of this voice on your Mac."
        );
        assert_eq!(
            demo_text("supertonic", "3"),
            "Hello. This is a preview of this voice on your Mac."
        );
        assert_eq!(
            demo_text("kokoro", "af_bella"),
            "Hi, I'm Bella. This is how I sound on your Mac."
        );
        assert!(demo_text("kokoro", "ff_siwis").contains("Bonjour"));
        assert!(demo_text("kokoro", "ef_dora").contains("Hola"));
        assert!(demo_text("kokoro", "if_sara").contains("Ciao"));
        assert!(demo_text("kokoro", "pf_dora").contains("Olá"));
        assert!(demo_text("kokoro", "hf_alpha").contains("नमस्ते"));
        assert!(demo_text("kokoro", "jf_alpha").contains("こんにちは"));
        assert!(demo_text("kokoro", "zf_xiaobei").contains("你好"));
    }

    #[test]
    fn voice_row_label_avoids_duplicate_default_and_shows_kokoro_language() {
        let phonon = catalog::find("phonon").unwrap();
        let kokoro = catalog::find("kokoro").unwrap();
        assert_eq!(voice_row_label(phonon, "default"), "default");
        assert_eq!(voice_row_label(phonon, "Trevor"), "Trevor");
        assert_eq!(
            voice_row_label(kokoro, "af_heart"),
            "af_heart  ·  US English  (default)"
        );
        assert_eq!(voice_row_label(kokoro, "ff_siwis"), "ff_siwis  ·  French");
    }

    #[test]
    fn filter_voices_matches_name_and_kokoro_language() {
        let kokoro = catalog::find("kokoro").unwrap();
        let all = kokoro.voice_names();
        assert_eq!(filter_voices(kokoro, &all, "").len(), 54);
        assert_eq!(filter_voices(kokoro, &all, "french"), vec!["ff_siwis"]);
        assert_eq!(
            filter_voices(kokoro, &all, "BELLA"),
            vec!["af_bella", "bf_isabella"]
        );
        assert!(filter_voices(kokoro, &all, "nonexistent").is_empty());
    }

    #[test]
    fn snap_speed_rounds_and_clamps_within_valid_range() {
        assert_eq!(snap_speed(1.02), 1.0);
        assert_eq!(snap_speed(1.13), 1.15);
        assert_eq!(snap_speed(0.1), 0.5);
        assert_eq!(snap_speed(5.0), 2.5);
        assert!(Config::check_speed(snap_speed(1.37)).is_ok());
    }

    #[test]
    fn model_and_voice_selection_update_config_safely() {
        let phonon = catalog::find("phonon").unwrap();
        let kokoro = catalog::find("kokoro").unwrap();
        let mut cfg = Config {
            model: "phonon".into(),
            voice: Some("Trevor".into()),
            ..Config::default()
        };
        assert_eq!(apply_model_selection(&mut cfg, phonon), "Trevor");
        assert_eq!(apply_model_selection(&mut cfg, kokoro), "af_heart");
        assert_eq!(cfg.model, "kokoro");
        assert_eq!(cfg.voice, None);

        apply_voice_selection(&mut cfg, kokoro, "af_bella").unwrap();
        assert_eq!(cfg.voice.as_deref(), Some("af_bella"));
        assert!(apply_voice_selection(&mut cfg, kokoro, "nope").is_err());
    }

    #[test]
    fn format_hotkeys_shows_off_when_empty() {
        let mut cfg = Config::default();
        assert_eq!(
            format_hotkeys(&cfg),
            "Speak: ctrl+alt+s  ·  Stop: ctrl+alt+x"
        );
        cfg.hotkey_stop = "".into();
        assert_eq!(format_hotkeys(&cfg), "Speak: ctrl+alt+s  ·  Stop: off");
    }

    #[test]
    fn model_short_label_and_popover_summary_format_cleanly() {
        let phonon = catalog::find("phonon").unwrap();
        let kokoro = catalog::find("kokoro").unwrap();
        assert_eq!(model_short_label(phonon), "Phonon");
        assert_eq!(model_short_label(kokoro), "Kokoro");
        assert_eq!(popover_header_summary(phonon, "Zoey"), "Phonon · Zoey");
    }
}
