//! The frames of docs/contract.md.

use serde::{Deserialize, Serialize};

/// The longest text handed over; docs/contract.md § `message`.
pub const MAX_TEXT_CHARS: usize = 65_536;

/// The largest file, either way; docs/contract.md § Media.
pub const MAX_FILE: u64 = 64 * 1024 * 1024;

/// The whole state of the link; docs/contract.md § Status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "status")]
pub struct Status {
    pub whatsapp: WhatsApp,
    pub reason: Option<String>,
    pub link_id: Option<String>,
    pub receive: Option<bool>,
    pub phone: Option<String>,
    pub qr: Option<Qr>,
    pub history_progress: Option<u32>,
    pub agent_version: &'static str,
    /// Whether WhatsApp is connected, whatever the product is told: a link that is
    /// ending still needs it.
    #[serde(skip)]
    pub online: bool,
}

/// What the phone scans to link.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Qr {
    pub code: String,
    pub expires_at: i64,
}

/// Whoever has the code can link: it never reaches a log.
impl std::fmt::Debug for Qr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Qr")
    }
}

impl Default for Status {
    fn default() -> Self {
        Self {
            whatsapp: WhatsApp::Unlinked,
            reason: None,
            link_id: None,
            receive: None,
            phone: None,
            qr: None,
            history_progress: None,
            agent_version: env!("CARGO_PKG_VERSION"),
            online: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsApp {
    Unlinked,
    Linking,
    Connecting,
    Connected,
    Unlinking,
    Stopped,
}

/// Names a message: ids alone are not unique across chats and senders.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MessageRef {
    pub chat_id: String,
    pub from_me: bool,
    pub message_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Media {
    /// SHA-256 of the decrypted file, lowercase hex.
    pub media_id: String,
    pub mime: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Content {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    Image {
        media: Media,
        text: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    Document {
        media: Media,
        file_name: String,
        text: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    Voice {
        media: Media,
        seconds: u32,
    },
    Unsupported {
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiptStatus {
    Delivered,
    Read,
    Played,
}

/// A `send` frame, once its `link_id` is known to be this link's.
#[derive(Debug, Clone, Deserialize)]
pub struct Send {
    pub chat_id: String,
    pub message_id: String,
    #[serde(flatten)]
    pub content: Content,
}

/// The answer to a `send`, and final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SendStatus {
    Sent,
    Failed {
        error: SendError,
        /// WhatsApp's own, when it rejected the message.
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    Unknown,
}

impl SendStatus {
    pub fn failed(error: SendError) -> Self {
        Self::Failed { error, code: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SendError {
    UnknownChat,
    Invalid,
    MediaUnavailable,
    StaleLink,
    NotSent,
    Rejected,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename = "send_result")]
pub struct SendResult<'a> {
    pub message_id: &'a str,
    #[serde(flatten)]
    pub status: SendStatus,
    pub at: i64,
}

/// A `read` frame, and the `read_done` that answers it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Read {
    #[serde(rename = "type")]
    pub frame: String,
    pub link_id: String,
    pub chat_id: String,
    pub message_ids: Vec<String>,
}

/// One entry of a `handover` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    Chat {
        chat_id: String,
        phone: Option<String>,
        name: Option<String>,
        /// Other ids now known to be this contact.
        replaces: Vec<String>,
    },
    Message {
        #[serde(flatten)]
        message: MessageRef,
        at: i64,
        history: bool,
        #[serde(flatten)]
        content: Content,
    },
    Edit {
        #[serde(flatten)]
        message: MessageRef,
        at: i64,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        truncated: bool,
    },
    Delete {
        #[serde(flatten)]
        message: MessageRef,
        at: i64,
    },
    Reaction {
        #[serde(flatten)]
        message: MessageRef,
        by_me: bool,
        at: i64,
        emoji: Option<String>,
    },
    Receipt {
        chat_id: String,
        message_ids: Vec<String>,
        status: ReceiptStatus,
        at: i64,
    },
    MediaUnavailable {
        media_id: String,
        reason: Unavailable,
    },
}

/// Why a file never comes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unavailable {
    Expired,
    TooLarge,
    Refused,
    Failed,
}

impl Item {
    /// The file a message carries.
    pub fn media(&self) -> Option<&Media> {
        let Item::Message { content, .. } = self else {
            return None;
        };
        match content {
            Content::Image { media, .. }
            | Content::Document { media, .. }
            | Content::Voice { media, .. } => Some(media),
            Content::Text { .. } | Content::Unsupported { .. } => None,
        }
    }

    pub fn set_chat_id(&mut self, id: &str) {
        match self {
            Item::Message { message, .. }
            | Item::Edit { message, .. }
            | Item::Delete { message, .. }
            | Item::Reaction { message, .. } => message.chat_id = id.into(),
            Item::Chat { chat_id, .. } | Item::Receipt { chat_id, .. } => *chat_id = id.into(),
            Item::MediaUnavailable { .. } => {}
        }
    }
}
