//! blowcart: your whole RomM library in ES-DE.

pub mod cache;
pub mod cli;
pub mod config;
pub mod doctor;
pub mod error;
pub mod esde;
pub mod fetch;
pub mod fsutil;
pub mod launch;
pub mod layout;
pub mod manifest;
pub mod placeholder;
pub mod play;
pub mod progress;
pub mod recover;
pub mod retroarch;
pub mod romm;
pub mod state;
pub mod swap;
pub mod sync;
pub mod ui;
pub mod unzip;

/// The application name. Every path and user-facing string that needs it uses this.
pub const APP: &str = "blowcart";
