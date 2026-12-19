//! One JSON-in, JSON-out entry point shared by the app (through `ffi.rs`)
//! and the command-line tool.

use crate::node::{Config, Node, Source};
use base64::Engine as _;
use crate::store::Store;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Mutex, OnceLock};

static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static NODE: Mutex<Option<Node>> = Mutex::new(None);
static EVENTS: Mutex<Option<Receiver<String>>> = Mutex::new(None);
static TRANSFER: Mutex<Option<std::sync::Arc<crate::transfer::Transfer>>> = Mutex::new(None);

fn runtime() -> &'static tokio::runtime::Runtime {
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("could not start the async runtime")
    })
}

fn text<'a>(a: &'a Value, k: &str) -> Result<&'a str> {
    a[k].as_str().with_context(|| format!("missing '{k}'"))
}

fn int(a: &Value, k: &str) -> Result<i64> {
    a[k].as_i64().with_context(|| format!("missing '{k}'"))
}

fn bytes(a: &Value, k: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(text(a, k)?).map_err(|_| anyhow!("bad data in '{k}'"))
}

fn b64(data: &[u8]) -> Value {
    Value::String(base64::engine::general_purpose::STANDARD.encode(data))
}

fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "opus" => "audio/ogg",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "zip" => "application/zip",
        _ => "application/octet-stream",
    }
}

fn config(a: &Value) -> Result<Config> {
    let secret = hex::decode(text(a, "secret")?).map_err(|_| anyhow!("bad device secret"))?;
    if secret.len() < 32 {
        bail!("device secret is too short");
    }
    Ok(Config {
        dir: PathBuf::from(text(a, "dir")?),
        device_secret: secret,
        loopback: a["loopback"].as_bool().unwrap_or(false),
    })
}

/// Next event for the interface, if any.
pub fn poll() -> Option<String> {
    EVENTS.lock().unwrap().as_ref()?.try_recv().ok()
}

pub fn call(cmd: &str, a: &Value) -> Result<Value> {
    match cmd {
        "exists" => {
            let dir = PathBuf::from(text(a, "dir")?);
            return Ok(json!({ "exists": Store::exists(&dir), "passcode": Store::has_passcode(&dir) }));
        }
        "create" => {
            Node::create(&config(a)?, text(a, "name")?)?;
            return Ok(Value::Null);
        }
        "open" => {
            let mut slot = NODE.lock().unwrap();
            if slot.is_none() {
                let (node, events) = Node::start(config(a)?, a["passcode"].as_str(), runtime().handle())?;
                *EVENTS.lock().unwrap() = Some(events);
                *slot = Some(node);
            }
            return slot.as_ref().unwrap().profile();
        }
        // ---- setting up this device from another device or a backup ----
        "transfer_receive" => {
            let (link, t) = crate::transfer::receive(config(a)?, runtime().handle())?;
            if let Some(old) = TRANSFER.lock().unwrap().replace(t) {
                old.cancel();
            }
            return Ok(json!({ "link": link }));
        }
        "transfer_status" => {
            return Ok(match TRANSFER.lock().unwrap().as_ref() {
                Some(t) => serde_json::to_value(t.status())?,
                None => Value::Null,
            });
        }
        "transfer_confirm" => {
            if let Some(t) = TRANSFER.lock().unwrap().as_ref() {
                t.confirm();
            }
            return Ok(Value::Null);
        }
        "transfer_cancel" => {
            if let Some(t) = TRANSFER.lock().unwrap().take() {
                t.cancel();
            }
            return Ok(Value::Null);
        }
        "restore" => {
            Node::restore(&config(a)?, &PathBuf::from(text(a, "file")?), text(a, "phrase")?)?;
            return Ok(Value::Null);
        }
        "close" | "wipe" => {
            if let Some(node) = NODE.lock().unwrap().take() {
                node.stop();
            }
            *EVENTS.lock().unwrap() = None;
            if cmd == "wipe" {
                // Give SQLite and the socket a moment to let go of the files.
                std::thread::sleep(std::time::Duration::from_millis(300));
                Store::wipe(&PathBuf::from(text(a, "dir")?))?;
            }
            return Ok(Value::Null);
        }
        _ => {}
    }
    let node = NODE.lock().unwrap().clone().context("the app is locked")?;
    Ok(match cmd {
        "profile" => node.profile()?,
        "net" => node.net_status(),
        "invite" => node.create_invite()?,
        "add_contact" => node.add_contact(text(a, "link")?)?,
        "contacts" => node.contacts()?,
        "contact" => node.contact(int(a, "id")?)?,
        "set_verified" => {
            node.set_verified(int(a, "id")?, a["verified"].as_bool().unwrap_or(false))?;
            Value::Null
        }
        "rename_contact" => {
            node.rename_contact(int(a, "id")?, text(a, "name")?)?;
            Value::Null
        }
        "delete_contact" => {
            let id = int(a, "id")?;
            if id < 0 { node.group_delete(id)? } else { node.delete_contact(id)? }
            Value::Null
        }
        "group_accept" => {
            node.group_accept(int(a, "id")?)?;
            Value::Null
        }
        "download" => {
            node.download(int(a, "id")?)?;
            Value::Null
        }
        "messages" => serde_json::to_value(node.messages(int(a, "contact")?, a["limit"].as_i64().unwrap_or(300))?)?,
        "send" => {
            let chat = int(a, "contact")?;
            let msg = if chat < 0 { node.group_send(chat, text(a, "text")?)? } else { node.send_text(chat, text(a, "text")?)? };
            serde_json::to_value(msg)?
        }
        "group" => node.group(int(a, "id")?)?,
        "group_create" => {
            let ids: Vec<i64> = a["contacts"].as_array().map(|v| v.iter().filter_map(Value::as_i64).collect()).unwrap_or_default();
            json!(node.group_create(text(a, "name")?, &ids)?)
        }
        "group_add" => {
            node.group_add(int(a, "id")?, int(a, "contact")?)?;
            Value::Null
        }
        "group_remove" => {
            node.group_remove(int(a, "id")?, text(a, "fp")?)?;
            Value::Null
        }
        "group_rename" => {
            node.group_rename(int(a, "id")?, text(a, "name")?)?;
            Value::Null
        }
        "group_delete" => {
            node.group_delete(int(a, "id")?)?;
            Value::Null
        }
        "send_file" => {
            let path = PathBuf::from(text(a, "path")?);
            let name = a["name"].as_str().map(String::from).unwrap_or_else(|| path.to_string_lossy().into_owned());
            let msg = node.send_file(int(a, "contact")?, "file", Source::Path(&path), &name, mime_of(&name),
                a["text"].as_str().unwrap_or(""), 0)?;
            serde_json::to_value(msg)?
        }
        "send_voice" => {
            let data = bytes(a, "data")?;
            let dur = a["dur"].as_u64().unwrap_or(0);
            serde_json::to_value(node.send_file(int(a, "contact")?, "voice", Source::Bytes(&data), "voice.wav", "audio/wav", "", dur)?)?
        }
        "attachment_read" => b64(&node.attachment_read(int(a, "id")?)?),
        "attachment_export" => {
            node.attachment_export(int(a, "id")?, &PathBuf::from(text(a, "path")?))?;
            Value::Null
        }
        "call_send" => {
            node.call_send(int(a, "contact")?, text(a, "id")?, text(a, "kind")?, a["data"].as_str().unwrap_or(""))?;
            Value::Null
        }
        "call_log" => {
            node.call_log(int(a, "contact")?, a["out"].as_bool().unwrap_or(false), a["video"].as_bool().unwrap_or(false),
                a["answered"].as_bool().unwrap_or(false), a["dur"].as_u64().unwrap_or(0))?;
            Value::Null
        }
        "calls" => node.calls()?,
        "transfer_send" => {
            let t = crate::transfer::send(&node, text(a, "link")?, runtime().handle())?;
            if let Some(old) = TRANSFER.lock().unwrap().replace(t) {
                old.cancel();
            }
            Value::Null
        }
        "backup" => json!({ "phrase": node.backup_export(&PathBuf::from(text(a, "path")?))? }),
        "packs" => node.packs()?,
        "pack_create" => json!(node.pack_create(text(a, "name")?)?),
        "pack_rename" => {
            node.pack_rename(int(a, "id")?, text(a, "name")?)?;
            Value::Null
        }
        "pack_move" => {
            node.pack_move(int(a, "id")?, a["up"].as_bool().unwrap_or(true))?;
            Value::Null
        }
        "pack_delete" => {
            node.pack_delete(int(a, "id")?)?;
            Value::Null
        }
        "sticker_add" => json!(node.sticker_add(int(a, "pack")?, &bytes(a, "data")?)?),
        "sticker_delete" => {
            node.sticker_delete(int(a, "pack")?, int(a, "id")?)?;
            Value::Null
        }
        "sticker_read" => b64(&node.sticker_read(int(a, "id")?)?),
        "send_sticker" => serde_json::to_value(node.send_sticker(int(a, "contact")?, int(a, "id")?)?)?,
        "send_pack" => serde_json::to_value(node.send_pack(int(a, "contact")?, int(a, "pack")?)?)?,
        "pack_preview" => node.pack_preview(int(a, "att")?)?,
        "pack_save" => json!(node.pack_save(int(a, "att")?)?),
        "read" => {
            node.mark_read(int(a, "contact")?)?;
            Value::Null
        }
        "set_passcode" => {
            node.set_passcode(a["current"].as_str(), a["new"].as_str())?;
            Value::Null
        }
        "check_passcode" => json!(node.check_passcode(text(a, "passcode")?)),
        "setting" => node.setting(text(a, "key")?)?,
        "set_setting" => {
            node.set_setting(text(a, "key")?, &a["value"])?;
            Value::Null
        }
        "set_name" => {
            node.set_name(text(a, "name")?)?;
            Value::Null
        }
        "retry" => {
            node.retry_now();
            Value::Null
        }
        _ => bail!("unknown command '{cmd}'"),
    })
}

/// `{"cmd": "...", ...}` in, `{"ok": ...}` or `{"err": "..."}` out.
pub fn call_json(request: &str) -> String {
    let result = serde_json::from_str::<Value>(request)
        .map_err(|e| anyhow!("bad request: {e}"))
        .and_then(|v| call(v["cmd"].as_str().unwrap_or(""), &v));
    match result {
        Ok(v) => json!({ "ok": v }),
        Err(e) => json!({ "err": e.to_string() }),
    }
    .to_string()
}
