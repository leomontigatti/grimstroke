//! The product's sends and read receipts, one at a time (docs/contract.md § Sends).
//! A send is on disk before it goes out: after a crash nothing proves whether the
//! customer got it, so it is answered `unknown` and never sent a second time.

use crate::contract::{Content, MAX_TEXT_CHARS, Media, Read, Send, SendResult, SendStatus, Status};
use crate::contract::{SendError, WhatsApp};
use crate::journal::Journal;
use crate::logic::{parse_phone, send_gap, typing_duration};
use crate::product::Inbox;
use crate::receive::Contact;
use crate::{info, warn};
use serde_json::{Value, json};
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
    /// Waits until sends can go out. False when this link never will again.
    async fn ready(&self) -> bool;
    /// Shows "typing…" for this long.
    async fn typing(&self, to: &Jid, time: Duration);
    /// Uploads a file and builds the message that carries it.
    async fn file_message(&self, content: &Content, file: Vec<u8>) -> Option<wa::Message>;
    async fn send(&self, to: &Jid, message_id: &str, message: wa::Message) -> SendStatus;
    /// False when it is worth trying again.
    async fn read(&self, chat: &Jid, message_ids: &[String]) -> bool;
}

pub struct Sender<N> {
    pub number: N,
    pub inbox: Arc<Inbox>,
    pub journal: Arc<Mutex<Journal>>,
    pub status: watch::Receiver<Status>,
    pub answers: mpsc::UnboundedSender<String>,
    pub next: Instant,
}

fn failed(error: SendError) -> SendStatus {
    SendStatus::Failed { error, code: None }
}

impl<N: Number> Sender<N> {
    pub async fn run(mut self, mut asks: mpsc::Receiver<Value>) {
        while let Some(frame) = asks.recv().await {
            let done = if frame["type"] == "read" {
                self.read(frame).await
            } else {
                self.answer(frame).await
            };
            // Unanswered, the product asks again on its next connection.
            if let Err(e) = done {
                crate::error("journal failed", json!({"err": crate::sqlite_code(&e)}));
            }
        }
    }

    async fn answer(&mut self, frame: Value) -> rusqlite::Result<()> {
        let Some(id) = frame["message_id"].as_str().map(String::from) else {
            warn("a send without message_id", json!({}));
            return Ok(());
        };
        let link = self.status.borrow().link_id.clone();
        if link.is_none() || frame["link_id"].as_str() != link.as_deref() {
            self.tell(&result(&id, failed(SendError::StaleLink)));
            return Ok(());
        }
        let before = self.journal.lock().unwrap().sent(&id)?;
        let answer = match before {
            Some(Some(answer)) => answer,
            // It was going out when the last process ended.
            Some(None) => result(&id, SendStatus::Unknown),
            None => result(&id, self.send(&id, frame).await?),
        };
        // Told even if it cannot be written: it is the truth, and a repeat of the
        // `send` would find it went out.
        self.tell(&answer);
        self.journal.lock().unwrap().set_sent(&id, Some(&answer))
    }

    async fn send(&mut self, id: &str, frame: Value) -> rusqlite::Result<SendStatus> {
        let Some(send) = serde_json::from_value::<Send>(frame).ok().filter(valid) else {
            return Ok(failed(SendError::Invalid));
        };
        let Some(to) = self.chat(&send.chat_id).await? else {
            return Ok(failed(SendError::UnknownChat));
        };
        let (media, text) = match &send.content {
            Content::Text { text, .. } => (None, text.as_str()),
            Content::Image { media, text, .. } | Content::Document { media, text, .. } => {
                (Some(media), text.as_deref().unwrap_or_default())
            }
            Content::Voice { media, .. } => (Some(media), ""),
            Content::Unsupported { .. } => return Ok(failed(SendError::Invalid)),
        };
        if !self.number.ready().await {
            return Ok(failed(SendError::NotSent));
        }
        let message = match media {
            None => wa::Message::text(text.to_string()),
            Some(media) => {
                let Some(file) = self.file(media).await else {
                    return Ok(failed(SendError::MediaUnavailable));
                };
                let Some(message) = self.number.file_message(&send.content, file).await else {
                    return Ok(failed(SendError::NotSent));
                };
                message
            }
        };
        sleep_until(self.next).await;
        let typing = typing_duration(text, rand::random());
        // The connection can drop while typing, and WhatsApp be away for hours.
        loop {
            if !self.number.ready().await {
                return Ok(failed(SendError::NotSent));
            }
            self.number.typing(&to, typing).await;
            if self.status.borrow().whatsapp == WhatsApp::Connected {
                break;
            }
        }
        info(
            "sending",
            json!({"id": id, "text_chars": text.chars().count(), "file": media.is_some()}),
        );
        self.journal.lock().unwrap().set_sent(id, None)?;
        let status = self.number.send(&to, id, message).await;
        self.next = Instant::now() + send_gap(rand::random());
        info("send done", json!({"id": id, "result": status}));
        Ok(status)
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
    async fn chat(&self, chat_id: &str) -> rusqlite::Result<Option<Jid>> {
        if self.status.borrow().receive != Some(true) {
            let phone = chat_id
                .strip_prefix("pn:")
                .and_then(|p| parse_phone(p).ok());
            return Ok(phone.map(Jid::pn));
        }
        let until = Instant::now() + HISTORY;
        loop {
            // The lid goes first: it stays the person's when the phone moves on.
            match self.journal.lock().unwrap().contact(chat_id)? {
                Some(Contact { lid: Some(lid), .. }) => return Ok(Some(Jid::lid(lid))),
                Some(Contact { phone, .. }) => return Ok(phone.map(Jid::pn)),
                None => {}
            }
            let arriving = self.status.borrow().history_progress.is_some();
            if !arriving || Instant::now() >= until {
                return Ok(None);
            }
            sleep(Duration::from_secs(5)).await;
        }
    }

    async fn read(&self, frame: Value) -> rusqlite::Result<()> {
        let Ok(mut read) = serde_json::from_value::<Read>(frame) else {
            warn("a read that cannot be read", json!({}));
            return Ok(());
        };
        let (link, receive) = {
            let status = self.status.borrow();
            (status.link_id.clone(), status.receive == Some(true))
        };
        if receive && link.as_ref() == Some(&read.link_id) && read.message_ids.len() <= 256 {
            let chat = self.journal.lock().unwrap().contact(&read.chat_id)?;
            let chat = chat.and_then(|c| c.lid.map(Jid::lid).or(c.phone.map(Jid::pn)));
            if let Some(chat) = chat {
                for wait in [0, 5, 30] {
                    sleep(Duration::from_secs(wait)).await;
                    if !self.number.ready().await
                        || self.number.read(&chat, &read.message_ids).await
                    {
                        break;
                    }
                }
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
    use crate::contract::Item;
    use crate::receive::Entry;
    use std::path::Path;

    /// Records what reaches WhatsApp; each send is answered with `answer`.
    struct Fake {
        sent: Arc<Mutex<Vec<String>>>,
        answer: SendStatus,
        ready: bool,
    }

    #[async_trait::async_trait]
    impl Number for Fake {
        async fn ready(&self) -> bool {
            self.ready
        }
        async fn typing(&self, to: &Jid, time: Duration) {
            self.sent.lock().unwrap().push(format!("typing {to}"));
            sleep(time).await;
        }
        async fn file_message(&self, _: &Content, _: Vec<u8>) -> Option<wa::Message> {
            Some(wa::Message::default())
        }
        async fn send(&self, to: &Jid, id: &str, _: wa::Message) -> SendStatus {
            self.sent.lock().unwrap().push(format!("{id} to {to}"));
            self.answer.clone()
        }
        async fn read(&self, chat: &Jid, ids: &[String]) -> bool {
            self.sent
                .lock()
                .unwrap()
                .push(format!("read {chat} {ids:?}"));
            true
        }
    }

    struct Test {
        sender: Sender<Fake>,
        answers: mpsc::UnboundedReceiver<String>,
        status: watch::Sender<Status>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    const ID: &str = "3EB0A1B2C3D4E5F6A7B8C9";

    fn test() -> Test {
        let mut journal = Journal::open(Path::new(":memory:")).unwrap();
        let chat = Entry {
            contact: Contact {
                lid: Some("1".into()),
                phone: Some("5491112345678".into()),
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
        };
        journal.record(vec![chat]).unwrap();
        let (status, statuses) = watch::channel(Status {
            whatsapp: WhatsApp::Connected,
            link_id: Some("link".into()),
            receive: Some(true),
            ..Default::default()
        });
        let (tell, answers) = mpsc::unbounded_channel();
        let sent = Arc::<Mutex<Vec<String>>>::default();
        let sender = Sender {
            number: Fake {
                sent: sent.clone(),
                answer: SendStatus::Sent,
                ready: true,
            },
            inbox: Arc::new(serde_json::from_value(json!({"url": "", "token": ""})).unwrap()),
            journal: Arc::new(Mutex::new(journal)),
            status: statuses,
            answers: tell,
            next: Instant::now(),
        };
        Test {
            sender,
            answers,
            status,
            sent,
        }
    }

    impl Test {
        async fn ask(&mut self, change: Value) -> Value {
            let mut frame = json!({
                "type": "send", "link_id": "link", "chat_id": "lid:1", "message_id": ID,
                "kind": "text", "text": "Hello"
            });
            let change = change.as_object().unwrap().clone();
            frame.as_object_mut().unwrap().extend(change);
            self.sender.answer(frame).await.unwrap();
            let answer = self.answers.try_recv().unwrap();
            let answer: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(answer["type"], "send_result");
            answer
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
        let mut test = test();
        test.sender
            .journal
            .lock()
            .unwrap()
            .set_sent(ID, None)
            .unwrap();
        assert_eq!(test.ask(json!({})).await["status"], "unknown");
        assert_eq!(test.ask(json!({})).await["status"], "unknown");
        assert_eq!(test.sent(), [""; 0]);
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
        let mut test = test();
        assert_eq!(
            test.ask(json!({"message_id": "3EB0"})).await["error"],
            "invalid"
        );
        test.sender.number.ready = false;
        assert_eq!(test.ask(json!({})).await["error"], "not_sent");
        assert_eq!(test.sent(), [""; 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn whatsapps_refusal_is_told_with_its_code() {
        let mut test = test();
        test.sender.number.answer = SendStatus::Failed {
            error: SendError::Rejected,
            code: Some("479".into()),
        };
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
        assert_eq!(
            test.ask(json!({"chat_id": "lid:2"})).await["error"],
            "unknown_chat"
        );
        assert!(started.elapsed() >= HISTORY);
    }

    #[tokio::test(start_paused = true)]
    async fn a_read_is_told_to_whatsapp_and_answered() {
        let mut test = test();
        let mut read = json!({
            "type": "read", "link_id": "link", "chat_id": "lid:1", "message_ids": ["A"]
        });
        for (link, told) in [("link", vec![r#"read 1@lid ["A"]"#]), ("old", vec![])] {
            read["link_id"] = json!(link);
            test.sender.read(read.clone()).await.unwrap();
            let answer: Value = serde_json::from_str(&test.answers.try_recv().unwrap()).unwrap();
            assert_eq!(
                answer,
                json!({"type": "read_done", "link_id": link, "chat_id": "lid:1", "message_ids": ["A"]})
            );
            assert_eq!(test.sent(), told);
        }
    }
}
