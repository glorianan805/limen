//! Native history, and problem reports the tester reviews, then sends or saves.
use super::{
    AppDelegate, Context, DefinedClass, LibrarySnapshot, MainThreadMarker, MainThreadOnly,
    NSButton, NSFont, NSImage, NSMenuItem, NSModalResponseOK, NSOpenPanel, NSPoint, NSPopUpButton,
    NSRect, NSScrollView, NSSize, NSString, NSView, Result, Retained,
};
use limen_app::{
    telemetry::{Performance, RouteSummary, SessionIdentity, SessionRecord},
    telemetry_presentation as labels,
    telemetry_store::{ReportPreview, TelemetryStore},
};
use objc2::{AnyThread, sel};
use objc2_app_kit::{
    NSAccessibility, NSAlert, NSBitmapImageFileType, NSBitmapImageRep, NSImageScaling, NSImageView,
    NSSavePanel, NSTextView,
};
use objc2_foundation::{NSData, NSDate, NSDateFormatter, NSDateFormatterStyle, NSDictionary};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

pub(super) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// A finished session waiting for the player's rating. The question appears
/// in the Library's detail pane for that game, never over the game display,
/// where the guest owns the pointer.
pub(super) struct RatingPanel {
    pub(super) view: RefCell<Option<Retained<NSView>>>,
    pub(super) record: SessionRecord,
    pub(super) name: String,
    expires: Instant,
}
impl Drop for RatingPanel {
    fn drop(&mut self) {
        if let Some(view) = self.view.borrow_mut().take() {
            view.removeFromSuperview();
        }
    }
}

impl RatingPanel {
    /// The Library title this rating belongs to.
    pub(super) fn title_id(&self) -> Option<String> {
        self.record
            .identity
            .steam_app_id
            .map(|id| format!("steam-{id}"))
    }
}

pub(super) fn rating_view(
    mtm: MainThreadMarker,
    name: &str,
    target: Option<&AppDelegate>,
) -> Retained<NSView> {
    use objc2_app_kit::{NSBox, NSBoxType, NSColor, NSTextField, NSTitlePosition};
    let card = NSBox::initWithFrame(
        NSBox::alloc(mtm),
        NSRect::new(NSPoint::new(16.0, 16.0), NSSize::new(560.0, 96.0)),
    );
    card.setBoxType(NSBoxType::Custom);
    card.setTitlePosition(NSTitlePosition::NoTitle);
    card.setFillColor(&NSColor::windowBackgroundColor());
    card.setCornerRadius(10.0);
    let title =
        NSTextField::labelWithString(&NSString::from_str(&format!("How did {name} run?")), mtm);
    title.setFont(Some(&NSFont::boldSystemFontOfSize(14.0)));
    title.setFrame(NSRect::new(
        NSPoint::new(14.0, 61.0),
        NSSize::new(490.0, 22.0),
    ));
    card.addSubview(&title);
    for (index, label) in ["Perfect", "Playable", "Issues", "Broken", "×"]
        .into_iter()
        .enumerate()
    {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(label),
                target.map(|v| &***v),
                Some(sel!(rateSession:)),
                mtm,
            )
        };
        button.setTag(isize::try_from(index).unwrap_or(4));
        let x = 14.0 + f64::from(u32::try_from(index).unwrap_or(4)) * 112.0;
        button.setFrame(if index == 4 {
            NSRect::new(NSPoint::new(516.0, 60.0), NSSize::new(30.0, 26.0))
        } else {
            NSRect::new(NSPoint::new(x, 16.0), NSSize::new(104.0, 30.0))
        });
        if index == 4 {
            button.setAccessibilityLabel(Some(&NSString::from_str("Close")));
        }
        card.addSubview(&button);
    }
    Retained::into_super(card)
}
#[cfg(feature = "developer-tools")]
use std::path::PathBuf;

fn session_matches_title(record: &SessionRecord, title: &str) -> bool {
    record
        .identity
        .steam_app_id
        .is_some_and(|id| title == format!("steam-{id}"))
        || record
            .route
            .requested
            .get("title_id")
            .is_some_and(|id| id == title)
}

fn alert(mtm: MainThreadMarker, title: &str, message: &str, buttons: &[&str]) -> Retained<NSAlert> {
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    for button in buttons {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    alert
}

pub(super) fn text_view(
    mtm: MainThreadMarker,
    frame: NSRect,
    text: &str,
    editable: bool,
) -> (Retained<NSScrollView>, Retained<NSTextView>) {
    let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
    scroll.setHasVerticalScroller(true);
    scroll.setAutohidesScrollers(true);
    let view = NSTextView::initWithFrame(
        NSTextView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, frame.size),
    );
    view.setRichText(false);
    view.setEditable(editable);
    view.setSelectable(true);
    view.setFont(Some(&NSFont::systemFontOfSize(12.0)));
    view.setString(&NSString::from_str(text));
    view.setVerticallyResizable(true);
    view.setHorizontallyResizable(false);
    view.setMinSize(NSSize::new(0.0, frame.size.height));
    view.setMaxSize(NSSize::new(frame.size.width, f64::MAX));
    // SAFETY: this view owns its AppKit-created text container.
    if let Some(container) = unsafe { view.textContainer() } {
        container.setContainerSize(NSSize::new(frame.size.width, f64::MAX));
        container.setWidthTracksTextView(true);
    }
    scroll.setDocumentView(Some(&view));
    (scroll, view)
}

fn add_session(picker: &NSPopUpButton, title: &str, mtm: MainThreadMarker) {
    // NSPopUpButton's addItemWithTitle removes an existing duplicate title.
    // Two same-minute sessions must still refer to distinct records.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            None,
            &NSString::from_str(""),
        )
    };
    picker.menu().expect("popup has a menu").addItem(&item);
    if picker.indexOfSelectedItem() < 0 {
        picker.selectItemAtIndex(0);
    }
}

fn report_form(
    mtm: MainThreadMarker,
) -> (Retained<NSView>, Retained<NSTextView>, Retained<NSButton>) {
    let form = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(580.0, 170.0)),
    );
    let (scroll, description) = text_view(
        mtm,
        NSRect::new(NSPoint::new(0.0, 40.0), NSSize::new(580.0, 130.0)),
        "",
        true,
    );
    form.addSubview(&scroll);
    let screenshot = unsafe {
        NSButton::checkboxWithTitle_target_action(
            &NSString::from_str("Include a Screenshot"),
            None,
            None,
            mtm,
        )
    };
    screenshot.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(580.0, 28.0)));
    form.addSubview(&screenshot);
    (form, description, screenshot)
}

/// What the tester chose on Review Your Report.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewChoice {
    Send,
    Save,
    Details,
    Cancel,
}
fn review_choice(response: isize, can_send: bool) -> ReviewChoice {
    match (response, can_send) {
        (1000, true) => ReviewChoice::Send,
        (1000, false) | (1002, true) => ReviewChoice::Save,
        (1002, false) | (1003, true) => ReviewChoice::Details,
        _ => ReviewChoice::Cancel,
    }
}

fn report_review(
    mtm: MainThreadMarker,
    preview: &ReportPreview,
    image: Option<&NSImage>,
    can_send: bool,
) -> Retained<NSAlert> {
    let height = if image.is_some() { 540.0 } else { 360.0 };
    let content = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(640.0, height)),
    );
    let (text, _) = text_view(
        mtm,
        NSRect::new(NSPoint::new(0.0, height - 360.0), NSSize::new(640.0, 360.0)),
        &labels::report_overview(preview),
        false,
    );
    content.addSubview(&text);
    if let Some(image) = image {
        let view = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 170.0)),
        );
        view.setImage(Some(image));
        view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        content.addSubview(&view);
    }
    // Send appears only when the build has the report service's address.
    let review = if can_send {
        alert(
            mtm,
            "Review Your Report",
            "Check this report and any screenshot for personal information. Send Report shares it, logs included, with the Limen developers, who delete it after 30 days. Details… shows exactly what’s sent.",
            &["Send Report", "Cancel", "Save Report…", "Details…"],
        )
    } else {
        alert(
            mtm,
            "Review Your Report",
            "Check this report and any screenshot for personal information. Details… shows the exact saved contents.",
            &["Save Report…", "Cancel", "Details…"],
        )
    };
    review.setAccessoryView(Some(&content));
    review
}

#[allow(clippy::too_many_lines)] // One native fixture shares the prohibited-activation app.
#[cfg(feature = "developer-tools")]
pub(super) fn check_offscreen(mtm: MainThreadMarker) -> Result<()> {
    let rating = rating_view(mtm, "Warframe", None);
    super::snapshot_native_view(&rating, "rating-panel")?;
    let warning = objc2_app_kit::NSTextField::wrappingLabelWithString(
        &NSString::from_str("This game's anti-cheat may stop it from running in Limen."),
        mtm,
    );
    warning.setFrame(NSRect::new(NSPoint::ZERO, NSSize::new(552.0, 40.0)));
    super::snapshot_native_view(&warning, "anti-cheat-warning")?;
    let picker = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        NSRect::new(NSPoint::ZERO, NSSize::new(580.0, 28.0)),
        false,
    );
    for _ in 0..2 {
        add_session(&picker, "App · Oct 23, 2026 · Crashed · 42 min", mtm);
    }
    anyhow::ensure!(
        picker.numberOfItems() == 2,
        "history lost a duplicate session"
    );
    let (form, description, screenshot) = report_form(mtm);
    anyhow::ensure!(
        screenshot.state() == 0 && description.isEditable(),
        "report defaults changed"
    );
    let prepare = alert(
        mtm,
        "Report a Problem",
        "Describe what happened (optional). You’ll review the report before saving it.",
        &["Preview Report", "Cancel"],
    );
    prepare.setAccessoryView(Some(&form));
    let history = alert(
        mtm,
        "Crashed",
        "Oct 23, 2026 · 42 min\nAverage 100 fps\n\nWarframe.x64.exe: DXVK · KosmicKrisp.",
        &["Done", "Report a Problem…", "Try Again…"],
    );
    let body = "Report details\n".repeat(500);
    let (scroll, text) = text_view(
        mtm,
        NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 360.0)),
        &body,
        false,
    );
    let fixture: SessionRecord = serde_json::from_value(
        serde_json::json!({"schema_version":1,"finalized":true,"session_id":"0".repeat(32),"started_unix_seconds":100,"duration_ms":2_520_000,
        "identity":{"steam_app_id":230_410,"executable_name":"game.exe","executable_sha256":null,"process_role":"game"},
        "route":{"requested":{},"actual":{},"spoofs":{},"lean":null,"graphics_pipeline_library":null},"versions":{},"outcomes":[],"windows_exception":null,"performance":{},"wsi":null,"unavailable":[]}),
    )?;
    let preview = ReportPreview::create(
        &fixture,
        &[(
            String::new(),
            "App stopped responding.\nNo personal details in this fixture.".into(),
        )],
        "The app froze when I opened the menu.",
        &[],
    )?;
    let review = report_review(mtm, &preview, None, false);
    anyhow::ensure!(
        review
            .buttons()
            .iter()
            .all(|b| !b.title().to_string().starts_with("Send")),
        "report offers sending without a report service"
    );
    let sendable = report_review(mtm, &preview, None, true);
    anyhow::ensure!(
        sendable
            .buttons()
            .iter()
            .map(|b| b.title().to_string())
            .collect::<Vec<_>>()
            == ["Send Report", "Cancel", "Save Report…", "Details…"]
            && review_choice(1000, true) == ReviewChoice::Send
            && review_choice(1002, true) == ReviewChoice::Save
            && review_choice(1000, false) == ReviewChoice::Save
            && review_choice(1002, false) == ReviewChoice::Details,
        "report review buttons changed"
    );
    // SAFETY: these are AppKit-owned objects on the main thread.
    if let (Some(layout), Some(container)) = (unsafe { text.layoutManager() }, unsafe {
        text.textContainer()
    }) {
        layout.ensureLayoutForTextContainer(&container);
    }
    anyhow::ensure!(
        text.string().to_string() == body
            && !text.isEditable()
            && text.isSelectable()
            && scroll.hasVerticalScroller(),
        "report preview is incomplete or editable"
    );
    for (name, dialog) in [
        ("report-form", prepare),
        ("history-recovery", history),
        ("report-preview", review),
    ] {
        dialog.layout();
        anyhow::ensure!(
            !dialog.window().isVisible(),
            "offscreen telemetry check became visible"
        );
        if let Some(directory) = std::env::var_os("LIMEN_NATIVE_VIEW_SNAPSHOT_DIR") {
            let directory = PathBuf::from(directory);
            std::fs::create_dir_all(&directory)?;
            let content = dialog
                .window()
                .contentView()
                .context("alert content missing")?;
            let bitmap = content
                .bitmapImageRepForCachingDisplayInRect(content.bounds())
                .context("alert snapshot unavailable")?;
            content.cacheDisplayInRect_toBitmapImageRep(content.bounds(), &bitmap);
            // SAFETY: PNG accepts this empty property dictionary.
            let data = unsafe {
                bitmap.representationUsingType_properties(
                    NSBitmapImageFileType::PNG,
                    &NSDictionary::new(),
                )
            }
            .context("alert snapshot encoding failed")?;
            std::fs::write(directory.join(format!("{name}.png")), data.to_vec())?;
        }
    }
    Ok(())
}

#[allow(clippy::cast_precision_loss)] // Foundation uses double seconds for dates.
fn date(mtm: MainThreadMarker, seconds: u64) -> String {
    let formatter = NSDateFormatter::new();
    formatter.setDateStyle(NSDateFormatterStyle::MediumStyle);
    formatter.setTimeStyle(NSDateFormatterStyle::ShortStyle);
    let _ = mtm;
    formatter
        .stringFromDate(&NSDate::dateWithTimeIntervalSince1970(seconds as f64))
        .to_string()
}

impl AppDelegate {
    #[allow(clippy::too_many_lines)] // One native prompt owns its lifetime, event monitor and queue record.
    pub(super) fn poll_rating_panel(&self) {
        if self
            .ivars()
            .rating_checked
            .get()
            .is_some_and(|at| at.elapsed() < Duration::from_secs(1))
        {
            return;
        }
        self.ivars().rating_checked.set(Some(Instant::now()));
        let result = (|| -> Result<()> {
            let store = TelemetryStore::open(self.ivars().disks.data_root())?;
            let consent = store.consent()?.choice;
            let running = self
                .ivars()
                .controller
                .borrow()
                .active_session_records()
                .iter()
                .any(|r| !r.finalized);
            let mut panel = self.ivars().rating_panel.borrow_mut();
            if panel.as_ref().is_some_and(|p| {
                p.expires <= Instant::now()
                    || consent != limen_app::telemetry::ConsentChoice::Granted
            }) {
                panel.take();
                drop(panel);
                self.show_library_rating();
                return Ok(());
            }
            if panel.is_some() || running || consent != limen_app::telemetry::ConsentChoice::Granted
            {
                return Ok(());
            }
            let shown = store.rating_prompt_days()?;
            let now = now();
            let Some(record) = store.sessions()?.into_iter().rev().find(|r| {
                limen_app::rating_prompt::eligible(
                    r,
                    consent,
                    running,
                    now,
                    self.ivars().crash_since_ns / 1_000_000_000,
                    &shown,
                ) && store.session_rating(&r.session_id).ok().flatten().is_none()
            }) else {
                return Ok(());
            };
            // The record is local and contains only Steam IDs and day numbers.
            store.record_rating_prompt(
                record.identity.steam_app_id.context("missing game")?,
                now / 86400,
            )?;
            let name = if let LibrarySnapshot::Reported(report) = self.library_snapshot()? {
                report
                    .titles
                    .iter()
                    .find(|t| {
                        Some(t.title_id.as_str())
                            == record
                                .identity
                                .steam_app_id
                                .map(|id| format!("steam-{id}"))
                                .as_deref()
                    })
                    .map_or_else(|| "this game".into(), |t| t.display_name.clone())
            } else {
                "this game".into()
            };
            // Offered in the Library until the next session or for a day.
            *panel = Some(RatingPanel {
                view: RefCell::new(None),
                record,
                name,
                expires: Instant::now() + Duration::from_secs(24 * 60 * 60),
            });
            drop(panel);
            self.show_library_rating();
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("Session rating prompt: {error:#}");
        }
    }
    pub(super) fn telemetry_error(&self, title: &str, error: &anyhow::Error) {
        eprintln!("{title}: {error:#}");
        alert(
            self.mtm(),
            title,
            "Please try again. You can find more information in Limen’s logs.",
            &["OK"],
        )
        .runModal();
    }

    fn history_records(&self) -> Result<Vec<SessionRecord>> {
        let mut records = TelemetryStore::open(self.ivars().disks.data_root())?.sessions()?;
        for active in self.ivars().controller.borrow().active_session_records() {
            records.retain(|r| r.session_id != active.session_id);
            records.push(active.clone());
        }
        records.sort_by_key(|r| std::cmp::Reverse(r.started_unix_seconds));
        Ok(records)
    }

    fn history_game(&self) -> Result<(String, String, Option<u32>)> {
        let LibrarySnapshot::Reported(report) = self.library_snapshot()? else {
            anyhow::bail!("No library report");
        };
        let id = self.selected_library_title_id(&report)?;
        let title = report
            .titles
            .iter()
            .find(|t| t.title_id == id)
            .context("missing game")?;
        let app_id = limen_app::vm_service::steam_app_id(&id).ok();
        Ok((id, title.display_name.clone(), app_id))
    }

    #[allow(clippy::too_many_lines)] // One modal flow retains its session and recovery selection.
    pub(super) fn present_game_history(&self, per_game: bool) -> Result<()> {
        let game = if per_game {
            Some(self.history_game()?)
        } else {
            None
        };
        let records: Vec<_> = self
            .history_records()?
            .into_iter()
            .filter(|r| {
                game.as_ref()
                    .is_none_or(|(id, _, _)| session_matches_title(r, id))
            })
            .collect();
        if records.is_empty() {
            alert(
                self.mtm(),
                "No Apps Played Yet",
                "Your sessions will appear here after you play.",
                &["OK"],
            )
            .runModal();
            return Ok(());
        }
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm()),
            NSRect::new(NSPoint::ZERO, NSSize::new(580.0, 28.0)),
            false,
        );
        for record in &records {
            let name = game.as_ref().map_or_else(
                || record.identity.executable_name.as_deref().unwrap_or("App"),
                |(_, name, _)| name.as_str(),
            );
            add_session(
                &picker,
                &format!(
                    "{name} · {} · {} · {}",
                    date(self.mtm(), record.started_unix_seconds),
                    labels::outcome(record),
                    labels::length(record)
                ),
                self.mtm(),
            );
        }
        let trend = records
            .iter()
            .take(8)
            .map(|r| {
                format!(
                    "{} · {} · {} · Limen {}\n{}",
                    date(self.mtm(), r.started_unix_seconds),
                    labels::frame_rate(r),
                    labels::outcome(r),
                    r.versions.get("limen").map_or("unknown", String::as_str),
                    labels::graphics_choice(r)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        loop {
            let choose = alert(
                self.mtm(),
                "History",
                &format!("Choose a session to see how it went.\n\n{trend}"),
                &["View Session", "Done", "Rate…"],
            );
            choose.setAccessoryView(Some(&picker));
            let response = choose.runModal();
            if response == 1002 {
                let index = usize::try_from(picker.indexOfSelectedItem())?;
                if let Some(record) = records.get(index).filter(|r| r.finalized) {
                    let rate = alert(
                        self.mtm(),
                        "How did it run?",
                        "",
                        &["Perfect", "Playable", "Issues", "Broken", "Cancel"],
                    );
                    if let Ok(choice) = usize::try_from(rate.runModal() - 1000)
                        && let Some(rating) = limen_app::community_events::Rating::ALL.get(choice)
                    {
                        TelemetryStore::open(self.ivars().disks.data_root())?.rate_session(
                            record,
                            *rating,
                            now(),
                        )?;
                        self.ivars().controller.borrow().wake_telemetry_upload();
                    }
                }
                continue;
            }
            if response != 1000 {
                break;
            }
            let index = usize::try_from(picker.indexOfSelectedItem())?;
            let record = records.get(index).context("missing session")?;
            let title_id = record.identity.steam_app_id.map(|id| format!("steam-{id}"));
            let available = match self.library_snapshot()? {
                LibrarySnapshot::Reported(report) => report
                    .titles
                    .iter()
                    .any(|t| Some(&t.title_id) == title_id.as_ref()),
                LibrarySnapshot::NotReported => false,
            };
            let title_id = title_id.unwrap_or_default();
            let alternative =
                available && !self.history_graphics_choices(&title_id, record)?.is_empty();
            let retry = available && labels::can_retry(record);
            // Three buttons at most, so the alert keeps a single row.
            let mut buttons = vec!["Done", "Report a Problem…"];
            if retry {
                buttons.push("Try Again…");
            }
            let mut text = format!(
                "{} · {}\n{}\n\n{}",
                date(self.mtm(), record.started_unix_seconds),
                labels::length(record),
                labels::frame_rate(record),
                labels::graphics_choice(record)
            );
            if super::developer_mode()
                && let Some(preparation) = labels::graphics_preparation(record)
            {
                text = format!("{text}\n\n{preparation}");
            }
            let detail = alert(self.mtm(), &labels::outcome(record), &text, &buttons);
            match detail.runModal() {
                1001 => self.report_record(record)?,
                1002 if retry => {
                    let mut choices = vec!["Play with Diagnostics", "Cancel"];
                    if alternative {
                        choices.insert(1, "Change Graphics…");
                    }
                    let again = alert(
                        self.mtm(),
                        "Try Again",
                        if alternative {
                            "Play with diagnostics to collect extra information for this launch, or change this app’s graphics first. Nothing is sent automatically."
                        } else {
                            "Play with diagnostics to collect extra information for this launch. Nothing is sent automatically."
                        },
                        &choices,
                    );
                    match again.runModal() {
                        1000 => {
                            self.retry_history_game(&title_id, true)?;
                            break;
                        }
                        1001 if alternative => {
                            self.open_title_settings_from_history(&title_id);
                            break;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn history_graphics_choices(
        &self,
        title_id: &str,
        record: &SessionRecord,
    ) -> Result<Vec<limen_app::library_model::LibraryStackChoice>> {
        let LibrarySnapshot::Reported(report) = self.library_snapshot()? else {
            return Ok(Vec::new());
        };
        let Some(title) = report.titles.iter().find(|t| t.title_id == title_id) else {
            return Ok(Vec::new());
        };
        let previous = record.route.requested.get("stack");
        let current = title.graphics.as_ref().ok().map(|g| &g.stack);
        Ok(report
            .stack_choices(title)
            .into_iter()
            .filter(|c| {
                c.enabled
                    && !c.selected
                    && c.id
                        .as_ref()
                        .is_some_and(|id| Some(id) != previous && Some(id) != current)
            })
            .collect())
    }

    pub(super) fn open_title_settings_from_history(&self, title_id: &str) {
        let views = self.prepare_library_window(self.mtm());
        *views.selected_title_id.borrow_mut() = Some(title_id.into());
        self.refresh_library_contents();
        views.window.makeKeyAndOrderFront(None);
        self.show_title_settings(sel!(showTitleSettings:), &views.window);
    }

    fn history_retry_ready(&self, title_id: &str) -> Result<bool> {
        let app_id = limen_app::vm_service::steam_app_id(title_id)?;
        if self
            .history_records()?
            .iter()
            .any(|r| !r.finalized && r.identity.steam_app_id == Some(app_id))
        {
            alert(
                self.mtm(),
                "Close the App First",
                "Quit the app, then try again.",
                &["OK"],
            )
            .runModal();
            return Ok(false);
        }
        Ok(true)
    }

    fn retry_history_game(&self, title_id: &str, diagnostics: bool) -> Result<()> {
        // Retry goes through the same guarded launch flow as Play. No game input,
        // forced process termination, Steam config or prefix replacement.
        if !self.history_retry_ready(title_id)? {
            return Ok(());
        }
        let views = self.prepare_library_window(self.mtm());
        *views.selected_title_id.borrow_mut() = Some(title_id.to_owned());
        let message = self.queue_library_game(diagnostics)?;
        self.refresh_library();
        self.set_library_message(&message);
        self.poll_library_launch();
        Ok(())
    }

    pub(super) fn present_problem_report(&self, per_game: bool) -> Result<()> {
        let mut records = self.history_records()?;
        if per_game {
            let (title, _, _) = self.history_game()?;
            records.retain(|r| session_matches_title(r, &title));
        }
        if records.is_empty() {
            let record = SessionRecord {
                schema_version: 1,
                finalized: true,
                session_id: "0".repeat(32),
                started_unix_seconds: unix_now(),
                duration_ms: 0,
                identity: SessionIdentity::default(),
                route: RouteSummary::default(),
                versions: std::collections::BTreeMap::from([(
                    "limen".into(),
                    env!("CARGO_PKG_VERSION").into(),
                )]),
                outcomes: vec![],
                windows_exception: None,
                performance: Performance::default(),
                wsi: None,
                unavailable: vec!["No session selected".into()],
            };
            return self.report_record(&record);
        }
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm()),
            NSRect::new(NSPoint::ZERO, NSSize::new(580.0, 28.0)),
            false,
        );
        for record in &records {
            let name = record.identity.executable_name.as_deref().unwrap_or("App");
            add_session(
                &picker,
                &format!(
                    "{name} · {} · {}",
                    date(self.mtm(), record.started_unix_seconds),
                    labels::outcome(record)
                ),
                self.mtm(),
            );
        }
        let choose = alert(
            self.mtm(),
            "Report a Problem",
            "Choose the session you’d like to report.",
            &["Continue", "Cancel"],
        );
        choose.setAccessoryView(Some(&picker));
        if choose.runModal() == 1000 {
            self.report_record(&records[usize::try_from(picker.indexOfSelectedItem())?])?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // A single explicit prepare/preview/export flow owns the frozen bytes.
    fn report_record(&self, record: &SessionRecord) -> Result<()> {
        let mtm = self.mtm();
        let endpoint = limen_app::telemetry::report_endpoint();
        let (form, description, screenshot) = report_form(mtm);
        let prepare = alert(
            mtm,
            "Report a Problem",
            if endpoint.is_some() {
                "Describe what happened (optional). You’ll review the report before sending it."
            } else {
                "Describe what happened (optional). You’ll review the report before saving it."
            },
            &["Preview Report", "Cancel"],
        );
        prepare.setAccessoryView(Some(&form));
        if prepare.runModal() != 1000 {
            return Ok(());
        }
        let png = if screenshot.state() == 1 {
            self.choose_report_screenshot()?
        } else {
            None
        };
        if screenshot.state() == 1 && png.is_none() {
            return Ok(());
        }
        // Logs from the session being reported, not from whatever runs now.
        let mut log_paths = Vec::new();
        let mut logs = Vec::new();
        match self
            .ivars()
            .controller
            .borrow()
            .session_log_for(record.started_unix_seconds)
        {
            Some(path) => {
                for name in ["output.log", "markers.log", "session.txt"] {
                    log_paths.push(path.join(name));
                }
            }
            None => logs.push((
                String::new(),
                "Limen no longer keeps the logs from this session.".into(),
            )),
        }
        let game_logs =
            limen_app::vm_service::game_logs_dir(&self.ivars().disks.default_disk_path());
        // The game's Proton log is rewritten on every launch, so it belongs
        // to this session only when the game hasn't been played since.
        if let Some(id) = record.identity.steam_app_id
            && !self.history_records()?.iter().any(|r| {
                r.identity.steam_app_id == Some(id)
                    && r.started_unix_seconds > record.started_unix_seconds
            })
        {
            log_paths.push(game_logs.join("proton").join(format!("steam-{id}.log")));
        }
        log_paths.push(game_logs.join("graphics-routes.log"));
        for path in log_paths {
            match labels::log_tail(&path) {
                Ok(Some(tail)) => logs.push(tail),
                Ok(None) => {}
                Err(error) => {
                    eprintln!("Report log omitted: {error:#}");
                    logs.push((String::new(), "This log couldn’t be read.".into()));
                }
            }
        }
        let mut preview = ReportPreview::create(
            record,
            &logs,
            &description.string().to_string(),
            &personal_values(),
        )?;
        if let Some((bytes, _)) = &png {
            preview = preview.with_screenshot(bytes)?;
        }
        let review = report_review(
            mtm,
            &preview,
            png.as_ref().map(|(_, image)| &**image),
            endpoint.is_some(),
        );
        let preview = std::sync::Arc::new(preview);
        loop {
            match review_choice(review.runModal(), endpoint.is_some()) {
                ReviewChoice::Save => {}
                ReviewChoice::Send => {
                    if let Some(endpoint) = &endpoint
                        && self.send_report(&preview, endpoint)?
                    {
                        return Ok(());
                    }
                    continue;
                }
                ReviewChoice::Details => {
                    let (scroll, _) = text_view(
                        mtm,
                        NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 360.0)),
                        preview.contents(),
                        false,
                    );
                    let details = alert(
                        mtm,
                        "Report Details",
                        "These are the exact contents of the report.",
                        &["Done"],
                    );
                    details.setAccessoryView(Some(&scroll));
                    details.runModal();
                    continue;
                }
                ReviewChoice::Cancel => return Ok(()),
            }
            let panel = NSSavePanel::savePanel(mtm);
            panel.setTitle(Some(&NSString::from_str("Save Report")));
            panel.setNameFieldStringValue(&NSString::from_str("Limen Report.json"));
            if panel.runModal() != NSModalResponseOK {
                continue;
            }
            let path = panel
                .URL()
                .and_then(|u| u.to_file_path())
                .context("missing save destination")?;
            if let Err(error) = preview.save(&path) {
                eprintln!("Save report: {error:#}");
                alert(
                    mtm,
                    "Couldn’t Save Report",
                    "Choose a new name or a different folder and try again.",
                    &["OK"],
                )
                .runModal();
                continue;
            }
            return Ok(());
        }
    }

    /// Sends on a worker thread behind a cancellable "Sending" alert. Returns
    /// whether the report was sent; on failure the tester is back on Review.
    fn send_report(&self, preview: &std::sync::Arc<ReportPreview>, endpoint: &str) -> Result<bool> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let mtm = self.mtm();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let (done, result) = std::sync::mpsc::channel();
        {
            let (preview, stop, endpoint) = (preview.clone(), stop.clone(), endpoint.to_owned());
            std::thread::Builder::new()
                .name("limen-report-send".into())
                .spawn(move || {
                    let _ = done.send(preview.send(&endpoint, &|| !stop.load(Ordering::Acquire)));
                })?;
        }
        let progress = alert(
            mtm,
            "Sending Report…",
            "This can take a minute when the report has a screenshot.",
            &["Cancel"],
        );
        progress.layout();
        let window = progress.window();
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        let session = app.beginModalSessionForWindow(&window);
        let sent = loop {
            if let Ok(sent) = result.try_recv() {
                break Some(sent);
            }
            // SAFETY: `session` came from beginModalSessionForWindow and is
            // ended exactly once below.
            if unsafe { app.runModalSession(session) } != objc2_app_kit::NSModalResponseContinue {
                stop.store(true, Ordering::Release);
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(30));
        };
        // SAFETY: as above; the session is still open.
        unsafe { app.endModalSession(session) };
        window.orderOut(None);
        match sent {
            None => Ok(false),
            Some(Err(error)) => {
                eprintln!("Send report: {error:#}");
                alert(
                    mtm,
                    "Couldn’t Send Report",
                    "Check your internet connection and try again, or choose Save Report… to keep a copy.",
                    &["OK"],
                )
                .runModal();
                Ok(false)
            }
            Some(Ok(())) => {
                let id = preview.display_id();
                let thanks = alert(
                    mtm,
                    "Report Sent",
                    &format!(
                        "Thank you. Your report ID is {id}. Mention it if you contact the Limen developers about this problem."
                    ),
                    &["Done", "Copy ID"],
                );
                if thanks.runModal() == 1001 {
                    let board = objc2_app_kit::NSPasteboard::generalPasteboard();
                    board.clearContents();
                    // SAFETY: a string for the standard string type on the main thread.
                    unsafe {
                        board.setString_forType(
                            &NSString::from_str(&id),
                            objc2_app_kit::NSPasteboardTypeString,
                        );
                    }
                }
                Ok(true)
            }
        }
    }

    fn choose_report_screenshot(&self) -> Result<Option<(Vec<u8>, Retained<NSImage>)>> {
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setTitle(Some(&NSString::from_str("Choose a Screenshot")));
        panel.setAllowsMultipleSelection(false);
        panel.setCanChooseDirectories(false);
        if panel.runModal() != NSModalResponseOK {
            return Ok(None);
        }
        let path = panel
            .URL()
            .and_then(|u| u.to_file_path())
            .context("missing screenshot")?;
        anyhow::ensure!(
            std::fs::metadata(&path)?.len() <= 8 * 1024 * 1024,
            "screenshot too large"
        );
        let image = NSImage::initWithContentsOfFile(
            NSImage::alloc(),
            &NSString::from_str(&path.to_string_lossy()),
        )
        .context("invalid screenshot")?;
        // Re-encode pixels rather than carrying filename, EXIF or source metadata.
        let cg =
            unsafe { image.CGImageForProposedRect_context_hints(std::ptr::null_mut(), None, None) }
                .context("missing screenshot pixels")?;
        let bitmap = NSBitmapImageRep::initWithCGImage(NSBitmapImageRep::alloc(), &cg);
        // SAFETY: PNG accepts an empty property dictionary; no typed properties
        // or borrowed buffers are passed to AppKit.
        let data: Retained<NSData> = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .context("screenshot encoding failed")?;
        let bytes = data.to_vec();
        anyhow::ensure!(bytes.len() <= 4 * 1024 * 1024, "screenshot too large");
        let image =
            NSImage::initWithData(NSImage::alloc(), &data).context("screenshot preview failed")?;
        Ok(Some((bytes, image)))
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// The account name, full name and home folder, scrubbed from anything a
/// tester copies or saves.
pub(super) fn personal_values() -> Vec<String> {
    let mut personal = vec![
        objc2_foundation::NSUserName().to_string(),
        objc2_foundation::NSFullUserName().to_string(),
        objc2_foundation::NSHomeDirectory().to_string(),
    ];
    personal.retain(|v| !v.is_empty());
    personal
}
