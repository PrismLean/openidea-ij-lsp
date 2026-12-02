//! The two settings the plugin itself owns.
//!
//! Everything else — port, region, heap, KMP import, licence — belongs to
//! `ij-lsp` and is edited through its control plane, so this page stays small on
//! purpose: one key can only live in one file, or the IDE and the proxy end up
//! disagreeing about which value is in force.

use openidea_plugin::host;

/// Where `ij-lsp` and its server live. Empty means `~/.openidea-ij-lsp`.
pub const APP_DIR: &str = "ijLsp.appDir";
/// Whether to bring the control plane up as the IDE starts.
pub const AUTO_START: &str = "ijLsp.autoStart";

pub fn auto_start() -> bool {
    host::setting_bool(AUTO_START).unwrap_or(true)
}
