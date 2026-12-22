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
use tokio::time::{sleep, timeout};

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
        match event {
            Event::Link { receive } if self.whatsapp() == WhatsApp::Unlinked => {
                self.link(receive).await?;
            }
            Event::Unlink if linked => self.end(Ending::Unlink)?,
            Event::LoggedOut if linked => self.end(Ending::LoggedOut)?,
            Event::Over => return Ok(self.over().await),
            Event::Link { .. } | Event::Unlink | Event::LoggedOut => {}
        }
        Ok(true)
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
        let linked = self.device.link(receive).await;
        // What the product asked meanwhile is ignored.
        while let Ok(event) = self.events.try_recv() {
            if matches!(event, Event::LoggedOut | Event::Over) {
                self.pending.push_back(event);
            }
        }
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
                self.end(Ending::Unlinked)?;
                return Ok(true);
            }
            let Some(wait) = waits.next() else {
                return Ok(self.over().await);
            };
            if let Some(go_on) = self.wait(Duration::from_secs(wait)).await? {
                return Ok(go_on);
            }
            self.device.connect().await;
        }
    }

    /// Waits this long, unless WhatsApp ends it first: then whether to go on.
    async fn wait(&mut self, time: Duration) -> rusqlite::Result<Option<bool>> {
        match timeout(time, self.next()).await {
            Ok(Event::LoggedOut) => {
                self.end(Ending::Unlinked)?;
                Ok(Some(true))
            }
            Ok(Event::Over) => Ok(Some(self.over().await)),
            Ok(Event::Link { .. } | Event::Unlink) | Err(_) => Ok(None),
        }
    }

    /// The phone has let go: the product takes the rest, then nothing is left here.
    async fn finish(&mut self, ending: Ending) -> rusqlite::Result<bool> {
        self.unlinking(ending);
        self.device.disconnect().await;
        self.journal.lock().unwrap().give_up_files()?;
        while self.journal.lock().unwrap().waiting()? > 0 {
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
    use crate::contract::{Item, ReceiptStatus};
    use crate::receive::{Contact, Entry};
    use std::path::Path;

    /// Notes what is asked of the device; answers by script.
    struct Fake {
        did: Mutex<Vec<&'static str>>,
        link: Result<(), &'static str>,
        /// How many times WhatsApp does not confirm.
        refusals: Mutex<u32>,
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
                    .send_modify(|s| s.whatsapp = WhatsApp::Connected);
                self.online(true);
            }
            self.link
        }
        async fn unlink(&self) -> bool {
            self.note("unlink");
            self.online(false);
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
    async fn a_link_nobody_scans_says_why_and_leaves_nothing() {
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
        let journal = journal();
        journal
            .lock()
            .unwrap()
            .set_ending(Some(Ending::Unlink))
            .unwrap();
        let test = start(WhatsApp::Connecting, journal, |_| {});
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
        test.tell(Event::Unlink);
        sleep(Duration::from_secs(3600)).await;
        assert!(test.life.is_finished());
        assert_eq!(test.did().iter().filter(|d| **d == "unlink").count(), 4);
        let ending = test.journal.lock().unwrap().ending().unwrap();
        assert_eq!(ending, Some(Ending::Unlink));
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
