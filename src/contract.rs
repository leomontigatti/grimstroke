//! The frames of docs/contract.md that grimstroke sends to the product.

use serde::{Deserialize, Serialize};

/// The longest text handed over; docs/contract.md § `message`.
pub const MAX_TEXT_CHARS: usize = 65_536;

/// The whole state of the link; docs/contract.md § Status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename = "status")]
pub struct Status {
    pub whatsapp: WhatsApp,
    pub reason: Option<String>,
    pub link_id: Option<String>,
    pub receive: Option<bool>,
    pub phone: Option<String>,
    /// Always null until the product can start a link.
    pub qr: Option<()>,
    pub history_progress: Option<u32>,
    pub agent_version: &'static str,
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsApp {
    Unlinked,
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
}

impl Item {
    pub fn set_chat_id(&mut self, id: &str) {
        match self {
            Item::Message { message, .. }
            | Item::Edit { message, .. }
            | Item::Delete { message, .. }
            | Item::Reaction { message, .. } => message.chat_id = id.into(),
            Item::Chat { chat_id, .. } | Item::Receipt { chat_id, .. } => *chat_id = id.into(),
        }
    }
}
