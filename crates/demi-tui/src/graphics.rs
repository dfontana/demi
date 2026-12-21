//! Keep the terminal's images in step with the transcript's placeholder
//! rows. The terminal path owns capability negotiation and reply framing.

use std::collections::HashSet;
use std::io::{self, Write};
use std::sync::Arc;

use demi_render::Kitty;
use demi_render::graphics::{Placement, delete, transmit};

/// The cell size in pixels, from the terminal's window size (0 if unknown).
pub(crate) fn kitty_cells() -> Kitty {
    match crossterm::terminal::window_size() {
        Ok(w) if w.columns > 0 && w.rows > 0 => Kitty {
            cell_width: w.width / w.columns,
            cell_height: w.height / w.rows,
        },
        _ => Kitty::default(),
    }
}

/// What the terminal holds: images transmitted since the screen was last
/// entered. The transcript's placeholder rows refer to them by id.
#[derive(Default)]
pub(crate) struct Images {
    sent: HashSet<u32>,
    /// The screen was cleared: delete whatever survived, then send again.
    purge: bool,
}

impl Images {
    /// Transmits the visible images the terminal doesn't have yet, and
    /// deletes those no row of the layout (`live`) refers to any more (a
    /// resize re-fits images under new ids; another agent's transcript has
    /// its own). Call before the rows that use them are flushed.
    pub(crate) fn sync(
        &mut self,
        visible: &[Arc<Placement>],
        live: Option<&HashSet<u32>>,
        out: &mut impl Write,
    ) -> io::Result<()> {
        if std::mem::take(&mut self.purge) {
            for id in self.sent.drain() {
                out.write_all(&delete(id))?;
            }
        }
        if let Some(live) = live {
            let stale: Vec<u32> = self.sent.difference(live).copied().collect();
            for id in stale {
                out.write_all(&delete(id))?;
                self.sent.remove(&id);
            }
        }
        for p in visible {
            if self.sent.insert(p.id) {
                out.write_all(&transmit(p))?;
            }
        }
        Ok(())
    }

    /// The screen was re-entered (attach, `$EDITOR`) or cleared (resize):
    /// kitty may have dropped the images, so the next sync deletes any that
    /// survived and sends the visible ones again.
    pub(crate) fn forget(&mut self) {
        self.purge = true;
    }
}
