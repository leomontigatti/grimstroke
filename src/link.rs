//! A link from its start to its end, as the product asks (docs/contract.md
//! § Linking). How far an end has come is on disk, so a restart goes on with it.

use crate::contract::{Status, WhatsApp};
use crate::journal::{Ending, Journal};
use crate::{info, warn};
use serde_json::json;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, timeout_at};

/// How often an end looks whether what it waits for is done.
const LOOK: Duration = Duration::from_secs(2);
/// Before asking WhatsApp again to unlink; each time is a new connection.
const AGAIN: [u64; 3] = [30, 120, 600];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The product asks for a link, with receive on or off.
    Link { receive: bool },
    /// The product asks to end it.
    Unlink,
    /// The phone ended it.
    LoggedOut,
    /// WhatsApp will not be connected to again without a new start.
    Over,
}

/// The linked device itself.
#[async_trait::async_trait]
pub trait Device: Send + Sync {
    /// Shows codes until a phone scans one, then stays connected. Else the contract's
    /// reason why not.
    async fn link(&self, receive: bool) -> Result<(), &'static str>;
    /// Takes this device off the phone. False when WhatsApp did not confirm it.
    async fn unlink(&self) -> bool;
    async fn connect(&self);
    async fn disconnect(&self);
    /// Disconnects and deletes the session. False when a file is still there.
    async fn forget(&self) -> bool;
}

pub struct Life<D> {
    pub device: Arc<D>,
    pub journal: Arc<Mutex<Journal>>,
    pub status: watch::Sender<Status>,
    pub events: mpsc::UnboundedReceiver<Event>,
    pub pending: VecDeque<Event>,
}

impl<D: Device> Life<D> {
    /// Returns when WhatsApp's connection is over and a new start is needed. After a
    /// stop it never does: the product goes on being told.
    pub async fn run(mut self) {
        loop {
            let done = match self.ending() {
                Ok(None) => self.live().await,
                Ok(Some(Ending::Unlink)) => self.unlink().await,
                Ok(Some(ending)) => self.finish(ending).await,
                Err(e) => Err(e),
            };
            match done {
                Ok(true) => {}
                Ok(false) => return,
                Err(e) => {
                    crate::error("journal failed", json!({"err": crate::sqlite_code(&e)}));
                    sleep(Duration::from_secs(30)).await;
                }
            }
        }
    }

    fn ending(&self) -> rusqlite::Result<Option<Ending>> {
        // Only a person ends a stop.
        if self.whatsapp() == WhatsApp::Stopped {
            return Ok(None);
        }
        self.journal.lock().unwrap().ending()
    }

    fn whatsapp(&self) -> WhatsApp {
        self.status.borrow().whatsapp
    }

    async fn next(&mut self) -> Event {
        if let Some(event) = self.pending.pop_front() {
            return event;
        }
        // The device holds a sender for as long as there is one.
        self.events.recv().await.expect("the device is still there")
    }

    /// Acts on the next event of a link that is not ending. False when all is over.
    async fn live(&mut self) -> rusqlite::Result<bool> {
        let event = self.next().await;
        let linked = matches!(self.whatsapp(), WhatsApp::Connecting | WhatsApp::Connected);
        let written = match event {
            Event::Link { receive } if self.whatsapp() == WhatsApp::Unlinked => {
                self.link(receive).await
            }
            Event::Unlink if linked => self.end(Ending::Unlink),
            Event::LoggedOut if linked => self.end(Ending::LoggedOut),
            Event::Over => return Ok(self.over().await),
            Event::Link { .. } | Event::Unlink | Event::LoggedOut => Ok(()),
        };
        if written.is_err() {
            // Nobody says it twice.
            self.pending.push_front(event);
        }
        written.map(|()| true)
    }

    /// Whether to go on: after a stop, the product is still told.
    async fn over(&mut self) -> bool {
        self.device.disconnect().await;
        self.whatsapp() == WhatsApp::Stopped
    }

    async fn link(&mut self, receive: bool) -> rusqlite::Result<()> {
        self.journal.lock().unwrap().set_receive(receive)?;
        self.status.send_replace(Status {
            whatsapp: WhatsApp::Linking,
            receive: Some(receive),
            ..Default::default()
        });
        info("linking", json!({"receive": receive}));
        let device = self.device.clone();
        let mut linking = std::pin::pin!(device.link(receive));
        let linked = loop {
            tokio::select! {
                biased;
                Some(event) = self.events.recv() => {
                    // Until a phone has scanned, what the product asks is ignored.
                    let asked = matches!(event, Event::Link { .. } | Event::Unlink);
                    if !asked || self.whatsapp() != WhatsApp::Linking {
                        self.pending.push_back(event);
                    }
                }
                linked = &mut linking => break linked,
            }
        };
        if let Err(reason) = linked {
            info("not linked", json!({"reason": reason}));
            self.forget(Some(reason)).await;
        }
        Ok(())
    }

    fn end(&self, ending: Ending) -> rusqlite::Result<()> {
        self.journal.lock().unwrap().set_ending(Some(ending))?;
        info("ending the link", json!({"why": format!("{ending:?}")}));
        self.unlinking(ending);
        Ok(())
    }

    fn unlinking(&self, ending: Ending) {
        let reason = (ending == Ending::LoggedOut).then(|| "logged_out".to_string());
        self.status.send_modify(|s| {
            // Nothing replaces a stop.
            if s.whatsapp != WhatsApp::Stopped {
                (s.whatsapp, s.reason) = (WhatsApp::Unlinking, reason);
            }
        });
    }

    /// Fetches the files left, then takes this device off the phone.
    async fn unlink(&mut self) -> rusqlite::Result<bool> {
        self.unlinking(Ending::Unlink);
        let mut waits = AGAIN.into_iter();
        loop {
            let ready =
                self.status.borrow().online && self.journal.lock().unwrap().files_to_fetch()? == 0;
            if !ready {
                if let Some(go_on) = self.wait(LOOK).await? {
                    return Ok(go_on);
                }
                continue;
            }
            if self.device.unlink().await {
                return self.let_go().map(|()| true);
            }
            let Some(wait) = waits.next() else {
                return Ok(self.over().await);
            };
            if let Some(go_on) = self.wait(Duration::from_secs(wait)).await? {
                return Ok(go_on);
            }
            if self.whatsapp() == WhatsApp::Stopped {
                return Ok(self.over().await);
            }
            self.device.connect().await;
        }
    }

    /// Waits this long, unless WhatsApp ends it first: then whether to go on. The
    /// product asking again changes nothing.
    async fn wait(&mut self, time: Duration) -> rusqlite::Result<Option<bool>> {
        let until = Instant::now() + time;
        loop {
            match timeout_at(until, self.next()).await {
                Ok(Event::LoggedOut) => return self.let_go().map(|()| Some(true)),
                Ok(Event::Over) => return Ok(Some(self.over().await)),
                Ok(Event::Link { .. } | Event::Unlink) => {}
                Err(_) => return Ok(None),
            }
        }
    }

    /// The device is off the phone, as asked.
    fn let_go(&mut self) -> rusqlite::Result<()> {
        let written = self.end(Ending::Unlinked);
        if written.is_err() {
            self.pending.push_front(Event::LoggedOut);
        }
        written
    }

    /// The phone has let go: the product takes the rest, then nothing is left here.
    async fn finish(&mut self, ending: Ending) -> rusqlite::Result<bool> {
        self.unlinking(ending);
        self.device.disconnect().await;
        loop {
            {
                let mut journal = self.journal.lock().unwrap();
                // This first. What an import still brings cannot be fetched either.
                let importing = journal.importing();
                journal.give_up_files()?;
                if !importing && journal.waiting()? == 0 {
                    // Under the same lock, so nothing comes in between.
                    journal.end_history()?;
                    break;
                }
            }
            sleep(LOOK).await;
        }
        let reason = (ending == Ending::LoggedOut).then_some("logged_out");
        self.forget(reason).await;
        self.journal.lock().unwrap().set_ending(None)?;
        info("unlinked", json!({}));
        Ok(true)
    }

    async fn forget(&mut self, reason: Option<&str>) {
        while !self.device.forget().await {
            warn("the session is still in use; deleting it again", json!({}));
            sleep(LOOK).await;
        }
        // Nothing the last link said, or was asked, counts for the next.
        self.pending.clear();
        while self.events.try_recv().is_ok() {}
        self.status.send_modify(|s| {
            if s.whatsapp != WhatsApp::Stopped {
                *s = Status {
                    reason: reason.map(Into::into),
                    ..Default::default()
                };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Content, Item, Media, MessageRef, ReceiptStatus};
    use crate::receive::{Contact, Entry};
    use std::path::Path;

    /// Notes what is asked of the device; answers by script.
    struct Fake {
        did: Mutex<Vec<&'static str>>,
        link: Result<(), &'static str>,
        /// How many times WhatsApp does not confirm.
        refusals: Mutex<u32>,
        /// WhatsApp says stop while it is asked to unlink.
        stops: bool,
        asked_at: Mutex<Vec<Instant>>,
        status: watch::Sender<Status>,
    }

    impl Fake {
        fn note(&self, what: &'static str) {
            self.did.lock().unwrap().push(what);
        }
        fn online(&self, online: bool) {
            self.status.send_modify(|s| s.online = online);
        }
    }

    #[async_trait::async_trait]
    impl Device for Fake {
        async fn link(&self, _: bool) -> Result<(), &'static str> {
            self.note("link");
            sleep(Duration::from_secs(20)).await;
            if self.link.is_ok() {
                self.status
                    .send_modify(|s| s.whatsapp = WhatsApp::Connecting);
                sleep(Duration::from_secs(5)).await;
                self.status
                    .send_modify(|s| s.whatsapp = WhatsApp::Connected);
                self.online(true);
            }
            self.link
        }
        async fn unlink(&self) -> bool {
            self.note("unlink");
            self.asked_at.lock().unwrap().push(Instant::now());
            self.online(false);
            if self.stops {
                self.status.send_modify(|s| s.whatsapp = WhatsApp::Stopped);
                return false;
            }
            let mut refusals = self.refusals.lock().unwrap();
            let refused = *refusals > 0;
            *refusals = refusals.saturating_sub(1);
            !refused
        }
        async fn connect(&self) {
            self.note("connect");
            self.online(true);
        }
        async fn disconnect(&self) {
            self.note("disconnect");
            self.online(false);
        }
        async fn forget(&self) -> bool {
            self.note("forget");
            true
        }
    }

    struct Test {
        device: Arc<Fake>,
        journal: Arc<Mutex<Journal>>,
        status: watch::Receiver<Status>,
        events: mpsc::UnboundedSender<Event>,
        life: tokio::task::JoinHandle<()>,
    }

    fn journal() -> Arc<Mutex<Journal>> {
        let journal = Journal::open(Path::new(":memory:")).unwrap();
        Arc::new(Mutex::new(journal))
    }

    /// A journal on disk, deleted at the end.
    struct Disk(std::path::PathBuf);

    impl Disk {
        fn new(name: &str) -> Self {
            let name = format!("grimstroke-link-{name}-{}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = std::fs::remove_file(&path);
            Self(path)
        }
        fn journal(&self) -> Arc<Mutex<Journal>> {
            Arc::new(Mutex::new(Journal::open(&self.0).unwrap()))
        }
    }

    impl Drop for Disk {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn start(whatsapp: WhatsApp, journal: Arc<Mutex<Journal>>, change: fn(&mut Fake)) -> Test {
        let (status, statuses) = watch::channel(Status {
            whatsapp,
            online: whatsapp == WhatsApp::Connected,
            ..Default::default()
        });
        let (events, told) = mpsc::unbounded_channel();
        let mut device = Fake {
            did: Mutex::default(),
            link: Ok(()),
            refusals: Mutex::default(),
            stops: false,
            asked_at: Mutex::default(),
            status: status.clone(),
        };
        change(&mut device);
        let device = Arc::new(device);
        let life = Life {
            device: device.clone(),
            journal: journal.clone(),
            status,
            events: told,
            pending: VecDeque::new(),
        };
        Test {
            device,
            journal,
            status: statuses,
            events,
            life: tokio::spawn(life.run()),
        }
    }

    impl Test {
        async fn after(&self, seconds: u64) -> WhatsApp {
            sleep(Duration::from_secs(seconds)).await;
            self.status.borrow().whatsapp
        }
        fn reason(&self) -> Option<String> {
            self.status.borrow().reason.clone()
        }
        fn did(&self) -> Vec<&'static str> {
            std::mem::take(&mut self.device.did.lock().unwrap())
        }
        fn tell(&self, event: Event) {
            self.events.send(event).unwrap();
        }
    }

    /// Something for the product to take.
    fn receipt() -> Entry {
        Entry {
            contact: Contact {
                lid: Some("1".into()),
                phone: None,
            },
            name: None,
            item: Item::Receipt {
                chat_id: String::new(),
                message_ids: vec![],
                status: ReceiptStatus::Read,
                at: 1,
            },
            history: false,
            source: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_product_links_and_unlinks() {
        let test = start(WhatsApp::Unlinked, journal(), |_| {});
        test.tell(Event::Link { receive: true });
        assert_eq!(test.after(1).await, WhatsApp::Linking);
        // Neither means anything now.
        test.tell(Event::Link { receive: false });
        test.tell(Event::Unlink);
        assert_eq!(test.after(60).await, WhatsApp::Connected);
        assert!(test.journal.lock().unwrap().receive().unwrap());
        test.journal
            .lock()
            .unwrap()
            .record(vec![receipt()])
            .unwrap();
        test.tell(Event::Unlink);
        // However long the product is away.
        assert_eq!(test.after(3600).await, WhatsApp::Unlinking);
        assert_eq!(test.did(), ["link", "unlink", "disconnect"]);
        test.journal.lock().unwrap().taken(i64::MAX).unwrap();
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!((test.did(), test.reason()), (vec!["forget"], None));
        assert_eq!(test.journal.lock().unwrap().ending().unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_link_nobody_scans_says_why_and_is_forgotten() {
        let test = start(WhatsApp::Unlinked, journal(), |d| {
            d.link = Err("qr_expired")
        });
        test.tell(Event::Link { receive: false });
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!(test.reason().unwrap(), "qr_expired");
        assert_eq!(test.did(), ["link", "forget"]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_phone_can_end_the_link() {
        let test = start(WhatsApp::Connected, journal(), |_| {});
        test.tell(Event::LoggedOut);
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!(test.reason().unwrap(), "logged_out");
        // Nothing to ask the phone.
        assert_eq!(test.did(), ["disconnect", "forget"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlink_goes_on_after_a_restart() {
        let disk = Disk::new("restart");
        let test = start(WhatsApp::Connected, disk.journal(), |d| {
            d.refusals = Mutex::new(9)
        });
        test.tell(Event::Unlink);
        assert_eq!(test.after(5).await, WhatsApp::Unlinking);
        test.life.abort();
        drop(test);
        let test = start(WhatsApp::Connecting, disk.journal(), |_| {});
        // The phone is asked once WhatsApp is back.
        assert_eq!(test.after(60).await, WhatsApp::Unlinking);
        assert_eq!(test.did(), [""; 0]);
        test.device.online(true);
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!(test.did(), ["unlink", "disconnect", "forget"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlink_whatsapp_does_not_confirm_is_asked_again_a_few_times() {
        let test = start(WhatsApp::Connected, journal(), |d| {
            d.refusals = Mutex::new(1)
        });
        test.tell(Event::Unlink);
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!(
            test.did(),
            ["unlink", "connect", "unlink", "disconnect", "forget"]
        );

        let test = start(WhatsApp::Connected, journal(), |d| {
            d.refusals = Mutex::new(9)
        });
        // However often the product asks, the tries stay as far apart.
        for _ in 0..360 {
            let _ = test.events.send(Event::Unlink);
            sleep(Duration::from_secs(10)).await;
        }
        assert!(test.life.is_finished());
        let asked_at = test.device.asked_at.lock().unwrap().clone();
        let gaps = asked_at.windows(2).map(|w| (w[1] - w[0]).as_secs());
        assert_eq!(gaps.collect::<Vec<_>>(), AGAIN);
        let ending = test.journal.lock().unwrap().ending().unwrap();
        assert_eq!(ending, Some(Ending::Unlink));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_while_unlinking_is_not_connected_after() {
        let test = start(WhatsApp::Connected, journal(), |d| d.stops = true);
        test.tell(Event::Unlink);
        assert_eq!(test.after(3600).await, WhatsApp::Stopped);
        assert_eq!(test.did(), ["unlink", "disconnect"]);
        assert!(!test.life.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unlink_right_after_the_scan_counts() {
        let test = start(WhatsApp::Unlinked, journal(), |_| {});
        test.tell(Event::Link { receive: true });
        assert_eq!(test.after(22).await, WhatsApp::Connecting);
        test.tell(Event::Unlink);
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        assert_eq!(test.did(), ["link", "unlink", "disconnect", "forget"]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_end_that_cannot_be_written_is_not_lost() {
        for (event, reason) in [
            (Event::LoggedOut, Some("logged_out")),
            (Event::Unlink, None),
        ] {
            let disk = Disk::new("full");
            let test = start(WhatsApp::Connected, disk.journal(), |_| {});
            // An unlink is written first; what WhatsApp answered is not.
            let ending = match event {
                Event::Unlink => "unlinked",
                _ => "logged_out",
            };
            let other = rusqlite::Connection::open(&disk.0).unwrap();
            let full = format!(
                "CREATE TRIGGER full BEFORE INSERT ON setting WHEN NEW.value = '{ending}'
                 BEGIN SELECT RAISE(ABORT, 'full'); END;"
            );
            other.execute_batch(&full).unwrap();
            test.tell(event);
            assert_ne!(test.after(300).await, WhatsApp::Unlinked);
            other.execute_batch("DROP TRIGGER full").unwrap();
            assert_eq!(test.after(300).await, WhatsApp::Unlinked);
            assert_eq!(test.reason().as_deref(), reason);
            let asked = test.did().iter().filter(|d| **d == "unlink").count();
            assert_eq!(asked, usize::from(event == Event::Unlink));
            test.life.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn history_still_being_written_is_waited_for() {
        let test = start(WhatsApp::Connected, journal(), |_| {});
        let import = test.journal.lock().unwrap().imports.clone();
        let key = whatsapp_rust::HistorySyncKey::new("c", "s", "i");
        let expected = test.journal.lock().unwrap().expect_history(&key, b"n");
        expected.unwrap();
        test.tell(Event::LoggedOut);
        assert_eq!(test.after(60).await, WhatsApp::Unlinking);
        let mut photo = receipt();
        photo.item = Item::Message {
            message: MessageRef {
                chat_id: String::new(),
                from_me: false,
                message_id: "A".into(),
            },
            at: 1,
            history: true,
            content: Content::Image {
                media: Media {
                    media_id: "a".into(),
                    mime: "image/jpeg".into(),
                    size: 4,
                },
                text: None,
                truncated: false,
            },
        };
        photo.source = Some(b"a".as_slice().into());
        test.journal.lock().unwrap().record(vec![photo]).unwrap();
        drop(import);
        assert_eq!(test.after(60).await, WhatsApp::Unlinking);
        let batch = test.journal.lock().unwrap().batch().unwrap().unwrap();
        assert!(batch.items.last().unwrap().contains("media_unavailable"));
        test.journal.lock().unwrap().taken(batch.seq).unwrap();
        assert_eq!(test.after(60).await, WhatsApp::Unlinked);
        // What still downloads is not taken.
        let journal = test.journal.lock().unwrap();
        assert!(journal.unfinished_history().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_stop_nothing_is_done_on_whatsapp() {
        let test = start(WhatsApp::Connected, journal(), |_| {});
        test.device
            .status
            .send_modify(|s| s.whatsapp = WhatsApp::Stopped);
        for event in [Event::Over, Event::Unlink, Event::Link { receive: true }] {
            test.tell(event);
        }
        assert_eq!(test.after(60).await, WhatsApp::Stopped);
        assert_eq!(test.did(), ["disconnect"]);
        assert!(!test.life.is_finished());
    }
}
