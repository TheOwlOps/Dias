//! `$DIAS_HOME` resolution for this crate.
//!
//! Exact copy of the logic in dias-core's `server::state::dias_home_dir`
//! (trim `DIAS_HOME`, ignore empty, else `dirs::home_dir()/.dias`). The
//! duplication is deliberate: this crate must not depend on dias-core
//! (that would be a Cargo cycle), and `plugin_registry::plugins_dir`
//! already sets the in-tree precedent for a self-contained copy.

use std::path::PathBuf;

/// `$DIAS_HOME`, else `~/.dias`. Touches no files.
pub(crate) fn dias_home_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("DIAS_HOME") {
        let dir = dir.trim();
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    dirs::home_dir()
        .map(|h| h.join(".dias"))
        .unwrap_or_else(|| PathBuf::from(".dias"))
}
