//! Files on their way from WhatsApp to the product, one at a time
//! (docs/contract.md § Media). One that fails waits its turn again while the others
//! go on.

use crate::contract::{Status, Unavailable, WhatsApp};
use crate::journal::{Journal, WaitingFile};
use crate::logic::fetch_gap;
use crate::{info, warn};
use serde_json::json;
use std::collections::{HashMap, HashSet};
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

enum Moved {
    /// Stored, or never coming.
    Done,
    Broken,
    Later,
    /// Fetched, and on disk until the product has its message.
    Kept,
}

pub async fn run(
    sides: impl Sides,
    journal: Arc<Mutex<Journal>>,
    mut status: watch::Receiver<Status>,
) {
    let mut retries = HashMap::<i64, Retry>::new();
    let mut next_fetch = Instant::now();
    let added = journal.lock().unwrap().files_added.clone();
    loop {
        let fetch = {
            let status = status.borrow_and_update();
            let ending = status.whatsapp == WhatsApp::Unlinking;
            match (status.online, ending) {
                (false, _) => Fetch::None,
                (true, false) => Fetch::Acked,
                (true, true) => Fetch::All,
            }
        };
        let now = Instant::now();
        let files = journal.lock().unwrap().waiting_files();
        let files = match files {
            Ok(files) => files,
            Err(e) => {
                journal_failed(&e);
                sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        // Another message's copy can have settled one that was waiting.
        let copies: HashSet<i64> = files.iter().map(|f| f.copy).collect();
        retries.retain(|copy, _| copies.contains(copy));
        let file = next(files, &retries, fetch, now);
        // Nothing overtakes it during the rest: an upload can take long.
        let Some(file) = file.filter(|f| f.kept.is_some() || now >= next_fetch) else {
            let times = retries.values().map(|r| r.at).chain([next_fetch]);
            let wake = times.filter(|at| *at > now).min();
            tokio::select! {
                _ = added.notified() => {}
                Ok(()) = status.changed() => {}
                () = sleep_until(wake.unwrap_or(now + MAX_WAIT)) => {}
            }
            continue;
        };
        let moved = move_one(&sides, &journal, &file, &mut next_fetch).await;
        let moved = moved.unwrap_or_else(|e| {
            journal_failed(&e);
            Moved::Later
        });
        let last = retries.remove(&file.copy);
        let broken =
            last.as_ref().map_or(0, |r| r.broken) + u32::from(matches!(moved, Moved::Broken));
        if matches!(moved, Moved::Done | Moved::Kept) {
            continue;
        }
        if broken == MAX_BROKEN {
            match unavailable(&journal, &file, Unavailable::Failed) {
                Ok(()) => continue,
                Err(e) => journal_failed(&e),
            }
        }
        let wait = last.map_or(FIRST_WAIT, |r| (r.wait * 2).min(MAX_WAIT));
        let (id, at) = (&file.media_id, Instant::now() + wait);
        warn(
            "file not handed over yet",
            json!({"id": id, "again_s": wait.as_secs()}),
        );
        // One break less, so a failed write is tried again too.
        let broken = broken.min(MAX_BROKEN - 1);
        retries.insert(file.copy, Retry { at, wait, broken });
    }
}

/// Which files may be fetched now.
#[derive(Clone, Copy, PartialEq)]
enum Fetch {
    None,
    /// Those the product can take at once.
    Acked,
    /// Every one: the link is ending.
    All,
}

/// New files before history. In each, those not tried yet, then the one whose turn
/// came first, so one that keeps failing slowly does not hold up the rest.
fn next(
    files: Vec<WaitingFile>,
    retries: &HashMap<i64, Retry>,
    fetch: Fetch,
    now: Instant,
) -> Option<WaitingFile> {
    let room = files.iter().filter_map(|f| f.kept).sum::<i64>() < MAX_KEPT;
    let ids = |of: fn(&&WaitingFile) -> bool| -> HashSet<String> {
        files
            .iter()
            .filter(of)
            .map(|f| f.media_id.clone())
            .collect()
    };
    let (kept, acked) = (ids(|f| f.kept.is_some()), ids(|f| f.acked));
    let can_go = |f: &WaitingFile| {
        if f.kept.is_some() {
            return acked.contains(&f.media_id);
        }
        let may = fetch == Fetch::All || (fetch == Fetch::Acked && f.acked);
        may && room && !kept.contains(&f.media_id)
    };
    let turn = |f: &WaitingFile| retries.get(&f.copy).map(|r| r.at);
    files
        .into_iter()
        .filter(can_go)
        .filter(|f| turn(f).is_none_or(|at| at <= now))
        .min_by_key(|f| (f.history, turn(f)))
}

async fn move_one(
    sides: &impl Sides,
    journal: &Arc<Mutex<Journal>>,
    file: &WaitingFile,
    next_fetch: &mut Instant,
) -> rusqlite::Result<Moved> {
    let kept = journal.lock().unwrap().kept_file(file.copy)?;
    let was_kept = kept.is_some();
    let bytes = match kept {
        Some(bytes) => bytes,
        None => {
            let source = {
                let journal = journal.lock().unwrap();
                // With a full disk the download would be for nothing.
                journal.writable()?;
                journal.file_source(file.copy)?
            };
            let fetched = sides.fetch(&source).await;
            *next_fetch = Instant::now() + fetch_gap(rand::random());
            match fetched {
                Fetched::File(bytes) => bytes,
                Fetched::Never(why) => {
                    unavailable(journal, file, why)?;
                    return Ok(Moved::Done);
                }
                Fetched::Broken => return Ok(Moved::Broken),
                Fetched::Later => return Ok(Moved::Later),
            }
        }
    };
    let (id, size, bytes) = (&file.media_id, bytes.len(), Arc::new(bytes));
    if !was_kept && !file.acked {
        keep(journal, file.copy, bytes).await?;
        return Ok(Moved::Kept);
    }
    match sides.put(id, &file.mime, bytes.clone()).await {
        Put::Stored => {
            journal.lock().unwrap().file_stored(id)?;
            info("file handed over", json!({"id": id, "bytes": size}));
            return Ok(Moved::Done);
        }
        Put::Refused => {
            unavailable(journal, file, Unavailable::Refused)?;
            return Ok(Moved::Done);
        }
        // WhatsApp may not have it by the time the product takes it.
        Put::Later if !was_kept => keep(journal, file.copy, bytes).await?,
        Put::Later => {}
    }
    Ok(Moved::Later)
}

async fn keep(
    journal: &Arc<Mutex<Journal>>,
    copy: i64,
    bytes: Arc<Vec<u8>>,
) -> rusqlite::Result<()> {
    let journal = journal.clone();
    let keeping =
        tokio::task::spawn_blocking(move || journal.lock().unwrap().keep_file(copy, &bytes));
    keeping.await.expect("keeping a file does not panic")
}

fn unavailable(
    journal: &Mutex<Journal>,
    file: &WaitingFile,
    why: Unavailable,
) -> rusqlite::Result<()> {
    journal.lock().unwrap().file_unavailable(file, why)?;
    info("file unavailable", json!({"id": file.media_id, "why": why}));
    Ok(())
}

fn journal_failed(e: &rusqlite::Error) {
    crate::error("journal failed", json!({"err": crate::sqlite_code(e)}));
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
        fetched_at: Arc<Mutex<Vec<Instant>>>,
    }

    #[async_trait::async_trait]
    impl Sides for Fake {
        async fn fetch(&self, source: &[u8]) -> Fetched {
            let source = String::from_utf8_lossy(source);
            self.asked.lock().unwrap().push(format!("fetch {source}"));
            self.fetched_at.lock().unwrap().push(Instant::now());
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
            status.send_modify(|s| s.online = true);
            tokio::spawn(run(fake.clone(), journal.clone(), statuses));
            Self {
                fake,
                journal,
                status,
            }
        }
        /// Messages with a photo each, which the product has acknowledged.
        fn photos(&self, photos: &[(&str, bool)]) {
            self.record(photos);
            self.take();
        }
        fn take(&self) {
            let mut journal = self.journal.lock().unwrap();
            let seq = journal.batch().unwrap().unwrap().seq;
            journal.taken(seq).unwrap();
        }
        fn record(&self, photos: &[(&str, bool)]) {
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
                source: Some(format!("{id}{}", if *history { "-old" } else { "" }).into()),
            });
            let mut journal = self.journal.lock().unwrap();
            journal.record(entries.collect()).unwrap();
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
                "fetch old-old",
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
        test.status.send_modify(|s| s.online = false);
        test.photos(&[("b", false)]);
        assert_eq!(test.after(60).await, ["put a image/jpeg 4"]);
        test.status.send_modify(|s| s.online = true);
        assert_eq!(test.after(60).await[0], "fetch b");
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_another_message_can_still_fetch_is_not_given_up() {
        for photos in [[("a", false), ("a", true)], [("a", true), ("a", false)]] {
            let test = Test::new(vec![Fetched::Never(Unavailable::Expired)], vec![]);
            test.photos(&photos);
            let asked = test.after(60).await;
            assert_eq!(asked, ["fetch a", "fetch a-old", "put a image/jpeg 4"]);
            assert_eq!((test.waiting(), test.told()), (0, None));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_file_that_comes_during_a_rest_goes_before_history() {
        let test = Test::new(vec![], vec![]);
        test.photos(&[("b", true), ("c", true)]);
        test.after(0).await;
        test.photos(&[("a", false)]);
        assert_eq!(test.after(60).await[0], "fetch a");
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_is_not_given_up_while_a_message_naming_it_waits_for_its_ack() {
        let test = Test::new(vec![Fetched::Never(Unavailable::Expired)], vec![]);
        test.record(&[("a", true)]);
        let seq = test.journal.lock().unwrap().batch().unwrap().unwrap().seq;
        test.record(&[("a", false)]);
        test.journal.lock().unwrap().taken(seq).unwrap();
        assert_eq!(test.after(60).await, ["fetch a-old"]);
        test.take();
        assert_eq!(test.after(60).await, ["fetch a", "put a image/jpeg 4"]);
        assert_eq!((test.waiting(), test.told()), (0, None));
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_that_ends_fetches_what_the_product_has_no_message_of_yet() {
        let test = Test::new(vec![], vec![]);
        test.record(&[("a", false)]);
        assert_eq!(test.after(60).await, [""; 0]);
        test.status
            .send_modify(|s| s.whatsapp = WhatsApp::Unlinking);
        assert_eq!(test.after(60).await, ["fetch a"]);
        assert_eq!(test.journal.lock().unwrap().files_to_fetch().unwrap(), 0);
        test.take();
        assert_eq!(test.after(60).await, ["put a image/jpeg 4"]);
        assert_eq!(test.waiting(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_file_is_kept_like_any_other() {
        let test = Test::new(vec![Fetched::File(vec![])], vec![Put::Later]);
        test.photos(&[("a", false)]);
        let put = "put a image/jpeg 0";
        assert_eq!(test.after(60).await, ["fetch a", put, put]);
        assert_eq!(test.waiting(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn one_that_failed_waits_behind_those_not_tried() {
        let test = Test::new(vec![Fetched::Later, Fetched::Later], vec![]);
        test.photos(&[("a", false), ("b", false), ("c", false)]);
        sleep(Duration::from_secs(60)).await;
        let asked = test.after(0).await;
        assert_eq!(asked[..3], ["fetch a", "fetch b", "fetch c"]);
        assert_eq!(test.waiting(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn downloads_are_spaced() {
        let test = Test::new(vec![], vec![]);
        test.photos(&[("a", true), ("b", true), ("c", true), ("d", true)]);
        test.after(60).await;
        let at = test.fake.fetched_at.lock().unwrap();
        assert_eq!(at.len(), 4);
        assert!(
            at.windows(2)
                .all(|pair| pair[1] - pair[0] >= Duration::from_secs(1))
        );
    }
}
