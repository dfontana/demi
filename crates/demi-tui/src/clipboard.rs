//! The TUI owns the local clipboard. Keep arboard alive while the app is open:
//! on X11 the selection owner may need to serve a later paste.
pub(crate) trait TextClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String>;
}

#[derive(Default)]
pub(crate) struct SystemClipboard(Option<arboard::Clipboard>);

impl TextClipboard for SystemClipboard {
    fn set_text(&mut self, text: String) -> Result<(), String> {
        if self.0.is_none() {
            self.0 = Some(arboard::Clipboard::new().map_err(|error| error.to_string())?);
        }
        self.0
            .as_mut()
            .unwrap()
            .set_text(text)
            .map_err(|error| error.to_string())
    }
}
