//! Native game-crash sheet. The guest supplies data, never titles or actions.
use super::{
    AppDelegate, DefinedClass, Duration, Instant, LibrarySnapshot, MainThreadOnly, NSApplication,
    NSButton, NSFont, NSPoint, NSRect, NSSize, NSString, NSView, Retained, sel, telemetry_ui,
};
#[cfg(feature = "developer-tools")]
use super::{Context, Result, snapshot_native_view};
use limen_app::game_crashes::{BODY, Crash};
use objc2::Message;
use objc2_app_kit::NSAlert;
#[cfg(feature = "developer-tools")]
use objc2_app_kit::NSAppearanceCustomization;

pub(super) struct CrashSheet {
    pub(super) alert: Retained<NSAlert>,
    pub(super) details: Retained<NSView>,
    pub(super) crash: Crash,
}

impl AppDelegate {
    fn crash_alert(&self, name: &str, crash: Crash) -> CrashSheet {
        let alert = self.game_alert(
            &format!("{name} quit unexpectedly."),
            BODY,
            &["Play Again", "Show Details", "OK"],
        );
        alert
            .buttons()
            .objectAtIndex(0)
            .setKeyEquivalent(&NSString::from_str("\r"));
        alert
            .buttons()
            .objectAtIndex(2)
            .setKeyEquivalent(&NSString::from_str("\u{1b}"));
        let details = NSView::initWithFrame(
            NSView::alloc(self.mtm()),
            NSRect::new(NSPoint::ZERO, NSSize::new(480.0, 230.0)),
        );
        let (scroll, text) = telemetry_ui::text_view(
            self.mtm(),
            NSRect::new(NSPoint::new(0.0, 38.0), NSSize::new(480.0, 192.0)),
            &crash.log,
            false,
        );
        text.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
            11.0,
            unsafe { objc2_app_kit::NSFontWeightRegular },
        )));
        details.addSubview(&scroll);
        let copy = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Copy"),
                Some(self),
                Some(sel!(copyCrashDetails:)),
                self.mtm(),
            )
        };
        copy.setFrame(NSRect::new(
            NSPoint::new(398.0, 0.0),
            NSSize::new(82.0, 30.0),
        ));
        details.addSubview(&copy);
        let show = alert.buttons().objectAtIndex(1);
        unsafe {
            show.setTarget(Some(self));
            show.setAction(Some(sel!(showCrashDetails:)));
        }
        CrashSheet {
            alert,
            details,
            crash,
        }
    }

    pub(super) fn poll_game_crashes(&self) {
        if !self.ivars().controller.borrow().owns_process() {
            return;
        }
        if self
            .ivars()
            .diagnostics_pruned
            .get()
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(60))
        {
            limen_app::game_crashes::prune_diagnostics(&limen_app::vm_service::game_logs_dir(
                &self.ivars().disks.default_disk_path(),
            ));
            self.ivars().diagnostics_pruned.set(Some(Instant::now()));
        }
        let home = self.create_home_window(self.mtm());
        if self.ivars().crash_sheet.borrow().is_some() || home.window.attachedSheet().is_some() {
            return;
        }
        let mut records =
            limen_app::game_crashes::read_all(&self.ivars().disks.default_disk_path());
        records.sort_by_key(|record| record.created_ns);
        for crash in records {
            if crash.created_ns < self.ivars().crash_since_ns
                || self.ivars().crash_seen.borrow().contains(&crash.id)
            {
                continue;
            }
            self.ivars()
                .crash_seen
                .borrow_mut()
                .insert(crash.id.clone());
            let name = self
                .library_snapshot()
                .ok()
                .and_then(|snapshot| match snapshot {
                    LibrarySnapshot::Reported(report) => report
                        .titles
                        .into_iter()
                        .find(|title| title.title_id == crash.title_id)
                        .map(|title| title.display_name),
                    LibrarySnapshot::NotReported => None,
                })
                .unwrap_or_else(|| "This game".into());
            if !NSApplication::sharedApplication(self.mtm()).isActive()
                || !home.window.isKeyWindow()
            {
                Self::notify_game_crash(&format!("{name} quit unexpectedly."));
            }
            let sheet = self.crash_alert(&name, crash);
            let alert = sheet.alert.clone();
            *self.ivars().crash_sheet.borrow_mut() = Some(sheet);
            let delegate = self.retain();
            let completion = block2::RcBlock::new(move |response: isize| {
                let sheet = delegate.ivars().crash_sheet.borrow_mut().take();
                if response == 1000
                    && let Some(sheet) = sheet
                {
                    if sheet.crash.title_id.starts_with("exe-") {
                        if let Err(error) = limen_app::game_crashes::request_retry(
                            &delegate.ivars().disks.default_disk_path(),
                            &sheet.crash.id,
                        ) {
                            eprintln!("LIMEN_CRASH_RETRY_FAILED:{error:#}");
                        }
                        return;
                    }
                    let library = delegate.create_library_window(delegate.mtm());
                    *library.selected_title_id.borrow_mut() = Some(sheet.crash.title_id);
                    delegate.start_selected_game(sel!(startSelectedGame:), &library.play);
                }
            });
            alert.beginSheetModalForWindow_completionHandler(&home.window, Some(&completion));
            break;
        }
    }

    #[allow(deprecated)]
    fn notify_game_crash(title: &str) {
        use objc2_foundation::{NSUserNotification, NSUserNotificationCenter};
        let notification = NSUserNotification::new();
        notification.setTitle(Some(&NSString::from_str(title)));
        notification.setInformativeText(Some(&NSString::from_str(BODY)));
        NSUserNotificationCenter::defaultUserNotificationCenter()
            .deliverNotification(&notification);
    }

    #[cfg(feature = "developer-tools")]
    pub(super) fn check_crash_views(&self) -> Result<()> {
        let crash = Crash {
            version: 1,
            id: "0123456789abcdef0123456789abcdef".into(),
            title_id: "steam-440".into(),
            created_ns: 1,
            log: "Unhandled exception: access violation\nExit status: 3221225477\n".repeat(30),
        };
        let sheet = self.crash_alert("Test Game", crash);
        anyhow::ensure!(
            sheet.alert.messageText().to_string() == "Test Game quit unexpectedly."
                && sheet.alert.informativeText().to_string() == BODY
                && sheet.alert.buttons().len() == 3
                && sheet
                    .alert
                    .buttons()
                    .objectAtIndex(0)
                    .keyEquivalent()
                    .to_string()
                    == "\r"
                && sheet.alert.buttons().objectAtIndex(1).action() == Some(sel!(showCrashDetails:)),
            "crash sheet text, default or disclosure action differs"
        );
        for (name, appearance) in [
            ("light", "NSAppearanceNameAqua"),
            ("dark", "NSAppearanceNameDarkAqua"),
        ] {
            let look =
                objc2_app_kit::NSAppearance::appearanceNamed(&NSString::from_str(appearance))
                    .context("appearance absent")?;
            sheet.alert.window().setAppearance(Some(&look));
            sheet.alert.layout();
            let content = sheet
                .alert
                .window()
                .contentView()
                .context("crash content absent")?;
            snapshot_native_view(&content, &format!("crash-{name}"))?;
            sheet.alert.setAccessoryView(Some(&sheet.details));
            sheet.alert.layout();
            snapshot_native_view(&content, &format!("crash-details-{name}"))?;
            sheet.alert.setAccessoryView(None);
        }
        Ok(())
    }
}
