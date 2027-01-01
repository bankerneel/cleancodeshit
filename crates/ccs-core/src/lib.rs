//! Shared core for Clean Code Shit 2.0.
//!
//! Includes the typed catalog and filesystem adapters for named entries
//! below a pinned home or profile.

#![deny(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod cache_layout;
pub mod catalog;
pub mod elevated_delete;
mod live;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod process;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod projects;
mod protected;
pub mod run;
mod scan;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
mod tool;
pub mod trusted_accounts;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod unix_fs;
pub mod volume;
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
mod walker;
#[cfg(windows)]
pub mod windows_fs;

pub use catalog::{
    ActionId, BUILTIN_CATALOG, Catalog, CatalogError, Platform, Reference, Risk, RootKey,
    SCHEMA_VERSION, Source, Target, WindowsItem, WindowsStatus,
};
pub use volume::{VolumeSpace, home_volume_space};
