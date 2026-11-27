//! The native Library window: every app in a sidebar, one app's details
//! beside it. Text and decisions come from `library_presentation`; this file
//! only builds and fills views.
use super::{
    AppDelegate, Cell, DefinedClass, LibraryMenus, LibrarySnapshot, MainThreadMarker,
    MainThreadOnly, NSBox, NSBoxType, NSButton, NSColor, NSFont, NSImage, NSPoint, NSPopUpButton,
    NSRect, NSScrollView, NSSize, NSString, NSTextField, NSView, NSWindow, NSWindowStyleMask, Path,
    ProtocolObject, RefCell, Retained, sel,
};
use limen_app::library_presentation::{
    LibraryDetail, LibraryLive, LibraryPrimary, LibraryRow, library_detail, library_empty_state,
    library_rows, play_stats,
};
use objc2::AnyThread;
use objc2_app_kit::{
    NSAutoresizingMaskOptions, NSBackingStoreType, NSBezelStyle, NSControlSize, NSImageScaling,
    NSImageView, NSLineBreakMode, NSSearchField, NSTableColumn, NSTableView, NSTableViewStyle,
    NSTextAlignment, NSVisualEffectBlendingMode, NSVisualEffectMaterial, NSVisualEffectView,
};
use objc2_foundation::NSIndexSet;
use std::collections::BTreeMap;

const SIDEBAR_WIDTH: f64 = 250.0;
const FACT_ROWS: usize = 5;
const ROW_HEIGHT: f64 = 44.0;

pub(super) struct LibraryViews {
    pub(super) window: Retained<NSWindow>,
    pub(super) search: Retained<NSSearchField>,
    pub(super) table: Retained<NSTableView>,
    pub(super) rows: RefCell<Vec<LibraryRow>>,
    /// Set while the table reloads so programmatic selection is not a click.
    pub(super) reloading: Cell<bool>,
    icons: RefCell<BTreeMap<String, Retained<NSImage>>>,
    pub(super) add_app: Retained<NSButton>,
    detail: Retained<NSView>,
    icon: Retained<NSImageView>,
    name: Retained<NSTextField>,
    source: Retained<NSTextField>,
    online_note: Retained<NSTextField>,
    online_icon: Retained<NSImageView>,
    online_shown: Cell<bool>,
    pub(super) play: Retained<NSButton>,
    pub(super) settings: Retained<NSButton>,
    more: Retained<NSPopUpButton>,
    rule: Retained<NSBox>,
    pub(super) note: Retained<NSTextField>,
    fact_keys: Vec<Retained<NSTextField>>,
    fact_values: Vec<Retained<NSTextField>>,
    empty: Retained<NSView>,
    pub(super) empty_title: Retained<NSTextField>,
    empty_body: Retained<NSTextField>,
    empty_action: Retained<NSButton>,
    pub(super) selected_title_id: RefCell<Option<String>>,
    /// A launch or app-request result, kept for the app it describes.
    pub(super) message: RefCell<Option<(Option<String>, String)>>,
    pub(super) primary: RefCell<LibraryPrimary>,
    // Legacy automation selectors still read these detached views.
    pub(super) stack_picker: Retained<NSPopUpButton>,
    pub(super) compatibility_options: Vec<super::GraphicsOptionPicker>,
    pub(super) menus: RefCell<LibraryMenus>,
    pub(super) last_guest_revision: Cell<u64>,
    pub(super) last_launch_result: RefCell<Option<limen_protocol::SteamLaunchResult>>,
    pub(super) last_app_result: RefCell<Option<limen_protocol::AppRequestResult>>,
    pub(super) pending_app_selection: RefCell<Option<String>>,
}

fn label(mtm: MainThreadMarker, text: &str, size: f64, frame: NSRect) -> Retained<NSTextField> {
    let field = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    field.setFont(Some(&NSFont::systemFontOfSize(size)));
    field.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    field.setFrame(frame);
    field
}

fn secondary(field: &NSTextField) {
    field.setTextColor(Some(&NSColor::secondaryLabelColor()));
}

fn top_anchored(view: &NSView, stretch: bool) {
    let mut mask = NSAutoresizingMaskOptions::ViewMinYMargin;
    if stretch {
        mask |= NSAutoresizingMaskOptions::ViewWidthSizable;
    }
    view.setAutoresizingMask(mask);
}

fn fill(view: &NSView) {
    view.setAutoresizingMask(
        NSAutoresizingMaskOptions::ViewWidthSizable | NSAutoresizingMaskOptions::ViewHeightSizable,
    );
}

impl AppDelegate {
    #[cfg(feature = "developer-tools")]
    pub(super) fn check_online_note(&self) -> anyhow::Result<()> {
        use objc2_app_kit::NSAppearanceCustomization;
        let views = self.create_library_window(self.mtm());
        self.show_library_detail(&LibraryDetail {
            id: "steam-440".into(),
            name: "Team Fortress 2".into(),
            source: "Steam".into(),
            facts: Vec::new(),
            primary: LibraryPrimary::Play,
            note: None,
            can_open_settings: true,
        });
        anyhow::ensure!(
            !views.online_note.isHidden() && views.play.isEnabled(),
            "online note blocks Play"
        );
        for (name, appearance) in [
            ("light", "NSAppearanceNameAqua"),
            ("dark", "NSAppearanceNameDarkAqua"),
        ] {
            let look =
                objc2_app_kit::NSAppearance::appearanceNamed(&NSString::from_str(appearance))
                    .ok_or_else(|| anyhow::anyhow!("appearance absent"))?;
            views.window.setAppearance(Some(&look));
            let content = views
                .window
                .contentView()
                .ok_or_else(|| anyhow::anyhow!("Library content absent"))?;
            super::snapshot_native_view(&content, &format!("online-note-{name}"))?;
        }
        Ok(())
    }

    fn library_button(
        &self,
        mtm: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
    ) -> Retained<NSButton> {
        // SAFETY: every Library action is implemented by this retained
        // delegate, which outlives the window.
        unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                mtm,
            )
        }
    }
}

fn symbol(name: &str, description: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )
}

impl AppDelegate {
    #[allow(clippy::too_many_lines)] // One factory owns this native window.
    pub(super) fn create_library_window(&self, mtm: MainThreadMarker) -> &LibraryViews {
        self.ivars().library_views.get_or_init(|| {
            let size = NSSize::new(880.0, 560.0);
            let window = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    NSWindow::alloc(mtm),
                    NSRect::new(NSPoint::ZERO, size),
                    NSWindowStyleMask::Titled
                        | NSWindowStyleMask::Closable
                        | NSWindowStyleMask::Miniaturizable
                        | NSWindowStyleMask::Resizable,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            unsafe { window.setReleasedWhenClosed(false) };
            window.setTitle(&NSString::from_str("Library"));
            window.setContentMinSize(NSSize::new(720.0, 440.0));
            window.center();
            window.setFrameAutosaveName(&NSString::from_str("LimenLibrary"));
            let content = window.contentView().expect("library content");

            // Sidebar: search, the app list and Add App.
            let sidebar = NSVisualEffectView::initWithFrame(
                NSVisualEffectView::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(SIDEBAR_WIDTH, size.height)),
            );
            sidebar.setMaterial(NSVisualEffectMaterial::Sidebar);
            sidebar.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
            sidebar.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
            content.addSubview(&sidebar);
            let search = NSSearchField::initWithFrame(
                NSSearchField::alloc(mtm),
                NSRect::new(
                    NSPoint::new(12.0, size.height - 40.0),
                    NSSize::new(SIDEBAR_WIDTH - 24.0, 28.0),
                ),
            );
            search.setPlaceholderString(Some(&NSString::from_str("Search")));
            search.setSendsSearchStringImmediately(true);
            top_anchored(&search, false);
            // SAFETY: the retained delegate implements filterLibrary:.
            unsafe {
                search.setTarget(Some(self));
                search.setAction(Some(sel!(filterLibrary:)));
            }
            sidebar.addSubview(&search);
            let list_frame = NSRect::new(
                NSPoint::new(0.0, 48.0),
                NSSize::new(SIDEBAR_WIDTH, size.height - 96.0),
            );
            let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), list_frame);
            scroll.setHasVerticalScroller(true);
            scroll.setDrawsBackground(false);
            fill(&scroll);
            let table = NSTableView::initWithFrame(NSTableView::alloc(mtm), list_frame);
            let column = NSTableColumn::initWithIdentifier(
                NSTableColumn::alloc(mtm),
                &NSString::from_str("app"),
            );
            column.setWidth(SIDEBAR_WIDTH - 20.0);
            table.addTableColumn(&column);
            table.setHeaderView(None);
            table.setRowHeight(ROW_HEIGHT);
            table.setStyle(NSTableViewStyle::SourceList);
            table.setAllowsEmptySelection(false);
            // SAFETY: the delegate outlives the table and implements the
            // data-source, delegate and double-click selectors.
            unsafe {
                table.setDataSource(Some(ProtocolObject::from_ref(self)));
                table.setDelegate(Some(ProtocolObject::from_ref(self)));
                table.setTarget(Some(self));
                table.setDoubleAction(Some(sel!(startSelectedGame:)));
            }
            scroll.setDocumentView(Some(&table));
            sidebar.addSubview(&scroll);
            let add_app = self.library_button(mtm, "Add App…", sel!(addLibraryApp:));
            if let Some(image) = symbol("plus", "Add App") {
                add_app.setImage(Some(&image));
                add_app.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageLeading);
            }
            add_app.setBordered(false);
            add_app.setFrame(NSRect::new(
                NSPoint::new(12.0, 12.0),
                NSSize::new(120.0, 24.0),
            ));
            add_app.setAlignment(NSTextAlignment::Left);
            sidebar.addSubview(&add_app);
            let divider = NSBox::initWithFrame(
                NSBox::alloc(mtm),
                NSRect::new(
                    NSPoint::new(SIDEBAR_WIDTH, 0.0),
                    NSSize::new(1.0, size.height),
                ),
            );
            divider.setBoxType(NSBoxType::Separator);
            divider.setAutoresizingMask(NSAutoresizingMaskOptions::ViewHeightSizable);
            content.addSubview(&divider);

            // Detail pane, anchored to the top so resizing only adds room.
            let width = size.width - SIDEBAR_WIDTH - 1.0;
            let area = NSRect::new(
                NSPoint::new(SIDEBAR_WIDTH + 1.0, 0.0),
                NSSize::new(width, size.height),
            );
            let detail = NSView::initWithFrame(NSView::alloc(mtm), area);
            fill(&detail);
            content.addSubview(&detail);
            let top = size.height;
            let icon = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                NSRect::new(NSPoint::new(32.0, top - 128.0), NSSize::new(96.0, 96.0)),
            );
            icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
            top_anchored(&icon, false);
            detail.addSubview(&icon);
            let text_x = 148.0;
            let text_width = width - text_x - 32.0;
            let name = label(
                mtm,
                "",
                26.0,
                NSRect::new(
                    NSPoint::new(text_x, top - 68.0),
                    NSSize::new(text_width, 34.0),
                ),
            );
            name.setFont(Some(&NSFont::boldSystemFontOfSize(26.0)));
            top_anchored(&name, true);
            detail.addSubview(&name);
            let source = label(
                mtm,
                "",
                13.0,
                NSRect::new(
                    NSPoint::new(text_x, top - 90.0),
                    NSSize::new(text_width, 18.0),
                ),
            );
            secondary(&source);
            top_anchored(&source, true);
            detail.addSubview(&source);
            let online_icon = NSImageView::initWithFrame(
                NSImageView::alloc(mtm),
                NSRect::new(NSPoint::new(32.0, top - 158.0), NSSize::new(16.0, 16.0)),
            );
            online_icon.setImage(symbol("info.circle", "Information").as_deref());
            top_anchored(&online_icon, false);
            detail.addSubview(&online_icon);
            let online_note = NSTextField::wrappingLabelWithString(
                &NSString::from_str(limen_app::online_multiplayer::NOTE),
                mtm,
            );
            online_note.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            online_note.setMaximumNumberOfLines(1);
            online_note.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            online_note.setToolTip(Some(&NSString::from_str(
                limen_app::online_multiplayer::NOTE,
            )));
            secondary(&online_note);
            online_note.setFrame(NSRect::new(
                NSPoint::new(56.0, top - 158.0),
                NSSize::new(width - 88.0, 18.0),
            ));
            top_anchored(&online_note, true);
            detail.addSubview(&online_note);
            let play = self.library_button(mtm, "Play", sel!(startSelectedGame:));
            play.setBezelStyle(NSBezelStyle::Push);
            play.setControlSize(NSControlSize::Large);
            play.setKeyEquivalent(&NSString::from_str("\r"));
            play.setFont(Some(&NSFont::boldSystemFontOfSize(15.0)));
            if let Some(image) = symbol("play.fill", "Play") {
                play.setImage(Some(&image));
                play.setImagePosition(objc2_app_kit::NSCellImagePosition::ImageLeading);
            }
            play.setFrame(NSRect::new(
                NSPoint::new(text_x, top - 132.0),
                NSSize::new(132.0, 34.0),
            ));
            top_anchored(&play, false);
            detail.addSubview(&play);
            let settings = self.library_button(mtm, "App Settings…", sel!(showTitleSettings:));
            settings.setControlSize(NSControlSize::Large);
            settings.setFrame(NSRect::new(
                NSPoint::new(text_x + 142.0, top - 132.0),
                NSSize::new(110.0, 34.0),
            ));
            top_anchored(&settings, false);
            detail.addSubview(&settings);
            let more = NSPopUpButton::initWithFrame_pullsDown(
                NSPopUpButton::alloc(mtm),
                NSRect::new(
                    NSPoint::new(text_x + 262.0, top - 130.0),
                    NSSize::new(52.0, 30.0),
                ),
                true,
            );
            more.addItemWithTitle(&NSString::from_str(""));
            if let Some(item) = more.itemAtIndex(0)
                && let Some(image) = symbol("ellipsis", "More")
            {
                item.setImage(Some(&image));
            }
            for (title, action) in [
                ("History…", sel!(showGameHistory:)),
                ("Report a Problem…", sel!(reportGameProblem:)),
                ("Windows Components…", sel!(showDependencies:)),
            ] {
                more.addItemWithTitle(&NSString::from_str(title));
                if let Some(item) = more.lastItem() {
                    // SAFETY: the retained delegate implements each action.
                    unsafe {
                        item.setTarget(Some(self));
                        item.setAction(Some(action));
                    }
                }
            }
            more.setToolTip(Some(&NSString::from_str("More")));
            top_anchored(&more, false);
            detail.addSubview(&more);
            let note = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            note.setFont(Some(&NSFont::systemFontOfSize(12.0)));
            secondary(&note);
            note.setFrame(NSRect::new(
                NSPoint::new(text_x, top - 172.0),
                NSSize::new(text_width, 32.0),
            ));
            top_anchored(&note, true);
            detail.addSubview(&note);
            let rule = NSBox::initWithFrame(
                NSBox::alloc(mtm),
                NSRect::new(
                    NSPoint::new(32.0, top - 188.0),
                    NSSize::new(width - 64.0, 1.0),
                ),
            );
            rule.setBoxType(NSBoxType::Separator);
            top_anchored(&rule, true);
            detail.addSubview(&rule);
            let mut fact_keys = Vec::new();
            let mut fact_values = Vec::new();
            for index in 0..FACT_ROWS {
                #[allow(clippy::cast_precision_loss)]
                let y = top - 222.0 - index as f64 * 26.0;
                let key = label(
                    mtm,
                    "",
                    13.0,
                    NSRect::new(NSPoint::new(32.0, y), NSSize::new(104.0, 18.0)),
                );
                secondary(&key);
                top_anchored(&key, false);
                detail.addSubview(&key);
                let value = label(
                    mtm,
                    "",
                    13.0,
                    NSRect::new(NSPoint::new(text_x, y), NSSize::new(text_width, 18.0)),
                );
                top_anchored(&value, true);
                detail.addSubview(&value);
                fact_keys.push(key);
                fact_values.push(value);
            }

            // Empty and not-ready states replace the detail pane's contents.
            let empty = NSView::initWithFrame(NSView::alloc(mtm), area);
            fill(&empty);
            content.addSubview(&empty);
            let middle = size.height / 2.0;
            let empty_title = label(
                mtm,
                "",
                17.0,
                NSRect::new(
                    NSPoint::new(32.0, middle + 20.0),
                    NSSize::new(width - 64.0, 24.0),
                ),
            );
            empty_title.setFont(Some(&NSFont::boldSystemFontOfSize(17.0)));
            empty_title.setAlignment(NSTextAlignment::Center);
            let empty_body = NSTextField::wrappingLabelWithString(&NSString::from_str(""), mtm);
            empty_body.setAlignment(NSTextAlignment::Center);
            secondary(&empty_body);
            empty_body.setFrame(NSRect::new(
                NSPoint::new(32.0, middle - 22.0),
                NSSize::new(width - 64.0, 36.0),
            ));
            let empty_action = self.library_button(mtm, "", sel!(startVm:));
            empty_action.setControlSize(NSControlSize::Large);
            empty_action.setFrame(NSRect::new(
                NSPoint::new(width / 2.0 - 70.0, middle - 70.0),
                NSSize::new(140.0, 34.0),
            ));
            for view in [&*empty_title, &*empty_body] {
                view.setAutoresizingMask(
                    NSAutoresizingMaskOptions::ViewWidthSizable
                        | NSAutoresizingMaskOptions::ViewMinYMargin
                        | NSAutoresizingMaskOptions::ViewMaxYMargin,
                );
                empty.addSubview(view);
            }
            empty_action.setAutoresizingMask(
                NSAutoresizingMaskOptions::ViewMinXMargin
                    | NSAutoresizingMaskOptions::ViewMaxXMargin
                    | NSAutoresizingMaskOptions::ViewMinYMargin
                    | NSAutoresizingMaskOptions::ViewMaxYMargin,
            );
            empty.addSubview(&empty_action);

            // Legacy actions remain callable for automation, but all visible
            // editing belongs to the per-app sheet.
            let detached = NSView::initWithFrame(NSView::alloc(mtm), NSRect::ZERO);
            let stack_picker =
                self.add_empty_picker(&detached, mtm, "", 0.0, sel!(selectLibraryGraphicsStack:));
            LibraryViews {
                window,
                search,
                table,
                rows: RefCell::new(Vec::new()),
                reloading: Cell::new(false),
                icons: RefCell::new(BTreeMap::new()),
                add_app,
                detail,
                icon,
                name,
                source,
                online_note,
                online_icon,
                online_shown: Cell::new(false),
                play,
                settings,
                more,
                rule,
                note,
                fact_keys,
                fact_values,
                empty,
                empty_title,
                empty_body,
                empty_action,
                selected_title_id: RefCell::new(None),
                message: RefCell::new(None),
                primary: RefCell::new(LibraryPrimary::Unavailable),
                stack_picker,
                compatibility_options: Vec::new(),
                menus: RefCell::new(LibraryMenus::default()),
                last_guest_revision: Cell::new(u64::MAX),
                last_launch_result: RefCell::new(None),
                last_app_result: RefCell::new(None),
                pending_app_selection: RefCell::new(None),
            }
        })
    }

    /// Guest, session and history state the Library combines with its report.
    pub(super) fn library_live(&self) -> LibraryLive<'static> {
        let controller = self.ivars().controller.borrow();
        let running = controller
            .active_session_records()
            .iter()
            .filter_map(|record| {
                record
                    .identity
                    .steam_app_id
                    .map(|appid| format!("steam-{appid}"))
                    .or_else(|| record.route.requested.get("title_id").cloned())
            })
            .collect();
        let guest_ready = controller.owns_process()
            && controller
                .guest_app_inventory()
                .is_some_and(|report| report.app_launch_supported);
        drop(controller);
        let stats =
            limen_app::telemetry_store::TelemetryStore::open(&self.ivars().application_support)
                .and_then(|store| store.sessions())
                .map(|sessions| play_stats(&sessions))
                .unwrap_or_default();
        let detected_apis =
            limen_app::game_settings::observations(&self.ivars().disks.default_disk_path())
                .unwrap_or_default()
                .into_iter()
                .filter(|title| !title.apis.is_empty())
                .map(|title| (title.title_id, title.apis))
                .collect();
        LibraryLive {
            now_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            stats,
            running,
            starting: None,
            detected_apis,
            guest_ready,
            shutting_down: self.ivars().termination_pending.get(),
        }
    }

    pub(super) fn refresh_library_contents(&self) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        views
            .last_guest_revision
            .set(self.ivars().controller.borrow().library_revision());
        let snapshot = match self.library_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!("Library: {error:#}");
                *views.menus.borrow_mut() = LibraryMenus::default();
                views.rows.borrow_mut().clear();
                views.table.reloadData();
                self.show_library_empty(
                    "Couldn’t read your Library",
                    "Try again in a moment. If this keeps happening, choose Help → Report a Problem…",
                    None,
                );
                return;
            }
        };
        self.refresh_library_selection(&snapshot);
    }

    pub(super) fn refresh_library_selection(&self, snapshot: &LibrarySnapshot) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        let starting = self
            .ivars()
            .pending_library_launch
            .borrow()
            .as_ref()
            .map(|intent| intent.title_id.clone());
        let mut live = self.library_live();
        live.starting = starting.as_deref();
        let add_supported = self
            .ivars()
            .controller
            .borrow()
            .guest_app_inventory()
            .is_some_and(|report| report.app_add_supported)
            && !live.shutting_down;
        views.add_app.setEnabled(add_supported);
        views.add_app.setToolTip(
            (!add_supported)
                .then(|| NSString::from_str("Start Limen to add a Windows app."))
                .as_deref(),
        );

        let pending = views.pending_app_selection.borrow().clone();
        if let LibrarySnapshot::Reported(report) = snapshot
            && let Some(id) = pending
            && report.titles.iter().any(|title| title.title_id == id)
        {
            *views.selected_title_id.borrow_mut() = Some(id);
            views.pending_app_selection.borrow_mut().take();
        }
        let search = views.search.stringValue().to_string();
        let rows = library_rows(snapshot, &live, &search);
        let selected = views
            .selected_title_id
            .borrow()
            .clone()
            .filter(|id| rows.iter().any(|row| &row.id == id))
            .or_else(|| rows.first().map(|row| row.id.clone()));
        views.selected_title_id.borrow_mut().clone_from(&selected);
        let menus = LibraryMenus::from_snapshot(snapshot, selected.as_deref());
        views.menus.replace(menus);
        let changed = *views.rows.borrow() != rows;
        if changed {
            views.reloading.set(true);
            views.rows.replace(rows);
            views.table.reloadData();
            views.reloading.set(false);
        }
        let index = selected
            .as_ref()
            .and_then(|id| views.rows.borrow().iter().position(|row| &row.id == id));
        if let Some(index) = index
            && views.table.selectedRow() != isize::try_from(index).unwrap_or(-1)
        {
            views.reloading.set(true);
            views.table.selectRowIndexes_byExtendingSelection(
                &NSIndexSet::indexSetWithIndex(index),
                false,
            );
            views
                .table
                .scrollRowToVisible(isize::try_from(index).unwrap_or(0));
            views.reloading.set(false);
        }

        let title = match snapshot {
            LibrarySnapshot::Reported(report) => selected
                .as_ref()
                .and_then(|id| report.titles.iter().find(|title| &title.title_id == id)),
            LibrarySnapshot::NotReported => None,
        };
        let Some(title) = title else {
            let (heading, body) = library_empty_state(snapshot, &search);
            let action = match snapshot {
                LibrarySnapshot::NotReported
                    if !self.ivars().controller.borrow().owns_process() =>
                {
                    Some(("Start Limen", sel!(startVm:)))
                }
                LibrarySnapshot::Reported(report) if report.titles.is_empty() && add_supported => {
                    Some(("Add App…", sel!(addLibraryApp:)))
                }
                _ => None,
            };
            self.show_library_empty(&heading, &body, action);
            return;
        };
        let mut detail = library_detail(title, &live);
        let mut notes = detail.note.take().into_iter().collect::<Vec<_>>();
        if let Some(status) =
            limen_app::prepared_shaders::status(self.ivars().disks.data_root(), &title.title_id)
        {
            notes.push(status);
        }
        if limen_app::community_compat::improved(self.ivars().disks.data_root(), &title.title_id) {
            notes.push("Runs better since this update.".into());
        }
        detail.note = (!notes.is_empty()).then(|| notes.join("\n"));
        self.show_library_detail(&detail);
    }

    fn show_library_empty(
        &self,
        heading: &str,
        body: &str,
        action: Option<(&str, objc2::runtime::Sel)>,
    ) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        views.detail.setHidden(true);
        views.empty.setHidden(false);
        views
            .empty_title
            .setStringValue(&NSString::from_str(heading));
        views.empty_body.setStringValue(&NSString::from_str(body));
        views.empty_action.setHidden(action.is_none());
        if let Some((title, selector)) = action {
            views.empty_action.setTitle(&NSString::from_str(title));
            // SAFETY: each selector is implemented by this retained delegate.
            unsafe { views.empty_action.setAction(Some(selector)) };
        }
        views.play.setEnabled(false);
        views.settings.setEnabled(false);
        views.primary.replace(LibraryPrimary::Unavailable);
    }

    fn show_library_detail(&self, detail: &LibraryDetail) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        views.empty.setHidden(true);
        views.detail.setHidden(false);
        views.name.setStringValue(&NSString::from_str(&detail.name));
        let online = limen_app::online_multiplayer::unavailable(&detail.id);
        views.online_note.setHidden(!online);
        views.online_icon.setHidden(!online);
        if views.online_shown.replace(online) != online {
            let shift = if online { -66.0 } else { 66.0 };
            for view in [
                &*views.play as &NSView,
                &*views.settings,
                &*views.more,
                &*views.note,
                &*views.rule,
            ] {
                let mut origin = view.frame().origin;
                origin.y += shift;
                view.setFrameOrigin(origin);
            }
            for view in views.fact_keys.iter().chain(&views.fact_values) {
                let mut origin = view.frame().origin;
                origin.y += shift;
                view.setFrameOrigin(origin);
            }
        }
        views
            .source
            .setStringValue(&NSString::from_str(&detail.source));
        views
            .icon
            .setImage(self.library_icon(&detail.id).as_deref());
        views
            .play
            .setTitle(&NSString::from_str(detail.primary.title()));
        views.play.setEnabled(detail.primary.enabled());
        let image = match detail.primary {
            LibraryPrimary::ChooseApp => None,
            LibraryPrimary::Running => symbol("checkmark.circle.fill", "Running"),
            _ => symbol("play.fill", "Play"),
        };
        views.play.setImage(image.as_deref());
        // SAFETY: both selectors are implemented by this retained delegate.
        unsafe {
            views
                .play
                .setAction(Some(if detail.primary == LibraryPrimary::ChooseApp {
                    sel!(addLibraryApp:)
                } else {
                    sel!(startSelectedGame:)
                }));
        }
        views.primary.replace(detail.primary.clone());
        views.settings.setEnabled(detail.can_open_settings);
        views.more.setEnabled(detail.can_open_settings);
        let message = views
            .message
            .borrow()
            .as_ref()
            .filter(|(id, _)| id.as_deref() == Some(detail.id.as_str()))
            .map(|(_, text)| text.clone());
        views.note.setStringValue(&NSString::from_str(
            message.as_deref().or(detail.note.as_deref()).unwrap_or(""),
        ));
        views.rule.setHidden(detail.facts.is_empty());
        for (index, (key, value)) in views.fact_keys.iter().zip(&views.fact_values).enumerate() {
            let fact = detail.facts.get(index);
            key.setStringValue(&NSString::from_str(fact.map_or("", |f| f.0)));
            value.setStringValue(&NSString::from_str(fact.map_or("", |f| f.1.as_str())));
        }
        self.show_library_rating();
    }

    /// Show the pending session rating under the selected game's facts, or
    /// remove it when another game is selected or the rating is done.
    pub(super) fn show_library_rating(&self) {
        let Some(views) = self.ivars().library_views.get() else {
            return;
        };
        let selected = views.selected_title_id.borrow().clone();
        let panel = self.ivars().rating_panel.borrow();
        let wanted = panel
            .as_ref()
            .filter(|p| !views.detail.isHidden() && selected.is_some() && p.title_id() == selected);
        let Some(panel) = wanted else {
            if let Some(panel) = panel.as_ref()
                && let Some(view) = panel.view.borrow_mut().take()
            {
                view.removeFromSuperview();
            }
            return;
        };
        if panel.view.borrow().is_some() {
            return;
        }
        let card = super::telemetry_ui::rating_view(self.mtm(), &panel.name, Some(self));
        let below = views
            .fact_keys
            .last()
            .map_or(views.rule.frame().origin.y, |key| key.frame().origin.y);
        let size = card.frame().size;
        card.setFrameOrigin(NSPoint::new(16.0, below - size.height - 16.0));
        top_anchored(&card, false);
        views.detail.addSubview(&card);
        panel.view.replace(Some(card));
    }

    /// Show a result for the selected app until another app is selected.
    pub(super) fn set_library_message(&self, message: &str) {
        if let Some(views) = self.ivars().library_views.get() {
            let id = views.selected_title_id.borrow().clone();
            views.message.replace(Some((id, message.to_owned())));
            views.note.setStringValue(&NSString::from_str(message));
        }
    }

    /// The app's icon exported by the guest, or Limen's icon.
    pub(super) fn library_icon(&self, id: &str) -> Option<Retained<NSImage>> {
        let views = self.ivars().library_views.get()?;
        if let Some(image) = views.icons.borrow().get(id) {
            return Some(image.clone());
        }
        // Windows programs' icons arrive on the control share
        // (limen-title-routes); Steam games' icons on the logs share, where
        // limen-agent exports them.
        let disk = self.ivars().disks.default_disk_path();
        let directories = [
            limen_app::vm_service::guest_control_dir(&disk).join("title-icons"),
            limen_app::vm_service::game_logs_dir(&disk).join("title-icons"),
        ];
        let candidates = directories.iter().flat_map(|directory| {
            ["png", "ico", "jpg"]
                .iter()
                .map(move |extension| directory.join(format!("{id}.{extension}")))
        });
        let exported = candidates.into_iter().find_map(|path| {
            std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.file_type().is_file() && m.len() <= 4 * 1024 * 1024)
                .then(|| {
                    NSImage::initWithContentsOfFile(
                        NSImage::alloc(),
                        &NSString::from_str(&path.to_string_lossy()),
                    )
                })
                .flatten()
        });
        let image = exported.or_else(|| {
            let catalogue = self.ivars().resources.graphics_catalogue();
            let dir = catalogue.parent().and_then(Path::parent)?;
            NSImage::initWithContentsOfFile(
                NSImage::alloc(),
                &NSString::from_str(&dir.join("Limen.icns").to_string_lossy()),
            )
        })?;
        views
            .icons
            .borrow_mut()
            .insert(id.to_owned(), image.clone());
        Some(image)
    }

    /// One sidebar row: icon, name and a short status line.
    pub(super) fn library_row_view(&self, row: &LibraryRow, width: f64) -> Retained<NSView> {
        let mtm = self.mtm();
        let view = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(width, ROW_HEIGHT)),
        );
        let icon = NSImageView::initWithFrame(
            NSImageView::alloc(mtm),
            NSRect::new(NSPoint::new(6.0, 7.0), NSSize::new(30.0, 30.0)),
        );
        icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
        icon.setImage(self.library_icon(&row.id).as_deref());
        view.addSubview(&icon);
        let name = label(
            mtm,
            &row.name,
            13.0,
            NSRect::new(NSPoint::new(44.0, 21.0), NSSize::new(width - 50.0, 17.0)),
        );
        name.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, unsafe {
            objc2_app_kit::NSFontWeightMedium
        })));
        name.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        view.addSubview(&name);
        let status = label(
            mtm,
            &row.status,
            11.0,
            NSRect::new(NSPoint::new(44.0, 5.0), NSSize::new(width - 50.0, 15.0)),
        );
        secondary(&status);
        status.setAutoresizingMask(NSAutoresizingMaskOptions::ViewWidthSizable);
        view.addSubview(&status);
        view
    }
}
