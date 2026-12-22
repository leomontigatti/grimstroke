//! What receive mode still has to hand over, on disk. An entry is written here
//! before WhatsApp is told the message arrived, and leaves only when the product
//! has it (docs/adr/0003-receive-mode-one-reader-at-a-time.md).

use crate::contract::Item;
use crate::receive::{Contact, Entry, history};
use rusqlite::{Connection, OptionalExtension as _, Result, Transaction, params};
use std::path::Path;
use whatsapp_rust::HookResult;
use whatsapp_rust::wacore::history_sync::{HistorySyncStream, MAX_DECOMPRESSED};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS item (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    json TEXT NOT NULL,
    source BLOB
);
CREATE TABLE IF NOT EXISTS contact (
    chat_id TEXT PRIMARY KEY,
    lid TEXT UNIQUE,
    phone TEXT UNIQUE,
    name TEXT
);
CREATE TABLE IF NOT EXISTS history (
    chat TEXT, sender TEXT, id TEXT,
    notification BLOB NOT NULL,
    PRIMARY KEY (chat, sender, id)
);
CREATE TABLE IF NOT EXISTS setting (name TEXT PRIMARY KEY, value TEXT NOT NULL);
";

pub struct Journal {
    db: Connection,
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        Self::with(Connection::open(path)?)
    }

    fn with(db: Connection) -> Result<Self> {
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    pub fn receive(&self) -> Result<bool> {
        let value: Option<String> = self
            .db
            .query_row(
                "SELECT value FROM setting WHERE name = 'receive'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        Ok(value.as_deref() == Some("on"))
    }

    pub fn set_receive(&self, on: bool) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO setting VALUES ('receive', ?1)",
            [if on { "on" } else { "off" }],
        )?;
        Ok(())
    }

    /// Writes every entry, or none.
    pub fn record(&mut self, entries: Vec<Entry>) -> Result<()> {
        let tx = self.db.transaction()?;
        write(&tx, entries)?;
        tx.commit()
    }

    /// Keeps a history notification until its messages are here.
    pub fn expect_history(&self, key: [&str; 3], notification: &[u8]) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO history VALUES (?1, ?2, ?3, ?4)",
            params![key[0], key[1], key[2], notification],
        )?;
        Ok(())
    }

    /// Writes a history chunk's messages and settles its notification.
    pub fn record_history(&mut self, key: [&str; 3], compressed: &[u8]) -> HookResult<()> {
        let tx = self.db.transaction()?;
        let mut chats = HistorySyncStream::new(compressed, MAX_DECOMPRESSED);
        while let Some(conversation) = chats.next_conversation()? {
            write(&tx, history(&conversation))?;
        }
        tx.execute(
            "DELETE FROM history WHERE chat = ?1 AND sender = ?2 AND id = ?3",
            key,
        )?;
        Ok(tx.commit()?)
    }

    /// The notifications whose messages never came: a crash cut them off.
    pub fn unfinished_history(&self) -> Result<Vec<([String; 3], Vec<u8>)>> {
        self.db
            .prepare("SELECT chat, sender, id, notification FROM history")?
            .query_map([], |r| Ok(([r.get(0)?, r.get(1)?, r.get(2)?], r.get(3)?)))?
            .collect()
    }

    pub fn waiting(&self) -> Result<i64> {
        self.db
            .query_row("SELECT COUNT(*) FROM item", [], |r| r.get(0))
    }
}

fn write(tx: &Transaction, entries: Vec<Entry>) -> Result<()> {
    for mut entry in entries {
        let (chat_id, chat) = meet(tx, &entry.contact, entry.name.as_deref())?;
        if let Some(chat) = chat {
            insert(tx, &chat, None)?;
        }
        entry.item.set_chat_id(&chat_id);
        insert(tx, &entry.item, entry.source.as_deref())?;
    }
    Ok(())
}

fn insert(tx: &Transaction, item: &Item, source: Option<&[u8]>) -> Result<()> {
    let json = serde_json::to_string(item).expect("items are plain data");
    tx.prepare_cached("INSERT INTO item (json, source) VALUES (?1, ?2)")?
        .execute(params![json, source])?;
    Ok(())
}

/// Merges what is known about a contact. Returns its id, and a `chat` item when
/// the product has something new to learn.
fn meet(tx: &Transaction, contact: &Contact, name: Option<&str>) -> Result<(String, Option<Item>)> {
    type Row = (String, Option<String>, Option<String>, Option<String>);
    let known: Vec<Row> = tx
        .prepare_cached(
            "SELECT chat_id, lid, phone, name FROM contact WHERE lid = ?1 OR phone = ?2",
        )?
        .query_map(params![contact.lid, contact.phone], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<_>>()?;
    // A row with another lid is another person, who had this phone before.
    let (same, former): (Vec<Row>, Vec<Row>) = known
        .into_iter()
        .partition(|(_, lid, ..)| lid.is_none() || contact.lid.is_none() || *lid == contact.lid);

    let old = |pick: fn(&Row) -> &Option<String>| same.iter().find_map(|r| pick(r).clone());
    let merged = Contact {
        lid: contact.lid.clone().or_else(|| old(|r| &r.1)),
        phone: contact.phone.clone().or_else(|| old(|r| &r.2)),
    };
    let name = name.map(String::from).or_else(|| old(|r| &r.3));
    let chat_id = merged.chat_id();
    let row = (
        chat_id.clone(),
        merged.lid.clone(),
        merged.phone.clone(),
        name.clone(),
    );
    if same == [row] {
        return Ok((chat_id, None));
    }
    for (id, ..) in &same {
        tx.execute("DELETE FROM contact WHERE chat_id = ?1", [id])?;
    }
    for (id, ..) in &former {
        tx.execute("UPDATE contact SET phone = NULL WHERE chat_id = ?1", [id])?;
    }
    tx.execute(
        "INSERT INTO contact VALUES (?1, ?2, ?3, ?4)",
        params![chat_id, merged.lid, merged.phone, name],
    )?;
    let replaces = same
        .into_iter()
        .map(|(id, ..)| id)
        .filter(|id| *id != chat_id)
        .collect();
    let chat = Item::Chat {
        chat_id: chat_id.clone(),
        phone: merged.phone,
        name,
        replaces,
    };
    Ok((chat_id, Some(chat)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Content, MessageRef};
    use serde_json::{Value, json};
    use whatsapp_rust::prelude::MessageBuilderExt as _;
    use whatsapp_rust::waproto::protobuf::{Message as _, MessageField};
    use whatsapp_rust::waproto::whatsapp as wa;

    fn journal() -> Journal {
        Journal::with(Connection::open_in_memory().unwrap()).unwrap()
    }
    fn entry(lid: Option<&str>, phone: Option<&str>, id: &str) -> Entry {
        Entry {
            contact: Contact {
                lid: lid.map(Into::into),
                phone: phone.map(Into::into),
            },
            name: None,
            item: Item::Message {
                message: MessageRef {
                    chat_id: String::new(),
                    from_me: false,
                    message_id: id.into(),
                },
                at: 1,
                history: false,
                content: Content::Text {
                    text: "x".into(),
                    truncated: false,
                },
            },
            source: None,
        }
    }
    fn items(journal: &Journal) -> Vec<Value> {
        journal
            .db
            .prepare("SELECT json FROM item ORDER BY seq")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|j| serde_json::from_str(&j.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn a_chat_is_announced_once_before_its_first_message() {
        let mut j = journal();
        let phone = Some("5491112345678");
        j.record(vec![
            entry(Some("1"), phone, "A"),
            entry(Some("1"), None, "B"),
        ])
        .unwrap();
        let got = items(&j);
        assert_eq!(
            got[0],
            json!({"type": "chat", "chat_id": "lid:1", "phone": "5491112345678",
                   "name": null, "replaces": []})
        );
        let ids: Vec<_> = got[1..].iter().map(|i| &i["message_id"]).collect();
        assert_eq!(ids, ["A", "B"]);
    }

    #[test]
    fn learning_the_lid_of_a_known_phone_replaces_its_chat() {
        let mut j = journal();
        let phone = Some("5491112345678");
        j.record(vec![entry(None, phone, "A")]).unwrap();
        j.record(vec![entry(Some("1"), phone, "B")]).unwrap();
        // The phone alone still leads to the same chat.
        j.record(vec![entry(None, phone, "C")]).unwrap();
        let got = items(&j);
        assert_eq!(got[2]["chat_id"], "lid:1");
        assert_eq!(got[2]["replaces"], json!(["pn:5491112345678"]));
        assert_eq!((got.len(), &got[4]["chat_id"]), (5, &json!("lid:1")));
    }

    #[test]
    fn a_phone_given_to_someone_else_is_not_the_same_chat() {
        let mut j = journal();
        let phone = Some("5491112345678");
        j.record(vec![entry(Some("1"), phone, "A")]).unwrap();
        j.record(vec![entry(Some("2"), phone, "B")]).unwrap();
        j.record(vec![entry(Some("1"), None, "C")]).unwrap();
        let got = items(&j);
        assert_eq!(
            (&got[2]["chat_id"], &got[2]["replaces"]),
            (&json!("lid:2"), &json!([]))
        );
        assert_eq!(got.last().unwrap()["chat_id"], "lid:1");
    }

    /// A chunk as the phone uploads it: one chat, newest message first, and a group.
    fn chunk() -> Vec<u8> {
        use std::io::Write as _;
        use wa::web_message_info::Status;
        let message = |id: &str, from_me, at, text: &str| {
            let mut key = wa::MessageKey::default();
            key.id = Some(id.into());
            key.from_me = Some(from_me);
            let mut info = wa::WebMessageInfo::default();
            info.key = MessageField::some(key);
            info.message = MessageField::some(wa::Message::text(text.to_string()));
            info.message_timestamp = Some(at);
            info.status = from_me.then_some(Status::READ);
            let mut entry = wa::HistorySyncMsg::default();
            entry.message = MessageField::some(info);
            entry
        };
        let chat = |id: &str| {
            let mut chat = wa::Conversation::default();
            chat.id = id.into();
            chat.messages = vec![
                message("B", true, 20, "second"),
                message("A", false, 10, "first"),
            ];
            chat
        };
        let mut sync = wa::HistorySync::default();
        sync.conversations = vec![chat("123456789@lid"), chat("120363000000000000@g.us")];
        let mut zlib = flate2::write::ZlibEncoder::new(vec![], Default::default());
        zlib.write_all(&sync.encode_to_vec()).unwrap();
        zlib.finish().unwrap()
    }

    #[test]
    fn a_history_notification_waits_for_its_messages() {
        let mut j = journal();
        let key = ["c", "s", "i"];
        j.expect_history(key, b"n").unwrap();
        assert_eq!(j.unfinished_history().unwrap().len(), 1);
        // A chunk that cannot be read settles nothing.
        assert!(j.record_history(key, b"not zlib").is_err());
        assert_eq!(j.unfinished_history().unwrap().len(), 1);

        j.record_history(key, &chunk()).unwrap();
        assert!(j.unfinished_history().unwrap().is_empty());
        let got: Vec<_> = items(&j)
            .iter()
            .map(|i| (i["type"].clone(), i["text"].clone(), i["status"].clone()))
            .collect();
        assert_eq!(
            got,
            [
                (json!("chat"), Value::Null, Value::Null),
                (json!("message"), json!("first"), Value::Null),
                (json!("message"), json!("second"), Value::Null),
                (json!("receipt"), Value::Null, json!("read")),
            ]
        );
    }

    #[test]
    fn what_was_written_survives_a_restart() {
        let path = std::env::temp_dir().join(format!("grimstroke-j-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut j = Journal::open(&path).unwrap();
        j.set_receive(true).unwrap();
        j.record(vec![entry(Some("1"), None, "A")]).unwrap();
        drop(j);
        let j = Journal::open(&path).unwrap();
        assert_eq!((j.receive().unwrap(), j.waiting().unwrap()), (true, 2));
        drop(j);
        std::fs::remove_file(&path).unwrap();
    }
}
