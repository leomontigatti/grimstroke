//! The connection to the product (docs/contract.md). grimstroke opens it; the
//! product only answers.

use crate::contract::{MAX_FILE, Status};
use crate::files::Put;
use crate::journal::{Batch, Journal};
use crate::link;
use crate::logic::transfer_limit;
use crate::{error, info, warn};
use futures_util::{SinkExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Digest as _;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_websockets::{ClientBuilder, Limits, Message, upgrade};
use ureq::http::{HeaderValue, Uri, header};

const PROTOCOL: &str = "grimstroke.v1";
const MAX_FRAME: usize = 1024 * 1024;
const PING: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(90);
const CONNECT: Duration = Duration::from_secs(30);
const MAX_WAIT: Duration = Duration::from_secs(60);
const REVOKED: u16 = 4003;

// ---------- pairing ----------

/// The inbox this computer is paired with.
#[derive(Serialize, Deserialize)]
pub struct Inbox {
    pub url: String,
    token: String,
}

#[derive(Debug, PartialEq)]
pub enum PairError {
    /// Not an address grimstroke may talk to.
    Address,
    /// The code is wrong, used or expired.
    Refused,
    /// The product answered something the contract does not have.
    Answer,
    Unreachable,
}

impl Inbox {
    pub fn load(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Writes it beside `path`, to be renamed over it: a crash leaves the old one or
    /// the new one, whole.
    pub fn stage(&self, path: &Path) -> std::io::Result<PathBuf> {
        let new = path.with_extension("new");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&new)?;
        let written = file
            .write_all(&serde_json::to_vec(self)?)
            .and_then(|()| file.sync_all());
        if let Err(e) = written {
            // It can hold part of the token.
            drop(file);
            let _ = std::fs::remove_file(&new);
            return Err(e);
        }
        Ok(new)
    }

    /// Puts what `stage` wrote in its place.
    pub fn replace(staged: &Path, path: &Path) -> std::io::Result<()> {
        std::fs::rename(staged, path).inspect_err(|_| {
            // It holds the token.
            let _ = std::fs::remove_file(staged);
        })
    }

    /// A file a send names, or nothing when the product cannot give it. Blocks.
    pub fn file(&self, media_id: &str) -> Option<Vec<u8>> {
        let request = http(transfer_limit(MAX_FILE))
            .get(format!("{}/media/{media_id}", self.url))
            .header(header::AUTHORIZATION, bearer(&self.token)?);
        let mut answer = request.call().ok()?;
        if answer.status() != 200 {
            return None;
        }
        let file = answer.body_mut().with_config().limit(MAX_FILE);
        let file = file.read_to_vec().ok()?;
        (hex::encode(sha2::Sha256::digest(&file)) == media_id).then_some(file)
    }

    /// Gives the product a file. Blocks.
    pub fn put(&self, media_id: &str, mime: &str, file: &[u8]) -> Put {
        let Some(bearer) = bearer(&self.token) else {
            return Put::Later;
        };
        // The type is a stranger's text, and may not fit a header.
        let mime = HeaderValue::from_str(mime)
            .unwrap_or(HeaderValue::from_static("application/octet-stream"));
        let request = http(transfer_limit(file.len() as u64))
            .put(format!("{}/media/{media_id}", self.url))
            .header(header::AUTHORIZATION, bearer)
            .header(header::CONTENT_TYPE, mime);
        match request.send(file).map(|answer| answer.status().as_u16()) {
            Ok(200..=299) => Put::Stored,
            // Too large, not a type it takes, not a file it can use. Any other can pass.
            Ok(413 | 415 | 422) => Put::Refused,
            _ => Put::Later,
        }
    }
}

fn http(limit: Duration) -> ureq::Agent {
    // Deprecated only for lacking post-quantum key exchange. whatsapp-rust is on
    // `ring` too, and a second provider would need more build tools on Windows.
    #[allow(deprecated)]
    let crypto = Arc::new(rustls::crypto::ring::default_provider());
    let config = ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(crypto)
                .build(),
        )
        // A redirect could carry the code or the token somewhere else.
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(limit));
    ureq::Agent::new_with_config(config.build())
}

/// Trades a one-time code for a token. Blocks.
pub fn pair(address: &str, code: &str) -> Result<Inbox, PairError> {
    let (address, origin) = endpoint(address).ok_or(PairError::Address)?;
    let mut answer = http(CONNECT)
        .post(format!("{address}/pair"))
        .content_type("application/json")
        .send(json!({"contract": 1, "code": code}).to_string())
        .map_err(|_| PairError::Unreachable)?;
    match answer.status().as_u16() {
        200 => {}
        403 => return Err(PairError::Refused),
        _ => return Err(PairError::Answer),
    }
    let body = answer
        .body_mut()
        .with_config()
        .limit(64 * 1024)
        .read_to_vec();
    let inbox: Inbox = body
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or(PairError::Answer)?;
    match endpoint(&inbox.url) {
        Some((url, its_origin)) if its_origin == origin && bearer(&inbox.token).is_some() => {
            Ok(Inbox { url, ..inbox })
        }
        _ => Err(PairError::Answer),
    }
}

/// The scheme, host and port that decide who gets the token.
type Origin = (bool, String, u16);

/// An address without its trailing slash, and its origin. HTTPS only, or plain
/// HTTP to this same computer.
fn endpoint(address: &str) -> Option<(String, Origin)> {
    let uri: Uri = address.trim().parse().ok()?;
    let host = uri.host()?.to_ascii_lowercase();
    let bare = host.trim_matches(['[', ']']);
    let loopback = bare == "localhost"
        || bare
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback());
    let tls = match uri.scheme_str()? {
        "https" => true,
        "http" if loopback => false,
        _ => return None,
    };
    if uri.query().is_some() || uri.authority()?.as_str().contains('@') {
        return None;
    }
    let port = uri.port_u16().unwrap_or(if tls { 443 } else { 80 });
    // Rebuilt, so the scheme is in lowercase however it was typed.
    let (scheme, at, path) = (uri.scheme_str()?, uri.authority()?, uri.path());
    let address = format!("{scheme}://{at}{}", path.trim_end_matches('/'));
    Some((address, (tls, host, port)))
}

fn bearer(token: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    value.set_sensitive(true);
    (!token.is_empty()).then_some(value)
}

// ---------- the connection ----------

/// Between the connection and what acts on the product's frames.
pub struct Wire {
    /// Whether the product is connected.
    pub online: watch::Sender<bool>,
    /// `send` and `read` frames, as they come.
    /// Each has the number of the connection it came on.
    pub asked: mpsc::UnboundedSender<(u64, Value)>,
    /// The connection now. What an earlier one asked, and nobody has started on, the
    /// product asks again.
    pub connection: Arc<AtomicU64>,
    /// `link` and `unlink` frames.
    pub links: mpsc::UnboundedSender<link::Event>,
    /// Answers to the first two. One lost with the connection is asked for again.
    pub answers: mpsc::UnboundedReceiver<String>,
}

enum End {
    Revoked,
    /// Why, with nothing in it that names the product.
    Lost(String),
}

/// Keeps the product connected, for as long as it takes. Returns once the token is
/// revoked: the computer has to be paired again.
pub async fn serve(
    inbox: &Inbox,
    mut status: watch::Receiver<Status>,
    journal: Arc<Mutex<Journal>>,
    mut wire: Wire,
) {
    let mut wait = Duration::from_secs(1);
    loop {
        // Whether the product said anything: a connection it only opens and closes
        // does not count as one that works.
        let mut heard = false;
        let end = session(inbox, &mut status, &journal, &mut wire, &mut heard).await;
        wire.online.send_replace(false);
        match end {
            End::Revoked => return error("the product revoked this pairing", json!({})),
            End::Lost(why) => warn("product connection lost", json!({"why": why})),
        }
        if heard {
            wait = Duration::from_secs(1);
        }
        sleep(wait).await;
        wait = (wait * 2).min(MAX_WAIT);
    }
}

async fn session(
    inbox: &Inbox,
    status: &mut watch::Receiver<Status>,
    journal: &Mutex<Journal>,
    wire: &mut Wire,
    heard: &mut bool,
) -> End {
    let mut socket = match timeout(CONNECT, connect(inbox)).await {
        Ok(Ok(socket)) => socket,
        Ok(Err(end)) => return end,
        Err(_) => return End::Lost("timeout".into()),
    };
    info("product connected", json!({}));
    wire.online.send_replace(true);
    let connection = wire.connection.fetch_add(1, Ordering::SeqCst) + 1;
    let added: Arc<Notify> = journal.lock().unwrap().added.clone();
    let mut ping = tokio::time::interval_at(Instant::now() + PING, PING);
    let mut heard_at = Instant::now();
    let mut unanswered: Option<i64> = None;
    status.mark_changed();
    loop {
        // `status` goes first on every connection, so nothing else waits on it.
        let told = status.has_changed().is_ok_and(|changed| !changed);
        if told && unanswered.is_none() {
            unanswered = match hand_over(&mut socket, journal).await {
                Ok(seq) => seq,
                Err(end) => return end,
            };
        }
        let frame = tokio::select! {
            Ok(()) = status.changed() => {
                let status = status.borrow_and_update().clone();
                serde_json::to_string(&status).expect("a status is plain data")
            }
            Some(answer) = wire.answers.recv(), if told => answer,
            _ = ping.tick() => "ping".into(),
            _ = added.notified(), if unanswered.is_none() => continue,
            _ = sleep_until(heard_at + SILENCE) => return End::Lost("silent".into()),
            message = socket.next() => {
                let message = match message {
                    Some(Ok(message)) => message,
                    Some(Err(e)) => return lost(&e),
                    None => return End::Lost("closed".into()),
                };
                if let Some((code, _)) = message.as_close() {
                    return match u16::from(code) {
                        REVOKED => End::Revoked,
                        code => End::Lost(format!("close {code}")),
                    };
                }
                heard_at = Instant::now();
                *heard = true;
                let text = message.as_text().unwrap_or_default();
                let frame: Value = serde_json::from_str(text).unwrap_or_default();
                match frame["type"].as_str() {
                    Some("handover_ack") => {
                        let seq = frame["seq"].as_i64();
                        if let Some(seq) = seq.filter(|_| seq == unanswered) {
                            if let Err(e) = journal.lock().unwrap().taken(seq) {
                                return journal_failed(&e);
                            }
                            unanswered = None;
                        }
                    }
                    Some("send" | "read") => {
                        let _ = wire.asked.send((connection, frame));
                    }
                    Some("link") => match frame["receive"].as_bool() {
                        Some(receive) => {
                            let _ = wire.links.send(link::Event::Link { receive });
                        }
                        None => warn("a link without receive", json!({})),
                    },
                    Some("unlink") => {
                        let _ = wire.links.send(link::Event::Unlink);
                    }
                    _ => {}
                }
                continue;
            }
        };
        if let Err(end) = send(&mut socket, frame).await {
            return end;
        }
    }
}

/// Sends the next batch, if any, and returns the `seq` to wait for.
async fn hand_over(socket: &mut Socket, journal: &Mutex<Journal>) -> Result<Option<i64>, End> {
    let batch = journal.lock().unwrap().batch();
    let Some(Batch { seq, items }) = batch.map_err(|e| journal_failed(&e))? else {
        return Ok(None);
    };
    let items = items.join(",");
    let frame = format!(r#"{{"type":"handover","seq":{seq},"items":[{items}]}}"#);
    send(socket, frame).await?;
    Ok(Some(seq))
}

type Socket =
    tokio_websockets::WebSocketStream<tokio_websockets::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(inbox: &Inbox) -> Result<Socket, End> {
    let bearer = bearer(&inbox.token).ok_or_else(|| End::Lost("token".into()))?;
    // http(s) to ws(s).
    let url = format!("ws{}/connect", inbox.url.trim_start_matches("http"));
    let builder = ClientBuilder::new()
        .uri(&url)
        .map_err(|_| End::Lost("url".into()))?
        .limits(Limits::default().max_payload_len(Some(MAX_FRAME)))
        .add_header(header::AUTHORIZATION, bearer)
        .and_then(|b| {
            b.add_header(
                header::SEC_WEBSOCKET_PROTOCOL,
                HeaderValue::from_static(PROTOCOL),
            )
        })
        .map_err(|e| lost(&e))?;
    let (socket, answer) = builder.connect().await.map_err(|e| lost(&e))?;
    let spoken = answer.headers().get(header::SEC_WEBSOCKET_PROTOCOL);
    if spoken.is_none_or(|protocol| protocol != PROTOCOL) {
        return Err(End::Lost("protocol".into()));
    }
    Ok(socket)
}

async fn send(socket: &mut Socket, frame: String) -> Result<(), End> {
    // A peer that stops reading must not hold this up for ever.
    match timeout(SILENCE, socket.send(Message::text(frame))).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(lost(&e)),
        Err(_) => Err(End::Lost("silent".into())),
    }
}

fn journal_failed(e: &rusqlite::Error) -> End {
    End::Lost(format!("journal {:?}", e.sqlite_error_code()))
}

/// The library's messages can name the host: keep the kind.
fn lost(e: &tokio_websockets::Error) -> End {
    use tokio_websockets::Error;
    End::Lost(match e {
        Error::Upgrade(upgrade::Error::DidNotSwitchProtocols(401)) => return End::Revoked,
        Error::Upgrade(upgrade::Error::DidNotSwitchProtocols(code)) => format!("http {code}"),
        Error::Io(e) => format!("{:?}", e.kind()),
        Error::CannotResolveHost => "dns".into(),
        Error::Rustls(_) => "tls".into(),
        Error::PayloadTooLong { .. } => "frame too long".into(),
        _ => "websocket".into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::{Item, ReceiptStatus, WhatsApp};
    use crate::receive::{Contact, Entry};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_websockets::{CloseCode, ServerBuilder, WebSocketStream};

    /// A product on this computer: the test plays its side by hand.
    struct Product(TcpListener);

    impl Product {
        async fn new() -> (Self, Inbox) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/agents/a1", listener.local_addr().unwrap());
            let token = "made-up-token".into();
            (Self(listener), Inbox { url, token })
        }

        /// Answers one plain HTTP request and returns it.
        async fn answer(&self, response: String) -> String {
            let (mut stream, _) = self.0.accept().await.unwrap();
            let mut request = vec![];
            // A body can come after its headers; those here end in "}".
            while !request.ends_with(b"}")
                && (request.starts_with(b"P") || !request.ends_with(b"\r\n\r\n"))
            {
                let mut buffer = [0; 1024];
                let n = stream.read(&mut buffer).await.unwrap();
                request.extend_from_slice(&buffer[..n]);
            }
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        }

        async fn accept(&self) -> WebSocketStream<TcpStream> {
            let (stream, _) = self.0.accept().await.unwrap();
            let (request, socket) = ServerBuilder::new()
                .add_header(
                    header::SEC_WEBSOCKET_PROTOCOL,
                    HeaderValue::from_static(PROTOCOL),
                )
                .unwrap()
                .accept(stream)
                .await
                .unwrap();
            assert_eq!(request.uri().path(), "/agents/a1/connect");
            assert_eq!(request.headers()["authorization"], "Bearer made-up-token");
            assert_eq!(request.headers()["sec-websocket-protocol"], PROTOCOL);
            socket
        }
    }

    fn http_answer(status: &str, body: &str) -> String {
        let length = body.len();
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nLocation: /elsewhere\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
        )
    }

    async fn frame(socket: &mut WebSocketStream<TcpStream>) -> Value {
        let message = timeout(Duration::from_secs(10), socket.next()).await;
        let message = message.expect("a frame in time").unwrap().unwrap();
        serde_json::from_str(message.as_text().unwrap()).unwrap()
    }

    async fn acknowledge(socket: &mut WebSocketStream<TcpStream>, seq: &Value) {
        let ack = json!({"type": "handover_ack", "seq": seq}).to_string();
        socket.send(Message::text(ack)).await.unwrap();
    }

    fn receipt(id: &str) -> Entry {
        Entry {
            contact: Contact {
                lid: Some("1".into()),
                phone: None,
            },
            name: None,
            item: Item::Receipt {
                chat_id: String::new(),
                message_ids: vec![id.into()],
                status: ReceiptStatus::Read,
                at: 1,
            },
            history: false,
            source: None,
        }
    }

    fn wire() -> (
        Wire,
        mpsc::UnboundedReceiver<(u64, Value)>,
        mpsc::UnboundedSender<String>,
    ) {
        let (asked, asks) = mpsc::unbounded_channel();
        let (answer, answers) = mpsc::unbounded_channel();
        let connection = Arc::default();
        let wire = Wire {
            online: watch::Sender::new(false),
            asked,
            connection,
            links: mpsc::unbounded_channel().0,
            answers,
        };
        (wire, asks, answer)
    }

    fn journal() -> Arc<Mutex<Journal>> {
        Arc::new(Mutex::new(Journal::open(Path::new(":memory:")).unwrap()))
    }

    async fn pair_with(
        product: &Product,
        address: &str,
        answer: String,
    ) -> Result<Inbox, PairError> {
        let address = address.to_string();
        let pairing = tokio::task::spawn_blocking(move || pair(&address, "K7QM-2XWD"));
        let request = product.answer(answer).await;
        assert!(request.starts_with("POST /pair "), "{request}");
        let (_, body) = request.split_once("\r\n\r\n").unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body, json!({"contract": 1, "code": "K7QM-2XWD"}));
        pairing.await.unwrap()
    }

    #[tokio::test]
    async fn a_code_is_traded_for_the_inbox_and_its_token() {
        let (product, inbox) = Product::new().await;
        let address = inbox.url.replace("/agents/a1", "/");
        let body = json!({"url": inbox.url, "token": "t"}).to_string();
        let paired = pair_with(&product, &address, http_answer("200 OK", &body)).await;
        let paired = paired.ok().unwrap();
        assert_eq!((paired.url, paired.token), (inbox.url, "t".into()));

        // The token goes to the address the person typed, and nowhere else.
        let elsewhere = r#"{"url": "https://other.example/a1", "token": "t"}"#;
        for (answer, error) in [
            (http_answer("403 Forbidden", ""), PairError::Refused),
            (http_answer("307 Temporary Redirect", ""), PairError::Answer),
            (http_answer("200 OK", elsewhere), PairError::Answer),
        ] {
            let refused = pair_with(&product, &address, answer).await;
            assert_eq!(refused.err(), Some(error));
        }
    }

    #[test]
    fn plain_http_only_reaches_this_computer() {
        for (good, address) in [
            ("HTTPS://inbox.example/x/", "https://inbox.example/x"),
            ("http://localhost:80", "http://localhost:80"),
            ("http://[::1]:1/", "http://[::1]:1"),
        ] {
            assert_eq!(endpoint(good).unwrap().0, address);
        }
        for bad in [
            "http://inbox.example",
            "inbox.example",
            "ftp://inbox.example",
            "https://user@inbox.example",
            "https://inbox.example/?a=1",
            "http://127.0.0.1.example",
        ] {
            assert!(endpoint(bad).is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn what_is_not_acknowledged_comes_again_and_what_is_does_not() {
        let (product, inbox) = Product::new().await;
        let journal = journal();
        let (_status, statuses) = watch::channel(Status::default());
        journal.lock().unwrap().record(vec![receipt("A")]).unwrap();
        let serving = serve(&inbox, statuses, journal.clone(), wire().0);
        let test = async {
            let mut socket = product.accept().await;
            assert_eq!(frame(&mut socket).await["type"], "status");
            let first = frame(&mut socket).await;
            assert_eq!(first["items"][1]["message_ids"], json!(["A"]));
            // The connection drops before the acknowledgement.
            drop(socket);

            let mut socket = product.accept().await;
            assert_eq!(frame(&mut socket).await["type"], "status");
            let again = frame(&mut socket).await;
            assert_eq!(again["items"], first["items"]);
            // New items wait for the batch before them, and for its own `seq`.
            journal.lock().unwrap().record(vec![receipt("B")]).unwrap();
            acknowledge(&mut socket, &json!(999)).await;
            acknowledge(&mut socket, &again["seq"]).await;
            let next = frame(&mut socket).await;
            assert_eq!(next["items"].as_array().unwrap().len(), 1);
            assert_eq!(next["items"][0]["message_ids"], json!(["B"]));
            acknowledge(&mut socket, &next["seq"]).await;

            // One that comes while nothing waits is handed over at once.
            while journal.lock().unwrap().waiting().unwrap() > 0 {
                sleep(Duration::from_millis(5)).await;
            }
            journal.lock().unwrap().record(vec![receipt("C")]).unwrap();
            let last = frame(&mut socket).await;
            assert_eq!(last["items"][0]["message_ids"], json!(["C"]));
        };
        tokio::select! {
            _ = serving => panic!("the pairing was not revoked"),
            _ = test => {}
        }
    }

    #[tokio::test]
    async fn a_change_of_state_is_told() {
        let (product, inbox) = Product::new().await;
        let (status, statuses) = watch::channel(Status::default());
        let test = async {
            let mut socket = product.accept().await;
            assert_eq!(
                frame(&mut socket).await,
                json!({
                    "type": "status", "whatsapp": "unlinked", "reason": null, "link_id": null,
                    "receive": null, "phone": null, "qr": null, "history_progress": null,
                    "agent_version": env!("CARGO_PKG_VERSION")
                })
            );
            status.send_modify(|s| s.whatsapp = WhatsApp::Connected);
            assert_eq!(frame(&mut socket).await["whatsapp"], "connected");
        };
        tokio::select! {
            _ = serve(&inbox, statuses, journal(), wire().0) => panic!("the pairing was not revoked"),
            _ = test => {}
        }
    }

    #[tokio::test]
    async fn a_send_is_passed_on_and_a_waiting_answer_follows_status() {
        let (product, inbox) = Product::new().await;
        let (_status, statuses) = watch::channel(Status::default());
        let (wire, mut asks, answer) = wire();
        // An answer from before this connection still waits for `status`.
        answer.send(r#"{"type":"send_result"}"#.into()).unwrap();
        let test = async {
            let mut socket = product.accept().await;
            assert_eq!(frame(&mut socket).await["type"], "status");
            assert_eq!(frame(&mut socket).await["type"], "send_result");
            let send = r#"{"type":"send"}"#.to_string();
            socket.send(Message::text(send)).await.unwrap();
            let (connection, frame) = asks.recv().await.unwrap();
            assert_eq!((connection, &frame["type"]), (1, &json!("send")));
        };
        tokio::select! {
            _ = serve(&inbox, statuses, journal(), wire) => panic!("the pairing was not revoked"),
            _ = test => {}
        }
    }

    #[tokio::test]
    async fn the_product_can_ask_for_a_link_and_its_end() {
        let (product, inbox) = Product::new().await;
        let (_status, statuses) = watch::channel(Status::default());
        let (mut wire, _asks, _answer) = wire();
        let (links, mut asked) = mpsc::unbounded_channel();
        wire.links = links;
        let test = async {
            let mut socket = product.accept().await;
            for text in [
                r#"{"type":"link"}"#,
                r#"{"type":"link","receive":true}"#,
                r#"{"type":"unlink"}"#,
            ] {
                socket.send(Message::text(text)).await.unwrap();
            }
            let link = asked.recv().await.unwrap();
            assert_eq!(link, link::Event::Link { receive: true });
            assert_eq!(asked.recv().await.unwrap(), link::Event::Unlink);
        };
        tokio::select! {
            _ = serve(&inbox, statuses, journal(), wire) => panic!("the pairing was not revoked"),
            _ = test => {}
        }
    }

    #[tokio::test]
    async fn a_file_is_only_taken_when_it_is_the_one_named() {
        let (product, inbox) = Product::new().await;
        // SHA-256 of "test".
        let id = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
        let inbox = Arc::new(inbox);
        for (answer, file) in [
            (http_answer("200 OK", "test"), Some(b"test".to_vec())),
            (http_answer("200 OK", "tesT"), None),
            (http_answer("404 Not Found", "test"), None),
        ] {
            let from = inbox.clone();
            let fetching = tokio::task::spawn_blocking(move || from.file(id));
            let request = product.answer(answer).await;
            assert!(request.starts_with(&format!("GET /agents/a1/media/{id} ")));
            assert!(request.contains("Bearer made-up-token"));
            assert_eq!(fetching.await.unwrap(), file);
        }
    }

    #[test]
    fn a_pairing_that_cannot_be_saved_leaves_no_token() {
        let dir = std::env::temp_dir().join(format!("grimstroke-pair-{}", std::process::id()));
        let path = dir.join("product.json");
        // Nothing is renamed over a directory with something in it.
        std::fs::create_dir_all(path.join("in the way")).unwrap();
        let inbox: Inbox = serde_json::from_value(json!({"url": "", "token": "t"})).unwrap();
        let staged = inbox.stage(&path).unwrap();
        assert!(Inbox::replace(&staged, &path).is_err());
        assert!(!staged.exists());
        #[cfg(target_os = "linux")]
        {
            // A disk with no room.
            std::os::unix::fs::symlink("/dev/full", &staged).unwrap();
            assert!(inbox.stage(&path).is_err());
            assert!(staged.symlink_metadata().is_err());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn an_answer_to_a_file_says_if_it_is_worth_trying_again() {
        let (product, inbox) = Product::new().await;
        let inbox = Arc::new(inbox);
        for (answer, mime, outcome) in [
            ("204 No Content", "image/jpeg", Put::Stored),
            ("415 Unsupported Media Type", "a\nb", Put::Refused),
            ("401 Unauthorized", "image/jpeg", Put::Later),
            ("404 Not Found", "image/jpeg", Put::Later),
            ("302 Found", "image/jpeg", Put::Later),
            ("503 Service Unavailable", "image/jpeg", Put::Later),
        ] {
            let to = inbox.clone();
            let putting = tokio::task::spawn_blocking(move || to.put("9f86", mime, b"{file}"));
            let request = product.answer(http_answer(answer, "")).await.to_lowercase();
            assert!(request.starts_with("put /agents/a1/media/9f86 "));
            assert!(request.contains("bearer made-up-token"));
            assert!(request.contains("content-length: 6\r\n"));
            let sent = if mime.contains('/') {
                mime
            } else {
                "application/octet-stream"
            };
            assert!(request.contains(&format!("content-type: {sent}\r\n")));
            assert!(request.ends_with("{file}"));
            assert_eq!(putting.await.unwrap(), outcome);
        }
    }

    #[tokio::test]
    async fn a_revoked_token_ends_it() {
        let (product, inbox) = Product::new().await;
        let (_status, statuses) = watch::channel(Status::default());
        let refuse = product.answer(http_answer("401 Unauthorized", ""));
        tokio::join!(serve(&inbox, statuses.clone(), journal(), wire().0), refuse);

        let close = async {
            let mut socket = product.accept().await;
            let code = CloseCode::try_from(REVOKED).unwrap();
            let _ = socket.send(Message::close(Some(code), "")).await;
        };
        tokio::join!(serve(&inbox, statuses, journal(), wire().0), close);
    }

    #[tokio::test]
    async fn a_silent_product_is_pinged_then_left() {
        let (product, inbox) = Product::new().await;
        let (_status, statuses) = watch::channel(Status::default());
        let wire = wire().0;
        let mut online = wire.online.subscribe();
        let test = async {
            // Before the connection: its silence is counted from there.
            let started = Instant::now();
            let mut socket = product.accept().await;
            assert_eq!(frame(&mut socket).await["type"], "status");
            assert!(*online.borrow());
            tokio::time::pause();
            let mut pings = 0;
            while let Some(Ok(message)) = socket.next().await {
                pings += usize::from(message.as_text() == Some("ping"));
            }
            assert!(pings >= 2, "{pings}");
            assert!(started.elapsed() >= SILENCE);
            online.wait_for(|online| !online).await.unwrap();
        };
        tokio::select! {
            _ = serve(&inbox, statuses, journal(), wire) => panic!("the pairing was not revoked"),
            _ = test => {}
        }
    }
}
