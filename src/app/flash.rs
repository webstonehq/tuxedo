use std::time::Instant;

use super::App;
use super::types::FLASH_TTL;

#[derive(Debug, Default, Clone)]
pub struct Flash {
    current: Option<(String, Instant)>,
}

impl Flash {
    pub fn set(&mut self, msg: impl Into<String>) {
        self.current = Some((msg.into(), Instant::now()));
    }

    pub fn clear(&mut self) {
        self.current = None;
    }

    pub fn active(&self) -> Option<&str> {
        self.current
            .as_ref()
            .filter(|(_, t)| t.elapsed() < FLASH_TTL)
            .map(|(m, _)| m.as_str())
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.current.as_ref().map(|(_, t)| *t + FLASH_TTL)
    }

    pub fn should_clear(&self) -> bool {
        self.current
            .as_ref()
            .map(|(_, t)| t.elapsed() >= FLASH_TTL)
            .unwrap_or(false)
    }
}

impl App {
    pub fn flash(&mut self, msg: impl Into<String>) {
        self.flash_state.set(msg);
    }

    /// Flash a failed store operation as `"{action}: {e}"`, except a hook
    /// veto, which reads `blocked by hook: <reason>` on its own.
    pub fn flash_store_error(&mut self, action: &str, e: crate::core::StoreError) {
        self.flash(store_error_message(action, e));
    }

    pub fn clear_flash(&mut self) {
        self.flash_state.clear();
    }

    pub fn flash_active(&self) -> Option<&str> {
        self.flash_state.active()
    }

    pub fn flash_deadline(&self) -> Option<Instant> {
        self.flash_state.deadline()
    }

    pub fn flash_should_clear(&self) -> bool {
        self.flash_state.should_clear()
    }
}

/// The [`App::flash_store_error`] wording, for callers that add to it.
pub(crate) fn store_error_message(action: &str, e: crate::core::StoreError) -> String {
    match e {
        crate::core::StoreError::Vetoed(_) => e.to_string(),
        e => format!("{action}: {e}"),
    }
}
