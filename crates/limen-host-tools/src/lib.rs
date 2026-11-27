//! Host helper process contract shared by the Limen app.
//!
//! [`env`] builds every helper command with an allowlisted environment instead
//! of the app's inherited one. [`debugfs`] parses offline filesystem tool output
//! from guest-written disks with explicit size, count and depth bounds.

pub mod debugfs;
pub mod env;
