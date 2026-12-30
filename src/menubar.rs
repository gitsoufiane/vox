//! The menu bar icon: shows when vox is talking, and opens a minimal native
//! popover for model + voice selection (with live demos), Setup…, and Quit.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{NSImage, NSStatusBar, NSStatusItem};
use objc2_foundation::{NSObject, NSRunLoop, NSRunLoopCommonModes, NSString, NSTimer};

use crate::daemon::Shared;
use crate::ui::{MenuPopover, SetupWindow};

/// How often the icon follows the speech state.
const POLL_SECONDS: f64 = 0.15;

struct State {
    shared: Arc<Shared>,
    item: Retained<NSStatusItem>,
    shown: Cell<Option<bool>>,
    popover: RefCell<Option<MenuPopover>>,
    setup: RefCell<Option<SetupWindow>>,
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
            if self.ivars().shared.take_ui_request() {
                if let Some(pop) = self.ivars().popover.borrow().as_ref() {
                    pop.close();
                }
                self.open_setup_window();
            }
            if let Some(pop) = self.ivars().popover.borrow().as_ref() {
                pop.poll();
            }
            if let Some(setup) = self.ivars().setup.borrow().as_ref() {
                setup.poll();
            }
            self.refresh();
        }

        #[unsafe(method(togglePopover:))]
        fn toggle_popover(&self, _sender: Option<&AnyObject>) {
            let mtm = self.mtm();
            let state = self.ivars();
            let Some(button) = state.item.button(mtm) else {
                return;
            };
            let mut slot = state.popover.borrow_mut();
            let pop = slot.get_or_insert_with(|| MenuPopover::new(mtm, state.shared.clone()));
            pop.toggle(&button);
        }
    }
);

impl Target {
    fn open_setup_window(&self) {
        let state = self.ivars();
        let mut slot = state.setup.borrow_mut();
        let setup =
            slot.get_or_insert_with(|| SetupWindow::new(self.mtm(), state.shared.clone(), true));
        setup.show();
    }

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
    }
}

/// Owns the status item; dropping it removes the icon.
pub struct MenuBar {
    _target: Retained<Target>,
}

pub fn install(mtm: MainThreadMarker, shared: Arc<Shared>) -> MenuBar {
    // -1 is NSVariableStatusItemLength.
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(-1.0);

    let target = Target::alloc(mtm).set_ivars(State {
        shared,
        item: item.clone(),
        shown: Cell::new(None),
        popover: RefCell::new(None),
        setup: RefCell::new(None),
    });
    // SAFETY: plain NSObject initialiser.
    let target: Retained<Target> = unsafe { msg_send![super(target), init] };

    if let Some(button) = item.button(mtm) {
        // SAFETY: `target` implements `togglePopover:` and outlives `item` (held by `MenuBar`).
        unsafe {
            button.setTarget(Some(&target));
            button.setAction(Some(sel!(togglePopover:)));
        }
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
    // Common modes, so the icon also updates while the popover is open.
    // SAFETY: AppKit's constant mode.
    unsafe { NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    target.refresh();
    MenuBar { _target: target }
}
