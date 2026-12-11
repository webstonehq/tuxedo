//! XDG Base Directory resolution shared between `config`, `theme`, the
//! background capture server's pidfile, and vdir sync state.

use std::path::PathBuf;
use std::sync::Mutex;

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

/// Resolve the XDG base cache directory (`$XDG_CACHE_HOME`, default
/// `$HOME/.cache`).
pub fn cache_home() -> Option<PathBuf> {
    base_dir("XDG_CACHE_HOME", &[".cache"])
}

/// Per the XDG Base Directory Spec, `var` MUST be an absolute path; relative
/// values are ignored. We warn so users debugging path resolution can see
/// why their relative override didn't take effect — once per variable per
/// process, so repeated lookups while the TUI owns the screen don't keep
/// scribbling over it. An unset, empty or relative `HOME` yields `None`
/// rather than a cwd-relative path.
fn base_dir(var: &str, fallback: &[&str]) -> Option<PathBuf> {
    resolve(
        var,
        std::env::var_os(var),
        std::env::var_os("HOME"),
        fallback,
        warn_once,
    )
}

/// `warn(name, path)` is called for each ignored non-empty relative value:
/// the override `var` and/or `HOME`.
fn resolve(
    var: &str,
    value: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    fallback: &[&str],
    mut warn: impl FnMut(&str, &std::path::Path),
) -> Option<PathBuf> {
    if let Some(v) = value
        && !v.is_empty()
    {
        let p = PathBuf::from(v);
        if p.is_absolute() {
            return Some(p);
        }
        warn(var, &p);
    }
    let mut home = PathBuf::from(home?);
    if !home.is_absolute() {
        // An empty `HOME` means "unset"; only a real relative value warns.
        if !home.as_os_str().is_empty() {
            warn("HOME", &home);
        }
        return None;
    }
    home.extend(fallback);
    Some(home)
}

fn warn_once(var: &str, p: &std::path::Path) {
    static WARNED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut warned = WARNED.lock().unwrap_or_else(|e| e.into_inner());
    if warned.iter().any(|w| w == var) {
        return;
    }
    warned.push(var.to_owned());
    eprintln!(
        "tuxedo: ignoring non-absolute {var}={:?} (per XDG spec)",
        p.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs_home() -> PathBuf {
        std::env::temp_dir().join("h")
    }

    #[test]
    fn empty_unset_or_relative_home_is_none() {
        let none = |_: &str, _: &std::path::Path| {};
        assert_eq!(resolve("V", None, Some("".into()), &[".cache"], none), None);
        assert_eq!(resolve("V", None, None, &[".cache"], none), None);
        assert_eq!(
            resolve("V", Some("rel".into()), Some("".into()), &[".cache"], none),
            None
        );
        let h = abs_home();
        assert_eq!(
            resolve("V", None, Some(h.clone().into()), &[".cache"], none),
            Some(h.join(".cache"))
        );
    }

    #[test]
    fn relative_home_warns_named_home() {
        let mut warned = Vec::new();
        let got = resolve("V", None, Some("h".into()), &[".cache"], |n, p| {
            warned.push((n.to_owned(), p.to_path_buf()))
        });
        assert_eq!(got, None);
        assert_eq!(warned, vec![("HOME".to_owned(), PathBuf::from("h"))]);
    }

    #[test]
    fn relative_override_warns_and_falls_back() {
        let mut warned = Vec::new();
        let h = abs_home();
        let got = resolve(
            "V",
            Some("rel".into()),
            Some(h.clone().into()),
            &[".c"],
            |n, _| warned.push(n.to_owned()),
        );
        assert_eq!(warned, vec!["V".to_owned()]);
        assert_eq!(got, Some(h.join(".c")));
    }

    #[cfg(unix)]
    #[test]
    fn unix_literal_home() {
        let got = resolve("V", None, Some("/h".into()), &[".c"], |_, _| {});
        assert_eq!(got, Some(PathBuf::from("/h/.c")));
    }

    #[cfg(windows)]
    #[test]
    fn windows_literal_home() {
        let got = resolve("V", None, Some("C:\\h".into()), &[".c"], |_, _| {});
        assert_eq!(got, Some(PathBuf::from("C:\\h\\.c")));
    }
}
