//! The product's sends and read receipts, one at a time (docs/contract.md § Sends).
//! A send is on disk before it goes out: after a crash nothing proves whether the
//! customer got it, so it is answered `unknown` and never sent a second time.

use crate::contract::SendError;
use crate::contract::{Content, MAX_TEXT_CHARS, Media, Read, Send, SendResult, SendStatus, Status};
use crate::journal::Journal;
use crate::logic::{parse_phone, send_gap, typing_duration};
use crate::product::Inbox;
use crate::receive::Contact;
use crate::{info, warn};
use serde::Deserialize as _;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until};
use whatsapp_rust::prelude::{Jid, MessageBuilderExt as _};
use whatsapp_rust::waproto::whatsapp as wa;

/// How long an unknown chat may still turn up in the history that is arriving.
const HISTORY: Duration = Duration::from_secs(600);

/// The WhatsApp side of a send.
#[async_trait::async_trait]
pub trait Number: std::marker::Send + Sync {
    /// Waits until sends can go out, and says on which connection. Nothing when this
    /// link never will again.
    async fn ready(&self) -> Option<u64>;
    /// Shows "typing…" for this long. This, a send and a read go out on that
    /// connection or not at all.
    async fn typing(&self, on: u64, to: &Jid, time: Duration);
    /// Uploads a file and builds the message that carries it.
    async fn file_message(&self, content: &Content, file: Vec<u8>) -> Option<wa::Message>;
    async fn send(&self, on: u64, to: &Jid, message_id: &str, message: wa::Message) -> SendStatus;
    /// False when it is worth trying again.
    async fn read(&self, on: u64, chat: &Jid, message_ids: &[String]) -> bool;
}

pub struct Sender<N> {
    pub number: N,
    pub inbox: Arc<Inbox>,
    pub journal: Arc<Mutex<Journal>>,
    pub status: watch::Receiver<Status>,
    pub answers: mpsc::UnboundedSender<String>,
    /// The product's connection now.
    pub connection: Arc<AtomicU64>,
    pub next: Instant,
}

impl<N: Number> Sender<N> {
    pub async fn run(mut self, mut asks: mpsc::UnboundedReceiver<(u64, Value)>) {
        while let Some((connection, frame)) = asks.recv().await {
            // The product asked this again when it reconnected.
            if connection != self.connection.load(Ordering::SeqCst) {
                continue;
            }
            // The journal failed before anything went out. The product waits for its
            // answer, so go on trying: a full disk gets emptied.
            while let Err(e) = self.act(&frame).await {
                journal_failed(&e);
                sleep(Duration::from_secs(30)).await;
            }
        }
    }

    async fn act(&mut self, frame: &Value) -> rusqlite::Result<()> {
        if frame["type"] == "read" {
            self.read(frame).await
        } else {
            self.answer(frame).await
        }
    }

    async fn answer(&mut self, frame: &Value) -> rusqlite::Result<()> {
        let Some(id) = frame["message_id"].as_str().map(String::from) else {
            warn("a send without message_id", json!({}));
            return Ok(());
        };
        let link = self.status.borrow().link_id.clone();
        if link.is_none() || frame["link_id"].as_str() != link.as_deref() {
            self.tell(&result(&id, SendStatus::failed(SendError::StaleLink)));
            return Ok(());
        }
        let before = self.journal.lock().unwrap().sent(&id)?;
        let answer = match before {
            Some(Some(answer)) => answer,
            // It was going out when the last process ended.
            Some(None) => result(&id, SendStatus::Unknown),
            None => {
                let outcome = self.send(&id, frame).await?;
                let refused = outcome.is_err();
                let answer = result(&id, outcome.unwrap_or_else(SendStatus::failed));
                // On disk before it is told: a result is final, and once its chat turns
                // up a refused send would go out. What went out is told regardless.
                match self.journal.lock().unwrap().set_sent(&id, Some(&answer)) {
                    Err(e) if refused => return Err(e),
                    Err(e) => journal_failed(&e),
                    Ok(()) => {}
                }
                answer
            }
        };
        self.tell(&answer);
        Ok(())
    }

    /// What came of handing it to WhatsApp, or why it never was.
    async fn send(
        &mut self,
        id: &str,
        frame: &Value,
    ) -> rusqlite::Result<Result<SendStatus, SendError>> {
        let link = self.status.borrow().link_id.clone();
        let Some(send) = Send::deserialize(frame).ok().filter(valid) else {
            return Ok(Err(SendError::Invalid));
        };
        if let Err(e) = self.find_chat(&send.chat_id).await? {
            return Ok(Err(e));
        }
        let (media, text) = match &send.content {
            Content::Text { text, .. } => (None, text.as_str()),
            Content::Image { media, text, .. } | Content::Document { media, text, .. } => {
                (Some(media), text.as_deref().unwrap_or_default())
            }
            Content::Voice { media, .. } => (Some(media), ""),
            Content::Unsupported { .. } => return Ok(Err(SendError::Invalid)),
        };
        if self.number.ready().await.is_none() {
            return Ok(Err(SendError::NotSent));
        }
        // Before anything shows on the contact's phone: with a full disk this is tried
        // again and again.
        self.journal.lock().unwrap().writable()?;
        let message = match media {
            None => wa::Message::text(text.to_string()),
            Some(media) => {
                let Some(file) = self.file(media).await else {
                    return Ok(Err(SendError::MediaUnavailable));
                };
                let Some(message) = self.number.file_message(&send.content, file).await else {
                    return Ok(Err(SendError::NotSent));
                };
                message
            }
        };
        sleep_until(self.next).await;
        let typing = typing_duration(text, rand::random());
        // WhatsApp can be away for hours in between, and a phone pass to someone else.
        // So the message goes out on the connection that showed the typing, to an
        // address that is still the chat's.
        let (on, to) = loop {
            let Some(connection) = self.number.ready().await else {
                return Ok(Err(SendError::NotSent));
            };
            // Another number can have been linked meanwhile.
            if self.status.borrow().link_id != link {
                return Ok(Err(SendError::NotSent));
            }
            let Some(to) = self.address(&send.chat_id)? else {
                return Ok(Err(SendError::UnknownChat));
            };
            // As above, now for the record itself, and after any wait.
            let not_sent = result(id, SendStatus::failed(SendError::NotSent));
            self.journal.lock().unwrap().room_for(id, &not_sent)?;
            self.number.typing(connection, &to, typing).await;
            if self.number.ready().await != Some(connection) {
                continue;
            }
            // Under one lock, so nothing received in between can move the phone.
            let journal = self.journal.lock().unwrap();
            if self.address_in(&journal, &send.chat_id)?.as_ref() == Some(&to) {
                journal.set_sent(id, None)?;
                break (connection, to);
            }
        };
        info(
            "sending",
            json!({"id": id, "text_chars": text.chars().count(), "file": media.is_some()}),
        );
        let status = self.number.send(on, &to, id, message).await;
        self.next = Instant::now() + send_gap(rand::random());
        info("send done", json!({"id": id, "result": status}));
        Ok(Ok(status))
    }

    /// Three tries: the product has it from before the send until the result.
    async fn file(&self, media: &Media) -> Option<Vec<u8>> {
        for wait in [0, 2, 10] {
            sleep(Duration::from_secs(wait)).await;
            let (inbox, id) = (self.inbox.clone(), media.media_id.clone());
            let file = tokio::task::spawn_blocking(move || inbox.file(&id)).await;
            if let Ok(Some(file)) = file {
                return Some(file);
            }
        }
        None
    }

    /// The address of a chat that exists. With receive off only the product knows, so
    /// it answers for it and names the phone.
    fn address_in(&self, journal: &Journal, chat_id: &str) -> rusqlite::Result<Option<Jid>> {
        if self.status.borrow().receive != Some(true) {
            let phone = chat_id
                .strip_prefix("pn:")
                .and_then(|p| parse_phone(p).ok());
            return Ok(phone.map(Jid::pn));
        }
        // The lid goes first: it stays the person's when the phone moves on.
        let contact = journal.contact(chat_id)?;
        Ok(contact.and_then(|Contact { lid, phone }| lid.map(Jid::lid).or(phone.map(Jid::pn))))
    }

    fn address(&self, chat_id: &str) -> rusqlite::Result<Option<Jid>> {
        self.address_in(&self.journal.lock().unwrap(), chat_id)
    }

    /// Waits for a chat not known yet, which may come with the history still arriving.
    /// Its time only runs while WhatsApp is connected, over as many connections as that
    /// takes: the other sends wait too.
    async fn find_chat(&self, chat_id: &str) -> rusqlite::Result<Result<(), SendError>> {
        let look = Duration::from_secs(1);
        let (mut seen, mut left, mut on) = (None, HISTORY, None);
        loop {
            let Some(connection) = self.number.ready().await else {
                return Ok(Err(SendError::NotSent));
            };
            // One that dropped meanwhile was not there all that time.
            if on.replace(connection) == Some(connection) {
                left = left.saturating_sub(look);
            }
            let (progress, receive) = {
                let status = self.status.borrow();
                (status.history_progress, status.receive == Some(true))
            };
            if progress != seen {
                (seen, left) = (progress, HISTORY);
            }
            // This before the chat: the last of the history can come in between.
            let coming = progress.is_some() || self.journal.lock().unwrap().history_coming()?;
            if self.address(chat_id)?.is_some() {
                return Ok(Ok(()));
            }
            if !receive || !coming || left.is_zero() {
                return Ok(Err(SendError::UnknownChat));
            }
            sleep(look).await;
        }
    }

    async fn read(&self, frame: &Value) -> rusqlite::Result<()> {
        let Ok(mut read) = Read::deserialize(frame) else {
            warn("a read that cannot be read", json!({}));
            return Ok(());
        };
        let (link, receive) = {
            let status = self.status.borrow();
            (status.link_id.clone(), status.receive == Some(true))
        };
        if receive && link.as_ref() == Some(&read.link_id) && read.message_ids.len() <= 256 {
            let mut done = false;
            for wait in [0, 5, 30] {
                sleep(Duration::from_secs(wait)).await;
                let ready = self.number.ready().await;
                let ready = ready.filter(|_| self.status.borrow().link_id == link);
                done = match (self.address(&read.chat_id)?, ready) {
                    (Some(chat), Some(on)) => self.number.read(on, &chat, &read.message_ids).await,
                    (Some(_), None) => false,
                    (None, _) => true,
                };
                if done || ready.is_none() {
                    break;
                }
            }
            if !done {
                // Unanswered, the product asks again on its next connection.
                return Ok(());
            }
        }
        read.frame = "read_done".into();
        self.tell(&serde_json::to_string(&read).expect("plain data"));
        Ok(())
    }

    fn tell(&self, answer: &str) {
        let _ = self.answers.send(answer.into());
    }
}

fn journal_failed(e: &rusqlite::Error) {
    crate::error("journal failed", json!({"err": crate::sqlite_code(e)}));
}

fn result(message_id: &str, status: SendStatus) -> String {
    let at = chrono::Utc::now().timestamp_millis();
    serde_json::to_string(&SendResult {
        message_id,
        status,
        at,
    })
    .expect("plain data")
}

fn valid(send: &Send) -> bool {
    let hex = |s: &str, length: usize, letters: fn(&u8) -> bool| {
        s.len() == length && s.bytes().all(|b| b.is_ascii_digit() || letters(&b))
    };
    let id = send.message_id.strip_prefix("3EB0");
    let short = |text: &str| text.chars().count() <= MAX_TEXT_CHARS;
    let media = |media: &Media| hex(&media.media_id, 64, |b| matches!(b, b'a'..=b'f'));
    let caption = |text: &Option<String>| text.as_deref().is_none_or(short);
    id.is_some_and(|id| hex(id, 18, |b| matches!(b, b'A'..=b'F')))
        && match &send.content {
            Content::Text { text, .. } => short(text) && !text.trim().is_empty(),
            Content::Image { media: m, text, .. } => {
                media(m) && caption(text) && ["image/jpeg", "image/png"].contains(&&*m.mime)
            }
            Content::Document {
                media: m,
                text,
                file_name,
                ..
            } => media(m) && caption(text) && short(file_name),
            Content::Voice { media: m, .. } => media(m) && m.mime.starts_with("audio/ogg"),
            Content::Unsupported { .. } => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Item, WhatsApp};
    use crate::receive::Entry;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    /// Records what reaches WhatsApp.
    struct Fake {
        sent: Arc<Mutex<Vec<String>>>,
        /// None: WhatsApp never answers, and read receipts fail.
        answer: Option<SendStatus>,
        ready: bool,
        away: Arc<AtomicBool>,
        connection: Arc<AtomicU64>,
        /// Happens once, while "typing…" shows.
        meanwhile: Mutex<Option<Box<dyn FnOnce() + std::marker::Send>>>,
    }

    #[async_trait::async_trait]
    impl Number for Fake {
        async fn ready(&self) -> Option<u64> {
            while self.away.load(Ordering::SeqCst) {
                sleep(Duration::from_secs(1)).await;
            }
            let connection = self.connection.load(Ordering::SeqCst);
            self.ready.then_some(connection)
        }
        async fn typing(&self, _: u64, to: &Jid, time: Duration) {
            self.sent.lock().unwrap().push(format!("typing {to}"));
            sleep(time).await;
            if let Some(meanwhile) = self.meanwhile.lock().unwrap().take() {
                meanwhile();
            }
        }
        async fn file_message(&self, _: &Content, _: Vec<u8>) -> Option<wa::Message> {
            Some(wa::Message::default())
        }
        async fn send(&self, on: u64, to: &Jid, id: &str, _: wa::Message) -> SendStatus {
            assert_eq!(on, self.connection.load(Ordering::SeqCst));
            self.sent.lock().unwrap().push(format!("{id} to {to}"));
            match &self.answer {
                Some(answer) => answer.clone(),
                None => std::future::pending().await,
            }
        }
        async fn read(&self, _: u64, chat: &Jid, ids: &[String]) -> bool {
            self.sent
                .lock()
                .unwrap()
                .push(format!("read {chat} {ids:?}"));
            self.answer.is_some()
        }
    }

    struct Test {
        asks: mpsc::UnboundedSender<(u64, Value)>,
        journal: Arc<Mutex<Journal>>,
        answers: mpsc::UnboundedReceiver<String>,
        status: watch::Sender<Status>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    const ID: &str = "3EB0A1B2C3D4E5F6A7B8C9";

    fn chat(lid: Option<&str>, phone: Option<&str>) -> Entry {
        Entry {
            contact: Contact {
                lid: lid.map(Into::into),
                phone: phone.map(Into::into),
            },
            name: None,
            item: Item::Receipt {
                chat_id: String::new(),
                message_ids: vec![],
                status: crate::contract::ReceiptStatus::Read,
                at: 1,
            },
            history: false,
            source: None,
        }
    }

    fn journal(first: Entry) -> Arc<Mutex<Journal>> {
        let mut journal = Journal::open(Path::new(":memory:")).unwrap();
        journal.record(vec![first]).unwrap();
        Arc::new(Mutex::new(journal))
    }

    fn test() -> Test {
        test_with(|_| {})
    }

    fn test_with(change: impl FnOnce(&mut Fake)) -> Test {
        start(journal(chat(Some("1"), Some("5491112345678"))), change)
    }

    /// Starts a sender on a journal, as a new process does.
    fn start(journal: Arc<Mutex<Journal>>, change: impl FnOnce(&mut Fake)) -> Test {
        let (status, statuses) = watch::channel(Status {
            whatsapp: WhatsApp::Connected,
            link_id: Some("link".into()),
            receive: Some(true),
            ..Default::default()
        });
        let (tell, answers) = mpsc::unbounded_channel();
        let sent = Arc::<Mutex<Vec<String>>>::default();
        let mut number = Fake {
            sent: sent.clone(),
            answer: Some(SendStatus::Sent),
            ready: true,
            away: Arc::default(),
            connection: Arc::default(),
            meanwhile: Mutex::default(),
        };
        change(&mut number);
        let sender = Sender {
            number,
            inbox: Arc::new(serde_json::from_value(json!({"url": "", "token": ""})).unwrap()),
            journal: journal.clone(),
            status: statuses,
            answers: tell,
            connection: Arc::default(),
            next: Instant::now(),
        };
        let (asks, asked) = mpsc::unbounded_channel();
        tokio::spawn(sender.run(asked));
        Test {
            asks,
            journal,
            answers,
            status,
            sent,
        }
    }

    impl Test {
        async fn ask(&mut self, change: Value) -> Value {
            self.put(change);
            let answer = self.answers.recv().await.unwrap();
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(answer["type"], "send_result");
            answer
        }
        fn put(&self, change: Value) {
            let mut frame = json!({
                "type": "send", "link_id": "link", "chat_id": "lid:1", "message_id": ID,
                "kind": "text", "text": "Hello"
            });
            let change = change.as_object().unwrap().clone();
            frame.as_object_mut().unwrap().extend(change);
            self.asks.send((0, frame)).unwrap();
        }
        fn sent(&self) -> Vec<String> {
            std::mem::take(&mut self.sent.lock().unwrap())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_reply_goes_out_once_however_often_it_is_asked() {
        let mut test = test();
        let answer = test.ask(json!({})).await;
        assert_eq!(
            (&answer["status"], &answer["message_id"]),
            (&json!("sent"), &json!(ID))
        );
        assert_eq!(
            test.sent(),
            ["typing 1@lid".to_string(), format!("{ID} to 1@lid")]
        );
        assert_eq!(test.ask(json!({})).await, answer);
        assert_eq!(test.sent(), [""; 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn one_cut_off_while_going_out_is_unknown_and_stays_so() {
        let cut = test_with(|number| number.answer = None);
        cut.put(json!({}));
        sleep(Duration::from_secs(60)).await;
        assert_eq!(cut.sent().len(), 2);

        let mut next = start(cut.journal.clone(), |_| {});
        assert_eq!(next.ask(json!({})).await["status"], "unknown");
        assert_eq!(next.ask(json!({})).await["status"], "unknown");
        assert_eq!(next.sent(), [""; 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_phone_that_passes_to_someone_else_meanwhile_does_not_get_the_reply() {
        let phone = Some("5491112345678");
        let journal = journal(chat(None, phone));
        let learns = journal.clone();
        let mut test = start(journal, |number| {
            *number.meanwhile.get_mut().unwrap() = Some(Box::new(move || {
                let chats = vec![chat(Some("1"), phone), chat(Some("2"), phone)];
                learns.lock().unwrap().record(chats).unwrap();
            }));
        });
        test.ask(json!({"chat_id": "pn:5491112345678"})).await;
        let sent = test.sent();
        assert_eq!(sent[1..], ["typing 1@lid".into(), format!("{ID} to 1@lid")]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_while_typing_types_again() {
        let mut test = test_with(|number| {
            let connection = number.connection.clone();
            *number.meanwhile.get_mut().unwrap() = Some(Box::new(move || {
                connection.fetch_add(1, Ordering::SeqCst);
            }));
        });
        test.ask(json!({})).await;
        assert_eq!(
            test.sent(),
            ["typing 1@lid", "typing 1@lid", &format!("{ID} to 1@lid")]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn what_an_earlier_connection_asked_waits_to_be_asked_again() {
        let mut test = test();
        let old = json!({"type": "send", "message_id": "old"});
        test.asks.send((7, old)).unwrap();
        assert_eq!(test.ask(json!({})).await["message_id"], ID);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_is_written_before_it_is_told_and_a_sent_one_told_regardless() {
        let dir = std::env::temp_dir().join(format!("grimstroke-sender-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("journal.db");
        let mut journal = Journal::open(&path).unwrap();
        journal.record(vec![chat(Some("1"), None)]).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        other
            .execute_batch(
                "CREATE TRIGGER full BEFORE INSERT ON sent WHEN NEW.result NOT LIKE '%not_sent%'
                 BEGIN SELECT RAISE(ABORT, 'full'); END;",
            )
            .unwrap();
        let mut test = start(Arc::new(Mutex::new(journal)), |_| {});
        assert_eq!(test.ask(json!({})).await["status"], "sent");
        test.put(json!({"message_id": "3EB0"}));
        sleep(Duration::from_secs(45)).await;
        assert!(test.answers.try_recv().is_err());
        other.execute_batch("DROP TRIGGER full").unwrap();
        let answer = test.answers.recv().await.unwrap();
        assert!(answer.contains("invalid"), "{answer}");
        drop((test, other));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn while_nothing_can_be_written_the_contact_sees_nothing() {
        let dir = std::env::temp_dir().join(format!("grimstroke-full-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("journal.db");
        let mut journal = Journal::open(&path).unwrap();
        journal.record(vec![chat(Some("1"), None)]).unwrap();
        let other = rusqlite::Connection::open(&path).unwrap();
        let full = |table: &str| {
            format!(
                "CREATE TRIGGER full_{table} BEFORE INSERT ON {table}
                 BEGIN SELECT RAISE(ABORT, 'full'); END;"
            )
        };
        other
            .execute_batch(&(full("sent") + &full("setting")))
            .unwrap();
        let mut test = start(Arc::new(Mutex::new(journal)), |_| {});
        test.put(json!({}));
        sleep(Duration::from_secs(300)).await;
        assert_eq!(test.sent(), [""; 0]);
        // Room for a setting, and none for the record of the send.
        other.execute_batch("DROP TRIGGER full_setting").unwrap();
        sleep(Duration::from_secs(300)).await;
        assert_eq!(test.sent(), [""; 0]);
        other.execute_batch("DROP TRIGGER full_sent").unwrap();
        assert!(test.answers.recv().await.unwrap().contains("sent"));
        assert_eq!(test.sent().len(), 2);
        drop((test, other));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(start_paused = true)]
    async fn what_must_not_go_out_does_not() {
        let id = |n: u8| format!("3EB0A1B2C3D4E5F6A7B8{n:02}");
        for (n, change, error) in [
            (0, json!({"link_id": "old"}), "stale_link"),
            (1, json!({"chat_id": "lid:2"}), "unknown_chat"),
            (2, json!({"text": " "}), "invalid"),
            (
                3,
                json!({"text": "x".repeat(MAX_TEXT_CHARS + 1)}),
                "invalid",
            ),
            (4, json!({"kind": "sticker"}), "invalid"),
            (
                5,
                json!({"kind": "voice", "seconds": 1, "media": {
                "media_id": "../../pair", "mime": "audio/ogg", "size": 1}}),
                "invalid",
            ),
        ] {
            let mut test = test();
            let mut change = change;
            change["message_id"] = json!(id(n));
            let answer = test.ask(change).await;
            assert_eq!(
                (&answer["status"], &answer["error"]),
                (&json!("failed"), &json!(error))
            );
            assert_eq!(test.sent(), [""; 0], "{error}");
        }
        let mut test = test_with(|number| number.ready = false);
        assert_eq!(
            test.ask(json!({"message_id": "3EB0"})).await["error"],
            "invalid"
        );
        assert_eq!(test.ask(json!({})).await["error"], "not_sent");
        assert_eq!(test.sent(), [""; 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn whatsapps_refusal_is_told_with_its_code() {
        let mut test = test_with(|number| {
            number.answer = Some(SendStatus::Failed {
                error: SendError::Rejected,
                code: Some("479".into()),
            });
        });
        let answer = test.ask(json!({})).await;
        assert_eq!(
            (&answer["error"], &answer["code"]),
            (&json!("rejected"), &json!("479"))
        );
    }

    #[tokio::test(start_paused = true)]
    async fn with_receive_off_the_product_names_the_phone() {
        let mut test = test();
        test.status.send_modify(|s| s.receive = Some(false));
        assert_eq!(
            test.ask(json!({"chat_id": "lid:1"})).await["error"],
            "unknown_chat"
        );
        let to = json!({"chat_id": "pn:5491112345678", "message_id": "3EB0A1B2C3D4E5F6A7B800"});
        assert_eq!(test.ask(to).await["status"], "sent");
        assert!(test.sent()[1].ends_with("5491112345678@s.whatsapp.net"));
    }

    #[tokio::test(start_paused = true)]
    async fn sends_are_spaced() {
        let mut test = test();
        test.ask(json!({})).await;
        let started = Instant::now();
        test.ask(json!({"message_id": "3EB0A1B2C3D4E5F6A7B800"}))
            .await;
        // The least rest and the least typing.
        assert!(started.elapsed() >= Duration::from_millis(3500));
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_may_still_come_with_the_history() {
        let mut test = test();
        test.status.send_modify(|s| s.history_progress = Some(40));
        let started = Instant::now();
        test.put(json!({"chat_id": "lid:2"}));
        sleep(HISTORY - Duration::from_secs(60)).await;
        // Still arriving, so the wait starts over.
        test.status.send_modify(|s| s.history_progress = Some(50));
        sleep(HISTORY - Duration::from_secs(60)).await;
        test.journal
            .lock()
            .unwrap()
            .record(vec![chat(Some("2"), None)])
            .unwrap();
        assert!(test.answers.recv().await.unwrap().contains("sent"));

        let never = json!({"chat_id": "lid:3", "message_id": "3EB0A1B2C3D4E5F6A7B800"});
        assert_eq!(test.ask(never).await["error"], "unknown_chat");
        assert!(started.elapsed() >= 3 * HISTORY - Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_chat_has_its_time_connected_and_no_more() {
        let away = Arc::<AtomicBool>::default();
        let connection = Arc::<AtomicU64>::default();
        let mut test = test_with(|number| {
            (number.away, number.connection) = (away.clone(), connection.clone());
        });
        test.journal.lock().unwrap().set_receive(true).unwrap();
        test.put(json!({"chat_id": "lid:2"}));
        let seconds = |n: u64| sleep(Duration::from_secs(n));
        // 9 minutes in all.
        for up in [&[180; 2][..], &[3; 60]].concat() {
            seconds(up).await;
            away.store(true, Ordering::SeqCst);
            seconds(600).await;
            connection.fetch_add(1, Ordering::SeqCst);
            away.store(false, Ordering::SeqCst);
        }
        assert!(test.answers.try_recv().is_err());
        seconds(6 * 60).await;
        assert!(test.answers.try_recv().unwrap().contains("unknown_chat"));
    }

    #[tokio::test(start_paused = true)]
    async fn right_after_linking_the_history_has_yet_to_start() {
        let test = test();
        test.journal.lock().unwrap().set_receive(true).unwrap();
        test.put(json!({"chat_id": "lid:2"}));
        sleep(Duration::from_secs(60)).await;
        let chats = vec![chat(Some("2"), None)];
        test.journal.lock().unwrap().record(chats).unwrap();
        sleep(Duration::from_secs(60)).await;
        assert_eq!(test.sent()[1], format!("{ID} to 2@lid"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_receipt_that_fails_is_not_answered() {
        let read = json!({
            "type": "read", "link_id": "link", "chat_id": "lid:1", "message_ids": ["A"]
        });
        for (ready, tries) in [(true, 3), (false, 0)] {
            let mut test = test_with(|number| (number.answer, number.ready) = (None, ready));
            test.asks.send((0, read.clone())).unwrap();
            sleep(Duration::from_secs(60)).await;
            assert_eq!(test.sent().len(), tries);
            assert!(test.answers.try_recv().is_err());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_is_told_to_whatsapp_and_answered() {
        let mut test = test();
        let mut read = json!({
            "type": "read", "link_id": "link", "chat_id": "lid:1", "message_ids": ["A"]
        });
        for (link, told) in [("link", vec![r#"read 1@lid ["A"]"#]), ("old", vec![])] {
            read["link_id"] = json!(link);
            test.asks.send((0, read.clone())).unwrap();
            let answer = test.answers.recv().await.unwrap();
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(
                answer,
                json!({"type": "read_done", "link_id": link, "chat_id": "lid:1", "message_ids": ["A"]})
            );
            assert_eq!(test.sent(), told);
        }
    }
}
