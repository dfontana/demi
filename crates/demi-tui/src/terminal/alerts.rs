//! OSC 99 on one negotiated terminal path. See Kitty's desktop-notifications
//! protocol: the query is `p=?`; the reply advertises payload types and occasions.
//! No terminal reads, flushes, or background output originate here.
use std::io::{self, Write};
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use demi_protocol::daemon::{TUI_ALERT_TEXT_BYTES, TuiAlert};

use crate::{AlertFeed, OpenAlertFeed, operation_id};

pub(super) const QUERY_WAIT: Duration = Duration::from_millis(500);
const MAX_REPLY_BYTES: usize = 2048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Support {
    NotChecked,
    AmbiguousRoute,
    Unverified,
    MissingBody,
    MissingUnfocused,
    Supported,
}

struct Query {
    id: String,
    deadline: Instant,
}

#[derive(Default)]
pub(crate) struct Alerts {
    open: Option<OpenAlertFeed>,
    feed: Option<AlertFeed>,
    query: Option<Query>,
    support: Option<Support>,
}

impl Alerts {
    pub(crate) fn new(open: Option<OpenAlertFeed>) -> Self {
        Self {
            open,
            ..Self::default()
        }
    }

    pub(crate) fn support(&self) -> Support {
        self.support.unwrap_or(Support::NotChecked)
    }

    pub(crate) fn acquire(
        &mut self,
        out: &mut impl Write,
        route_allowed: bool,
        now: Instant,
    ) -> io::Result<()> {
        self.release();
        if !route_allowed {
            self.support = Some(Support::AmbiguousRoute);
            return Ok(());
        }
        let Ok(id) = operation_id::new_id() else {
            return Ok(());
        };
        write!(out, "\x1b]99;i={id}:p=?;\x1b\\")?;
        self.query = Some(Query {
            id,
            deadline: now + QUERY_WAIT,
        });
        self.support = Some(Support::Unverified);
        Ok(())
    }

    /// The decoder owns framing. Input here excludes the OSC prefix and terminator.
    pub(crate) fn reply(&mut self, osc_body: &[u8], now: Instant) {
        let Some(query) = &self.query else { return };
        if now >= query.deadline {
            self.query = None;
            return;
        }
        if let Some(support) = capability(osc_body, &query.id) {
            self.query = None;
            self.support = Some(support);
        }
    }

    /// Call after draining the ordinary feed. Hold off if this tick has not
    /// caught up, so a lagged/disconnected feed cannot make a stale alert live.
    pub(crate) fn reconcile(
        &mut self,
        connected: bool,
        caught_up: bool,
        out: &mut impl Write,
    ) -> io::Result<()> {
        self.reconcile_at(connected, caught_up, out, crate::app::monotonic_ms)
    }

    fn reconcile_at(
        &mut self,
        connected: bool,
        caught_up: bool,
        out: &mut impl Write,
        now: impl FnOnce() -> Option<u64>,
    ) -> io::Result<()> {
        if !connected || self.support() != Support::Supported {
            self.feed = None;
        } else if caught_up {
            if self.feed.is_none() {
                self.feed = self.open.as_ref().map(|open| open());
            }
            match self.feed.as_mut().map(|feed| feed()) {
                Some(Ok(alert)) => {
                    if now().is_some_and(|now| alert.is_fresh(now)) {
                        encode(out, &alert)?;
                    }
                }
                // A separately disconnected feed can be replaced for future
                // notifications. Never retry a previous delivery.
                Some(Err(TryRecvError::Disconnected)) => self.disconnect(),
                Some(Err(TryRecvError::Empty)) | None => {}
            }
        }
        Ok(())
    }

    /// Ordinary daemon link lost or replaced. Keep only the current terminal
    /// capability, never the subscriber from the previous daemon link.
    pub(crate) fn disconnect(&mut self) {
        self.feed = None;
    }

    /// The caller releases before handoff, destruction, or exit, then
    /// negotiates a fresh path after reacquisition.
    pub(crate) fn release(&mut self) {
        self.disconnect();
        self.support = None;
        self.query = None;
    }
}

fn capability(bytes: &[u8], id: &str) -> Option<Support> {
    if bytes.len() > MAX_REPLY_BYTES || bytes.iter().any(|b| !b.is_ascii_graphic()) {
        return None;
    }
    let (meta, values) = std::str::from_utf8(bytes)
        .ok()?
        .strip_prefix("99;")?
        .split_once(';')?;
    let mut same_id = false;
    let mut query = false;
    for pair in meta.split(':') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "i" if v == id && !same_id => same_id = true,
            "p" if v == "?" && !query => query = true,
            "i" | "p" => return None,
            _ => {}
        }
    }
    if !same_id || !query {
        return None;
    }
    let mut types = None;
    let mut occasions = None;
    for pair in values.split(':') {
        let (k, v) = pair.split_once('=')?;
        let list = match k {
            "p" => &mut types,
            "o" => &mut occasions,
            _ => continue,
        };
        if list.replace(v).is_some() || v.contains('=') || v.split(',').any(str::is_empty) {
            return None;
        }
    }
    let types = types?;
    if !types.split(',').any(|kind| kind == "title") {
        return None;
    }
    if !types.split(',').any(|kind| kind == "body") {
        return Some(Support::MissingBody);
    }
    // An older terminal may ignore o= and thus show the alert unconditionally.
    if !occasions.is_some_and(|list| list.split(',').any(|when| when == "unfocused")) {
        return Some(Support::MissingUnfocused);
    }
    Some(Support::Supported)
}

fn encode(out: &mut impl Write, alert: &TuiAlert) -> io::Result<()> {
    let title = TuiAlert::plain_text(&alert.title, TUI_ALERT_TEXT_BYTES);
    let body = TuiAlert::plain_text(&alert.body, TUI_ALERT_TEXT_BYTES);
    if title.trim().is_empty() || body.trim().is_empty() {
        return Ok(());
    }
    let Ok(id) = operation_id::new_id() else {
        return Ok(());
    };
    let title = STANDARD.encode(title);
    let body = STANDARD.encode(body);
    // Match both parts by a fresh ID. Base64 text, no markup, buttons, report,
    // click/focus action, close callbacks, or OSC 9 fallback. f is app name.
    // The terminal decides keyboard focus at receipt, not Demi at selection.
    let frames = format!(
        "\x1b]99;i={id}:o=unfocused:a=-focus:f=ZGVtaQ==:p=title:d=0:e=1;{title}\x1b\\\
         \x1b]99;i={id}:o=unfocused:a=-focus:p=body:d=1:e=1;{body}\x1b\\"
    );
    out.write_all(frames.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::mpsc;

    // Kitty v0.51.0, notifications.py: DesktopIntegration.query_response (macOS).
    const RESPONSE: &str = concat!(
        "a=focus,report:o=always,unfocused,invisible:u=0,1,2:",
        "p=title,body,?,close,icon,alive,buttons:w=1:",
        "s=system,silent,error,info,question,warn,warning"
    );

    fn queried(alerts: &mut Alerts, now: Instant) -> String {
        let mut out = Vec::new();
        alerts.acquire(&mut out, true, now).unwrap();
        let out = std::str::from_utf8(&out).unwrap();
        out.strip_prefix("\x1b]99;i=")
            .unwrap()
            .strip_suffix(":p=?;\x1b\\")
            .unwrap()
            .into()
    }

    fn answer(alerts: &mut Alerts, id: &str, now: Instant) {
        alerts.reply(format!("99;i={id}:p=?;{RESPONSE}").as_bytes(), now);
    }

    #[test]
    fn support_requires_current_well_formed_reply_and_both_payload_types() {
        let mut alerts = Alerts::default();
        let now = Instant::now();
        let id = queried(&mut alerts, now);
        answer(&mut alerts, "uncorrelated", now);
        alerts.reply(
            format!("99;i={id}:p=?;p=title,body:p=title").as_bytes(),
            now,
        );
        alerts.reply(format!("99;i={id}:p=?;p=title,body\x07").as_bytes(), now);
        assert_eq!(alerts.support(), Support::Unverified);
        answer(&mut alerts, &id, now + QUERY_WAIT);
        assert_eq!(alerts.support(), Support::Unverified);
        let current = queried(&mut alerts, now);
        answer(&mut alerts, &id, now);
        assert_eq!(alerts.support(), Support::Unverified);
        alerts.reply(format!("99;p=?:i={current};p=title").as_bytes(), now);
        assert_eq!(alerts.support(), Support::MissingBody);
        answer(&mut alerts, &current, now);
        assert_eq!(alerts.support(), Support::MissingBody, "already resolved");
        let mut out = Vec::new();
        alerts.acquire(&mut out, false, now).unwrap();
        assert!(out.is_empty());
        assert_eq!(alerts.support(), Support::AmbiguousRoute);
    }

    #[test]
    fn never_subscribe_without_explicit_unfocused_support() {
        let mut alerts = Alerts::new(Some(Box::new(|| panic!("unexpected subscription"))));
        let now = Instant::now();
        for (values, expected) in [
            ("p=title,body", Support::MissingUnfocused),
            ("o=always,invisible:p=title,body", Support::MissingUnfocused),
            ("p=title,body:o=not-unfocused", Support::MissingUnfocused),
            ("p=title:o=unfocused", Support::MissingBody),
            ("p=title,body:o=always:o=unfocused", Support::Unverified),
            ("p=title,body:o=unfocused:o=always", Support::Unverified),
            ("p=title,body:o=unfocused,", Support::Unverified),
        ] {
            let id = queried(&mut alerts, now);
            alerts.reply(format!("99;i={id}:p=?;{values}").as_bytes(), now);
            assert_eq!(alerts.support(), expected, "{values}");
            alerts.reconcile(true, true, &mut io::sink()).unwrap();
        }
    }

    #[test]
    fn only_live_negotiated_feeds_emit_fresh_safe_text() {
        let opens = Rc::new(Cell::new(0));
        let reader = opens.clone();
        let (senders, subscriptions) = mpsc::channel();
        let mut alerts = Alerts::new(Some(Box::new(move || {
            reader.set(reader.get() + 1);
            let (tx, rx) = mpsc::channel();
            senders.send(tx).unwrap();
            Box::new(move || rx.try_recv())
        })));
        let now = Instant::now();
        let mut out = Vec::new();
        let current = queried(&mut alerts, now);
        alerts
            .reconcile_at(true, true, &mut out, || Some(800))
            .unwrap();
        assert_eq!(opens.get(), 0);
        answer(&mut alerts, &current, now);
        alerts
            .reconcile_at(true, false, &mut out, || Some(800))
            .unwrap();
        assert_eq!(opens.get(), 0, "not caught up yet");
        alerts
            .reconcile_at(true, true, &mut out, || Some(800))
            .unwrap();
        let original = subscriptions.try_recv().unwrap();
        let alert = TuiAlert {
            title: "Age\x07nt".into(),
            body: "Ready\x1b\u{202e}♫".into(),
            offered_monotonic_ms: 800,
        };
        original.send(alert.clone()).unwrap();
        alerts
            .reconcile_at(true, true, &mut out, || Some(1800))
            .unwrap();
        assert!(out.is_empty(), "expired bytes are not rendered");
        original.send(alert.clone()).unwrap();
        alerts
            .reconcile_at(false, true, &mut out, || Some(800))
            .unwrap();
        assert!(
            original.send(alert.clone()).is_err(),
            "disconnect drops the feed"
        );
        assert!(out.is_empty());
        alerts
            .reconcile_at(true, true, &mut out, || Some(801))
            .unwrap();
        let closed = subscriptions.try_recv().unwrap();
        drop(closed);
        alerts
            .reconcile_at(true, true, &mut out, || Some(801))
            .unwrap();
        alerts
            .reconcile_at(true, true, &mut out, || Some(801))
            .unwrap();
        let reconnected = subscriptions
            .try_recv()
            .expect("replace independently closed feed");
        assert!(out.is_empty(), "no replay on a fresh alert subscription");
        reconnected.send(alert.clone()).unwrap();
        alerts
            .reconcile_at(true, true, &mut out, || Some(801))
            .unwrap();
        let out = std::str::from_utf8(&out).unwrap();
        let mut frames = out.split_terminator("\x1b\\");
        let (title_meta, title) = frames
            .next()
            .unwrap()
            .strip_prefix("\x1b]99;")
            .unwrap()
            .split_once(';')
            .unwrap();
        let (body_meta, body) = frames
            .next()
            .unwrap()
            .strip_prefix("\x1b]99;")
            .unwrap()
            .split_once(';')
            .unwrap();
        assert_eq!(title_meta.split(':').next(), body_meta.split(':').next());
        assert!(title_meta.ends_with(":o=unfocused:a=-focus:f=ZGVtaQ==:p=title:d=0:e=1"));
        assert!(body_meta.ends_with(":o=unfocused:a=-focus:p=body:d=1:e=1"));
        assert_eq!(STANDARD.decode(title).unwrap(), b"Agent");
        assert_eq!(STANDARD.decode(body).unwrap(), "Ready♫".as_bytes());
        assert!(frames.next().is_none());
        alerts.release();
        assert!(reconnected.send(alert).is_err(), "handoff drops the feed");
        answer(&mut alerts, &current, now);
        assert_eq!(alerts.support(), Support::NotChecked);
    }
}
