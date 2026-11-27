//! The `AppKit` boundary for Limen's Home, Settings, and Library windows.
//!
//! Its controls never calculate a graphics stack or write a preferences file
//! themselves. `SettingsModel` owns those two responsibilities.

use crate::presentation_host::HomePresentationHost;
use crate::settings_form::{ChoiceRow, SettingsForm, SettingsSwitch, SizeRow};
use crate::setup_view::SetupView;
#[path = "macos_crashes.rs"]
mod crashes_ui;
#[path = "macos_library.rs"]
mod library_ui;
#[path = "macos_telemetry.rs"]
mod telemetry_ui;
use anyhow::{Context, Result};
use library_ui::LibraryViews;
#[path = "macos_linux_games.rs"]
mod linux_games_ui;
#[path = "macos_title_settings.rs"]
mod title_settings_ui;
use limen_app::settings_model::{SettingsModel, default_application_support};
use limen_app::setup_control::{SetupAction, SetupControl, SetupFailure, SetupProgress};
use limen_app::single_instance::{InstanceLaunch, SingleInstance};
use limen_app::telemetry::ConsentChoice;
use limen_app::{
    bundle_resources::BundleResources,
    disk_recovery::{DiskRecoveryRequired, VmDiskState},
    disk_recovery_service::{
        AsyncDiskRecovery, AsyncDiskRecoveryState, DiskRecoveryOperation, DiskRecoveryService,
        RecoveryDestinationPolicy,
    },
    disk_store::{DiskStore, PreparedDisk},
    guest_controls::GuestControlsModel,
    home_state::HomeState,
    library_model::{LibraryLaunchIntent, LibraryLaunchStep, LibraryModel, LibrarySnapshot},
    library_presentation::LibraryMenus,
    runtime_store::{RuntimeRequirement, RuntimeStore, StorageMaintenance},
    vm_controller::{VmController, VmProcessObservation},
    vm_service::presentation_configuration_identity,
};
use limen_core::{ClipboardSharing, ResizePolicy};
use objc2::{
    DefinedClass, MainThreadOnly, define_class, msg_send, rc::Retained, runtime::AnyObject,
    runtime::ProtocolObject, sel,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy,
    NSApplicationDelegate, NSApplicationPresentationOptions, NSApplicationTerminateReply,
    NSBackingStoreType, NSBox, NSBoxType, NSButton, NSColor, NSControlTextEditingDelegate, NSEvent,
    NSEventModifierFlags, NSFont, NSImage, NSMenu, NSMenuItem, NSModalResponseOK, NSOpenPanel,
    NSPopUpButton, NSRunningApplication, NSScreen, NSScrollView, NSSlider, NSStepper,
    NSTableColumn, NSTableView, NSTableViewDataSource, NSTableViewDelegate, NSTextAlignment,
    NSTextField, NSTitlePosition, NSToolbar, NSToolbarDelegate, NSToolbarDisplayMode,
    NSToolbarFlexibleSpaceItemIdentifier, NSToolbarItem, NSToolbarItemIdentifier, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask, NSWindowTitleVisibility,
    NSWindowToolbarStyle, NSWorkspace, NSWorkspaceDidWakeNotification,
    NSWorkspaceWillSleepNotification,
};
use objc2_foundation::{
    MainThreadMarker, NSArray, NSBundle, NSNotification, NSObject, NSObjectProtocol, NSPoint,
    NSRect, NSRunLoop, NSRunLoopCommonModes, NSSize, NSString, NSTimer, NSUserDefaults,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread,
    time::{Duration, Instant},
};
use title_settings_ui::TitleSettingsViews;

const HOME_TOOLBAR_INPUT: &str = "limen.home.input";
const HOME_TOOLBAR_START: &str = "limen.home.start";
const HOME_TOOLBAR_LIBRARY: &str = "limen.home.library";
const HOME_TOOLBAR_FULLSCREEN: &str = "limen.home.fullscreen";
const HOME_TOOLBAR_SETTINGS: &str = "limen.home.settings";
const HOME_TOOLBAR_POWER: &str = "limen.home.power";
const HOME_TOOLBAR_DESKTOP: &str = "limen.home.guest-desktop";
const HOME_TOOLBAR_WINDOWS: &str = "limen.home.guest-windows";
const HOME_TOOLBAR_CLOSE_WINDOW: &str = "limen.home.guest-close-window";
const HOME_TOOLBAR_GUEST_CONTROLS: &str = "limen.home.guest-controls";
/// Linux input codes for the guest chords bound in labwc-rc.xml and by
/// limen-desktop-setup for Openbox.
const KEY_LEFTMETA: u16 = 125;
const KEY_LEFTALT: u16 = 56;
const KEY_D: u16 = 32;
const KEY_W: u16 = 17;
const KEY_F4: u16 = 62;

const SETTINGS_TOOLBAR: &str = "Limen.Settings.Toolbar";
const TELEMETRY_CHOICES: [&str; 3] = ["Not chosen", "Don’t Share", "Share"];

fn developer_mode() -> bool {
    NSUserDefaults::standardUserDefaults().boolForKey(&NSString::from_str("LimenDeveloperMode"))
}

/// The Preparing graphics card and subtitle are a diagnostic. Debug builds
/// show them; other builds only when `LimenGraphicsPreparationNotices` is set.
fn graphics_preparation_notices() -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = NSString::from_str("LimenGraphicsPreparationNotices");
    if defaults.objectForKey(&key).is_some() {
        defaults.boolForKey(&key)
    } else {
        cfg!(debug_assertions)
    }
}
const SETTINGS_PANES: [(&str, &str, &str); 5] = [
    ("limen.settings.general", "General", "slider.horizontal.3"),
    ("limen.settings.display", "Display", "display"),
    ("limen.settings.graphics", "Graphics", "gamecontroller"),
    ("limen.settings.sharing", "Sharing", "folder"),
    ("limen.settings.advanced", "Advanced", "gearshape.2"),
];

struct SettingsViews {
    window: Retained<NSWindow>,
    toolbar: Retained<NSToolbar>,
    panes: Vec<Retained<NSScrollView>>,
    preferences: PreferencePickers,
    switches: Vec<SettingsSwitch>,
    message: Retained<NSTextField>,
}

// Home's notice card: padding around the text and the action buttons below it.
const NOTICE_PADDING: f64 = 24.0;
const NOTICE_BUTTON_WIDTH: f64 = 140.0;
const NOTICE_BUTTON_HEIGHT: f64 = 32.0;
const NOTICE_BUTTON_GAP: f64 = 12.0;

/// The primary Limen window.  This is deliberately separate from Settings:
/// lifecycle belongs in the app's Home, while settings only edit the next safe
/// launch configuration.
struct HomeViews {
    window: Retained<NSWindow>,
    presentation: HomePresentationHost,
    toolbar: Retained<NSToolbar>,
    notice_card: Retained<NSBox>,
    stopped_notice: Retained<NSTextField>,
    recovery_button: Retained<NSButton>,
    recover_button: Retained<NSButton>,
    force_stop_button: Retained<NSButton>,
    resume_disk_button: Retained<NSButton>,
    hide_notice_button: Retained<NSButton>,
    display_failed: Cell<bool>,
    setup: SetupView,
}

struct GuestControlRow {
    control: limen_protocol::GuestControl,
    slider: Retained<NSSlider>,
    value: Retained<NSTextField>,
    status: Retained<NSTextField>,
}

struct GuestControlViews {
    window: Retained<NSWindow>,
    rows: Vec<GuestControlRow>,
    model: RefCell<GuestControlsModel>,
    last_sample: Cell<Option<Instant>>,
    read_error: RefCell<Option<String>>,
}

struct RecoveryViews {
    window: Retained<NSWindow>,
    summary: Retained<NSTextField>,
    inspect: Retained<NSButton>,
    preserve: Retained<NSButton>,
    recover: Retained<NSButton>,
}

/// Native Home/Library controls. The title picker only contains guest-observed
/// titles; its stack picker distinguishes saved choices from guest eligibility.
struct DependencyViews {
    window: Retained<NSWindow>,
    summary: Retained<NSTextField>,
    picker: Retained<NSPopUpButton>,
    message: Retained<NSTextField>,
}

struct PreferencePickers {
    graphics_stack: Retained<NSPopUpButton>,
    api_stacks: Vec<(limen_core::GraphicsApiFamily, Retained<NSPopUpButton>)>,
    desktop: Retained<NSPopUpButton>,
    resolution: Retained<NSPopUpButton>,
    retina_scale: Retained<NSPopUpButton>,
    fullscreen: Retained<NSPopUpButton>,
    resize_policy: Retained<NSPopUpButton>,
    refresh_target: Retained<NSPopUpButton>,
    cpu_cores: Retained<NSPopUpButton>,
    memory: Retained<NSPopUpButton>,
    graphics_memory: Retained<NSPopUpButton>,
    resource_notice: Retained<NSTextField>,
    disk_size: Retained<NSPopUpButton>,
    disk_field: Retained<NSTextField>,
    disk_stepper: Retained<NSStepper>,
    disk_unit: Retained<NSPopUpButton>,
    disk_detail: Retained<NSTextField>,
    disk_path: std::path::PathBuf,
    update_backup: Retained<NSPopUpButton>,
    delete_backup: Retained<NSButton>,
    storage_summary: Retained<NSTextField>,
    linux_games_button: Retained<NSButton>,
    linux_games_size: Retained<NSTextField>,
    #[cfg(feature = "developer-tools")]
    linux_games_group: Retained<NSView>,
    telemetry_sharing: Retained<NSPopUpButton>,
    update_channel: Retained<NSPopUpButton>,
    update_checks: Retained<NSPopUpButton>,
    networking: Retained<NSPopUpButton>,
    developer_ssh: Retained<NSPopUpButton>,
    developer_console: Retained<NSPopUpButton>,
    audio: Retained<NSPopUpButton>,
    input: Retained<NSPopUpButton>,
    clipboard: Retained<NSPopUpButton>,
    fex_cache_policy: Retained<NSPopUpButton>,
    game_logs: Retained<NSPopUpButton>,
    graphics_options: Vec<GraphicsOptionPicker>,
    shared_folders: Retained<NSPopUpButton>,
    shared_folder_access: Retained<NSPopUpButton>,
    remove_shared_folder: Retained<NSButton>,
    add_shared_folder: Retained<NSButton>,
}

struct GraphicsOptionPicker {
    id: String,
    picker: Retained<NSPopUpButton>,
    hint: Retained<NSTextField>,
}

struct BootPreparation {
    receiver: Receiver<std::result::Result<(PreparedDisk, StorageMaintenance), SetupFailure>>,
    control: SetupControl,
    last_progress: Option<SetupProgress>,
}

struct LinuxGamesWorker {
    receiver: Receiver<std::result::Result<(), String>>,
    control: SetupControl,
    pending_titles: Vec<String>,
}

type AppUpdateResult = std::result::Result<Option<limen_core::updates::UpdateFeed>, String>;

struct AppDelegateIvars {
    gamepads: RefCell<crate::gamepads::Gamepads>,
    last_gamepads: Cell<limen_protocol::GamepadSnapshot>,
    gamepads_sent: Cell<Option<Instant>>,
    instance: OnceCell<SingleInstance>,
    model: RefCell<Option<SettingsModel>>,
    home_views: OnceCell<HomeViews>,
    settings_views: OnceCell<SettingsViews>,
    library_views: OnceCell<LibraryViews>,
    title_settings_views: OnceCell<TitleSettingsViews>,
    route_prompt_open: Cell<bool>,
    crash_sheet: RefCell<Option<crashes_ui::CrashSheet>>,
    rating_panel: RefCell<Option<telemetry_ui::RatingPanel>>,
    rating_checked: Cell<Option<Instant>>,
    crash_seen: RefCell<std::collections::BTreeSet<String>>,
    crash_since_ns: u64,
    diagnostics_pruned: Cell<Option<Instant>>,
    route_history_revision: Cell<Option<std::time::SystemTime>>,
    route_capability_revision: Cell<u64>,
    guest_control_views: OnceCell<GuestControlViews>,
    pending_library_launch: RefCell<Option<LibraryLaunchIntent>>,
    dependency_views: OnceCell<DependencyViews>,
    recovery_views: OnceCell<RecoveryViews>,
    resources: BundleResources,
    runtime_store: RuntimeStore,
    disks: DiskStore,
    application_support: PathBuf,
    controller: RefCell<VmController>,
    home_state: RefCell<HomeState>,
    recovery: RefCell<AsyncDiskRecovery>,
    recovery_service: Arc<DiskRecoveryService>,
    storage_worker: RefCell<Option<Receiver<std::result::Result<String, String>>>>,
    linux_games_worker: RefCell<Option<LinuxGamesWorker>>,
    linux_games_checked: Cell<bool>,
    linux_games_pruned: Cell<bool>,
    app_update: RefCell<Option<Receiver<AppUpdateResult>>>,
    app_update_download: RefCell<Option<Receiver<std::result::Result<PathBuf, String>>>>,
    app_update_started: Cell<bool>,
    app_update_explicit: Cell<bool>,
    update_boot_seen: Cell<bool>,
    boot_preparation: RefCell<Option<BootPreparation>>,
    presentation_timer: RefCell<Option<Retained<NSTimer>>>,
    last_runtime_revision: Cell<u64>,
    termination_pending: Cell<bool>,
    launch_bootstrapped: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and the instance is
    // confined to AppKit's main thread.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppDelegateIvars]
    struct AppDelegate;

    // SAFETY: NSObjectProtocol has no additional safety requirements.
    unsafe impl NSObjectProtocol for AppDelegate {}

    // SAFETY: These methods use NSApplicationDelegate's declared signatures.
    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn application_should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show_main_window();
            false
        }

        #[unsafe(method(applicationShouldTerminate:))]
        fn application_should_terminate(
            &self,
            _application: &NSApplication,
        ) -> NSApplicationTerminateReply {
            if self.ivars().linux_games_worker.borrow().is_some() {
                if let Some(worker) = self.ivars().linux_games_worker.borrow().as_ref() {
                    worker.control.cancel();
                }
                if let Some(preparation) = self.ivars().boot_preparation.borrow().as_ref() {
                    preparation.control.cancel();
                }
                if self.ivars().controller.borrow().owns_process() {
                    self.ivars().controller.borrow_mut().request_quit();
                }
                self.ivars().termination_pending.set(true);
                NSApplicationTerminateReply::TerminateLater
            } else if self.ivars().boot_preparation.borrow().is_some() {
                // Ask the worker to reap its owned downloader/extractor and
                // clean unpublished staging before AppKit exits. Keep partial
                // download bytes for resume on the next ordinary launch.
                if let Some(preparation) = self.ivars().boot_preparation.borrow().as_ref() {
                    preparation.control.cancel();
                }
                self.ivars().termination_pending.set(true);
                self.refresh("Cancelling setup…");
                NSApplicationTerminateReply::TerminateLater
            } else if self.ivars().storage_worker.borrow().is_some() {
                self.refresh("Limen is still cleaning up storage. Quit again when it finishes.");
                NSApplicationTerminateReply::TerminateCancel
            } else if self.vm_is_inactive() {
                self.end_home_presentation();
                if self.ivars().controller.borrow_mut().poll_telemetry_shutdown() && limen_app::prepared_shaders::shutdown_complete(&self.ivars().application_support) {
                    NSApplicationTerminateReply::TerminateNow
                } else {
                    self.ivars().termination_pending.set(true);
                    NSApplicationTerminateReply::TerminateLater
                }
            } else if self.ivars().recovery.borrow().is_active() {
                self.refresh("Disk recovery is still running. Quit again when it finishes.");
                NSApplicationTerminateReply::TerminateCancel
            } else if self.ivars().controller.borrow().owns_process() {
                self.ivars().controller.borrow_mut().request_quit();
                self.ivars().termination_pending.set(true);
                // Home is still visible until TerminateLater completes.
                // Keep the display channel alive while Linux flushes and
                // closes its desktop; only the controller requests power-off.
                self.refresh("Shutting Down…");
                NSApplicationTerminateReply::TerminateLater
            } else {
                self.refresh("Limen is still shutting down.");
                NSApplicationTerminateReply::TerminateCancel
            }
        }

        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, notification: &NSNotification) {
            let app = notification
                .object()
                .and_then(|object| object.downcast::<NSApplication>().ok())
                .expect("AppKit launch notification must name NSApplication");
            self.bootstrap_launch(&app);
        }
    }

    impl AppDelegate {
        #[unsafe(method(showCrashDetails:))]
        fn show_crash_details(&self, _sender: &AnyObject) {
            if let Some(sheet) = self.ivars().crash_sheet.borrow().as_ref() {
                sheet.alert.setAccessoryView(Some(&sheet.details));
                sheet.alert.layout();
            }
        }

        #[unsafe(method(copyCrashDetails:))]
        fn copy_crash_details(&self, _sender: &AnyObject) {
            if let Some(sheet) = self.ivars().crash_sheet.borrow().as_ref() {
                let board = objc2_app_kit::NSPasteboard::generalPasteboard();
                board.clearContents();
                // Scrubbed like a saved report: copied text often ends up in a public issue.
                let text = limen_app::telemetry_store::scrub_text(&sheet.crash.log, &telemetry_ui::personal_values());
                unsafe { board.setString_forType(&NSString::from_str(&text), objc2_app_kit::NSPasteboardTypeString); }
            }
        }

        #[unsafe(method(setupDetails:))]
        fn setup_details(&self, _sender: &AnyObject) {
            if let Some(home) = self.ivars().home_views.get() {
                let alert = objc2_app_kit::NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Setup Details"));
                let report = home.setup.report();
                let field = NSTextField::wrappingLabelWithString(&NSString::from_str(&report), self.mtm());
                field.setSelectable(true);
                field.setPreferredMaxLayoutWidth(480.0);
                field.sizeToFit();
                let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(self.mtm()), NSRect::new(NSPoint::ZERO, NSSize::new(480.0, 200.0)));
                scroll.setHasVerticalScroller(true);
                scroll.setDocumentView(Some(&field));
                alert.setAccessoryView(Some(&scroll));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.beginSheetModalForWindow_completionHandler(&home.window, None);
            }
        }

        #[unsafe(method(setupAction:))]
        fn setup_action(&self, _sender: &AnyObject) {
            let visible = self
                .ivars()
                .home_views
                .get()
                .is_some_and(|home| !home.setup.view.isHidden());
            let action = SetupAction::resolve(
                visible,
                self.ivars().boot_preparation.borrow().is_some(),
                self.ivars().controller.borrow().owns_process(),
                self.ivars().termination_pending.get(),
            );
            match action {
                SetupAction::Ignore => return,
                SetupAction::Cancel => {
                    if let Some(preparation) = self.ivars().boot_preparation.borrow().as_ref() {
                        preparation.control.cancel();
                    }
                    self.refresh_runtime("Cancelling setup…");
                    return;
                }
                SetupAction::Resume => {}
            }
            match self.request_default_vm_start() {
                Ok(message) => self.refresh(&message),
                Err(error) => self.refresh(&self.vm_start_error_message(&error)),
            }
        }

        #[unsafe(method(workspaceWillSleep:))]
        fn workspace_will_sleep(&self, _notification: &NSNotification) {
            self.stop_presentation_timer();
            if let Some(home) = self.ivars().home_views.get()
                && let Err(error) = home.presentation.prepare_for_host_sleep()
            {
                eprintln!("could not suspend Home presentation for host sleep: {error:#}");
            }
        }

        #[unsafe(method(workspaceDidWake:))]
        fn workspace_did_wake(&self, _notification: &NSNotification) {
            if let Some(home) = self.ivars().home_views.get()
                && let Err(error) = home.presentation.resume_from_host_sleep()
            {
                self.refresh_runtime(&format!(
                    "The display didn’t resume after sleep: {error:#}"
                ));
                return;
            }
            if self.ivars().controller.borrow().owns_process() {
                self.start_presentation_timer(self.current_refresh_hz());
            }
        }
    }

    // SAFETY: Only Home uses this delegate; secondary windows close independently.
    unsafe impl NSWindowDelegate for AppDelegate {
        #[unsafe(method(window:willUseFullScreenPresentationOptions:))]
        fn window_fullscreen_options(&self, _window: &NSWindow, proposed: NSApplicationPresentationOptions) -> NSApplicationPresentationOptions {
            // AppKit owns the intentional top-edge reveal, menu tracking and
            // hide delay. Do not invent a second hover strip over the guest.
            (proposed & !(NSApplicationPresentationOptions::HideDock | NSApplicationPresentationOptions::HideMenuBar))
                | NSApplicationPresentationOptions::FullScreen
                | NSApplicationPresentationOptions::AutoHideDock
                | NSApplicationPresentationOptions::AutoHideMenuBar
                | NSApplicationPresentationOptions::AutoHideToolbar
        }

        #[unsafe(method(windowWillStartLiveResize:))]
        fn window_will_start_live_resize(&self, _notification: &NSNotification) {
            self.prepare_home_resize();
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn window_did_end_live_resize(&self, _notification: &NSNotification) {
            self.prepare_home_resize();
            self.layout_home();
        }

        #[unsafe(method(windowWillEnterFullScreen:))]
        fn window_will_enter_fullscreen(&self, _notification: &NSNotification) {
            self.prepare_home_resize();
        }

        #[unsafe(method(windowWillExitFullScreen:))]
        fn window_will_exit_fullscreen(&self, _notification: &NSNotification) {
            self.prepare_home_resize();
        }

        #[unsafe(method(windowDidEnterFullScreen:))]
        fn window_did_enter_fullscreen(&self, _notification: &NSNotification) {
            self.layout_home();
        }

        #[unsafe(method(windowDidExitFullScreen:))]
        fn window_did_exit_fullscreen(&self, _notification: &NSNotification) {
            self.layout_home();
        }

        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _window: &NSWindow) -> bool {
            if self.vm_is_inactive() {
                true
            } else {
                NSApplication::sharedApplication(self.mtm()).terminate(None);
                false
            }
        }

        #[unsafe(method(windowDidResize:))]
        fn window_did_resize(&self, _notification: &NSNotification) {
            self.layout_home();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn window_did_change_backing(&self, _notification: &NSNotification) {
            self.layout_home();
        }

        #[unsafe(method(windowDidMiniaturize:))]
        fn window_did_miniaturize(&self, _notification: &NSNotification) {
            if let Some(home) = self.ivars().home_views.get()
                && let Err(error) = home.presentation.sync_host_visibility()
            {
                eprintln!("could not publish hidden Home state: {error:#}");
            }
            // The VMM stops presentation-only copies after the visibility
            // transition, so a minimized window does not need a display-rate
            // main-thread timer just to poll an empty broker.
            self.stop_presentation_timer();
        }

        #[unsafe(method(windowDidDeminiaturize:))]
        fn window_did_deminiaturize(&self, _notification: &NSNotification) {
            if let Some(home) = self.ivars().home_views.get()
                && let Err(error) = home.presentation.sync_host_visibility()
            {
                eprintln!("could not publish visible Home state: {error:#}");
            }
            if self.ivars().controller.borrow().owns_process() {
                self.start_presentation_timer(self.current_refresh_hz());
            }
        }

        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn window_did_change_occlusion_state(&self, _notification: &NSNotification) {
            if let Some(home) = self.ivars().home_views.get()
                && let Err(error) = home.presentation.sync_host_visibility()
            {
                eprintln!("could not publish Home occlusion state: {error:#}");
            }
        }

        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }
    }

    // SAFETY: AppDelegate is main-thread confined. The optional protocol
    // selectors are registered below with raw Objective-C return pointers so
    // objc2 can apply normal autorelease semantics for delegate-returned
    // objects.
    unsafe impl NSToolbarDelegate for AppDelegate {}

    // SAFETY: the Library table's data source and delegate methods below are
    // called on the main thread with AppKit's documented signatures.
    unsafe impl NSControlTextEditingDelegate for AppDelegate {}
    unsafe impl NSTableViewDataSource for AppDelegate {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows_in_table_view(&self, _table: &NSTableView) -> isize {
            self.ivars()
                .library_views
                .get()
                .map_or(0, |views| isize::try_from(views.rows.borrow().len()).unwrap_or(0))
        }
    }
    unsafe impl NSTableViewDelegate for AppDelegate {}

    impl AppDelegate {
        #[unsafe(method(tableView:viewForTableColumn:row:))]
        fn table_view_for_row(
            &self,
            table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: isize,
        ) -> *mut NSView {
            let Some(views) = self.ivars().library_views.get() else {
                return std::ptr::null_mut();
            };
            let Some(entry) = usize::try_from(row)
                .ok()
                .and_then(|row| views.rows.borrow().get(row).cloned())
            else {
                return std::ptr::null_mut();
            };
            Retained::autorelease_return(self.library_row_view(&entry, table.bounds().size.width))
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn table_view_selection_did_change(&self, _notification: &NSNotification) {
            let Some(views) = self.ivars().library_views.get() else {
                return;
            };
            if views.reloading.get() {
                return;
            }
            let id = usize::try_from(views.table.selectedRow())
                .ok()
                .and_then(|row| views.rows.borrow().get(row).map(|row| row.id.clone()));
            if id.is_some() && id != *views.selected_title_id.borrow() {
                views.pending_app_selection.borrow_mut().take();
                views.message.replace(None);
                *views.selected_title_id.borrow_mut() = id;
                self.refresh_library_contents();
            }
        }

        #[unsafe(method(filterLibrary:))]
        fn filter_library(&self, _sender: &AnyObject) {
            self.refresh_library_contents();
        }
    }

    impl AppDelegate {
        #[unsafe(method(toolbar:itemForItemIdentifier:willBeInsertedIntoToolbar:))]
        fn toolbar_item(
            &self,
            _toolbar: &NSToolbar,
            item_identifier: &NSToolbarItemIdentifier,
            _flag: bool,
        ) -> *mut NSToolbarItem {
            if let Some(index) = SETTINGS_PANES.iter().position(|pane| pane.0 == item_identifier.to_string()) {
                let (_, label, symbol) = SETTINGS_PANES[index];
                let actions = [sel!(settingsGeneral:), sel!(settingsDisplay:), sel!(settingsGraphics:), sel!(settingsSharing:), sel!(settingsAdvanced:)];
                return Retained::autorelease_return(self.make_home_toolbar_item(item_identifier, label, symbol, label, actions[index]));
            }
            let item = match item_identifier.to_string().as_str() {
                HOME_TOOLBAR_INPUT => Some(self.make_home_toolbar_item(
                    item_identifier, "Mouse Capture", "cursorarrow.rays",
                    "Capture the mouse and keyboard. Press ⌘⎋ to release them, or Control–Option to release the mouse.", sel!(togglePointerCapture:),
                )),
                HOME_TOOLBAR_START => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Start",
                    "play.fill",
                    "Start Limen",
                    sel!(startVm:),
                )),
                HOME_TOOLBAR_LIBRARY => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Library",
                    "square.grid.2x2",
                    "Open the Library to play an app",
                    sel!(showLibrary:),
                )),
                HOME_TOOLBAR_FULLSCREEN => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Full Screen",
                    "arrow.up.left.and.arrow.down.right",
                    "Enter or leave full screen",
                    sel!(toggleHomeFullscreen:),
                )),
                HOME_TOOLBAR_SETTINGS => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Settings",
                    "gearshape",
                    "Open Settings",
                    sel!(showSettings:),
                )),
                HOME_TOOLBAR_DESKTOP => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Desktop",
                    "menubar.dock.rectangle",
                    "Show the desktop",
                    sel!(guestShowDesktop:),
                )),
                HOME_TOOLBAR_WINDOWS => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Windows",
                    "macwindow.on.rectangle",
                    "Switch to another window",
                    sel!(guestWindowList:),
                )),
                HOME_TOOLBAR_CLOSE_WINDOW => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Close Window",
                    "xmark.rectangle",
                    "Close the front window",
                    sel!(guestCloseWindow:),
                )),
                HOME_TOOLBAR_GUEST_CONTROLS => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Sound & Brightness",
                    "slider.horizontal.3",
                    "Adjust sound and brightness",
                    sel!(showGuestControls:),
                )),
                HOME_TOOLBAR_POWER => Some(self.make_home_toolbar_item(
                    item_identifier,
                    "Shut Down",
                    "power",
                    "Shut down Limen",
                    sel!(stopVm:),
                )),
                _ => None,
            };
            item.map_or(std::ptr::null_mut(), Retained::autorelease_return)
        }

        #[unsafe(method(toolbarDefaultItemIdentifiers:))]
        fn toolbar_default_items(
            &self,
            toolbar: &NSToolbar,
        ) -> *mut NSArray<NSToolbarItemIdentifier> {
            Retained::autorelease_return(Self::toolbar_identifiers(toolbar))
        }

        #[unsafe(method(toolbarAllowedItemIdentifiers:))]
        fn toolbar_allowed_items(
            &self,
            toolbar: &NSToolbar,
        ) -> *mut NSArray<NSToolbarItemIdentifier> {
            Retained::autorelease_return(Self::toolbar_identifiers(toolbar))
        }

        #[unsafe(method(toolbarSelectableItemIdentifiers:))]
        fn toolbar_selectable_items(&self, toolbar: &NSToolbar) -> *mut NSArray<NSToolbarItemIdentifier> {
            let items = if toolbar.identifier().to_string() == SETTINGS_TOOLBAR {
                Self::toolbar_identifiers(toolbar)
            } else {
                NSArray::from_slice(&[])
            };
            Retained::autorelease_return(items)
        }

        #[unsafe(method(settingsGeneral:))]
        fn settings_general(&self, _sender: &AnyObject) { self.show_settings_pane(0); }
        #[unsafe(method(settingsDisplay:))]
        fn settings_display(&self, _sender: &AnyObject) { self.show_settings_pane(1); }
        #[unsafe(method(settingsGraphics:))]
        fn settings_graphics(&self, _sender: &AnyObject) { self.show_settings_pane(2); }
        #[unsafe(method(settingsSharing:))]
        fn settings_sharing(&self, _sender: &AnyObject) { self.show_settings_pane(3); }
        #[unsafe(method(settingsAdvanced:))]
        fn settings_advanced(&self, _sender: &AnyObject) { self.show_settings_pane(4); }
        #[unsafe(method(settingsDone:))]
        fn settings_done(&self, _sender: &AnyObject) {
            if let Some(views) = self.ivars().settings_views.get() {
                views.window.close();
            }
        }

        #[unsafe(method(cycleResolution:))]
        fn cycle_resolution(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.cycle_resolution();
                Ok(())
            });
        }

        #[unsafe(method(toggleRetina:))]
        fn toggle_retina(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_retina_scale();
                Ok(())
            });
        }

        #[unsafe(method(toggleFullscreen:))]
        fn toggle_fullscreen(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_fullscreen();
                Ok(())
            });
        }

        #[unsafe(method(guestShowDesktop:))]
        fn guest_show_desktop(&self, _sender: &AnyObject) {
            if self.ivars().controller.borrow().guest_windows().is_some() {
                self.send_window_request(&limen_protocol::WindowRequest::ShowDesktop);
            } else {
                self.send_guest_chord(&[KEY_LEFTMETA, KEY_D]);
                self.refresh("Showing the desktop.");
            }
        }

        #[unsafe(method(guestWindowList:))]
        fn guest_window_list(&self, _sender: &AnyObject) {
            if std::env::var("LIMEN_UNQUALIFIED_OVERVIEW").as_deref() == Ok("1") {
                self.send_window_request(&limen_protocol::WindowRequest::Overview);
            } else {
                self.show_guest_window_picker();
            }
        }

        #[unsafe(method(guestCloseWindow:))]
        fn guest_close_window(&self, _sender: &AnyObject) {
            let terminate = self.ivars().controller.borrow().window_terminate_available().map(str::to_owned);
            if let Some(id) = terminate {
                let title = self.ivars().controller.borrow().guest_windows()
                    .and_then(|r| r.windows.iter().find(|w| w.id == id))
                    .map_or_else(|| "This app".to_owned(), |w| w.title.clone());
                let alert = objc2_app_kit::NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str(&format!("“{title}” didn’t close.")));
                alert.setInformativeText(&NSString::from_str("Force quit it? Unsaved progress will be lost, and its other windows will close too."));
                alert.addButtonWithTitle(&NSString::from_str("Cancel"));
                alert.addButtonWithTitle(&NSString::from_str("Force Quit"));
                if alert.runModal() == 1001 {
                    self.send_window_request(&limen_protocol::WindowRequest::Terminate { id });
                }
                return;
            }
            let report = self.ivars().controller.borrow().guest_windows().cloned();
            if let Some(report) = report {
                if let Some(window) = report.windows.iter().find(|w| w.active) {
                    self.send_window_request(&limen_protocol::WindowRequest::Close { id: window.id.clone() });
                } else {
                    self.refresh("No window is in front. Use Windows to choose one.");
                }
            } else {
                self.send_guest_chord(&[KEY_LEFTALT, KEY_F4]);
                self.refresh("Asked the window to close.");
            }
        }

        #[unsafe(method(showGuestControls:))]
        fn show_guest_controls(&self, _sender: &AnyObject) {
            if let Some(home) = self.ivars().home_views.get() {
                home.presentation.release_guest_input();
            }
            let views = self.ivars().guest_control_views.get_or_init(|| self.create_guest_controls());
            views.last_sample.set(None);
            views.window.makeKeyAndOrderFront(None);
            self.refresh_guest_controls();
        }

        #[unsafe(method(setGuestVolume:))]
        fn set_guest_volume(&self, sender: &NSSlider) {
            self.set_guest_control(limen_protocol::GuestControl::Volume, sender.integerValue());
        }

        #[unsafe(method(setGuestBrightness:))]
        fn set_guest_brightness(&self, sender: &NSSlider) {
            self.set_guest_control(limen_protocol::GuestControl::Brightness, sender.integerValue());
        }

        #[unsafe(method(togglePerformanceOverlay:))]
        fn toggle_performance_overlay(&self, sender: &NSMenuItem) {
            if let Some(home) = self.ivars().home_views.get() {
                home.presentation.toggle_stats_overlay();
                sender.setState(isize::from(home.presentation.stats_overlay_visible()));
            }
        }

        #[unsafe(method(togglePointerCapture:))]
        fn toggle_pointer_capture(&self, _sender: &AnyObject) {
            if let Some(home)=self.ivars().home_views.get() { home.presentation.toggle_pointer_capture(); }
        }

        #[unsafe(method(releaseGuestInput:))]
        fn release_guest_input(&self, _sender: &AnyObject) {
            if let Some(home) = self.ivars().home_views.get() {
                home.presentation.release_guest_input();
            }
            self.refresh("Mouse and keyboard released. Click the desktop to use them again.");
        }

        #[unsafe(method(toggleHomeFullscreen:))]
        fn toggle_home_fullscreen(&self, _sender: &AnyObject) {
            if let Some(home) = self.ivars().home_views.get() {
                self.prepare_home_resize();
                home.window.toggleFullScreen(None);
            }
        }

        #[unsafe(method(toggleResizePolicy:))]
        fn toggle_resize_policy(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_resize_policy();
                Ok(())
            });
        }

        #[unsafe(method(cycleRefreshTarget:))]
        fn cycle_refresh_target(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.cycle_refresh_target();
                Ok(())
            });
        }

        #[unsafe(method(toggleNetworking:))]
        fn toggle_networking(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_networking();
                Ok(())
            });
        }

        #[unsafe(method(toggleAudio:))]
        fn toggle_audio(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_audio();
                Ok(())
            });
        }

        #[unsafe(method(toggleInput:))]
        fn toggle_input(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_input();
                Ok(())
            });
        }

        #[unsafe(method(selectGraphicsStack:))]
        fn select_graphics_stack(&self, _sender: &AnyObject) {
            let selected = self
                .ivars()
                .settings_views
                .get()
                .map_or(-1, |views| views.preferences.graphics_stack.indexOfSelectedItem());
            match usize::try_from(selected).context("no graphics stack was selected") {
                Ok(index) => self.change(|model| model.select_api_stack(limen_core::GraphicsApiFamily::D3d11, index + 1)),
                Err(error) => {
                    self.refresh(&format!("Couldn’t change the graphics setting: {error:#}"));
                }
            }
        }

        #[unsafe(method(selectApiStack:))]
        fn select_api_stack(&self, sender: &AnyObject) {
            let choice = self.ivars().settings_views.get().and_then(|views| {
                views.preferences.api_stacks.iter().find(|(_, picker)| std::ptr::eq(std::ptr::from_ref(&**picker).cast::<AnyObject>(), std::ptr::from_ref(sender)))
                    .map(|(api, picker)| (*api, picker.indexOfSelectedItem()))
            });
            if let Some((api, index)) = choice && let Ok(index) = usize::try_from(index) {
                self.change(|model| model.select_api_stack(api, index + 1));
            }
        }

        #[unsafe(method(selectResolution:))]
        fn select_resolution(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.resolution, SettingsModel::select_resolution);
        }

        #[unsafe(method(selectDesktopProfile:))]
        fn select_desktop_profile(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.desktop, SettingsModel::select_desktop_choice);
        }

        #[unsafe(method(selectRetinaScale:))]
        fn select_retina_scale(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.retina_scale, SettingsModel::select_retina_scale);
        }

        #[unsafe(method(selectFullscreen:))]
        fn select_fullscreen(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.fullscreen, SettingsModel::select_fullscreen);
        }

        #[unsafe(method(selectResizePolicy:))]
        fn select_resize_policy(&self, _sender: &AnyObject) {
            self.change_selected(
                |views| &views.preferences.resize_policy,
                SettingsModel::select_resize_policy,
            );
        }

        #[unsafe(method(selectRefreshTarget:))]
        fn select_refresh_target(&self, _sender: &AnyObject) {
            self.change_selected(
                |views| &views.preferences.refresh_target,
                SettingsModel::select_refresh_target,
            );
        }

        #[unsafe(method(selectCpuCores:))]
        fn select_cpu_cores(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.cpu_cores, SettingsModel::select_cpu_cores);
        }

        #[unsafe(method(selectMemory:))]
        fn select_memory(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.memory, SettingsModel::select_memory);
        }

        #[unsafe(method(selectGraphicsMemory:))]
        fn select_graphics_memory(&self, _sender: &AnyObject) {
            self.change_selected(
                |views| &views.preferences.graphics_memory,
                SettingsModel::select_graphics_memory,
            );
        }

        #[unsafe(method(selectDiskSize:))]
        fn select_disk_size(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.disk_size, SettingsModel::select_disk_size);
        }

        #[unsafe(method(changeDiskSize:))]
        fn change_disk_size(&self, sender: &AnyObject) {
            self.apply_disk_size(sender);
        }

        #[unsafe(method(hideShaderNotice:))]
        fn hide_shader_notice(&self, _sender: &AnyObject) {
            self.ivars().controller.borrow_mut().hide_shader_activity_card();
            // The subtitle keeps the hidden progress visible.
            let subtitle = self.ivars().controller.borrow().shader_activity_notice();
            self.refresh_home(subtitle.as_deref().unwrap_or(""));
        }

        #[unsafe(method(resumeDiskIo:))]
        fn resume_disk_io(&self, _sender: &AnyObject) {
            let result = self.ivars().controller.borrow().resume_disk_io();
            match result {
                Ok(()) => self.refresh("Resuming…"),
                Err(error) => self.refresh(&format!("Couldn’t resume: {error:#}")),
            }
        }

        #[unsafe(method(selectUpdateBackup:))]
        fn select_update_backup(&self, _sender: &AnyObject) {
            let enabled = self.create_settings_window(self.mtm()).preferences.update_backup.indexOfSelectedItem() == 1;
            match limen_app::machine_storage::set_update_backup(&self.ivars().disks, enabled) {
                Ok(()) => self.refresh("Backup setting saved."),
                Err(error) => self.refresh(&format!("Couldn’t save the backup setting: {error:#}")),
            }
        }

        #[unsafe(method(selectTelemetrySharing:))]
        fn select_telemetry_sharing(&self, _sender: &AnyObject) {
            let index = self.create_settings_window(self.mtm()).preferences.telemetry_sharing.indexOfSelectedItem();
            let choice = if index == 2 { ConsentChoice::Granted } else { ConsentChoice::Declined };
            match self.record_telemetry_choice(choice) {
                Ok(()) if choice == ConsentChoice::Granted && limen_app::telemetry::uploads_built_in() => self.refresh("Thank you. Anonymous summaries will be shared."),
                Ok(()) if choice == ConsentChoice::Granted => self.refresh("Sharing is on. This test build doesn’t send summaries."),
                Ok(()) => self.refresh("Anonymous summaries won’t be shared. Session history stays on this Mac."),
                Err(error) => self.refresh(&format!("Couldn’t save your sharing choice: {error:#}")),
            }
        }

        #[unsafe(method(selectUpdateChannel:))]
        fn select_update_channel(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.update_channel, SettingsModel::select_update_channel);
        }

        #[unsafe(method(selectUpdateChecks:))]
        fn select_update_checks(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.update_checks, SettingsModel::select_update_checks);
        }

        #[unsafe(method(checkAppUpdates:))]
        fn check_app_updates(&self, _sender: &AnyObject) {
            self.ivars().app_update_explicit.set(true);
            self.start_app_update();
        }

        #[unsafe(method(showTelemetryNotice:))]
        fn show_telemetry_notice(&self, _sender: &AnyObject) {
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str("What Limen Shares"));
            alert.setInformativeText(&NSString::from_str(limen_app::telemetry::PRIVACY_NOTICE));
            alert.addButtonWithTitle(&NSString::from_str("OK"));
            alert.runModal();
        }

        #[unsafe(method(deleteUpdateBackup:))]
        fn delete_update_backup(&self, _sender: &AnyObject) {
            self.start_storage_cleanup(false);
        }

        #[unsafe(method(deleteOldGenerations:))]
        fn delete_old_generations(&self, _sender: &AnyObject) {
            self.offer_legacy_cleanup(false);
        }

        #[unsafe(method(retryStorageCleanup:))]
        fn retry_storage_cleanup(&self, _sender: &AnyObject) {
            if !self.vm_is_inactive() || self.ivars().storage_worker.borrow().is_some() {
                self.refresh("Shut down Limen and wait for setup or recovery to finish, then try again.");
                return;
            }
            self.start_automatic_storage_cleanup();
            self.refresh("Cleaning up storage…");
        }

        /// An on/off row selects its hidden picker's item and sends that
        /// picker's own action, so saving stays in one place.
        #[unsafe(method(toggleSettingsSwitch:))]
        fn toggle_settings_switch(&self, sender: &AnyObject) {
            let Some(views) = self.ivars().settings_views.get() else {
                return;
            };
            let Some(row) = views
                .switches
                .iter()
                .find(|row| std::ptr::eq(Retained::as_ptr(&row.switch).cast(), sender))
            else {
                return;
            };
            row.picker.selectItemAtIndex(row.selected_index());
            // SAFETY: the picker's target and action were set by
            // bind_settings_choice and take a single sender.
            unsafe { row.picker.sendAction_to(row.picker.action(), row.picker.target().as_deref()) };
            row.sync();
        }

        #[unsafe(method(selectNetworking:))]
        fn select_networking(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.networking, SettingsModel::select_networking);
        }

        #[unsafe(method(selectDeveloperSsh:))]
        fn select_developer_ssh(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.developer_ssh, SettingsModel::select_developer_ssh);
        }

        #[unsafe(method(selectDeveloperConsole:))]
        fn select_developer_console(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.developer_console, SettingsModel::select_developer_console);
        }

        #[unsafe(method(copyDeveloperSsh:))]
        fn copy_developer_ssh(&self, _sender: &AnyObject) {
            use std::io::Write as _;
            if !developer_mode() { return; }
            let command = limen_app::developer_access::ssh_command(self.ivars().disks.data_root());
            let result = (|| -> Result<()> {
                let mut child = limen_host_tools::env::command("/usr/bin/pbcopy")
                    .stdin(std::process::Stdio::piped()).spawn()?;
                child.stdin.take().context("clipboard input unavailable")?.write_all(command.as_bytes())?;
                anyhow::ensure!(child.wait()?.success(), "could not copy SSH command");
                Ok(())
            })();
            self.refresh(&result.map_or_else(|error| format!("Couldn’t copy the command: {error:#}"), |()| "SSH command copied. Turn on SSH access and restart Limen to connect.".to_owned()));
        }

        #[unsafe(method(showSessionLogs:))]
        fn show_session_logs(&self, _sender: &AnyObject) {
            let folder = self.ivars().disks.session_logs_root();
            let result = std::fs::create_dir_all(&folder).and_then(|()| {
                limen_host_tools::env::command("/usr/bin/open").arg(&folder).spawn().map(|_| ())
            });
            if let Err(error) = result {
                eprintln!("could not show session logs: {error:#}");
                self.refresh("Couldn’t open the logs folder. Try again.");
            }
        }

        #[unsafe(method(selectAudio:))]
        fn select_audio(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.audio, SettingsModel::select_audio);
        }

        #[unsafe(method(selectInput:))]
        fn select_input(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.input, SettingsModel::select_input);
        }

        #[unsafe(method(selectClipboard:))]
        fn select_clipboard(&self, _sender: &AnyObject) {
            let result = (|| -> Result<ClipboardSharing> {
                let views = self.ivars().settings_views.get().context("preferences view was released")?;
                let index = usize::try_from(views.preferences.clipboard.indexOfSelectedItem())
                    .context("no clipboard direction was selected")?;
                let mut stored = self.ivars().model.borrow_mut();
                let model = stored.as_mut().context("settings model was released")?;
                model.select_clipboard(index)?;
                model.save()?;
                Ok(model.preferences().vm.clipboard)
            })();
            let message = match result {
                Ok(mode) => match self.ivars().home_views.get().map_or(Ok(false), |home| {
                    home.presentation.set_clipboard_mode(mode)
                }) {
                    Ok(true) if mode == ClipboardSharing::Off =>
                        "Saved. Clipboard sharing is off.".to_owned(),
                    Ok(true) => "Saved. Copy the text again to share it.".to_owned(),
                    Ok(false) => "Saved. Applies the next time Limen starts.".to_owned(),
                    Err(_) => "Saved. Restart Limen to apply it.".to_owned(),
                },
                Err(error) => format!("Couldn’t save the clipboard setting: {error:#}"),
            };
            self.refresh(&message);
            if let Some(views) = self.ivars().settings_views.get() {
                views.message.setStringValue(&NSString::from_str(&message));
            }
        }

        #[unsafe(method(selectSharedFolder:))]
        fn select_shared_folder(&self, _sender: &AnyObject) {
            self.refresh_shared_folders();
        }

        #[unsafe(method(selectSharedFolderAccess:))]
        fn select_shared_folder_access(&self, _sender: &AnyObject) {
            let Some(views) = self.ivars().settings_views.get() else { return };
            let folder = views.preferences.shared_folders.indexOfSelectedItem();
            self.change_selected(
                |views| &views.preferences.shared_folder_access,
                |model, access| {
                    let folder = usize::try_from(folder).context("no shared folder is selected")?;
                    model.select_shared_folder_access(folder, access)
                },
            );
            self.publish_shared_folders();
        }

        #[unsafe(method(addSharedFolder:))]
        fn add_shared_folder(&self, _sender: &AnyObject) {
            let Some(path) = self.choose_folder() else { return };
            let mut added = None;
            self.change(|model| {
                added = Some(model.add_shared_folder(path)?);
                Ok(())
            });
            if let (Some(index), Some(views)) = (added, self.ivars().settings_views.get()) {
                Self::select_picker(&views.preferences.shared_folders, index);
            }
            self.refresh_shared_folders();
            if added.is_some() {
                self.publish_shared_folders();
            }
        }

        #[unsafe(method(removeSharedFolder:))]
        fn remove_shared_folder(&self, _sender: &AnyObject) {
            self.change_selected(
                |views| &views.preferences.shared_folders,
                SettingsModel::remove_shared_folder,
            );
            self.refresh_shared_folders();
            self.publish_shared_folders();
        }

        #[unsafe(method(selectGameLogs:))]
        fn select_game_logs(&self, _sender: &AnyObject) {
            self.change_selected(|views| &views.preferences.game_logs, SettingsModel::select_game_logs);
        }

        #[unsafe(method(selectFexCachePolicy:))]
        fn select_fex_cache_policy(&self, _sender: &AnyObject) {
            self.change_selected(
                |views| &views.preferences.fex_cache_policy,
                SettingsModel::select_fex_cache_policy,
            );
        }

        #[unsafe(method(selectGraphicsOption:))]
        fn select_graphics_option(&self, sender: &AnyObject) {
            // Each catalogue option picker carries its stable position in the
            // catalogue as an AppKit tag. The model still applies by option
            // ID, so the UI never turns a popup selection into an env var.
            let option = self
                .ivars()
                .settings_views
                .get()
                .and_then(|views| {
                    let index: isize = unsafe { msg_send![sender, tag] };
                    usize::try_from(index)
                        .ok()
                        .and_then(|index| views.preferences.graphics_options.get(index))
                        .map(|option| option.id.clone())
                });
            let selected: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
            let result = option
                .context("graphics option picker was released")
                .and_then(|option| {
                    usize::try_from(selected).context("no graphics option value was selected").map(
                        |selected| (option, selected),
                    )
                });
            match result {
                Ok((option, selected)) => {
                    self.change(|model| model.select_graphics_option(&option, selected));
                }
                Err(error) => self.refresh(&format!("Couldn’t change the graphics option: {error:#}")),
            }
        }

        #[unsafe(method(cycleDrawableDepth:))]
        fn cycle_drawable_depth(&self, _sender: &AnyObject) {
            self.change(SettingsModel::cycle_drawable_depth);
        }

        #[unsafe(method(toggleGraphicsDiagnostics:))]
        fn toggle_graphics_diagnostics(&self, _sender: &AnyObject) {
            self.change(|model| {
                model.toggle_graphics_diagnostics();
                Ok(())
            });
        }

        #[unsafe(method(startVm:))]
        fn start_vm(&self, _sender: &AnyObject) {
            match self.request_default_vm_start() {
                Ok(message) => self.refresh(&message),
                Err(error) => self.refresh(&self.vm_start_error_message(&error)),
            }
        }

        #[unsafe(method(startSelectedGame:))]
        fn start_selected_game(&self, _sender: &AnyObject) {
            let result = self.queue_library_game(false);
            let message = result.unwrap_or_else(|error| { eprintln!("Library launch: {error:#}"); "Couldn’t start the app. Choose Help → Report a Problem… for help.".into() });
            self.refresh_library();
            self.set_library_message(&message);
            self.poll_library_launch();
            self.poll_route_prompt();
        }

        #[unsafe(method(stopVm:))]
        fn stop_vm(&self, _sender: &AnyObject) {
            let result = self
                .ivars()
                .controller
                .borrow_mut()
                .request_graceful_stop();
            match result {
                Ok(()) => {
                    // Power does not close the presentation window. Continue
                    // servicing it until the guest has actually powered off.
                    self.refresh("Shutting Down…");
                }
                Err(error) => self.refresh(&format!(
                    "Couldn’t shut down Limen: {error:#}"
                )),
            }
        }

        #[unsafe(method(forceStopVm:))]
        fn force_stop_vm(&self, _sender: &AnyObject) {
            if !self.ivars().controller.borrow().force_stop_available() {
                self.refresh("Force Stop is available if shutdown gets stuck.");
                return;
            }
            let result = self.ivars().controller.borrow_mut().force_stop();
            match result {
                Ok(()) => {
                    self.end_home_presentation();
                    self.refresh("Limen was force-stopped. Check the disk before playing again.");
                }
                Err(error) => self.refresh(&format!("Couldn’t force-stop Limen: {error:#}")),
            }
        }

        #[unsafe(method(checkVmStatus:))]
        fn check_vm_status(&self, _sender: &AnyObject) {
            match self.poll_vm_status_message() {
                Ok(message) => self.refresh(&message),
                Err(error) => self.refresh(&format!("Couldn’t check Limen’s status: {error:#}")),
            }
        }

        #[unsafe(method(showDiskRecovery:))]
        fn show_disk_recovery(&self, _sender: &AnyObject) {
            let views = self.create_recovery_window(self.mtm());
            self.refresh_recovery();
            views.window.makeKeyAndOrderFront(None);
        }

        #[unsafe(method(inspectDisk:))]
        fn inspect_disk(&self, _sender: &AnyObject) {
            self.start_disk_recovery(DiskRecoveryOperation::Inspect);
        }

        #[unsafe(method(preserveDisk:))]
        fn preserve_disk(&self, _sender: &AnyObject) {
            self.start_disk_recovery(DiskRecoveryOperation::Preserve);
        }

        #[unsafe(method(recoverDisk:))]
        fn recover_disk(&self, _sender: &AnyObject) {
            self.start_disk_recovery(DiskRecoveryOperation::Recover);
        }

        #[unsafe(method(pollRecoveryTimer:))]
        fn poll_recovery_timer(&self, _sender: &AnyObject) {
            self.poll_rating_panel();
            if limen_app::prepared_shaders::take_changed() {
                self.refresh_library_contents();
            }
            self.poll_linux_games();
            self.poll_game_crashes();
            self.poll_app_update();
            let storage_result = poll_storage_result(&mut self.ivars().storage_worker.borrow_mut());
            if let Some(result) = storage_result {
                let message = result.unwrap_or_else(|error| format!("Storage cleanup didn’t finish: {error}"));
                let message = with_session_failure(self.ivars().controller.borrow().lifecycle(), &message);
                self.refresh(&message);
            }
            if let Some(instance) = self.ivars().instance.get() {
                match instance.take_activation() {
                    Ok(true) => self.show_main_window(),
                    Ok(false) => {},
                    Err(error) => eprintln!("Limen activation failed: {error:#}"),
                }
            }
            self.poll_boot_preparation();
            let before = self.ivars().recovery.borrow().state().clone();
            self.ivars().recovery.borrow_mut().poll();
            if self.ivars().recovery.borrow().state() != &before {
                let message = self.ivars().recovery.borrow().state().summary();
                self.refresh_runtime(&message);
            }

            if self.ivars().controller.borrow().owns_process() {
                match self.poll_vm_status_message() {
                    Ok(message) => {
                        if !self.ivars().controller.borrow().owns_process() {
                            self.end_home_presentation();
                        }
                        let revision = self.ivars().controller.borrow().revision();
                        if self.ivars().last_runtime_revision.replace(revision) != revision {
                            self.refresh_runtime(&message);
                        }
                    }
                    Err(error) => {
                        self.refresh_runtime(&format!("Couldn’t check Limen’s status: {error:#}"));
                    }
                }
            }

            self.poll_library_launch();
            self.refresh_guest_controls();
            self.poll_route_prompt();

            if self.ivars().termination_pending.get()
                && self.ivars().linux_games_worker.borrow().is_none()
                && self.vm_is_inactive()
                && self.ivars().controller.borrow_mut().poll_telemetry_shutdown()
                && limen_app::prepared_shaders::shutdown_complete(&self.ivars().application_support)
            {
                self.ivars().termination_pending.set(false);
                self.end_home_presentation();
                NSApplication::sharedApplication(self.mtm())
                    .replyToApplicationShouldTerminate(true);
            }
        }

        #[unsafe(method(autoBootTimer:))]
        fn auto_boot_timer(&self, _sender: &AnyObject) {
            let offered = self.ivars().disks.default_machine_record_path().with_file_name("storage-cleanup-offered-v1");
            if !offered.exists() && !limen_app::runtime_migration::has_pending_update(&self.ivars().disks) {
                self.offer_legacy_cleanup(true);
                if let Some(parent) = offered.parent() && parent.exists() {
                    let _ = std::fs::write(&offered, b"offered\n");
                }
            }
            // Defer runtime download/install and first personal-disk creation
            // until AppKit has had a chance to present Home. If the player
            // already started a session (or recovery became active), this
            // one-shot simply becomes a no-op.
            if self.should_auto_boot() {
                match self.request_default_vm_start() {
                    Ok(message) => self.refresh(&message),
                    Err(error) => self.refresh(&self.vm_start_error_message(&error)),
                }
            } else {
                self.start_automatic_storage_cleanup();
            }
        }

        #[unsafe(method(pollPresentationTimer:))]
        fn poll_presentation_timer(&self, _sender: &AnyObject) {
            let controllers_supported = self.ivars().controller.borrow().gamepads_available();
            if controllers_supported
                && let Some(home) = self.ivars().home_views.get()
            {
                let pads = objc2::rc::autoreleasepool(|_| self.ivars().gamepads.borrow_mut().sample(home.window.isKeyWindow()));
                if pads != self.ivars().last_gamepads.get()
                    || (pads.iter().any(Option::is_some) && self.ivars().gamepads_sent.get().is_none_or(|last| last.elapsed() >= Duration::from_millis(250)))
                {
                    match self.ivars().controller.borrow_mut().send_gamepads(pads) {
                        Ok(()) => {
                            self.ivars().last_gamepads.set(pads);
                            self.ivars().gamepads_sent.set(Some(Instant::now()));
                        }
                        Err(error) => eprintln!("controller forwarding: {error:#}"),
                    }
                }
            }
            if !self.ivars().controller.borrow().owns_process() {
                return;
            }
            if let Some(home) = self.ivars().home_views.get() {
                home.presentation.update_display_ownership(self.ivars().controller.borrow().guest_windows());
                home.presentation.update_guest_display(self.ivars().controller.borrow().display_report());
                self.ivars().controller.borrow_mut().observe_displayed(home.presentation.displayed_count());
                if let Err(error) = objc2::rc::autoreleasepool(|_| home.presentation.poll()) {
                    self.ivars().controller.borrow().record_session_diagnostic(&format!("Guest display failed: {error:#}"));
                    home.display_failed.set(true);
                    home.presentation.request_close();
                    self.end_home_presentation();
                    self.refresh(&format!("The display stopped: {error:#}"));
                } else if let Some(warning) = home.presentation.take_mode_warning() {
                    self.ivars().controller.borrow().record_session_diagnostic(&warning);
                    self.refresh(&warning);
                    if let Some(settings) = self.ivars().settings_views.get() {
                        settings.message.setStringValue(&NSString::from_str(&warning));
                    }
                }
            }
        }

        #[unsafe(method(refreshLibrary:))]
        fn refresh_library_action(&self, _sender: &AnyObject) {
            if !self.ivars().controller.borrow().owns_process() {
                self.refresh_library_contents();
                self.set_library_message("Start Limen to look for installed apps.");
                return;
            }
            let result = (|| -> Result<()> {
                self.ivars().controller.borrow_mut().poll()?;
                if self.ivars().controller.borrow().owns_process() {
                    self.ivars().controller.borrow_mut()
                        .request_window(&limen_protocol::WindowRequest::RefreshLibrary)?;
                }
                Ok(())
            })();
            // Explicit Library actions never depend on Settings visibility.
            self.refresh_library_contents();
            if let Err(error) = result {
                eprintln!("Library refresh: {error:#}");
                self.set_library_message("Couldn’t refresh the Library. Try again.");
            }
        }

        #[unsafe(method(addLibraryApp:))]
        fn add_library_app(&self, _sender: &AnyObject) {
            if let Some(views) = self.ivars().library_views.get() {
                views.pending_app_selection.borrow_mut().take();
            }
            let discovery_id = self.ivars().library_views.get()
                .and_then(|views| views.selected_title_id.borrow().clone())
                .filter(|id| limen_protocol::valid_discovery_app_id(id));
            let linking = discovery_id.is_some();
            let result = if let Some(id) = discovery_id {
                self.ivars().controller.borrow_mut().request_link_app(&id)
            } else {
                self.ivars().controller.borrow_mut().request_add_app()
            };
            match result {
                Ok(_) => self.set_library_message("Choose an app in Limen."),
                Err(error) => {
                    eprintln!("Add App: {error:#}");
                    self.set_library_message(if linking {
                        "Choose App… didn’t open. Try again in a moment."
                    } else {
                        "Add App… didn’t open. Start Limen, then try again."
                    });
                }
            }
        }

        #[unsafe(method(closeSecondaryWindow:))]
        fn close_secondary_window(&self, _sender: &AnyObject) {
            if let Some(window) = NSApplication::sharedApplication(self.mtm()).keyWindow()
                && self.is_secondary_window(&window)
            {
                window.performClose(None);
            }
        }

        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> bool {
            item.action() != Some(sel!(closeSecondaryWindow:))
                || NSApplication::sharedApplication(self.mtm())
                    .keyWindow()
                    .is_some_and(|window| self.is_secondary_window(&window))
        }

        #[unsafe(method(rateSession:))]
        fn rate_session_action(&self, sender: &AnyObject) {
            let tag:isize=unsafe{msg_send![sender, tag]};
            let panel = self.ivars().rating_panel.borrow_mut().take();
            if let Some(panel)=panel
                && let Ok(index)=usize::try_from(tag)
                && let Some(rating)=limen_app::community_events::Rating::ALL.get(index)
                && let Ok(store)=limen_app::telemetry_store::TelemetryStore::open(self.ivars().disks.data_root()) {
                    if let Err(error)=store.rate_session(&panel.record,*rating,telemetry_ui::now()) {eprintln!("Session rating: {error:#}");}
                    self.ivars().controller.borrow().wake_telemetry_upload();
                }
        }

        #[unsafe(method(showLibrary:))]
        fn show_library(&self, _sender: &AnyObject) {
            let views = self.prepare_library_window(self.mtm());
            views.window.makeKeyAndOrderFront(None);
        }

        #[unsafe(method(showGameHistory:))]
        fn show_game_history(&self, _sender: &AnyObject) {
            if let Err(error) = self.present_game_history(true) {
                self.telemetry_error("Couldn’t Open History", &error);
            }
        }

        #[unsafe(method(showHistory:))]
        fn show_history(&self, _sender: &AnyObject) {
            if let Err(error) = self.present_game_history(false) {
                self.telemetry_error("Couldn’t Open History", &error);
            }
        }

        #[unsafe(method(reportProblem:))]
        fn report_problem(&self, _sender: &AnyObject) {
            if let Err(error) = self.present_problem_report(false) {
                self.telemetry_error("Couldn’t Create Report", &error);
            }
        }

        #[unsafe(method(reportGameProblem:))]
        fn report_game_problem(&self, _sender: &AnyObject) {
            if let Err(error) = self.present_problem_report(true) {
                self.telemetry_error("Couldn’t Create Report", &error);
            }
        }

        #[unsafe(method(showSettings:))]
        fn show_settings(&self, _sender: &AnyObject) {
            let views = self.create_settings_window(self.mtm());
            views.window.makeKeyAndOrderFront(None);
            self.refresh("Most changes apply the next time Limen starts.");
        }

        #[unsafe(method(selectLibraryTitle:))]
        fn select_library_title(&self, _sender: &AnyObject) {
            // The sidebar selects through tableViewSelectionDidChange:; this
            // selector remains for automation that drives the old picker.
            self.refresh_library();
        }

        #[unsafe(method(selectLibraryGraphicsStack:))]
        fn select_library_graphics_stack(&self, _sender: &AnyObject) {
            let result = (|| -> Result<String> {
                let snapshot = self.library_snapshot()?;
                let LibrarySnapshot::Reported(report) = &snapshot else {
                    anyhow::bail!("Steam hasn’t reported its library yet");
                };
                let views = self
                    .ivars()
                    .library_views
                    .get()
                    .context("library window is not open")?;
                let title_id = self.selected_library_title_id(report)?;
                let index = usize::try_from(views.stack_picker.indexOfSelectedItem())
                    .context("no graphics stack was selected")?;
                let menus = views.menus.borrow();
                anyhow::ensure!(menus.selected_title_id.as_deref() == Some(title_id.as_str()),
                    "the selected app changed; choose its graphics setting again");
                let choice = menus.stacks.get(index)
                    .filter(|choice| choice.enabled)
                    .cloned()
                    .context("that graphics setting isn’t available; choose another")?;
                drop(menus);
                let id = choice.id.as_deref().context("no graphics setting was selected")?;
                self.library_model()?.set_title_graphics_stack(
                    &title_id,
                    id,
                    self.ivars().controller.borrow().capabilities(),
                )?;
                let delivery = self.publish_selected_title_routes(&title_id)
                    .context("Saved, but Limen couldn’t apply it now")?;
                Ok(format!("Saved {} for this app. {}", choice.label, if delivery == limen_app::vm_service::LiveRoutes::NeedsRestart { "Restart Limen to apply it." } else { "It applies the next time the app starts." }))
            })();
            match result {
                Ok(message) => {
                    self.refresh_library();
                    self.set_library_message(&message);
                }
                Err(error) => self.set_library_message(&format!(
                    "Couldn’t save the graphics setting: {error:#}"
                )),
            }
        }

        #[unsafe(method(showLibraryRoutes:))]
        fn show_library_routes(&self, _sender: &AnyObject) {
            let result = (|| -> Result<String> {
                let LibrarySnapshot::Reported(report) = self.library_snapshot()? else {
                    anyhow::bail!("Steam hasn’t reported its library yet");
                };
                let id = self.selected_library_title_id(&report)?;
                let title = report.titles.iter().find(|title| title.title_id == id)
                    .context("that app is no longer listed")?;
                Ok(limen_app::library_presentation::title_route_details(title))
            })();
            match result {
                Ok(message) => {
                    let alert = objc2_app_kit::NSAlert::new(self.mtm());
                    alert.setMessageText(&NSString::from_str("Saved Graphics Settings"));
                    alert.setInformativeText(&NSString::from_str(&message));
                    alert.addButtonWithTitle(&NSString::from_str("OK"));
                    alert.runModal();
                }
                Err(error) => self.set_library_message(&format!("Couldn’t read the saved graphics settings: {error:#}")),
            }
        }

        #[unsafe(method(showTitleSettings:))]
        fn show_title_settings(&self, _sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let LibrarySnapshot::Reported(report) = self.library_snapshot()? else { anyhow::bail!("Choose an app first."); };
                let id = self.selected_library_title_id(&report)?;
                let title = report.titles.iter().find(|t| t.title_id == id).context("App unavailable")?;
                anyhow::ensure!(title.installation_state != limen_core::AppInstallationState::NeedsSetup,
                    "Choose this app’s executable to finish setup.");
                let views = self.create_title_settings_window(self.mtm());
                if *views.title_id.borrow() != id {
                    views.version_pending.set(false);
                    views.show_all_apis.set(false);
                    views.show_advanced.set(false);
                }
                *views.title_id.borrow_mut() = id;
                self.set_title_settings_name(&title.display_name);
                if let Err(error) = self.refresh_title_settings() {
                    eprintln!("Title settings: {error:#}");
                    self.title_settings_failed();
                }
                if let Some(library) = self.ivars().library_views.get() {
                    library.window.beginSheet_completionHandler(&views.window, None);
                }
                Ok(())
            })();
            if let Err(error) = result { eprintln!("Title settings: {error:#}"); self.set_library_message("Couldn’t open this app’s settings. Try again."); }
        }

        #[unsafe(method(closeTitleSettings:))]
        fn close_title_settings(&self, _sender: &AnyObject) {
            if let (Some(library), Some(views)) = (self.ivars().library_views.get(), self.ivars().title_settings_views.get()) {
                library.window.endSheet(&views.window);
                views.window.orderOut(None);
            }
            self.refresh_library_contents();
        }

        #[unsafe(method(selectTitleVersion:))]
        fn select_title_version(&self, _sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let views = self.ivars().title_settings_views.get().context("Settings closed")?;
                let linux = limen_app::linux_games::LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
                let selected = views.version.indexOfSelectedItem() == 1;
                views.version_pending.set(selected && !linux.installed()?);
                if let Some(worker) = self.ivars().linux_games_worker.borrow_mut().as_mut() {
                    let title = views.title_id.borrow();
                    worker.pending_titles.retain(|id| id != &*title);
                    if views.version_pending.get() { worker.pending_titles.push(title.clone()); }
                }
                if !views.version_pending.get() {
                    linux.select(&views.title_id.borrow(), if selected {
                        limen_app::linux_games::Version::Linux
                    } else { limen_app::linux_games::Version::Windows })?;
                }
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(downloadLinuxGames:))]
        fn download_linux_games(&self, _sender: &AnyObject) {
            self.start_linux_games_download();
        }

        #[unsafe(method(changeLinuxGames:))]
        fn change_linux_games(&self, _sender: &AnyObject) {
            let linux = limen_app::linux_games::LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
            if linux.installed().unwrap_or(false) {
                if let Err(error) = linux.remove(self.vm_is_inactive()) {
                    eprintln!("Linux Games removal: {error:#}");
                }
                if let Some(views) = self.ivars().title_settings_views.get() { views.version_pending.set(false); }
                self.refresh_linux_games();
                let _ = self.refresh_title_settings();
            } else { self.start_linux_games_download(); }
        }

        #[unsafe(method(toggleTitleApis:))]
        fn toggle_title_apis(&self, _sender: &AnyObject) {
            if let Some(views) = self.ivars().title_settings_views.get() {
                views.show_all_apis.set(!views.show_all_apis.get());
            }
            self.title_settings_result(self.refresh_title_settings());
        }

        #[unsafe(method(toggleTitleAdvanced:))]
        fn toggle_title_advanced(&self, _sender: &AnyObject) {
            if let Some(views) = self.ivars().title_settings_views.get() {
                views.show_advanced.set(!views.show_advanced.get());
            }
            self.title_settings_result(self.refresh_title_settings());
        }

        #[unsafe(method(toggleFasterShaders:))]
        fn toggle_faster_shaders(&self, sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let state: isize = unsafe { msg_send![sender, state] };
                let title = self.ivars().title_settings_views.get().context("Settings closed")?.title_id.borrow().clone();
                // The option's values are On, Off.
                self.library_model()?.set_title_compatibility_option(&title, "faster-shader-preparation", usize::from(state == 0))?;
                self.publish_selected_title_routes(&title)?;
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(selectTitleApi:))]
        fn select_title_api(&self, sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let views = self.ivars().title_settings_views.get().context("Settings closed")?;
                let tag: isize = unsafe { msg_send![sender, tag] };
                let index = usize::try_from(tag)?;
                let api = *limen_app::settings_model::API_FAMILIES.get(index).context("API unavailable")?;
                let choice = usize::try_from(views.apis[index].indexOfSelectedItem())?;
                let id = views.choices.borrow().get(index).and_then(|r| r.get(choice)).cloned().context("Choice unavailable")?;
                let title = views.title_id.borrow().clone();
                self.library_model()?.set_title_api(&title, api, &id, self.ivars().controller.borrow().capabilities())?;
                self.publish_selected_title_routes(&title)?;
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(selectTitleCompatibility:))]
        fn select_title_compatibility(&self, sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let views = self.ivars().title_settings_views.get().context("Settings closed")?;
                let tag: isize = unsafe { msg_send![sender, tag] };
                let row = views.compatibility.get(usize::try_from(tag)?).context("Choice unavailable")?;
                let title = views.title_id.borrow().clone();
                self.library_model()?.set_title_compatibility_option(&title, &row.id, usize::try_from(row.picker.indexOfSelectedItem())?)?;
                self.publish_selected_title_routes(&title)?;
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(useRecommendedTitleSettings:))]
        fn use_recommended_title_settings(&self, _sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let views = self.ivars().title_settings_views.get().context("Settings closed")?;
                let id = views.title_id.borrow().clone();
                self.library_model()?.revert_title_graphics_stack(&id)?;
                self.publish_selected_title_routes(&id)?;
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(resetTitleSettings:))]
        fn reset_title_settings(&self, _sender: &AnyObject) {
            let result = (|| -> Result<()> {
                let views = self.ivars().title_settings_views.get().context("Settings closed")?;
                let id = views.title_id.borrow().clone();
                self.library_model()?.revert_title_graphics_stack(&id)?;
                if let Some(worker) = self.ivars().linux_games_worker.borrow_mut().as_mut() {
                    worker.pending_titles.retain(|title| title != &id);
                }
                if limen_app::vm_service::steam_app_id(&id).is_ok() {
                    limen_app::linux_games::LinuxGames::for_disk(&self.ivars().disks.default_disk_path())
                        .select(&id, limen_app::linux_games::Version::Windows)?;
                }
                views.version_pending.set(false);
                views.show_all_apis.set(false);
                views.show_advanced.set(false);
                self.publish_title_routes()?;
                self.refresh_title_settings()
            })();
            self.title_settings_result(result);
        }

        #[unsafe(method(selectLibraryCompatibilityOption:))]
        fn select_library_compatibility_option(&self, sender: &AnyObject) {
            let result = (|| -> Result<String> {
                let snapshot = self.library_snapshot()?;
                let LibrarySnapshot::Reported(report) = &snapshot else {
                    anyhow::bail!("Steam hasn’t reported its library yet");
                };
                let views = self.ivars().library_views.get().context("library window is not open")?;
                let title_id = self.selected_library_title_id(report)?;
                let tag: isize = unsafe { msg_send![sender, tag] };
                let option = usize::try_from(tag).ok()
                    .and_then(|index| views.compatibility_options.get(index))
                    .context("compatibility option picker was released")?;
                let selected: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
                self.library_model()?.set_title_compatibility_option(
                    &title_id,
                    &option.id,
                    usize::try_from(selected).context("no compatibility value was selected")?,
                )?;
                let delivery = self.publish_selected_title_routes(&title_id).context("Saved, but Limen couldn’t apply it now")?;
                Ok(if delivery == limen_app::vm_service::LiveRoutes::NeedsRestart {
                    "Saved. Restart Limen to apply it."
                } else {
                    "Saved. It applies the next time the app starts."
                }.to_owned())
            })();
            self.refresh_library();
            match result {
                Ok(message) => self.set_library_message(&message),
                Err(error) => self.set_library_message(&format!(
                    "Couldn’t save the setting: {error:#}"
                )),
            }
        }

        #[unsafe(method(showDependencies:))]
        fn show_dependencies(&self, _sender: &AnyObject) {
            let views = self.create_dependency_window(self.mtm());
            self.refresh_dependencies();
            views.window.makeKeyAndOrderFront(None);
        }

        #[unsafe(method(refreshDependencies:))]
        fn refresh_dependencies_action(&self, _sender: &AnyObject) {
            self.refresh_dependencies();
        }

        #[unsafe(method(selectDependency:))]
        fn select_dependency(&self, _sender: &AnyObject) {}

        #[unsafe(method(installComponent:))]
        fn install_component(&self, _sender: &AnyObject) {
            self.queue_dependency(false);
        }

        #[unsafe(method(resetGamePrefix:))]
        fn reset_game_prefix(&self, _sender: &AnyObject) {
            self.queue_dependency(true);
        }

        #[unsafe(method(cancelDependencies:))]
        fn cancel_dependencies(&self, _sender: &AnyObject) {
            let result = self.dependency_title().and_then(|title|
                limen_app::dependency_model::DependencyModel::for_disk(&self.ivars().disks.default_disk_path()).cancel(&title));
            if let Some(views) = self.ivars().dependency_views.get() {
                views.message.setStringValue(&NSString::from_str(&result.map_or_else(
                    |error| format!("Couldn’t cancel: {error:#}"), |()| "Canceled. A change that has already started will still finish.".to_owned())));
            }
        }

        #[unsafe(method(revertLibraryGraphicsStack:))]
        fn revert_library_graphics_stack(&self, _sender: &AnyObject) {
            let result = (|| -> Result<String> {
                // Reset must not load the very record it is meant to repair.
                let views = self.ivars().library_views.get().context("library window is not open")?;
                let title_id = views.selected_title_id.borrow().clone().context("choose an app first")?;
                {
                    let controller = self.ivars().controller.borrow();
                    let report = controller.steam_library().context("Steam hasn’t reported its library yet")?;
                    anyhow::ensure!(report.titles.iter().any(|title| title.title_id == title_id), "that app is no longer listed");
                }
                self.library_model()?.revert_title_graphics_stack(&title_id)?;
                let delivery = self.publish_title_routes()?;
                Ok(format!("This app now uses the default graphics settings. {}", if delivery == limen_app::vm_service::LiveRoutes::NeedsRestart { "Restart Limen to apply it." } else { "It applies the next time the app starts." }))
            })();
            match result {
                Ok(message) => {
                    self.refresh_library();
                    self.set_library_message(&message);
                }
                Err(error) => self.set_library_message(&format!(
                    "Couldn’t reset the graphics settings: {error:#}"
                )),
            }
        }
    }
);

impl AppDelegate {
    fn with_storage_warnings(message: &str, maintenance: &StorageMaintenance) -> String {
        if maintenance.warnings.is_empty() {
            return message.to_owned();
        }
        format!(
            "{message}\nSome files couldn’t be cleaned up:\n{}\nAfter Limen shuts down, choose Retry Cleanup in Settings → General → Storage.",
            maintenance.warnings.join("\n")
        )
    }

    fn start_automatic_storage_cleanup(&self) {
        if !self.vm_is_inactive() || self.ivars().storage_worker.borrow().is_some() {
            return;
        }
        let disks = self.ivars().disks.clone();
        let runtime_store = self.ivars().runtime_store.clone();
        let (sender, receiver) = sync_channel(1);
        *self.ivars().storage_worker.borrow_mut() = Some(receiver);
        thread::spawn(move || {
            let result = runtime_store
                .maintain_storage_with_warnings(&disks)
                .and_then(|maintenance| {
                    limen_app::machine_storage::storage_summary(&disks)
                        .map(|summary| Self::with_storage_warnings(&summary, &maintenance))
                })
                .map_err(|e| {
                    eprintln!("Limen automatic storage cleanup skipped: {e:#}");
                    format!("{e:#}")
                });
            let _ = sender.send(result);
        });
    }

    /// `automatic` is the one-time first-launch offer: it stays silent when
    /// there is nothing to clean up or Limen is busy.
    fn offer_legacy_cleanup(&self, automatic: bool) {
        if self.ivars().controller.borrow().owns_process()
            || self.ivars().boot_preparation.borrow().is_some()
            || self.ivars().storage_worker.borrow().is_some()
        {
            if !automatic {
                self.refresh("Shut down Limen before deleting older versions.");
            }
            return;
        }
        match limen_app::machine_storage::legacy_summary(&self.ivars().disks) {
            Ok(Some(summary)) => {
                let alert = objc2_app_kit::NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str(
                    "Free up space from older Limen versions?",
                ));
                alert.setInformativeText(&NSString::from_str(&summary));
                alert.addButtonWithTitle(&NSString::from_str("Not Now"));
                alert.addButtonWithTitle(&NSString::from_str("Delete"));
                if alert.runModal() == 1001 {
                    self.start_storage_cleanup(true);
                }
            }
            Ok(None) if automatic => {}
            Ok(None) => self.refresh("No older versions to delete."),
            Err(error) => self.refresh(&format!("Couldn’t check for older versions: {error:#}")),
        }
    }

    fn start_storage_cleanup(&self, legacy: bool) {
        if self.ivars().storage_worker.borrow().is_some()
            || self.ivars().boot_preparation.borrow().is_some()
            || self.ivars().controller.borrow().owns_process()
            || self.ivars().recovery.borrow().is_active()
        {
            self.refresh(
                "Shut down Limen and wait for setup or recovery to finish, then try again.",
            );
            return;
        }
        let disks = self.ivars().disks.clone();
        let runtime_store = self.ivars().runtime_store.clone();
        let (sender, receiver) = sync_channel(1);
        *self.ivars().storage_worker.borrow_mut() = Some(receiver);
        thread::spawn(move || {
            let result = (|| -> Result<String> {
                if legacy {
                    limen_app::machine_storage::delete_legacy_generations(&disks)?;
                } else {
                    limen_app::machine_storage::delete_update_backup(&disks)?;
                }
                let maintenance = runtime_store.maintain_storage_with_warnings(&disks)?;
                let summary = limen_app::machine_storage::storage_summary(&disks)?;
                Ok(Self::with_storage_warnings(&summary, &maintenance))
            })()
            .map_err(|error| format!("{error:#}"));
            let _ = sender.send(result);
        });
        self.refresh("Cleaning up storage…");
    }

    fn show_main_window(&self) {
        if let Some(home) = self.ivars().home_views.get() {
            if home.window.isMiniaturized() {
                home.window.deminiaturize(None);
            }
            home.window.makeKeyAndOrderFront(None);
            #[allow(deprecated)]
            NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        }
    }

    fn start_app_update(&self) {
        if self.ivars().app_update.borrow().is_some() {
            return;
        }
        let Some(channel) = self
            .ivars()
            .model
            .borrow()
            .as_ref()
            .map(|model| model.preferences().updates.channel)
        else {
            return;
        };
        let config = self.ivars().resources.update_config();
        let application_support = self.ivars().application_support.clone();
        let (sender, receiver) = sync_channel(1);
        *self.ivars().app_update.borrow_mut() = Some(receiver);
        self.refresh("Checking for updates…");
        thread::spawn(move || {
            let result = limen_app::app_updates::check(&config, &application_support, channel)
                .map_err(|error| format!("{error:#}"));
            let _ = sender.send(result);
        });
    }

    fn poll_app_update(&self) {
        if !self.ivars().app_update_started.replace(true) {
            let enabled = self
                .ivars()
                .model
                .borrow()
                .as_ref()
                .is_some_and(|model| model.preferences().updates.check_at_startup);
            if enabled {
                self.start_app_update();
            }
        }
        self.poll_app_update_download();
        let result = self
            .ivars()
            .app_update
            .borrow()
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("update worker ended".into())),
            });
        let Some(result) = result else {
            return;
        };
        self.ivars().app_update.borrow_mut().take();
        let explicit = self.ivars().app_update_explicit.replace(false);
        let alert = objc2_app_kit::NSAlert::new(self.mtm());
        match result {
            Ok(Some(offer)) => {
                let allowed = self.ivars().model.borrow().as_ref().is_some_and(|model| {
                    model.preferences().updates.channel.accepts(offer.channel)
                });
                if !allowed {
                    self.refresh("");
                    return;
                }
                alert.setMessageText(&NSString::from_str("Limen Update Available"));
                alert.setInformativeText(&NSString::from_str(&format!(
                    "Limen {} is ready to download.",
                    offer.version
                )));
                alert.addButtonWithTitle(&NSString::from_str("Download"));
                alert.addButtonWithTitle(&NSString::from_str("Not Now"));
                if alert.runModal() == 1000 && self.ivars().app_update_download.borrow().is_none() {
                    // Limen fetches the image itself so it can enforce the
                    // signed size and SHA-256 before showing it in Finder.
                    let application_support = self.ivars().application_support.clone();
                    let (sender, receiver) = sync_channel(1);
                    *self.ivars().app_update_download.borrow_mut() = Some(receiver);
                    thread::spawn(move || {
                        let result = limen_app::app_updates::download(&application_support, &offer)
                            .map_err(|error| format!("{error:#}"));
                        let _ = sender.send(result);
                    });
                    self.refresh("Downloading update…");
                    return;
                }
                self.refresh("");
            }
            Ok(None) if explicit => {
                alert.setMessageText(&NSString::from_str("Limen is up to date."));
                alert.setInformativeText(&NSString::from_str(
                    "You’re using the latest version for your update channel.",
                ));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.runModal();
                self.refresh("");
            }
            Err(error) => {
                eprintln!("LIMEN_UPDATE_CHECK_FAILED:{error}");
                if explicit {
                    alert.setMessageText(&NSString::from_str("Couldn’t Check for Updates"));
                    alert.setInformativeText(&NSString::from_str("Try again in a few minutes."));
                    alert.addButtonWithTitle(&NSString::from_str("OK"));
                    alert.runModal();
                }
                self.refresh("");
            }
            Ok(None) => self.refresh(""),
        }
    }

    fn poll_app_update_download(&self) {
        let result = self
            .ivars()
            .app_update_download
            .borrow()
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("update download ended".into())),
            });
        let Some(result) = result else {
            return;
        };
        self.ivars().app_update_download.borrow_mut().take();
        match result {
            Ok(path) => {
                let url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(
                    &path.to_string_lossy(),
                ));
                NSWorkspace::sharedWorkspace()
                    .activateFileViewerSelectingURLs(&NSArray::from_slice(&[&*url]));
            }
            Err(error) => {
                eprintln!("LIMEN_UPDATE_DOWNLOAD_FAILED:{error}");
                let alert = objc2_app_kit::NSAlert::new(self.mtm());
                alert.setMessageText(&NSString::from_str("Couldn’t Download the Update"));
                alert.setInformativeText(&NSString::from_str(
                    "The download didn’t finish or didn’t match the release. Try again later.",
                ));
                alert.addButtonWithTitle(&NSString::from_str("OK"));
                alert.runModal();
            }
        }
        self.refresh("");
    }

    fn new(
        mtm: MainThreadMarker,
        model: SettingsModel,
        resources: BundleResources,
        runtime_store: RuntimeStore,
        disks: DiskStore,
        application_support: PathBuf,
        recovery_service: Arc<DiskRecoveryService>,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(AppDelegateIvars {
            instance: OnceCell::new(),
            model: RefCell::new(Some(model)),
            home_views: OnceCell::new(),
            settings_views: OnceCell::new(),
            library_views: OnceCell::new(),
            title_settings_views: OnceCell::new(),
            route_prompt_open: Cell::new(false),
            crash_sheet: RefCell::new(None),
            rating_panel: RefCell::new(None),
            rating_checked: Cell::new(None),
            crash_seen: RefCell::new(std::collections::BTreeSet::new()),
            crash_since_ns: u64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
            )
            .unwrap_or(u64::MAX),
            diagnostics_pruned: Cell::new(None),
            route_history_revision: Cell::new(None),
            route_capability_revision: Cell::new(u64::MAX),
            guest_control_views: OnceCell::new(),
            pending_library_launch: RefCell::new(None),
            dependency_views: OnceCell::new(),
            recovery_views: OnceCell::new(),
            resources,
            runtime_store,
            disks,
            application_support,
            controller: RefCell::new(VmController::new()),
            home_state: RefCell::new(HomeState::default()),
            recovery: RefCell::new(AsyncDiskRecovery::default()),
            recovery_service,
            storage_worker: RefCell::new(None),
            linux_games_worker: RefCell::new(None),
            linux_games_checked: Cell::new(false),
            linux_games_pruned: Cell::new(false),
            app_update: RefCell::new(None),
            app_update_download: RefCell::new(None),
            app_update_started: Cell::new(false),
            app_update_explicit: Cell::new(false),
            update_boot_seen: Cell::new(false),
            boot_preparation: RefCell::new(None),
            presentation_timer: RefCell::new(None),
            gamepads: RefCell::new(crate::gamepads::Gamepads::default()),
            last_gamepads: Cell::new([None; 4]),
            gamepads_sent: Cell::new(None),
            last_runtime_revision: Cell::new(u64::MAX),
            termination_pending: Cell::new(false),
            launch_bootstrapped: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn bootstrap_launch(&self, app: &NSApplication) {
        if self.ivars().launch_bootstrapped.replace(true) {
            return;
        }
        limen_app::app_health::install(&self.ivars().application_support);
        limen_app::title_recommendations::start(self.ivars().application_support.clone());
        limen_app::community_compat::start(self.ivars().application_support.clone());
        if let Err(error) = self
            .ivars()
            .controller
            .borrow_mut()
            .resume_summary_uploads(&self.ivars().application_support)
        {
            eprintln!("Summary upload resume: {error:#}");
        }
        if let Ok(requirement) =
            RuntimeRequirement::load_bundle(&self.ivars().resources.runtime_requirement())
        {
            limen_app::prepared_shaders::start(
                self.ivars().application_support.clone(),
                requirement.package_sha256,
            );
        }
        let mtm = self.mtm();
        let views = self.create_home_window(mtm);
        app.setMainMenu(Some(&self.create_main_menu(mtm)));
        views.window.makeKeyAndOrderFront(None);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        #[allow(deprecated)]
        app.activateIgnoringOtherApps(true);
        self.refresh(&self.initial_home_message());
        let workspace_notifications = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: both selectors are implemented by this main-thread delegate,
        // which NSApplication retains for the process lifetime.
        unsafe {
            workspace_notifications.addObserver_selector_name_object(
                self,
                sel!(workspaceWillSleep:),
                Some(NSWorkspaceWillSleepNotification),
                None,
            );
            workspace_notifications.addObserver_selector_name_object(
                self,
                sel!(workspaceDidWake:),
                Some(NSWorkspaceDidWakeNotification),
                None,
            );
        }
        // SAFETY: Both selectors are implemented by this delegate and AppKit
        // invokes these repeating timers on the main run loop.
        unsafe {
            let lifecycle_timer =
                NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                    0.25,
                    self,
                    sel!(pollRecoveryTimer:),
                    None,
                    true,
                );
            // Live resize and menu tracking use another run-loop mode. Keep
            // lifecycle observation active there too. Presentation gets its
            // own timer only while a VM session exists.
            let run_loop = NSRunLoop::currentRunLoop();
            run_loop.addTimer_forMode(&lifecycle_timer, NSRunLoopCommonModes);
            // TerminateLater runs AppKit's modal loop. Quit's deadline and
            // child reaping must keep advancing in that mode too.
            run_loop.addTimer_forMode(&lifecycle_timer, objc2_app_kit::NSModalPanelRunLoopMode);
        }
        // Do not block applicationDidFinishLaunching on first-use seed
        // extraction. The native shell should be visible before any VM work.
        unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                0.05,
                self,
                sel!(autoBootTimer:),
                None,
                false,
            );
        }
    }

    fn ensure_recovery_inactive(&self) -> Result<()> {
        self.ivars().recovery.borrow_mut().ensure_vm_start_allowed()
    }

    fn should_auto_boot(&self) -> bool {
        if self.ivars().home_state.borrow().has_refused_start()
            || self.ivars().recovery.borrow().is_active()
            || self.ivars().controller.borrow().owns_process()
            || self.ivars().boot_preparation.borrow().is_some()
            || self.ivars().termination_pending.get()
            || self.ivars().storage_worker.borrow().is_some()
        {
            return false;
        }
        limen_app::runtime_migration::has_pending_update(&self.ivars().disks)
            || matches!(
                self.ivars()
                    .controller
                    .borrow()
                    .default_disk_state(&self.ivars().disks),
                VmDiskState::Available { .. } | VmDiskState::MissingCanCreate { .. }
            )
    }

    fn telemetry_choice_index(&self) -> isize {
        let store =
            limen_app::telemetry_store::TelemetryStore::open(self.ivars().disks.data_root());
        match store
            .and_then(|store| store.consent())
            .map(|record| record.choice)
        {
            Ok(ConsentChoice::Declined) => 1,
            Ok(ConsentChoice::Granted) => 2,
            Ok(ConsentChoice::Undecided) | Err(_) => 0,
        }
    }

    fn record_telemetry_choice(&self, choice: ConsentChoice) -> Result<()> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let store =
            limen_app::telemetry_store::TelemetryStore::open(self.ivars().disks.data_root())?;
        store.set_consent(choice, now)?;
        store.setup_step(
            limen_app::community_events::SetupStep::SetupStarted,
            None,
            None,
            now,
        )?;
        self.ivars()
            .controller
            .borrow_mut()
            .resume_summary_uploads(self.ivars().disks.data_root())?;
        if let Some(views) = self.ivars().settings_views.get() {
            views
                .preferences
                .telemetry_sharing
                .selectItemAtIndex(self.telemetry_choice_index());
        }
        Ok(())
    }

    /// report consent policy: ask once, before the first boot. Share is the
    /// default button; the player can decline here or later in Settings.
    fn ensure_telemetry_decision(&self) -> Result<()> {
        let store =
            limen_app::telemetry_store::TelemetryStore::open(self.ivars().disks.data_root())?;
        match store.require_decision() {
            Ok(_) => return Ok(()),
            Err(error)
                if error
                    .downcast_ref::<limen_app::telemetry::ConsentRequired>()
                    .is_none() =>
            {
                return Err(error);
            }
            Err(_) => {}
        }
        let alert = objc2_app_kit::NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str("Help improve Limen?"));
        alert.setInformativeText(&NSString::from_str(
            "Share anonymous summaries of how games run, so we know which ones need work. \
             You can change this anytime in Settings.",
        ));
        alert.addButtonWithTitle(&NSString::from_str("Share"));
        let decline = alert.addButtonWithTitle(&NSString::from_str("Don’t Share"));
        decline.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        let choice = if alert.runModal() == 1000 {
            ConsentChoice::Granted
        } else {
            ConsentChoice::Declined
        };
        self.record_telemetry_choice(choice)
    }

    #[allow(clippy::too_many_lines)] // Setup, runtime migration and first-run progress share one worker.
    fn request_default_vm_start(&self) -> Result<String> {
        self.ivars().home_state.borrow_mut().user_acted();
        self.ensure_recovery_inactive()?;
        // The native preparation worker precedes VmController's launch guard.
        // Ask the first-start question before any runtime or disk work.
        self.ensure_telemetry_decision()?;
        if self.ivars().storage_worker.borrow().is_some() {
            anyhow::bail!("Limen is cleaning up storage. Try again in a moment.");
        }
        if self.ivars().boot_preparation.borrow().is_some() {
            return Ok("Getting Limen ready…".to_owned());
        }
        let runtime_missing = self.ivars().runtime_store.installed()?.is_none();
        let migration_needed = self.ivars().runtime_store.required_version() == "5"
            && self.ivars().disks.recorded_runtime_version()?.as_deref() == Some("4");
        let disk_missing = matches!(
            self.ivars()
                .controller
                .borrow()
                .default_disk_state(&self.ivars().disks),
            VmDiskState::MissingCanCreate { .. }
        );
        // Every Runtime-5 boot checks the seed identity on the worker; warm
        // starts skip refresh; updates keep the selected disk in place.
        if runtime_missing
            || disk_missing
            || migration_needed
            || self.ivars().runtime_store.required_version() == "5"
        {
            let disks = self.ivars().disks.clone();
            let runtime_store = self.ivars().runtime_store.clone();
            let migration_tools = limen_app::runtime_migration::MigrationTools {
                debugfs: self.ivars().resources.debugfs(),
                e2fsck: self.ivars().resources.e2fsck(),
            };
            let seed_index = self.ivars().resources.runtime_seed_index();
            let (sender, receiver) = sync_channel(1);
            let control = SetupControl::with_log(&disks.session_logs_root())?;
            let worker_control = control.clone();
            let telemetry_root = self.ivars().application_support.clone();
            thread::spawn(move || {
                let result = (|| {
                    match runtime_store.maintain_storage_with_warnings(&disks) {
                        Ok(maintenance) => {
                            for warning in maintenance.warnings {
                                worker_control.log(&warning);
                            }
                        }
                        Err(error) => worker_control.log(&format!(
                            "Storage cleanup skipped before preparation: {error:#}"
                        )),
                    }
                    let runtime = runtime_store
                        .ensure_installed_with_control(&worker_control)
                        .inspect_err(|_| {
                            if let Ok(store) =
                                limen_app::telemetry_store::TelemetryStore::open(&telemetry_root)
                            {
                                let now = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_secs();
                                let _ = store.setup_step(
                                    limen_app::community_events::SetupStep::RuntimeDownloaded,
                                    Some(limen_app::community_events::SetupFailure::Download),
                                    None,
                                    now,
                                );
                            }
                        })?;
                    if let Ok(store) =
                        limen_app::telemetry_store::TelemetryStore::open(&telemetry_root)
                    {
                        let now = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs();
                        let _ = store.setup_step(
                            limen_app::community_events::SetupStep::RuntimeDownloaded,
                            None,
                            None,
                            now,
                        );
                    }
                    limen_app::runtime_migration::resume_pending_update(
                        &disks,
                        &migration_tools,
                        &worker_control,
                    )?;
                    let mut prepared = disks.prepare_default_disk_with_control(
                        &runtime.guest_seed(),
                        runtime.version(),
                        &worker_control,
                    )?;
                    if runtime.version() == "5" {
                        prepared = limen_app::runtime_migration::refresh_5_indexed(
                            &disks,
                            &runtime.guest_seed(),
                            &runtime.guest_seed_sha256()?,
                            seed_index.as_deref(),
                            &migration_tools,
                            &worker_control,
                        )?;
                    }
                    let maintenance = runtime_store.maintain_storage_with_warnings(&disks)?;
                    for warning in &maintenance.warnings {
                        worker_control.log(warning);
                    }
                    Ok((prepared, maintenance))
                })()
                .map_err(|error: anyhow::Error| worker_control.failure(&error));
                let _ = sender.send(result);
            });
            *self.ivars().boot_preparation.borrow_mut() = Some(BootPreparation {
                receiver,
                control,
                last_progress: None,
            });
            return Ok(if runtime_missing {
                "Setting up Limen for the first time…".to_owned()
            } else {
                "Getting Limen ready…".to_owned()
            });
        }
        self.start_default_vm_session()
    }

    fn poll_boot_preparation(&self) {
        if self.ivars().boot_preparation.borrow().is_some()
            && let Some(home) = self.ivars().home_views.get()
        {
            home.setup.tick();
        }
        let (completed, progress, cancelled) = {
            let mut worker = self.ivars().boot_preparation.borrow_mut();
            let Some(preparation) = worker.as_mut() else {
                return;
            };
            let status = preparation.control.progress();
            let cancelled = preparation.control.is_cancelled();
            let progress = if preparation.last_progress.as_ref() == Some(&status) {
                None
            } else {
                preparation.last_progress = Some(status.clone());
                Some(status)
            };
            let completed = match preparation.receiver.try_recv() {
                Ok(result) => {
                    worker.take();
                    Some(result)
                }
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    let failure = preparation.control.failure(&anyhow::anyhow!(
                        "guest environment preparation stopped unexpectedly"
                    ));
                    worker.take();
                    Some(Err(failure))
                }
            };
            (completed, progress, cancelled)
        };
        if let Some(progress) = progress {
            if let Some(home) = self.ivars().home_views.get() {
                home.setup.show_progress(&progress);
            }
            self.refresh_runtime(&progress.message());
        }
        let Some(completed) = completed else {
            return;
        };
        match completed {
            Ok((_, maintenance)) if !cancelled && self.should_auto_boot() => {
                if let Some(home) = self.ivars().home_views.get() {
                    home.setup.hide();
                }
                match self.start_default_vm_session() {
                    Ok(message) => {
                        for warning in &maintenance.warnings {
                            self.ivars()
                                .controller
                                .borrow()
                                .record_session_diagnostic(warning);
                        }
                        self.refresh(&Self::with_storage_warnings(&message, &maintenance));
                    }
                    Err(error) => self.refresh(&self.vm_start_error_message(&error)),
                }
            }
            Ok((_, maintenance)) => {
                self.refresh(&Self::with_storage_warnings("Limen is ready", &maintenance));
                if let Some(home) = self.ivars().home_views.get() {
                    if cancelled {
                        home.setup.show_complete();
                    } else {
                        home.setup.hide();
                    }
                }
            }
            Err(failure) => {
                self.refresh(if failure.cancelled {
                    "Setup paused."
                } else {
                    "Setup couldn’t finish."
                });
                if let Some(home) = self.ivars().home_views.get() {
                    home.setup.show_problem(&failure.message, failure.cancelled);
                }
            }
        }
    }

    fn start_default_vm_session(&self) -> Result<String> {
        self.ensure_recovery_inactive()?;
        let runtime = self
            .ivars()
            .runtime_store
            .installed()?
            .context("Limen’s Linux system isn’t installed")?;
        let (preferences, stack) = {
            let mut model = self.ivars().model.borrow_mut();
            let model = model.as_mut().context("settings model was released")?;
            model.save()?;
            (
                model.preferences().clone(),
                model.selected_graphics_stack()?.clone(),
            )
        };
        let prepared = self.start_embedded_session(&runtime, &preferences, &stack, None)?;
        let disk = match prepared.disk {
            PreparedDisk::Created(_) => "Setting up your desktop for the first time…",
            PreparedDisk::Existing(_) => "Starting your desktop…",
        };
        Ok(disk.to_owned())
    }

    fn start_embedded_session(
        &self,
        runtime: &limen_app::runtime_store::RuntimeResources,
        preferences: &limen_core::AppPreferences,
        stack: &limen_core::GraphicsStack,
        title_id: Option<&str>,
    ) -> Result<limen_app::vm_service::PreparedDirectBoot> {
        self.ivars().home_state.borrow_mut().user_acted();
        // Refuse duplicate starts before begin_session can replace the live
        // presentation relay. The controller's later disk/process guard alone
        // cannot protect a relay already reset by a stale UI action.
        anyhow::ensure!(
            !self.ivars().controller.borrow().owns_process(),
            "Limen already owns a VMM child"
        );
        let home = self
            .ivars()
            .home_views
            .get()
            .context("Limen Home is not ready for embedded presentation")?;
        home.setup.hide();
        home.display_failed.set(false);
        let configuration_id = presentation_configuration_identity(preferences, stack)?;
        let presentation = home
            .presentation
            .begin_session(&preferences.display, configuration_id)?;
        let result = if let Some(title_id) = title_id {
            self.ivars()
                .controller
                .borrow_mut()
                .prepare_and_start_title_embedded(
                    &self.ivars().resources,
                    runtime,
                    &self.ivars().disks,
                    preferences,
                    stack,
                    title_id,
                    &presentation.session_id,
                    &presentation.configuration_id,
                    &presentation.relay,
                )
        } else {
            self.ivars()
                .controller
                .borrow_mut()
                .prepare_and_start_embedded(
                    &self.ivars().resources,
                    runtime,
                    &self.ivars().disks,
                    preferences,
                    stack,
                    &presentation.session_id,
                    &presentation.configuration_id,
                    &presentation.relay,
                )
        };
        if result.is_err() {
            self.end_home_presentation();
        } else {
            self.start_presentation_timer(preferences.display.refresh_hz);
        }
        result
    }

    fn start_presentation_timer(&self, refresh_hz: u16) {
        self.stop_presentation_timer();
        let refresh_hz = refresh_hz.clamp(30, 240);
        eprintln!("LIMEN_PRESENTER_RATE:target_hz={refresh_hz}");
        // SAFETY: the selector is implemented by this main-thread delegate.
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                1.0 / f64::from(refresh_hz),
                self,
                sel!(pollPresentationTimer:),
                None,
                true,
            )
        };
        // SAFETY: the timer and common run-loop mode are valid AppKit/Foundation
        // objects on this main thread for the duration of the stored timer.
        unsafe {
            NSRunLoop::currentRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes);
        }
        *self.ivars().presentation_timer.borrow_mut() = Some(timer);
    }

    fn current_refresh_hz(&self) -> u16 {
        if self.ivars().controller.borrow().owns_process()
            && let Some(home) = self.ivars().home_views.get()
        {
            return home.presentation.refresh_hz();
        }
        self.ivars()
            .model
            .borrow()
            .as_ref()
            .map_or(60, |model| model.preferences().display.refresh_hz)
    }

    fn stop_presentation_timer(&self) {
        if let Some(timer) = self.ivars().presentation_timer.borrow_mut().take() {
            timer.invalidate();
        }
    }

    fn end_home_presentation(&self) {
        self.stop_presentation_timer();
        if let Some(home) = self.ivars().home_views.get() {
            home.presentation.end_session();
        }
    }

    fn initial_home_message(&self) -> String {
        match self.ivars().runtime_store.installed() {
            Ok(None) => {
                return "Choose Start to finish setting up Limen.".to_owned();
            }
            Err(error) => return format!("Limen’s Linux system needs attention: {error:#}"),
            Ok(Some(_)) => {}
        }
        match self
            .ivars()
            .controller
            .borrow()
            .default_disk_state(&self.ivars().disks)
        {
            VmDiskState::Quarantined { .. } => {
                "Limen’s disk needs a check before it can start.".to_owned()
            }
            VmDiskState::InUse { .. } => "Limen’s disk is already in use.".to_owned(),
            VmDiskState::InvalidIdentity { message, .. }
            | VmDiskState::InspectionError { message, .. } => {
                format!("Limen’s disk can’t be used safely: {message}")
            }
            VmDiskState::Available { .. } | VmDiskState::MissingCanCreate { .. } => {
                "Ready.".to_owned()
            }
        }
    }

    fn vm_start_error_message(&self, error: &anyhow::Error) -> String {
        if let Ok(store) =
            limen_app::telemetry_store::TelemetryStore::open(&self.ivars().application_support)
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let _ = store.setup_step(
                limen_app::community_events::SetupStep::LinuxStarted,
                Some(limen_app::community_events::SetupFailure::Vm),
                None,
                now,
            );
        }
        let message = if error.downcast_ref::<DiskRecoveryRequired>().is_some() {
            "Limen’s disk needs a check before it can start. Choose Check Disk.".to_owned()
        } else {
            format!("Couldn’t start Limen: {error:#}")
        };
        self.ivars()
            .home_state
            .borrow_mut()
            .refuse_start(message.clone());
        message
    }

    fn start_disk_recovery(&self, operation: DiskRecoveryOperation) {
        self.ivars().home_state.borrow_mut().user_acted();
        let result = (|| -> Result<()> {
            self.ivars().recovery.borrow_mut().poll();
            if self.ivars().recovery.borrow().is_active() {
                anyhow::bail!("disk recovery is already running");
            }
            let target = {
                let controller = self.ivars().controller.borrow();
                controller.recovery_target(&self.ivars().disks)?
            };
            self.ivars().recovery.borrow_mut().start(
                self.ivars().recovery_service.clone(),
                operation,
                target,
            )?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                let message = self.ivars().recovery.borrow().state().summary();
                self.refresh(&message);
            }
            Err(error) => self.refresh(&format!("Couldn’t start disk recovery: {error:#}")),
        }
        self.refresh_recovery();
    }

    fn poll_vm_status_message(&self) -> Result<String> {
        let observation = self.ivars().controller.borrow_mut().poll()?;
        match observation {
            VmProcessObservation::Running => {
                let controller = self.ivars().controller.borrow();
                if matches!(
                    controller.lifecycle(),
                    limen_core::VmLifecycleState::DesktopReady
                        | limen_core::VmLifecycleState::GameRunning { .. }
                ) {
                    self.ivars().update_boot_seen.set(true);
                }
                if let Some(notice) = controller.disk_space_notice() {
                    return Ok(notice);
                }
                if let Some(notice) = controller.window_notice() {
                    return Ok(notice.to_owned());
                }
                if let Some(error) = controller.developer_access_error() {
                    return Ok(error.to_owned());
                }
                if graphics_preparation_notices()
                    && let Some(notice) = controller.shader_activity_notice()
                {
                    return Ok(notice);
                }
                if matches!(
                    controller.lifecycle(),
                    limen_core::VmLifecycleState::DesktopReady
                        | limen_core::VmLifecycleState::GameRunning { .. }
                ) && let Some(notice) = controller.program_renderer_failure_notice()
                {
                    return Ok(notice);
                }
                Ok(match controller.lifecycle() {
                    limen_core::VmLifecycleState::DesktopReady => "Desktop ready.",
                    limen_core::VmLifecycleState::Booting => "Starting your desktop…",
                    limen_core::VmLifecycleState::Stopping => "Shutting Down…",
                    limen_core::VmLifecycleState::GameRunning { .. } => "App running.",
                    _ => "Limen is running.",
                }
                .to_owned())
            }
            VmProcessObservation::Exited(status) => {
                let lifecycle = self.ivars().controller.borrow().lifecycle().clone();
                let boot_seen = self.ivars().update_boot_seen.replace(false);
                let warning = if status.success() && boot_seen {
                    limen_app::machine_storage::after_clean_shutdown(&self.ivars().disks)
                        .err()
                        .map(|error| format!("{error:#}"))
                } else {
                    None
                };
                if let Some(warning) = &warning {
                    self.ivars()
                        .controller
                        .borrow()
                        .record_session_diagnostic(warning);
                }
                if status.success() {
                    self.start_automatic_storage_cleanup();
                }
                Ok(stopped_session_message(
                    &lifecycle,
                    status,
                    warning.as_deref(),
                ))
            }
        }
    }

    fn vm_is_inactive(&self) -> bool {
        let controller = self.ivars().controller.borrow();
        !controller.owns_process()
            && self.ivars().boot_preparation.borrow().is_none()
            && matches!(
                controller.lifecycle(),
                limen_core::VmLifecycleState::Stopped | limen_core::VmLifecycleState::Failed { .. }
            )
            && !self.ivars().recovery.borrow().is_active()
    }

    /// Build the app menu explicitly instead of relying on a shell-created
    /// menu bar. Finder/Dock launches then get the normal Settings (Command-,)
    /// and Quit (Command-Q) commands, with Quit still going through the same
    /// safe active-VM guard as closing Home.
    fn make_home_toolbar_item(
        &self,
        identifier: &NSToolbarItemIdentifier,
        label: &str,
        symbol: &str,
        tool_tip: &str,
        action: objc2::runtime::Sel,
    ) -> Retained<NSToolbarItem> {
        let item =
            NSToolbarItem::initWithItemIdentifier(NSToolbarItem::alloc(self.mtm()), identifier);
        let label = NSString::from_str(label);
        item.setLabel(&label);
        item.setPaletteLabel(&label);
        // Lifecycle state, not selector existence, decides whether Start and
        // Shut Down are usable. AppKit's automatic validation otherwise undoes it.
        item.setAutovalidates(false);
        item.setToolTip(Some(&NSString::from_str(tool_tip)));
        if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            Some(&label),
        ) {
            item.setImage(Some(&image));
        }
        // SAFETY: `action` is one of AppDelegate's selectors selected above,
        // and the application retains this delegate for the toolbar lifetime.
        unsafe {
            item.setTarget(Some(self));
            item.setAction(Some(action));
        }
        item
    }

    fn toolbar_identifiers(toolbar: &NSToolbar) -> Retained<NSArray<NSToolbarItemIdentifier>> {
        if toolbar.identifier().to_string() == SETTINGS_TOOLBAR {
            let items: Vec<_> = SETTINGS_PANES
                .iter()
                .map(|pane| NSString::from_str(pane.0))
                .collect();
            NSArray::from_retained_slice(&items)
        } else {
            Self::home_toolbar_identifiers()
        }
    }

    fn show_settings_pane(&self, index: usize) {
        let Some(views) = self.ivars().settings_views.get() else {
            return;
        };
        if index >= views.panes.len() {
            return;
        }
        for (i, pane) in views.panes.iter().enumerate() {
            pane.setHidden(i != index);
        }
        let pane = &views.panes[index];
        if let Some(document) = pane.documentView() {
            let clip = pane.contentView();
            let top = (document.frame().size.height - clip.bounds().size.height).max(0.0);
            clip.scrollToPoint(NSPoint::new(0.0, top));
            pane.reflectScrolledClipView(&clip);
        }
        views
            .toolbar
            .setSelectedItemIdentifier(Some(&NSString::from_str(SETTINGS_PANES[index].0)));
    }

    fn send_guest_chord(&self, keys: &[u16]) {
        if self.ivars().controller.borrow().owns_process()
            && let Some(home) = self.ivars().home_views.get()
        {
            home.presentation.send_guest_chord(keys);
        }
    }

    fn send_window_request(&self, request: &limen_protocol::WindowRequest) {
        if let Some(home) = self.ivars().home_views.get() {
            home.presentation.release_guest_input();
        }
        let result = self.ivars().controller.borrow_mut().request_window(request);
        match result {
            Ok(()) => self.refresh("Click the desktop to use the mouse and keyboard again."),
            Err(error) => self.refresh(&format!("Couldn’t control the window: {error:#}")),
        }
    }

    fn show_guest_window_picker(&self) {
        let report = self.ivars().controller.borrow().guest_windows().cloned();
        let Some(report) = report else {
            self.send_guest_chord(&[KEY_LEFTMETA, KEY_W]);
            self.refresh("Showing all windows.");
            return;
        };
        if let Some(home) = self.ivars().home_views.get() {
            home.presentation.release_guest_input();
        }
        if report.windows.is_empty() {
            self.refresh("No windows are open.");
            return;
        }
        let alert = objc2_app_kit::NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str("Switch to a Window"));
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(self.mtm()),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(420.0, 30.0)),
            false,
        );
        for (index, window) in report.windows.iter().enumerate() {
            picker.addItemWithTitle(&NSString::from_str(&format!(
                "{}: {} — {}",
                index + 1,
                window.title,
                window.app_id
            )));
        }
        alert.setAccessoryView(Some(&picker));
        alert.addButtonWithTitle(&NSString::from_str("Switch"));
        alert.addButtonWithTitle(&NSString::from_str("Cancel"));
        if alert.runModal() == 1000
            && let Ok(index) = usize::try_from(picker.indexOfSelectedItem())
            && let Some(window) = report.windows.get(index)
        {
            self.send_window_request(&limen_protocol::WindowRequest::Activate {
                id: window.id.clone(),
            });
        }
    }

    fn create_guest_controls(&self) -> GuestControlViews {
        let mtm = self.mtm();
        // SAFETY: This retained secondary window owns its content and closes
        // independently of Home; the main-thread delegate outlives its actions.
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(420.0, 280.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Sound & Brightness"));
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenAuxiliary);
        window.center();
        let content = window.contentView().expect("Guest Controls content view");
        let mut rows = Vec::new();
        for (control, title, y, minimum, action) in [
            (
                limen_protocol::GuestControl::Volume,
                "Volume",
                236.0,
                0.0,
                sel!(setGuestVolume:),
            ),
            (
                limen_protocol::GuestControl::Brightness,
                "Brightness",
                124.0,
                20.0,
                sel!(setGuestBrightness:),
            ),
        ] {
            let label = NSTextField::labelWithString(&NSString::from_str(title), mtm);
            label.setFrame(NSRect::new(NSPoint::new(24.0, y), NSSize::new(270.0, 20.0)));
            content.addSubview(&label);
            let value = NSTextField::labelWithString(&NSString::from_str("Unavailable"), mtm);
            value.setAlignment(NSTextAlignment::Right);
            value.setFrame(NSRect::new(
                NSPoint::new(296.0, y),
                NSSize::new(100.0, 20.0),
            ));
            content.addSubview(&value);
            let slider = NSSlider::initWithFrame(
                NSSlider::alloc(mtm),
                NSRect::new(NSPoint::new(24.0, y - 30.0), NSSize::new(372.0, 24.0)),
            );
            slider.setMinValue(minimum);
            slider.setMaxValue(100.0);
            slider.setContinuous(false);
            slider.setEnabled(false);
            slider.setToolTip(Some(&NSString::from_str(title)));
            // SAFETY: Both selectors above accept this slider on the main thread.
            unsafe {
                slider.setTarget(Some(self));
                slider.setAction(Some(action));
            }
            content.addSubview(&slider);
            let status = NSTextField::wrappingLabelWithString(&NSString::from_str("Loading…"), mtm);
            status.setTextColor(Some(&NSColor::secondaryLabelColor()));
            status.setFrame(NSRect::new(
                NSPoint::new(24.0, y - 74.0),
                NSSize::new(372.0, 40.0),
            ));
            content.addSubview(&status);
            rows.push(GuestControlRow {
                control,
                slider,
                value,
                status,
            });
        }
        let note = NSTextField::labelWithString(
            &NSString::from_str("These settings change Limen only, not your Mac."),
            mtm,
        );
        note.setTextColor(Some(&NSColor::secondaryLabelColor()));
        note.setFrame(NSRect::new(
            NSPoint::new(24.0, 16.0),
            NSSize::new(372.0, 20.0),
        ));
        content.addSubview(&note);
        GuestControlViews {
            window,
            rows,
            model: RefCell::new(GuestControlsModel::default()),
            last_sample: Cell::new(None),
            read_error: RefCell::new(None),
        }
    }

    fn set_guest_control(&self, control: limen_protocol::GuestControl, value: isize) {
        let Some(views) = self.ivars().guest_control_views.get() else {
            return;
        };
        let report = self.ivars().controller.borrow().guest_controls().cloned();
        let request = u8::try_from(value)
            .map_err(|_| "That value isn’t valid".to_owned())
            .and_then(|value| {
                views
                    .model
                    .borrow_mut()
                    .begin(control, value, report.as_ref(), Instant::now())
            });
        let result = request.and_then(|request| {
            self.ivars()
                .controller
                .borrow_mut()
                .request_window(&request)
                .map_err(|error| format!("{error:#}"))
        });
        if let Err(error) = result {
            views.model.borrow_mut().failed(control, &error);
        }
        views.last_sample.set(None);
        self.refresh_guest_controls();
    }

    fn refresh_guest_controls(&self) {
        let Some(views) = self.ivars().guest_control_views.get() else {
            return;
        };
        if !views.window.isVisible() {
            return;
        }
        let now = Instant::now();
        let report = self.ivars().controller.borrow().guest_controls().cloned();
        if report.is_some()
            && views
                .last_sample
                .get()
                .is_none_or(|at| now.saturating_duration_since(at) >= Duration::from_secs(1))
        {
            views.last_sample.set(Some(now));
            *views.read_error.borrow_mut() = self
                .ivars()
                .controller
                .borrow_mut()
                .request_window(&limen_protocol::WindowRequest::ReadGuestControls)
                .err()
                .map(|error| format!("Couldn’t read the current settings: {error:#}"));
        } else if report.is_none() {
            views.read_error.borrow_mut().take();
        }
        let mut model = views.model.borrow_mut();
        model.observe(report.as_ref(), now);
        let read_error = views.read_error.borrow();
        // AppKit tracks sliders in common modes. Do not overwrite a drag with a
        // guest poll before its mouse-up action has submitted the chosen value.
        let dragging = NSEvent::pressedMouseButtons() != 0;
        for row in &views.rows {
            let state = model.view(row.control, report.as_ref());
            row.slider.setEnabled(state.enabled && read_error.is_none());
            if !dragging && let Some(value) = state.value {
                row.slider.setDoubleValue(f64::from(value));
            }
            row.value.setStringValue(&NSString::from_str(
                &state
                    .value
                    .map_or_else(|| "Unavailable".into(), |value| format!("{value}%")),
            ));
            row.status.setStringValue(&NSString::from_str(
                read_error.as_ref().unwrap_or(&state.message),
            ));
        }
    }

    fn home_toolbar_identifiers() -> Retained<NSArray<NSToolbarItemIdentifier>> {
        let desktop = NSString::from_str(HOME_TOOLBAR_DESKTOP);
        let windows = NSString::from_str(HOME_TOOLBAR_WINDOWS);
        let close_window = NSString::from_str(HOME_TOOLBAR_CLOSE_WINDOW);
        let input = NSString::from_str(HOME_TOOLBAR_INPUT);
        let controls = NSString::from_str(HOME_TOOLBAR_GUEST_CONTROLS);
        let start = NSString::from_str(HOME_TOOLBAR_START);
        let library = NSString::from_str(HOME_TOOLBAR_LIBRARY);
        let fullscreen = NSString::from_str(HOME_TOOLBAR_FULLSCREEN);
        let settings = NSString::from_str(HOME_TOOLBAR_SETTINGS);
        let power = NSString::from_str(HOME_TOOLBAR_POWER);
        // SAFETY: AppKit exports this immutable standard toolbar identifier.
        let flexible_space = unsafe { NSToolbarFlexibleSpaceItemIdentifier };
        NSArray::from_slice(&[
            &desktop,
            &windows,
            &close_window,
            flexible_space,
            &library,
            &start,
            &input,
            &controls,
            &fullscreen,
            &settings,
            &power,
        ])
    }

    fn set_home_toolbar_item_enabled(toolbar: &NSToolbar, identifier: &str, enabled: bool) {
        for item in &toolbar.items() {
            if item.itemIdentifier().to_string() == identifier {
                item.setEnabled(enabled);
            }
        }
    }

    /// A standard menu item sent through the responder chain.
    fn menu_item(
        mtm: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
        key: &str,
    ) -> Retained<NSMenuItem> {
        // SAFETY: AppKit retains the title, selector and key strings.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        }
    }

    fn submenu_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
        // SAFETY: a title-only item with no action owns a submenu.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(title),
                None,
                &NSString::from_str(""),
            )
        }
    }

    fn is_secondary_window(&self, window: &NSWindow) -> bool {
        self.ivars()
            .home_views
            .get()
            .is_none_or(|home| !std::ptr::eq(&raw const *home.window, window))
    }

    fn edit_menu_item(mtm: MainThreadMarker) -> Retained<NSMenuItem> {
        // Text fields only get ⌘C/⌘V/⌘Z through these items. Their nil
        // target leaves them disabled over the guest display, so the
        // presenter still receives those chords and sends them to the guest.
        let edit_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Edit"));
        edit_menu.addItem(&Self::menu_item(mtm, "Undo", sel!(undo:), "z"));
        let redo = Self::menu_item(mtm, "Redo", sel!(redo:), "z");
        redo.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Shift | NSEventModifierFlags::Command,
        );
        edit_menu.addItem(&redo);
        edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
        edit_menu.addItem(&Self::menu_item(mtm, "Cut", sel!(cut:), "x"));
        edit_menu.addItem(&Self::menu_item(mtm, "Copy", sel!(copy:), "c"));
        edit_menu.addItem(&Self::menu_item(mtm, "Paste", sel!(paste:), "v"));
        edit_menu.addItem(&Self::menu_item(mtm, "Select All", sel!(selectAll:), "a"));
        let edit_item = Self::submenu_item(mtm, "Edit");
        edit_item.setSubmenu(Some(&edit_menu));
        edit_item
    }

    fn window_menu_item(&self, mtm: MainThreadMarker) -> Retained<NSMenuItem> {
        let window_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Window"));
        window_menu.addItem(&Self::menu_item(
            mtm,
            "Minimize",
            sel!(performMiniaturize:),
            "m",
        ));
        window_menu.addItem(&Self::menu_item(mtm, "Zoom", sel!(performZoom:), ""));
        // Closing Limen's main window quits, so ⌘W closes only Library,
        // Settings and other secondary windows. Over the guest it stays
        // disabled and the chord reaches the guest as Control-W.
        let close = Self::menu_item(mtm, "Close", sel!(closeSecondaryWindow:), "w");
        // SAFETY: this retained delegate implements closeSecondaryWindow:.
        unsafe { close.setTarget(Some(self)) };
        window_menu.addItem(&close);
        window_menu.addItem(&NSMenuItem::separatorItem(mtm));
        window_menu.addItem(&Self::menu_item(
            mtm,
            "Bring All to Front",
            sel!(arrangeInFront:),
            "",
        ));
        let window_item = Self::submenu_item(mtm, "Window");
        window_item.setSubmenu(Some(&window_menu));
        NSApplication::sharedApplication(mtm).setWindowsMenu(Some(&window_menu));
        window_item
    }

    #[allow(clippy::too_many_lines)] // One factory owns the whole menu bar.
    fn create_main_menu(&self, mtm: MainThreadMarker) -> Retained<NSMenu> {
        let main_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Main"));
        let app_menu_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Limen"),
                None,
                &NSString::from_str(""),
            )
        };
        let app_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Limen"));
        app_menu.addItem(&Self::menu_item(
            mtm,
            "About Limen",
            sel!(orderFrontStandardAboutPanel:),
            "",
        ));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        let settings = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Settings…"),
                Some(sel!(showSettings:)),
                &NSString::from_str(","),
            )
        };
        // SAFETY: AppDelegate implements `showSettings:` and remains retained
        // by NSApplication for the lifetime of its menu.
        unsafe { settings.setTarget(Some(self)) };
        app_menu.addItem(&settings);
        let recovery = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Disk Recovery…"),
                Some(sel!(showDiskRecovery:)),
                &NSString::from_str(""),
            )
        };
        // SAFETY: AppDelegate implements `showDiskRecovery:` and remains
        // retained by NSApplication for the lifetime of its menu.
        unsafe { recovery.setTarget(Some(self)) };
        app_menu.addItem(&recovery);
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        app_menu.addItem(&Self::menu_item(mtm, "Hide Limen", sel!(hide:), "h"));
        let hide_others = Self::menu_item(mtm, "Hide Others", sel!(hideOtherApplications:), "h");
        hide_others.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Option | NSEventModifierFlags::Command,
        );
        app_menu.addItem(&hide_others);
        app_menu.addItem(&Self::menu_item(
            mtm,
            "Show All",
            sel!(unhideAllApplications:),
            "",
        ));
        app_menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Quit Limen"),
                Some(sel!(terminate:)),
                &NSString::from_str("q"),
            )
        };
        app_menu.addItem(&quit);
        app_menu_item.setSubmenu(Some(&app_menu));
        main_menu.addItem(&app_menu_item);
        main_menu.addItem(&Self::edit_menu_item(mtm));
        let view_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("View"));
        let view_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("View"),
                None,
                &NSString::from_str(""),
            )
        };
        let fullscreen = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Toggle Full Screen"),
                Some(sel!(toggleHomeFullscreen:)),
                &NSString::from_str("f"),
            )
        };
        fullscreen.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Control | NSEventModifierFlags::Command,
        );
        unsafe { fullscreen.setTarget(Some(self)) };
        view_menu.addItem(&fullscreen);
        let release = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Release Mouse and Keyboard"),
                Some(sel!(releaseGuestInput:)),
                &NSString::from_str("\u{1b}"),
            )
        };
        unsafe { release.setTarget(Some(self)) };
        view_menu.addItem(&release);
        let overlay = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Show Performance Overlay"),
                Some(sel!(togglePerformanceOverlay:)),
                &NSString::from_str("p"),
            )
        };
        overlay.setKeyEquivalentModifierMask(
            NSEventModifierFlags::Shift | NSEventModifierFlags::Command,
        );
        // SAFETY: this retained delegate implements togglePerformanceOverlay:.
        unsafe { overlay.setTarget(Some(self)) };
        view_menu.addItem(&overlay);
        let library = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Library…"),
                Some(sel!(showLibrary:)),
                &NSString::from_str("l"),
            )
        };
        // SAFETY: this retained delegate implements showLibrary:.
        unsafe { library.setTarget(Some(self)) };
        view_menu.addItem(&library);
        let history = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("History…"),
                Some(sel!(showHistory:)),
                &NSString::from_str(""),
            )
        };
        unsafe { history.setTarget(Some(self)) };
        view_menu.addItem(&history);
        view_item.setSubmenu(Some(&view_menu));
        main_menu.addItem(&view_item);
        main_menu.addItem(&self.window_menu_item(mtm));
        let help_menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("Help"));
        let help_item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Help"),
                None,
                &NSString::from_str(""),
            )
        };
        let report = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str("Report a Problem…"),
                Some(sel!(reportProblem:)),
                &NSString::from_str(""),
            )
        };
        unsafe { report.setTarget(Some(self)) };
        help_menu.addItem(&report);
        help_item.setSubmenu(Some(&help_menu));
        main_menu.addItem(&help_item);
        NSApplication::sharedApplication(mtm).setHelpMenu(Some(&help_menu));
        main_menu
    }

    #[allow(clippy::too_many_lines)] // One native factory owns Home's controls and retained lifetimes.
    fn create_home_window(&self, mtm: MainThreadMarker) -> &HomeViews {
        if let Some(views) = self.ivars().home_views.get() {
            return views;
        }
        let display_preferences = self
            .ivars()
            .model
            .borrow()
            .as_ref()
            .expect("SettingsModel must outlive Home")
            .preferences()
            .display
            .clone();
        let content_size = display_preferences.initial_content_size_points();
        let mut style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable;
        if display_preferences.resize_policy == ResizePolicy::FollowWindow {
            style |= NSWindowStyleMask::Resizable;
        }
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(
                    NSPoint::new(0.0, 0.0),
                    NSSize::new(content_size.width, content_size.height),
                ),
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Limen"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        window.setSubtitle(&NSString::from_str("Starting…"));
        window.setCollectionBehavior(NSWindowCollectionBehavior::FullScreenPrimary);
        window.setContentMinSize(NSSize::new(640.0, 360.0));
        window.setContentAspectRatio(NSSize::new(
            f64::from(display_preferences.width),
            f64::from(display_preferences.height),
        ));
        window.center();
        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        let toolbar = NSToolbar::initWithIdentifier(
            NSToolbar::alloc(mtm),
            &NSString::from_str("Limen.Home.Toolbar"),
        );
        toolbar.setDelegate(Some(ProtocolObject::from_ref(self)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconOnly);
        toolbar.setAllowsUserCustomization(false);
        window.setToolbarStyle(NSWindowToolbarStyle::UnifiedCompact);
        window.setToolbar(Some(&toolbar));
        // A preferred guest mode is not permission to create a window larger
        // than the Mac display. Clamp after installing the native toolbar.
        if let Some(screen) = NSScreen::mainScreen(mtm) {
            let available = screen.visibleFrame().size;
            let factor = ((available.width - 64.0) / content_size.width)
                .min((available.height - 96.0) / content_size.height)
                .min(1.0);
            if factor > 0.0 {
                window.setContentSize(NSSize::new(
                    content_size.width * factor,
                    content_size.height * factor,
                ));
            }
        }
        window.center();
        let content = window
            .contentView()
            .expect("Limen Home window must have a view");

        let presentation = HomePresentationHost::new(mtm, content.bounds(), &display_preferences)
            .expect("Limen Home needs a Metal presentation host");
        content.addSubview(presentation.view());
        let (notice_card, stopped_notice, recovery_button) =
            self.make_stopped_home_controls(mtm, &content);
        let repair_action = self.make_home_action(mtm, &content, "Recover", sel!(recoverDisk:));
        let force_stop_button =
            self.make_home_action(mtm, &content, "Force Stop", sel!(forceStopVm:));
        let resume_disk_button =
            self.make_home_action(mtm, &content, "Resume", sel!(resumeDiskIo:));
        let hide_notice_button =
            self.make_home_action(mtm, &content, "Hide", sel!(hideShaderNotice:));
        let setup = SetupView::new(mtm);
        // SAFETY: setupAction: is implemented by this retained main-thread delegate.
        unsafe {
            setup.action.setTarget(Some(self));
            setup.action.setAction(Some(sel!(setupAction:)));
            setup.details.setTarget(Some(self));
            setup.details.setAction(Some(sel!(setupDetails:)));
        }
        content.addSubview(&setup.view);

        let views = self.ivars().home_views.get_or_init(|| HomeViews {
            window,
            presentation,
            toolbar,
            notice_card,
            stopped_notice,
            recovery_button,
            recover_button: repair_action,
            force_stop_button,
            resume_disk_button,
            hide_notice_button,
            display_failed: Cell::new(false),
            setup,
        });
        self.layout_home();
        views
    }

    fn make_stopped_home_controls(
        &self,
        mtm: MainThreadMarker,
        content: &NSView,
    ) -> (Retained<NSBox>, Retained<NSTextField>, Retained<NSButton>) {
        // The card keeps the notice and its actions together and readable
        // over a still-presenting guest desktop.
        let card = NSBox::initWithFrame(NSBox::alloc(mtm), NSRect::ZERO);
        card.setBoxType(NSBoxType::Custom);
        card.setTitlePosition(NSTitlePosition::NoTitle);
        card.setBorderWidth(0.5);
        card.setBorderColor(&NSColor::colorWithWhite_alpha(1.0, 0.12));
        card.setFillColor(&NSColor::colorWithWhite_alpha(0.08, 0.92));
        card.setCornerRadius(12.0);
        card.setHidden(true);
        content.addSubview(&card);
        let notice = NSTextField::wrappingLabelWithString(
            &NSString::from_str("Limen is off.\nChoose Start to turn it on."),
            mtm,
        );
        notice.setFont(Some(&NSFont::systemFontOfSize(20.0)));
        notice.setSelectable(true);
        notice.setAlignment(NSTextAlignment::Center);
        notice.setTextColor(Some(&NSColor::whiteColor()));
        notice.setHidden(true);
        content.addSubview(&notice);
        let recovery_button = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(140.0, 32.0)),
        );
        recovery_button.setTitle(&NSString::from_str("Check Disk"));
        recovery_button.setHidden(true);
        // SAFETY: the retained main-thread delegate implements showDiskRecovery:.
        unsafe {
            recovery_button.setTarget(Some(self));
            recovery_button.setAction(Some(sel!(showDiskRecovery:)));
        }
        content.addSubview(&recovery_button);
        (card, notice, recovery_button)
    }

    fn prepare_home_resize(&self) {
        if let Some(home) = self.ivars().home_views.get()
            && let Err(error) = home.presentation.prepare_for_resize()
        {
            eprintln!("could not keep Limen visible during resize: {error:#}");
        }
    }

    fn make_home_action(
        &self,
        mtm: MainThreadMarker,
        content: &NSView,
        title: &str,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        let button = NSButton::initWithFrame(
            NSButton::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(140.0, 32.0)),
        );
        button.setTitle(&NSString::from_str(title));
        button.setHidden(true);
        // SAFETY: this retained main-thread delegate implements the action.
        unsafe {
            button.setTarget(Some(self));
            button.setAction(Some(action));
        }
        content.addSubview(&button);
        button
    }

    fn layout_home(&self) {
        let Some(views) = self.ivars().home_views.get() else {
            return;
        };
        let Some(content) = views.window.contentView() else {
            return;
        };
        views.presentation.set_frame(content.bounds());
        let bounds = content.bounds();
        // Lay the notice and whichever actions are visible out as one centered
        // group, so a long message never pushes its buttons away from it.
        let notice_width = (bounds.size.width - 48.0 - 2.0 * NOTICE_PADDING).clamp(0.0, 560.0);
        let text_height = views
            .stopped_notice
            .sizeThatFits(NSSize::new(notice_width, f64::MAX))
            .height
            .ceil()
            .min((bounds.size.height - 120.0).max(0.0));
        let buttons: Vec<&NSButton> = [
            &views.recovery_button,
            &views.recover_button,
            &views.force_stop_button,
            &views.resume_disk_button,
            &views.hide_notice_button,
        ]
        .into_iter()
        .map(|button| &**button)
        .filter(|button| !button.isHidden())
        .collect();
        let buttons_height = if buttons.is_empty() {
            0.0
        } else {
            20.0 + NOTICE_BUTTON_HEIGHT
        };
        let group_height = text_height + buttons_height;
        let group_bottom = ((bounds.size.height - group_height) / 2.0).max(0.0);
        let text_bottom = group_bottom + buttons_height;
        views.stopped_notice.setFrame(NSRect::new(
            NSPoint::new((bounds.size.width - notice_width) / 2.0, text_bottom),
            NSSize::new(notice_width, text_height),
        ));
        #[allow(clippy::cast_precision_loss)]
        let row_width =
            buttons.len() as f64 * (NOTICE_BUTTON_WIDTH + NOTICE_BUTTON_GAP) - NOTICE_BUTTON_GAP;
        let mut x = (bounds.size.width - row_width) / 2.0;
        for button in buttons {
            button.setFrame(NSRect::new(
                NSPoint::new(x, group_bottom),
                NSSize::new(NOTICE_BUTTON_WIDTH, NOTICE_BUTTON_HEIGHT),
            ));
            x += NOTICE_BUTTON_WIDTH + NOTICE_BUTTON_GAP;
        }
        let card_width = notice_width.max(row_width) + 2.0 * NOTICE_PADDING;
        views.notice_card.setFrame(NSRect::new(
            NSPoint::new(
                (bounds.size.width - card_width) / 2.0,
                group_bottom - NOTICE_PADDING,
            ),
            NSSize::new(card_width, group_height + 2.0 * NOTICE_PADDING),
        ));
        views.notice_card.setHidden(views.stopped_notice.isHidden());
        views.setup.layout(content.bounds());
    }

    fn create_recovery_window(&self, mtm: MainThreadMarker) -> &RecoveryViews {
        self.ivars().recovery_views.get_or_init(|| {
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(520.0, 330.0)),
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Miniaturizable,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            unsafe { window.setReleasedWhenClosed(false) };
            window.setTitle(&NSString::from_str("Disk Recovery"));
            window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
            window.center();
            let content = window
                .contentView()
                .expect("disk recovery window must have a view");
            let title = NSTextField::labelWithString(&NSString::from_str("Limen’s disk"), mtm);
            title.setFont(Some(&NSFont::boldSystemFontOfSize(15.0)));
            title.setFrame(NSRect::new(
                NSPoint::new(20.0, 290.0),
                NSSize::new(480.0, 20.0),
            ));
            content.addSubview(&title);
            let summary = NSTextField::wrappingLabelWithString(&NSString::new(), mtm);
            summary.setFrame(NSRect::new(
                NSPoint::new(20.0, 166.0),
                NSSize::new(480.0, 116.0),
            ));
            content.addSubview(&summary);
            let explanation = NSTextField::wrappingLabelWithString(
                &NSString::from_str(
                    "Check Disk reads the disk without changing it.\n\
                     Full Backup saves a complete copy of the disk first.\n\
                     Recover repairs the disk in place, then checks it. It doesn’t make a backup.",
                ),
                mtm,
            );
            explanation.setFont(Some(&NSFont::systemFontOfSize(11.0)));
            explanation.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
            explanation.setFrame(NSRect::new(
                NSPoint::new(20.0, 64.0),
                NSSize::new(480.0, 50.0),
            ));
            content.addSubview(&explanation);
            let button = |title: &str, x: f64, width: f64, action: objc2::runtime::Sel| {
                let button = Self::make_button_at(self, &content, mtm, title, x, 16.0, action);
                button.setFrame(NSRect::new(NSPoint::new(x, 16.0), NSSize::new(width, 28.0)));
                button.setFont(Some(&NSFont::systemFontOfSize(13.0)));
                button
            };
            let inspect = button("Check Disk", 14.0, 110.0, sel!(inspectDisk:));
            let preserve = button("Full Backup", 270.0, 120.0, sel!(preserveDisk:));
            let recover = button("Recover", 396.0, 110.0, sel!(recoverDisk:));
            RecoveryViews {
                window,
                summary,
                inspect,
                preserve,
                recover,
            }
        })
    }

    #[allow(clippy::too_many_lines)]
    fn create_settings_window(&self, mtm: MainThreadMarker) -> &SettingsViews {
        if let Some(views) = self.ivars().settings_views.get() {
            return views;
        }
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(640.0, 500.0)),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&NSString::from_str("Limen Settings"));
        window.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        let toolbar = NSToolbar::initWithIdentifier(
            NSToolbar::alloc(mtm),
            &NSString::from_str(SETTINGS_TOOLBAR),
        );
        toolbar.setDelegate(Some(ProtocolObject::from_ref(self)));
        toolbar.setDisplayMode(NSToolbarDisplayMode::IconAndLabel);
        toolbar.setAllowsUserCustomization(false);
        window.setToolbarStyle(NSWindowToolbarStyle::Preference);
        window.setToolbar(Some(&toolbar));
        window.center();
        let content = window.contentView().expect("Settings has a content view");
        let frame = NSRect::new(
            NSPoint::new(0.0, 44.0),
            NSSize::new(640.0, content.bounds().size.height - 44.0),
        );

        let general = SettingsForm::new(
            mtm,
            frame,
            1560.0,
            "General",
            "Hardware, storage, updates and privacy",
        );
        general.section("Hardware");
        let group = general.group(3);
        let cpu_cores = self.bind_settings_choice(
            &general.choice(
                &group,
                0,
                "CPU cores",
                "Applies the next time Limen starts",
                &[] as &[&str],
            ),
            sel!(selectCpuCores:),
        );
        let memory = self.bind_settings_choice(
            &general.choice(
                &group,
                1,
                "Memory",
                "Applies the next time Limen starts",
                &[] as &[&str],
            ),
            sel!(selectMemory:),
        );
        let graphics_memory = self.bind_settings_choice(
            &general.choice(
                &group,
                2,
                "Graphics memory",
                "Applies the next time Limen starts",
                &[] as &[&str],
            ),
            sel!(selectGraphicsMemory:),
        );
        let resource_notice = general.note("", 34.0);
        general.section("Connections");
        let group = general.group(3);
        let networking = self.bind_settings_choice(
            &general.toggle(
                &group,
                0,
                "Internet access",
                "Applies the next time Limen starts",
                &SettingsModel::enabled_labels(),
                1,
            ),
            sel!(selectNetworking:),
        );
        let audio = self.bind_settings_choice(
            &general.toggle(
                &group,
                1,
                "Sound",
                "Applies the next time Limen starts",
                &SettingsModel::enabled_labels(),
                1,
            ),
            sel!(selectAudio:),
        );
        // Keyboard and mouse can't be turned off, so the row isn't shown. The
        // picker stays for saved-value refresh, in a view that isn't attached.
        let detached = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(592.0, 52.0)),
        );
        let input = self.bind_settings_choice(
            &general.choice(
                &detached,
                0,
                "Keyboard and mouse",
                "Always on",
                &SettingsModel::enabled_labels(),
            ),
            sel!(selectInput:),
        );
        input.setAutoenablesItems(false);
        if let Some(item) = input.itemAtIndex(0) {
            item.setEnabled(false);
            item.setToolTip(Some(&NSString::from_str(
                "Keyboard and mouse are needed to use Limen.",
            )));
        }
        let clipboard = self.bind_settings_choice(
            &general.choice(
                &group,
                2,
                "Clipboard",
                "Shares copied text with your Mac",
                &SettingsModel::clipboard_labels(),
            ),
            sel!(selectClipboard:),
        );
        general.section("Storage");
        let group = general.group(4);
        let SizeRow {
            field: disk_field,
            stepper: disk_stepper,
            unit: disk_unit,
            detail: disk_detail,
        } = general.size(
            &group,
            0,
            "Disk size",
            "Uses Mac space only as apps fill it",
            &["GB", "TB"],
        );
        // SAFETY: AppDelegate outlives these controls and implements changeDiskSize:.
        unsafe {
            disk_field.setTarget(Some(self));
            disk_field.setAction(Some(sel!(changeDiskSize:)));
            disk_stepper.setTarget(Some(self));
            disk_stepper.setAction(Some(sel!(changeDiskSize:)));
            disk_unit.setTarget(Some(self));
            disk_unit.setAction(Some(sel!(changeDiskSize:)));
        }
        // The typed size replaces the old preset menu. Its picker stays, unshown,
        // for saved-value refresh and the preset policy checks.
        let unshown = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(592.0, 52.0)),
        );
        let disk_size = self.bind_settings_choice(
            &general.choice(
                &unshown,
                0,
                "Disk size",
                "",
                &SettingsModel::disk_size_labels(),
            ),
            sel!(selectDiskSize:),
        );
        let update_backup = self.bind_settings_choice(
            &general.toggle(
                &group,
                1,
                "Keep a backup before updates",
                "Removed after Limen next shuts down normally",
                &["Off", "On"],
                1,
            ),
            sel!(selectUpdateBackup:),
        );
        update_backup.selectItemAtIndex(isize::from(
            limen_app::machine_storage::keeps_update_backup(&self.ivars().disks).unwrap_or(false),
        ));
        let storage_buttons = general.buttons(
            &group,
            2,
            "Free up space",
            "Remove the update backup or older versions",
            &["Delete Backup", "Free Up Space…"],
        );
        unsafe {
            storage_buttons[0].setTarget(Some(self));
            storage_buttons[0].setAction(Some(sel!(deleteUpdateBackup:)));
            storage_buttons[1].setTarget(Some(self));
            storage_buttons[1].setAction(Some(sel!(deleteOldGenerations:)));
        }
        let retry_cleanup = general.buttons(
            &group,
            3,
            "Cleanup",
            "Only needed if cleanup reported a problem",
            &["Retry Cleanup"],
        );
        unsafe {
            retry_cleanup[0].setTarget(Some(self));
            retry_cleanup[0].setAction(Some(sel!(retryStorageCleanup:)));
        }
        let storage_summary = general.note(
            &limen_app::machine_storage::storage_summary(&self.ivars().disks)
                .unwrap_or_else(|error| format!("{error:#}")),
            40.0,
        );
        let linux_group = general.group(2);
        let linux_games_button =
            general.buttons(&linux_group, 0, "Linux Games", "", &["Download"])[0].clone();
        linux_games_button.setToolTip(Some(&NSString::from_str(
            limen_app::linux_games::DOWNLOAD_HINT,
        )));
        unsafe {
            linux_games_button.setTarget(Some(self));
            linux_games_button.setAction(Some(sel!(changeLinuxGames:)));
        }
        let linux_games_size = NSTextField::labelWithString(&NSString::from_str(""), mtm);
        linux_games_size.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        linux_games_size.setTextColor(Some(&NSColor::secondaryLabelColor()));
        linux_games_size.setFrame(NSRect::new(
            NSPoint::new(16.0, 64.0),
            NSSize::new(300.0, 17.0),
        ));
        linux_group.addSubview(&linux_games_size);
        let linux_description = NSTextField::wrappingLabelWithString(
            &NSString::from_str(limen_app::linux_games::DESCRIPTION),
            mtm,
        );
        linux_description.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        linux_description.setTextColor(Some(&NSColor::secondaryLabelColor()));
        linux_description.setFrame(NSRect::new(
            NSPoint::new(16.0, 8.0),
            NSSize::new(544.0, 38.0),
        ));
        linux_group.addSubview(&linux_description);
        general.section("Updates");
        let group = general.group(3);
        let update_channel = self.bind_settings_choice(
            &general.choice(
                &group,
                0,
                "Update channel",
                "Beta and Alpha include early releases",
                &["Stable", "Beta", "Alpha"],
            ),
            sel!(selectUpdateChannel:),
        );
        let update_checks = self.bind_settings_choice(
            &general.toggle(
                &group,
                1,
                "Check at startup",
                "Downloads always need your approval",
                &["Off", "On"],
                1,
            ),
            sel!(selectUpdateChecks:),
        );
        let update_buttons = general.buttons(
            &group,
            2,
            "Check now",
            "Look for a new version of Limen",
            &["Check for Updates…"],
        );
        // SAFETY: this main-thread delegate implements the button selector.
        unsafe {
            update_buttons[0].setTarget(Some(self));
            update_buttons[0].setAction(Some(sel!(checkAppUpdates:)));
        }
        general.section("Privacy");
        let group = general.group(2);
        let telemetry_sharing = self.bind_settings_choice(
            &general.choice(
                &group,
                0,
                "Share anonymous summaries",
                "Crash, hang and speed summaries · no logs or IDs",
                &TELEMETRY_CHOICES,
            ),
            sel!(selectTelemetrySharing:),
        );
        // "Not chosen" only reports the first-start state; it can't be picked.
        telemetry_sharing.setAutoenablesItems(false);
        if let Some(item) = telemetry_sharing.itemAtIndex(0) {
            item.setEnabled(false);
            item.setToolTip(Some(&NSString::from_str("Choose Share or Don’t Share.")));
        }
        telemetry_sharing.selectItemAtIndex(self.telemetry_choice_index());
        let telemetry_notice = general.buttons(
            &group,
            1,
            "What Limen shares",
            "The exact list, and what is never sent",
            &["Show Details…"],
        );
        unsafe {
            telemetry_notice[0].setTarget(Some(self));
            telemetry_notice[0].setAction(Some(sel!(showTelemetryNotice:)));
        }
        let display_form = SettingsForm::new(mtm, frame, 456.0, "Display", "Screen and window");
        let group = display_form.group(5);
        let resolution = self.bind_settings_choice(
            &display_form.choice(
                &group,
                0,
                "Resolution",
                "Size of Limen’s desktop",
                &SettingsModel::resolution_labels(),
            ),
            sel!(selectResolution:),
        );
        let retina_scale = self.bind_settings_choice(
            &display_form.choice(
                &group,
                1,
                "Interface scale",
                "Size of text and controls",
                &SettingsModel::retina_scale_labels(),
            ),
            sel!(selectRetinaScale:),
        );
        let fullscreen = self.bind_settings_choice(
            &display_form.choice(
                &group,
                2,
                "Start in",
                "Windowed or full screen",
                &SettingsModel::fullscreen_labels(),
            ),
            sel!(selectFullscreen:),
        );
        let resize_policy = self.bind_settings_choice(
            &display_form.choice(
                &group,
                3,
                "Window resizing",
                "Follow the window size, or keep a fixed resolution",
                &SettingsModel::resize_policy_labels(),
            ),
            sel!(selectResizePolicy:),
        );
        let refresh_target = self.bind_settings_choice(
            &display_form.choice(
                &group,
                4,
                "Display refresh",
                "Applies right away",
                &SettingsModel::refresh_target_labels(),
            ),
            sel!(selectRefreshTarget:),
        );
        let (stack_labels, option_settings) = {
            let model = self.ivars().model.borrow();
            let model = model.as_ref().expect("SettingsModel outlives Settings");
            (
                model.api_stack_labels(limen_core::GraphicsApiFamily::D3d11),
                model.graphics_option_settings().unwrap_or_default(),
            )
        };
        let option_count =
            u32::try_from(option_settings.len()).expect("catalogue option count fits u32");
        let graphics_form = SettingsForm::new(
            mtm,
            frame,
            (130.0 + 64.0 * f64::from(option_count + 5)).max(456.0),
            "Graphics",
            "Used by apps you start next",
        );
        graphics_form.section("By graphics type");
        let group = graphics_form.group(7);
        let graphics_stack = self.bind_settings_choice(
            &graphics_form.choice(
                &group,
                3,
                "Direct3D 11",
                "Most current Windows apps",
                &stack_labels,
            ),
            sel!(selectGraphicsStack:),
        );
        graphics_stack.setEnabled(
            !self
                .ivars()
                .model
                .borrow()
                .as_ref()
                .expect("settings model is open")
                .api_stack_choices(limen_core::GraphicsApiFamily::D3d11)
                .is_empty(),
        );
        set_settings_route_tooltips(
            &graphics_stack,
            self.ivars()
                .model
                .borrow()
                .as_ref()
                .expect("settings model is open"),
            limen_core::GraphicsApiFamily::D3d11,
        );
        let mut api_stacks = Vec::new();
        for (index, api, label, detail) in [
            (
                6,
                limen_core::GraphicsApiFamily::Vulkan,
                "Vulkan",
                "Apps that use Vulkan",
            ),
            (
                5,
                limen_core::GraphicsApiFamily::OpenGl,
                "OpenGL",
                "Apps that use OpenGL",
            ),
            (
                4,
                limen_core::GraphicsApiFamily::D3d12,
                "Direct3D 12",
                "Newer Windows apps",
            ),
            (
                0,
                limen_core::GraphicsApiFamily::D3d8,
                "Direct3D 8",
                "Older Windows apps",
            ),
            (
                1,
                limen_core::GraphicsApiFamily::D3d9,
                "Direct3D 9",
                "Many older Windows apps",
            ),
            (
                2,
                limen_core::GraphicsApiFamily::D3d10,
                "Direct3D 10",
                "Some Windows apps from 2007–2010",
            ),
        ] {
            let model = self.ivars().model.borrow();
            let model = model.as_ref().expect("settings model is open");
            let picker = self.bind_settings_choice(
                &graphics_form.choice(&group, index, label, detail, &model.api_stack_labels(api)),
                sel!(selectApiStack:),
            );
            picker.setEnabled(!model.api_stack_choices(api).is_empty());
            set_settings_route_tooltips(&picker, model, api);
            api_stacks.push((api, picker));
        }
        graphics_form.section("Limen desktop");
        let group = graphics_form.group(1);
        let desktop = self.bind_settings_choice(
            &graphics_form.choice(
                &group,
                0,
                "Desktop graphics",
                "Changing this may change the graphics settings above",
                &self
                    .ivars()
                    .model
                    .borrow()
                    .as_ref()
                    .expect("settings model is open")
                    .desktop_choice_labels(),
            ),
            sel!(selectDesktopProfile:),
        );
        let advanced = SettingsForm::new(
            mtm,
            frame,
            456.0,
            "Advanced",
            "Compatibility and diagnostics for every app",
        );
        advanced.section("Compatibility");
        let group = advanced.group(option_count.max(1));
        // Rows read general first, then Direct3D 12, then logging; the picker
        // list keeps catalogue order for refresh.
        let mut row_order: Vec<String> = option_settings
            .iter()
            .map(|option| option.id.clone())
            .collect();
        row_order.sort_by_key(|id| {
            [
                "drawable-count",
                "frame-rate-limit",
                "reported-gpu",
                "d3d12-feature-level-12",
                "d3d12-shader-model-66",
                "d3d12-claimed-feature-level",
                "graphics-debug",
            ]
            .iter()
            .position(|known| known == id)
            .unwrap_or(usize::MAX)
        });
        let graphics_options = option_settings
            .into_iter()
            .enumerate()
            .map(|(index, option)| {
                let row_index = u32::try_from(
                    row_order
                        .iter()
                        .position(|id| *id == option.id)
                        .unwrap_or(index),
                )
                .expect("catalogue index fits u32");
                let hint = graphics_option_hint(&option);
                let row = if option.values == ["Off", "On"] {
                    advanced.toggle(&group, row_index, &option.label, &hint, &option.values, 1)
                } else {
                    advanced.choice(&group, row_index, &option.label, &hint, &option.values)
                };
                let picker = self.bind_settings_choice(&row, sel!(selectGraphicsOption:));
                picker.setTag(isize::try_from(index).expect("catalogue index fits isize"));
                picker.setEnabled(option.supported);
                GraphicsOptionPicker {
                    id: option.id,
                    picker,
                    hint: row.detail,
                }
            })
            .collect();
        let sharing = SettingsForm::new(
            mtm,
            frame,
            456.0,
            "Sharing",
            "Mac folders your apps can use",
        );
        let group = sharing.group(3);
        let shared_folders = self.bind_settings_choice(
            &sharing.choice(
                &group,
                0,
                "Shared folders",
                "Mac folders available in Limen",
                &["No shared folders"],
            ),
            sel!(selectSharedFolder:),
        );
        let shared_folder_access = self.bind_settings_choice(
            &sharing.choice(
                &group,
                1,
                "Access",
                "For the selected folder",
                &SettingsModel::shared_folder_access_labels(),
            ),
            sel!(selectSharedFolderAccess:),
        );
        let buttons = sharing.buttons(
            &group,
            2,
            "Manage",
            "Up to 8 folders",
            &["Add Folder…", "Remove"],
        );
        // SAFETY: AppDelegate outlives the Settings buttons, and both
        // selectors are single-sender actions defined above.
        unsafe {
            buttons[0].setTarget(Some(self));
            buttons[0].setAction(Some(sel!(addSharedFolder:)));
            buttons[1].setTarget(Some(self));
            buttons[1].setAction(Some(sel!(removeSharedFolder:)));
        }
        let remove_shared_folder = buttons[1].clone();
        sharing.note(
            "Files stay on your Mac and aren’t copied. Changes appear in Limen within a \
             second. Choose Read Only to keep apps from changing a folder.",
            56.0,
        );
        advanced.section("Diagnostics");
        let group = advanced.group(3);
        let fex_cache_policy = self.bind_settings_choice(
            &advanced.toggle(
                &group,
                0,
                "Translation cache",
                "Keeps translated code until Limen restarts · 256 MB",
                &SettingsModel::fex_cache_policy_labels(),
                1,
            ),
            sel!(selectFexCachePolicy:),
        );
        let game_logs = self.bind_settings_choice(
            &advanced.toggle(
                &group,
                1,
                "Detailed app logs",
                "Slower · applies the next time an app starts",
                &SettingsModel::game_log_labels(),
                0,
            ),
            sel!(selectGameLogs:),
        );
        let logs = advanced.buttons(
            &group,
            2,
            "Saved logs",
            "Open them in Finder",
            &["Show in Finder"],
        );
        unsafe {
            logs[0].setTarget(Some(self));
            logs[0].setAction(Some(sel!(showSessionLogs:)));
        }
        // Keep the controls for value refresh, but attach them only in developer
        // mode. A detached group reserves no space in the consumer pane.
        let developer_group = if developer_mode() {
            advanced.section("Developer");
            advanced.group(3)
        } else {
            NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(592.0, 264.0)),
            )
        };
        let developer_ssh = self.bind_settings_choice(
            &advanced.toggle(
                &developer_group,
                0,
                "SSH access",
                "Keys only · applies the next time Limen starts",
                &SettingsModel::enabled_labels(),
                1,
            ),
            sel!(selectDeveloperSsh:),
        );
        let developer_console = self.bind_settings_choice(
            &advanced.toggle(
                &developer_group,
                1,
                "Recovery console",
                "Applies the next time Limen starts",
                &SettingsModel::enabled_labels(),
                1,
            ),
            sel!(selectDeveloperConsole:),
        );
        let copy_ssh = advanced.buttons(
            &developer_group,
            2,
            "Connect with SSH",
            "Uses Limen’s developer key",
            &["Copy Command"],
        );
        unsafe {
            copy_ssh[0].setTarget(Some(self));
            copy_ssh[0].setAction(Some(sel!(copyDeveloperSsh:)));
        }

        for form in [&general, &display_form, &graphics_form, &sharing, &advanced] {
            form.finish();
        }
        let switches: Vec<_> = [&general, &display_form, &graphics_form, &sharing, &advanced]
            .into_iter()
            .flat_map(SettingsForm::take_switches)
            .collect();
        let panes = vec![
            general.view,
            display_form.view,
            graphics_form.view,
            sharing.view,
            advanced.view,
        ];
        for (index, pane) in panes.iter().enumerate() {
            pane.setHidden(index != 0);
            content.addSubview(pane);
        }
        let message =
            Self::add_multiline_label(&content, mtm, "Changes are saved automatically.", 8.0, 30.0);
        message.setFont(Some(&objc2_app_kit::NSFont::systemFontOfSize(11.0)));
        message.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
        message.setFrame(NSRect::new(
            NSPoint::new(24.0, 8.0),
            NSSize::new(480.0, 30.0),
        ));
        let done = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str("Done"),
                Some(self),
                Some(sel!(settingsDone:)),
                mtm,
            )
        };
        done.setFrame(NSRect::new(
            NSPoint::new(520.0, 10.0),
            NSSize::new(96.0, 26.0),
        ));
        content.addSubview(&done);
        let preferences = PreferencePickers {
            graphics_stack,
            api_stacks,
            desktop,
            resolution,
            retina_scale,
            fullscreen,
            resize_policy,
            refresh_target,
            cpu_cores,
            memory,
            graphics_memory,
            resource_notice,
            disk_size,
            disk_field,
            disk_stepper,
            disk_unit,
            disk_detail,
            disk_path: self.ivars().disks.default_disk_path(),
            update_backup,
            delete_backup: storage_buttons[0].clone(),
            storage_summary,
            linux_games_button,
            linux_games_size,
            #[cfg(feature = "developer-tools")]
            linux_games_group: linux_group,
            telemetry_sharing,
            update_channel,
            update_checks,
            networking,
            developer_ssh,
            developer_console,
            audio,
            input,
            clipboard,
            fex_cache_policy,
            game_logs,
            graphics_options,
            shared_folders,
            shared_folder_access,
            remove_shared_folder,
            add_shared_folder: buttons[0].clone(),
        };
        let views = self.ivars().settings_views.get_or_init(|| SettingsViews {
            window,
            toolbar,
            panes,
            preferences,
            switches,
            message,
        });
        if let Some(model) = self.ivars().model.borrow().as_ref() {
            Self::refresh_resource_pickers(model, &views.preferences);
            Self::apply_prerelease_picker_policy(model, &views.preferences);
        }
        self.show_settings_pane(0);
        self.refresh_shared_folders();
        self.refresh_settings_contents(true);
        views
    }

    /// Ask for a folder to share. Returns None when the player cancels.
    fn choose_folder(&self) -> Option<PathBuf> {
        let mtm = MainThreadMarker::from(self);
        let panel = NSOpenPanel::openPanel(mtm);
        panel.setCanChooseDirectories(true);
        panel.setCanChooseFiles(false);
        panel.setAllowsMultipleSelection(false);
        panel.setCanCreateDirectories(true);
        panel.setPrompt(Some(&NSString::from_str("Share")));
        panel.setMessage(Some(&NSString::from_str(
            "Choose a folder to share with Limen. Its files stay on your Mac.",
        )));
        if panel.runModal() != NSModalResponseOK {
            return None;
        }
        let url = panel.URLs().firstObject()?;
        url.path().map(|path| PathBuf::from(path.to_string()))
    }

    fn publish_title_routes(&self) -> Result<limen_app::vm_service::LiveRoutes> {
        let catalogue = limen_core::GraphicsCatalogue::from_toml(&std::fs::read_to_string(
            self.ivars().resources.graphics_catalogue(),
        )?)?;
        limen_app::title_routes::publish_with_capabilities(
            &self.ivars().application_support,
            &self.ivars().disks.default_disk_path(),
            &catalogue,
            self.ivars().controller.borrow().capabilities(),
        )
    }

    fn publish_selected_title_routes(
        &self,
        title: &str,
    ) -> Result<limen_app::vm_service::LiveRoutes> {
        let catalogue = limen_core::GraphicsCatalogue::from_toml(&std::fs::read_to_string(
            self.ivars().resources.graphics_catalogue(),
        )?)?;
        limen_app::title_routes::publish_selected_with_capabilities(
            &self.ivars().application_support,
            &self.ivars().disks.default_disk_path(),
            title,
            &catalogue,
            self.ivars().controller.borrow().capabilities(),
        )
    }

    /// Hand saved per-API graphics routes to a running VM. Returns the
    /// message to show when they changed; other Settings wait for a restart.
    fn publish_graphics_routes(&self) -> Option<&'static str> {
        if !self.ivars().controller.borrow().owns_process() {
            return None;
        }
        let result = self.publish_title_routes();
        match result {
            Ok(limen_app::vm_service::LiveRoutes::Applied) => {
                Some("Saved. Applies to apps you start from now on.")
            }
            Ok(limen_app::vm_service::LiveRoutes::Unchanged) => None,
            Ok(limen_app::vm_service::LiveRoutes::NeedsRestart) => {
                Some("Saved. Restart Limen to apply the desktop change.")
            }
            Err(error) => {
                eprintln!("could not update the running VM’s graphics routes: {error:#}");
                Some("Saved. Restart Limen to apply it.")
            }
        }
    }

    /// Hand renderer options (Direct3D 12 compatibility, graphics debug logs)
    /// to a running VM: renderers for apps started from now on read them.
    fn publish_renderer_settings(&self) -> Option<&'static str> {
        if !self.ivars().controller.borrow().owns_process() {
            return None;
        }
        let model = self.ivars().model.borrow();
        let model = model.as_ref()?;
        let result = std::fs::read_to_string(self.ivars().resources.graphics_catalogue())
            .map_err(anyhow::Error::from)
            .and_then(|source| {
                limen_core::GraphicsCatalogue::from_toml(&source).map_err(Into::into)
            })
            .and_then(|catalogue| {
                limen_app::vm_service::publish_renderer_settings(
                    &catalogue,
                    model.preferences(),
                    &self.ivars().disks.default_disk_path(),
                )
            });
        match result {
            Ok(true) => Some("Saved. Applies to apps you start from now on."),
            Ok(false) => None,
            Err(error) => {
                eprintln!("could not update the running VM’s renderer settings: {error:#}");
                Some("Saved. Restart Limen to apply it.")
            }
        }
    }

    /// Hand the saved share list to a running VM, which rereads it within
    /// half a second; without a VM the next start writes it anyway.
    fn publish_shared_folders(&self) {
        let disk = self.ivars().disks.default_disk_path();
        let folders = match self.ivars().model.borrow().as_ref() {
            // Keep Limen's log share in the served list alongside the player's.
            Some(model) => limen_app::vm_service::served_shared_folders(model.preferences(), &disk)
                .unwrap_or_else(|_| model.preferences().vm.shared_folders.clone()),
            None => return,
        };
        let file = limen_app::vm_service::shared_folders_file(&disk);
        let running = self.ivars().controller.borrow().owns_process();
        let written = limen_core::SharedFolder::write_live_list(&file, &folders);
        // With no VM running, the next start writes the list itself.
        let message = match (written, running) {
            (Ok(()), true) => "Saved. The change appears in Limen within a second.".to_owned(),
            (_, false) => "Saved. Applies the next time Limen starts.".to_owned(),
            (Err(_), true) => "Saved. Restart Limen to apply it.".to_owned(),
        };
        if let Some(views) = self.ivars().settings_views.get() {
            views.message.setStringValue(&NSString::from_str(&message));
        }
    }

    /// Rebuild the folder list and the selected folder's access choice.
    fn refresh_shared_folders(&self) {
        let Some(views) = self.ivars().settings_views.get() else {
            return;
        };
        let model = self.ivars().model.borrow();
        let Some(model) = model.as_ref() else { return };
        let pickers = &views.preferences;
        let labels = model.shared_folder_labels();
        let count = model.preferences().vm.shared_folders.len();
        let selected = usize::try_from(pickers.shared_folders.indexOfSelectedItem())
            .unwrap_or(0)
            .min(count.saturating_sub(1));
        let current: Vec<String> = (0..pickers.shared_folders.numberOfItems())
            .map(|index| pickers.shared_folders.itemTitleAtIndex(index))
            .map(|title| title.to_string())
            .collect();
        if current != labels {
            pickers.shared_folders.removeAllItems();
            for label in &labels {
                pickers
                    .shared_folders
                    .addItemWithTitle(&NSString::from_str(label));
            }
        }
        Self::select_picker(&pickers.shared_folders, selected);
        pickers.shared_folders.setEnabled(count > 0);
        pickers.shared_folder_access.setEnabled(count > 0);
        pickers.remove_shared_folder.setEnabled(count > 0);
        for picker in [&pickers.shared_folders, &pickers.shared_folder_access] {
            picker.setToolTip(Some(&NSString::from_str(if count == 0 {
                "Add a folder to share files with Limen."
            } else {
                "Choose a folder and who can change its files."
            })));
        }
        pickers
            .remove_shared_folder
            .setToolTip(Some(&NSString::from_str(
                "Select a shared folder to remove it.",
            )));
        Self::select_picker(
            &pickers.shared_folder_access,
            model.shared_folder_access_index(selected),
        );
        Self::apply_prerelease_picker_policy(model, pickers);
    }

    /// Apply a typed, stepped or re-united disk size. A disk never shrinks,
    /// so sizes below the existing disk are refused with its current size.
    fn apply_disk_size(&self, sender: &AnyObject) {
        use limen_app::{disk_gib_from, disk_size_label};
        let Some(views) = self.ivars().settings_views.get() else {
            return;
        };
        let pickers = &views.preferences;
        let is = |control: &AnyObject| std::ptr::eq(control, sender);
        if is(&pickers.disk_unit) {
            // Switching units only rewrites the number; the size stays.
            if let Some(model) = self.ivars().model.borrow().as_ref() {
                Self::sync_disk_size(model, pickers);
            }
            return;
        }
        let value = if is(&pickers.disk_stepper) {
            pickers.disk_stepper.doubleValue()
        } else {
            pickers
                .disk_field
                .stringValue()
                .to_string()
                .trim()
                .replace(',', ".")
                .parse()
                .unwrap_or(f64::NAN)
        };
        let Some(gib) = disk_gib_from(value, Self::disk_unit(pickers)) else {
            self.refresh("Type a size, like 600 GB or 1.5 TB.");
            return;
        };
        let largest = Self::largest_disk_gib(&pickers.disk_path);
        if gib > largest {
            self.refresh(&format!(
                "Limen’s disk can be up to {}, the size of your Mac’s drive.",
                disk_size_label(largest)
            ));
            return;
        }
        let existing = Self::existing_disk_gib(&pickers.disk_path);
        if gib < existing {
            self.refresh(&format!(
                "Limen’s disk is already {}. It can’t get smaller.",
                disk_size_label(existing)
            ));
            return;
        }
        if self
            .ivars()
            .model
            .borrow()
            .as_ref()
            .map(SettingsModel::disk_size_gib)
            == Some(gib)
        {
            if let Some(model) = self.ivars().model.borrow().as_ref() {
                Self::sync_disk_size(model, pickers);
            }
            return;
        }
        self.change(|model| model.set_disk_size_gib(gib));
    }

    fn disk_unit(pickers: &PreferencePickers) -> limen_app::DiskUnit {
        if pickers.disk_unit.indexOfSelectedItem() == 1 {
            limen_app::DiskUnit::Terabytes
        } else {
            limen_app::DiskUnit::Gigabytes
        }
    }

    /// The disk file's current size in whole GiB, or 0 before it exists.
    fn existing_disk_gib(path: &std::path::Path) -> u32 {
        const GIB: u64 = 1024 * 1024 * 1024;
        std::fs::metadata(path)
            .ok()
            .and_then(|metadata| u32::try_from(metadata.len().div_ceil(GIB)).ok())
            .unwrap_or(0)
    }

    /// The largest disk this Mac's drive allows (see `largest_disk_gib`).
    fn largest_disk_gib(path: &std::path::Path) -> u32 {
        limen_app::largest_disk_gib(path).unwrap_or(limen_app::settings_model::DISK_SIZE_MAX_GIB)
    }

    fn sync_disk_size(model: &SettingsModel, pickers: &PreferencePickers) {
        use limen_app::settings_model::DISK_SIZE_MIN_GIB;
        use limen_app::{DiskUnit, disk_size_in, disk_size_label};
        let gib = model.disk_size_gib();
        if pickers.disk_unit.tag() == 0 {
            // Start in the unit the size reads best in; keep the player's choice after.
            pickers
                .disk_unit
                .selectItemAtIndex(isize::from(DiskUnit::for_gib(gib) == DiskUnit::Terabytes));
            pickers.disk_unit.setTag(1);
        }
        let unit = Self::disk_unit(pickers);
        let value = disk_size_in(gib, unit);
        let text = match unit {
            DiskUnit::Gigabytes => format!("{value:.0}"),
            DiskUnit::Terabytes => format!("{value:.1}"),
        };
        pickers
            .disk_field
            .setStringValue(&NSString::from_str(&text));
        let existing = Self::existing_disk_gib(&pickers.disk_path);
        pickers
            .disk_stepper
            .setMinValue(disk_size_in(existing.max(DISK_SIZE_MIN_GIB), unit));
        pickers.disk_stepper.setMaxValue(disk_size_in(
            Self::largest_disk_gib(&pickers.disk_path).max(existing),
            unit,
        ));
        pickers.disk_stepper.setIncrement(match unit {
            DiskUnit::Gigabytes => 10.0,
            DiskUnit::Terabytes => 0.1,
        });
        pickers.disk_stepper.setDoubleValue(value);
        // The Mac's free space is in the summary below the Storage card.
        let detail = if existing > 0 && gib > existing {
            format!("Grows from {} at next start", disk_size_label(existing))
        } else {
            "Uses Mac space only as apps fill it".to_owned()
        };
        pickers
            .disk_detail
            .setStringValue(&NSString::from_str(&detail));
        pickers
            .disk_detail
            .setToolTip(Some(&NSString::from_str(&detail)));
    }

    fn bind_settings_choice(
        &self,
        row: &ChoiceRow,
        action: objc2::runtime::Sel,
    ) -> Retained<NSPopUpButton> {
        // SAFETY: All callers pass AppDelegate's single-sender preference
        // selectors. AppDelegate outlives every Settings control.
        unsafe {
            row.picker.setTarget(Some(self));
            row.picker.setAction(Some(action));
            if let Some(switch) = &row.switch {
                switch.setTarget(Some(self));
                switch.setAction(Some(sel!(toggleSettingsSwitch:)));
            }
        }
        row.picker.clone()
    }

    fn refresh_resource_pickers(model: &SettingsModel, views: &PreferencePickers) {
        Self::sync_disk_size(model, views);
        Self::select_picker(&views.update_channel, model.update_channel_index());
        Self::select_picker(
            &views.update_checks,
            usize::from(model.preferences().updates.check_at_startup),
        );
        for (picker, labels, selected) in [
            (
                &views.cpu_cores,
                model.cpu_labels(),
                model.selected_cpu_index(),
            ),
            (
                &views.memory,
                model.memory_labels(),
                model.selected_memory_index(),
            ),
            (
                &views.graphics_memory,
                model.graphics_memory_labels(),
                model.selected_graphics_memory_index(),
            ),
            (
                &views.resolution,
                model.resolution_choice_labels(),
                model.selected_resolution_index(),
            ),
            (
                &views.disk_size,
                model.disk_size_choice_labels(),
                model.selected_disk_size_index(),
            ),
        ] {
            let current: Vec<_> = (0..picker.numberOfItems())
                .filter_map(|index| {
                    picker
                        .itemAtIndex(index)
                        .map(|item| item.title().to_string())
                })
                .collect();
            if current != labels {
                picker.removeAllItems();
                for label in labels {
                    picker.addItemWithTitle(&NSString::from_str(&label));
                }
            }
            Self::select_picker(picker, selected);
        }
        views
            .resource_notice
            .setStringValue(&NSString::from_str(&model.resource_notice()));
    }

    fn apply_prerelease_picker_policy(model: &SettingsModel, views: &PreferencePickers) {
        if let Some(reason) = model.sharing_unavailable_reason() {
            for button in [&views.add_shared_folder, &views.remove_shared_folder] {
                button.setEnabled(false);
                button.setToolTip(Some(&NSString::from_str(reason)));
            }
            for picker in [&views.shared_folders, &views.shared_folder_access] {
                picker.setEnabled(false);
                picker.setToolTip(Some(&NSString::from_str(reason)));
            }
            views
                .add_shared_folder
                .setTitle(&NSString::from_str("Unavailable"));
        }
        let pickers = [
            ("resolution", &views.resolution),
            ("retina", &views.retina_scale),
            ("fullscreen", &views.fullscreen),
            ("resize", &views.resize_policy),
            ("refresh", &views.refresh_target),
            ("cpu_cores", &views.cpu_cores),
            ("memory_mib", &views.memory),
            ("graphics_memory", &views.graphics_memory),
            ("disk", &views.disk_size),
            ("network", &views.networking),
            ("developer_ssh", &views.developer_ssh),
            ("developer_console", &views.developer_console),
            ("audio", &views.audio),
            ("input", &views.input),
            ("clipboard", &views.clipboard),
            ("fex", &views.fex_cache_policy),
            ("game_logs", &views.game_logs),
        ];
        for (group, picker) in pickers.into_iter().chain(
            views
                .graphics_options
                .iter()
                .map(|option| (option.id.as_str(), &option.picker)),
        ) {
            Self::disable_unqualified_items(model, group, picker);
        }
        for (api, picker) in std::iter::once(&(
            limen_core::GraphicsApiFamily::D3d11,
            views.graphics_stack.clone(),
        ))
        .chain(views.api_stacks.iter())
        {
            picker.setAutoenablesItems(false);
            picker.setEnabled(!model.api_stack_choices(*api).is_empty());
            picker.setToolTip(Some(&NSString::from_str(
                if let Some(warning) = model
                    .preferences()
                    .graphics
                    .stack_for_api(*api)
                    .and_then(|id| limen_app::vm_service::api_route_warning(*api, id))
                {
                    warning
                } else if model.api_stack_choices(*api).is_empty() {
                    "Start Limen to check graphics support."
                } else {
                    "Choose how apps using this graphics API run."
                },
            )));
        }
    }

    fn disable_unqualified_items(model: &SettingsModel, group: &str, picker: &NSPopUpButton) {
        if let Some(menu) = picker.menu() {
            menu.setAutoenablesItems(false);
        }
        for index in 0..picker.numberOfItems() {
            if let Ok(choice) = usize::try_from(index)
                && let Some(reason) = model.choice_unavailable_reason(group, choice)
                && let Some(item) = picker.itemAtIndex(index)
            {
                let title = item.title().to_string();
                let base = title.split(" (Unavailable)").next().unwrap_or(&title);
                item.setTitle(&NSString::from_str(&format!("{base} (Unavailable)")));
                item.setToolTip(Some(&NSString::from_str(reason)));
                item.setEnabled(false);
            }
        }
    }

    fn prepare_library_window(&self, mtm: MainThreadMarker) -> &LibraryViews {
        let views = self.create_library_window(mtm);
        self.refresh_library_contents();
        views
    }

    #[allow(clippy::too_many_lines)] // Refresh the launch policy, then handle one guest question.
    fn poll_route_prompt(&self) {
        if self.ivars().route_prompt_open.get() || !self.ivars().controller.borrow().owns_process()
        {
            return;
        }
        let disk = self.ivars().disks.default_disk_path();
        let result = (|| -> Result<()> {
            let history = limen_app::telemetry_store::TelemetryStore::open(
                &self.ivars().application_support,
            )?
            .sessions_path();
            let revision = std::fs::metadata(history).and_then(|m| m.modified()).ok();
            let capability_revision = self.ivars().controller.borrow().library_revision();
            if self.ivars().route_history_revision.replace(revision) != revision
                || limen_app::title_recommendations::take_changed()
                || self
                    .ivars()
                    .route_capability_revision
                    .replace(capability_revision)
                    != capability_revision
            {
                self.publish_title_routes()?;
            }
            let Some(prompt) = limen_app::game_settings::pending(&disk)? else {
                return Ok(());
            };
            let api = limen_app::game_settings::api_family(&prompt.request.api)
                .context("Invalid prompt API")?;
            let model = self.library_model()?;
            let requested = model
                .stack_id_for_profile(api, &prompt.request.requested)
                .context("Unknown requested graphics choice")?;
            let proposed = model.stack_id_for_profile(api, &prompt.request.alternative);
            let rows = self.library_model()?.title_api_settings(
                &prompt.request.title_id,
                self.ivars().controller.borrow().capabilities(),
            )?;
            let library = match self.library_snapshot()? {
                LibrarySnapshot::Reported(report) => report
                    .titles
                    .into_iter()
                    .find(|t| t.title_id == prompt.request.title_id),
                LibrarySnapshot::NotReported => None,
            };
            let choices = rows
                .iter()
                .find(|(key, _, _)| *key == api)
                .map_or(&[][..], |(_, choices, _)| choices.as_slice());
            let alternative = if prompt.request.alternative.is_empty() {
                // A failed-route question: offer only a choice that keeps the
                // title's shared D3D DLL family on one lane.
                let observations = limen_app::game_settings::observations(&disk)?;
                let observed = observations
                    .iter()
                    .find(|t| t.title_id == prompt.request.title_id);
                let stack = |name: &str| {
                    library
                        .as_ref()
                        .and_then(|t| {
                            t.api_routes
                                .iter()
                                .find(|r| r.api.eq_ignore_ascii_case(name))
                        })
                        .and_then(|r| r.stack.as_deref())
                        .unwrap_or_default()
                };
                let current = [stack("d3d10"), stack("d3d11"), stack("d3d12")];
                let alternative = limen_app::game_settings::coherent_alternative(
                    choices,
                    &requested,
                    api,
                    observed.map_or(&[][..], |t| &t.process_apis),
                    current,
                );
                if alternative.is_none()
                    && choices
                        .iter()
                        .any(|(id, label)| id == &requested && label != "Saved Choice Unavailable")
                {
                    // Nothing coherent to switch to: keep the route, unasked.
                    prompt.answer(false)?;
                    return Ok(());
                }
                alternative
            } else {
                choices
                    .iter()
                    .find(|(id, label)| {
                        !id.is_empty()
                            && label != "Saved Choice Unavailable"
                            && Some(id) == proposed.as_ref()
                    })
                    .map(|(id, _)| id.as_str())
            };
            let Some(alternative) = alternative else {
                self.ivars().route_prompt_open.set(true);
                return self.handle_unavailable_route(&prompt);
            };
            let name = library.map_or_else(|| "This app".into(), |t| t.display_name);
            self.ivars().route_prompt_open.set(true);
            let (switch, remember) = self.ask_route_change(&name, &requested, alternative, api);
            let saved = if remember && !switch {
                self.library_model()?
                    .acknowledge_route(&prompt.request.title_id, api, &requested)
            } else if remember {
                self.library_model()?.set_title_api(
                    &prompt.request.title_id,
                    api,
                    if switch { alternative } else { &requested },
                    self.ivars().controller.borrow().capabilities(),
                )
            } else {
                Ok(())
            };
            // A failed preference save must never strand a paused launch.
            let profile = self
                .ivars()
                .model
                .borrow()
                .as_ref()
                .context("Settings unavailable")?
                .catalogue()
                .stacks
                .iter()
                .find(|s| s.id == alternative)
                .map(|s| s.graphics_profile.clone())
                .context("Graphics choice unavailable")?;
            prompt.answer_profile(switch, &profile)?;
            saved?;
            if remember {
                self.publish_title_routes()?;
            }
            Ok(())
        })();
        self.ivars().route_prompt_open.set(false);
        if let Err(error) = result {
            eprintln!("Launch graphics question: {error:#}");
        }
    }

    fn ask_route_change(
        &self,
        name: &str,
        requested: &str,
        alternative: &str,
        api: limen_core::GraphicsApiFamily,
    ) -> (bool, bool) {
        let (alert, remember) = self.route_change_alert(name, requested, alternative, api);
        let switch = self.run_launch_question(&alert) == 1000;
        (switch, remember.state() != 0)
    }

    /// A launch inside the guest waits for this answer, so show it where the
    /// player is looking: bring Limen forward and float the alert over every
    /// Space, including a full-screen game window. A question hidden behind
    /// another app used to stop the launch after two minutes (FINAL FANTASY
    /// XVI DEMO, 2026-11-12).
    fn run_launch_question(&self, alert: &objc2_app_kit::NSAlert) -> isize {
        use objc2_app_kit::{NSFloatingWindowLevel, NSWindowCollectionBehavior};
        NSApplication::sharedApplication(self.mtm()).activate();
        let window = alert.window();
        window.setLevel(NSFloatingWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        alert.runModal()
    }

    fn game_alert(
        &self,
        title: &str,
        body: &str,
        buttons: &[&str],
    ) -> Retained<objc2_app_kit::NSAlert> {
        use objc2::AnyThread;
        let alert = objc2_app_kit::NSAlert::new(self.mtm());
        let catalogue = self.ivars().resources.graphics_catalogue();
        if let Some(dir) = catalogue.parent().and_then(Path::parent)
            && let Some(icon) = NSImage::initWithContentsOfFile(
                NSImage::alloc(),
                &NSString::from_str(&dir.join("Limen.icns").to_string_lossy()),
            )
        {
            // SAFETY: the bundle image and alert remain on this main thread.
            unsafe { alert.setIcon(Some(&icon)) };
        }
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(body));
        for title in buttons {
            let button = alert.addButtonWithTitle(&NSString::from_str(title));
            button.setBezelStyle(objc2_app_kit::NSBezelStyle::Push);
            button.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        }
        alert
    }

    fn unavailable_route_alert(&self, name: &str) -> Retained<objc2_app_kit::NSAlert> {
        self.game_alert(
            &format!("{name} Needs Another Setting"),
            "This app can’t use the selected graphics settings. Change them, then try again.",
            &["Open Settings…", "Keep Settings"],
        )
    }

    fn handle_unavailable_route(
        &self,
        prompt: &limen_app::game_settings::PendingPrompt,
    ) -> Result<()> {
        let name = match self.library_snapshot()? {
            LibrarySnapshot::Reported(report) => report
                .titles
                .into_iter()
                .find(|t| t.title_id == prompt.request.title_id)
                .map(|t| t.display_name),
            LibrarySnapshot::NotReported => None,
        }
        .unwrap_or_else(|| "This app".into());
        let open = self.run_launch_question(&self.unavailable_route_alert(&name)) == 1000;
        prompt.answer(false)?;
        if open {
            self.open_title_settings_from_history(&prompt.request.title_id);
        }
        Ok(())
    }

    fn route_change_alert(
        &self,
        name: &str,
        requested: &str,
        alternative: &str,
        api: limen_core::GraphicsApiFamily,
    ) -> (Retained<objc2_app_kit::NSAlert>, Retained<NSButton>) {
        fn label(id: &str) -> &str {
            if id.starts_with("dxvk") {
                "DXVK"
            } else if id.starts_with("dxmt") {
                "DXMT"
            } else if id.starts_with("wined3d") {
                "WineD3D"
            } else if id.starts_with("vkd3d-proton") {
                "VKD3D-Proton"
            } else if id.starts_with("vkd3d") || id.starts_with("wine-vkd3d") {
                "Wine vkd3d"
            } else if id.starts_with("opengl") || id.starts_with("virgl") {
                "OpenGL"
            } else if id.starts_with("venus") {
                "Vulkan"
            } else {
                "Software Graphics"
            }
        }
        let describe = |id: &str, other: &str| {
            let base = label(id);
            let detail = if id.contains("kosmickrisp") {
                "KosmicKrisp"
            } else if id.contains("moltenvk") {
                "MoltenVK"
            } else if id.contains("cgl") {
                "Apple OpenGL"
            } else {
                "Software"
            };
            if base == label(other) {
                format!("{base} / {detail}")
            } else {
                base.into()
            }
        };
        let selected = describe(requested, alternative);
        let alternative = describe(alternative, requested);
        let requested = selected;
        let alert = self.game_alert(
            &format!("{name} May Not Run with {requested}"),
            &format!(
                "Use {alternative} for this app instead? Applies to {}.",
                limen_app::settings_model::api_display_name(api)
            ),
            &[&format!("Use {alternative}"), &format!("Keep {requested}")],
        );
        let remember = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &NSString::from_str("Remember for this app"),
                None,
                None,
                self.mtm(),
            )
        };
        alert.setAccessoryView(Some(&remember));
        (alert, remember)
    }

    fn title_settings_result(&self, result: Result<()>) {
        if let Err(error) = result {
            eprintln!("Per-app settings: {error:#}");
            if let Some(views) = self.ivars().title_settings_views.get() {
                views.hint.setStringValue(&NSString::from_str(
                    "Couldn’t save this setting. Choose another option, or Reset to Defaults.",
                ));
            }
        }
    }

    fn create_dependency_window(&self, mtm: MainThreadMarker) -> &DependencyViews {
        self.ivars().dependency_views.get_or_init(|| {
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(560.0, 340.0)),
                    NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                    NSBackingStoreType::Buffered, false)
            };
            unsafe { window.setReleasedWhenClosed(false) };
            window.setTitle(&NSString::from_str("Windows Components"));
            window.center();
            let content = window.contentView().expect("component window needs content");
            let text = |value: &str, frame: NSRect, size: f64, secondary: bool| {
                let label = NSTextField::wrappingLabelWithString(&NSString::from_str(value), mtm);
                label.setFrame(frame);
                label.setFont(Some(&NSFont::systemFontOfSize(size)));
                if secondary {
                    label.setTextColor(Some(&objc2_app_kit::NSColor::secondaryLabelColor()));
                }
                content.addSubview(&label);
                label
            };
            let button = |title: &str, frame: NSRect, action: objc2::runtime::Sel| {
                // SAFETY: AppDelegate implements each single-sender action and
                // outlives this window.
                let button = unsafe {
                    NSButton::buttonWithTitle_target_action(&NSString::from_str(title), Some(self), Some(action), mtm)
                };
                button.setFrame(frame);
                content.addSubview(&button);
                button
            };
            // The app's name, what it has, its last change and when changes apply.
            let summary = text("", NSRect::new(NSPoint::new(20.0, 210.0), NSSize::new(520.0, 110.0)), 13.0, false);
            text("Add a component", NSRect::new(NSPoint::new(20.0, 166.0), NSSize::new(130.0, 20.0)), 13.0, false);
            let picker = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::new(NSPoint::new(150.0, 160.0), NSSize::new(220.0, 28.0)),
                false,
            );
            // SAFETY: AppDelegate implements selectDependency: and outlives the picker.
            unsafe {
                picker.setTarget(Some(self));
                picker.setAction(Some(sel!(selectDependency:)));
            }
            content.addSubview(&picker);
            picker.setAutoenablesItems(false);
            for (index, component) in limen_app::dependency_model::COMPONENTS.iter().enumerate() {
                let label = limen_app::dependency_model::component_label(component);
                picker.addItemWithTitle(&NSString::from_str(&label));
                if let Some(reason) = limen_app::dependency_model::component_blocker(component) {
                    let item = picker.itemAtIndex(isize::try_from(index).expect("component index fits"))
                        .expect("component item was just added");
                    item.setTitle(&NSString::from_str(&format!("{label} (Unavailable)")));
                    item.setEnabled(false);
                    item.setToolTip(Some(&NSString::from_str(reason)));
                }
            }
            let install = button("Install at Next Launch", NSRect::new(NSPoint::new(376.0, 160.0), NSSize::new(166.0, 28.0)), sel!(installComponent:));
            install.setKeyEquivalent(&NSString::from_str("\r"));
            text(
                "Components can’t be removed one at a time. Reset Windows Setup… gives the app a fresh setup and keeps a backup of the old one, including saves.",
                NSRect::new(NSPoint::new(20.0, 104.0), NSSize::new(520.0, 34.0)),
                11.0,
                true,
            );
            let message = text("", NSRect::new(NSPoint::new(20.0, 60.0), NSSize::new(520.0, 34.0)), 12.0, true);
            button("Reset Windows Setup…", NSRect::new(NSPoint::new(14.0, 14.0), NSSize::new(190.0, 28.0)), sel!(resetGamePrefix:));
            button("Cancel Scheduled Change", NSRect::new(NSPoint::new(246.0, 14.0), NSSize::new(190.0, 28.0)), sel!(cancelDependencies:))
                .setToolTip(Some(&NSString::from_str("Cancel an install or reset that hasn’t started yet.")));
            button("Refresh", NSRect::new(NSPoint::new(440.0, 14.0), NSSize::new(106.0, 28.0)), sel!(refreshDependencies:));
            DependencyViews { window, summary, picker, message }
        })
    }

    fn dependency_title(&self) -> Result<String> {
        let snapshot = self.library_snapshot()?;
        let LibrarySnapshot::Reported(report) = snapshot else {
            anyhow::bail!("refresh the library first");
        };
        self.selected_library_title_id(&report)
    }

    fn refresh_dependencies(&self) {
        let Some(views) = self.ivars().dependency_views.get() else {
            return;
        };
        let result = (|| -> Result<String> {
            let title = self.dependency_title()?;
            let model = limen_app::dependency_model::DependencyModel::for_disk(
                &self.ivars().disks.default_disk_path(),
            );
            let Some(report) = model.report(&title)? else {
                return Ok(format!(
                    "{title}: play this app once to see its components."
                ));
            };
            let mut names: Vec<String> = Vec::new();
            for verb in &report.installed {
                let name = limen_app::dependency_model::component_label(verb);
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            let list = if names.is_empty() {
                "None yet".to_owned()
            } else {
                names.into_iter().take(20).collect::<Vec<_>>().join(", ")
            };
            Ok(format!(
                "{title}\nInstalled: {list}\nLast change: {}\nChanges apply the next time the app starts.",
                limen_app::dependency_model::last_result_label(&report.last_result)
            ))
        })();
        views.summary.setStringValue(&NSString::from_str(
            &result.unwrap_or_else(|error| format!("Couldn’t read components: {error:#}")),
        ));
    }

    fn queue_dependency(&self, reset: bool) {
        let Some(views) = self.ivars().dependency_views.get() else {
            return;
        };
        let result = (|| -> Result<()> {
            let title = self.dependency_title()?;
            let component = if reset {
                None
            } else {
                let index = usize::try_from(views.picker.indexOfSelectedItem())
                    .context("Choose a component.")?;
                Some(
                    *limen_app::dependency_model::COMPONENTS
                        .get(index)
                        .context("Choose a component.")?,
                )
            };
            let model = limen_app::dependency_model::DependencyModel::for_disk(
                &self.ivars().disks.default_disk_path(),
            );
            let observed = model.report(&title)?.context("Play this app once first.")?;
            let alert = objc2_app_kit::NSAlert::new(self.mtm());
            alert.setMessageText(&NSString::from_str(&component.map_or_else(
                || "Reset this app’s Windows setup?".to_owned(),
                |verb| {
                    format!(
                        "Install {}?",
                        limen_app::dependency_model::component_label(verb)
                    )
                },
            )));
            alert.setInformativeText(&NSString::from_str(&component.map_or_else(
                || format!("{title} will start with a fresh Windows setup. Limen keeps a backup of the old one, including saves."),
                |verb| {
                    format!(
                        "{} will be installed the next time {title} starts.",
                        limen_app::dependency_model::component_label(verb)
                    )
                },
            )));
            alert.addButtonWithTitle(&NSString::from_str(if reset { "Reset" } else { "Install" }));
            alert.addButtonWithTitle(&NSString::from_str("Cancel"));
            if alert.runModal() != 1000 {
                return Ok(());
            }
            model.queue(&title, component, &observed.prefix_id)?;
            views.message.setStringValue(&NSString::from_str(
                "Scheduled for the next time the app starts.",
            ));
            Ok(())
        })();
        if let Err(error) = result {
            views.message.setStringValue(&NSString::from_str(&format!(
                "Couldn’t schedule that: {error:#}"
            )));
        }
    }

    fn add_label(
        content: &NSView,
        mtm: MainThreadMarker,
        text: &str,
        y: f64,
    ) -> Retained<NSTextField> {
        let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
        label.setFrame(NSRect::new(NSPoint::new(28.0, y), NSSize::new(620.0, 24.0)));
        content.addSubview(&label);
        label
    }

    fn add_multiline_label(
        content: &NSView,
        mtm: MainThreadMarker,
        text: &str,
        y: f64,
        height: f64,
    ) -> Retained<NSTextField> {
        let label = Self::add_label(content, mtm, text, y);
        label.setFrame(NSRect::new(
            NSPoint::new(28.0, y),
            NSSize::new(664.0, height),
        ));
        label.setUsesSingleLineMode(false);
        label.setMaximumNumberOfLines(0);
        label
    }

    fn add_empty_picker(
        &self,
        content: &NSView,
        mtm: MainThreadMarker,
        label: &str,
        y: f64,
        action: objc2::runtime::Sel,
    ) -> Retained<NSPopUpButton> {
        Self::add_label(content, mtm, label, y + 2.0);
        let picker = NSPopUpButton::initWithFrame_pullsDown(
            NSPopUpButton::alloc(mtm),
            NSRect::new(NSPoint::new(280.0, y), NSSize::new(412.0, 28.0)),
            false,
        );
        picker.setBezelStyle(objc2_app_kit::NSBezelStyle::Push);
        picker.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        // SAFETY: AppDelegate implements the selector with the standard
        // single-sender action signature and remains retained by NSApplication.
        unsafe {
            picker.setTarget(Some(self));
            picker.setAction(Some(action));
        }
        picker.setEnabled(false);
        content.addSubview(&picker);
        picker
    }

    fn make_button_at(
        target: &Self,
        content: &NSView,
        mtm: MainThreadMarker,
        title: &str,
        x: f64,
        y: f64,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(target),
                Some(action),
                mtm,
            )
        };
        button.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(220.0, 28.0)));
        button.setBezelStyle(objc2_app_kit::NSBezelStyle::Push);
        button.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        content.addSubview(&button);
        button
    }

    fn change(&self, change: impl FnOnce(&mut SettingsModel) -> Result<()>) {
        let result = self
            .ivars()
            .model
            .borrow_mut()
            .as_mut()
            .context("settings model was released")
            .and_then(|model| {
                let previous = model.preferences().clone();
                model.change_and_save(change)?;
                if let Ok(store) = limen_app::telemetry_store::TelemetryStore::open(
                    &self.ivars().application_support,
                ) {
                    if previous.graphics != model.preferences().graphics {
                        let _ = store.note_settings_change(None, "graphics");
                    }
                    if previous.display != model.preferences().display {
                        let _ = store.note_settings_change(None, "display");
                    }
                }
                let restart = model
                    .restart_required_changes(&previous)
                    .unwrap_or_default();
                Ok((model.desktop_switch_summary(&previous), restart))
            });
        match result {
            Ok((desktop_summary, restart)) => {
                let resource_error = self
                    .ivars()
                    .model
                    .borrow()
                    .as_ref()
                    .and_then(|model| model.validate_vm_resources().err());
                if let Some(error) = resource_error {
                    let message = format!("Not saved yet: {error}");
                    self.refresh(&message);
                    if let Some(views) = self.ivars().settings_views.get() {
                        views.message.setStringValue(&NSString::from_str(&message));
                    }
                    return;
                }
                let live_message = self.apply_live_refresh();
                let routes_message = self
                    .publish_graphics_routes()
                    .or(self.publish_renderer_settings());
                // A changed option the running VM can't pick up wins over any
                // "applies now" message, so the player knows to restart.
                let restart_message = (!restart.is_empty()
                    && self.ivars().controller.borrow().owns_process())
                .then(|| format!("Saved. Restart Limen to apply {}.", restart.join(", ")));
                let live_message = restart_message.or(live_message);
                let combined_message = desktop_summary.map(|summary| {
                    format!(
                        "{} {summary}",
                        live_message
                            .as_deref()
                            .or(routes_message)
                            .unwrap_or("Saved. Applies the next time Limen starts.")
                    )
                });
                let message = combined_message
                    .as_deref()
                    .or(live_message.as_deref())
                    .or(routes_message);
                self.refresh(message.unwrap_or("Saved. Applies the next time Limen starts."));
                if let Some(views) = self.ivars().settings_views.get() {
                    views.message.setStringValue(&NSString::from_str(
                        message.unwrap_or("Saved. Applies the next time Limen starts."),
                    ));
                }
            }
            Err(error) => {
                let message = format!("Couldn’t save: {error:#}");
                self.refresh(&message);
                if let Some(views) = self.ivars().settings_views.get() {
                    views.message.setStringValue(&NSString::from_str(&message));
                }
            }
        }
    }

    fn apply_live_refresh(&self) -> Option<String> {
        let home = self.ivars().home_views.get()?;
        if !self.ivars().controller.borrow().owns_process() {
            return None;
        }
        let hz = self
            .ivars()
            .model
            .borrow()
            .as_ref()?
            .preferences()
            .display
            .refresh_hz;
        let message = match home.presentation.request_refresh_rate(hz) {
            Ok(false) => return None,
            Ok(true) => {
                self.start_presentation_timer(hz);
                format!("Switching to {hz} Hz…")
            }
            Err(error) => {
                format!("Saved. The refresh rate changes the next time Limen starts ({error:#}).")
            }
        };
        self.ivars()
            .controller
            .borrow()
            .record_session_diagnostic(&message);
        Some(message)
    }

    fn change_selected(
        &self,
        picker: impl FnOnce(&SettingsViews) -> &NSPopUpButton,
        change: impl FnOnce(&mut SettingsModel, usize) -> Result<()>,
    ) {
        let result = self
            .ivars()
            .settings_views
            .get()
            .context("preferences view was released")
            .and_then(|views| {
                usize::try_from(picker(views).indexOfSelectedItem())
                    .context("no value was selected")
            });
        match result {
            Ok(index) => self.change(|model| change(model, index)),
            Err(error) => self.refresh(&format!("Couldn’t change the setting: {error:#}")),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn refresh(&self, message: &str) {
        let mut adjustment = None;
        if let Some(model) = self.ivars().model.borrow_mut().as_mut() {
            model.set_capabilities(self.ivars().controller.borrow().capabilities());
            match model.repair_unsupported_api_choices() {
                Ok(notice) => adjustment = notice,
                Err(error) => eprintln!("could not reset unsupported graphics choices: {error:#}"),
            }
        }
        if adjustment.is_some() {
            let _ = self.publish_graphics_routes();
        }
        self.refresh_home(adjustment.as_deref().unwrap_or(message));
        self.refresh_recovery();
        self.refresh_settings_contents(false);
        if let Some(notice) = adjustment
            && let Some(views) = self.ivars().settings_views.get()
        {
            views.message.setStringValue(&NSString::from_str(&notice));
        }
    }

    #[allow(clippy::too_many_lines)]
    fn refresh_settings_contents(&self, include_hidden: bool) {
        let Some(views) = self.ivars().settings_views.get() else {
            return;
        };
        views
            .preferences
            .storage_summary
            .setStringValue(&NSString::from_str(
                &limen_app::machine_storage::storage_summary(&self.ivars().disks)
                    .unwrap_or_else(|error| format!("Couldn’t check storage: {error:#}")),
            ));
        let has_backup = limen_app::machine_storage::has_update_backup(&self.ivars().disks);
        views.preferences.delete_backup.setEnabled(has_backup);
        views
            .preferences
            .delete_backup
            .setToolTip(Some(&NSString::from_str(if has_backup {
                "Delete the copy kept from the last update."
            } else {
                "There’s no update backup to delete."
            })));
        if !include_hidden && !views.window.isVisible() {
            return;
        }
        let result = self
            .ivars()
            .model
            .borrow()
            .as_ref()
            .context("settings model was released")
            .map(|_| ());
        match result {
            Ok(()) => {
                self.refresh_library();
                if let Some(model) = self.ivars().model.borrow().as_ref()
                    && let index =
                        model.selected_api_stack_index(limen_core::GraphicsApiFamily::D3d11)
                {
                    Self::select_api_picker(&views.preferences.graphics_stack, index);
                    views.preferences.desktop.removeAllItems();
                    for label in model.desktop_choice_labels() {
                        views
                            .preferences
                            .desktop
                            .addItemWithTitle(&NSString::from_str(label));
                    }
                    views
                        .preferences
                        .desktop
                        .setEnabled(!model.desktop_choices().is_empty());
                    views
                        .preferences
                        .desktop
                        .setToolTip(Some(&NSString::from_str("Choose how the desktop runs.")));
                    if let Some(index) = model.selected_desktop_choice_index() {
                        Self::select_picker(&views.preferences.desktop, index);
                    }
                    for (api, picker) in std::iter::once(&(
                        limen_core::GraphicsApiFamily::D3d11,
                        views.preferences.graphics_stack.clone(),
                    ))
                    .chain(views.preferences.api_stacks.iter())
                    {
                        picker.removeAllItems();
                        for label in model.api_stack_labels(*api) {
                            picker.addItemWithTitle(&NSString::from_str(&label));
                        }
                        set_settings_route_tooltips(picker, model, *api);
                        picker.setEnabled(!model.api_stack_choices(*api).is_empty());
                        Self::select_api_picker(picker, model.selected_api_stack_index(*api));
                    }
                    Self::select_picker(
                        &views.preferences.resolution,
                        model.selected_resolution_index(),
                    );
                    Self::select_picker(
                        &views.preferences.retina_scale,
                        model.selected_retina_scale_index(),
                    );
                    Self::select_picker(
                        &views.preferences.fullscreen,
                        model.selected_fullscreen_index(),
                    );
                    Self::select_picker(
                        &views.preferences.resize_policy,
                        model.selected_resize_policy_index(),
                    );
                    Self::select_picker(
                        &views.preferences.refresh_target,
                        model.selected_refresh_target_index(),
                    );
                    Self::refresh_resource_pickers(model, &views.preferences);
                    Self::select_picker(
                        &views.preferences.disk_size,
                        model.selected_disk_size_index(),
                    );
                    Self::select_picker(
                        &views.preferences.networking,
                        model.selected_networking_index(),
                    );
                    Self::select_picker(&views.preferences.audio, model.selected_audio_index());
                    Self::select_picker(&views.preferences.input, model.selected_input_index());
                    Self::select_picker(
                        &views.preferences.clipboard,
                        model.selected_clipboard_index(),
                    );
                    Self::select_picker(
                        &views.preferences.fex_cache_policy,
                        model.selected_fex_cache_policy_index(),
                    );
                    Self::select_picker(
                        &views.preferences.game_logs,
                        model.selected_game_logs_index(),
                    );
                    Self::select_picker(
                        &views.preferences.developer_ssh,
                        model.selected_developer_ssh_index(),
                    );
                    Self::select_picker(
                        &views.preferences.developer_console,
                        model.selected_developer_console_index(),
                    );
                    if let Ok(options) = model.graphics_option_settings() {
                        for (picker, option) in
                            views.preferences.graphics_options.iter().zip(options)
                        {
                            picker.picker.setEnabled(option.supported);
                            let hint = if option.supported {
                                graphics_option_hint(&option)
                            } else {
                                "Not available with the selected graphics mode.".to_owned()
                            };
                            picker.hint.setStringValue(&NSString::from_str(&hint));
                            picker.picker.setToolTip(Some(&NSString::from_str(&hint)));
                            Self::select_picker(&picker.picker, option.selected_index);
                        }
                    }
                    Self::apply_prerelease_picker_policy(model, &views.preferences);
                }
                self.refresh_shared_folders();
                for row in &views.switches {
                    row.sync();
                }
                // Lifecycle polling must not replace the Settings save notice.
                // The preferences action owns this footer; live status stays in Home.
            }
            Err(error) => views.message.setStringValue(&NSString::from_str(&format!(
                "Couldn’t load settings: {error:#}"
            ))),
        }
    }

    /// Lifecycle polling is frequent. Keep it away from preference pickers and
    /// graphics-option recomputation; those are refreshed by explicit Settings
    /// actions. This path updates only live summaries and visible Library state.
    fn refresh_runtime(&self, message: &str) {
        self.refresh_home(message);
        self.refresh_recovery();
        if self.ivars().library_views.get().is_some_and(|views| {
            views.window.isVisible()
                && views.last_guest_revision.get()
                    != self.ivars().controller.borrow().library_revision()
        }) {
            self.refresh_library();
        }
    }

    /// Disk quarantine takes priority over a coincident Settings failure.
    fn point_recovery_at_failure(button: &NSButton, settings_failure: bool) {
        button.setTitle(&NSString::from_str(if settings_failure {
            "Open Settings"
        } else {
            "Check Disk"
        }));
        // SAFETY: the retained main-thread delegate implements both actions.
        unsafe {
            button.setAction(Some(if settings_failure {
                sel!(showSettings:)
            } else {
                sel!(showDiskRecovery:)
            }));
        }
    }

    #[allow(clippy::too_many_lines)] // Keep the notice, its actions and toolbar state in one repaint.
    fn refresh_home(&self, message: &str) {
        let Some(views) = self.ivars().home_views.get() else {
            return;
        };
        let result = self
            .ivars()
            .model
            .borrow()
            .as_ref()
            .context("settings model was released")
            .map(|model| model.preferences().display.clone());
        match result {
            Ok(display_preferences) => {
                views.presentation.update_display(&display_preferences);
                let subtitle = if matches!(message, "Desktop ready." | "App running.")
                    || message.starts_with("Limen stopped unexpectedly:")
                    || message.starts_with("The display stopped:")
                {
                    ""
                } else {
                    message
                };
                views.window.setSubtitle(&NSString::from_str(subtitle));
                let owns_process = self.ivars().controller.borrow().owns_process();
                let preparing = self.ivars().boot_preparation.borrow().is_some();
                let failed = !owns_process
                    && !preparing
                    && matches!(
                        self.ivars().controller.borrow().lifecycle(),
                        limen_core::VmLifecycleState::Failed { .. }
                    );
                let failure_notice = if failed {
                    let controller = self.ivars().controller.borrow();
                    controller.failure_notice()
                } else {
                    String::new()
                };
                let status = {
                    let controller = self.ivars().controller.borrow();
                    self.ivars().home_state.borrow().status(
                        &controller.default_disk_state(&self.ivars().disks),
                        controller.lifecycle(),
                        owns_process,
                        preparing,
                        self.ivars().recovery.borrow().is_active(),
                        controller.force_stop_available(),
                        &failure_notice,
                    )
                };
                let compile_notice = self.running_shader_notice(owns_process);
                let disk_notice = owns_process
                    .then(|| self.ivars().controller.borrow().disk_space_notice())
                    .flatten();
                let disk_paused = self.ivars().controller.borrow().disk_io_paused();
                let stopped_text = if disk_paused {
                    disk_notice.as_deref()
                } else if status.force_stop {
                    status.notice.as_deref()
                } else if owns_process && views.display_failed.get() {
                    Some("The display stopped.\nLimen is shutting down safely.")
                } else {
                    // Low-space warnings stay in the window subtitle, leaving
                    // gameplay visible. Actual storage stalls need the card.
                    compile_notice.as_deref().or(status.notice.as_deref())
                };
                if let Some(text) = stopped_text {
                    views.stopped_notice.setFont(Some(&NSFont::systemFontOfSize(
                        if failed || status.check_disk || status.force_stop {
                            13.0
                        } else {
                            20.0
                        },
                    )));
                    views
                        .stopped_notice
                        .setStringValue(&NSString::from_str(text));
                }
                views.stopped_notice.setHidden(stopped_text.is_none());
                views
                    .recovery_button
                    .setHidden(!status.check_disk && !status.open_settings);
                views.recover_button.setHidden(!status.check_disk);
                views.recover_button.setEnabled(status.recover);
                views.force_stop_button.setHidden(!status.force_stop);
                views.resume_disk_button.setHidden(!disk_paused);
                views.hide_notice_button.setHidden(
                    compile_notice.is_none()
                        || stopped_text.is_none_or(|text| Some(text) != compile_notice.as_deref()),
                );
                self.layout_home();
                Self::point_recovery_at_failure(&views.recovery_button, status.open_settings);
                Self::set_home_toolbar_item_enabled(
                    &views.toolbar,
                    HOME_TOOLBAR_START,
                    status.can_start,
                );
                Self::set_home_toolbar_item_enabled(
                    &views.toolbar,
                    HOME_TOOLBAR_POWER,
                    owns_process,
                );
                for guest_item in [
                    HOME_TOOLBAR_DESKTOP,
                    HOME_TOOLBAR_WINDOWS,
                    HOME_TOOLBAR_CLOSE_WINDOW,
                    HOME_TOOLBAR_GUEST_CONTROLS,
                ] {
                    Self::set_home_toolbar_item_enabled(&views.toolbar, guest_item, owns_process);
                }
                for item in &views.toolbar.items() {
                    if item.itemIdentifier().to_string() == HOME_TOOLBAR_CLOSE_WINDOW {
                        let force = self
                            .ivars()
                            .controller
                            .borrow()
                            .window_terminate_available()
                            .is_some();
                        item.setLabel(&NSString::from_str(if force {
                            "Force Quit…"
                        } else {
                            "Close Window"
                        }));
                    }
                }
            }
            Err(error) => views.window.setSubtitle(&NSString::from_str(&format!(
                "Couldn’t load settings: {error:#}"
            ))),
        }
    }

    fn running_shader_notice(&self, owns_process: bool) -> Option<String> {
        if owns_process
            && let Some(notice) = self.ivars().controller.borrow().desktop_restart_notice()
        {
            return Some(notice.to_owned());
        }
        (owns_process && graphics_preparation_notices())
            .then(|| {
                self.ivars()
                    .controller
                    .borrow()
                    .shader_activity_card_notice()
            })
            .flatten()
    }

    fn refresh_recovery(&self) {
        let Some(views) = self.ivars().recovery_views.get() else {
            return;
        };
        let (disk_state, owns_process) = {
            let controller = self.ivars().controller.borrow();
            (
                controller.default_disk_state(&self.ivars().disks),
                controller.owns_process(),
            )
        };
        let recovery_state = self.ivars().recovery.borrow().state().clone();
        let presentation = recovery_ui_state(&disk_state, owns_process, &recovery_state);
        views
            .summary
            .setStringValue(&NSString::from_str(&presentation.summary));
        views.inspect.setEnabled(presentation.actions_enabled);
        views.preserve.setEnabled(presentation.actions_enabled);
        views.recover.setEnabled(presentation.actions_enabled);
    }

    fn select_api_picker(picker: &NSPopUpButton, model_index: usize) {
        let index = model_index
            .checked_sub(1)
            .and_then(|i| isize::try_from(i).ok())
            .unwrap_or(-1);
        if picker.indexOfSelectedItem() != index {
            picker.selectItemAtIndex(index);
        }
    }

    fn select_picker(picker: &NSPopUpButton, index: usize) {
        if let Ok(index) = isize::try_from(index)
            && picker.indexOfSelectedItem() != index
        {
            // Do not reselect an unchanged value on every lifecycle tick;
            // that can dismiss a native popup the player is currently opening.
            picker.selectItemAtIndex(index);
        }
    }

    fn refresh_library(&self) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        if !views.window.isVisible() {
            return;
        }
        self.refresh_library_contents();
    }

    fn queue_library_game(&self, diagnostics: bool) -> Result<String> {
        self.ensure_recovery_inactive()?;
        anyhow::ensure!(
            self.ivars().pending_library_launch.borrow().is_none(),
            "An app is already starting. Check Steam."
        );
        anyhow::ensure!(
            !self.ivars().termination_pending.get(),
            "Limen is shutting down."
        );
        let LibrarySnapshot::Reported(report) = self.library_snapshot()? else {
            anyhow::bail!("Steam hasn’t reported its library yet. Open Steam, then try again.");
        };
        let title_id = self.selected_library_title_id(&report)?;
        let title = report
            .titles
            .iter()
            .find(|title| title.title_id == title_id)
            .context("That app is no longer installed.")?;
        self.check_title_launch_settings(title)?;
        anyhow::ensure!(
            title.graphics.is_ok(),
            "This app’s settings couldn’t be read. Open App Settings… and choose Reset to Defaults."
        );
        if !title_id.starts_with("steam-") {
            // Other apps start directly; the guest reports the result.
            anyhow::ensure!(
                self.ivars()
                    .controller
                    .borrow()
                    .guest_app_inventory()
                    .is_some_and(|report| report.app_launch_supported),
                "Start Limen to play this app."
            );
            let name = title.display_name.clone();
            anyhow::ensure!(
                self.publish_selected_title_routes(&title_id)?
                    != limen_app::vm_service::LiveRoutes::NeedsRestart,
                "Restart Limen to apply your saved settings, then choose Play again."
            );
            self.ivars()
                .controller
                .borrow_mut()
                .request_app_launch(&title_id)?;
            return Ok(format!("Starting {name}…"));
        }
        let mut intent = LibraryLaunchIntent::new(title_id, title.display_name.clone())?;
        intent.diagnostics = diagnostics;
        let message = format!("Getting ready to start {}…", intent.display_name);
        *self.ivars().pending_library_launch.borrow_mut() = Some(intent);
        if !self.ivars().controller.borrow().owns_process()
            && let Err(error) = self.request_default_vm_start()
        {
            self.ivars().pending_library_launch.borrow_mut().take();
            return Err(error);
        }
        Ok(message)
    }

    #[allow(clippy::too_many_lines)] // One launch decision, preference save and expiring answer transaction.
    fn check_title_launch_settings(
        &self,
        title: &limen_app::library_model::LibraryTitle,
    ) -> Result<()> {
        let model = self.library_model()?;
        let rows = model.title_api_settings(
            &title.title_id,
            self.ivars().controller.borrow().capabilities(),
        )?;
        let sessions =
            limen_app::telemetry_store::TelemetryStore::open(&self.ivars().application_support)?
                .sessions()?;
        let observations =
            limen_app::game_settings::observations(&self.ivars().disks.default_disk_path())?;
        let store = limen_core::PreferencesStore::new(self.ivars().application_support.clone())?;
        let saved = store.load_title(&title.title_id)?;
        let observed = observations.iter().find(|t| t.title_id == title.title_id);
        let stack = |api| {
            title
                .api_routes
                .iter()
                .find(|r| r.api.eq_ignore_ascii_case(api))
                .and_then(|r| r.stack.as_deref())
                .unwrap_or_default()
        };
        for (api, choices, _) in rows {
            let Some(route) = title
                .api_routes
                .iter()
                .find(|r| r.api.eq_ignore_ascii_case(&format!("{api:?}")))
            else {
                continue;
            };
            let Some(current) = route
                .stack
                .as_ref()
                .or_else(|| saved.as_ref().and_then(|t| t.graphics.api_stacks.get(&api)))
            else {
                continue;
            };
            let store =
                limen_core::PreferencesStore::new(self.ivars().application_support.clone())?;
            if store
                .load_title(&title.title_id)?
                .is_some_and(|t| t.graphics.acknowledged_routes.get(&api) == Some(current))
            {
                continue;
            }
            let coherent = observed.and_then(|t| {
                limen_app::game_settings::conflicting_shared_stack(
                    &t.process_apis,
                    api,
                    current,
                    stack("d3d10"),
                    stack("d3d11"),
                    stack("d3d12"),
                )
            });
            let failed =
                limen_app::game_settings::failed_on_route(&sessions, &title.title_id, current, api);
            let unavailable = !choices
                .iter()
                .any(|(id, label)| id == current && label != "Saved Choice Unavailable");
            if coherent.is_none() && !failed && !unavailable {
                continue;
            }
            let alternative = if let Some(required) = coherent.as_ref() {
                choices
                    .iter()
                    .find(|(id, label)| id == required && label != "Saved Choice Unavailable")
                    .map(|(id, _)| id.as_str())
            } else {
                limen_app::game_settings::coherent_alternative(
                    &choices,
                    current,
                    api,
                    observed.map_or(&[][..], |t| &t.process_apis),
                    [stack("d3d10"), stack("d3d11"), stack("d3d12")],
                )
            };
            // A failure with no coherent replacement is not worth a question.
            if alternative.is_none() && coherent.is_none() && !unavailable {
                continue;
            }
            let Some(alternative) = alternative else {
                if self.unavailable_route_alert(&title.display_name).runModal() == 1000 {
                    self.open_title_settings_from_history(&title.title_id);
                }
                anyhow::bail!("Change this app’s graphics settings, then try again.");
            };
            let (switch, remember) =
                self.ask_route_change(&title.display_name, current, alternative, api);
            if remember && switch {
                model.set_title_api(
                    &title.title_id,
                    api,
                    if switch { alternative } else { current },
                    self.ivars().controller.borrow().capabilities(),
                )?;
                self.publish_title_routes()?;
            }
            if remember && !switch {
                model.acknowledge_route(&title.title_id, api, current)?;
                self.publish_title_routes()?;
            }
            if !remember || !switch {
                let profile = self
                    .ivars()
                    .model
                    .borrow()
                    .as_ref()
                    .context("Settings unavailable")?
                    .catalogue()
                    .stacks
                    .iter()
                    .find(|s| {
                        s.id == if switch {
                            alternative
                        } else {
                            current.as_str()
                        }
                    })
                    .map(|s| s.graphics_profile.clone())
                    .context("Graphics setting unavailable")?;
                limen_app::game_settings::queue_once(
                    &self.ivars().disks.default_disk_path(),
                    &title.title_id,
                    api,
                    &profile,
                )?;
            }
            // A one-launch record represents one user decision. Subsequent
            // process conflicts use the paused launch channel.
            break;
        }
        Ok(())
    }

    fn poll_library_launch(&self) {
        let result = (|| -> Result<Option<(String, bool)>> {
            let mut pending = self.ivars().pending_library_launch.borrow_mut();
            let Some(intent) = pending.as_mut() else {
                return Ok(None);
            };
            let step = {
                let controller = self.ivars().controller.borrow();
                intent.advance(
                    std::time::Instant::now(),
                    self.ivars().boot_preparation.borrow().is_some(),
                    controller.owns_process(),
                    controller.steam_library(),
                    controller.guest_windows(),
                )?
            };
            match step {
                LibraryLaunchStep::Wait => Ok(None),
                LibraryLaunchStep::Finished(message) => Ok(Some((message, true))),
                LibraryLaunchStep::SendSteam(app_id) => {
                    let delivery = self.publish_selected_title_routes(&intent.title_id)?;
                    anyhow::ensure!(
                        delivery != limen_app::vm_service::LiveRoutes::NeedsRestart,
                        "Restart Limen to apply your saved settings, then choose Play again."
                    );
                    if intent.diagnostics {
                        limen_app::telemetry_presentation::request_diagnostics(
                            &self.ivars().disks.default_disk_path(),
                            app_id,
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_secs(),
                        )?;
                    }
                    let request_id = self
                        .ivars()
                        .controller
                        .borrow_mut()
                        .request_steam_launch(app_id)?;
                    intent.sent(request_id);
                    Ok(Some((
                        format!("Starting {} in Steam…", intent.display_name),
                        false,
                    )))
                }
            }
        })();
        match result {
            Ok(Some((message, complete))) => {
                if complete {
                    self.ivars().pending_library_launch.borrow_mut().take();
                }
                self.refresh_library();
                self.set_library_message(&message);
            }
            Err(error) => {
                self.ivars().pending_library_launch.borrow_mut().take();
                self.refresh_library();
                eprintln!("Library launch: {error:#}");
                self.set_library_message(
                    "Couldn’t start the app. Choose Help → Report a Problem… for help.",
                );
            }
            Ok(None) => {}
        }
        // A launcher can fail after its URI handoff was accepted. Preserve that
        // result independently of the completed host request.
        if self.ivars().pending_library_launch.borrow().is_none()
            && let Some(views) = self.ivars().library_views.get()
            && let Some(result) = self
                .ivars()
                .controller
                .borrow()
                .guest_windows()
                .and_then(|report| report.steam_launch_result.as_ref())
                .cloned()
            && views.last_launch_result.borrow().as_ref() != Some(&result)
        {
            *views.last_launch_result.borrow_mut() = Some(result.clone());
            self.set_library_message(&result.message);
        }
        if let Some(views) = self.ivars().library_views.get()
            && let Some(result) = self
                .ivars()
                .controller
                .borrow()
                .guest_app_inventory()
                .and_then(|report| report.app_result.as_ref())
                .cloned()
            && views.last_app_result.borrow().as_ref() != Some(&result)
        {
            *views.last_app_result.borrow_mut() = Some(result.clone());
            if !result.error
                && let Some(id) = &result.title_id
            {
                *views.pending_app_selection.borrow_mut() = Some(id.clone());
            }
            self.set_library_message(&result.message);
        }
    }

    fn library_model(&self) -> Result<LibraryModel> {
        LibraryModel::open(
            self.ivars().application_support.clone(),
            &self.ivars().resources.graphics_catalogue(),
        )
    }

    fn library_snapshot(&self) -> Result<LibrarySnapshot> {
        let model = self.library_model()?;
        let controller = self.ivars().controller.borrow();
        let cache = self
            .ivars()
            .application_support
            .join("library-inventory.json");
        let mut inventory = controller.steam_library().cloned().or_else(|| {
            std::fs::read(&cache)
                .ok()
                .filter(|raw| raw.len() <= 4 * 1024 * 1024)
                .and_then(|raw| serde_json::from_slice::<limen_core::SteamLibraryReport>(&raw).ok())
        });
        if let Some(report) = controller.steam_library() {
            let mut file = tempfile::NamedTempFile::new_in(&self.ivars().application_support)?;
            std::io::Write::write_all(&mut file, &serde_json::to_vec(report)?)?;
            file.persist(&cache)?;
        }
        let observed =
            limen_app::game_settings::observations(&self.ivars().disks.default_disk_path())?;
        if !observed.is_empty() {
            let report = inventory.get_or_insert_with(limen_core::SteamLibraryReport::unavailable);
            for title in observed
                .into_iter()
                .filter(|t| t.title_id.starts_with("exe-"))
            {
                if !report.titles.iter().any(|t| t.title_id == title.title_id) {
                    report.titles.push(limen_core::SteamInstalledTitle {
                        title_id: title.title_id,
                        display_name: title.name,
                        installed_bytes: 0,
                        // An old observation has no current guest path check.
                        installation_state: limen_core::AppInstallationState::Unknown,
                    });
                }
            }
        }
        let apps = controller.guest_app_inventory().and_then(|report| {
            (report.apps.is_some() || report.unresolved_apps.is_some()).then(|| {
                let mut apps = report.apps.clone().unwrap_or_default();
                apps.extend(
                    report
                        .unresolved_apps
                        .as_deref()
                        .unwrap_or_default()
                        .iter()
                        .map(limen_protocol::UnresolvedApp::as_library_app),
                );
                apps
            })
        });
        model.snapshot_with_apps(
            inventory.as_ref(),
            apps.as_deref(),
            controller.capabilities(),
        )
    }

    fn selected_library_title_id(
        &self,
        report: &limen_app::library_model::LibraryReport,
    ) -> Result<String> {
        let views = self
            .ivars()
            .library_views
            .get()
            .context("library window is not open")?;
        views
            .selected_title_id
            .borrow()
            .as_ref()
            .filter(|id| report.titles.iter().any(|title| &title.title_id == *id))
            .cloned()
            .context("select an installed title from the current Library report")
    }
}

fn poll_storage_result(
    worker: &mut Option<Receiver<std::result::Result<String, String>>>,
) -> Option<std::result::Result<String, String>> {
    let result = match worker.as_ref()?.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => {
            Err("Storage cleanup stopped unexpectedly. Choose Retry Cleanup in Settings.".into())
        }
    };
    worker.take();
    Some(result)
}

fn with_session_failure(lifecycle: &limen_core::VmLifecycleState, message: &str) -> String {
    if let limen_core::VmLifecycleState::Failed {
        message: failure, ..
    } = lifecycle
    {
        format!("Limen stopped after an error: {failure}\n{message}")
    } else {
        message.to_owned()
    }
}

fn stopped_session_message(
    lifecycle: &limen_core::VmLifecycleState,
    status: std::process::ExitStatus,
    cleanup_warning: Option<&str>,
) -> String {
    let mut message = if let limen_core::VmLifecycleState::Failed { message, .. } = lifecycle {
        format!("Limen stopped after an error: {message}")
    } else if status.success() {
        "Limen shut down cleanly.".to_owned()
    } else {
        format!("Limen stopped unexpectedly: {status}")
    };
    if let Some(warning) = cleanup_warning {
        use std::fmt::Write;
        let _ = write!(message, "\nSome files couldn’t be cleaned up: {warning}");
    }
    message
}

fn disk_recovery_idle_summary(state: &VmDiskState) -> String {
    match state {
        VmDiskState::Quarantined { .. } => "Limen’s disk needs a repair because Limen didn’t shut down cleanly. Choose Check Disk or Recover.".to_owned(),
        VmDiskState::InUse { .. } => "Limen’s disk is in use. Shut down Limen to check it.".to_owned(),
        VmDiskState::Available { .. } => "Limen’s disk is fine. No recovery is needed.".to_owned(),
        VmDiskState::MissingCanCreate { .. } => "Limen’s disk hasn’t been created yet. Choose Start to set it up.".to_owned(),
        VmDiskState::InvalidIdentity { path, message } => format!(
            "Limen can’t safely use the disk at {}: {message}",
            path.display()
        ),
        VmDiskState::InspectionError { path, message } => format!(
            "Couldn’t check the disk at {}: {message}",
            path.display()
        ),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecoveryUiState {
    summary: String,
    actions_enabled: bool,
}

fn recovery_ui_state(
    disk_state: &VmDiskState,
    owns_process: bool,
    recovery_state: &AsyncDiskRecoveryState,
) -> RecoveryUiState {
    let mut summary = match recovery_state {
        AsyncDiskRecoveryState::Idle => disk_recovery_idle_summary(disk_state),
        _ => recovery_state.summary(),
    };
    let path = match disk_state {
        VmDiskState::Quarantined { path }
        | VmDiskState::InUse { path }
        | VmDiskState::Available { path }
        | VmDiskState::MissingCanCreate { path }
        | VmDiskState::InvalidIdentity { path, .. }
        | VmDiskState::InspectionError { path, .. } => path,
    };
    if let Ok(space) = limen_app::machine_storage::free_space_summary(path) {
        summary.push('\n');
        summary.push_str(&space);
    }
    RecoveryUiState {
        summary,
        actions_enabled: !owns_process
            && !recovery_state.is_running()
            && matches!(disk_state, VmDiskState::Quarantined { .. }),
    }
}

/// Exercise the production view factories without launch, activation, timers,
/// a singleton lease, XPC, a guest disk or any access to the player's data root.
#[allow(clippy::too_many_lines)] // One native view-factory check shares the same prohibited-activation app.
#[cfg(feature = "developer-tools")]
fn check_settings_tree(view: &NSView, controls: &mut usize) -> Result<()> {
    for child in &view.subviews() {
        let frame = child.frame();
        let bounds = view.bounds();
        anyhow::ensure!(
            frame.origin.x >= bounds.origin.x - 1.0
                && frame.origin.y >= bounds.origin.y - 1.0
                && frame.origin.x + frame.size.width <= bounds.origin.x + bounds.size.width + 1.0
                && frame.origin.y + frame.size.height <= bounds.origin.y + bounds.size.height + 1.0,
            "Settings child {:?} escapes parent {:?} ({}): {frame:?} in {bounds:?}",
            child.class(),
            view.class(),
            view.downcast_ref::<NSButton>()
                .map_or_else(String::new, |b| b.title().to_string())
        );
        if let Some(picker) = child.downcast_ref::<NSPopUpButton>() {
            *controls += 1;
            anyhow::ensure!(picker.action().is_some(), "Settings picker has no action");
            anyhow::ensure!(
                picker.isEnabled() || picker.toolTip().is_some(),
                "disabled Settings picker has no explanation"
            );
            for item in &picker.itemArray() {
                anyhow::ensure!(
                    item.isEnabled() || item.toolTip().is_some(),
                    "disabled Settings choice has no explanation: {}",
                    item.title()
                );
            }
        } else if let Some(switch) = child.downcast_ref::<objc2_app_kit::NSSwitch>() {
            anyhow::ensure!(switch.action().is_some(), "Settings switch has no action");
            anyhow::ensure!(
                switch.isEnabled() || switch.toolTip().is_some(),
                "disabled Settings switch has no explanation"
            );
        } else if let Some(button) = child.downcast_ref::<NSButton>() {
            anyhow::ensure!(
                button.action().is_some(),
                "Settings button has no action: {}",
                button.title()
            );
            anyhow::ensure!(
                button.isEnabled() || button.toolTip().is_some(),
                "disabled Settings button has no explanation: {}",
                button.title()
            );
        }
        // Native button internals include an AppKit SwiftUI hosting view
        // whose pre-layout title frame survives a disclosure bezel change.
        // Check the control's owned frame/actions, not private native views.
        if child.downcast_ref::<NSButton>().is_none() {
            check_settings_tree(&child, controls)?;
        }
    }
    Ok(())
}

fn set_route_tooltip(
    picker: &NSPopUpButton,
    index: usize,
    api: limen_core::GraphicsApiFamily,
    id: &str,
) {
    if let Some(item) = picker.itemAtIndex(isize::try_from(index).expect("route count fits isize"))
    {
        item.setToolTip(
            limen_app::vm_service::api_route_warning(api, id)
                .map(NSString::from_str)
                .as_deref(),
        );
    }
}

fn set_settings_route_tooltips(
    picker: &NSPopUpButton,
    model: &SettingsModel,
    api: limen_core::GraphicsApiFamily,
) {
    for (index, stack) in model.api_stack_choices(api).iter().enumerate() {
        set_route_tooltip(picker, index, api, &stack.id);
    }
}

#[cfg(feature = "developer-tools")]
fn snapshot_native_view(view: &NSView, name: &str) -> Result<()> {
    use objc2::AnyThread;
    use objc2_app_kit::{
        NSAppearanceCustomization, NSBezierPath, NSBitmapImageFileType, NSBitmapImageRep,
        NSDeviceRGBColorSpace, NSGraphicsContext,
    };
    use objc2_foundation::NSDictionary;
    let Some(directory) = std::env::var_os("LIMEN_NATIVE_VIEW_SNAPSHOT_DIR") else {
        return Ok(());
    };
    let directory = PathBuf::from(directory);
    std::fs::create_dir_all(&directory)?;
    for scale in [1_i32, 2] {
        let size = view.bounds().size;
        #[allow(clippy::cast_possible_truncation)]
        let bitmap = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), (size.width * f64::from(scale)) as isize,
                (size.height * f64::from(scale)) as isize, 8, 4, true, false, NSDeviceRGBColorSpace, 0, 0)
        }.context("Snapshot allocation failed")?;
        bitmap.setSize(size);
        let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)
            .context("Snapshot graphics context failed")?;
        let draw = block2::StackBlock::new(|| {
            NSGraphicsContext::saveGraphicsState_class();
            NSGraphicsContext::setCurrentContext(Some(&context));
            NSColor::windowBackgroundColor().setFill();
            NSBezierPath::fillRect(view.bounds());
            view.displayRectIgnoringOpacity_inContext(view.bounds(), &context);
            NSGraphicsContext::restoreGraphicsState_class();
        });
        view.effectiveAppearance()
            .performAsCurrentDrawingAppearance(&draw);
        let data = unsafe {
            bitmap.representationUsingType_properties(
                NSBitmapImageFileType::PNG,
                &NSDictionary::new(),
            )
        }
        .context("Snapshot encoding failed")?;
        std::fs::write(
            directory.join(format!("{name}-{scale}x.png")),
            data.to_vec(),
        )?;
    }
    Ok(())
}

#[cfg(feature = "developer-tools")]
fn check_route_warning(
    picker: &NSPopUpButton,
    api: limen_core::GraphicsApiFamily,
    id: &str,
) -> Result<()> {
    let item = picker.selectedItem().context("route selection absent")?;
    anyhow::ensure!(
        item.isEnabled()
            && item.title().to_string().ends_with("(Not recommended)")
            && item.toolTip().map(|tip| tip.to_string()).as_deref()
                == limen_app::vm_service::api_route_warning(api, id),
        "working route warning missing: {id}"
    );
    Ok(())
}

#[cfg(feature = "developer-tools")]
fn check_settings_route_labels(delegate: &AppDelegate, settings: &SettingsViews) -> Result<()> {
    let api = limen_core::GraphicsApiFamily::D3d11;
    let saved = delegate
        .ivars()
        .model
        .borrow()
        .as_ref()
        .context("settings absent")?
        .preferences()
        .graphics
        .stack_for_api(api)
        .context("default absent")?
        .to_owned();
    for id in ["dxmt", "wined3d-zink-kosmickrisp", saved.as_str()] {
        {
            let mut model = delegate.ivars().model.borrow_mut();
            let model = model.as_mut().context("settings absent")?;
            let index = model
                .api_stack_choices(api)
                .iter()
                .position(|s| s.id == id)
                .context("working route hidden")?;
            model.select_api_stack(api, index + 1)?;
            model.save()?;
        }
        delegate.refresh_settings_contents(true);
        if id != saved {
            check_route_warning(&settings.preferences.graphics_stack, api, id)?;
            let pane = &settings.panes[2];
            pane.setHidden(false);
            let document = pane.documentView().context("graphics pane absent")?;
            snapshot_native_view(&document, &format!("settings-graphics-{id}"))?;
            pane.setHidden(true);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // One fixture owns its private records and native views.
#[cfg(feature = "developer-tools")]
fn check_title_settings(delegate: &AppDelegate) -> Result<()> {
    use std::collections::BTreeMap;
    let store = limen_core::PreferencesStore::new(delegate.ivars().application_support.clone())?;
    store.save_title(&limen_core::TitlePreferences {
        schema_version: 1,
        title_id: "steam-230410".into(),
        graphics: limen_core::TitleGraphicsOverrides {
            api_stacks: BTreeMap::from([(limen_core::GraphicsApiFamily::D3d11, "dxmt".into())]),
            ..Default::default()
        },
    })?;
    let share =
        limen_app::vm_service::guest_control_dir(&delegate.ivars().disks.default_disk_path())
            .join("titles");
    std::fs::create_dir_all(&share)?;
    std::fs::write(
        share.join("steam-230410.json"),
        br#"{"title_id":"steam-230410","name":"Warframe","apis":["d3d11","d3d12"]}"#,
    )?;
    let views = delegate.create_title_settings_window(delegate.mtm());
    *views.title_id.borrow_mut() = "steam-230410".into();
    delegate.set_title_settings_name("Warframe");
    delegate.refresh_title_settings()?;
    anyhow::ensure!(
        views.apis.iter().all(|p| p.numberOfItems() > 0),
        "title settings lost provisional choices"
    );
    let content = &views.content;
    let mut controls = 0;
    check_settings_tree(content, &mut controls)?;
    let visible_apis = views.api_rows.iter().filter(|row| !row.isHidden()).count();
    anyhow::ensure!(
        visible_apis == 2 && !views.window.isVisible(),
        "detected APIs should show alone, without ordering the sheet: {visible_apis}"
    );
    delegate.toggle_title_apis(sel!(toggleTitleApis:), &views.window);
    delegate.toggle_title_advanced(sel!(toggleTitleAdvanced:), &views.window);
    let mut controls = 0;
    check_settings_tree(content, &mut controls)?;
    anyhow::ensure!(
        views.api_rows.iter().all(|row| !row.isHidden())
            && views
                .option_rows
                .iter()
                .zip(&views.compatibility)
                .all(|(row, option)| !row.isHidden() || option.id == "cold-scene-wait"),
        "expanded sheet still hides rows"
    );
    snapshot_native_view(content, "game-settings-expanded")?;
    delegate.toggle_title_apis(sel!(toggleTitleApis:), &views.window);
    delegate.toggle_title_advanced(sel!(toggleTitleAdvanced:), &views.window);
    snapshot_native_view(content, "game-settings-custom")?;
    anyhow::ensure!(
        !views.recommended.isHidden()
            && views
                .recommendation_text
                .stringValue()
                .to_string()
                .starts_with("Recommended for this game:"),
        "custom state lost the recommendation"
    );
    snapshot_native_view(content, "game-settings-recommendation-custom")?;
    delegate.use_recommended_title_settings(sel!(useRecommendedTitleSettings:), &views.window);
    anyhow::ensure!(
        views.recommended.isHidden()
            && views.recommendation_text.stringValue().to_string()
                == "Using the recommended settings for this game.",
        "Use Recommended did not restore inheritance"
    );
    snapshot_native_view(content, "game-settings-recommendation-using")?;
    delegate.library_model()?.set_title_compatibility_option(
        "steam-230410",
        "cold-scene-effects",
        1,
    )?;
    delegate.library_model()?.set_title_compatibility_option(
        "steam-230410",
        "cold-scene-protect",
        1,
    )?;
    delegate.refresh_title_settings()?;
    snapshot_native_view(content, "game-settings-cold-effects")?;
    delegate.library_model()?.set_title_compatibility_option(
        "steam-230410",
        "background-shader-preparation",
        1,
    )?;
    delegate.refresh_title_settings()?;
    snapshot_native_view(content, "game-settings-shader-preparation")?;
    for id in ["dxmt", "wined3d-zink-kosmickrisp"] {
        let api = limen_core::GraphicsApiFamily::D3d11;
        delegate.library_model()?.set_title_api(
            "steam-230410",
            api,
            id,
            Some(&serde_json::from_str(include_str!(
                "../tests/fixtures/runtime5-capabilities.json"
            ))?),
        )?;
        delegate.refresh_title_settings()?;
        let picker = &views.apis[limen_app::settings_model::API_FAMILIES
            .iter()
            .position(|key| *key == api)
            .context("D3D11 row absent")?];
        check_route_warning(picker, api, id)?;
        snapshot_native_view(content, &format!("game-settings-{id}"))?;
    }
    let (alert, remember) = delegate.route_change_alert(
        "Warframe",
        "dxmt",
        "dxvk-kosmickrisp",
        limen_core::GraphicsApiFamily::D3d11,
    );
    alert.layout();
    anyhow::ensure!(
        remember.state() == 0 && alert.buttons().len() == 2,
        "route question must start without consent"
    );
    let alert_content = alert
        .window()
        .contentView()
        .context("alert content absent")?;
    snapshot_native_view(&alert_content, "game-route-question")?;
    let unavailable = delegate.unavailable_route_alert("Example App");
    unavailable.layout();
    let unavailable_content = unavailable
        .window()
        .contentView()
        .context("alert content absent")?;
    snapshot_native_view(&unavailable_content, "game-route-unavailable")?;
    delegate.reset_title_settings(sel!(resetTitleSettings:), &views.window);
    anyhow::ensure!(
        store.load_title("steam-230410")?.is_none()
            && views.api_rows.iter().filter(|row| !row.isHidden()).count() == 2,
        "reset didn’t restore inheritance"
    );
    snapshot_native_view(content, "game-settings-default")?;
    let inventory = limen_core::SteamLibraryReport {
        schema_version: limen_core::STEAM_LIBRARY_REPORT_SCHEMA_VERSION,
        client: limen_core::SteamClientEvidence::Installed {
            recorded_account_count: 1,
        },
        titles: vec![limen_core::SteamInstalledTitle {
            title_id: "steam-230410".into(),
            display_name: "Warframe".into(),
            installed_bytes: 0,
            installation_state: limen_core::AppInstallationState::Installed,
        }],
        installed_bytes: 0,
    };
    std::fs::write(
        delegate
            .ivars()
            .application_support
            .join("library-inventory.json"),
        serde_json::to_vec(&inventory)?,
    )?;
    let standalone = format!("exe-{}", "a".repeat(64));
    std::fs::write(
        share.join(format!("{standalone}.json")),
        serde_json::to_vec(&limen_app::game_settings::ObservedTitle {
            title_id: standalone,
            name: "Example App".into(),
            apis: vec!["d3d11".into()],
            process_apis: vec![vec!["d3d11".into()]],
        })?,
    )?;
    delegate.refresh_library_contents();
    let library = delegate
        .ivars()
        .library_views
        .get()
        .context("Library absent")?;
    anyhow::ensure!(
        library.rows.borrow().len() == 2,
        "seen apps missing from Library"
    );
    let library_content = library
        .window
        .contentView()
        .context("Library content absent")?;
    snapshot_native_view(&library_content, "game-library")?;
    let components = delegate.create_dependency_window(delegate.mtm());
    components.summary.setStringValue(&NSString::from_str(
        "Warframe\nInstalled: Visual C++ 2015–2022, DirectX (June 2010)\nLast change: Installed\nChanges apply the next time the app starts.",
    ));
    let components_content = components
        .window
        .contentView()
        .context("Components content absent")?;
    snapshot_native_view(&components_content, "windows-components")?;
    let recovery = delegate.create_recovery_window(delegate.mtm());
    delegate.refresh_recovery();
    let recovery_content = recovery
        .window
        .contentView()
        .context("Disk Recovery content absent")?;
    snapshot_native_view(&recovery_content, "disk-recovery")?;
    let discovery_id = format!("discovery-{}", "b".repeat(64));
    let unresolved = limen_protocol::LibraryApp {
        title_id: discovery_id.clone(),
        display_name: "Example Launcher App".into(),
        installation_state: limen_core::AppInstallationState::NeedsSetup,
        sources: vec![limen_protocol::AppSource::Ubisoft],
    };
    let snapshot = delegate.library_model()?.snapshot_with_apps(
        Some(&inventory),
        Some(&[unresolved]),
        None,
    )?;
    *library.selected_title_id.borrow_mut() = Some(discovery_id);
    delegate.refresh_library_selection(&snapshot);
    anyhow::ensure!(
        !library.play.isEnabled()
            && !library.settings.isEnabled()
            && !library.add_app.isEnabled()
            && library
                .note
                .stringValue()
                .to_string()
                .starts_with("Start Limen, then choose this app’s program")
            && library
                .rows
                .borrow()
                .iter()
                .any(|row| row.name == "Example Launcher App" && row.status == "Needs setup"),
        "unresolved install was hidden or given playable/settings controls"
    );
    snapshot_native_view(&library_content, "library-needs-setup")?;
    let linked_id = format!("exe-{}", "c".repeat(64));
    *library.pending_app_selection.borrow_mut() = Some(linked_id.clone());
    delegate.refresh_library_selection(&snapshot); // Result may precede inventory.
    anyhow::ensure!(
        library.pending_app_selection.borrow().is_some(),
        "lost pending link selection"
    );
    let mut linked = limen_protocol::LibraryApp {
        title_id: linked_id.clone(),
        display_name: "Example Launcher App".into(),
        installation_state: limen_core::AppInstallationState::Installed,
        sources: vec![
            limen_protocol::AppSource::Added,
            limen_protocol::AppSource::Ubisoft,
        ],
    };
    let linked_snapshot = delegate.library_model()?.snapshot_with_apps(
        Some(&inventory),
        Some(std::slice::from_ref(&linked)),
        None,
    )?;
    delegate.refresh_library_selection(&linked_snapshot);
    anyhow::ensure!(
        library.selected_title_id.borrow().as_ref() == Some(&linked_id)
            && library.pending_app_selection.borrow().is_none()
            && library.settings.isEnabled()
            && !library.play.isEnabled(),
        "linked executable was not selected or generic launch was enabled prematurely"
    );
    linked.installation_state = limen_core::AppInstallationState::Missing;
    let missing =
        delegate
            .library_model()?
            .snapshot_with_apps(Some(&inventory), Some(&[linked]), None)?;
    delegate.refresh_library_selection(&missing);
    anyhow::ensure!(
        library
            .rows
            .borrow()
            .iter()
            .any(|row| row.status == "Missing")
            && !library.play.isEnabled(),
        "missing executable still looked available"
    );
    Ok(())
}

#[cfg(feature = "developer-tools")]
fn check_settings_panes(settings: &SettingsViews) -> Result<()> {
    use objc2::AnyThread;
    use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace};
    use objc2_foundation::NSDictionary;
    let mut controls = 0;
    for (index, pane) in settings.panes.iter().enumerate() {
        let document = pane
            .documentView()
            .context("Settings pane has no document")?;
        check_settings_tree(&document, &mut controls)?;
        if let Some(directory) = std::env::var_os("LIMEN_NATIVE_VIEW_SNAPSHOT_DIR") {
            let directory = PathBuf::from(directory);
            std::fs::create_dir_all(&directory)?;
            pane.setHidden(false);
            for scale in [1_i32, 2] {
                let size = document.bounds().size;
                // SAFETY: AppKit allocates the bitmap; sizes are finite native
                // view dimensions, and the empty property dictionary is valid.
                #[allow(clippy::cast_possible_truncation)]
                let bitmap = unsafe {
                    NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                        NSBitmapImageRep::alloc(), std::ptr::null_mut(),
                        (size.width * f64::from(scale)) as isize, (size.height * f64::from(scale)) as isize,
                        8, 4, true, false, NSDeviceRGBColorSpace, 0, 0)
                }.context("Settings snapshot allocation failed")?;
                bitmap.setSize(size);
                document.cacheDisplayInRect_toBitmapImageRep(document.bounds(), &bitmap);
                let data = unsafe {
                    bitmap.representationUsingType_properties(
                        NSBitmapImageFileType::PNG,
                        &NSDictionary::new(),
                    )
                }
                .context("Settings snapshot encoding failed")?;
                std::fs::write(
                    directory.join(format!(
                        "settings-{}-{scale}x.png",
                        SETTINGS_PANES[index].1.to_lowercase()
                    )),
                    data.to_vec(),
                )?;
            }
            pane.setHidden(index != 0);
        }
    }
    anyhow::ensure!(
        controls >= 30,
        "Settings inventory lost controls: {controls}"
    );
    println!(
        "Settings: {controls} pickers across all five panes; bounds, actions and disabled explanations checked"
    );
    Ok(())
}

#[allow(clippy::too_many_lines)] // One native factory check shares a prohibited-activation app.
#[cfg(feature = "developer-tools")]
pub fn check_offscreen(bundle_executable: &Path) -> Result<()> {
    // A volatile domain is confined to this check process. Never read or
    // mutate the player's developer-mode preference while testing factories.
    let developer = std::env::var("LIMEN_NATIVE_VIEW_DEVELOPER_MODE").as_deref() == Ok("1");
    let key = NSString::from_str("LimenDeveloperMode");
    let value = NSString::from_str(if developer { "YES" } else { "NO" });
    let domain =
        objc2_foundation::NSDictionary::from_slices(&[&*key], &[value.as_ref() as &AnyObject]);
    unsafe {
        NSUserDefaults::standardUserDefaults()
            .setVolatileDomain_forName(&domain, objc2_foundation::NSArgumentDomain);
    }
    let mtm = MainThreadMarker::new().context("offscreen checks require the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    crate::gamepads::check_mapping()?;
    let root = tempfile::tempdir()?;
    let resources = BundleResources::from_executable(bundle_executable)?;
    anyhow::ensure!(
        std::fs::read_to_string(resources.graphics_catalogue())?
            == include_str!("../../../config/graphics-catalogue-product.toml"),
        "bundled and compiled graphics catalogues differ"
    );
    let requirement = RuntimeRequirement::load_bundle(&resources.runtime_requirement())?;
    let model = SettingsModel::open(root.path().to_owned(), &resources.graphics_catalogue())?;
    let default_cpu = model.preferences().vm.cpus.to_string();
    let default_memory = limen_app::memory_label(model.preferences().vm.memory_mib);
    let runtime = RuntimeStore::new(root.path(), &root.path().join("cache"), requirement)?;
    let disks = DiskStore::new(root.path().to_owned())?;
    let recovery = Arc::new(DiskRecoveryService::new(
        &resources,
        RecoveryDestinationPolicy::app_owned(root.path().join("recovery"))?,
    )?);
    let delegate = AppDelegate::new(
        mtm,
        model,
        resources,
        runtime,
        disks,
        root.path().to_owned(),
        recovery,
    );
    let home = delegate.create_home_window(mtm);
    let library = delegate.prepare_library_window(mtm);
    let unreported =
        limen_app::library_presentation::library_empty_state(&LibrarySnapshot::NotReported, "").0;
    anyhow::ensure!(
        delegate.ivars().settings_views.get().is_none()
            && library.empty_title.stringValue().to_string() == unreported
            && library.rows.borrow().is_empty()
            && !library.play.isEnabled(),
        "Library before Settings did not populate its unavailable state"
    );
    library
        .empty_title
        .setStringValue(&NSString::from_str("stale"));
    delegate.refresh_library_action(sel!(refreshLibrary:), &library.window);
    anyhow::ensure!(
        delegate.ivars().settings_views.get().is_none()
            && library.empty_title.stringValue().to_string() == unreported,
        "explicit Library refresh depends on Settings or window visibility"
    );
    let settings = delegate.create_settings_window(mtm);
    let components = delegate.create_dependency_window(mtm);
    anyhow::ensure!(
        std::ptr::eq(home, delegate.create_home_window(mtm)),
        "Home factory created a second window"
    );
    anyhow::ensure!(
        !home.window.isVisible()
            && !settings.window.isVisible()
            && !library.window.isVisible()
            && !components.window.isVisible(),
        "offscreen views became visible"
    );
    anyhow::ensure!(
        std::ptr::eq(settings, delegate.create_settings_window(mtm)),
        "Settings factory created a second owner"
    );
    anyhow::ensure!(
        std::ptr::eq(library, delegate.create_library_window(mtm)),
        "Library factory created a second window"
    );
    let content = home.window.contentView().context("Home has no content")?;
    // SAFETY: all view objects and their retained parent are on this main thread.
    let parent =
        unsafe { home.presentation.view().superview() }.context("presenter is detached")?;
    anyhow::ensure!(
        std::ptr::eq(&raw const *parent, &raw const *content),
        "presenter is outside Home"
    );
    anyhow::ensure!(
        home.presentation.view().layer().is_some(),
        "Home has no presentation layer"
    );
    let menu = delegate.create_main_menu(mtm);
    telemetry_ui::check_offscreen(mtm)?;
    anyhow::ensure!(
        menu.itemWithTitle(&NSString::from_str("Help"))
            .and_then(|item| item.submenu())
            .is_some_and(|help| help
                .itemWithTitle(&NSString::from_str("Report a Problem…"))
                .is_some()),
        "Report a Problem is unreachable"
    );
    let view = menu
        .itemWithTitle(&NSString::from_str("View"))
        .and_then(|item| item.submenu())
        .context("View menu absent")?;
    for (title, items) in [
        (
            "Edit",
            &["Undo", "Redo", "Cut", "Copy", "Paste", "Select All"][..],
        ),
        (
            "Window",
            &["Minimize", "Zoom", "Close", "Bring All to Front"][..],
        ),
    ] {
        let submenu = menu
            .itemWithTitle(&NSString::from_str(title))
            .and_then(|item| item.submenu())
            .with_context(|| format!("{title} menu absent"))?;
        for item in items {
            anyhow::ensure!(
                submenu.itemWithTitle(&NSString::from_str(item)).is_some(),
                "{title} menu lacks {item}"
            );
        }
    }
    anyhow::ensure!(
        view.itemWithTitle(&NSString::from_str("Library…"))
            .is_some(),
        "Library is unreachable"
    );
    anyhow::ensure!(
        !delegate.ivars().controller.borrow().owns_process(),
        "offscreen check started a child"
    );
    for (index, verb) in limen_app::dependency_model::COMPONENTS.iter().enumerate() {
        let item = components
            .picker
            .itemAtIndex(isize::try_from(index)?)
            .context("component picker item absent")?;
        let reason = limen_app::dependency_model::component_blocker(verb);
        anyhow::ensure!(
            item.isEnabled() == reason.is_none(),
            "incorrect component availability: {verb}"
        );
        anyhow::ensure!(
            reason.is_none_or(|value| item.toolTip().is_some_and(|tip| tip.to_string() == value)),
            "component blocker tooltip absent: {verb}"
        );
    }
    anyhow::ensure!(
        !delegate.ivars().disks.default_disk_path().exists(),
        "offscreen check created a guest disk"
    );
    anyhow::ensure!(
        settings.preferences.update_backup.indexOfSelectedItem() == 0,
        "backup must default off on a fresh Settings root"
    );
    let pickers = &settings.preferences;
    let capabilities: limen_core::RuntimeCapabilities =
        serde_json::from_str(include_str!("../tests/fixtures/runtime5-capabilities.json"))?;
    delegate
        .ivars()
        .model
        .borrow_mut()
        .as_mut()
        .context("settings model absent")?
        .set_capabilities(Some(&capabilities));
    delegate
        .ivars()
        .model
        .borrow_mut()
        .as_mut()
        .context("settings model absent")?
        .repair_unsupported_api_choices()?;
    delegate.refresh_settings_contents(true);
    check_settings_route_labels(&delegate, settings)?;
    let model = delegate.ivars().model.borrow();
    let model = model.as_ref().context("settings model absent")?;
    anyhow::ensure!(
        model.desktop_choices().contains(&2)
            == delegate.ivars().resources.cgl_launch_artifacts().is_ok(),
        "desktop picker disagrees with bundled CGL artifacts"
    );
    for (api, picker) in std::iter::once(&(
        limen_core::GraphicsApiFamily::D3d11,
        pickers.graphics_stack.clone(),
    ))
    .chain(pickers.api_stacks.iter())
    {
        anyhow::ensure!(
            picker.numberOfItems() == isize::try_from(model.api_stack_labels(*api).len())?
                && picker
                    .itemArray()
                    .iter()
                    .all(|item| item.isEnabled()
                        && !item.title().to_string().contains("Unavailable")),
            "graphics picker contains rejected/missing routes"
        );
    }
    check_settings_panes(settings)?;
    check_title_settings(&delegate)?;
    linux_games_ui::check_offscreen(&delegate)?;
    delegate.check_crash_views()?;
    delegate.check_online_note()?;
    anyhow::ensure!(
        pickers
            .cpu_cores
            .titleOfSelectedItem()
            .is_some_and(|title| title.to_string() == default_cpu)
            && pickers
                .memory
                .titleOfSelectedItem()
                .is_some_and(|title| title.to_string() == default_memory),
        "independent resource pickers lost their defaults"
    );
    anyhow::ensure!(
        pickers.cpu_cores.action() == Some(sel!(selectCpuCores:))
            && pickers.memory.action() == Some(sel!(selectMemory:)),
        "CPU and memory must have separate actions"
    );
    let cpu_frame = pickers.cpu_cores.frame();
    let memory_frame = pickers.memory.frame();
    // These frames share the same group coordinates; compare in that space.
    let cpu_parent = unsafe { pickers.cpu_cores.superview() }.context("CPU picker detached")?;
    let memory_parent = unsafe { pickers.memory.superview() }.context("memory picker detached")?;
    anyhow::ensure!(
        std::ptr::eq(&raw const *cpu_parent, &raw const *memory_parent)
            && memory_frame.origin.y + memory_frame.size.height <= cpu_frame.origin.y
            && memory_frame.origin.y >= 0.0
            && cpu_frame.origin.y + cpu_frame.size.height <= cpu_parent.bounds().size.height
            && cpu_frame.origin.x + cpu_frame.size.width <= cpu_parent.bounds().size.width,
        "resource rows overlap or escape their group"
    );
    anyhow::ensure!(
        !pickers.resource_notice.stringValue().to_string().is_empty(),
        "resource restart notice absent"
    );
    // Exercise warning rendering with production controls, using only the
    // isolated temp root. No action/event dispatch or visible window is needed.
    let mut invalid_preferences = toml::Value::try_from(limen_core::AppPreferences::default())?;
    invalid_preferences["vm"]["cpus"] = toml::Value::Integer(-1);
    invalid_preferences["vm"]["memory_mib"] = toml::Value::Integer(0);
    std::fs::write(
        root.path().join("preferences.toml"),
        toml::to_string(&invalid_preferences)?,
    )?;
    let mut invalid = SettingsModel::open(
        root.path().to_owned(),
        &delegate.ivars().resources.graphics_catalogue(),
    )?;
    AppDelegate::refresh_resource_pickers(&invalid, pickers);
    anyhow::ensure!(
        pickers
            .cpu_cores
            .titleOfSelectedItem()
            .is_some_and(|title| title.to_string().contains("Saved: -1"))
            && pickers
                .memory
                .titleOfSelectedItem()
                .is_some_and(|title| title.to_string().contains("Saved: 0"))
            && pickers
                .resource_notice
                .stringValue()
                .to_string()
                .contains("not saved"),
        "invalid resource warnings are hidden"
    );
    let cpu_index = invalid
        .cpu_labels()
        .iter()
        .position(|label| label == &default_cpu)
        .context("host CPU default is absent from the picker")?;
    let memory_index = invalid
        .memory_labels()
        .iter()
        .position(|label| label == &default_memory)
        .context("host memory default is absent from the picker")?;
    invalid.change_and_save(|model| model.select_cpu_cores(cpu_index))?;
    invalid.change_and_save(|model| model.select_memory(memory_index))?;
    AppDelegate::refresh_resource_pickers(&invalid, pickers);
    anyhow::ensure!(
        pickers.cpu_cores.numberOfItems() == isize::try_from(invalid.cpu_labels().len())?
            && pickers
                .cpu_cores
                .titleOfSelectedItem()
                .is_some_and(|title| title.to_string() == default_cpu)
            && pickers
                .memory
                .titleOfSelectedItem()
                .is_some_and(|title| title.to_string() == default_memory)
            && !pickers
                .resource_notice
                .stringValue()
                .to_string()
                .contains("not saved"),
        "resource correction didn’t remove stale warnings"
    );
    anyhow::ensure!(
        settings
            .preferences
            .storage_summary
            .stringValue()
            .to_string()
            .contains("Mac free:"),
        "Settings doesn’t show Mac free space"
    );
    println!(
        "Home embeds its presentation layer; Library preparation and explicit refresh work before Settings; Settings and Library reuse one window each; host-derived CPU/memory defaults, actions, layout, invalid warnings and correction pass; compiled and bundled catalogues agree; no windows ordered and no VM/disk created"
    );
    Ok(())
}

pub fn run() -> Result<()> {
    // This precedes ALL guest/support work, including first-use extraction.
    let instance = match SingleInstance::acquire()? {
        InstanceLaunch::Primary(instance) => instance,
        InstanceLaunch::Activated { pid } => {
            if let Ok(pid) = i32::try_from(pid)
                && let Some(owner) =
                    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
                && owner.bundleIdentifier().is_some_and(|id| {
                    matches!(id.to_string().as_str(), "dev.limen.vm" | "dev.asterion.vm")
                })
            {
                // Accept the pre-rename bundle identifier during the transition;
                // the shared singleton lock/socket already prevents a second VM.
                // Transfer foreground permission; the queued activation also
                // restores a minimized Home once the owner's UI is ready.
                let current = NSRunningApplication::currentApplication();
                owner.activateFromApplication_options(
                    &current,
                    NSApplicationActivationOptions::ActivateAllWindows,
                );
            }
            eprintln!("Limen activated existing instance {pid}");
            return Ok(());
        }
    };
    let support = application_support_root()?;
    let executable = std::env::current_exe().context("could not locate Limen executable")?;
    let resources = BundleResources::from_executable(&executable)?;
    let requirement = RuntimeRequirement::load_bundle(&resources.runtime_requirement())?;
    let cache = application_cache_root(&support)?;
    let runtime_store = RuntimeStore::new(&support, &cache, requirement)?;
    let model = SettingsModel::open(support.clone(), &resources.graphics_catalogue())?;
    let disks = DiskStore::new(support.clone())?;
    let recovery_policy = RecoveryDestinationPolicy::app_owned(support.join("recovery"))?;
    let recovery_service = Arc::new(DiskRecoveryService::new(&resources, recovery_policy)?);
    let mtm = MainThreadMarker::new().context("Limen Settings must start on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    let delegate = AppDelegate::new(
        mtm,
        model,
        resources,
        runtime_store,
        disks,
        support,
        recovery_service,
    );
    delegate
        .ivars()
        .instance
        .set(instance)
        .expect("instance installed exactly once");
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    // Programmatic AppKit executables do not pass through NSApplicationMain.
    // Finish launch explicitly after installing the delegate so its launch
    // callback always creates Home before entering the event loop.
    app.finishLaunching();
    delegate.bootstrap_launch(&app);
    app.run();
    Ok(())
}

fn application_support_root() -> Result<PathBuf> {
    if let Some(root) = application_support_root_argument(std::env::args_os().skip(1))? {
        return Ok(root);
    }
    if let Some(root) = application_support_root_in_bundle()? {
        return Ok(root);
    }
    let home = std::env::var_os("HOME").context("HOME is required for Application Support")?;
    let home = Path::new(&home);
    let current = default_application_support(home);
    let legacy = home.join("Library/Application Support/Limen");
    if !current.exists() && legacy.exists() {
        // Preserve an existing pre-Limen machine in place. A later explicit
        // migration can move it after the disk/runtime generation is verified;
        // the rebrand itself must never orphan or silently rewrite user state.
        eprintln!(
            "Limen is using the existing pre-rename Application Support directory at {}",
            legacy.display()
        );
        return Ok(legacy);
    }
    Ok(current)
}

fn application_cache_root(application_support: &Path) -> Result<PathBuf> {
    let key = NSString::from_str("LimenTestCacheRoot");
    if let Some(value) = NSBundle::mainBundle().objectForInfoDictionaryKey(&key) {
        let root = value
            .downcast_ref::<NSString>()
            .context("LimenTestCacheRoot in the app bundle must be a string")?;
        return validated_application_support_root(
            PathBuf::from(root.to_string()),
            "LimenTestCacheRoot in the app bundle",
        );
    }
    if std::env::args_os().nth(1).is_some() {
        return Ok(application_support.join("cache"));
    }
    let home = std::env::var_os("HOME").context("HOME is required for Library/Caches")?;
    Ok(Path::new(&home).join("Library/Caches/Limen"))
}

/// A signed, bundle-local automation root. The production Info.plist omits
/// this key; `build-macos-app` adds it only to deliberately isolated test
/// bundles. Unlike a process environment or argv, it remains available when
/// `LaunchServices` starts the bundle on the app's behalf.
fn application_support_root_in_bundle() -> Result<Option<PathBuf>> {
    let key = NSString::from_str("LimenTestApplicationSupportRoot");
    let Some(value) = NSBundle::mainBundle().objectForInfoDictionaryKey(&key) else {
        return Ok(None);
    };
    let root = value
        .downcast_ref::<NSString>()
        .context("LimenTestApplicationSupportRoot in the app bundle must be a string")?;
    Ok(Some(validated_application_support_root(
        PathBuf::from(root.to_string()),
        "LimenTestApplicationSupportRoot in the app bundle",
    )?))
}

/// A deliberately explicit automation hook. macOS may sanitize the environment
/// of an app-bundle launch, so tests must not rely on an environment override
/// that silently falls back to a person's real Application Support directory.
/// This is not a Preferences option and has no effect for normal Finder/Dock
/// launches, which pass no command-line arguments.
fn application_support_root_argument<I>(arguments: I) -> Result<Option<PathBuf>>
where
    I: IntoIterator<Item = OsString>,
{
    let mut arguments = arguments.into_iter();
    let Some(flag) = arguments.next() else {
        return Ok(None);
    };
    if flag != "--application-support-root" {
        anyhow::bail!(
            "unrecognized Limen launch argument: {}",
            flag.to_string_lossy()
        );
    }
    let root = arguments
        .next()
        .context("--application-support-root requires an absolute path")?;
    if let Some(extra) = arguments.next() {
        anyhow::bail!(
            "--application-support-root accepts exactly one path; unexpected argument: {}",
            extra.to_string_lossy()
        );
    }
    Ok(Some(validated_application_support_root(
        PathBuf::from(root),
        "--application-support-root",
    )?))
}

fn validated_application_support_root(root: PathBuf, source: &str) -> Result<PathBuf> {
    if !root.is_absolute() {
        anyhow::bail!("{source} must be an absolute path, not {}", root.display());
    }
    Ok(root)
}

/// A graphics option's row text. Options a running VM can't pick up say so,
/// like the General rows do, so nobody expects them to apply at once.
fn graphics_option_hint(option: &limen_app::settings_model::GraphicsOptionSetting) -> String {
    if option.restart_required {
        format!(
            "{} · applies the next time Limen starts",
            option.description
        )
    } else {
        option.description.clone()
    }
}

#[cfg(test)]
mod application_support_root_tests {
    use super::{
        application_support_root_argument, poll_storage_result, recovery_ui_state,
        stopped_session_message, with_session_failure,
    };
    use limen_app::{
        disk_recovery::VmDiskState,
        disk_recovery_service::{
            AsyncDiskRecoveryState, DiskRecoveryOperation, DiskRecoveryResult, DiskRecoveryStage,
        },
    };
    use std::{ffi::OsString, path::PathBuf};

    #[test]
    fn visible_state_storage_worker_disconnect_and_completion_are_terminal() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let mut worker = Some(receiver);
        assert!(poll_storage_result(&mut worker).is_none());
        assert!(worker.is_some());
        drop(sender);
        assert!(
            poll_storage_result(&mut worker)
                .unwrap()
                .unwrap_err()
                .contains("stopped unexpectedly")
        );
        assert!(worker.is_none());

        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        sender.send(Ok("cleanup complete".into())).unwrap();
        drop(sender);
        let mut worker = Some(receiver);
        assert_eq!(
            poll_storage_result(&mut worker),
            Some(Ok("cleanup complete".into()))
        );
        assert!(worker.is_none());
    }

    #[test]
    fn visible_state_recorded_failure_beats_zero_exit_and_cleanup_warning() {
        use std::os::unix::process::ExitStatusExt;
        let lifecycle = limen_core::VmLifecycleState::Failed {
            stage: limen_core::FailureStage::Renderer,
            message: "game renderer stopped".into(),
        };
        let message = stopped_session_message(
            &lifecycle,
            std::process::ExitStatus::from_raw(0),
            Some("backup retained"),
        );
        assert!(message.starts_with("Limen stopped after an error: game renderer stopped"));
        assert!(message.contains("backup retained"));
        assert!(!message.contains("shut down cleanly"));
        assert!(
            with_session_failure(&lifecycle, "Cleanup completed").contains("game renderer stopped")
        );
        assert_eq!(
            stopped_session_message(
                &limen_core::VmLifecycleState::Stopped,
                std::process::ExitStatus::from_raw(0),
                None
            ),
            "Limen shut down cleanly.",
        );
        assert!(
            stopped_session_message(
                &limen_core::VmLifecycleState::Stopped,
                std::process::ExitStatus::from_raw(1 << 8),
                None
            )
            .contains("unexpectedly")
        );
    }

    #[test]
    fn accepts_one_absolute_automation_root() {
        assert_eq!(
            application_support_root_argument([
                OsString::from("--application-support-root"),
                OsString::from("/tmp/limen-test"),
            ])
            .unwrap(),
            Some(PathBuf::from("/tmp/limen-test"))
        );
    }

    #[test]
    fn rejects_non_absolute_or_ambiguous_automation_roots() {
        let relative = application_support_root_argument([
            OsString::from("--application-support-root"),
            OsString::from("tmp/limen-test"),
        ])
        .unwrap_err();
        assert!(relative.to_string().contains("absolute path"));

        let extra = application_support_root_argument([
            OsString::from("--application-support-root"),
            OsString::from("/tmp/limen-test"),
            OsString::from("extra"),
        ])
        .unwrap_err();
        assert!(extra.to_string().contains("exactly one path"));
    }

    #[test]
    fn recovery_ui_tracks_terminal_success_failure_and_live_vm_ownership() {
        let path = PathBuf::from("/tmp/runtime.ext4");
        let quarantined = VmDiskState::Quarantined { path: path.clone() };
        let idle = recovery_ui_state(&quarantined, false, &AsyncDiskRecoveryState::Idle);
        assert!(idle.actions_enabled);
        assert!(idle.summary.contains("needs a repair"));

        let live_vm = recovery_ui_state(&quarantined, true, &AsyncDiskRecoveryState::Idle);
        assert!(!live_vm.actions_enabled);

        let running = recovery_ui_state(
            &quarantined,
            false,
            &AsyncDiskRecoveryState::Running {
                operation: DiskRecoveryOperation::Recover,
                stage: DiskRecoveryStage::PreservingCopy,
            },
        );
        assert!(!running.actions_enabled);
        assert!(running.summary.contains("Repairing"));
        assert!(running.summary.contains("Saving a backup copy first"));

        let success = recovery_ui_state(
            &VmDiskState::Available { path: path.clone() },
            false,
            &AsyncDiskRecoveryState::Succeeded(DiskRecoveryResult {
                operation: DiskRecoveryOperation::Recover,
                source_disk: path.clone(),
                recovery_copy: Some(PathBuf::from("/tmp/recovery.ext4")),
                metadata_backup: Some(PathBuf::from("/tmp/recovery.e2i")),
                record_path: Some(PathBuf::from("/tmp/recovery.json")),
                pre_check_status: Some(4),
                repair_required: Some(true),
                repair_ran: true,
                repair_status: Some(1),
                post_check_status: Some(0),
                quarantine_cleared: true,
                remains_quarantined: false,
            }),
        );
        assert!(!success.actions_enabled);
        assert!(success.summary.contains("Disk repaired"));

        let failure = recovery_ui_state(
            &quarantined,
            false,
            &AsyncDiskRecoveryState::Failed {
                operation: DiskRecoveryOperation::Recover,
                message: "post-check failed".to_owned(),
                remains_quarantined: true,
            },
        );
        assert!(failure.actions_enabled);
        assert!(failure.summary.contains("post-check failed"));
        assert!(failure.summary.contains("still needs a repair"));
    }
}
