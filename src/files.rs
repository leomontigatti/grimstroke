//! Files on their way from WhatsApp to the product, one at a time
//! (docs/contract.md § Media). One that fails waits its turn again while the others
//! go on.

use crate::contract::{Status, Unavailable, WhatsApp};
use crate::journal::{Journal, WaitingFile};
use crate::logic::fetch_gap;
use crate::{info, warn};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until};

const FIRST_WAIT: Duration = Duration::from_secs(5);
const MAX_WAIT: Duration = Duration::from_secs(3600);
/// Files the product would not take yet are kept, up to this many bytes in all: a
/// full disk would stop the messages too.
const MAX_KEPT: i64 = 1024 * 1024 * 1024;
/// A file that arrives broken this many times stays broken.
const MAX_BROKEN: u32 = 3;

pub enum Fetched {
    File(Vec<u8>),
    /// WhatsApp gave something that is not the file.
    Broken,
    Never(Unavailable),
    Later,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Put {
    Stored,
    Refused,
    Later,
}

/// WhatsApp on one side, the product on the other.
#[async_trait::async_trait]
pub trait Sides: Send + Sync {
    /// The file behind an encoded message.
    async fn fetch(&self, source: &[u8]) -> Fetched;
    async fn put(&self, media_id: &str, mime: &str, file: Arc<Vec<u8>>) -> Put;
}

/// When a file that failed is tried again.
struct Retry {
    at: Instant,
    wait: Duration,
    broken: u32,
}

pub async fn run(
    sides: impl Sides,
    journal: Arc<Mutex<Journal>>,
    mut status: watch::Receiver<Status>,
) {
    let mut retries = HashMap::<String, Retry>::new();
    let mut next_fetch = Instant::now();
    let added = journal.lock().unwrap().files_added.clone();
    loop {
        let connected = status.borrow_and_update().whatsapp == WhatsApp::Connected;
        let due = journal.lock().unwrap().waiting_files().map(|files| {
            let kept: i64 = files.iter().map(|f| f.kept).sum();
            let now = Instant::now();
            files.into_iter().find(|f| {
                let can_go = f.kept > 0 || (connected && kept < MAX_KEPT);
                can_go && retries.get(&f.media_id).is_none_or(|r| r.at <= now)
            })
        });
        let done = match due {
            Ok(Some(file)) => {
                move_one(&sides, &journal, &file, &mut retries, &mut next_fetch).await
            }
            Ok(None) => {
                let now = Instant::now();
                let retry = retries.values().map(|r| r.at).filter(|at| *at > now).min();
                tokio::select! {
                    _ = added.notified() => {}
                    Ok(()) = status.changed() => {}
                    () = sleep_until(retry.unwrap_or(now + MAX_WAIT)) => {}
                }
                Ok(())
            }
            Err(e) => Err(e),
        };
        if let Err(e) = done {
            crate::error("journal failed", json!({"err": crate::sqlite_code(&e)}));
            sleep(Duration::from_secs(30)).await;
        }
    }
}

async fn move_one(
    sides: &impl Sides,
    journal: &Arc<Mutex<Journal>>,
    file: &WaitingFile,
    retries: &mut HashMap<String, Retry>,
    next_fetch: &mut Instant,
) -> rusqlite::Result<()> {
    let id = &file.media_id;
    let never = |why: Unavailable| {
        info("file unavailable", json!({"id": id, "why": why}));
        journal.lock().unwrap().file_unavailable(id, why)
    };
    let mut broken = retries.get(id).map_or(0, |r| r.broken);
    let kept = journal.lock().unwrap().kept_file(id)?;
    let was_kept = kept.is_some();
    let bytes = match kept {
        Some(bytes) => Some(bytes),
        None => {
            sleep_until(*next_fetch).await;
            let source = journal.lock().unwrap().file_source(id)?;
            let fetched = sides.fetch(&source).await;
            *next_fetch = Instant::now() + fetch_gap(rand::random());
            match fetched {
                Fetched::File(bytes) => Some(bytes),
                Fetched::Never(why) => {
                    retries.remove(id);
                    return never(why);
                }
                Fetched::Broken => {
                    broken += 1;
                    if broken == MAX_BROKEN {
                        retries.remove(id);
                        return never(Unavailable::Failed);
                    }
                    None
                }
                Fetched::Later => None,
            }
        }
    };
    if let Some(bytes) = bytes {
        let (size, bytes) = (bytes.len(), Arc::new(bytes));
        match sides.put(id, &file.mime, bytes.clone()).await {
            Put::Stored => {
                journal.lock().unwrap().file_stored(id)?;
                retries.remove(id);
                info("file handed over", json!({"id": id, "bytes": size}));
                return Ok(());
            }
            Put::Refused => {
                retries.remove(id);
                return never(Unavailable::Refused);
            }
            // WhatsApp may not have it by the time the product takes it.
            Put::Later if !was_kept => {
                let (journal, id) = (journal.clone(), id.clone());
                let keeping = tokio::task::spawn_blocking(move || {
                    journal.lock().unwrap().keep_file(&id, &bytes)
                });
                keeping.await.expect("keeping a file does not panic")?;
            }
            Put::Later => {}
        }
    }
    let wait = retries
        .get(id)
        .map_or(FIRST_WAIT, |r| (r.wait * 2).min(MAX_WAIT));
    warn(
        "file not handed over yet",
        json!({"id": id, "again_s": wait.as_secs()}),
    );
    let at = Instant::now() + wait;
    retries.insert(id.clone(), Retry { at, wait, broken });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Content, Item, Media, MessageRef};
    use crate::receive::{Contact, Entry};
    use std::collections::VecDeque;
    use std::path::Path;

    /// Plays both sides by script, and notes what is asked of them.
    #[derive(Clone, Default)]
    struct Fake {
        fetches: Arc<Mutex<VecDeque<Fetched>>>,
        puts: Arc<Mutex<VecDeque<Put>>>,
        asked: Arc<Mutex<Vec<String>>>,
    }

    #[async_trait::async_trait]
    impl Sides for Fake {
        async fn fetch(&self, source: &[u8]) -> Fetched {
            let source = String::from_utf8_lossy(source);
            self.asked.lock().unwrap().push(format!("fetch {source}"));
            let next = self.fetches.lock().unwrap().pop_front();
            next.unwrap_or_else(|| Fetched::File(b"file".to_vec()))
        }
        async fn put(&self, media_id: &str, mime: &str, file: Arc<Vec<u8>>) -> Put {
            let size = file.len();
            let asked = format!("put {media_id} {mime} {size}");
            self.asked.lock().unwrap().push(asked);
            self.puts.lock().unwrap().pop_front().unwrap_or(Put::Stored)
        }
    }

    struct Test {
        fake: Fake,
        journal: Arc<Mutex<Journal>>,
        status: watch::Sender<Status>,
    }

    impl Test {
        fn new(fetches: Vec<Fetched>, puts: Vec<Put>) -> Self {
            let fake = Fake::default();
            fake.fetches.lock().unwrap().extend(fetches);
            fake.puts.lock().unwrap().extend(puts);
            let journal = Journal::open(Path::new(":memory:")).unwrap();
            let journal = Arc::new(Mutex::new(journal));
            let (status, statuses) = watch::channel(Status::default());
            status.send_modify(|s| s.whatsapp = WhatsApp::Connected);
            tokio::spawn(run(fake.clone(), journal.clone(), statuses));
            Self {
                fake,
                journal,
                status,
            }
        }
        /// Messages with a photo each, which the product has acknowledged.
        fn photos(&self, photos: &[(&str, bool)]) {
            let entries = photos.iter().map(|(id, history)| Entry {
                contact: Contact {
                    lid: Some("1".into()),
                    phone: None,
                },
                name: None,
                history: *history,
                item: Item::Message {
                    message: MessageRef {
                        chat_id: String::new(),
                        from_me: false,
                        message_id: id.to_string(),
                    },
                    at: 1,
                    history: *history,
                    content: Content::Image {
                        media: Media {
                            media_id: id.to_string(),
                            mime: "image/jpeg".into(),
                            size: 4,
                        },
                        text: None,
                        truncated: false,
                    },
                },
                source: Some(id.as_bytes().to_vec()),
            });
            let mut journal = self.journal.lock().unwrap();
            journal.record(entries.collect()).unwrap();
            let seq = journal.batch().unwrap().unwrap().seq;
            journal.taken(seq).unwrap();
        }
        async fn after(&self, seconds: u64) -> Vec<String> {
            sleep(Duration::from_secs(seconds)).await;
            std::mem::take(&mut self.fake.asked.lock().unwrap())
        }
        fn told(&self) -> Option<String> {
            let batch = self.journal.lock().unwrap().batch().unwrap();
            batch.map(|b| b.items.join(","))
        }
        fn waiting(&self) -> i64 {
            self.journal.lock().unwrap().waiting().unwrap()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn new_files_go_before_history_and_leave_once_stored() {
        let test = Test::new(vec![], vec![]);
        test.photos(&[("old", true), ("new", false)]);
        let asked = test.after(60).await;
        assert_eq!(
            asked,
            [
                "fetch new",
                "put new image/jpeg 4",
                "fetch old",
                "put old image/jpeg 4"
            ]
        );
        assert_eq!((test.waiting(), test.told()), (0, None));
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_the_product_cannot_take_yet_is_kept_and_holds_up_no_other() {
        let test = Test::new(vec![], vec![Put::Later, Put::Stored, Put::Later]);
        test.photos(&[("a", false), ("b", false)]);
        let asked = test.after(60).await;
        // Fetched once, and put until it is stored.
        let put = "put a image/jpeg 4";
        assert_eq!(asked[..2], ["fetch a", put]);
        assert_eq!(asked[2..4], ["fetch b", "put b image/jpeg 4"]);
        assert_eq!(asked[4..], [put, put]);
        assert_eq!(test.waiting(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn what_can_never_come_is_told_in_place_of_the_file() {
        for (fetches, puts, reason) in [
            (
                vec![Fetched::Never(Unavailable::Expired)],
                vec![],
                "expired",
            ),
            (vec![], vec![Put::Refused], "refused"),
            (
                vec![Fetched::Broken, Fetched::Broken, Fetched::Broken],
                vec![],
                "failed",
            ),
        ] {
            let test = Test::new(fetches, puts);
            test.photos(&[("a", false)]);
            test.after(60).await;
            let told =
                format!(r#"{{"type":"media_unavailable","media_id":"a","reason":"{reason}"}}"#);
            assert_eq!(test.told().unwrap(), told);
            // The item alone: the file waits no more.
            assert_eq!(test.waiting(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn without_whatsapp_only_kept_files_move() {
        let test = Test::new(vec![], vec![Put::Later]);
        test.photos(&[("a", false)]);
        assert_eq!(test.after(1).await.len(), 2);
        test.status
            .send_modify(|s| s.whatsapp = WhatsApp::Connecting);
        test.photos(&[("b", false)]);
        assert_eq!(test.after(60).await, ["put a image/jpeg 4"]);
        test.status
            .send_modify(|s| s.whatsapp = WhatsApp::Connected);
        assert_eq!(test.after(60).await[0], "fetch b");
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_are_spaced() {
        let test = Test::new(vec![], vec![]);
        let ids: Vec<_> = (0..11).map(|n| n.to_string()).collect();
        let photos: Vec<_> = ids.iter().map(|id| (id.as_str(), true)).collect();
        test.photos(&photos);
        // Ten rests of at least a second.
        assert!(test.after(9).await.len() < 2 * 11);
        test.after(60).await;
        assert_eq!(test.waiting(), 0);
    }
}
