//! Pure helpers, unit-tested without any WhatsApp connection.

use base64::Engine as _;
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

// ---------- recipient parsing ----------

/// "+54 9 11 1234-5678" -> "5491112345678". International numbers only
/// (8-15 digits, no leading 0); anything JID-shaped is refused, so groups,
/// status, broadcast and newsletters can never be targets.
pub fn parse_phone(s: &str) -> Result<String, String> {
    if s.contains('@') {
        return Err("give a phone number, not a JID (groups/status/broadcast/newsletters are not supported)".into());
    }
    let d: String = s.chars().filter(|c| c.is_ascii_digit()).collect();
    if d.is_empty() {
        return Err("no digits in phone number".into());
    }
    if d.starts_with('0') {
        return Err("phone number must be international (country code, no leading 0)".into());
    }
    if !(8..=15).contains(&d.len()) {
        return Err(format!("phone number has {} digits, want 8-15", d.len()));
    }
    Ok(d)
}

// ---------- typing indicator timing ----------

pub const TYPING_BASE: Duration = Duration::from_millis(1200);
pub const TYPING_PER_CHAR: Duration = Duration::from_millis(55);
pub const TYPING_JITTER: f64 = 0.25; // +-25%
pub const TYPING_MIN: Duration = Duration::from_millis(1500);
pub const TYPING_MAX: Duration = Duration::from_secs(10);

/// Scales with length (chars, not bytes), +-25% jitter, clamped. `r` in [0,1).
pub fn typing_duration(text: &str, r: f64) -> Duration {
    let n = text.chars().count() as u32;
    let d =
        (TYPING_BASE + TYPING_PER_CHAR * n).as_secs_f64() * (1.0 + TYPING_JITTER * (2.0 * r - 1.0));
    Duration::from_secs_f64(d).clamp(TYPING_MIN, TYPING_MAX)
}

/// The rest between two sends to anyone, on top of the typing. `r` in [0,1).
pub fn send_gap(r: f64) -> Duration {
    Duration::from_secs_f64(2.0 + 4.0 * r)
}

/// When `run` connects again. It counts the tries, not the drops: the library tells
/// of no drop when a dial or a login fails. A try that never left the computer is not
/// counted: `Pace` waits for the internet instead. The library's own waits, which grow
/// with each try, come on top.
#[derive(Debug, Default)]
pub struct Reconnects {
    /// Since a connection last lasted.
    tries: u32,
}

impl Reconnects {
    const LASTED: Duration = Duration::from_secs(10 * 60);
    const QUICK: u32 = 3;
    const REST: Duration = Duration::from_secs(15 * 60);

    /// How long to wait before the next try, given how long the last one was
    /// connected.
    pub fn next(&mut self, last: Duration) -> Duration {
        if last >= Self::LASTED {
            self.start_over();
        }
        let rest = if self.tries < Self::QUICK {
            Duration::ZERO
        } else {
            Self::REST
        };
        self.tries = self.tries.saturating_add(1);
        rest
    }

    pub fn start_over(&mut self) {
        self.tries = 0;
    }
}

/// The rest between two downloads: linking can bring thousands. `r` in [0,1).
pub fn fetch_gap(r: f64) -> Duration {
    Duration::from_secs_f64(1.0 + 2.0 * r)
}

/// The longest a file of this size may take: past it the other side has stalled, or
/// the line is slower than 64 KB/s.
pub fn transfer_limit(bytes: u64) -> Duration {
    Duration::from_secs(60 + bytes / (64 * 1024))
}

// ---------- stop-on-error codes ----------

pub const STOP_REASONS: [&str; 5] = [
    "temporary_ban",
    "connect_failure",
    "reachout_timelock",
    "logged_out",
    "nack",
];

/// The signal a stop marker records. A person can edit the file, and this is logged:
/// anything the agent does not write itself reads as unknown.
pub fn stop_reason(marker: &str) -> String {
    let reason = serde_json::from_str::<serde_json::Value>(marker)
        .ok()
        .and_then(|m| Some(m["reason"].as_str()?.to_string()));
    reason
        .filter(|r| STOP_REASONS.contains(&r.as_str()))
        .unwrap_or_else(|| "unknown".into())
}

/// Nack codes after which the agent stops using the number.
/// 463: missing tctoken / possible reachout timelock. 475: NewChatMessagesCapped.
pub fn is_stop_code(code: &str) -> bool {
    matches!(code.trim(), "463" | "475")
}

// ---------- redaction ----------

static JID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9A-Za-z._:\-]*@(s\.whatsapp\.net|lid|g\.us|broadcast|newsletter|c\.us|hosted\.lid|hosted)").unwrap()
});
static LONG_DIGITS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b[0-9]{7,}\b").unwrap());

/// Strip JIDs and long digit runs (phone numbers, LIDs) from library log lines.
pub fn redact(s: &str) -> String {
    let s = JID.replace_all(s, "<jid@$1>");
    LONG_DIGITS.replace_all(&s, "<n>").into_owned()
}

pub fn mask_phone(p: &str) -> String {
    if p.len() <= 4 {
        return "****".into();
    }
    format!("{}{}", "*".repeat(p.len() - 4), &p[p.len() - 4..])
}

// ---------- wamid decoding ----------

/// Decoded `wamid.<base64>`: a Thrift compact-protocol struct
/// `{1: {1: chat user (binary), 2: server type (i32)}, 2: fromMe (bool), 3: message id (binary)}`.
#[derive(Debug, Default, PartialEq)]
pub struct Wamid {
    pub chat_user: String,
    pub server_type: i32,
    pub from_me: Option<bool>,
    pub message_id: String,
    pub extra: BTreeMap<i16, String>,
}

const T_TRUE: u8 = 1;
const T_FALSE: u8 = 2;
const T_BYTE: u8 = 3;
const T_I16: u8 = 4;
const T_I32: u8 = 5;
const T_I64: u8 = 6;
const T_DOUBLE: u8 = 7;
const T_BINARY: u8 = 8;
const T_STRUCT: u8 = 12;

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

type R<T> = Result<T, String>;

impl Reader<'_> {
    fn byte(&mut self) -> R<u8> {
        let c = *self
            .b
            .get(self.p)
            .ok_or("unexpected end of wamid payload")?;
        self.p += 1;
        Ok(c)
    }
    fn varint(&mut self) -> R<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let c = self.byte()?;
            v |= u64::from(c & 0x7f) << shift;
            if c & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err("varint too long".into())
    }
    fn binary(&mut self) -> R<&[u8]> {
        let n = self.varint()? as usize;
        let end = self
            .p
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or("binary field overruns payload")?;
        let out = &self.b[self.p..end];
        self.p = end;
        Ok(out)
    }
    /// Calls `f(id, type)` per field; `f` must consume the field's value.
    fn strukt(&mut self, f: &mut dyn FnMut(&mut Self, i16, u8) -> R<()>) -> R<()> {
        let mut last = 0i16;
        loop {
            let h = self.byte()?;
            if h == 0 {
                return Ok(());
            }
            let (typ, delta) = (h & 0x0f, (h >> 4) as i16);
            let id = if delta != 0 {
                last + delta
            } else {
                zigzag(self.varint()?) as i16
            };
            last = id;
            f(self, id, typ)?;
        }
    }
    fn skip(&mut self, typ: u8) -> R<String> {
        Ok(match typ {
            T_TRUE => "true".into(),
            T_FALSE => "false".into(),
            T_BYTE => (self.byte()? as i8).to_string(),
            T_I16 | T_I32 | T_I64 => zigzag(self.varint()?).to_string(),
            T_DOUBLE => {
                if self.p + 8 > self.b.len() {
                    return Err("double overruns payload".into());
                }
                self.p += 8;
                "<double>".into()
            }
            T_BINARY => format!("{:?}", String::from_utf8_lossy(self.binary()?)),
            T_STRUCT => {
                self.strukt(&mut |r, _, t| r.skip(t).map(|_| ()))?;
                "<struct>".into()
            }
            t => return Err(format!("unsupported thrift type {t} in wamid")),
        })
    }
}

fn zigzag(v: u64) -> i64 {
    ((v >> 1) as i64) ^ -((v & 1) as i64)
}

pub fn decode_wamid(w: &str) -> R<Wamid> {
    let w = w.trim();
    let w = w.strip_prefix("wamid.").unwrap_or(w);
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
    let raw = [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|e| e.decode(w).ok())
        .ok_or("not base64")?;
    let mut r = Reader { b: &raw, p: 0 };
    let mut out = Wamid::default();
    r.strukt(&mut |r, id, typ| {
        match (id, typ) {
            (1, T_STRUCT) => r.strukt(&mut |r, id2, t2| {
                match (id2, t2) {
                    (1, T_BINARY) => {
                        out.chat_user = String::from_utf8_lossy(r.binary()?).into_owned()
                    }
                    (2, T_I32) => out.server_type = zigzag(r.varint()?) as i32,
                    _ => {
                        let s = r.skip(t2)?;
                        out.extra.insert(100 + id2, s);
                    }
                }
                Ok(())
            })?,
            (2, T_TRUE | T_FALSE) => out.from_me = Some(typ == T_TRUE),
            (3, T_BINARY) => out.message_id = String::from_utf8_lossy(r.binary()?).into_owned(),
            _ => {
                let s = r.skip(typ)?;
                out.extra.insert(id, s);
            }
        }
        Ok(())
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_quick_failures_in_a_row_slow_the_reconnects_until_one_lasts() {
        let (failed, quick, lasted) = (0, 599, 600);
        let mut reconnects = Reconnects::default();
        let mut rests = |lasts: [u64; 4]| {
            lasts.map(|last| reconnects.next(Duration::from_secs(last)).as_secs() / 60)
        };
        // The first is the first connection of all.
        assert_eq!(rests([failed, quick, failed, quick]), [0, 0, 0, 15]);
        assert_eq!(rests([quick, lasted, quick, failed]), [15, 0, 0, 0]);
        assert_eq!(rests([failed, failed, lasted, quick]), [15, 15, 0, 0]);
    }

    #[test]
    fn a_stop_marker_only_gives_a_signals_name() {
        assert_eq!(
            stop_reason(r#"{"reason": "temporary_ban"}"#),
            "temporary_ban"
        );
        for other in ["", "{}", r#"{"reason": "made_up_name"}"#] {
            assert_eq!(stop_reason(other), "unknown", "{other}");
        }
    }

    #[test]
    fn phone() {
        assert_eq!(parse_phone("+54 9 11 1234-5678").unwrap(), "5491112345678");
        assert_eq!(parse_phone("16503879439").unwrap(), "16503879439");
        for bad in [
            "",
            "011 1234 5678",
            "1234",
            "1234567890123456",
            "12036302@g.us",
            "status@broadcast",
            "123@newsletter",
        ] {
            assert!(parse_phone(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn typing() {
        let a20 = "a".repeat(20);
        assert_eq!(
            typing_duration(&a20, 0.5),
            TYPING_BASE + TYPING_PER_CHAR * 20
        );
        assert_eq!(typing_duration("", 0.0), TYPING_MIN);
        assert_eq!(typing_duration(&"x".repeat(5000), 0.99), TYPING_MAX);
        assert_eq!(typing_duration("ñññññ", 0.5), typing_duration("aaaaa", 0.5));
        let base = (TYPING_BASE + TYPING_PER_CHAR * 40).as_secs_f64();
        let a40 = "a".repeat(40);
        let (lo, hi) = (
            typing_duration(&a40, 0.0).as_secs_f64(),
            typing_duration(&a40, 0.999_999).as_secs_f64(),
        );
        assert!(
            lo >= base * 0.74 && hi <= base * 1.26 && lo < hi,
            "{lo}..{hi} around {base}"
        );
    }

    #[test]
    fn stop_codes() {
        assert!(is_stop_code("463") && is_stop_code("475") && is_stop_code(" 475 "));
        assert!(!is_stop_code("479") && !is_stop_code("") && !is_stop_code("4630"));
    }

    #[test]
    fn redaction() {
        let out = redact(
            "decrypt failed from 5491112345678:12@s.whatsapp.net in 120363000000000000@g.us lid 123456789012345@lid pn 5491112345678 id 3EB0ABCDEF",
        );
        for leak in ["5491112345678", "120363000000000000", "123456789012345"] {
            assert!(!out.contains(leak), "leaked {leak}: {out}");
        }
        assert!(out.contains("3EB0ABCDEF"));
        assert_eq!(mask_phone("5491112345678"), "*********5678");
    }

    #[test]
    fn wamid_meta_example() {
        let w =
            decode_wamid("wamid.HBgLMTY1MDM4Nzk0MzkVAgASGBQzQUFERjg0NDEzNDdFODU3MUMxMAA=").unwrap();
        assert_eq!(w.chat_user, "16503879439");
        assert_eq!(w.server_type, 1);
        assert_eq!(w.from_me, Some(false));
        assert_eq!(w.message_id, "3AADF8441347E8571C10");
        assert!(w.extra.is_empty());
    }

    #[test]
    fn wamid_round_trip_own_echo() {
        // What an echo of OUR send should look like: fromMe=true, our 3EB0 id.
        let (user, id) = ("5491112345678", "3EB0A1B2C3D4E5F6A7B8C9");
        let mut b = vec![0x1C, 0x18, user.len() as u8];
        b.extend_from_slice(user.as_bytes());
        b.extend_from_slice(&[0x15, 0x02, 0x00, 0x11, 0x18, id.len() as u8]);
        b.extend_from_slice(id.as_bytes());
        b.push(0);
        let w = decode_wamid(&format!(
            "wamid.{}",
            base64::engine::general_purpose::STANDARD.encode(&b)
        ))
        .unwrap();
        assert_eq!(
            (w.chat_user.as_str(), w.from_me, w.message_id.as_str()),
            (user, Some(true), id)
        );
    }

    #[test]
    fn wamid_garbage() {
        assert!(decode_wamid("wamid.!!!").is_err());
        let b64 = base64::engine::general_purpose::STANDARD.encode([0x1C, 0x18, 0x40]);
        assert!(decode_wamid(&format!("wamid.{b64}")).is_err());
    }

    #[test]
    fn qr_render_same_calls_as_link() {
        use qrcode::QrCode;
        use qrcode::render::unicode::Dense1x2;
        let code = format!("2@{},x,y,z", "A".repeat(180));
        let qr = QrCode::new(code.as_bytes()).unwrap();
        let p = std::env::temp_dir().join(format!("grimstroke-qr-{}.png", std::process::id()));
        qr.render::<image::Luma<u8>>()
            .min_dimensions(512, 512)
            .build()
            .save(&p)
            .unwrap();
        let b = std::fs::read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert!(b.starts_with(b"\x89PNG"));
        let term = qr.render::<Dense1x2>().quiet_zone(true).build();
        assert!(term.len() > 1000);
    }
}
