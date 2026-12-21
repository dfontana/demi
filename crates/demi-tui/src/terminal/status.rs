//! OSC 7501 feature detection is optional in the spec; use it here to keep
//! passive status silent on paths without evidence. It is not a display ACK.
use std::io::{self, Write};
use std::time::{Duration, Instant};

pub(super) const QUERY_WAIT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct StatusPath {
    until: Option<Instant>,
    answer: Option<bool>,
    published: bool,
}

impl StatusPath {
    pub(crate) fn query(&mut self, out: &mut impl Write, now: Instant) -> io::Result<()> {
        self.answer = None;
        self.until = Some(now + QUERY_WAIT);
        out.write_all(b"\x1b]7501;?\x1b\\")
    }

    pub(crate) fn primary_da(&mut self) {
        self.until = None;
    }

    pub(crate) fn supported(&self) -> bool {
        self.answer == Some(true)
    }

    pub(super) fn answer(&self) -> Option<bool> {
        self.answer
    }

    pub(crate) fn reply(&mut self, body: &[u8], now: Instant) {
        if !self.until.is_some_and(|end| now < end) || body.len() > 1024 {
            return;
        }
        let Some(payload) = body
            .strip_prefix(b"7501;")
            .and_then(|p| std::str::from_utf8(p).ok())
        else {
            return;
        };
        let mut pairs = payload.split(':');
        if pairs.next() != Some("?") {
            return;
        }
        // No lists means all original states and kinds, per OSC 7501.
        for pair in pairs {
            let Some((key, values)) = pair.split_once('=') else {
                return;
            };
            let required: &[&str] = match key {
                "states" => &["working", "blocked", "error", "done"],
                "kinds" => &["question", "permission"],
                _ => continue,
            };
            if !required
                .iter()
                .all(|item| values.split(',').any(|v| v == *item))
            {
                self.until = None;
                self.answer = Some(false);
                return;
            }
        }
        self.until = None;
        self.answer = Some(true);
    }

    pub(crate) fn update(
        &mut self,
        out: &mut impl Write,
        frame: &[u8],
        active: bool,
    ) -> io::Result<()> {
        if self.supported() {
            out.write_all(frame)?;
            out.flush()?;
            self.published = active;
        }
        Ok(())
    }

    pub(crate) fn release(&mut self, out: &mut impl Write) -> io::Result<()> {
        if std::mem::take(self).published {
            out.write_all(b"\x1b]7501;state=clear:id=demi\x1b\\")?;
            out.flush()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_is_scoped_and_clear_only_removes_our_record() {
        let now = Instant::now();
        let mut path = StatusPath::default();
        let mut wire = Vec::new();
        path.query(&mut wire, now).unwrap();
        path.primary_da();
        path.reply(b"7501;?", now);
        assert!(!path.supported());
        path.query(&mut wire, now).unwrap();
        path.reply(b"7501;?:states=idle,working", now);
        assert!(!path.supported());
        path.query(&mut wire, now).unwrap();
        path.reply(b"7501;?", now + Duration::from_secs(2));
        assert!(!path.supported());
        path.query(&mut wire, now).unwrap();
        path.reply(b"7501;?:states=working,blocked,done,error:other=ok", now);
        assert!(path.supported());
        path.update(&mut wire, b"working", true).unwrap();
        wire.clear();
        path.release(&mut wire).unwrap();
        path.release(&mut wire).unwrap();
        assert_eq!(wire, b"\x1b]7501;state=clear:id=demi\x1b\\");
        assert!(!path.supported());
    }
}
