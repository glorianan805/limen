//! Application-controller services shared by the native `Limen` binary.

pub mod app_health;
pub mod app_updates;
mod archive_preflight;
mod archive_tool;
pub mod bundle_resources;
pub mod dependency_model;
pub mod desktop_geometry;
pub mod developer_access;
pub mod disk_recovery;
pub mod disk_recovery_service;
pub mod disk_store;
pub mod guest_controls;
pub mod home_state;
pub mod library_model;
pub mod library_presentation;
pub mod linux_games;
pub mod machine_storage;
mod metadata_undo;
pub mod prepared_shaders;
mod private_storage;
pub mod qualification_persistence;
pub mod rating_prompt;
pub mod runtime_migration;
pub mod runtime_store;
mod seed_index;
mod session_log;
pub mod settings_model;
mod settings_resources;
pub mod setup_control;
mod shader_activity;
pub mod shader_hygiene;
#[cfg(unix)]
pub mod single_instance;
mod storage_capacity;
pub use storage_capacity::{
    DiskUnit, disk_gib_from, disk_size_in, disk_size_label, human_bytes, largest_disk_gib,
    memory_label,
};
pub mod cold_compilation;
pub mod community_compat;
pub mod community_events;
pub mod community_insights;
pub mod game_crashes;
pub mod game_settings;
pub mod online_multiplayer;
mod service_download;
mod storage_retention;
pub mod telemetry;
mod telemetry_present;
pub mod telemetry_presentation;
pub mod telemetry_runtime;
pub mod telemetry_store;
mod telemetry_upload;
#[cfg(any(test, feature = "developer-tools"))]
pub mod test_runtime_setup;
pub mod title_recommendations;
pub mod title_routes;
pub mod vm_controller;
mod vm_output;
mod vm_process;
pub mod vm_service;
