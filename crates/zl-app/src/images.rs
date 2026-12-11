//! Images: avatars and stickers (by CDN URL, through the server's `/api/img`), message
//! thumbnails (`/api/media`), the full-screen viewer, and decoding off the UI thread.

use std::path::{Path, PathBuf};
use std::time::Duration;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use zl_client_core::zl_proto::{MediaInfo, MediaKind, MediaState, Message, MessageBody};

use crate::{on_ui, util, with_app, App};

pub(crate) const THUMB_MAX: u32 = 560;
pub(crate) const VIEWER_MAX: u32 = 2048;

pub(crate) type Decoded = (SharedPixelBuffer<Rgba8Pixel>, u32, u32);

impl App {
    /// The image at `url` if it is loaded; otherwise start loading it (rows refresh when done).
    pub(crate) fn img(&mut self, url: &str, max: u32) -> Option<Image> {
        if url.is_empty() {
            return None;
        }
        if let Some(i) = self.images.get(url) {
            return Some(i.clone());
        }
        if self.images_failed.contains(url) || !self.images_loading.insert(url.to_string()) {
            return None;
        }
        let c = self.client.clone()?;
        let slots = self.image_slots.clone();
        let u = url.to_string();
        self.rt.spawn(async move {
            let _slot = slots.acquire_owned().await;
            let decoded = match c.image(&u).await {
                Ok(p) => tokio::task::spawn_blocking(move || decode_file(&p, max)).await.ok().flatten(),
                Err(_) => None,
            };
            on_ui(move |a| {
                a.images_loading.remove(&u);
                match decoded {
                    Some((buf, _, _)) => {
                        a.images.insert(u, Image::from_rgba8(buf));
                        a.schedule_refresh();
                    }
                    None => {
                        a.images_failed.insert(u);
                    }
                }
            });
        });
        None
    }

    /// Coalesce row rebuilds after a burst of images arrives.
    pub(crate) fn schedule_refresh(&mut self) {
        if self.refresh_pending {
            return;
        }
        self.refresh_pending = true;
        slint::Timer::single_shot(Duration::from_millis(120), || {
            with_app(|a| {
                a.refresh_pending = false;
                a.refresh_my_avatar();
                a.rebuild_threads();
                a.refresh_header();
                if a.current.is_some() {
                    a.rebuild_messages();
                }
                a.refresh_visible_panels();
            })
        });
    }

    pub(crate) fn request_thumb(&mut self, m: &Message) {
        let MessageBody::Media { items, .. } = &m.body else { return };
        let Some(info) = items.first() else { return };
        if !matches!(info.kind, MediaKind::Photo | MediaKind::Video | MediaKind::Gif) || info.thumb != MediaState::Ready {
            return;
        }
        if self.thumbs.contains_key(&m.id) || !self.thumbs_loading.insert(m.id.clone()) {
            return;
        }
        let Some(c) = self.client.clone() else { return };
        let id = m.id.clone();
        self.rt.spawn(async move {
            let decoded = match c.media(&id, "thumb").await {
                Ok(path) => tokio::task::spawn_blocking(move || decode_file(&path, THUMB_MAX)).await.ok().flatten(),
                Err(_) => None,
            };
            on_ui(move |a| {
                a.thumbs_loading.remove(&id);
                if let Some((buf, w, h)) = decoded {
                    a.thumbs.insert(id.clone(), (Image::from_rgba8(buf), w, h));
                    a.update_message(&id, |_| {});
                }
            });
        });
    }

    // -- viewer ---------------------------------------------------------------------------

    /// Show a photo full screen: the thumbnail at once, the original when downloaded.
    pub(crate) fn open_viewer(&mut self, m: &Message, original: Option<MediaInfo>) {
        self.viewer_msg = Some(m.id.clone());
        let thumb = self.thumbs.get(&m.id).map(|t| t.0.clone());
        self.ui.set_viewer_has_image(thumb.is_some());
        self.ui.set_viewer_image(thumb.unwrap_or_default());
        let caption = match &m.body {
            MessageBody::Media { caption, .. } if !caption.starts_with('[') => caption.clone(),
            _ => String::new(),
        };
        self.ui.set_viewer_caption(format!("{} · {}", m.sender_name, util::clock(m.ts_ms)).into());
        if !caption.is_empty() {
            self.ui.set_viewer_caption(caption.into());
        }
        self.ui.set_viewer_open(true);
        if crate::tg::is_tg(&m.id) {
            return self.tg_viewer_original(m.id.clone());
        }
        let (Some(_), Some(c)) = (original, self.client.clone()) else { return };
        let id = m.id.clone();
        self.rt.spawn(async move {
            let decoded = match c.media(&id, "original").await {
                Ok(path) => tokio::task::spawn_blocking(move || decode_file(&path, VIEWER_MAX)).await.ok().flatten(),
                Err(_) => None,
            };
            on_ui(move |a| {
                if a.viewer_msg.as_deref() != Some(id.as_str()) {
                    return;
                }
                match decoded {
                    Some((buf, _, _)) => {
                        a.ui.set_viewer_image(Image::from_rgba8(buf));
                        a.ui.set_viewer_has_image(true);
                    }
                    None if !a.ui.get_viewer_has_image() => a.toast("Không mở được ảnh".into()),
                    None => {}
                }
            });
        });
    }

    pub(crate) fn close_viewer(&mut self) {
        self.viewer_msg = None;
        self.ui.set_viewer_open(false);
        self.ui.set_viewer_image(Image::default());
        self.ui.invoke_refocus();
    }

    pub(crate) fn save_viewer(&mut self) {
        let Some(id) = self.viewer_msg.clone() else { return };
        self.save_media(&id);
    }

    pub(crate) fn save_media(&mut self, id: &str) {
        let Some(m) = self.messages.iter().find(|m| m.id == id).cloned() else { return };
        let MessageBody::Media { items, .. } = &m.body else { return };
        let Some(info) = items.first().cloned() else { return };
        if info.original != MediaState::Ready {
            self.open_when_ready.remove(id);
            self.toast("Bản gốc chưa có trên server; đang yêu cầu tải…".into());
            self.fire(zl_client_core::zl_proto::Command::FetchMediaNow { media_id: id.to_string() }, "Không yêu cầu tải được");
            return;
        }
        self.save_or_open(id.to_string(), info, false);
    }
}

/// Decode an image file and shrink it to fit `max`×`max`.
pub(crate) fn decode_file(path: &Path, max: u32) -> Option<Decoded> {
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let img = if img.width() > max || img.height() > max { img.thumbnail(max, max) } else { img };
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some((SharedPixelBuffer::clone_from_slice(rgba.as_raw(), w, h), w, h))
}

/// Square-ish preview for the gallery grid.
pub(crate) fn decode_preview(path: PathBuf) -> Option<Decoded> {
    decode_file(&path, 240)
}
