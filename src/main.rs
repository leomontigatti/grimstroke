//! grimstroke: the send agent, on whatsapp-rust 0.9.0. A linked device that is
//! never online, never replies on its own and stops on enforcement signals. It
//! ignores everything inbound, unless linked with receive on: then it journals the
//! one-to-one chats for the product (docs/adr/0003-receive-mode-one-reader-at-a-time.md).
//! One-shot commands, and `run`, which stays connected to WhatsApp and the product
//! and can go in the background.

mod background;
mod contract;
mod files;
mod journal;
mod link;
mod logfile;
mod logic;
mod product;
mod receive;
mod running;
mod sender;

use contract::{Content, MAX_FILE, Qr, SendStatus, Status, Unavailable, WhatsApp};
use files::{Fetched, Put};
use journal::{Ending, Journal};
use logic::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, watch};
use whatsapp_rust::PresencePolicy;
use whatsapp_rust::http::UreqHttpClient;
use whatsapp_rust::pair_code::PairCodeOptions;
use whatsapp_rust::passkey::{AssertionRequest, CallbackAuthenticator, PasskeyError};
use whatsapp_rust::prelude::*;
use whatsapp_rust::transport::{
    BoxedStream, StreamDialer, TokioTransportError, TokioWebSocketTransportFactory,
};
use whatsapp_rust::types::events::{ConnectFailureReason, InboundMessage};
use whatsapp_rust::wacore::store::DevicePropsOverride;
use whatsapp_rust::{
    HistorySyncDurabilityHook, HistorySyncKey, HistorySyncMetadata, HookResult,
    InboundDurabilityHook,
};

// ---------- exit codes ----------
const EXIT_OK: i32 = 0;
const EXIT_ERR: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_PASSKEY: i32 = 3;
const EXIT_STOP: i32 = 4;

static DIR: OnceLock<PathBuf> = OnceLock::new();
static LOGFILE: OnceLock<Mutex<Option<logfile::LogFile>>> = OnceLock::new();
static EXIT: AtomicI32 = AtomicI32::new(EXIT_OK);

fn dir() -> &'static Path {
    DIR.get().expect("dir set")
}
fn db_path() -> PathBuf {
    dir().join("session.sqlite")
}
fn journal_path() -> PathBuf {
    dir().join("journal.sqlite")
}
fn inbox_path() -> PathBuf {
    dir().join("product.json")
}
fn running_path() -> PathBuf {
    dir().join("run.json")
}

// ---------- logging: JSON lines, ids/codes/timings only ----------

fn emit(level: &str, msg: &str, fields: Value) {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "time".into(),
        json!(chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false)),
    );
    obj.insert("level".into(), json!(level));
    obj.insert("msg".into(), json!(msg));
    if let Value::Object(m) = fields {
        obj.extend(m);
    }
    let line = Value::Object(obj).to_string();
    // A reader that has gone is no reason to end.
    let _ = writeln!(std::io::stdout(), "{line}");
    if let Some(m) = LOGFILE.get()
        && let Ok(mut g) = m.lock()
        && let Some(f) = g.as_mut()
    {
        f.write_line(&line);
    }
}
fn logging() -> bool {
    LOGFILE.get().is_some_and(|f| f.lock().unwrap().is_some())
}
/// Without the directories: they are those of the computer that built this.
fn place(at: &std::panic::Location) -> String {
    let file = at.file().rsplit(['/', '\\']).next().unwrap_or_default();
    format!("{file}:{}", at.line())
}
fn info(msg: &str, f: Value) {
    emit("INFO", msg, f)
}
fn warn(msg: &str, f: Value) {
    emit("WARN", msg, f)
}
fn error(msg: &str, f: Value) {
    emit("ERROR", msg, f)
}
fn fatal(msg: &str, f: Value) -> ! {
    error(msg, f);
    std::process::exit(EXIT_ERR)
}

/// whatsapp-rust logs through the `log` crate: keep WARN+ only, redacted.
struct LibLogger;
impl log::Log for LibLogger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            emit(
                &r.level().to_string(),
                &redact(&r.args().to_string()),
                json!({"mod": r.target()}),
            );
        }
    }
    fn flush(&self) {}
}

/// SQLite's own messages can carry the state directory's path.
fn sqlite_code(e: &rusqlite::Error) -> String {
    format!("{:?}", e.sqlite_error_code())
}

fn ms(d: Duration) -> String {
    format!("{}ms", d.as_millis())
}

// ---------- stop marker ----------

fn stop_path() -> PathBuf {
    dir().join("stop.json")
}
/// The signal that stopped the agent, until a person deletes the file.
fn read_stop() -> Option<String> {
    read_marker(dir())
}
fn read_marker(dir: &Path) -> Option<String> {
    match std::fs::read_to_string(dir.join("stop.json")) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        // One that cannot be read is still there.
        marker => Some(stop_reason(&marker.unwrap_or_default())),
    }
}
/// Made before connecting: turning it into the marker takes no room on the disk.
/// False when it cannot be, and a stop might then be forgotten.
fn make_spare_marker(dir: &Path) -> bool {
    let spare = dir.join("stop.spare");
    spare.is_file() || std::fs::write(spare, "{}\n").is_ok()
}
fn write_marker(dir: &Path, body: &str) {
    let marker = dir.join("stop.json");
    let Err(e) = std::fs::write(&marker, body) else {
        return;
    };
    // Without a marker the next start would connect.
    let spare = std::fs::rename(dir.join("stop.spare"), marker).is_ok();
    error(
        "stop marker not written",
        json!({"err": format!("{:?}", e.kind()), "spare_used": spare}),
    );
}

// ---------- shared agent state + event handler ----------

/// What the phone lists this as, under Linked devices.
const DEVICE_NAME: &str = "grimstroke";

#[derive(Default)]
struct State {
    start: Option<Instant>,
    watch: HashMap<String, Instant>, // our chosen ids -> send time
    /// WhatsApp's answers to those: the code when it refused one.
    acks: HashMap<String, Option<String>>,
    /// When this connection began, until its offline backlog is done.
    draining: Option<Instant>,
    /// The backlog was done before the library said it is connected, as it often is.
    drained: bool,
    connected_at: Option<Instant>,
    /// How long the last connection was up.
    lasted: Duration,
    /// How `run` paces its reconnects.
    reconnects: Reconnects,
    /// Set while `run` waits for the internet: whether it is back.
    internet_back: Option<Arc<AtomicBool>>,
    counts: BTreeMap<String, u64>,
    qr_n: u32,
    png: Option<PathBuf>,
}

struct Agent {
    st: Mutex<State>,
    /// Weak: the client holds this agent, and its files stay open while it lives.
    client: OnceLock<Weak<Client>>,
    /// Open only when the number is linked with receive on.
    journal: OnceLock<Arc<Mutex<Journal>>>,
    connected: Notify,
    offline_done: Notify,
    read_seen: Notify,
    paired: Notify,
    pair_failed: Notify,
    acked: Notify,
    /// The number of the connection now; no other agent of this process has it.
    connection: AtomicU64,
    /// `run`, when it is what this agent works for.
    run: Option<mpsc::UnboundedSender<link::Event>>,
    /// Being shut down: what WhatsApp still says changes nothing.
    done: AtomicBool,
    /// Why linking failed, in the contract's words.
    no_link: Mutex<&'static str>,
    status: watch::Sender<Status>,
    stopped: AtomicBool,
    disconnects: AtomicU32,
    /// The last try to connect never left the computer: WhatsApp saw nothing of it.
    unsent: Arc<AtomicBool>,
    passkey: AtomicBool,
}

/// For the one-shot commands; `run` goes by `Reconnects`.
const MAX_RECONNECTS: u32 = 3;

impl Agent {
    fn new() -> Arc<Self> {
        Self::with(watch::Sender::default(), None)
    }
    fn with(
        status: watch::Sender<Status>,
        run: Option<mpsc::UnboundedSender<link::Event>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            st: Mutex::new(State {
                start: Some(Instant::now()),
                ..Default::default()
            }),
            client: OnceLock::new(),
            journal: OnceLock::new(),
            connected: Notify::new(),
            offline_done: Notify::new(),
            read_seen: Notify::new(),
            paired: Notify::new(),
            pair_failed: Notify::new(),
            acked: Notify::new(),
            run,
            done: AtomicBool::new(false),
            no_link: Mutex::new("link_failed"),
            status,
            stopped: AtomicBool::new(false),
            disconnects: AtomicU32::new(0),
            unsent: Arc::default(),
            connection: AtomicU64::new(0),
            passkey: AtomicBool::new(false),
        })
    }
    fn client(&self) -> Option<Arc<Client>> {
        self.client.get()?.upgrade()
    }
    fn set_client(&self, client: &Arc<Client>) {
        let _ = self.client.set(Arc::downgrade(client));
    }
    fn t(&self) -> String {
        ms(self.st.lock().unwrap().start.unwrap().elapsed())
    }
    fn count(&self, k: impl Into<String>) {
        *self.st.lock().unwrap().counts.entry(k.into()).or_default() += 1;
    }
    fn watched(&self, id: &str) -> Option<Instant> {
        self.st.lock().unwrap().watch.get(id).copied()
    }
    fn stop(&self, reason: &str, f: Value) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let body = json!({"at": chrono::Utc::now().to_rfc3339(), "reason": reason, "detail": f});
        write_marker(dir(), &format!("{body}\n"));
        error(
            "STOP: enforcement signal, stopping and refusing further connects",
            json!({"reason": reason, "detail": f}),
        );
        if let Some(c) = self.client() {
            c.set_auto_reconnect(false);
        }
        set_stopped(&self.status, reason);
        // Even while being shut down: a stop is never missed.
        if let Some(run) = &self.run {
            let _ = run.send(link::Event::Over);
        }
        EXIT.store(EXIT_STOP, Ordering::SeqCst);
        // wake every waiter so the command unwinds and shuts down
        for n in [
            &self.connected,
            &self.offline_done,
            &self.read_seen,
            &self.paired,
            &self.pair_failed,
            &self.acked,
        ] {
            n.notify_one();
        }
    }
    fn tell_run(&self, event: link::Event) {
        if let Some(run) = &self.run
            && !self.done.load(Ordering::SeqCst)
        {
            let _ = run.send(event);
        }
    }
    /// Whether sends can go out as far as the offline backlog goes.
    fn drained(&self) -> bool {
        let since = self.st.lock().unwrap().draining;
        since.is_none_or(|s| s.elapsed() > Duration::from_secs(20))
    }
    /// Only a live link moves between these two: a stop, or an end the product was
    /// told of, stays.
    fn set_online(&self, online: bool) {
        if self.done.load(Ordering::SeqCst) {
            return;
        }
        self.status.send_modify(|s| {
            s.online = online && s.whatsapp != WhatsApp::Stopped;
            match (s.whatsapp, online) {
                (WhatsApp::Connecting, true) => s.whatsapp = WhatsApp::Connected,
                (WhatsApp::Connected, false) => s.whatsapp = WhatsApp::Connecting,
                _ => {}
            }
        });
    }
    /// The connection ended: what waits for the next one must not go out on this one.
    fn cut_off(&self) {
        self.set_online(false);
        if self.run.is_some()
            && let Some(journal) = self.journal.get()
            && let Err(e) = journal.lock().unwrap().history_cut_off()
        {
            error("journal write failed", json!({"err": sqlite_code(&e)}));
        }
    }
    /// Journals what the library's hooks do not cover: it does not hold back
    /// WhatsApp's ack for these, so a failed write loses them.
    fn journal_event(&self, entry: Option<receive::Entry>) {
        if let (Some(journal), Some(entry)) = (self.journal.get(), entry)
            && let Err(e) = journal.lock().unwrap().take_in(vec![entry])
            // Else the link is ending.
            && let Some(e) = e.downcast_ref()
        {
            error("journal write failed", json!({"err": sqlite_code(e)}));
        }
    }
    fn no_reconnect(&self) {
        if let Some(c) = self.client() {
            c.set_auto_reconnect(false);
        }
        self.tell_run(link::Event::Over);
    }
}

fn set_stopped(status: &watch::Sender<Status>, reason: &str) {
    status.send_modify(|s| {
        s.whatsapp = WhatsApp::Stopped;
        s.reason = Some(reason.into());
        (s.qr, s.online) = (None, false);
    });
}

/// Writes to the journal before the library acks to WhatsApp; an error leaves the
/// message with WhatsApp, which sends it again.
struct Receiver {
    journal: Arc<Mutex<Journal>>,
    status: watch::Sender<Status>,
}

#[async_trait::async_trait]
impl InboundDurabilityHook for Receiver {
    async fn on_messages(&self, _: Arc<Client>, batch: &[InboundMessage]) -> HookResult<()> {
        let entries = batch
            .iter()
            .filter_map(|m| receive::delivered(&m.info, &m.message))
            .collect();
        self.journal.lock().unwrap().take_in(entries)
    }
}

#[async_trait::async_trait]
impl HistorySyncDurabilityHook for Receiver {
    async fn on_notification(
        &self,
        key: &HistorySyncKey,
        _: &HistorySyncMetadata<'_>,
        notification: &[u8],
    ) -> HookResult<()> {
        let journal = self.journal.lock().unwrap();
        journal.expect_history(key, notification)
    }

    async fn on_compressed_chunk(
        &self,
        key: &HistorySyncKey,
        metadata: &HistorySyncMetadata<'_>,
        compressed: &[u8],
    ) -> HookResult<()> {
        let (journal, key, compressed) = (self.journal.clone(), key.clone(), compressed.to_vec());
        let skipped = tokio::task::spawn_blocking(move || {
            journal::import_history(&journal, &key, &compressed)
        })
        .await??;
        let Some(skipped) = skipped else {
            return Ok(());
        };
        if skipped > 0 {
            warn("history chats could not be read", json!({"count": skipped}));
        }
        show_progress(&self.status, metadata.progress);
        Ok(())
    }
}

/// Fetches again the history a crash cut off.
async fn finish_history(client: &Arc<Client>, agent: &Agent) {
    let Some(journal) = agent.journal.get() else {
        return;
    };
    let unfinished = match journal.lock().unwrap().unfinished_history() {
        Ok(unfinished) => unfinished,
        Err(e) => return error("journal read failed", json!({"err": sqlite_code(&e)})),
    };
    if unfinished.is_empty() {
        return;
    }
    for (key, notification) in unfinished {
        if let Err(e) = client
            .replay_history_sync_notification(&key, &notification)
            .await
        {
            warn(
                "history chunk not fetched; kept for the next connection",
                json!({"err": redact(&e.to_string())}),
            );
        }
    }
}

/// The phone can stop halfway, and a chunk fetched again brings its old progress. So
/// it goes once nothing has come for a while. Not every chunk brings one.
fn show_progress(status: &watch::Sender<Status>, progress: Option<u32>) {
    const STALE: Duration = Duration::from_secs(600);
    static CHUNKS: AtomicU64 = AtomicU64::new(0);
    let mut chunk = 0;
    // Counted and compared under the status's lock, so an old timer clears nothing new.
    status.send_modify(|s| {
        chunk = CHUNKS.fetch_add(1, Ordering::SeqCst) + 1;
        if progress.is_some() {
            s.history_progress = progress.filter(|p| *p < 100);
        }
    });
    let status = status.clone();
    tokio::spawn(async move {
        tokio::time::sleep(STALE).await;
        status.send_if_modified(|s| {
            CHUNKS.load(Ordering::SeqCst) == chunk && s.history_progress.take().is_some()
        });
    });
}

/// The host the library dials.
const WHATSAPP: &str = "web.whatsapp.com";

/// Paces the connections of `run`. The library asks before each try.
struct Pace(Arc<Agent>);

impl Pace {
    const LOOK: Duration = Duration::from_secs(10);

    /// Looks if the internet is back, and gives the time to wait for the answer. The
    /// library's own waits grow with each dial that fails, up to 15 minutes, so none is
    /// made until then.
    fn look(back: &Arc<AtomicBool>) -> Duration {
        let back = back.clone();
        tokio::spawn(async move {
            if let Ok(at) = network::lookup(WHATSAPP, 443).await
                && !network::route(at).await.is_err_and(|e| no_route(&e))
            {
                back.store(true, Ordering::SeqCst);
            }
        });
        Self::LOOK
    }
}

impl whatsapp_rust::ConnectAdmission for Pace {
    fn delay(&self) -> Duration {
        // The other commands have their own limit.
        if self.0.run.is_none() {
            return Duration::ZERO;
        }
        // The library says nothing of some ends, and then tries again at once.
        let unsaid = {
            let mut st = self.0.st.lock().unwrap();
            (st.draining, st.drained) = (None, false);
            st.connected_at.take()
        };
        if unsaid.is_some() {
            self.0.cut_off();
        }
        // The next try takes the place of one WhatsApp saw nothing of, and any rest
        // came before that one.
        if self.0.unsent.load(Ordering::SeqCst) {
            info("no internet; waiting for it", json!({}));
            // One of its own for each wait: a late answer to an earlier one ends nothing.
            let back = Arc::default();
            let wait = Self::look(&back);
            self.0.st.lock().unwrap().internet_back = Some(back);
            return wait;
        }
        let rest = {
            let mut st = self.0.st.lock().unwrap();
            st.internet_back = None;
            let said = std::mem::take(&mut st.lasted);
            let lasted = unsaid.map_or(said, |at| at.elapsed());
            st.reconnects.next(lasted)
        };
        if !rest.is_zero() {
            warn("connections do not last", json!({"next_try_in": ms(rest)}));
        }
        rest
    }

    fn recheck(&self) -> Duration {
        match &self.0.st.lock().unwrap().internet_back {
            Some(back) if !back.load(Ordering::SeqCst) => Self::look(back),
            _ => Duration::ZERO,
        }
    }
}

/// The computer's own network. No test uses it.
#[cfg(not(test))]
mod network {
    use std::net::SocketAddr;
    use tokio::net::{TcpStream, UdpSocket, lookup_host};

    pub async fn lookup(host: &str, port: u16) -> std::io::Result<SocketAddr> {
        let first = lookup_host((host, port)).await?.next();
        first.ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }
    /// Fails with no route to it. It sends nothing there: a UDP socket that connects
    /// only picks its route.
    pub async fn route(at: SocketAddr) -> std::io::Result<()> {
        let any = if at.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
        UdpSocket::bind(any).await?.connect(at).await
    }
    pub async fn open(at: SocketAddr) -> std::io::Result<TcpStream> {
        TcpStream::connect(at).await
    }
}
#[cfg(test)]
use tests::network;

fn no_route(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{HostUnreachable, NetworkDown, NetworkUnreachable};
    matches!(e.kind(), HostUnreachable | NetworkDown | NetworkUnreachable)
}

/// Dials as the library's own does, and tells `Pace` of a try that never left the
/// computer.
struct Dialer(Arc<AtomicBool>);

#[async_trait::async_trait]
impl StreamDialer for Dialer {
    async fn dial(&self, host: &str, port: u16) -> Result<BoxedStream, TokioTransportError> {
        // Set first: the library drops a dial that takes 20 s, and a lookup can.
        self.0.store(true, Ordering::SeqCst);
        let at = network::lookup(host, port).await?;
        self.0.store(false, Ordering::SeqCst);
        let stream = network::open(at).await.inspect_err(|e| {
            // Any other end, a silence too, may be WhatsApp's answer.
            self.0.store(no_route(e), Ordering::SeqCst);
        })?;
        Ok(Box::new(stream))
    }
}

struct Handler(Arc<Agent>);

impl EventHandler for Handler {
    fn handle_event(&self, event: Arc<Event>) {
        let a = &self.0;
        match &*event {
            Event::Connected(_) => {
                info("connected", json!({"t": a.t()}));
                {
                    let mut st = a.st.lock().unwrap();
                    st.draining = (!std::mem::take(&mut st.drained)).then(Instant::now);
                    st.connected_at = Some(Instant::now());
                }
                static CONNECTIONS: AtomicU64 = AtomicU64::new(0);
                let number = CONNECTIONS.fetch_add(1, Ordering::SeqCst) + 1;
                a.connection.store(number, Ordering::SeqCst);
                if a.run.is_some()
                    && let Some(journal) = a.journal.get()
                    && let Err(e) = journal.lock().unwrap().history_can_come()
                {
                    error("journal write failed", json!({"err": sqlite_code(&e)}));
                }
                a.set_online(true);
                a.connected.notify_one();
            }
            Event::Disconnected(d) => {
                let n = a.disconnects.fetch_add(1, Ordering::SeqCst) + 1;
                info(
                    "disconnected",
                    json!({"reason": format!("{:?}", d.reason), "n": n, "t": a.t()}),
                );
                a.cut_off();
                if a.run.is_some() {
                    let mut st = a.st.lock().unwrap();
                    st.lasted = st
                        .connected_at
                        .take()
                        .map_or(Duration::ZERO, |at| at.elapsed());
                    return;
                }
                // Capped reconnects: library backoff is Fibonacci+jitter; we allow 3.
                if n > MAX_RECONNECTS {
                    warn(
                        "reconnect cap reached; auto-reconnect off",
                        json!({"disconnects": n}),
                    );
                    a.no_reconnect();
                }
            }
            Event::OfflineSyncPreview(p) => info(
                "offline backlog preview (ignored)",
                json!({"total": p.total, "messages": p.messages, "receipts": p.receipts, "notifications": p.notifications, "appdata": p.app_data_changes, "calls": p.calls, "statuses": p.statuses}),
            ),
            Event::OfflineSyncCompleted(c) => {
                info(
                    "offline backlog done (ignored)",
                    json!({"count": c.count, "t": a.t()}),
                );
                {
                    let mut st = a.st.lock().unwrap();
                    st.drained = st.draining.take().is_none();
                }
                a.offline_done.notify_one();
                if let Some(client) = a.client() {
                    let a = a.clone();
                    tokio::spawn(async move {
                        if a.run.is_some() && !a.stopped.load(Ordering::SeqCst) {
                            set_unavailable(&client).await;
                        }
                        finish_history(&client, &a).await
                    });
                }
            }

            // ---- pairing ----
            Event::PairingQrCode(q) => {
                let n = {
                    let mut st = a.st.lock().unwrap();
                    st.qr_n += 1;
                    st.qr_n
                };
                if a.run.is_none() {
                    return show_qr(n, &q.code, q.timeout, a);
                }
                let until = chrono::Utc::now().timestamp_millis() + q.timeout.as_millis() as i64;
                a.status.send_if_modified(|s| {
                    let linking = s.whatsapp == WhatsApp::Linking;
                    if linking {
                        s.qr = Some(Qr {
                            code: q.code.clone(),
                            expires_at: until,
                        });
                    }
                    linking
                });
                info(
                    "qr handed to the product",
                    json!({"n": n, "valid": ms(q.timeout)}),
                );
            }
            Event::PairingQrCodesExhausted(_) => {
                error(
                    "QR codes exhausted (no scan); nothing was linked",
                    json!({}),
                );
                *a.no_link.lock().unwrap() = "qr_expired";
                a.pair_failed.notify_one();
            }
            Event::PairingCode(c) => {
                println!(
                    "\n  Pairing code: {}\n  On the phone: Linked devices > Link a device > Link with phone number instead.\n",
                    c.code
                );
                info(
                    "pairing code issued",
                    json!({"valid": ms(c.timeout), "t": a.t()}),
                );
            }
            Event::PairingCodeError(e) => {
                error(
                    "pairing code failed",
                    json!({"err": redact(&format!("{e:?}"))}),
                );
                a.pair_failed.notify_one();
            }
            Event::PairSuccess(p) => {
                // The phone's answer ends the connection, and the next is the link's first.
                a.st.lock().unwrap().reconnects.start_over();
                // Before any message of the number is written.
                if let Some(journal) = a.journal.get()
                    && let Err(e) = journal.lock().unwrap().linked_to(&p.id.user)
                {
                    error("journal write failed", json!({"err": sqlite_code(&e)}));
                    // `run` looks again at its next start, before it connects.
                    if a.run.is_some() {
                        a.no_reconnect();
                    }
                }
                if a.run.is_some()
                    && let Some(client) = a.client()
                {
                    let link = link_id(&client);
                    a.status.send_modify(|s| {
                        if s.whatsapp == WhatsApp::Linking {
                            s.whatsapp = WhatsApp::Connecting;
                        }
                        s.qr = None;
                        s.link_id = Some(link);
                        s.phone = Some(p.id.user.to_string());
                    });
                }
                info(
                    "pair success",
                    json!({"primary_platform": p.platform, "is_business": !p.business_name.is_empty(), "device": p.id.device, "id_server": format!("{:?}", p.id.server), "lid_server": format!("{:?}", p.lid.server), "t": a.t()}),
                );
                a.paired.notify_one();
            }
            Event::PairError(e) => {
                error("pair error", json!({"err": redact(&format!("{e:?}"))}));
                a.pair_failed.notify_one();
            }
            Event::PairPasskeyRequest(r) => {
                // Only reached if no authenticator is registered; we register one.
                report_passkey_json(&r.request_options_json);
                a.passkey.store(true, Ordering::SeqCst);
                a.pair_failed.notify_one();
            }
            Event::PairPasskeyConfirmation(c) => {
                info(
                    "passkey confirmation (not auto-confirmed)",
                    json!({"skip_handoff_ux": c.skip_handoff_ux}),
                );
            }
            Event::PairPasskeyError(e) => {
                error(
                    "passkey error",
                    json!({"continuation": e.continuation, "err": redact(&e.error)}),
                );
                a.pair_failed.notify_one();
            }

            // ---- enforcement / permanent disconnects -> stop ----
            Event::TemporaryBan(b) => a.stop(
                "temporary_ban",
                json!({"code": format!("{:?}", b.code), "expire": ms(b.expire)}),
            ),
            Event::ConnectFailure(c) => {
                error(
                    "connect failure",
                    json!({"reason": format!("{:?}", c.reason)}),
                );
                if matches!(
                    c.reason,
                    ConnectFailureReason::TempBanned
                        | ConnectFailureReason::AccountLocked
                        | ConnectFailureReason::UnknownLogout
                ) {
                    a.stop(
                        "connect_failure",
                        json!({"reason": format!("{:?}", c.reason)}),
                    );
                }
                // The library gives up here, and no `Disconnected` follows.
                if !c.reason.should_reconnect() {
                    a.no_reconnect();
                }
            }
            Event::ReachoutTimelockUpdate(u) => {
                warn(
                    "reachout timelock",
                    json!({"active": u.state.is_active, "type": u.state.enforcement_type, "ends": u.state.time_enforcement_ends}),
                );
                if u.state.is_active == Some(true) {
                    a.stop(
                        "reachout_timelock",
                        json!({"type": u.state.enforcement_type}),
                    );
                }
            }
            Event::LoggedOut(l) => {
                error(
                    "logged out",
                    json!({"on_connect": l.on_connect, "reason": format!("{:?}", l.reason)}),
                );
                a.set_online(false);
                if matches!(
                    l.reason,
                    ConnectFailureReason::TempBanned
                        | ConnectFailureReason::UnknownLogout
                        | ConnectFailureReason::AccountLocked
                ) {
                    a.stop("logged_out", json!({"reason": format!("{:?}", l.reason)}));
                } else {
                    a.tell_run(link::Event::LoggedOut);
                }
            }
            Event::StreamReplaced(_) => {
                error(
                    "stream replaced: another client uses this session; not reconnecting",
                    json!({}),
                );
                a.no_reconnect();
            }
            Event::ClientOutdated(_) => {
                error("client outdated; not reconnecting", json!({}));
                a.no_reconnect();
            }
            Event::StreamError(e) => warn("stream error", json!({"code": e.code})),

            // ---- acks + receipts for our ids ----
            Event::ServerAck(ack) => {
                let Some(sent) = a.watched(&ack.id) else {
                    a.count("ack_other");
                    return;
                };
                let ts = ack.timestamp.as_ref().map(|t| format!("{t:?}"));
                if let Some(code) = &ack.error {
                    error(
                        "server NACK for our message",
                        json!({"id": ack.id, "class": ack.class, "code": code, "server_ts": ts, "since_send": ms(sent.elapsed())}),
                    );
                    if is_stop_code(code) {
                        a.stop("nack", json!({"code": code}));
                    }
                } else {
                    info(
                        "server ack",
                        json!({"id": ack.id, "id_is_chosen": true, "class": ack.class, "server_ts": ts, "since_send": ms(sent.elapsed())}),
                    );
                }
                let mut st = a.st.lock().unwrap();
                st.acks.insert(ack.id.clone(), ack.error.clone());
                drop(st);
                a.acked.notify_one();
            }
            Event::Receipt(r) => {
                a.journal_event(receive::received(r));
                let mut mine = vec![];
                let mut sent_at = None;
                for id in &r.message_ids {
                    if let Some(t) = a.watched(id.as_str()) {
                        mine.push(id.as_str().to_string());
                        sent_at = Some(t);
                    }
                }
                let Some(sent) = sent_at else {
                    a.count("receipt_other");
                    return;
                };
                let typ = format!("{:?}", r.r#type);
                info(
                    "receipt",
                    json!({"type": typ, "ids": mine, "ids_match_chosen": true, "from_me": r.source.is_from_me, "sender_device": r.source.sender.device, "chat_server": format!("{:?}", r.source.chat.server), "server_ts": format!("{:?}", r.timestamp), "offline": r.offline, "since_send": ms(sent.elapsed())}),
                );
                if typ == "Read" || typ == "ReadSelf" {
                    a.read_seen.notify_one();
                }
            }

            // ---- inbound: ignored, counted ----
            Event::Messages(batch) => {
                for m in batch.messages.iter() {
                    if !batch.hook_committed {
                        a.journal_event(receive::delivered(&m.info, &m.message));
                    }
                    let s = &m.info.source;
                    let k = match s.chat.server {
                        Server::Group => "msg_group",
                        Server::Broadcast => "msg_status_or_broadcast",
                        Server::Newsletter => "msg_newsletter",
                        _ if s.is_from_me => "msg_from_me_other_device",
                        _ => "msg_direct",
                    };
                    a.count(k);
                }
            }
            Event::HistorySync(_) => a.count("history_sync"),
            Event::UndecryptableMessage(m) => {
                a.count("undecryptable");
                a.journal_event(receive::undecryptable(&m.info, m.decrypt_fail_mode));
            }
            Event::SelfPushNameUpdated(_) => info("own push name received", json!({})),
            other => a.count(format!("evt_{:?}", other.kind())),
        }
    }
}

fn show_qr(n: u32, code: &str, timeout: Duration, a: &Agent) {
    use qrcode::QrCode;
    use qrcode::render::unicode::Dense1x2;
    let Ok(qr) = QrCode::new(code.as_bytes()) else {
        error("qr encode failed", json!({}));
        return;
    };
    let png = dir().join("link-qr.png");
    let img = qr
        .render::<image::Luma<u8>>()
        .min_dimensions(512, 512)
        .build();
    if let Err(e) = img.save(&png) {
        warn("write qr png failed", json!({"err": e.to_string()}));
    }
    let term = qr
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build();
    println!(
        "\nQR #{n} (valid {}s). Scan: WhatsApp > Settings > Linked devices > Link a device\n{term}",
        timeout.as_secs()
    );
    println!(
        "PNG: {}\nMarkdown: ![link QR]({})",
        png.display(),
        png.display()
    );
    a.st.lock().unwrap().png = Some(png);
    info(
        "qr issued",
        json!({"n": n, "valid": ms(timeout), "t": a.t()}),
    );
}

fn report_passkey_json(raw: &str) {
    let v: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    error(
        "PASSKEY REQUESTED: WhatsApp wants a WebAuthn passkey assertion to link this device. This CLI has no authenticator that can sign for WhatsApp's relying party, so linking stops here. Nothing was linked.",
        json!({"rp_id": v.get("rpId"), "user_verification": v.get("userVerification"), "timeout_ms": v.get("timeout"), "allow_credentials": v.get("allowCredentials").and_then(|c| c.as_array()).map(|c| c.len())}),
    );
}

// ---------- building the bot ----------

/// A journal that cannot be looked at counts as there: opening it says what is wrong.
fn journal_exists() -> bool {
    !matches!(journal_path().try_exists(), Ok(false))
}

fn open_journal() -> rusqlite::Result<Option<Journal>> {
    journal_exists()
        .then(|| Journal::open(&journal_path()))
        .transpose()
}

/// The journal, when this number was linked with receive on. A journal that cannot
/// be read is an error, since going on could lose what WhatsApp holds for it.
fn receiving() -> rusqlite::Result<Option<Journal>> {
    match open_journal()? {
        Some(journal) if journal.receive()? => Ok(Some(journal)),
        _ => Ok(None),
    }
}

fn journal_or_exit(journal: rusqlite::Result<Option<Journal>>) -> Option<Arc<Mutex<Journal>>> {
    journal
        .unwrap_or_else(|e| fatal("open journal", json!({"err": sqlite_code(&e)})))
        .map(|journal| Arc::new(Mutex::new(journal)))
}

/// Only this user reads the session and the journal.
fn make_private() {
    #[cfg(unix)]
    for path in [db_path(), journal_path()] {
        use std::os::unix::fs::PermissionsExt as _;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::set_permissions(
                format!("{}{suffix}", path.display()),
                std::fs::Permissions::from_mode(0o600),
            );
        }
    }
}

/// The library's own waits for ever on a server gone silent. This one gives up, and
/// the library goes on to the next server.
fn http_client() -> UreqHttpClient {
    let config = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_per_write(Some(Duration::from_secs(60)))
        .timeout_global(Some(transfer_limit(MAX_FILE)))
        .tls_config(UreqHttpClient::tls_config_builder().build())
        .build();
    UreqHttpClient::with_agent(config.new_agent())
}

async fn build(
    agent: &Arc<Agent>,
    pair_code: Option<String>,
    receiving: Option<Arc<Mutex<Journal>>>,
) -> Bot {
    let store = SqliteStore::open(db_path().to_str().expect("utf8 path"))
        .await
        .unwrap_or_else(|e| fatal("open session store", json!({"err": e.to_string()})));
    make_private();
    // Anti-ban: of the library's DeviceProps only the name changes, to what this is
    // (platform UNKNOWN stays). It counts at linking alone. Never announce "available" (default policy is
    // Automatic = available on connect). With receive off, don't process history.
    let mut b = Bot::builder()
        .with_backend(store)
        .with_device_props(DevicePropsOverride::new().with_os(DEVICE_NAME))
        .with_presence_policy(PresencePolicy::Manual)
        .with_http_client(http_client())
        .with_event_handler(Handler(agent.clone()))
        .with_connect_admission(Pace(agent.clone()))
        .with_transport_factory(
            TokioWebSocketTransportFactory::new().with_dialer(Dialer(agent.unsent.clone())),
        );
    if let Some(journal) = receiving {
        let _ = agent.journal.set(journal.clone());
        let status = agent.status.clone();
        let receiver = Arc::new(Receiver { journal, status });
        b = b
            .with_inbound_durability_hook_arc(receiver.clone())
            .with_history_sync_durability_hook_arc(receiver);
    } else {
        b = b.skip_history_sync();
    }
    if let Some(phone) = pair_code {
        b = b.with_pair_code(PairCodeOptions {
            phone_number: phone,
            ..Default::default()
        });
    }
    // No test reaches WhatsApp.
    #[cfg(test)]
    let b = b.with_version((2, 3000, 1));
    b.build()
        .await
        .unwrap_or_else(|e| fatal("build client", json!({"err": redact(&e.to_string())})))
}

async fn install_passkey_surface(client: &Arc<Client>, agent: &Arc<Agent>) {
    // The PasskeyAuthenticator seam: we cannot produce an assertion, but we
    // make the request loud and stop, instead of hanging or failing silently.
    let a = agent.clone();
    let auth = CallbackAuthenticator::new(move |req: AssertionRequest| {
        let a = a.clone();
        Box::pin(async move {
            error(
                "PASSKEY REQUESTED: WhatsApp wants a WebAuthn passkey assertion to link this device. This CLI has no authenticator that can sign for WhatsApp's relying party, so linking stops here. Nothing was linked.",
                json!({"rp_id": req.rp_id, "user_verification": format!("{:?}", req.user_verification), "timeout_ms": req.timeout_ms, "allow_credentials": req.allow_credentials.len()}),
            );
            a.passkey.store(true, Ordering::SeqCst);
            a.pair_failed.notify_one();
            Err(PasskeyError::Backend(
                "no WebAuthn authenticator available in grimstroke".into(),
            ))
        })
    });
    client.set_passkey_authenticator(Arc::new(auth)).await;
}

async fn wait(n: &Notify, d: Duration) -> bool {
    tokio::select! {
        _ = n.notified() => true,
        _ = tokio::time::sleep(d) => false,
        _ = tokio::signal::ctrl_c() => false,
    }
}

async fn set_unavailable(client: &Client) {
    match client.presence().set_unavailable().await {
        Ok(()) => info("presence set unavailable", json!({})),
        Err(e) => info(
            "presence not sent; client stays offline (policy Manual)",
            json!({"why": redact(&e.to_string())}),
        ),
    }
}

// ---------- commands ----------

async fn cmd_link(args: &[String]) {
    let receive = args.first().is_some_and(|a| a == "--receive");
    let code = match &args[usize::from(receive)..] {
        [] => None,
        [f, p] if f == "--code" => {
            Some(parse_phone(p).unwrap_or_else(|e| fatal("bad --code phone", json!({"err": e}))))
        }
        _ => usage_exit(),
    };
    // Receive mode belongs to the link, so look for one before writing it.
    if db_path().exists() {
        let bot = build(&Agent::new(), None, None).await;
        if let Some(pn) = bot.client().pn() {
            fatal(
                "already linked; run logout first",
                json!({"self": mask_phone(&pn.user), "device": pn.device}),
            );
        }
    }
    if receive || journal_exists() {
        Journal::open(&journal_path())
            .and_then(|j| j.set_receive(receive))
            .unwrap_or_else(|e| fatal("write journal", json!({"err": sqlite_code(&e)})));
    }
    let agent = Agent::new();
    let bot = build(&agent, code, journal_or_exit(receiving())).await;
    let client = bot.client();
    agent.set_client(&client);
    install_passkey_surface(&client, &agent).await;
    let handle = bot.spawn();

    let ok = tokio::select! {
        _ = agent.paired.notified() => true,
        _ = agent.pair_failed.notified() => false,
        _ = tokio::signal::ctrl_c() => { error("aborted", json!({})); false }
        _ = tokio::time::sleep(Duration::from_secs(300)) => { error("link timed out", json!({})); false }
    };
    if let Some(p) = agent.st.lock().unwrap().png.take() {
        let _ = std::fs::remove_file(p);
    }
    if ok && !agent.stopped.load(Ordering::SeqCst) {
        info("linked", json!({"t": agent.t()}));
        // After pair-success the client reconnects as the new device; let the
        // initial key/app-state exchange settle briefly, then go away.
        if wait(&agent.connected, Duration::from_secs(30)).await {
            wait(&agent.offline_done, Duration::from_secs(15)).await;
            set_unavailable(&client).await;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        let pn = client.pn();
        info(
            "link done; disconnecting",
            json!({"self": pn.as_ref().map(|j| mask_phone(&j.user)), "device": pn.map(|j| j.device), "t": agent.t()}),
        );
    } else if agent.passkey.load(Ordering::SeqCst) {
        EXIT.store(EXIT_PASSKEY, Ordering::SeqCst);
    } else if EXIT.load(Ordering::SeqCst) == EXIT_OK {
        EXIT.store(EXIT_ERR, Ordering::SeqCst);
    }
    client.set_auto_reconnect(false);
    shutdown(handle, &agent).await;
    if !ok {
        // a failed/aborted link leaves an unpaired store; drop it
        remove_session();
    }
}

async fn cmd_send(args: &[String]) {
    let mut wait_for = Duration::from_secs(60);
    let mut typing = true;
    let mut rest: Vec<&String> = vec![];
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--wait" => {
                let v = it.next().unwrap_or_else(|| usage_exit());
                let secs: u64 = v
                    .trim_end_matches('s')
                    .parse()
                    .unwrap_or_else(|_| usage_exit());
                wait_for = Duration::from_secs(secs);
            }
            "--no-typing" => typing = false,
            _ => rest.push(a),
        }
    }
    if rest.len() < 2 {
        usage_exit();
    }
    let target = rest[0].as_str();
    let text = rest[1..]
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    if text.trim().is_empty() {
        fatal("empty text", json!({}));
    }

    let agent = Agent::new();
    let bot = build(&agent, None, journal_or_exit(receiving())).await;
    let client = bot.client();
    let Some(own) = client.pn() else {
        fatal("not linked; run link first", json!({}))
    };
    let phone = if target == "self" || target == "me" {
        own.user.to_string()
    } else {
        parse_phone(target).unwrap_or_else(|e| fatal("bad phone", json!({"err": e})))
    };
    let jid = Jid::pn(phone.clone());
    agent.set_client(&client);
    let handle = bot.spawn();

    if !wait(&agent.connected, Duration::from_secs(30)).await
        || agent.stopped.load(Ordering::SeqCst)
    {
        error("not connected within 30s", json!({}));
        EXIT.compare_exchange(EXIT_OK, EXIT_ERR, Ordering::SeqCst, Ordering::SeqCst)
            .ok();
        return shutdown(handle, &agent).await;
    }
    // Let the offline backlog drain (we ignore it) before doing anything.
    if !wait(&agent.offline_done, Duration::from_secs(20)).await {
        info("no offline-sync-complete within 20s, continuing", json!({}));
    }
    if agent.stopped.load(Ordering::SeqCst) {
        return shutdown(handle, &agent).await;
    }
    set_unavailable(&client).await;

    let id = client.generate_message_id();
    let id_s = id.as_str().to_string();
    info(
        "chosen message id",
        json!({"id": id_s, "to": mask_phone(&phone), "text_chars": text.chars().count()}),
    );

    if typing {
        let d = typing_duration(&text, rand::random::<f64>());
        info("typing", json!({"for": ms(d)}));
        show_typing(&client, &jid, d, || true).await;
    }

    let sent_at = Instant::now();
    agent.st.lock().unwrap().watch.insert(id_s.clone(), sent_at);
    let req = SendRequest::new(
        &jid,
        whatsapp_rust::waproto::whatsapp::Message::text(text.clone()),
    )
    .with_options(SendOptions::default().with_message_id(id.clone()));
    match client.send(req).await {
        Err(e) => {
            error(
                "send failed",
                json!({"id": id_s, "err": redact(&e.to_string()), "after": ms(sent_at.elapsed())}),
            );
            EXIT.compare_exchange(EXIT_OK, EXIT_ERR, Ordering::SeqCst, Ordering::SeqCst)
                .ok();
            return shutdown(handle, &agent).await;
        }
        Ok(res) => {
            let rid = res.message_id.as_str().to_string();
            agent.st.lock().unwrap().watch.insert(rid.clone(), sent_at);
            let f = res.recipient_fanout.as_ref();
            info(
                "send returned",
                json!({"chosen_id": id_s, "result_id": rid, "ids_equal": rid == id_s, "to_server": format!("{:?}", res.to.server), "returned_after": ms(sent_at.elapsed()),
                       "fanout_addressed": f.map(|f| f.addressed), "fanout_encrypted": f.map(|f| f.encrypted), "fanout_partial": f.map(|f| f.is_partial()), "skipped_primary": f.map(|f| f.skipped_primary)}),
            );
        }
    }
    // A nack still returns Ok from send(); the ServerAck event is the truth.
    if !wait(&agent.acked, Duration::from_secs(15)).await {
        warn("no server ack seen within 15s", json!({"id": id_s}));
    }
    if !agent.stopped.load(Ordering::SeqCst) {
        info("waiting for receipts", json!({"max": ms(wait_for)}));
        if wait(&agent.read_seen, wait_for).await {
            tokio::time::sleep(Duration::from_secs(2)).await; // trailing receipts
        }
    }
    info("send done", json!({"total": agent.t()}));
    shutdown(handle, &agent).await;
}

async fn show_typing(client: &Client, to: &Jid, time: Duration, connected: impl Fn() -> bool) {
    if let Err(e) = client.chatstate().send_composing(to).await {
        warn("composing failed", json!({"err": redact(&e.to_string())}));
    }
    tokio::time::sleep(time).await;
    // A new connection never said it was typing.
    if connected()
        && let Err(e) = client.chatstate().send_paused(to).await
    {
        warn("paused failed", json!({"err": redact(&e.to_string())}));
    }
}

async fn cmd_pair(args: &[String]) {
    let (address, code, replace) = match args {
        [address, code] => (address, code, false),
        [f, address, code] if f == "--replace" => (address, code, true),
        _ => usage_exit(),
    };
    let load = product::Inbox::load(&inbox_path());
    let paired =
        load.unwrap_or_else(|e| fatal("read pairing", json!({"err": format!("{:?}", e.kind())})));
    let (address, code) = (address.clone(), code.clone());
    let answer = tokio::task::spawn_blocking(move || product::pair(&address, &code));
    let inbox = answer
        .await
        .expect("pairing does not panic")
        .unwrap_or_else(|e| fatal("not paired", json!({"why": format!("{e:?}")})));
    // On disk before anything is deleted: a full disk then costs nothing.
    let unwritten = |e: std::io::Error| -> ! {
        fatal("write pairing", json!({"err": format!("{:?}", e.kind())}))
    };
    let staged = inbox.stage(&inbox_path()).unwrap_or_else(|e| unwritten(e));
    // What was read for one inbox never reaches another.
    if paired.is_some_and(|old| old.url != inbox.url) {
        if db_path().exists() {
            let _ = std::fs::remove_file(staged);
            fatal(
                "this is another inbox: run logout first, then pair with a new code",
                json!({}),
            );
        }
        if journal_exists() {
            let waiting = Journal::open(&journal_path()).and_then(|j| j.waiting());
            if !replace && !matches!(waiting, Ok(0)) {
                let _ = std::fs::remove_file(staged);
                fatal(
                    "this is another inbox, and the last one has not taken everything; to delete that, pair --replace with a new code",
                    json!({"to_hand_over": waiting.ok()}),
                );
            }
            remove_journal().unwrap_or_else(|e| {
                let _ = std::fs::remove_file(&staged);
                fatal("delete journal", json!({"err": format!("{:?}", e.kind())}))
            });
        }
    }
    product::Inbox::replace(&staged, &inbox_path()).unwrap_or_else(|e| unwritten(e));
    info("paired", json!({}));
}

/// Connects the number and the product, until Ctrl-C or an end neither comes back
/// from. The product keeps its connection when only WhatsApp's is over.
async fn cmd_run(args: &[String]) {
    if !args.is_empty() {
        usage_exit();
    }
    let inbox = match product::Inbox::load(&inbox_path()) {
        Ok(Some(inbox)) => inbox,
        Ok(None) => fatal("not paired; run pair first", json!({})),
        Err(e) => fatal("read pairing", json!({"err": format!("{:?}", e.kind())})),
    };
    // What an earlier link left is this inbox's too, linked now or not. And sends are
    // recorded here, whatever the mode.
    let journal = journal_or_exit(Journal::open(&journal_path()).map(Some));
    let journal = journal.expect("just opened");
    make_private();
    let status = watch::Sender::<Status>::default();
    let (links, events) = mpsc::unbounded_channel();
    let device = Arc::new(Device {
        status: status.clone(),
        run: links.clone(),
        journal: journal.clone(),
        now: Mutex::default(),
    });
    let stop = read_stop();
    device
        .resume(stop.is_some())
        .await
        .unwrap_or_else(|e| fatal("open journal", json!({"err": sqlite_code(&e)})));
    if let Some(reason) = stop {
        warn(
            "stop marker present, not connecting",
            json!({"reason": reason}),
        );
        set_stopped(&status, &reason);
    }
    let inbox = Arc::new(inbox);
    let (asked, asks) = mpsc::unbounded_channel();
    let connection = Arc::<AtomicU64>::default();
    let (tell, answers) = mpsc::unbounded_channel();
    let sender = sender::Sender {
        number: Number(device.clone()),
        inbox: inbox.clone(),
        journal: journal.clone(),
        status: status.subscribe(),
        answers: tell,
        connection: connection.clone(),
        next: tokio::time::Instant::now(),
    };
    tokio::spawn(sender.run(asks));
    let sides = Sides {
        device: device.clone(),
        inbox: inbox.clone(),
    };
    tokio::spawn(files::run(sides, journal.clone(), status.subscribe()));
    let online = watch::Sender::new(false);
    let (states, onlines) = (status.subscribe(), online.subscribe());
    let state_keeper =
        tokio::spawn(async move { running::keep(&running_path(), states, onlines).await });
    let wire = product::Wire {
        online,
        asked,
        connection,
        links,
        answers,
    };
    let serving = product::serve(&inbox, status.subscribe(), journal.clone(), wire);
    let life = link::Life {
        device: device.clone(),
        journal,
        status,
        events,
        pending: Default::default(),
    };
    tokio::select! {
        () = serving => {
            error("pair this computer again to go on", json!({}));
            EXIT.store(EXIT_ERR, Ordering::SeqCst);
        }
        () = life.run() => {
            error("WhatsApp's connection is over; run again to reconnect", json!({}));
            EXIT.store(EXIT_ERR, Ordering::SeqCst);
        }
        _ = tokio::signal::ctrl_c() => info("stopping", json!({})),
    }
    // Disconnecting can take a while, and a `start` in it must not hear of a `run`.
    state_keeper.abort();
    let _ = state_keeper.await;
    let _ = std::fs::remove_file(running_path());
    link::Device::disconnect(&*device).await;
}

/// The linked device `run` keeps, one agent for each time it connects anew.
struct Device {
    status: watch::Sender<Status>,
    run: mpsc::UnboundedSender<link::Event>,
    journal: Arc<Mutex<Journal>>,
    now: Mutex<Option<(Arc<Agent>, BotHandle)>>,
}

impl Device {
    fn agent(&self) -> Option<Arc<Agent>> {
        let now = self.now.lock().unwrap();
        now.as_ref().map(|(agent, _)| agent.clone())
    }

    fn client(&self) -> Option<Arc<Client>> {
        self.agent()?.client()
    }

    /// Only while that connection is the one there is: the number can have been
    /// unlinked, and another linked, since.
    fn on(&self, connection: u64) -> Option<(Arc<Agent>, Arc<Client>)> {
        let agent = self.agent()?;
        let client = agent.client()?;
        (agent.connection.load(Ordering::SeqCst) == connection).then_some((agent, client))
    }

    async fn build(&self, receive: bool) -> (Arc<Agent>, Bot) {
        let agent = Agent::with(self.status.clone(), Some(self.run.clone()));
        let receiving = receive.then(|| self.journal.clone());
        let bot = build(&agent, None, receiving).await;
        agent.set_client(&bot.client());
        (agent, bot)
    }

    fn start(&self, agent: Arc<Agent>, bot: Bot) {
        *self.now.lock().unwrap() = Some((agent, bot.spawn()));
    }

    /// Goes on from what is on disk, and connects if there is a link to use. Whether
    /// there is one, usable or not.
    async fn resume(&self, stopped: bool) -> rusqlite::Result<bool> {
        let (receive, ending) = {
            let journal = self.journal.lock().unwrap();
            (journal.receive()?, journal.ending()?)
        };
        if db_path().exists() {
            let (agent, bot) = self.build(receive).await;
            let client = bot.client();
            if let Some(pn) = client.pn() {
                // Again, in case linking was cut off before it could.
                self.journal.lock().unwrap().linked_to(&pn.user)?;
                self.status.send_modify(|s| {
                    if s.whatsapp != WhatsApp::Stopped {
                        s.whatsapp = match ending {
                            None => WhatsApp::Connecting,
                            Some(_) => WhatsApp::Unlinking,
                        };
                    }
                    s.qr = None;
                    s.link_id = Some(link_id(&client));
                    s.receive = Some(receive);
                    s.phone = Some(pn.user.to_string());
                });
                if !stopped && matches!(ending, None | Some(Ending::Unlink)) {
                    self.start(agent, bot);
                }
                return Ok(true);
            }
        }
        let mut journal = self.journal.lock().unwrap();
        match ending {
            // The session was deleted by hand meanwhile.
            Some(Ending::Unlink) => journal.set_ending(Some(Ending::Unlinked))?,
            Some(_) => {}
            None => journal.give_up_files()?,
        }
        Ok(false)
    }
}

#[async_trait::async_trait]
impl link::Device for Device {
    async fn link(&self, receive: bool) -> Result<(), &'static str> {
        // What a link cut off left behind.
        if !link::Device::forget(self).await {
            return Err("link_failed");
        }
        let (agent, bot) = self.build(receive).await;
        install_passkey_surface(&bot.client(), &agent).await;
        self.start(agent.clone(), bot);
        tokio::select! {
            _ = agent.paired.notified() => {}
            _ = agent.pair_failed.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(300)) => {
                *agent.no_link.lock().unwrap() = "qr_expired";
            }
        }
        // Set once it has paired.
        if self.status.borrow().link_id.is_some() {
            return Ok(());
        }
        let reason = match agent.passkey.load(Ordering::SeqCst) {
            true => "passkey_required",
            false => *agent.no_link.lock().unwrap(),
        };
        drop(agent);
        // It can still pair until it is down, and the library can have the phone's
        // answer without saying so. What is on disk tells.
        link::Device::disconnect(self).await;
        let stopped = self.status.borrow().whatsapp == WhatsApp::Stopped;
        match self.resume(stopped).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(reason),
            Err(e) => {
                error("journal failed", json!({"err": sqlite_code(&e)}));
                // As when pairing cannot be written: the next start looks again.
                let _ = self.run.send(link::Event::Over);
                Ok(())
            }
        }
    }

    async fn unlink(&self) -> bool {
        let Some((agent, client)) = self.agent().zip(self.client()) else {
            return false;
        };
        // The library says "logged out" whatever WhatsApp answers.
        agent.done.store(true, Ordering::SeqCst);
        let report = client.logout().await;
        let confirmed = matches!(report.deregistration, DeregistrationOutcome::Confirmed);
        if !confirmed {
            let outcome = redact(&format!("{:?}", report.deregistration));
            warn("logout not confirmed", json!({"outcome": outcome}));
        }
        drop((agent, client));
        self.disconnect().await;
        confirmed
    }

    async fn connect(&self) {
        let receive = self.status.borrow().receive == Some(true);
        let (agent, bot) = self.build(receive).await;
        self.start(agent, bot);
    }

    async fn disconnect(&self) {
        let Some((agent, handle)) = self.now.lock().unwrap().take() else {
            return;
        };
        agent.done.store(true, Ordering::SeqCst);
        let client = handle.client();
        client.set_auto_reconnect(false);
        let released = client.store_release();
        drop(client);
        shutdown(handle, &agent).await;
        drop(agent);
        self.status.send_modify(|s| s.online = false);
        // Windows deletes no file that is still open.
        if tokio::time::timeout(Duration::from_secs(10), released.wait())
            .await
            .is_err()
        {
            warn("the session is still open", json!({}));
        }
    }

    async fn forget(&self) -> bool {
        self.disconnect().await;
        remove_session();
        matches!(db_path().try_exists(), Ok(false))
    }
}

/// The linked number, for the product's sends.
struct Number(Arc<Device>);

#[async_trait::async_trait]
impl sender::Number for Number {
    async fn ready(&self) -> Option<u64> {
        loop {
            // Before the state: a reconnect in between then counts as one.
            let agent = self.0.agent();
            let connection = agent.as_ref().map(|a| a.connection.load(Ordering::SeqCst));
            let state = self.0.status.borrow().whatsapp;
            match state {
                WhatsApp::Connected => {
                    // As `send`: the offline backlog first, but not for ever.
                    let drained = agent.is_none_or(|a| a.drained());
                    // The library can end a connection and say nothing of it.
                    let up = self.0.client().is_some_and(|c| c.is_logged_in());
                    if drained && up && connection.is_some() {
                        return connection;
                    }
                }
                WhatsApp::Connecting => {}
                WhatsApp::Unlinked
                | WhatsApp::Linking
                | WhatsApp::Unlinking
                | WhatsApp::Stopped => return None,
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    async fn typing(&self, on: u64, to: &Jid, time: Duration) {
        if let Some((_, client)) = self.0.on(on) {
            show_typing(&client, to, time, || self.0.on(on).is_some()).await;
        }
    }

    async fn file_message(
        &self,
        content: &Content,
        file: Vec<u8>,
    ) -> Option<whatsapp_rust::waproto::whatsapp::Message> {
        use whatsapp_rust::download::MediaType;
        use whatsapp_rust::media::*;
        let kind = match content {
            Content::Image { .. } => MediaType::Image,
            Content::Document { .. } => MediaType::Document,
            Content::Voice { .. } => MediaType::Audio,
            Content::Text { .. } | Content::Unsupported { .. } => return None,
        };
        let client = self.0.client()?;
        let upload = match client.upload(file, kind, Default::default()).await {
            Ok(upload) => upload,
            Err(e) => {
                use whatsapp_rust::ClientUploadError as E;
                // Their text can hold what the server said, or an address with a key.
                let why = match &e {
                    E::Status { status, .. } => status.status.to_string(),
                    E::Session(e) => redact(&e.to_string()),
                    E::Http(_) => "http".into(),
                    E::NoHosts | E::AllHostsFailed => "no host took it".into(),
                    _ => "unexpected".into(),
                };
                warn("upload failed", json!({"err": why}));
                return None;
            }
        };
        Some(match content.clone() {
            Content::Image { media, text, .. } => {
                let mut options = ImageOptions::default().with_mimetype(media.mime);
                options.caption = text;
                image_message(upload, options)
            }
            Content::Document {
                media,
                file_name,
                text,
                ..
            } => {
                let mut options = DocumentOptions::default()
                    .with_mimetype(media.mime)
                    .with_file_name(file_name);
                options.caption = text;
                document_message(upload, options)
            }
            Content::Voice { seconds, .. } => {
                let options = AudioOptions::default().with_ptt(true);
                audio_message(upload, options.with_duration_seconds(seconds))
            }
            Content::Text { .. } | Content::Unsupported { .. } => return None,
        })
    }

    async fn send(
        &self,
        on: u64,
        to: &Jid,
        message_id: &str,
        message: whatsapp_rust::waproto::whatsapp::Message,
    ) -> SendStatus {
        let not_sent = SendStatus::failed(contract::SendError::NotSent);
        let Some((agent, client)) = self.0.on(on) else {
            return not_sent;
        };
        {
            // Receipts are logged for a day after their send.
            let mut st = agent.st.lock().unwrap();
            st.watch
                .retain(|_, sent| sent.elapsed() < Duration::from_secs(24 * 60 * 60));
            st.watch.insert(message_id.into(), Instant::now());
        }
        let Ok(id) = whatsapp_rust::MessageId::new(message_id) else {
            return not_sent;
        };
        let options = SendOptions::default().with_message_id(id);
        let sending = client.send(SendRequest::new(to, message).with_options(options));
        match tokio::time::timeout(Duration::from_secs(120), sending).await {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => {
                warn(
                    "send failed",
                    json!({"id": message_id, "err": redact(&e.to_string())}),
                );
                return if never_left(&e) {
                    not_sent
                } else {
                    SendStatus::Unknown
                };
            }
            Err(_) => return SendStatus::Unknown,
        }
        // A nack still returns Ok from send(); the ServerAck event is the truth.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match agent.st.lock().unwrap().acks.remove(message_id) {
                Some(None) => return SendStatus::Sent,
                Some(code) => {
                    return SendStatus::Failed {
                        error: contract::SendError::Rejected,
                        code,
                    };
                }
                None => {}
            }
            let acked = agent.acked.notified();
            if tokio::time::timeout_at(deadline, acked).await.is_err() {
                return SendStatus::Unknown;
            }
        }
    }

    async fn read(&self, on: u64, chat: &Jid, message_ids: &[String]) -> bool {
        let Some((_, client)) = self.0.on(on) else {
            return false;
        };
        let ids: Vec<&str> = message_ids.iter().map(String::as_str).collect();
        match client.mark_as_read(chat, None, &ids).await {
            Ok(()) => true,
            Err(e) => {
                warn(
                    "read receipt failed",
                    json!({"err": redact(&e.to_string())}),
                );
                // Ids WhatsApp could never have given stay so.
                matches!(e, whatsapp_rust::ReceiptError::MessageRef(_))
            }
        }
    }
}

/// Where files come from, and where they go.
struct Sides {
    device: Arc<Device>,
    inbox: Arc<product::Inbox>,
}

#[async_trait::async_trait]
impl files::Sides for Sides {
    async fn fetch(&self, source: &[u8]) -> Fetched {
        use whatsapp_rust::ErrorChainExt as _;
        use whatsapp_rust::download::{
            ClientDownloadError as E, DownloadLimits, DownloadPolicyError, Downloadable,
        };
        use whatsapp_rust::waproto::whatsapp as wa;
        let Some(client) = self.device.client() else {
            return Fetched::Later;
        };
        let Ok(message) = wa::Message::decode_from_slice(source) else {
            return Fetched::Never(Unavailable::Failed);
        };
        let base = message.get_base_message();
        let file: &dyn Downloadable = if let Some(image) = base.image_message.as_option() {
            image
        } else if let Some(document) = base.document_message.as_option() {
            document
        } else if let Some(audio) = base.audio_message.as_option() {
            audio
        } else {
            return Fetched::Never(Unavailable::Failed);
        };
        if file.file_length().is_some_and(|size| size > MAX_FILE) {
            return Fetched::Never(Unavailable::TooLarge);
        }
        // Encrypted it is a little longer. The library checks the file is the one the
        // message names.
        let limits = DownloadLimits::new(MAX_FILE + 1024, MAX_FILE);
        let e = match client.download(file, limits).await {
            Ok(file) => return Fetched::File(file),
            Err(e) => e,
        };
        warn("download failed", json!({"err": redact(&e.to_string())}));
        match e {
            E::ResourcePolicy(DownloadPolicyError::LimitExceeded { .. }) => {
                Fetched::Never(Unavailable::TooLarge)
            }
            // Not let in, which says nothing about the file.
            e if e.http_status() == Some(401) => Fetched::Later,
            E::ReferenceRejected(_) => Fetched::Never(Unavailable::Expired),
            E::Preparation(_) => Fetched::Never(Unavailable::Failed),
            e if e
                .sources()
                .any(|e| e.is::<whatsapp_rust::wacore::download::MediaDecryptionError>()) =>
            {
                Fetched::Broken
            }
            _ => Fetched::Later,
        }
    }

    async fn put(&self, media_id: &str, mime: &str, file: Arc<Vec<u8>>) -> Put {
        let (inbox, id, mime) = (self.inbox.clone(), media_id.to_string(), mime.to_string());
        let putting = tokio::task::spawn_blocking(move || inbox.put(&id, &mime, &file));
        putting.await.unwrap_or(Put::Later)
    }
}

/// The errors the library only gives before a message is on the wire.
fn never_left(e: &whatsapp_rust::SendError) -> bool {
    use whatsapp_rust::SendError;
    matches!(
        e,
        SendError::MessageRef(_)
            | SendError::NotLoggedIn
            | SendError::InvalidRequest(_)
            | SendError::NoRecipientDevice(_)
            | SendError::PrimaryDeviceRejected(_)
            | SendError::RecipientNoLid(_)
            | SendError::Client(whatsapp_rust::ClientError::NotConnected)
    )
}

/// Names this link and no other: every link makes new keys.
fn link_id(client: &Client) -> String {
    use sha2::Digest as _;
    let device = client.persistence_manager().get_device_snapshot();
    let key = device.identity_key.public_key.public_key_bytes();
    hex::encode(&sha2::Sha256::digest(key)[..16])
}

async fn cmd_logout(args: &[String]) {
    let local_only = match args {
        [] => false,
        [f] if f == "--local-only" => true,
        _ => usage_exit(),
    };
    if !db_path().exists() {
        info("no session; nothing to do", json!({}));
        return remove_session();
    }
    let agent = Agent::new();
    // A broken journal must not keep the number linked.
    let journal = receiving().unwrap_or_else(|e| {
        warn(
            "journal not readable; messages arriving during logout are lost",
            json!({"err": sqlite_code(&e)}),
        );
        None
    });
    let journal = journal.map(|journal| Arc::new(Mutex::new(journal)));
    let bot = build(&agent, None, journal).await;
    let client = bot.client();
    let Some(pn) = client.pn() else {
        info(
            "store has no linked device; deleting local files",
            json!({}),
        );
        drop(bot);
        return remove_session();
    };
    if local_only {
        drop(bot);
        remove_session();
        return info(
            "local session deleted; remove the device on the phone (Linked devices) by hand",
            json!({"device": pn.device}),
        );
    }
    agent.set_client(&client);
    let handle = bot.spawn();
    client.set_auto_reconnect(false);
    if !wait(&agent.connected, Duration::from_secs(30)).await {
        error(
            "could not connect for logout; remove the device on the phone then run logout --local-only",
            json!({}),
        );
        EXIT.store(EXIT_ERR, Ordering::SeqCst);
        return shutdown(handle, &agent).await;
    }
    let report = client.logout().await;
    match &report.deregistration {
        DeregistrationOutcome::Confirmed => {
            info("unlinked from phone", json!({"device": pn.device}))
        }
        other => {
            error(
                "logout not confirmed; remove the device on the phone (Linked devices) then run logout --local-only",
                json!({"outcome": redact(&format!("{other:?}"))}),
            );
            EXIT.store(EXIT_ERR, Ordering::SeqCst);
            return shutdown(handle, &agent).await;
        }
    }
    shutdown(handle, &agent).await;
    remove_session();
    info("local session deleted", json!({}));
}

/// `status` while another process holds the lock: the session is that one's to open.
fn status_of_the_holder() {
    if let Some(r) = read_stop() {
        warn("stop marker present", json!({"reason": r}));
    }
    let Some(mut state) = running::read(&running_path()) else {
        return info("another grimstroke command is at work", json!({}));
    };
    state["running"] = json!(true);
    state["paired"] = json!(inbox_path().exists());
    // Null when the journal cannot say.
    state["to_hand_over"] = json!(Journal::waiting_in(&journal_path()).ok());
    info("status", state);
}

async fn cmd_status() {
    if let Some(r) = read_stop() {
        warn("stop marker present", json!({"reason": r}));
    }
    let paired = inbox_path().exists();
    // Null when the journal cannot say.
    let (receive, waiting) = match open_journal() {
        Ok(Some(journal)) => (journal.receive().ok(), journal.waiting().ok()),
        Ok(None) => (Some(false), Some(0)),
        Err(e) => {
            warn("journal not readable", json!({"err": sqlite_code(&e)}));
            (None, None)
        }
    };
    if !db_path().exists() {
        return info(
            "status",
            json!({"running": false, "linked": false, "to_hand_over": waiting, "paired": paired}),
        );
    }
    // Opens the store only; no connection.
    let agent = Agent::new();
    let bot = build(&agent, None, None).await;
    let client = bot.client();
    let pn = client.pn();
    info(
        "status",
        json!({"running": false, "linked": pn.is_some(), "self": pn.as_ref().map(|j| mask_phone(&j.user)), "device": pn.as_ref().map(|j| j.device), "has_lid": client.lid().is_some(), "receive": receive, "to_hand_over": waiting, "paired": paired}),
    );
    drop(bot);
}

fn cmd_wamid(args: &[String]) {
    for s in args {
        match decode_wamid(s) {
            Ok(w) => println!(
                "chat_user={} server_type={} from_me={} message_id={} extra={:?}",
                w.chat_user,
                w.server_type,
                w.from_me.map_or("unknown".into(), |b| b.to_string()),
                w.message_id,
                w.extra
            ),
            Err(e) => {
                error("wamid decode", json!({"err": e}));
                EXIT.store(EXIT_ERR, Ordering::SeqCst);
            }
        }
    }
}

async fn shutdown(handle: BotHandle, agent: &Agent) {
    let counts = agent.st.lock().unwrap().counts.clone();
    if !counts.is_empty() {
        info("ignored inbound counts", json!({"counts": counts}));
    }
    let report = tokio::time::timeout(Duration::from_secs(15), handle.shutdown()).await;
    if report.is_err() {
        warn("shutdown timed out", json!({}));
    }
}

/// The file itself goes last, so a failure is met again the next time.
fn remove_journal() -> std::io::Result<()> {
    for suffix in ["-wal", "-shm", "-journal", ""] {
        match std::fs::remove_file(format!("{}{suffix}", journal_path().display())) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

fn remove_session() {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", db_path().display()));
    }
    let _ = std::fs::remove_file(dir().join("link-qr.png"));
}

fn usage() {
    eprintln!(
        "grimstroke (whatsapp-rust 0.9.0) - WhatsApp linked device

  grimstroke link [--receive] [--code <phone>]
                                            link as a companion (QR by default);
                                            --receive journals its one-to-one chats
  grimstroke send [--wait <secs>] [--no-typing] <phone|self> <text>
  grimstroke pair [--replace] <address> <code>
                                            pair with the product's inbox; --replace
                                            deletes what another inbox had yet to take
  grimstroke run                            stay connected to WhatsApp and the product
  grimstroke start                          run in the background, without a window
  grimstroke autostart on|off               start at each sign-in (Windows only)
  grimstroke status                         the session, and what a background run is
                                            doing (no network)
  grimstroke logout [--local-only]          unlink from the phone, delete session
  grimstroke wamid <wamid.…>                decode a Cloud API wamid (no network)

Global: --dir <path> (state dir, default .), --force (ignore stop.json; don't)
Exit codes: 0 ok, 1 error, 2 usage, 3 passkey required, 4 STOP (enforcement)"
    );
}
/// Takes the lock, waiting for as long as `patience` while another process has it.
fn try_lock_for(lock: &File, patience: Duration) -> bool {
    let until = Instant::now() + patience;
    loop {
        if lock.try_lock().is_ok() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn usage_exit() -> ! {
    usage();
    std::process::exit(EXIT_USAGE)
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut d = PathBuf::from(".");
    let mut force = false;
    while let Some(first) = args.first() {
        match first.as_str() {
            "--dir" if args.len() > 1 => {
                d = PathBuf::from(&args[1]);
                args.drain(..2);
            }
            "--force" => {
                force = true;
                args.remove(0);
            }
            _ => break,
        }
    }
    if args.is_empty() {
        usage_exit();
    }
    // Not `canonicalize`: on Windows it puts `\\?\` in front, which the sign-in line
    // and other programs may not take.
    let d = std::path::absolute(&d).unwrap_or(d);
    DIR.set(d).ok();
    let lf = logfile::LogFile::open(dir().join("agent.log")).ok();
    LOGFILE.set(Mutex::new(lf)).ok();
    log::set_logger(&LibLogger).ok();
    log::set_max_level(log::LevelFilter::Warn);
    // In the background nothing else would show it. Its text can hold anything.
    std::panic::set_hook(Box::new(|panic| {
        error("panic", json!({"at": panic.location().map(place)}));
    }));

    let cmd = args.remove(0);
    match cmd.as_str() {
        "wamid" => {
            cmd_wamid(&args);
            std::process::exit(EXIT.load(Ordering::SeqCst));
        }
        // Nobody would hear a background `run` say so.
        "start" | "autostart" if !logging() && args != ["off"] => fatal(
            "agent.log cannot be written in the directory of --dir",
            json!({}),
        ),
        "start" if args.is_empty() => {}
        "autostart" => {
            let on = match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["on"] => true,
                ["off"] => false,
                _ => usage_exit(),
            };
            background::set_autostart(dir(), on)
                .unwrap_or_else(|e| fatal("autostart not changed", json!({"why": e})));
            return info("autostart", json!({"on": on}));
        }
        "link" | "send" | "pair" | "run" | "logout" | "status" => {}
        _ => usage_exit(),
    }
    // One client per session: exclusive lock (std File::try_lock; works on Windows too).
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir().join("agent.lock"))
        .unwrap_or_else(|e| fatal("open lock", json!({"err": e.to_string()})));
    // `status` holds it for a moment too, and nobody would hear a background `run` give up.
    let patience = Duration::from_secs(if matches!(cmd.as_str(), "run" | "start") {
        2
    } else {
        0
    });
    if !try_lock_for(&lock, patience) {
        if cmd == "status" {
            return status_of_the_holder();
        }
        if cmd == "start" && running::read(&running_path()).is_some() {
            fatal(
                "grimstroke is already running; not started again",
                json!({}),
            );
        }
        fatal(
            "another grimstroke process holds the session (one client per session)",
            json!({}),
        );
    }
    let _ = std::fs::remove_file(running_path());
    if cmd == "start" {
        // `run` takes the lock itself.
        drop(lock);
        let pid = background::start(dir())
            .unwrap_or_else(|e| fatal("start", json!({"err": format!("{:?}", e.kind())})));
        return info("started; agent.log tells how it goes", json!({"pid": pid}));
    }
    if let Some(log) = LOGFILE.get().unwrap().lock().unwrap().as_mut() {
        log.keep_small();
    }
    // Under the lock: who held it can just have recorded a stop.
    // `run` reads the marker itself: it tells the product, and does not connect.
    if matches!(cmd.as_str(), "link" | "send")
        && !force
        && let Some(r) = read_stop()
    {
        fatal(
            "stop marker present, refusing to connect",
            json!({"reason": r, "file": stop_path().display().to_string()}),
        );
    }
    // Without the spare a stop might be forgotten. After a stop nothing connects.
    if matches!(cmd.as_str(), "link" | "send" | "run")
        && (cmd != "run" || read_stop().is_none())
        && !make_spare_marker(dir())
    {
        fatal(
            "stop.spare cannot be written, refusing to connect",
            json!({}),
        );
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        match cmd.as_str() {
            "link" => cmd_link(&args).await,
            "send" => cmd_send(&args).await,
            "pair" => cmd_pair(&args).await,
            "run" => cmd_run(&args).await,
            "logout" => cmd_logout(&args).await,
            "status" => cmd_status().await,
            _ => unreachable!(),
        }
    });
    // The lock goes with the process: until then its tasks can still write.
    std::process::exit(EXIT.load(Ordering::SeqCst));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests of the real client share one state directory.
    static STATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    /// When a try reached WhatsApp.
    static DIALS: Mutex<Vec<tokio::time::Instant>> = Mutex::new(vec![]);
    static NETWORK: Mutex<Network> = Mutex::new(Network::NoLookup);

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Network {
        NoLookup,
        /// Past the library's 20 s for a dial.
        SlowNoLookup,
        NoRoute,
        /// WhatsApp takes the connection and ends it at once.
        Quick,
        /// The same, on a computer that allows no UDP.
        NoUdp,
        Refused,
        Silent,
    }

    pub mod network {
        use super::*;
        use std::io::{Error, ErrorKind};

        pub async fn lookup(_: &str, _: u16) -> std::io::Result<()> {
            let now = *NETWORK.lock().unwrap();
            if now == Network::SlowNoLookup {
                tokio::time::sleep(Duration::from_secs(25)).await;
            }
            match now {
                Network::NoLookup | Network::SlowNoLookup => Err(Error::other("no such host")),
                _ => Ok(()),
            }
        }
        pub async fn route(_: ()) -> std::io::Result<()> {
            match *NETWORK.lock().unwrap() {
                Network::NoRoute => Err(ErrorKind::NetworkUnreachable.into()),
                Network::NoUdp => Err(ErrorKind::PermissionDenied.into()),
                _ => Ok(()),
            }
        }
        pub async fn open(_: ()) -> std::io::Result<tokio::io::DuplexStream> {
            let now = *NETWORK.lock().unwrap();
            if now == Network::NoRoute {
                return Err(ErrorKind::NetworkUnreachable.into());
            }
            DIALS.lock().unwrap().push(tokio::time::Instant::now());
            match now {
                Network::Refused => Err(ErrorKind::ConnectionRefused.into()),
                Network::Silent => std::future::pending().await,
                _ => Ok(tokio::io::duplex(1).0),
            }
        }
    }

    fn device() -> (Device, mpsc::UnboundedReceiver<link::Event>) {
        let dir = std::env::temp_dir().join(format!("grimstroke-device-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        DIR.get_or_init(|| dir);
        let journal = Journal::open(Path::new(":memory:")).unwrap();
        let (run, told) = mpsc::unbounded_channel();
        let device = Device {
            status: watch::Sender::default(),
            run,
            journal: Arc::new(Mutex::new(journal)),
            now: Mutex::default(),
        };
        (device, told)
    }

    #[test]
    fn a_marker_that_cannot_be_read_still_stops() {
        let dir = std::env::temp_dir().join(format!("grimstroke-marker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_marker(&dir), None);
        std::fs::write(dir.join("stop.json"), [0xff]).unwrap();
        assert!(read_marker(&dir).is_some());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_marker_that_cannot_be_written_is_made_of_the_spare() {
        let dir = std::env::temp_dir().join(format!("grimstroke-spare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(make_spare_marker(&dir));
        // Writing through it fails, and a rename replaces it.
        std::os::unix::fs::symlink(dir.join("none/there"), dir.join("stop.json")).unwrap();
        write_marker(&dir, "{}");
        assert!(read_marker(&dir).is_some());
        assert!(!dir.join("stop.spare").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn progress_goes_once_no_more_history_comes() {
        let status = watch::Sender::<Status>::default();
        let after = async |minutes: u64| {
            tokio::time::sleep(Duration::from_secs(minutes * 60)).await;
            status.borrow().history_progress
        };
        show_progress(&status, Some(40));
        assert_eq!(after(9).await, Some(40));
        show_progress(&status, Some(50));
        // One without progress keeps what is shown, and it goes on from there.
        show_progress(&status, None);
        assert_eq!(after(9).await, Some(50));
        assert_eq!(after(2).await, None);
        show_progress(&status, Some(99));
        show_progress(&status, Some(100));
        assert_eq!(after(0).await, None);
    }

    #[test]
    fn an_end_counts_by_how_long_it_was_up_told_by_the_library_or_not() {
        use whatsapp_rust::ConnectAdmission as _;
        let ends = |run: bool, told: bool| {
            let (link, _told) = mpsc::unbounded_channel();
            let agent = Agent::with(watch::Sender::default(), run.then_some(link));
            [180, 180, 180, 180, 601].map(|seconds| {
                agent
                    .status
                    .send_modify(|s| s.whatsapp = WhatsApp::Connecting);
                agent.set_online(true);
                let at = Instant::now().checked_sub(Duration::from_secs(seconds));
                agent.st.lock().unwrap().connected_at = Some(at.unwrap());
                if told {
                    let reason = whatsapp_rust::wacore::net::DisconnectReason::Unknown;
                    let end = whatsapp_rust::wacore::types::events::Disconnected::builder()
                        .reason(reason);
                    Handler(agent.clone()).handle_event(Arc::new(Event::Disconnected(end.build())));
                }
                let rest = Pace(agent.clone()).delay().as_secs() / 60;
                // Else sends would go out on it, and fail for good.
                assert!(!run || agent.status.borrow().whatsapp == WhatsApp::Connecting);
                rest
            })
        };
        assert_eq!(ends(true, true), [0, 0, 0, 15, 0]);
        assert_eq!(ends(true, false), [0, 0, 0, 15, 0]);
        assert_eq!(ends(false, false), [0; 5]);
    }

    /// The real client's own loop, through these networks for so many minutes each.
    /// Gives the seconds at which a try reached WhatsApp.
    async fn run_through(networks: &[(Network, u64)]) -> Vec<u64> {
        let _one = STATE.lock().await;
        let (device, mut told) = device();
        *NETWORK.lock().unwrap() = networks[0].0;
        let (agent, bot) = device.build(true).await;
        DIALS.lock().unwrap().clear();
        let start = tokio::time::Instant::now();
        device.start(agent, bot);
        for (network, minutes) in networks {
            *NETWORK.lock().unwrap() = *network;
            tokio::time::sleep(Duration::from_secs(60 * minutes)).await;
        }
        let dials = DIALS.lock().unwrap().clone();
        link::Device::forget(&device).await;
        assert!(told.try_recv().is_err());
        dials.iter().map(|at| (*at - start).as_secs()).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn run_rests_at_least_15_minutes_after_3_tries_that_reached_whatsapp() {
        for network in [Network::Quick, Network::Refused, Network::Silent] {
            let dials = run_through(&[(network, 60)]).await;
            let gaps: Vec<_> = dials.windows(2).map(|d| d[1] - d[0]).collect();
            assert!(gaps.len() >= 4, "{gaps:?}");
            assert!(gaps[..2].iter().all(|gap| *gap < 60), "{gaps:?}");
            assert!(gaps[2..].iter().all(|gap| *gap >= 15 * 60), "{gaps:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn run_tries_whatsapp_within_a_minute_of_the_internet_coming_back() {
        use Network::{NoLookup, NoRoute, NoUdp, Quick, SlowNoLookup};
        for (cut, back) in [
            (NoLookup, Quick),
            (SlowNoLookup, Quick),
            (NoRoute, Quick),
            (NoLookup, NoUdp),
        ] {
            for minutes in [1, 12 * 60] {
                let dials = run_through(&[(cut, minutes), (back, 1)]).await;
                assert!(
                    !dials.is_empty(),
                    "{cut:?}, {back:?} after {minutes} minutes"
                );
            }
        }
    }

    /// Else a connection that WhatsApp keeps ending would be tried on without a rest.
    #[tokio::test(start_paused = true)]
    async fn an_internet_cut_forgives_no_try_that_reached_whatsapp() {
        let dials = run_through(&[
            (Network::Quick, 10),
            (Network::NoLookup, 30),
            (Network::Quick, 14),
        ])
        .await;
        assert_eq!(dials.len(), 4, "{dials:?}");
    }

    #[test]
    fn sends_wait_for_the_backlog_whichever_way_round_it_is_told() {
        use whatsapp_rust::ConnectAdmission as _;
        use whatsapp_rust::wacore::types::events::{Connected, OfflineSyncCompleted};
        let (link, _told) = mpsc::unbounded_channel();
        let agent = Agent::with(watch::Sender::default(), Some(link));
        let tell = |event| {
            Handler(agent.clone()).handle_event(Arc::new(event));
            agent.drained()
        };
        let connected = || Event::Connected(Connected::builder().build());
        let done = || Event::OfflineSyncCompleted(OfflineSyncCompleted::builder().count(1).build());
        assert_eq!([tell(done()), tell(connected())], [true, true]);
        Pace(agent.clone()).delay();
        assert_eq!([tell(connected()), tell(done())], [false, true]);
        // One that ended in between says nothing of the next.
        Pace(agent.clone()).delay();
        tell(done());
        Pace(agent.clone()).delay();
        assert!(!tell(connected()));
    }

    /// The library is between connections, and has not said so.
    #[tokio::test(start_paused = true)]
    async fn no_send_goes_out_while_the_library_is_not_logged_in() {
        let _one = STATE.lock().await;
        let (device, _told) = device();
        let (agent, bot) = device.build(true).await;
        *device.now.lock().unwrap() = Some((agent.clone(), bot.spawn()));
        agent
            .status
            .send_modify(|s| s.whatsapp = WhatsApp::Connected);
        let device = Arc::new(device);
        let number = Number(device.clone());
        let soon = Duration::from_secs(60);
        let ready = sender::Number::ready(&number);
        assert!(tokio::time::timeout(soon, ready).await.is_err());
        link::Device::forget(&*device).await;
    }

    /// Windows deletes no file that is still open, so an end would never finish.
    #[tokio::test]
    async fn a_device_that_disconnects_lets_go_of_its_session() {
        let _one = STATE.lock().await;
        let (device, _told) = device();
        let (agent, bot) = device.build(true).await;
        install_passkey_surface(&bot.client(), &agent).await;
        let released = bot.client().store_release();
        device.start(agent, bot);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(db_path().exists());
        link::Device::disconnect(&device).await;
        let soon = Duration::from_millis(100);
        assert!(tokio::time::timeout(soon, released.wait()).await.is_ok());
        assert!(link::Device::forget(&device).await);
    }
}
