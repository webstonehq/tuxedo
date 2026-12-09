//! XDG Base Directory resolution shared between `config`, `theme`, the
//! background capture server's pidfile, and vdir sync state.

use std::path::PathBuf;

/// Resolve the XDG base config directory (`$XDG_CONFIG_HOME`, default
/// `$HOME/.config`).
pub fn config_home() -> Option<PathBuf> {
    base_dir("XDG_CONFIG_HOME", &[".config"])
}

/// Resolve the XDG base state directory (`$XDG_STATE_HOME`, default
/// `$HOME/.local/state`).
pub fn state_home() -> Option<PathBuf> {
    base_dir("XDG_STATE_HOME", &[".local", "state"])
}

/// Per the XDG Base Directory Spec, `var` MUST be an absolute path; relative
/// values are ignored. We warn so users debugging path resolution can see
/// why their relative override didn't take effect.
fn base_dir(var: &str, fallback: &[&str]) -> Option<PathBuf> {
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
    let mut home = PathBuf::from(std::env::var_os("HOME")?);
    home.extend(fallback);
    Some(home)
}
