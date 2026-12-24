//! The menu bar icon: shows when vox is talking, and offers Stop and Quit.

use std::cell::Cell;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem};
use objc2_foundation::{NSObject, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer};

use crate::daemon::Shared;

/// How often the icon follows the speech state.
const POLL_SECONDS: f64 = 0.15;

struct State {
    shared: Arc<Shared>,
    item: Retained<NSStatusItem>,
    status: Retained<NSMenuItem>,
    stop: Retained<NSMenuItem>,
    shown: Cell<Option<bool>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing rules, and `Target` does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = State]
    struct Target;

    impl Target {
        #[unsafe(method(tick:))]
        fn tick(&self, _timer: &NSTimer) {
            self.refresh();
        }

        #[unsafe(method(stopSpeaking:))]
        fn stop_speaking(&self, _sender: Option<&AnyObject>) {
            self.ivars().shared.stop();
            self.refresh();
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _sender: Option<&AnyObject>) {
            // Exit status 0, so launchd does not start the daemon again before the next login.
            self.ivars().shared.quit();
        }
    }
);

impl Target {
    fn refresh(&self) {
        let state = self.ivars();
        let talking = state.shared.is_talking();
        if state.shown.replace(Some(talking)) == Some(talking) {
            return;
        }
        let (symbol, label) = if talking {
            ("speaker.wave.3.fill", "vox is speaking")
        } else {
            ("waveform", "vox is idle")
        };
        let mtm = self.mtm();
        if let Some(button) = state.item.button(mtm) {
            let label = NSString::from_str(label);
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(symbol),
                Some(&label),
            );
            match &image {
                // A template image follows the light or dark menu bar.
                Some(image) => image.setTemplate(true),
                None => button.setTitle(&NSString::from_str("vox")),
            }
            button.setImage(image.as_deref());
            button.setToolTip(Some(&label));
        }
        state.status.setTitle(&NSString::from_str(label));
        state.stop.setEnabled(talking);
    }
}

/// Owns the status item; dropping it removes the icon.
pub struct MenuBar {
    _target: Retained<Target>,
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Option<Sel>) -> Retained<NSMenuItem> {
    // SAFETY: the actions passed in are methods of `Target` that take one object argument.
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(""),
        )
    }
}

pub fn install(mtm: MainThreadMarker, shared: Arc<Shared>) -> MenuBar {
    // -1 is NSVariableStatusItemLength.
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);
    let menu = NSMenu::new(mtm);
    menu.setAutoenablesItems(false);
    let status = menu_item(mtm, "vox", None);
    status.setEnabled(false);
    let stop = menu_item(mtm, "Stop Speaking", Some(sel!(stopSpeaking:)));
    let quit = menu_item(mtm, "Quit vox", Some(sel!(quit:)));
    for entry in [&status, &NSMenuItem::separatorItem(mtm), &stop, &quit] {
        menu.addItem(entry);
    }
    item.setMenu(Some(&menu));

    let target = Target::alloc(mtm).set_ivars(State {
        shared,
        item,
        status,
        stop: stop.clone(),
        shown: Cell::new(None),
    });
    // SAFETY: plain NSObject initialiser.
    let target: Retained<Target> = unsafe { msg_send![super(target), init] };
    // SAFETY: `target` implements both actions and outlives the menu (held by `MenuBar`).
    unsafe {
        stop.setTarget(Some(&target));
        quit.setTarget(Some(&target));
    }
    // SAFETY: `target` implements `tick:`; the timer retains it.
    let timer = unsafe {
        NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            POLL_SECONDS,
            &target,
            sel!(tick:),
            None,
            true,
        )
    };
    // Common modes, so the icon also updates while the menu is open.
    // SAFETY: AppKit's constant mode.
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    target.refresh();
    MenuBar { _target: target }
}
