// SPDX-License-Identifier: GPL-2.0-only
//! Headless Rust core library for NekoDrop (zero UI/WPF dependency).

pub mod airdrop_engine;
pub mod daemon;
pub mod firmware;
pub mod history;
pub mod identity;
pub mod l10n;
pub mod media_and_folders;
pub mod modules;
pub mod networking;
pub mod persistence;
pub mod plugin_host;
pub mod plugin_runtime;
pub mod protocols;
pub mod runtime;
pub mod sandbox;
pub mod sandbox_host;
pub mod service_link;
pub mod settings;
pub mod store;
pub mod system;
pub mod theme;
pub mod transfers;
mod transport;
pub mod updater;
