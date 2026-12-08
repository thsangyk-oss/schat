//! What the call engine (`call`, `media`) needs from its host UI.
//!
//! With `gui` these are the desktop app's own types. With only `voip` (a headless embedder such
//! as zl-sv's server) they are small stand-ins: events go to a plain channel, there is no egui
//! context to repaint, no local video preview, and audio comes from `media::set_external_audio`.


pub use headless::*;

mod headless {
    /// The subset of the desktop app's events that the call engine sends.
    #[derive(Debug)]
    pub enum GuiEvent {
        /// "ringing", "calling", "connected", "free".
        CallStateChanged(String),
        IncomingCall { call_id: i64, caller_id: String, caller_name: String, is_video: bool, is_group: bool },
        CallRejected { code: i64, reason: String },
        StatusUpdate(String),
        MessageSent { client_message_id: String, thread_id: String, text: String, msg_id: String },
        /// Decoded remote/local video frames (unused without a GUI).
        StickerImageReady { key: String, image: egui::ColorImage },
        StickerImageFailed { key: String, permanent: bool },
    }

    /// Engine → host channel.
    #[derive(Clone)]
    pub struct GuiTx {
        tx: std::sync::mpsc::Sender<GuiEvent>,
    }

    impl GuiTx {
        pub fn new(tx: std::sync::mpsc::Sender<GuiEvent>) -> Self {
            Self { tx }
        }

        #[allow(clippy::result_large_err)]
        pub fn send(&self, ev: GuiEvent) -> Result<(), std::sync::mpsc::SendError<GuiEvent>> {
            self.tx.send(ev)
        }
    }

    /// Stand-ins for the egui types the engine touches.
    pub mod egui {
        #[derive(Clone, Default, Debug)]
        pub struct Context;

        impl Context {
            pub fn request_repaint(&self) {}
        }

        #[derive(Debug)]
        pub struct ColorImage;

        impl ColorImage {
            pub fn from_rgba_unmultiplied(_size: [usize; 2], _rgba: &[u8]) -> Self {
                ColorImage
            }
        }
    }

    /// The desktop app's last-resort local audio loop; nothing to open without a sound card.
    pub struct AudioHandle;

    impl AudioHandle {
        pub fn start() -> anyhow::Result<Self> {
            anyhow::bail!("không có thiết bị âm thanh cục bộ")
        }
    }
}
