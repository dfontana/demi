//! One detached cache writer per TUI, including canceled or timed-out calls.
//! The input loop never waits for image decoding, a filesystem or a socket.
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use demi_protocol::attachment::{
    AttachmentBatch, AttachmentBeginParams, AttachmentFile, AttachmentRef, AttachmentWriteParams,
    MAX_CHUNK_BYTES, MAX_FILE_BYTES, ProjectAttachmentBeginParams,
};
use image::{ImageFormat, ImageReader};
use ratatui::style::{Color, Style};
use ratatui::text::Span;

use super::ImportTarget;
use crate::app::{OperationError, ReceiptTransport};
use crate::terminal::drop::DropFile;

pub(super) type Result<T> = std::result::Result<T, &'static str>;

pub(super) struct Committed {
    pub refs: Vec<AttachmentRef>,
    pub preview: Option<Preview>,
}

pub(super) struct Preview {
    pub dimensions: String,
    pub pixels: Vec<Span<'static>>,
}

/// Never pass clipboard bytes to a renderer or the harness. Decode at most
/// one bounded thumbnail per batch and retain only a single row of cells.
fn preview(bytes: &[u8], expected: Option<ImageFormat>) -> Option<Preview> {
    let format = image::guess_format(bytes).ok()?;
    if !matches!(format, ImageFormat::Png | ImageFormat::Jpeg)
        || expected.is_some_and(|wanted| wanted != format)
        || bytes.len() as u64 > MAX_FILE_BYTES
    {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;
    use image::ImageDecoder;
    let (w, h) = decoder.dimensions();
    if w == 0
        || h == 0
        || u64::from(w) * u64::from(h) > 16_000_000
        || decoder.total_bytes() > 64 * 1024 * 1024
    {
        return None;
    }
    let image = image::DynamicImage::from_decoder(decoder).ok()?;
    let small = image.thumbnail_exact(8, 2).to_rgb8();
    let pixel = |x, y| {
        let [r, g, b] = small.get_pixel(x, y).0;
        Color::Rgb(r, g, b)
    };
    Some(Preview {
        dimensions: format!("{w}×{h}"),
        pixels: (0..8)
            .map(|x| Span::styled("▀", Style::new().fg(pixel(x, 0)).bg(pixel(x, 1))))
            .collect(),
    })
}

pub(super) struct Job {
    pub target: ImportTarget,
    pub deadline: Instant,
    pub done: mpsc::Receiver<Result<Committed>>,
    pub accepted: mpsc::SyncSender<()>,
    cancel: Arc<AtomicBool>,
    copied: Arc<AtomicU64>,
    total: u64,
}

impl Job {
    pub fn start(
        transport: Arc<dyn ReceiptTransport>,
        target: ImportTarget,
        files: Vec<DropFile>,
        expected: Option<ImageFormat>,
        deadline: Instant,
    ) -> Result<Self> {
        let (tx, done) = mpsc::sync_channel(1);
        let (accepted, ack) = mpsc::sync_channel(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let copied = Arc::new(AtomicU64::new(0));
        let job = Self {
            target: target.clone(),
            deadline,
            done,
            accepted,
            cancel: cancel.clone(),
            copied: copied.clone(),
            total: files.iter().map(|f| f.bytes.len() as u64).sum(),
        };
        std::thread::Builder::new()
            .name("demi-import".into())
            .spawn(move || {
                let check = || {
                    if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                        Err("Copy canceled or timed out")
                    } else {
                        Ok(())
                    }
                };
                let result = stage(
                    transport.as_ref(),
                    &target,
                    &files,
                    expected,
                    &copied,
                    check,
                );
                match result {
                    Ok((receipt, batch)) => {
                        // The daemon may have committed while the owner changed
                        // recipients. Only an actual append keeps the copy.
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if check().is_err()
                            || tx.send(Ok(receipt)).is_err()
                            || ack
                                .recv_timeout(remaining + Duration::from_secs(1))
                                .is_err()
                        {
                            let _ = transport.attachment_cancel(batch);
                        }
                    }
                    Err(reason) => {
                        let _ = tx.send(Err(reason));
                    }
                }
            })
            .map_err(|_| "Could not start file copy")?;
        Ok(job)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn canceled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    pub fn status(&self) -> super::ImportUpdate {
        super::ImportUpdate::Copying {
            copied_bytes: self
                .copied
                .load(Ordering::Relaxed)
                .min(self.total.saturating_sub(1)),
            verified_total_bytes: std::num::NonZeroU64::new(self.total),
        }
    }

    pub fn percent(&self) -> Option<u8> {
        // The terminal completed all byte streams; this measures the separate
        // cache copy. Don't show 100% until the atomic commit is acknowledged.
        (self.total > 0)
            .then(|| ((self.copied.load(Ordering::Relaxed) * 100 / self.total).min(99)) as u8)
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn reason(error: OperationError) -> &'static str {
    match error {
        OperationError::NotAttempted(_) => "Attachment cache unavailable",
        OperationError::Refused(_) => "Cache refused copy · check access and space",
        OperationError::Unconfirmed(_) => "Cache copy unconfirmed · no files attached",
    }
}

fn stage(
    transport: &dyn ReceiptTransport,
    target: &ImportTarget,
    files: &[DropFile],
    expected: Option<ImageFormat>,
    copied: &AtomicU64,
    check: impl Fn() -> Result<()>,
) -> Result<(Committed, AttachmentBatch)> {
    check()?;
    let preview = files.last().and_then(|file| preview(&file.bytes, expected));
    if expected.is_some() && preview.is_none() {
        return Err("Invalid or oversized clipboard image");
    }
    check()?;
    let labels = files
        .iter()
        .map(|f| AttachmentFile {
            name: f.name.clone(),
        })
        .collect();
    let batch = match target {
        ImportTarget::Chat(target) => transport.attachment_begin(AttachmentBeginParams {
            draft: target.draft.clone(),
            writer_launch: target.writer_launch,
            conversation_generation: target.conversation_generation,
            files: labels,
        }),
        ImportTarget::Project { draft, .. } => {
            transport.project_attachment_begin(ProjectAttachmentBeginParams {
                draft: draft.clone(),
                files: labels,
            })
        }
    }
    .map_err(reason)?;
    let result = (|| {
        for (file, source) in files.iter().enumerate() {
            for chunk in source.bytes.chunks(MAX_CHUNK_BYTES) {
                check()?;
                transport
                    .attachment_write(AttachmentWriteParams {
                        import_id: batch.import_id.clone(),
                        file: file as u8,
                        data: STANDARD.encode(chunk),
                    })
                    .map_err(reason)?;
                copied.fetch_add(chunk.len() as u64, Ordering::Relaxed);
            }
        }
        check()?;
        let refs = transport.attachment_commit(batch.clone()).map_err(reason)?;
        if refs.len() != files.len()
            || refs
                .iter()
                .zip(files)
                .any(|(r, file)| r.bytes != file.bytes.len() as u64)
        {
            return Err("Incomplete cache receipt · no files attached");
        }
        Ok(Committed { refs, preview })
    })();
    match result {
        Ok(committed) => Ok((committed, batch)),
        Err(reason) => {
            let _ = transport.attachment_cancel(batch);
            Err(reason)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_image_is_bounded_and_matches_its_claimed_type() {
        let mut cursor = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(10, 6)
            .write_to(&mut cursor, ImageFormat::Png)
            .unwrap();
        let bytes = cursor.into_inner();
        let valid = preview(&bytes, Some(ImageFormat::Png)).unwrap();
        assert_eq!(valid.dimensions, "10×6");
        assert_eq!(valid.pixels.len(), 8);
        assert!(preview(&bytes, Some(ImageFormat::Jpeg)).is_none());
        assert!(preview(&bytes[..20], Some(ImageFormat::Png)).is_none());
        assert!(preview(b"file:///not-an-image", Some(ImageFormat::Png)).is_none());
        let mut large = Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(8193, 1)
            .write_to(&mut large, ImageFormat::Png)
            .unwrap();
        assert!(preview(large.get_ref(), None).is_none());
    }
}
