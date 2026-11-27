//! `AppKit` actions for the optional Linux Games controls.
use super::{
    AppDelegate, DefinedClass, LinuxGamesWorker, NSString, SetupControl, SetupProgress,
    TryRecvError, sync_channel, thread,
};
use limen_app::linux_games::{LinuxGames, Requirement, Version};

impl AppDelegate {
    pub(super) fn refresh_linux_games(&self) {
        let linux = LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
        let installed = linux.installed().unwrap_or(false);
        let busy = self.ivars().linux_games_worker.borrow().is_some();
        let requirement = Requirement::read(&self.ivars().resources.linux_games_requirement()).ok();
        if let Some(views) = self.ivars().settings_views.get() {
            let preferences = &views.preferences;
            let title = self
                .ivars()
                .linux_games_worker
                .borrow()
                .as_ref()
                .map_or_else(
                    || {
                        if installed {
                            "Remove".into()
                        } else {
                            "Download".into()
                        }
                    },
                    |worker| match worker.control.progress() {
                        SetupProgress::Downloading { received, total } => {
                            format!("{}%", received.saturating_mul(100) / total.max(1))
                        }
                        _ => "…".into(),
                    },
                );
            preferences
                .linux_games_button
                .setTitle(&NSString::from_str(&title));
            preferences.linux_games_button.setEnabled(
                !busy
                    && if installed {
                        self.vm_is_inactive()
                    } else {
                        requirement.is_some()
                    },
            );
            preferences
                .linux_games_button
                .setToolTip(Some(&NSString::from_str(if installed {
                    limen_app::linux_games::DESCRIPTION
                } else {
                    limen_app::linux_games::DOWNLOAD_HINT
                })));
            preferences
                .linux_games_size
                .setStringValue(&NSString::from_str(&requirement.map_or_else(
                    String::new,
                    |req| {
                        limen_app::human_bytes(if installed {
                            req.installed_bytes
                        } else {
                            req.download_bytes
                        })
                    },
                )));
        }
        if let Some(views) = self.ivars().title_settings_views.get() {
            views.version_download.setToolTip(Some(&NSString::from_str(
                limen_app::linux_games::DOWNLOAD_HINT,
            )));
            views
                .version_download
                .setEnabled(!busy && requirement_available(self));
        }
    }

    pub(super) fn start_linux_games_download(&self) {
        if self.ivars().linux_games_worker.borrow().is_some() {
            return;
        }
        let requirement = match Requirement::read(&self.ivars().resources.linux_games_requirement())
        {
            Ok(requirement) => requirement,
            Err(error) => {
                eprintln!("Linux Games requirement: {error:#}");
                return;
            }
        };
        let linux = LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
        let control = SetupControl::default();
        let worker_control = control.clone();
        let (sender, receiver) = sync_channel(1);
        // Keep the requested titles if the player closes or changes sheets
        // while the shared package downloads. A later Windows choice removes
        // its title from this queue.
        let pending_titles =
            self.ivars()
                .title_settings_views
                .get()
                .map_or_else(Vec::new, |views| {
                    if views.version_pending.get() {
                        vec![views.title_id.borrow().clone()]
                    } else {
                        Vec::new()
                    }
                });
        *self.ivars().linux_games_worker.borrow_mut() = Some(LinuxGamesWorker {
            receiver,
            control,
            pending_titles,
        });
        thread::spawn(move || {
            let _ = sender.send(
                linux
                    .install(&requirement, &worker_control)
                    .map_err(|e| format!("{e:#}")),
            );
        });
        self.refresh_linux_games();
    }

    pub(super) fn poll_linux_games(&self) {
        if !self.ivars().linux_games_checked.replace(true) {
            let linux = LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
            if let (Ok(state), Ok(requirement)) = (
                linux.state(),
                Requirement::read(&self.ivars().resources.linux_games_requirement()),
            ) && (state
                .installed
                .as_deref()
                .is_some_and(|hash| hash != requirement.sha256)
                || linux.has_partial_download(&requirement).unwrap_or(false))
            {
                self.start_linux_games_download();
            }
        }
        let result = self
            .ivars()
            .linux_games_worker
            .borrow()
            .as_ref()
            .and_then(|worker| match worker.receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("Linux Games worker ended".into())),
            });
        if let Some(result) = result {
            let worker = self.ivars().linux_games_worker.borrow_mut().take();
            self.ivars().linux_games_pruned.set(false);
            if let Err(error) = result {
                eprintln!("Linux Games installation: {error}");
            } else if let Some(worker) = worker {
                let linux = LinuxGames::for_disk(&self.ivars().disks.default_disk_path());
                for title in worker.pending_titles {
                    if let Err(error) = linux.select(&title, Version::Linux) {
                        eprintln!("Linux Games title selection: {error:#}");
                    }
                }
                if let Some(views) = self.ivars().title_settings_views.get() {
                    views.version_pending.set(false);
                }
            }
            let _ = self.refresh_title_settings();
        }
        if !self.vm_is_inactive() {
            self.ivars().linux_games_pruned.set(false);
        } else if self.ivars().linux_games_worker.borrow().is_none()
            && !self.ivars().linux_games_pruned.replace(true)
            && let Err(error) =
                LinuxGames::for_disk(&self.ivars().disks.default_disk_path()).prune_versions(true)
        {
            eprintln!("Linux Games version cleanup: {error:#}");
        }
        self.refresh_linux_games();
    }
}

fn requirement_available(delegate: &AppDelegate) -> bool {
    delegate
        .ivars()
        .resources
        .linux_games_requirement()
        .is_file()
}

#[cfg(feature = "developer-tools")]
pub(super) fn check_offscreen(delegate: &AppDelegate) -> anyhow::Result<()> {
    use super::{sel, snapshot_native_view};
    use objc2::MainThreadOnly;
    use objc2_app_kit::{
        NSAppearance, NSAppearanceCustomization, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
    };
    let disk = delegate.ivars().disks.default_disk_path();
    let settings = limen_app::vm_service::guest_settings_dir(&disk);
    let logs = disk.with_file_name("game-logs");
    std::fs::create_dir_all(&logs)?;
    std::fs::write(
        logs.join("steam-builds.json"),
        br#"{"schema_version":1,"linux":["380840"]}"#,
    )?;
    let views = delegate.create_title_settings_window(delegate.mtm());
    *views.title_id.borrow_mut() = "steam-380840".into();
    delegate.set_title_settings_name("Teeworlds");
    views.version_pending.set(false);
    delegate.refresh_title_settings()?;
    anyhow::ensure!(
        !views.version_row.isHidden() && views.version.indexOfSelectedItem() == 0,
        "Linux-capable title lost its Windows default"
    );
    for (name, appearance) in [
        ("light", unsafe { NSAppearanceNameAqua }),
        ("dark", unsafe { NSAppearanceNameDarkAqua }),
    ] {
        let appearance = NSAppearance::appearanceNamed(appearance).expect("system appearance");
        views.content.setAppearance(Some(&appearance));
        let storage = delegate
            .ivars()
            .settings_views
            .get()
            .expect("Settings factory");
        storage
            .preferences
            .linux_games_group
            .setAppearance(Some(&appearance));
        views.version.selectItemAtIndex(1);
        delegate.select_title_version(sel!(selectTitleVersion:), &views.window);
        anyhow::ensure!(
            views.version_pending.get() && !views.version_download_row.isHidden(),
            "missing-package inline Download is hidden"
        );
        delegate.refresh_linux_games();
        snapshot_native_view(&views.content, &format!("linux-games-download-{name}"))?;
        snapshot_native_view(
            &storage.preferences.linux_games_group,
            &format!("linux-games-storage-download-{name}"),
        )?;
        // UI fixture only: real install/integrity and clone checks are separate.
        let root = settings.join(format!("linux-games/versions/{}", "a".repeat(64)));
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("graphics_provider.json"), b"{}")?;
        std::fs::write(
            settings.join("linux-games.json"),
            serde_json::to_vec(&serde_json::json!({
                "schema_version":1, "generation":"b".repeat(32), "installed":"a".repeat(64), "versions":{"380840":"linux"}
            }))?,
        )?;
        views.version_pending.set(false);
        delegate.refresh_title_settings()?;
        delegate.refresh_linux_games();
        anyhow::ensure!(
            views.version.indexOfSelectedItem() == 1 && views.version_download_row.isHidden(),
            "installed Linux version is not selected"
        );
        snapshot_native_view(&views.content, &format!("linux-games-installed-{name}"))?;
        snapshot_native_view(
            &storage.preferences.linux_games_group,
            &format!("linux-games-storage-remove-{name}"),
        )?;
        LinuxGames::for_disk(&disk).remove(true)?;
    }
    *views.title_id.borrow_mut() = "steam-230410".into();
    delegate.refresh_title_settings()?;
    anyhow::ensure!(
        views.version_row.isHidden(),
        "Windows-only title offers Linux"
    );
    Ok(())
}
