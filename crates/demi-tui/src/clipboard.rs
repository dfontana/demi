//! Test-only receipt sink for deterministic selection and editor fixtures.
//! Production clipboard transactions always go through the attached path.

pub(crate) trait TextClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String>;
}
