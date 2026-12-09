//! XDG Base Directory resolution shared between `config`, `theme`, and the
//! vdir sync state.

use std::path::PathBuf;

/// Resolve the XDG base config directory. Per the XDG Base Directory Spec,
/// `XDG_CONFIG_HOME` MUST be an absolute path; relative values are ignored.
/// We warn once so users debugging path resolution can see why their relative
/// override didn't take effect.
pub fn config_home() -> Option<PathBuf> {
    base_dir("XDG_CONFIG_HOME", ".config")
}

/// Resolve the XDG base state directory (`$XDG_STATE_HOME`, else
/// `~/.local/state`), with the same absolute-path rule as [`config_home`].
pub fn state_home() -> Option<PathBuf> {
    base_dir("XDG_STATE_HOME", ".local/state")
}

fn base_dir(var: &str, home_fallback: &str) -> Option<PathBuf> {
    if let Some(v) = std::env::var_os(var)
        && !v.is_empty()
    {
        let p = PathBuf::from(&v);
        if p.is_absolute() {
            return Some(p);
        }
        eprintln!(
            "tuxedo: ignoring non-absolute {var}={:?} (per XDG spec)",
            p.display()
        );
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(home_fallback))
}
