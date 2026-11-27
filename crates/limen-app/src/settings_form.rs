//! Native Settings form layout. This module owns presentation only; values,
//! eligibility and persistence remain in `SettingsModel`.

use objc2::{MainThreadOnly, rc::Retained};
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBezelStyle, NSBorderType, NSBox, NSBoxType, NSButton, NSColor,
    NSFont, NSLineBreakMode, NSPopUpButton, NSScrollView, NSStepper, NSSwitch, NSTextAlignment,
    NSTextField, NSTitlePosition, NSView,
};
use objc2_foundation::{MainThreadMarker, NSPoint, NSRect, NSSize};
use std::cell::Cell;

const WIDTH: f64 = 640.0;
const MARGIN: f64 = 24.0;
const ROW_HEIGHT: f64 = 52.0;
const CARD_WIDTH: f64 = WIDTH - 2.0 * MARGIN;
const CONTROL_WIDTH: f64 = 250.0;
const CONTROL_X: f64 = CARD_WIDTH - 16.0 - CONTROL_WIDTH;

pub(super) struct ChoiceRow {
    pub picker: Retained<NSPopUpButton>,
    pub detail: Retained<NSTextField>,
    /// The visible control of an on/off row. Its hidden picker stays the
    /// source of truth for actions and refreshes.
    pub switch: Option<Retained<NSSwitch>>,
}

/// A typed size: a number, arrows that step it, and its unit.
pub(super) struct SizeRow {
    pub field: Retained<NSTextField>,
    pub stepper: Retained<NSStepper>,
    pub unit: Retained<NSPopUpButton>,
    pub detail: Retained<NSTextField>,
}

/// An on/off row's visible switch and the picker item that means "on".
pub(super) struct SettingsSwitch {
    pub switch: Retained<NSSwitch>,
    pub picker: Retained<NSPopUpButton>,
    pub on_index: isize,
}

impl SettingsSwitch {
    /// Mirror the picker's value, availability and explanation.
    pub fn sync(&self) {
        let on_enabled = self
            .picker
            .itemAtIndex(self.on_index)
            .is_none_or(|item| item.isEnabled());
        self.switch.setState(isize::from(
            self.picker.indexOfSelectedItem() == self.on_index,
        ));
        self.switch
            .setEnabled(self.picker.isEnabled() && on_enabled);
        let tip = self
            .picker
            .itemAtIndex(self.on_index)
            .filter(|item| !item.isEnabled())
            .and_then(|item| item.toolTip())
            .or_else(|| self.picker.toolTip());
        self.switch.setToolTip(tip.as_deref());
    }

    /// The picker index for the switch's current state.
    pub fn selected_index(&self) -> isize {
        if self.switch.state() == 1 {
            self.on_index
        } else {
            1 - self.on_index
        }
    }
}

/// A vertically scrollable native pane; no controls can overflow the window
/// when the shared catalogue grows or a smaller display is used.
pub(super) struct SettingsForm {
    pub view: Retained<NSScrollView>,
    document: Retained<NSView>,
    top: Cell<f64>,
    switches: std::cell::RefCell<Vec<SettingsSwitch>>,
    mtm: MainThreadMarker,
}

impl SettingsForm {
    pub fn section(&self, title: &str) {
        let label = self.note(title, 18.0);
        label.setFont(Some(&NSFont::boldSystemFontOfSize(13.0)));
        label.setTextColor(Some(&NSColor::labelColor()));
        // Keep a heading close to the card it names.
        self.top.set(self.top.get() + 8.0);
    }

    /// The on/off rows built so far, for the owner to keep and refresh.
    pub fn take_switches(&self) -> Vec<SettingsSwitch> {
        self.switches.take()
    }

    /// Remove unused space below the last row, keeping the first row at the top.
    pub fn finish(&self) {
        let spare = (self.top.get() - MARGIN).max(0.0);
        let height = self.document.frame().size.height;
        let shrink = spare.min((height - self.view.frame().size.height).max(0.0));
        self.document
            .setFrameSize(NSSize::new(WIDTH, height - shrink));
        for view in &self.document.subviews() {
            let mut origin = view.frame().origin;
            origin.y -= shrink;
            view.setFrameOrigin(origin);
        }
    }
    pub fn new(
        mtm: MainThreadMarker,
        frame: NSRect,
        height: f64,
        title: &str,
        subtitle: &str,
    ) -> Self {
        let height = height.max(frame.size.height);
        let document = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(WIDTH, height)),
        );
        let view = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        view.setBorderType(NSBorderType::NoBorder);
        view.setDrawsBackground(false);
        view.setHasVerticalScroller(true);
        view.setAutohidesScrollers(true);
        view.setDocumentView(Some(&document));
        view.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let form = Self {
            view,
            document,
            top: Cell::new(height - 82.0),
            switches: std::cell::RefCell::new(Vec::new()),
            mtm,
        };
        form.text(
            &form.document,
            title,
            NSRect::new(
                NSPoint::new(MARGIN, height - 39.0),
                NSSize::new(WIDTH - 2.0 * MARGIN, 24.0),
            ),
            17.0,
            false,
        );
        form.text(
            &form.document,
            subtitle,
            NSRect::new(
                NSPoint::new(MARGIN, height - 65.0),
                NSSize::new(WIDTH - 2.0 * MARGIN, 20.0),
            ),
            11.0,
            true,
        );
        form
    }

    pub fn group(&self, rows: u32) -> Retained<NSView> {
        let height = f64::from(rows) * ROW_HEIGHT;
        let bottom = self.reserve(height);
        let card = NSBox::initWithFrame(
            NSBox::alloc(self.mtm),
            NSRect::new(
                NSPoint::new(MARGIN, bottom),
                NSSize::new(WIDTH - 2.0 * MARGIN, height),
            ),
        );
        card.setBoxType(NSBoxType::Custom);
        card.setTitlePosition(NSTitlePosition::NoTitle);
        card.setBorderWidth(0.5);
        card.setBorderColor(&NSColor::separatorColor());
        card.setFillColor(&NSColor::controlBackgroundColor());
        card.setCornerRadius(10.0);
        card.setContentViewMargins(NSSize::ZERO);
        self.document.addSubview(&card);
        self.top.set(bottom - 16.0);
        card.contentView()
            .expect("a settings group has a content view")
    }

    pub fn choice(
        &self,
        group: &NSView,
        index: u32,
        label: &str,
        detail: &str,
        values: &[impl AsRef<str>],
    ) -> ChoiceRow {
        let (top, detail) = self.row(group, index, label, detail);
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm),
            NSRect::new(
                NSPoint::new(CONTROL_X, top - ROW_HEIGHT / 2.0 - 13.0),
                NSSize::new(CONTROL_WIDTH, 26.0),
            ),
            false,
        );
        picker.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        picker.setToolTip(Some(&objc2_foundation::NSString::from_str(&format!(
            "{label}. {}",
            detail.stringValue()
        ))));
        for value in values {
            picker.addItemWithTitle(&objc2_foundation::NSString::from_str(value.as_ref()));
        }
        group.addSubview(&picker);
        ChoiceRow {
            picker,
            detail,
            switch: None,
        }
    }

    /// An on/off row. `values` are the hidden picker's items and `on_index`
    /// is the one the switch's "on" position selects.
    pub fn toggle(
        &self,
        group: &NSView,
        index: u32,
        label: &str,
        detail: &str,
        values: &[impl AsRef<str>],
        on_index: isize,
    ) -> ChoiceRow {
        let mut row = self.choice(group, index, label, detail, values);
        row.picker.setHidden(true);
        let top = group.bounds().size.height - f64::from(index) * ROW_HEIGHT;
        let switch = NSSwitch::initWithFrame(
            NSSwitch::alloc(self.mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(10.0, 10.0)),
        );
        switch.setControlSize(objc2_app_kit::NSControlSize::Small);
        let size = switch.fittingSize();
        switch.setFrame(NSRect::new(
            NSPoint::new(
                // The small switch draws a few points inside its frame.
                CARD_WIDTH - 13.0 - size.width,
                top - ROW_HEIGHT / 2.0 - size.height / 2.0,
            ),
            size,
        ));
        group.addSubview(&switch);
        self.switches.borrow_mut().push(SettingsSwitch {
            switch: switch.clone(),
            picker: row.picker.clone(),
            on_index,
        });
        row.switch = Some(switch);
        row
    }

    /// A size the player types, with arrows and a unit menu, right-aligned like
    /// the other controls. The caller sets targets, actions and limits.
    pub fn size(
        &self,
        group: &NSView,
        index: u32,
        label: &str,
        detail: &str,
        units: &[&str],
    ) -> SizeRow {
        let (top, detail) = self.row(group, index, label, detail);
        let middle = top - ROW_HEIGHT / 2.0;
        let unit = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(72.0, 26.0)),
            false,
        );
        unit.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        for title in units {
            unit.addItemWithTitle(&objc2_foundation::NSString::from_str(title));
        }
        let right = CARD_WIDTH - 16.0 - 72.0;
        unit.setFrameOrigin(NSPoint::new(right, middle - 13.0));
        let stepper = NSStepper::initWithFrame(
            NSStepper::alloc(self.mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(10.0, 10.0)),
        );
        stepper.setAutorepeat(true);
        stepper.setValueWraps(false);
        let size = stepper.fittingSize();
        let right = right - 6.0 - size.width;
        stepper.setFrame(NSRect::new(
            NSPoint::new(right, middle - size.height / 2.0),
            size,
        ));
        let field = NSTextField::initWithFrame(
            NSTextField::alloc(self.mtm),
            NSRect::new(
                NSPoint::new(right - 2.0 - 84.0, middle - 11.0),
                NSSize::new(84.0, 22.0),
            ),
        );
        field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
            13.0, 0.0,
        )));
        field.setAlignment(NSTextAlignment::Right);
        if let Some(cell) = field.cell() {
            // Apply a typed value when the field loses focus, not only on Return.
            cell.setSendsActionOnEndEditing(true);
        }
        let tip =
            objc2_foundation::NSString::from_str(&format!("{label}. {}", detail.stringValue()));
        for control in [&*field as &NSView, &stepper, &unit] {
            control.setToolTip(Some(&tip));
            group.addSubview(control);
        }
        SizeRow {
            field,
            stepper,
            unit,
            detail,
        }
    }

    /// A row of push buttons, right-aligned in the control column and sized
    /// to their titles. The caller sets each button's target and action.
    pub fn buttons(
        &self,
        group: &NSView,
        index: u32,
        label: &str,
        detail: &str,
        titles: &[&str],
    ) -> Vec<Retained<NSButton>> {
        let (top, _) = self.row(group, index, label, detail);
        let buttons: Vec<_> = titles
            .iter()
            .map(|title| {
                let button = NSButton::initWithFrame(
                    NSButton::alloc(self.mtm),
                    NSRect::new(NSPoint::ZERO, NSSize::new(10.0, 28.0)),
                );
                button.setTitle(&objc2_foundation::NSString::from_str(title));
                button.setBezelStyle(NSBezelStyle::Push);
                button.setFont(Some(&NSFont::systemFontOfSize(13.0)));
                button.sizeToFit();
                button
            })
            .collect();
        let mut right = CARD_WIDTH - 16.0;
        for button in buttons.iter().rev() {
            let width = button.frame().size.width.max(88.0);
            right -= width;
            button.setFrame(NSRect::new(
                NSPoint::new(right, top - ROW_HEIGHT / 2.0 - 14.0),
                NSSize::new(width, 28.0),
            ));
            group.addSubview(button);
            right -= 4.0;
        }
        buttons
    }

    /// Draw a row's label, detail and separator; return its top edge.
    fn row(
        &self,
        group: &NSView,
        index: u32,
        label: &str,
        detail: &str,
    ) -> (f64, Retained<NSTextField>) {
        let top = group.bounds().size.height - f64::from(index) * ROW_HEIGHT;
        let width = CONTROL_X - 28.0;
        let title = self.line(group, label, 13.0, false);
        title.setFrame(NSRect::new(
            NSPoint::new(16.0, top - 26.0),
            NSSize::new(width, 17.0),
        ));
        let detail = self.line(group, detail, 11.0, true);
        detail.setFrame(NSRect::new(
            NSPoint::new(16.0, top - 43.0),
            NSSize::new(width, 15.0),
        ));
        if index > 0 {
            let line = NSBox::initWithFrame(
                NSBox::alloc(self.mtm),
                NSRect::new(NSPoint::new(16.0, top), NSSize::new(CARD_WIDTH - 32.0, 1.0)),
            );
            line.setBoxType(NSBoxType::Separator);
            group.addSubview(&line);
        }
        (top, detail)
    }

    /// A one-line label that truncates; its tooltip keeps the full text.
    fn line(
        &self,
        parent: &NSView,
        text: &str,
        size: f64,
        secondary: bool,
    ) -> Retained<NSTextField> {
        let label =
            NSTextField::labelWithString(&objc2_foundation::NSString::from_str(text), self.mtm);
        label.setFont(Some(&NSFont::systemFontOfSize(size)));
        let color = if secondary {
            NSColor::secondaryLabelColor()
        } else {
            NSColor::labelColor()
        };
        label.setTextColor(Some(&color));
        label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        label.setToolTip(Some(&objc2_foundation::NSString::from_str(text)));
        parent.addSubview(&label);
        label
    }

    pub fn note(&self, text: &str, height: f64) -> Retained<NSTextField> {
        // Static notes use their wrapped text height. Empty, live notes keep
        // the caller's space until their first value is supplied.
        let measure = NSTextField::wrappingLabelWithString(
            &objc2_foundation::NSString::from_str(text),
            self.mtm,
        );
        measure.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        let height = if text.is_empty() {
            height
        } else {
            measure.cell().map_or(height, |cell| {
                cell.cellSizeForBounds(NSRect::new(
                    NSPoint::ZERO,
                    NSSize::new(WIDTH - 2.0 * MARGIN, f64::MAX),
                ))
                .height
                .ceil()
            })
        };
        let bottom = self.reserve(height);
        let label = self.text(
            &self.document,
            text,
            NSRect::new(
                NSPoint::new(MARGIN, bottom),
                NSSize::new(WIDTH - 2.0 * MARGIN, height),
            ),
            12.0,
            true,
        );
        self.top.set(bottom - 16.0);
        label
    }

    /// Return the bottom edge for `height` more content, growing the
    /// document first so a pane's initial height is only a minimum.
    fn reserve(&self, height: f64) -> f64 {
        let shortfall = MARGIN - (self.top.get() - height);
        if shortfall > 0.0 {
            let mut size = self.document.frame().size;
            size.height += shortfall;
            self.document.setFrameSize(size);
            for view in &self.document.subviews() {
                let mut origin = view.frame().origin;
                origin.y += shortfall;
                view.setFrameOrigin(origin);
            }
            self.top.set(self.top.get() + shortfall);
        }
        self.top.get() - height
    }

    fn text(
        &self,
        parent: &NSView,
        text: &str,
        frame: NSRect,
        size: f64,
        secondary: bool,
    ) -> Retained<NSTextField> {
        let label = NSTextField::wrappingLabelWithString(
            &objc2_foundation::NSString::from_str(text),
            self.mtm,
        );
        label.setFrame(frame);
        let font = if size >= 16.0 {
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
        label.setMaximumNumberOfLines(0);
        label.setToolTip(Some(&objc2_foundation::NSString::from_str(text)));
        parent.addSubview(&label);
        label
    }
}
