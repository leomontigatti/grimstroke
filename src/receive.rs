//! What receive mode hands over: pure mappings from WhatsApp's messages, history
//! and receipts to the contract's items (docs/contract.md). Anything but a
//! one-to-one chat maps to nothing.

use crate::contract::{Content, Item, MAX_TEXT_CHARS, Media, MessageRef, ReceiptStatus};
use std::collections::HashSet;
use whatsapp_rust::prelude::*;
use whatsapp_rust::proto_helpers::MessageExt;
use whatsapp_rust::types::events::{DecryptFailMode, Receipt};
use whatsapp_rust::types::message::{MessageCategory, MessageInfo};
use whatsapp_rust::types::presence::ReceiptType;
use whatsapp_rust::waproto::whatsapp as wa;

/// The person on the other side of a one-to-one chat, by every address known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contact {
    pub lid: Option<String>,
    pub phone: Option<String>,
}

impl Contact {
    /// `None` unless `chat` is one-to-one. Hosted addresses (coexistence) are the
    /// same person as the plain ones.
    pub fn new(chat: &Jid, alt: Option<&Jid>) -> Option<Self> {
        let mut contact = Self {
            lid: None,
            phone: None,
        };
        contact.add(chat)?;
        if let Some(alt) = alt {
            let _ = contact.add(alt);
        }
        Some(contact)
    }

    fn add(&mut self, jid: &Jid) -> Option<()> {
        // WhatsApp's own announcements come from user 0.
        if jid.user.is_empty() || jid.user == "0" {
            return None;
        }
        let slot = match jid.server {
            Server::Lid | Server::HostedLid => &mut self.lid,
            Server::Pn | Server::Hosted => &mut self.phone,
            _ => return None,
        };
        slot.get_or_insert_with(|| jid.user.to_string());
        Some(())
    }

    pub fn chat_id(&self) -> String {
        match (&self.lid, &self.phone) {
            (Some(lid), _) => format!("lid:{lid}"),
            (None, Some(phone)) => format!("pn:{phone}"),
            (None, None) => unreachable!("a contact has an address"),
        }
    }
}

/// Where and when a message was written.
#[derive(Debug, Clone)]
pub struct Origin {
    pub contact: Contact,
    pub from_me: bool,
    pub message_id: String,
    /// Unix milliseconds.
    pub at: i64,
    pub history: bool,
}

impl Origin {
    fn message(&self) -> MessageRef {
        self.target(self.from_me, &self.message_id)
    }

    fn target(&self, from_me: bool, message_id: &str) -> MessageRef {
        MessageRef {
            chat_id: self.contact.chat_id(),
            from_me,
            message_id: message_id.into(),
        }
    }
}

/// What one message or receipt adds to the handover.
#[derive(Debug, Clone)]
pub struct Entry {
    pub contact: Contact,
    /// The name the contact chose, when this carried it.
    pub name: Option<String>,
    pub item: Item,
    /// It came with history: what it says about the contact may be out of date.
    pub history: bool,
    /// The encoded message, when it names a file still to fetch.
    pub source: Option<Vec<u8>>,
}

impl Entry {
    fn new(origin: &Origin, name: Option<&str>, message: &wa::Message) -> Option<Self> {
        let item = item(origin, message)?;
        let has_file = matches!(
            &item,
            Item::Message {
                content: Content::Image { .. } | Content::Document { .. } | Content::Voice { .. },
                ..
            }
        );
        Some(Self {
            contact: origin.contact.clone(),
            name: name
                .filter(|n| !origin.from_me && !n.is_empty())
                .map(bounded),
            item,
            history: origin.history,
            source: has_file.then(|| message.encode_to_vec()),
        })
    }
}

/// A message as the library delivers it, live or from the offline backlog.
pub fn delivered(info: &MessageInfo, message: &wa::Message) -> Option<Entry> {
    Entry::new(&origin(info)?, Some(&info.push_name), message)
}

/// A receipt as the library delivers it.
pub fn received(receipt: &Receipt) -> Option<Entry> {
    let source = &receipt.source;
    if source.is_group {
        return None;
    }
    let contact = Contact::new(&source.chat, source.sender_alt.as_ref())?;
    let ids: Vec<_> = receipt.message_ids.iter().map(|i| i.to_string()).collect();
    let item = self::receipt(
        &contact,
        source.is_from_me,
        &receipt.r#type,
        &ids,
        receipt.timestamp.as_millis(),
    )?;
    Some(Entry {
        contact,
        name: None,
        item,
        history: false,
        source: None,
    })
}

/// A message this device could not decrypt. The phone may still resend it, and
/// that copy replaces this one. A failure WhatsApp asks to hide is of a reaction
/// or an edit, not of a message, and nothing would ever replace it.
pub fn undecryptable(info: &MessageInfo, mode: DecryptFailMode) -> Option<Entry> {
    if mode == DecryptFailMode::Hide {
        return None;
    }
    let origin = origin(info)?;
    Some(Entry {
        contact: origin.contact.clone(),
        name: None,
        item: Item::Message {
            message: origin.message(),
            at: origin.at,
            history: false,
            content: Content::Unsupported {
                reason: "undecryptable".into(),
            },
        },
        history: false,
        source: None,
    })
}

fn origin(info: &MessageInfo) -> Option<Origin> {
    let source = &info.source;
    if source.is_group
        || info.is_status_stanza
        || source.broadcast_list_owner.is_some()
        || info.category == MessageCategory::Peer
    {
        return None;
    }
    let alt = if source.is_from_me {
        &source.recipient_alt
    } else {
        &source.sender_alt
    };
    Some(Origin {
        contact: Contact::new(&source.chat, alt.as_ref())?,
        from_me: source.is_from_me,
        message_id: info.id.to_string(),
        at: info.timestamp.as_millis(),
        history: false,
    })
}

/// One chat of the history WhatsApp sends at linking, oldest message first.
pub fn history(conversation: &wa::Conversation) -> Vec<Entry> {
    let parse = |jid: &Option<String>| jid.as_deref().and_then(|j| j.parse::<Jid>().ok());
    let Ok(chat) = conversation.id.parse::<Jid>() else {
        return vec![];
    };
    let Some(mut contact) = Contact::new(&chat, parse(&conversation.lid_jid).as_ref()) else {
        return vec![];
    };
    if let Some(pn) = parse(&conversation.pn_jid) {
        let _ = contact.add(&pn);
    }
    let mut entries = vec![];
    for info in conversation
        .messages
        .iter()
        .filter_map(|m| m.message.as_option())
    {
        let (Some(key), Some(message)) = (info.key.as_option(), info.message.as_option()) else {
            continue;
        };
        let (Some(id), Some(seconds)) = (key.id.as_ref(), info.message_timestamp) else {
            continue;
        };
        let origin = Origin {
            contact: contact.clone(),
            from_me: key.from_me.unwrap_or(false),
            message_id: id.clone(),
            at: seconds as i64 * 1000,
            history: true,
        };
        let Some(entry) = Entry::new(&origin, info.push_name.as_deref(), message) else {
            continue;
        };
        let outcome = outcome(&origin, info).into_iter().map(|item| Entry {
            contact: contact.clone(),
            name: None,
            item,
            history: true,
            source: None,
        });
        let whole = whole(&origin, &entry.item, info.push_name.as_deref(), message);
        let all = std::iter::once(entry).chain(outcome).collect();
        entries.push((origin.at, whole, all));
    }
    // Newest first on the wire. The sort is stable, so a tie keeps its order.
    entries.reverse();
    entries.sort_by_key(|(at, ..)| *at);
    let mut known_messages: HashSet<MessageRef> = entries
        .iter()
        .flat_map(|(_, _, all): &(_, _, Vec<Entry>)| all)
        .filter_map(|entry| message_of(entry).cloned())
        .collect();
    let mut entries: Vec<Entry> = entries
        .into_iter()
        .flat_map(|(_, whole, all)| {
            let missing = |m: &MessageRef| known_messages.insert(m.clone());
            let whole = whole.filter(|entry| message_of(entry).is_some_and(missing));
            whole.into_iter().chain(all)
        })
        .collect();
    // The journal keeps the first name history gives, so give the newest at once.
    if let Some(name) = entries.iter().rev().find_map(|e| e.name.clone()) {
        entries[0].name = Some(name);
    }
    entries
}

fn message_of(entry: &Entry) -> Option<&MessageRef> {
    match &entry.item {
        Item::Message { message, .. } => Some(message),
        _ => None,
    }
}

/// The message an edit in the history is of, as it reads now. The phone keeps the edit
/// in the message's place, with its time, and sends no other copy.
fn whole(origin: &Origin, item: &Item, name: Option<&str>, row: &wa::Message) -> Option<Entry> {
    let Item::Edit { message, .. } = item else {
        return None;
    };
    let origin = Origin {
        message_id: message.message_id.clone(),
        ..origin.clone()
    };
    let protocol = row.get_base_message().protocol_message.as_option()?;
    Entry::new(&origin, name, protocol.edited_message.as_option()?)
}

/// What had happened to a message by the time the phone sent it as history.
fn outcome(origin: &Origin, info: &wa::WebMessageInfo) -> Vec<Item> {
    use wa::web_message_info::Status;
    let status = match info.status {
        _ if !origin.from_me => None,
        Some(Status::DELIVERY_ACK) => Some(ReceiptStatus::Delivered),
        Some(Status::READ) => Some(ReceiptStatus::Read),
        Some(Status::PLAYED) => Some(ReceiptStatus::Played),
        _ => None,
    };
    let receipt = status.map(|status| Item::Receipt {
        chat_id: origin.contact.chat_id(),
        message_ids: vec![origin.message_id.clone()],
        status,
        at: origin.at,
    });
    let reactions = info.reactions.iter().filter_map(|reaction| {
        Some(Item::Reaction {
            message: origin.message(),
            // Here the key is the reaction's own, so its side reacted.
            by_me: reaction.key.as_option()?.from_me.unwrap_or(false),
            at: reaction.sender_timestamp_ms.unwrap_or(origin.at),
            emoji: Some(emoji(reaction.text.as_deref())?),
        })
    });
    receipt.into_iter().chain(reactions).collect()
}

/// The item one decrypted message becomes, or `None` for protocol traffic no
/// person would see in the chat.
pub fn item(origin: &Origin, message: &wa::Message) -> Option<Item> {
    let view_once = message.is_view_once();
    let base = message.get_base_message();

    if let Some(reaction) = base.reaction_message.as_option() {
        let key = reaction.key.as_option()?;
        // The key is written from the reacting side: its `from_me` is theirs.
        let from_me = key.from_me.unwrap_or(false) == origin.from_me;
        return Some(Item::Reaction {
            message: origin.target(from_me, key.id.as_deref()?),
            by_me: origin.from_me,
            at: reaction.sender_timestamp_ms.unwrap_or(origin.at),
            emoji: emoji(reaction.text.as_deref()),
        });
    }
    if let Some(protocol) = base.protocol_message.as_option() {
        use wa::message::protocol_message::Type;
        // Only its author edits or deletes a one-to-one message for everyone.
        let target = origin.target(
            origin.from_me,
            protocol.key.as_option().and_then(|k| k.id.as_deref())?,
        );
        return match protocol.r#type {
            Some(Type::REVOKE) => Some(Item::Delete {
                message: target,
                at: origin.at,
            }),
            Some(Type::MESSAGE_EDIT) => {
                let edited = protocol.edited_message.as_option()?.get_base_message();
                let has_caption = edited.image_message.is_set() || edited.document_message.is_set();
                let text = edited
                    .text_content()
                    .or_else(|| edited.get_caption())
                    // An edit that empties a caption leaves the field out.
                    .or(has_caption.then_some(""))?;
                let (text, truncated) = cut(text);
                Some(Item::Edit {
                    message: target,
                    at: protocol.timestamp_ms.unwrap_or(origin.at),
                    text,
                    truncated,
                })
            }
            _ => None,
        };
    }
    Some(Item::Message {
        message: origin.message(),
        at: origin.at,
        history: origin.history,
        content: content(base, view_once)?,
    })
}

fn content(base: &wa::Message, view_once: bool) -> Option<Content> {
    let unsupported = |reason: &str| {
        Some(Content::Unsupported {
            reason: reason.into(),
        })
    };
    if view_once {
        return unsupported("view_once");
    }
    if let Some(text) = base.text_content() {
        let (text, truncated) = cut(text);
        return Some(Content::Text { text, truncated });
    }
    if let Some(image) = base.image_message.as_option() {
        let (text, truncated) = caption(image.caption.as_deref());
        return Some(
            media(&image.file_sha256, &image.mimetype, image.file_length).map_or_else(
                || no_file("image"),
                |media| Content::Image {
                    media,
                    text,
                    truncated,
                },
            ),
        );
    }
    if let Some(document) = base.document_message.as_option() {
        let (text, caption_cut) = caption(document.caption.as_deref());
        let name = document.file_name.as_deref().or(document.title.as_deref());
        let (file_name, name_cut) = cut(name.unwrap_or(""));
        return Some(
            media(
                &document.file_sha256,
                &document.mimetype,
                document.file_length,
            )
            .map_or_else(
                || no_file("document"),
                |media| Content::Document {
                    media,
                    file_name,
                    text,
                    truncated: caption_cut || name_cut,
                },
            ),
        );
    }
    if let Some(audio) = base.audio_message.as_option() {
        if audio.ptt != Some(true) {
            return unsupported("audio");
        }
        return Some(
            media(&audio.file_sha256, &audio.mimetype, audio.file_length).map_or_else(
                || no_file("voice"),
                |media| Content::Voice {
                    media,
                    seconds: audio.seconds.unwrap_or(0),
                },
            ),
        );
    }
    if base.video_message.is_set() {
        return unsupported("video");
    }
    if base.sticker_message.is_set() {
        return unsupported("sticker");
    }
    if base.location_message.is_set() || base.live_location_message.is_set() {
        return unsupported("location");
    }
    if base.contact_message.is_set() || base.contacts_array_message.is_set() {
        return unsupported("contact");
    }
    if is_plumbing(base) {
        return None;
    }
    unsupported("other")
}

/// Key exchange, album headers and the like: WhatsApp shows nobody a message.
fn is_plumbing(base: &wa::Message) -> bool {
    let mut rest = base.clone();
    rest.sender_key_distribution_message = Default::default();
    rest.message_context_info = Default::default();
    rest.album_message = Default::default();
    rest.pin_in_chat_message = Default::default();
    rest.keep_in_chat_message = Default::default();
    rest.poll_update_message = Default::default();
    rest.enc_reaction_message = Default::default();
    rest.enc_event_response_message = Default::default();
    rest.secret_encrypted_message = Default::default();
    rest == wa::Message::default()
}

fn no_file(kind: &str) -> Content {
    Content::Unsupported {
        reason: format!("{kind}_without_file"),
    }
}

fn media(sha256: &Option<Vec<u8>>, mime: &Option<String>, size: Option<u64>) -> Option<Media> {
    let sha256 = sha256.as_deref().filter(|h| h.len() == 32)?;
    Some(Media {
        media_id: sha256.iter().map(|b| format!("{b:02x}")).collect(),
        mime: bounded(mime.as_deref().unwrap_or("application/octet-stream")),
        size: size.unwrap_or(0),
    })
}

fn caption(text: Option<&str>) -> (Option<String>, bool) {
    match text.filter(|t| !t.is_empty()) {
        Some(text) => {
            let (text, truncated) = cut(text);
            (Some(text), truncated)
        }
        None => (None, false),
    }
}

fn cut(text: &str) -> (String, bool) {
    match text.char_indices().nth(MAX_TEXT_CHARS) {
        Some((end, _)) => (text[..end].into(), true),
        None => (text.into(), false),
    }
}

/// A receipt the contact sent for the business's messages. The business's own
/// receipts, and the kinds only devices care about, are nobody's news.
pub fn receipt(
    contact: &Contact,
    from_me: bool,
    kind: &ReceiptType,
    message_ids: &[String],
    at: i64,
) -> Option<Item> {
    let status = match kind {
        _ if from_me => return None,
        ReceiptType::Delivered => ReceiptStatus::Delivered,
        ReceiptType::Read => ReceiptStatus::Read,
        ReceiptType::Played => ReceiptStatus::Played,
        _ => return None,
    };
    Some(Item::Receipt {
        chat_id: contact.chat_id(),
        message_ids: message_ids.to_vec(),
        status,
        at,
    })
}

/// None when the reaction was taken back.
fn emoji(text: Option<&str>) -> Option<String> {
    text.filter(|t| !t.is_empty()).map(bounded)
}

/// The sender writes these fields freely: bounded, no item outgrows a frame.
fn bounded(s: &str) -> String {
    s.chars().take(255).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use whatsapp_rust::waproto::protobuf::MessageField;

    /// The library's structs are non-exhaustive: start from the default.
    macro_rules! proto {
        ($t:path { $($field:ident: $value:expr),* $(,)? }) => {{
            let mut message = <$t>::default();
            $(message.$field = $value;)*
            message
        }};
    }

    fn origin(from_me: bool) -> Origin {
        Origin {
            contact: Contact::new(&Jid::lid("123456789"), Some(&Jid::pn("5491112345678"))).unwrap(),
            from_me,
            message_id: "3AADF8441347E8571C10".into(),
            at: 1766361600000,
            history: false,
        }
    }
    fn wire(from_me: bool, message: &wa::Message) -> Value {
        serde_json::to_value(item(&origin(from_me), message)).unwrap()
    }
    fn key(id: &str, from_me: bool) -> MessageField<wa::MessageKey> {
        MessageField::some(proto!(wa::MessageKey {
            id: Some(id.into()),
            from_me: Some(from_me),
        }))
    }

    #[test]
    fn only_one_to_one_chats_have_a_contact() {
        for refused in [
            Jid::new("120363000000000000", Server::Group),
            Jid::new("status", Server::Broadcast),
            Jid::new("1234", Server::Newsletter),
            Jid::new("1234", Server::Bot),
            Jid::pn("0"),
        ] {
            assert_eq!(Contact::new(&refused, None), None, "{:?}", refused.server);
        }
    }

    #[test]
    fn a_contact_is_known_by_lid_first_hosted_or_not() {
        let pn = Jid::pn("5491112345678");
        let lid = Jid::lid("123456789");
        assert_eq!(
            Contact::new(&pn, None).unwrap().chat_id(),
            "pn:5491112345678"
        );
        assert_eq!(
            Contact::new(&pn, Some(&lid)).unwrap().chat_id(),
            "lid:123456789"
        );
        assert_eq!(
            Contact::new(&Jid::new("123456789", Server::HostedLid), None)
                .unwrap()
                .chat_id(),
            "lid:123456789"
        );
    }

    #[test]
    fn text_has_the_contracts_shape() {
        assert_eq!(
            wire(false, &wa::Message::text("Hello".to_string())),
            json!({
                "type": "message", "chat_id": "lid:123456789",
                "message_id": "3AADF8441347E8571C10", "from_me": false,
                "at": 1766361600000i64, "history": false, "kind": "text", "text": "Hello"
            })
        );
    }

    #[test]
    fn long_text_is_cut_on_a_character_and_says_so() {
        let v = wire(false, &wa::Message::text("ñ".repeat(65_537)));
        assert_eq!(v["text"].as_str().unwrap().chars().count(), 65_536);
        assert_eq!(v["truncated"], true);
    }

    #[test]
    fn photo_carries_its_files_id_type_and_size_and_its_caption() {
        let message = proto!(wa::Message {
            image_message: MessageField::some(proto!(wa::message::ImageMessage {
                file_sha256: Some(vec![0xab; 32]),
                mimetype: Some("image/jpeg".into()),
                file_length: Some(48213),
                caption: Some("this one".into()),
            })),
        });
        let v = wire(true, &message);
        assert_eq!(v["kind"], "image");
        assert_eq!(v["text"], "this one");
        assert_eq!(
            v["media"],
            json!({"media_id": "ab".repeat(32), "mime": "image/jpeg", "size": 48213})
        );
    }

    #[test]
    fn only_a_voice_note_is_voice() {
        let audio = |ptt| {
            proto!(wa::Message {
                audio_message: MessageField::some(proto!(wa::message::AudioMessage {
                    file_sha256: Some(vec![1; 32]),
                    seconds: Some(7),
                    ptt: ptt,
                })),
            })
        };
        let voice = wire(false, &audio(Some(true)));
        assert_eq!(
            (&voice["kind"], &voice["seconds"]),
            (&json!("voice"), &json!(7))
        );
        assert_eq!(wire(false, &audio(None))["reason"], "audio");
    }

    #[test]
    fn a_reaction_names_the_message_from_the_business_side() {
        let react = |text: &str, key_from_me| {
            proto!(wa::Message {
                reaction_message: MessageField::some(proto!(wa::message::ReactionMessage {
                    key: key("3EB0A1B2C3D4E5F6A7B8C9", key_from_me),
                    text: Some(text.into()),
                })),
            })
        };
        // The customer reacts to our message: not from them, so from us.
        let v = wire(false, &react("👍", false));
        assert_eq!((&v["from_me"], &v["by_me"]), (&json!(true), &json!(false)));
        assert_eq!(v["message_id"], "3EB0A1B2C3D4E5F6A7B8C9");
        assert_eq!(v["emoji"], "👍");
        // The customer takes back a reaction to their own message.
        let v = wire(false, &react("", true));
        assert_eq!((&v["from_me"], &v["emoji"]), (&json!(false), &Value::Null));
        // We react on the phone to the customer's message.
        assert_eq!(wire(true, &react("👍", false))["from_me"], false);
    }

    #[test]
    fn edits_and_deletions_name_their_target() {
        use wa::message::{ProtocolMessage, protocol_message::Type};
        let protocol = |kind, edited: Option<wa::Message>| {
            proto!(wa::Message {
                protocol_message: MessageField::some(proto!(ProtocolMessage {
                    key: key("TARGET", true),
                    r#type: Some(kind),
                    edited_message: edited.map(MessageField::some).unwrap_or_default(),
                })),
            })
        };
        let edit = wire(
            false,
            &protocol(
                Type::MESSAGE_EDIT,
                Some(wa::Message::text("Hello!".to_string())),
            ),
        );
        assert_eq!(
            (
                &edit["type"],
                &edit["message_id"],
                &edit["text"],
                &edit["from_me"]
            ),
            (
                &json!("edit"),
                &json!("TARGET"),
                &json!("Hello!"),
                &json!(false)
            )
        );
        let delete = wire(false, &protocol(Type::REVOKE, None));
        assert_eq!(
            (&delete["type"], &delete["message_id"]),
            (&json!("delete"), &json!("TARGET"))
        );
        assert_eq!(
            wire(true, &protocol(Type::HISTORY_SYNC_NOTIFICATION, None)),
            Value::Null
        );
    }

    #[test]
    fn what_cannot_be_shown_is_named_and_key_exchange_is_not() {
        let video = proto!(wa::Message {
            video_message: MessageField::some(Default::default()),
        });
        assert_eq!(wire(false, &video)["reason"], "video");
        let keys = proto!(wa::Message {
            sender_key_distribution_message: MessageField::some(Default::default()),
        });
        assert_eq!(wire(false, &keys), Value::Null);
        let album = proto!(wa::Message {
            album_message: MessageField::some(Default::default()),
        });
        assert_eq!(wire(false, &album), Value::Null);
    }

    #[test]
    fn an_edited_message_of_the_history_comes_with_its_edit() {
        let row = |id: &str, at, message| {
            proto!(wa::HistorySyncMsg {
                message: MessageField::some(proto!(wa::WebMessageInfo {
                    key: key(id, false),
                    message: MessageField::some(message),
                    message_timestamp: Some(at),
                })),
            })
        };
        let edit = |of: &str| {
            proto!(wa::Message {
                protocol_message: MessageField::some(proto!(wa::message::ProtocolMessage {
                    key: key(of, false),
                    r#type: Some(wa::message::protocol_message::Type::MESSAGE_EDIT),
                    edited_message: MessageField::some(wa::Message::text("new".to_string())),
                })),
            })
        };
        // Newest first, as on the wire.
        let conversation = proto!(wa::Conversation {
            id: "123456789@lid".into(),
            messages: vec![
                row("D2", 5, edit("C")),
                row("D", 4, edit("C")),
                row("B2", 3, edit("B")),
                row("B", 2, wa::Message::text("old".to_string())),
                row("A", 1, edit("A")),
            ],
        });
        let items = history(&conversation).into_iter().map(|e| {
            let v = serde_json::to_value(&e.item).unwrap();
            ["type", "message_id", "text", "at"].map(|k| v[k].clone())
        });
        assert_eq!(
            json!(items.collect::<Vec<_>>()),
            json!([
                ["message", "A", "new", 1000],
                ["edit", "A", "new", 1000],
                ["message", "B", "old", 2000],
                ["edit", "B", "new", 3000],
                ["message", "C", "new", 4000],
                ["edit", "C", "new", 4000],
                ["edit", "C", "new", 5000],
            ])
        );
    }

    #[test]
    fn an_edit_can_empty_a_caption() {
        use wa::message::{ImageMessage, ProtocolMessage, protocol_message::Type};
        let edit = proto!(wa::Message {
            protocol_message: MessageField::some(proto!(ProtocolMessage {
                key: key("TARGET", true),
                r#type: Some(Type::MESSAGE_EDIT),
                edited_message: MessageField::some(proto!(wa::Message {
                    image_message: MessageField::some(ImageMessage::default()),
                })),
            })),
        });
        let v = wire(false, &edit);
        assert_eq!((&v["type"], &v["text"]), (&json!("edit"), &json!("")));
    }

    #[test]
    fn two_edits_in_one_second_keep_their_order() {
        use wa::message::{ProtocolMessage, protocol_message::Type};
        let edit = proto!(wa::Message {
            protocol_message: MessageField::some(proto!(ProtocolMessage {
                key: key("TARGET", true),
                r#type: Some(Type::MESSAGE_EDIT),
                timestamp_ms: Some(1766361600123),
                edited_message: MessageField::some(wa::Message::text("b".to_string())),
            })),
        });
        assert_eq!(wire(false, &edit)["at"], 1766361600123i64);
    }

    #[test]
    fn a_failure_to_hide_or_the_phones_own_traffic_leaves_no_message() {
        let mut info = MessageInfo::default();
        info.source.chat = Jid::lid("123456789");
        info.id = "A".to_string().into();
        assert!(undecryptable(&info, DecryptFailMode::Show).is_some());
        assert!(undecryptable(&info, DecryptFailMode::Hide).is_none());
        info.category = MessageCategory::Peer;
        assert!(undecryptable(&info, DecryptFailMode::Show).is_none());
    }

    #[test]
    fn only_the_contacts_receipts_count() {
        let contact = origin(true).contact;
        let ids = ["3EB0A1B2C3D4E5F6A7B8C9".to_string()];
        let of = |from_me, kind| receipt(&contact, from_me, &kind, &ids, 5);
        assert_eq!(
            serde_json::to_value(of(false, ReceiptType::Read)).unwrap(),
            json!({"type": "receipt", "chat_id": "lid:123456789",
                   "message_ids": ids, "status": "read", "at": 5})
        );
        assert_eq!(of(true, ReceiptType::Read), None);
        assert_eq!(of(false, ReceiptType::Retry), None);
    }
}
