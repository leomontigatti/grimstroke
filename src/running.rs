//! `run.json`: what `run` is doing now, for `status` to tell while `run` holds the lock.
//! It stays behind when `run` is killed, so it counts only while the lock is held, and
//! whoever takes the lock deletes it first.

use crate::contract::Status;
use crate::logic::mask_phone;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use tokio::sync::watch;

/// Another program can have the file open for a moment.
const RETRY: Duration = Duration::from_secs(1);

fn state(status: &Status, product: bool) -> Value {
    json!({
        "linked": status.link_id.is_some(),
        "self": status.phone.as_deref().map(mask_phone),
        "receive": status.receive,
        "whatsapp": status.whatsapp,
        "reason": status.reason,
        "history_progress": status.history_progress,
        "product_connected": product,
    })
}

pub fn read(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Whole, or not there: an old state would be taken for the one now.
fn write(path: &Path, state: &Value) -> bool {
    let new = path.with_extension("json.new");
    let written =
        std::fs::write(&new, state.to_string()).and_then(|()| std::fs::rename(&new, path));
    if written.is_err() {
        let _ = std::fs::remove_file(path);
    }
    written.is_ok()
}

/// Keeps `path` true for as long as `run` lives.
pub async fn keep(
    path: &Path,
    mut status: watch::Receiver<Status>,
    mut product: watch::Receiver<bool>,
) {
    let mut written = Value::Null;
    loop {
        let now = state(&status.borrow_and_update(), *product.borrow_and_update());
        if now != written {
            // A failed write leaves nothing there, the last state included.
            written = Value::Null;
            if write(path, &now) {
                written = now.clone();
            }
        }
        tokio::select! {
            Ok(()) = status.changed() => {}
            Ok(()) = product.changed() => {}
            () = tokio::time::sleep(RETRY), if now != written => {}
            else => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_state_that_could_not_be_written_is_tried_again() {
        let dir = std::env::temp_dir().join(format!("grimstroke-state-{}", std::process::id()));
        let path = dir.join("run.json");
        // A file cannot take the place of a directory.
        std::fs::create_dir_all(&path).unwrap();
        let (_status, statuses) = watch::channel(Status::default());
        let (product, products) = watch::channel(true);
        let new = path.with_extension("json.new");
        let pause = || tokio::time::sleep(Duration::from_millis(50));
        let test = async {
            pause().await;
            assert!(read(&path).is_none());
            std::fs::remove_dir(&path).unwrap();
            while read(&path).is_none() {
                pause().await;
            }
            // Back to the state it wrote, after one it could not.
            std::fs::create_dir(&new).unwrap();
            product.send_replace(false);
            while read(&path).is_some() {
                pause().await;
            }
            std::fs::remove_dir(&new).unwrap();
            product.send_replace(true);
            while read(&path).is_none() {
                pause().await;
            }
        };
        let told = tokio::select! {
            () = keep(&path, statuses, products) => false,
            told = tokio::time::timeout(Duration::from_secs(10), test) => told.is_ok(),
        };
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(told);
    }

    #[test]
    fn the_number_is_masked_and_the_qr_left_out() {
        let status = Status {
            phone: Some("5491112345678".into()),
            qr: Some(crate::contract::Qr {
                code: "2@made-up".into(),
                expires_at: 1,
            }),
            ..Status::default()
        };
        let told = state(&status, true).to_string();
        assert!(told.contains("*********5678"), "{told}");
        assert!(
            !told.contains("54911") && !told.contains("made-up"),
            "{told}"
        );
    }
}
