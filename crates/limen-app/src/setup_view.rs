//! Transient native first-use UI; never reserves space beside the guest.
use limen_app::setup_control::SetupProgress;
use objc2::{MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSBox, NSBoxType, NSButton, NSColor, NSFont, NSProgressIndicator, NSProgressIndicatorStyle,
    NSTextField, NSTitlePosition, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize, NSString};
use std::{
    cell::{Cell, RefCell},
    time::Instant,
};

const WIDTH: f64 = 520.0;
const HEIGHT: f64 = 280.0;

pub(super) struct SetupView {
    pub view: Retained<NSBox>,
    pub action: Retained<NSButton>,
    pub details: Retained<NSButton>,
    report: RefCell<String>,
    title: Retained<NSTextField>,
    detail: Retained<NSTextField>,
    status: Retained<NSTextField>,
    progress: Retained<NSProgressIndicator>,
    started: Cell<Option<Instant>>,
    current_status: RefCell<String>,
}

impl SetupView {
    pub fn new(mtm: MainThreadMarker) -> Self {
        let view = NSBox::initWithFrame(
            NSBox::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, HEIGHT)),
        );
        view.setBoxType(NSBoxType::Custom);
        view.setTitlePosition(NSTitlePosition::NoTitle);
        view.setBorderWidth(0.5);
        view.setBorderColor(&NSColor::separatorColor());
        view.setFillColor(&NSColor::windowBackgroundColor());
        view.setCornerRadius(14.0);
        view.setContentViewMargins(NSSize::ZERO);
        let content = view
            .contentView()
            .expect("native setup card has a content view");
        let title = label(&content, mtm, "Welcome to Limen", 222.0, 32.0, 23.0, false);
        let detail = label(
            &content,
            mtm,
            "Limen will set up everything it needs to run your Windows apps. This only happens once.",
            154.0,
            52.0,
            13.0,
            true,
        );
        let status = label(&content, mtm, "", 106.0, 42.0, 12.0, true);
        status.setSelectable(true);
        let progress = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(mtm),
            NSRect::new(NSPoint::new(28.0, 88.0), NSSize::new(WIDTH - 56.0, 16.0)),
        );
        progress.setStyle(NSProgressIndicatorStyle::Bar);
        progress.setMinValue(0.0);
        progress.setMaxValue(1.0);
        content.addSubview(&progress);
        let action = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::new(WIDTH - 136.0, 27.0), NSSize::new(108.0, 30.0)),
        );
        action.setTitle(&NSString::from_str("Cancel"));
        content.addSubview(&action);
        let details = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::new(28.0, 27.0), NSSize::new(108.0, 30.0)),
        );
        details.setTitle(&NSString::from_str("Details…"));
        details.setHidden(true);
        content.addSubview(&details);
        view.setHidden(true);
        Self {
            view,
            action,
            details,
            report: RefCell::new(String::new()),
            title,
            detail,
            status,
            progress,
            started: Cell::new(None),
            current_status: RefCell::new(String::new()),
        }
    }

    pub fn layout(&self, bounds: NSRect) {
        self.view.setFrameOrigin(NSPoint::new(
            bounds.origin.x + (bounds.size.width - WIDTH) / 2.0,
            bounds.origin.y + (bounds.size.height - HEIGHT) / 2.0,
        ));
    }

    #[allow(clippy::cast_precision_loss)] // UI ratios, not stored byte counts.
    pub fn show_progress(&self, value: &SetupProgress) {
        self.started
            .set(Some(self.started.get().unwrap_or_else(Instant::now)));
        self.view.setHidden(false);
        self.details.setHidden(true);
        let updating = matches!(
            value,
            SetupProgress::MigratingMachine { .. } | SetupProgress::UpdatingMachine { .. }
        );
        self.title.setStringValue(&NSString::from_str(if updating {
            "Updating Limen…"
        } else {
            "Setting up Limen…"
        }));
        self.detail.setStringValue(&NSString::from_str(if updating {
            "Your apps and saves stay as they are. If the update is interrupted, Limen safely undoes it and tries again."
        } else {
            "Limen will set up everything it needs to run your Windows apps. This only happens once."
        }));
        *self.current_status.borrow_mut() = value.message();
        self.tick();
        self.progress.setHidden(false);
        self.action.setTitle(&NSString::from_str("Cancel"));
        self.action
            .setEnabled(!matches!(value, SetupProgress::Cancelling));
        // SAFETY: animation is driven on AppKit's main thread, without a sender.
        unsafe {
            match value {
                SetupProgress::Downloading { received, total }
                | SetupProgress::UpdatingMachine {
                    completed: received,
                    total,
                    ..
                } if *total > 0 => {
                    self.progress.stopAnimation(None);
                    self.progress.setIndeterminate(false);
                    self.progress
                        .setDoubleValue((*received as f64 / *total as f64).clamp(0.0, 1.0));
                }
                _ => {
                    self.progress.setIndeterminate(true);
                    self.progress.startAnimation(None);
                }
            }
        }
    }

    pub fn tick(&self) {
        if let Some(started) = self.started.get() {
            let seconds = started.elapsed().as_secs();
            self.status.setStringValue(&NSString::from_str(&format!(
                "{}\n{}:{:02} elapsed",
                self.current_status.borrow(),
                seconds / 60,
                seconds % 60
            )));
        }
    }

    pub fn show_problem(&self, message: &str, cancelled: bool) {
        self.started.set(None);
        self.view.setHidden(false);
        self.title.setStringValue(&NSString::from_str(if cancelled {
            "Setup Paused"
        } else {
            "Setup Couldn’t Finish"
        }));
        self.detail.setStringValue(&NSString::from_str(if cancelled {
            "Your progress is saved. Choose Resume to continue where you left off."
        } else {
            "Your progress so far is saved. Choose Try Again, or Details… to see what went wrong."
        }));
        message.clone_into(&mut self.report.borrow_mut());
        self.details.setHidden(false);
        self.status.setStringValue(&NSString::from_str(""));
        // SAFETY: main-thread animation stop with no sender.
        unsafe {
            self.progress.stopAnimation(None);
        }
        self.progress.setHidden(true);
        self.action.setEnabled(true);
        self.action.setTitle(&NSString::from_str(if cancelled {
            "Resume"
        } else {
            "Try Again"
        }));
    }

    pub fn show_complete(&self) {
        self.started.set(None);
        self.view.setHidden(false);
        self.title
            .setStringValue(&NSString::from_str("Limen is ready"));
        self.detail.setStringValue(&NSString::from_str(
            "Choose Start to open the desktop and play.",
        ));
        self.status.setStringValue(&NSString::from_str(""));
        self.details.setHidden(true);
        // SAFETY: main-thread animation stop with no sender.
        unsafe {
            self.progress.stopAnimation(None);
        }
        self.progress.setHidden(true);
        self.action.setEnabled(true);
        self.action.setTitle(&NSString::from_str("Start"));
    }

    pub fn hide(&self) {
        self.started.set(None);
        // SAFETY: main-thread animation stop with no sender.
        unsafe {
            self.progress.stopAnimation(None);
        }
        self.view.setHidden(true);
    }

    pub fn report(&self) -> String {
        self.report.borrow().clone()
    }
}

fn label(
    parent: &NSView,
    mtm: MainThreadMarker,
    text: &str,
    y: f64,
    height: f64,
    size: f64,
    secondary: bool,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFrame(NSRect::new(
        NSPoint::new(28.0, y),
        NSSize::new(WIDTH - 56.0, height),
    ));
    let font = if size >= 20.0 {
        NSFont::boldSystemFontOfSize(size)
    } else {
        NSFont::systemFontOfSize(size)
    };
    let color = if secondary {
        NSColor::secondaryLabelColor()
    } else {
        NSColor::labelColor()
    };
    label.setFont(Some(&font));
    label.setTextColor(Some(&color));
    parent.addSubview(&label);
    label
}
