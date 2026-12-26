//! What receive mode still has to hand over, on disk. An entry is written here
//! before WhatsApp is told the message arrived, and leaves only when the product
//! has it (docs/adr/0003-receive-mode-one-reader-at-a-time.md).

use crate::contract::{Item, Unavailable};
use crate::receive::{Contact, Entry, history};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _, Result, Transaction, params};
use std::cell::Cell;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use whatsapp_rust::wacore::history_sync::{HistorySyncStream, MAX_DECOMPRESSED};
use whatsapp_rust::{HistorySyncKey, HookResult};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS item (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    json TEXT NOT NULL
);
-- One row for each message that names a file: when one can no longer fetch it,
-- another may.
CREATE TABLE IF NOT EXISTS media (
    copy INTEGER PRIMARY KEY AUTOINCREMENT,
    media_id TEXT NOT NULL,
    item INTEGER NOT NULL, -- its message: acknowledged once gone from there
    source BLOB NOT NULL,
    mime TEXT NOT NULL,
    history INTEGER NOT NULL,
    file BLOB -- once fetched, when the product could not take it yet
);
CREATE TABLE IF NOT EXISTS contact (
    chat_id TEXT PRIMARY KEY,
    lid TEXT UNIQUE,
    phone TEXT UNIQUE,
    name TEXT
);
-- Ids a contact had before; docs/contract.md § `chat`.
CREATE TABLE IF NOT EXISTS former (
    chat_id TEXT PRIMARY KEY,
    now TEXT NOT NULL
);
-- This link's sends, by message_id. The result is null from just before a message
-- goes out until WhatsApp's answer is known.
CREATE TABLE IF NOT EXISTS sent (
    message_id TEXT PRIMARY KEY,
    result TEXT
);
CREATE TABLE IF NOT EXISTS history (
    chat TEXT, sender TEXT, id TEXT,
    notification BLOB, -- null once its messages are here
    PRIMARY KEY (chat, sender, id)
);
CREATE TABLE IF NOT EXISTS setting (name TEXT PRIMARY KEY, value TEXT NOT NULL);
";

/// Items per `handover` frame; docs/contract.md § Handover.
const BATCH_ITEMS: i64 = 100;
/// Leaves room in the 1 MiB frame for what is around the items.
const BATCH_BYTES: usize = 1_000_000;

/// The files none of whose messages has it fetched.
const TO_FETCH: &str = "SELECT media_id FROM media GROUP BY media_id HAVING count(file) = 0";

/// The end of a link, on disk so that it goes on after a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// The product asked for it, and the phone still has this device.
    Unlink,
    /// The phone no longer has it; the product has yet to take everything.
    Unlinked,
    /// The same, but the phone ended it.
    LoggedOut,
}

pub struct Journal {
    db: Connection,
    /// Told when there is something new to hand over.
    pub added: Arc<Notify>,
    /// Told when there are new files to fetch.
    pub files_added: Arc<Notify>,
    /// Held by every import under way.
    pub imports: Arc<()>,
    /// The link is ending, and its last file is here: nothing more is taken in.
    closed: Cell<bool>,
}

const CLOSED: &str = "the link is ending";

/// A file the product has yet to get, as one message names it.
pub struct WaitingFile {
    pub copy: i64,
    pub media_id: String,
    pub history: bool,
    /// Whether the product has its message: only then does it take the file.
    pub acked: bool,
    pub mime: String,
    /// Its size on this disk; nothing when it is still to be fetched.
    pub kept: Option<i64>,
}

/// The oldest items, as the JSON the product gets.
#[derive(Debug, PartialEq)]
pub struct Batch {
    pub seq: i64,
    pub items: Vec<String>,
}

impl Journal {
    pub fn open(path: &Path) -> Result<Self> {
        Self::with(Connection::open(path)?)
    }

    fn with(db: Connection) -> Result<Self> {
        db.pragma_update(None, "synchronous", "FULL")?;
        db.execute_batch(SCHEMA)?;
        Ok(Self {
            db,
            added: Arc::default(),
            files_added: Arc::default(),
            imports: Arc::default(),
            closed: Cell::default(),
        })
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

    /// The mode of a new link. History the last link was still to fetch went with it,
    /// and so did the record of what it sent.
    pub fn set_receive(&self, on: bool) -> Result<()> {
        self.closed.set(false);
        self.db.execute_batch(
            "DELETE FROM history; DELETE FROM sent;
             DELETE FROM setting WHERE name IN ('history_since', 'ending');",
        )?;
        self.db.execute(
            "INSERT OR REPLACE INTO setting VALUES ('receive', ?1)",
            [if on { "on" } else { "off" }],
        )?;
        Ok(())
    }

    /// Whose chats these are. Another number's are forgotten: sending to one would
    /// start a conversation.
    pub fn linked_to(&mut self, phone: &str) -> Result<()> {
        let tx = self.db.transaction()?;
        let same: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM setting WHERE name = 'phone' AND value = ?1)",
            [phone],
            |r| r.get(0),
        )?;
        if !same {
            tx.execute_batch("DELETE FROM contact; DELETE FROM former;")?;
            tx.execute(
                "INSERT OR REPLACE INTO setting VALUES ('phone', ?1)",
                [phone],
            )?;
        }
        tx.commit()
    }

    /// The contact behind a `chat_id`, by its id now or one it had.
    pub fn contact(&self, chat_id: &str) -> Result<Option<Contact>> {
        self.db
            .query_row(
                "SELECT lid, phone FROM contact WHERE chat_id =
                 coalesce((SELECT now FROM former WHERE chat_id = ?1), ?1)",
                [chat_id],
                |r| {
                    Ok(Contact {
                        lid: r.get(0)?,
                        phone: r.get(1)?,
                    })
                },
            )
            .optional()
    }

    /// `run` is connected, so the phone can send this link's history. Only the first
    /// time counts.
    pub fn history_can_come(&self) -> Result<()> {
        self.db.execute(
            "INSERT OR IGNORE INTO setting VALUES ('history_since', unixepoch())",
            [],
        )?;
        Ok(())
    }

    /// The connection dropped. If the history had not had its time to begin, it has all
    /// of it again on the next one.
    pub fn history_cut_off(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM setting WHERE name = 'history_since' AND unixepoch() - value < 600",
            [],
        )?;
        Ok(())
    }

    /// Fails when nothing can be written: a full disk still reads.
    pub fn writable(&self) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO setting VALUES ('written', unixepoch())",
            [],
        )?;
        Ok(())
    }

    /// Whether chats may still turn up in this link's history: the phone may not have
    /// sent any yet, or some is still to be read.
    pub fn history_coming(&self) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM history WHERE notification IS NOT NULL)
                 OR NOT EXISTS (SELECT 1 FROM setting WHERE name = 'history_since'
                                AND unixepoch() - value >= 600)",
            [],
            |r| r.get(0),
        )
    }

    /// Whether this link was asked to send this before, and what came of it.
    pub fn sent(&self, message_id: &str) -> Result<Option<Option<String>>> {
        self.db
            .query_row(
                "SELECT result FROM sent WHERE message_id = ?1",
                [message_id],
                |r| r.get(0),
            )
            .optional()
    }

    pub fn set_sent(&self, message_id: &str, result: Option<&str>) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO sent VALUES (?1, ?2)",
            params![message_id, result],
        )?;
        Ok(())
    }

    /// Fails when a send could not be recorded. Writes it as `not_sent`, which is what
    /// a crash here would leave, and takes it back.
    pub fn room_for(&self, message_id: &str, not_sent: &str) -> Result<()> {
        self.set_sent(message_id, Some(not_sent))?;
        let delete = "DELETE FROM sent WHERE message_id = ?1";
        self.db.execute(delete, [message_id]).map(|_| ())
    }

    /// Takes nothing more in, unless a file is still to be fetched. What comes later
    /// stays on the phone, and no message is handed over without its file.
    pub fn close_once_fetched(&self) -> Result<bool> {
        self.closed.set(self.files_to_fetch()? == 0);
        Ok(self.closed.get())
    }

    fn taking_in(&self) -> HookResult<()> {
        if self.closed.get() {
            return Err(CLOSED.into());
        }
        Ok(())
    }

    /// Records what WhatsApp brings, for it to be acked. An error leaves it there.
    pub fn take_in(&mut self, entries: Vec<Entry>) -> HookResult<()> {
        self.taking_in()?;
        Ok(self.record(entries)?)
    }

    /// Writes every entry, or none.
    pub fn record(&mut self, entries: Vec<Entry>) -> Result<()> {
        let tx = self.db.transaction()?;
        write(&tx, entries)?;
        tx.commit()?;
        self.added.notify_one();
        self.files_added.notify_one();
        Ok(())
    }

    /// What to hand over next, or nothing. Its `seq` is its last item's.
    pub fn batch(&self) -> Result<Option<Batch>> {
        let mut query = self
            .db
            .prepare_cached("SELECT seq, json FROM item ORDER BY seq LIMIT ?1")?;
        let mut rows = query.query([BATCH_ITEMS])?;
        let mut batch: Option<Batch> = None;
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let (seq, json): (i64, String) = (row.get(0)?, row.get(1)?);
            bytes += json.len() + 1;
            let batch = batch.get_or_insert(Batch { seq, items: vec![] });
            if !batch.items.is_empty() && bytes > BATCH_BYTES {
                break;
            }
            batch.seq = seq;
            batch.items.push(json);
        }
        Ok(batch)
    }

    /// The product has everything up to `seq`. What it takes to fetch a file stays
    /// until the product has the file as well.
    pub fn taken(&mut self, seq: i64) -> Result<()> {
        self.db.execute("DELETE FROM item WHERE seq <= ?1", [seq])?;
        self.files_added.notify_one();
        Ok(())
    }

    pub fn waiting_files(&self) -> Result<Vec<WaitingFile>> {
        self.db
            .prepare_cached(
                "SELECT copy, media_id, history, mime, length(file),
                        NOT EXISTS (SELECT 1 FROM item WHERE seq = media.item)
                 FROM media ORDER BY copy",
            )?
            .query_map([], |r| {
                Ok(WaitingFile {
                    copy: r.get(0)?,
                    media_id: r.get(1)?,
                    history: r.get(2)?,
                    mime: r.get(3)?,
                    kept: r.get(4)?,
                    acked: r.get(5)?,
                })
            })?
            .collect()
    }

    pub fn file_source(&self, copy: i64) -> Result<Vec<u8>> {
        let query = "SELECT source FROM media WHERE copy = ?1";
        self.db.query_row(query, [copy], |r| r.get(0))
    }

    pub fn kept_file(&self, copy: i64) -> Result<Option<Vec<u8>>> {
        let query = "SELECT file FROM media WHERE copy = ?1";
        self.db.query_row(query, [copy], |r| r.get(0))
    }

    pub fn keep_file(&self, copy: i64, file: &[u8]) -> Result<()> {
        let update = "UPDATE media SET file = ?2 WHERE copy = ?1";
        self.db.execute(update, params![copy, file])?;
        Ok(())
    }

    /// The product has it.
    pub fn file_stored(&self, media_id: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM media WHERE media_id = ?1", [media_id])?;
        Ok(())
    }

    /// It never comes this way. Once no message is left to fetch it by, the product is
    /// told so in its place. A refusal is about the file, so it ends them all.
    pub fn file_unavailable(&mut self, file: &WaitingFile, reason: Unavailable) -> Result<()> {
        let id = &file.media_id;
        let all = reason == Unavailable::Refused;
        let tx = self.db.transaction()?;
        tx.execute(
            "DELETE FROM media WHERE copy = ?1 OR (?2 AND media_id = ?3)",
            params![file.copy, all, id],
        )?;
        let query = "SELECT EXISTS (SELECT 1 FROM media WHERE media_id = ?1)";
        let left: bool = tx.query_row(query, [id], |r| r.get(0))?;
        if !left {
            let media_id = id.clone();
            insert(&tx, &Item::MediaUnavailable { media_id, reason }, None)?;
        }
        tx.commit()?;
        self.added.notify_one();
        Ok(())
    }

    /// How many files are still to be fetched from WhatsApp.
    pub fn files_to_fetch(&self) -> Result<i64> {
        let query = format!("SELECT COUNT(*) FROM ({TO_FETCH})");
        self.db.query_row(&query, [], |r| r.get(0))
    }

    /// The link is over: what was not fetched never comes.
    pub fn give_up_files(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        let ids: Vec<String> = tx
            .prepare(TO_FETCH)?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_>>()?;
        if ids.is_empty() {
            return Ok(());
        }
        for media_id in ids {
            tx.execute("DELETE FROM media WHERE media_id = ?1", [&media_id])?;
            let reason = Unavailable::Failed;
            insert(&tx, &Item::MediaUnavailable { media_id, reason }, None)?;
        }
        tx.commit()?;
        self.added.notify_one();
        Ok(())
    }

    /// How far ending this link has come, when it was asked to end or did.
    pub fn ending(&self) -> Result<Option<Ending>> {
        let value: Option<String> = self
            .db
            .query_row("SELECT value FROM setting WHERE name = 'ending'", [], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(value.map(|value| match value.as_str() {
            "unlink" => Ending::Unlink,
            "logged_out" => Ending::LoggedOut,
            _ => Ending::Unlinked,
        }))
    }

    pub fn set_ending(&self, ending: Option<Ending>) -> Result<()> {
        let value = match ending {
            None => {
                let delete = "DELETE FROM setting WHERE name = 'ending'";
                return self.db.execute(delete, []).map(|_| ());
            }
            Some(Ending::Unlink) => "unlink",
            Some(Ending::Unlinked) => "unlinked",
            Some(Ending::LoggedOut) => "logged_out",
        };
        self.db.execute(
            "INSERT OR REPLACE INTO setting VALUES ('ending', ?1)",
            [value],
        )?;
        Ok(())
    }

    /// Keeps a history notification until its messages are here. One already settled
    /// stays settled: a replay announces it again.
    pub fn expect_history(&self, key: &HistorySyncKey, notification: &[u8]) -> HookResult<()> {
        self.taking_in()?;
        self.db.execute(
            "INSERT OR IGNORE INTO history VALUES (?1, ?2, ?3, ?4)",
            params![key.chat, key.sender, key.id, notification],
        )?;
        Ok(())
    }

    fn expects_history(&self, key: &HistorySyncKey) -> Result<bool> {
        self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM history WHERE chat = ?1 AND sender = ?2 AND id = ?3
                AND notification IS NOT NULL)",
            [&key.chat, &key.sender, &key.id],
            |r| r.get(0),
        )
    }

    fn settle_history(&self, key: &HistorySyncKey) -> Result<()> {
        self.db.execute(
            "UPDATE history SET notification = NULL WHERE chat = ?1 AND sender = ?2 AND id = ?3",
            [&key.chat, &key.sender, &key.id],
        )?;
        Ok(())
    }

    /// The notifications whose messages never came: a crash cut them off.
    pub fn unfinished_history(&self) -> Result<Vec<(HistorySyncKey, Vec<u8>)>> {
        self.db
            .prepare(
                "SELECT chat, sender, id, notification FROM history WHERE notification IS NOT NULL",
            )?
            .query_map([], |r| {
                let [chat, sender, id]: [String; 3] = [r.get(0)?, r.get(1)?, r.get(2)?];
                Ok((HistorySyncKey::new(chat, sender, id), r.get(3)?))
            })?
            .collect()
    }

    /// The link is over: a chunk still on its way is no longer taken.
    pub fn end_history(&self) -> Result<()> {
        let delete = "DELETE FROM history WHERE notification IS NOT NULL";
        self.db.execute(delete, []).map(|_| ())
    }

    /// Whether history is still being written.
    pub fn importing(&self) -> bool {
        Arc::strong_count(&self.imports) > 1
    }

    /// `waiting`, of a journal another process has open: nothing is written.
    pub fn waiting_in(path: &Path) -> Result<i64> {
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        count_waiting(&db)
    }

    /// How much the product has yet to take: items, and files of those it took.
    pub fn waiting(&self) -> Result<i64> {
        count_waiting(&self.db)
    }
}

fn count_waiting(db: &Connection) -> Result<i64> {
    db.query_row(
        "SELECT (SELECT COUNT(*) FROM item) + (SELECT COUNT(DISTINCT media_id) FROM media)",
        [],
        |r| r.get(0),
    )
}

/// Writes a history chunk's messages, then settles its notification. Locks for one
/// chat at a time, so new messages do not wait for the whole chunk. Returns how
/// many chats could not be read; asking again would bring the same bytes. Nothing
/// when the chunk is not waited for: it was settled, or its link is over. One
/// import runs at a time: a replay and WhatsApp's own delivery can overlap, and the
/// second must find the notification settled.
pub fn import_history(
    journal: &Mutex<Journal>,
    key: &HistorySyncKey,
    compressed: &[u8],
) -> HookResult<Option<usize>> {
    static ONE: Mutex<()> = Mutex::new(());
    let _importing = journal.lock().unwrap().imports.clone();
    let _one = ONE.lock().unwrap();
    if !journal.lock().unwrap().expects_history(key)? {
        return Ok(None);
    }
    let mut chats = HistorySyncStream::new(compressed, MAX_DECOMPRESSED);
    while let Some(conversation) = chats.next_conversation()? {
        let entries = history(&conversation);
        journal.lock().unwrap().take_in(entries)?;
        // The lock is not fair: leave a new message time to take it.
        std::thread::sleep(Duration::from_millis(1));
    }
    journal.lock().unwrap().settle_history(key)?;
    Ok(Some(chats.skipped_conversations()))
}

fn write(tx: &Transaction, entries: Vec<Entry>) -> Result<()> {
    for mut entry in entries {
        let (chat_id, chats) = meet(tx, &entry)?;
        for chat in chats {
            insert(tx, &chat, None)?;
        }
        entry.item.set_chat_id(&chat_id);
        insert(tx, &entry.item, entry.source.as_deref())?;
    }
    Ok(())
}

fn insert(tx: &Transaction, item: &Item, source: Option<&[u8]>) -> Result<()> {
    let json = serde_json::to_string(item).expect("items are plain data");
    // No honest item comes near this, and one that never fits a frame would hold up
    // everything after it for good.
    if json.len() > BATCH_BYTES {
        crate::warn(
            "item too big to hand over; dropped",
            serde_json::json!({"bytes": json.len()}),
        );
        return Ok(());
    }
    tx.prepare_cached("INSERT INTO item (json) VALUES (?1)")?
        .execute([&json])?;
    if let (Some(source), Some(media)) = (source, item.media()) {
        let history = matches!(item, Item::Message { history: true, .. });
        tx.prepare_cached(
            "INSERT INTO media (media_id, item, source, mime, history)
             VALUES (?1, last_insert_rowid(), ?2, ?3, ?4)",
        )?
        .execute(params![media.media_id, source, media.mime, history])?;
    }
    Ok(())
}

/// Merges what an entry says about its contact into what is known. Returns the
/// contact's id, and a `chat` item for each contact the product must learn about.
/// History only fills gaps: it can be older than what is known.
fn meet(tx: &Transaction, entry: &Entry) -> Result<(String, Vec<Item>)> {
    let contact = &entry.contact;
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
    let (mut same, mut former): (Vec<Row>, Vec<Row>) = known
        .into_iter()
        .partition(|(_, lid, ..)| lid.is_none() || contact.lid.is_none() || *lid == contact.lid);

    // History can pair a contact with a phone that was theirs once. When either has
    // another partner by now, the old pairing says nothing.
    let mut phone = contact.phone.clone();
    let has_another = |r: &Row| r.1.is_some() && r.2.is_some() && r.2 != phone;
    if entry.history && phone.is_some() && (!former.is_empty() || same.iter().any(has_another)) {
        phone = None;
        former.clear();
        same.retain(|(_, lid, ..)| *lid == contact.lid);
    }
    let old = |pick: fn(&Row) -> &Option<String>| same.iter().find_map(|r| pick(r).clone());
    let merged = Contact {
        lid: contact.lid.clone().or_else(|| old(|r| &r.1)),
        phone: phone.or_else(|| old(|r| &r.2)),
    };
    let name = newer(entry.name.clone(), old(|r| &r.3), entry.history);
    let chat_id = merged.chat_id();
    let row = (
        chat_id.clone(),
        merged.lid.clone(),
        merged.phone.clone(),
        name.clone(),
    );
    if same == [row] {
        return Ok((chat_id, vec![]));
    }
    for (id, ..) in &same {
        tx.execute("DELETE FROM contact WHERE chat_id = ?1", [id])?;
    }
    let mut chats = vec![];
    for (id, _, _, name) in former {
        tx.execute("UPDATE contact SET phone = NULL WHERE chat_id = ?1", [&id])?;
        chats.push(Item::Chat {
            chat_id: id,
            phone: None,
            name,
            replaces: vec![],
        });
    }
    tx.execute(
        "INSERT INTO contact VALUES (?1, ?2, ?3, ?4)",
        params![chat_id, merged.lid, merged.phone, name],
    )?;
    let replaces: Vec<String> = same
        .into_iter()
        .map(|(id, ..)| id)
        .filter(|id| *id != chat_id)
        .collect();
    tx.execute("DELETE FROM former WHERE chat_id = ?1", [&chat_id])?;
    for old in &replaces {
        tx.execute("UPDATE former SET now = ?2 WHERE now = ?1", [old, &chat_id])?;
        tx.execute(
            "INSERT OR REPLACE INTO former VALUES (?1, ?2)",
            [old, &chat_id],
        )?;
    }
    chats.push(Item::Chat {
        chat_id: chat_id.clone(),
        phone: merged.phone,
        name,
        replaces,
    });
    Ok((chat_id, chats))
}

fn newer(said: Option<String>, known: Option<String>, history: bool) -> Option<String> {
    if history {
        known.or(said)
    } else {
        said.or(known)
    }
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
            history: false,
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
    fn an_old_id_still_leads_to_its_contact_until_someone_else_has_it() {
        let mut j = journal();
        let phone = Some("5491112345678");
        let lid = |j: &Journal, id: &str| j.contact(id).unwrap().map(|c| c.lid);
        j.record(vec![entry(None, phone, "A")]).unwrap();
        j.record(vec![entry(Some("1"), phone, "B")]).unwrap();
        assert_eq!(lid(&j, "pn:5491112345678"), Some(Some("1".into())));
        // The phone moves on: the old id is still the first person's.
        j.record(vec![entry(Some("2"), phone, "C")]).unwrap();
        assert_eq!(lid(&j, "pn:5491112345678"), Some(Some("1".into())));
        assert_eq!(lid(&j, "lid:3"), None);
        // And on again, to someone known by it alone: now it is theirs.
        j.record(vec![entry(Some("2"), Some("5491100000000"), "D")])
            .unwrap();
        j.record(vec![entry(None, phone, "E")]).unwrap();
        assert_eq!(lid(&j, "pn:5491112345678"), Some(None));

        // Another number starts with no chats; the same one keeps them.
        j.linked_to("5491187654321").unwrap();
        assert_eq!(lid(&j, "lid:1"), None);
        j.record(vec![entry(Some("1"), None, "D")]).unwrap();
        j.linked_to("5491187654321").unwrap();
        assert_eq!(lid(&j, "lid:1"), Some(Some("1".into())));
    }

    #[test]
    fn a_phone_given_to_someone_else_is_not_the_same_chat() {
        let mut j = journal();
        let phone = Some("5491112345678");
        j.record(vec![entry(Some("1"), phone, "A")]).unwrap();
        j.record(vec![entry(Some("2"), phone, "B")]).unwrap();
        j.record(vec![entry(Some("1"), None, "C")]).unwrap();
        let got = items(&j);
        // The former owner is announced without the phone, the new one with it.
        assert_eq!(
            (&got[2]["chat_id"], &got[2]["phone"]),
            (&json!("lid:1"), &Value::Null)
        );
        assert_eq!(
            (&got[3]["chat_id"], &got[3]["phone"], &got[3]["replaces"]),
            (&json!("lid:2"), &json!("5491112345678"), &json!([]))
        );
        assert_eq!(got.last().unwrap()["chat_id"], "lid:1");
    }

    #[test]
    fn a_batch_holds_100_items_and_leaves_once_taken() {
        let mut j = journal();
        let ids: Vec<_> = (0..150).map(|i| i.to_string()).collect();
        let all = ids.iter().map(|id| entry(Some("1"), None, id));
        j.record(all.collect()).unwrap();
        let first = j.batch().unwrap().unwrap();
        assert_eq!(first.items.len(), 100);
        // Until taken, the same batch comes again.
        assert_eq!(j.batch().unwrap().unwrap(), first);
        j.taken(first.seq).unwrap();
        let second = j.batch().unwrap().unwrap();
        // 150 messages and their chat.
        assert_eq!(second.items.len(), 51);
        assert!(second.items[0].contains("\"99\""));
        j.taken(second.seq).unwrap();
        assert_eq!(j.batch().unwrap(), None);
    }

    #[test]
    fn a_batch_of_the_longest_texts_fits_a_frame() {
        let mut j = journal();
        let long = |id: &str| {
            let mut entry = entry(Some("1"), None, id);
            let Item::Message { content, .. } = &mut entry.item else {
                unreachable!()
            };
            // The costliest character: six bytes once escaped.
            *content = Content::Text {
                text: "\u{1}".repeat(crate::contract::MAX_TEXT_CHARS),
                truncated: true,
            };
            entry
        };
        j.record(vec![long("A"), long("B"), long("C")]).unwrap();
        let batch = j.batch().unwrap().unwrap();
        assert_eq!(batch.items.len(), 3); // the chat and two texts
        assert!(batch.items.join(",").len() < 1024 * 1024 - 1024);
    }

    #[test]
    fn an_item_too_big_for_a_frame_does_not_hold_up_the_rest() {
        let mut j = journal();
        let big = entry(Some("1"), None, &"A".repeat(2 * BATCH_BYTES));
        j.record(vec![big, entry(Some("1"), None, "B")]).unwrap();
        let batch = j.batch().unwrap().unwrap();
        assert_eq!(batch.items.len(), 2); // the chat and B
        assert!(batch.items[1].contains("\"B\""));
    }

    fn photo(id: &str, media_id: &str) -> Entry {
        let mut photo = entry(Some("1"), None, id);
        photo.source = Some(b"where".to_vec());
        let Item::Message { content, .. } = &mut photo.item else {
            unreachable!()
        };
        *content = Content::Image {
            media: crate::contract::Media {
                media_id: media_id.into(),
                mime: "image/jpeg".into(),
                size: 1,
            },
            text: None,
            truncated: false,
        };
        photo
    }

    #[test]
    fn a_file_still_waits_after_its_message_is_taken() {
        let mut j = journal();
        j.record(vec![photo("A", "9f86")]).unwrap();
        let seq = j.batch().unwrap().unwrap().seq;
        j.taken(seq).unwrap();
        assert_eq!((j.batch().unwrap(), j.waiting().unwrap()), (None, 1));
    }

    #[test]
    fn once_the_last_file_is_here_nothing_more_is_taken_in() {
        let mut j = journal();
        j.take_in(vec![photo("A", "a")]).unwrap();
        assert!(!j.close_once_fetched().unwrap());
        j.take_in(vec![photo("B", "b")]).unwrap();
        for id in ["a", "b"] {
            j.file_stored(id).unwrap();
        }
        assert!(j.close_once_fetched().unwrap());
        let before = j.waiting().unwrap();
        assert!(j.take_in(vec![photo("C", "c")]).is_err());
        assert_eq!(j.waiting().unwrap(), before);
        // The next link starts afresh.
        j.set_receive(true).unwrap();
        j.take_in(vec![photo("C", "c")]).unwrap();
    }

    #[test]
    fn history_cut_off_before_it_began_has_its_time_again() {
        let j = journal();
        let connected_ago = |seconds: i64| {
            let set = "INSERT OR REPLACE INTO setting VALUES ('history_since', unixepoch() - ?1)";
            j.db.execute(set, [seconds]).unwrap();
        };
        connected_ago(700);
        assert!(!j.history_coming().unwrap());
        j.history_cut_off().unwrap();
        assert!(!j.history_coming().unwrap());
        connected_ago(100);
        j.history_cut_off().unwrap();
        j.history_can_come().unwrap();
        // Its time starts at that connection, not at the first.
        let later = "UPDATE setting SET value = value - 550 WHERE name = 'history_since'";
        j.db.execute(later, []).unwrap();
        assert!(j.history_coming().unwrap());
    }

    #[test]
    fn a_new_link_does_not_wait_for_the_last_ones_history() {
        let j = journal();
        let key = HistorySyncKey::new("c", "s", "i");
        j.expect_history(&key, b"n").unwrap();
        j.set_receive(true).unwrap();
        assert_eq!(j.unfinished_history().unwrap(), []);
    }

    #[test]
    fn history_does_not_merge_a_contact_into_their_former_phone() {
        let mut j = journal();
        j.record(vec![
            entry(Some("1"), Some("5491187654321"), "A"),
            entry(None, Some("5491112345678"), "B"),
        ])
        .unwrap();
        let mut old = entry(Some("1"), Some("5491112345678"), "C");
        old.history = true;
        j.record(vec![old]).unwrap();
        let got = items(&j);
        // No new `chat` item: nothing was learnt, and nothing was replaced.
        assert_eq!((got.len(), &got[4]["chat_id"]), (5, &json!("lid:1")));
        j.record(vec![entry(None, Some("5491112345678"), "D")])
            .unwrap();
        assert_eq!(items(&j)[5]["chat_id"], "pn:5491112345678");
    }

    #[test]
    fn history_does_not_give_a_phone_back_to_its_former_owner() {
        let mut j = journal();
        let phone = Some("5491112345678");
        j.record(vec![entry(Some("2"), phone, "A")]).unwrap();
        let mut old = entry(Some("1"), phone, "B");
        old.history = true;
        j.record(vec![old]).unwrap();
        j.record(vec![entry(None, phone, "C")]).unwrap();
        assert_eq!(items(&j).last().unwrap()["chat_id"], "lid:2");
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
            // The contact's name changed over time; ours is never theirs.
            info.push_name = Some(if from_me { "Us" } else { text }.into());
            info.status = from_me.then_some(Status::READ);
            let mut entry = wa::HistorySyncMsg::default();
            entry.message = MessageField::some(info);
            entry
        };
        let chat = |id: &str| {
            let mut chat = wa::Conversation::default();
            chat.id = id.into();
            chat.messages = vec![
                message("C", true, 30, "third"),
                message("B", false, 20, "second"),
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
        let journal = Mutex::new(journal());
        let key = HistorySyncKey::new("c", "s", "i");
        let unfinished = || journal.lock().unwrap().unfinished_history().unwrap();
        journal.lock().unwrap().expect_history(&key, b"n").unwrap();
        // A chunk that cannot be read settles nothing and writes nothing.
        assert!(import_history(&journal, &key, b"not zlib").is_err());
        assert_eq!(unfinished(), [(key.clone(), b"n".to_vec())]);
        assert_eq!(journal.lock().unwrap().waiting().unwrap(), 0);

        let import = || import_history(&journal, &key, &chunk()).unwrap();
        assert_eq!(import(), Some(0));
        assert!(unfinished().is_empty());
        // Settled: a second copy of the same chunk adds nothing.
        journal.lock().unwrap().expect_history(&key, b"n").unwrap();
        assert_eq!(import(), None);
        let j = journal.into_inner().unwrap();
        // The contact's newest name in the chunk, announced once.
        assert_eq!(items(&j)[0]["name"], "second");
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
                (json!("message"), json!("third"), Value::Null),
                (json!("receipt"), Value::Null, json!("read")),
            ]
        );
    }

    #[test]
    fn a_history_chunk_that_comes_after_the_end_is_not_taken() {
        let journal = Mutex::new(journal());
        let key = HistorySyncKey::new("c", "s", "i");
        journal.lock().unwrap().expect_history(&key, b"n").unwrap();
        journal.lock().unwrap().end_history().unwrap();
        assert_eq!(import_history(&journal, &key, &chunk()).unwrap(), None);
        assert_eq!(journal.lock().unwrap().waiting().unwrap(), 0);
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
        assert!(j.receive().unwrap());
        assert_eq!(items(&j)[1]["message_id"], "A");
        drop(j);
        std::fs::remove_file(&path).unwrap();
    }
}
