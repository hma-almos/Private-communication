//! Local storage. Everything a person would recognise (names, text, keys,
//! addresses, times) is sealed with XChaCha20-Poly1305 before it reaches
//! SQLite. Lookup columns hold keyed hashes, never the real value.
//!
//! Key chain:  device secret (+ optional passcode through Argon2id)
//!             -> key-encryption key -> random master key -> record / index keys
//!
//! The SRS names SQLCipher. Swapping it in only touches `Store::connect`.

use crate::crypto::{self, hkdf32};
use anyhow::{anyhow, bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use zeroize::Zeroize;

pub mod status {
    // outgoing
    pub const WAITING: i32 = 0;
    pub const SENT: i32 = 1;
    pub const DELIVERED: i32 = 2;
    pub const READ: i32 = 3;
    // incoming
    pub const IN_UNREAD: i32 = 10;
    pub const IN_READ_PENDING: i32 = 11; // read here, sender not told yet
    pub const IN_READ: i32 = 12;
}

#[derive(Serialize, Deserialize)]
struct VaultFile {
    v: u32,
    salt: String,
    passcode: bool,
    wrapped: String,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Contact {
    #[serde(default)]
    pub id: i64,
    pub fp: String, // hex fingerprint
    pub name: String,
    #[serde(default)]
    pub pubkey: Option<String>, // hex, learnt at first connection
    #[serde(default)]
    pub addrs: Vec<String>, // "[addr]:port", most recent first
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub token: Option<String>, // invite token still to be presented
    #[serde(default)]
    pub created: u64,
    /// Known only as a fellow member of a group: can connect, but has no
    /// chat of its own until the person adds them directly.
    #[serde(default)]
    pub hidden: bool,
    /// When this contact last changed device (to limit how often they can).
    #[serde(default)]
    pub moved: Vec<u64>,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
pub struct Member {
    pub fp: String,
    pub name: String,
    #[serde(default)]
    pub addrs: Vec<String>,
}

/// A private group. Its chat uses the negative of `id` as chat number.
#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Group {
    #[serde(default)]
    pub id: i64,
    pub gid: String,
    pub name: String,
    pub admin: String, // fingerprint of the one member who manages it
    pub members: Vec<Member>,
    pub epoch: u64, // goes up with every change by the admin
    #[serde(default)]
    pub left: bool, // this device left or was removed
    /// An invitation the person has not accepted yet. Nothing is sent,
    /// received or connected for the group until they do.
    #[serde(default)]
    pub pending: bool,
}

/// Something owed to one contact that is not an ordinary chat message.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Owed {
    pub chat: i64, // group chat it belongs to, or 0
    pub ack: String,
    pub frame: String,
}

#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Message {
    pub id: i64,
    pub contact: i64,
    pub mid: String,
    pub out: bool,
    pub status: i32,
    pub ts: u64,
    pub text: String,
    /// "text", "file", "voice", "sticker" or "pack"
    pub kind: String,
    /// Length of a voice message in milliseconds.
    pub dur: u64,
    pub file: Option<AttView>,
    /// In a group: the name of the member who wrote it.
    #[serde(default)]
    pub from: String,
}

#[derive(Serialize, Deserialize)]
struct MessageBody {
    mid: String,
    ts: u64,
    text: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    att: Option<i64>,
    #[serde(default)]
    dur: u64,
    #[serde(default)]
    from: String,
}

/// A media file attached to a message. `key` and `blob` say where the
/// encrypted bytes are; they never leave the core.
#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Att {
    #[serde(default)]
    pub id: i64,
    pub contact: i64,
    pub out: bool,
    pub mid: String,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub hash: String,
    pub have: u64,
    pub done: bool,
    #[serde(default)]
    pub failed: bool,
    /// Large files wait for the person to ask for them.
    #[serde(default)]
    pub wanted: bool,
    pub key: String,
    pub blob: String,
}

/// What the interface may know about an attachment.
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct AttView {
    pub id: i64,
    pub name: String,
    pub mime: String,
    pub size: u64,
    pub have: u64,
    pub done: bool,
    pub failed: bool,
    pub wanted: bool,
}

impl Att {
    pub fn view(&self) -> AttView {
        AttView { id: self.id, name: self.name.clone(), mime: self.mime.clone(), size: self.size,
            have: self.have, done: self.done, failed: self.failed, wanted: self.wanted }
    }

    pub fn key_bytes(&self) -> Result<[u8; 32]> {
        hex::decode(&self.key)?.try_into().map_err(|_| anyhow!("bad file key"))
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct Pack {
    #[serde(default)]
    pub id: i64,
    pub pid: String,
    pub name: String,
    /// Made on this device (can be edited) or saved from someone else.
    pub own: bool,
    pub author: String, // hex identity key of the maker
    pub author_name: String,
    #[serde(default)]
    pub sig: String, // kept as received for packs from others
}

#[derive(Serialize, Deserialize)]
struct InviteBody {
    expires: u64,
    used: bool,
    #[serde(default)]
    token: String,
}

pub struct Store {
    dir: PathBuf,
    conn: Connection,
    master: [u8; 32],
    key: [u8; 32],
    idx: [u8; 32],
}

impl Drop for Store {
    fn drop(&mut self) {
        self.master.zeroize();
        self.key.zeroize();
        self.idx.zeroize();
    }
}

fn kek(device_secret: &[u8], passcode: Option<&str>, salt: &[u8]) -> Result<[u8; 32]> {
    let mut ikm = device_secret.to_vec();
    if let Some(p) = passcode {
        ikm.extend_from_slice(&crypto::argon2id(p, salt)?);
    }
    let k = hkdf32(salt, &ikm, b"dchat-kek-v1");
    ikm.zeroize();
    Ok(k)
}

fn vault_path(dir: &Path) -> PathBuf {
    dir.join("vault.json")
}

fn read_vault(dir: &Path) -> Result<VaultFile> {
    let s = std::fs::read_to_string(vault_path(dir)).context("no account in this folder")?;
    Ok(serde_json::from_str(&s)?)
}

impl Store {
    pub fn exists(dir: &Path) -> bool {
        vault_path(dir).exists()
    }

    pub fn has_passcode(dir: &Path) -> bool {
        read_vault(dir).map(|v| v.passcode).unwrap_or(false)
    }

    pub fn create(dir: &Path, device_secret: &[u8]) -> Result<Store> {
        if Self::exists(dir) {
            bail!("an account already exists here");
        }
        std::fs::create_dir_all(dir)?;
        let master: [u8; 32] = crypto::random();
        write_vault(dir, device_secret, None, &master)?;
        Self::connect(dir, master)
    }

    pub fn open(dir: &Path, device_secret: &[u8], passcode: Option<&str>) -> Result<Store> {
        let master = unwrap_master(dir, device_secret, passcode)?;
        Self::connect(dir, master)
    }

    /// True if the passcode (or its absence) unlocks the vault.
    pub fn check(dir: &Path, device_secret: &[u8], passcode: Option<&str>) -> bool {
        unwrap_master(dir, device_secret, passcode).map(|mut m| m.zeroize()).is_ok()
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn master_key(&self) -> [u8; 32] {
        self.master
    }

    /// Writes a consistent copy of the database while it stays in use.
    pub(crate) fn snapshot(&self, to: &Path) -> Result<()> {
        self.conn.execute("VACUUM INTO ?1", params![to.to_string_lossy()])?;
        Ok(())
    }

    /// Takes over an unpacked account: wraps its storage key for this device.
    pub(crate) fn adopt(dir: &Path, device_secret: &[u8], master: &[u8; 32]) -> Result<()> {
        write_vault(dir, device_secret, None, master)
    }

    /// Changes the key a contact is known by (after they moved device).
    pub fn contact_rekey(&self, c: &Contact) -> Result<()> {
        let fpx = self.blind("contact", c.fp.as_bytes());
        self.conn.execute("UPDATE contacts SET fpx=?2, data=?3 WHERE id=?1", params![c.id, fpx, self.seal(&fpx, c)])?;
        Ok(())
    }

    pub fn set_passcode(&self, device_secret: &[u8], passcode: Option<&str>) -> Result<()> {
        write_vault(&self.dir, device_secret, passcode, &self.master)
    }

    fn connect(dir: &Path, master: [u8; 32]) -> Result<Store> {
        let conn = Connection::open(dir.join("data.db"))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF;
             CREATE TABLE IF NOT EXISTS kv(k BLOB PRIMARY KEY, v BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS contacts(id INTEGER PRIMARY KEY AUTOINCREMENT, fpx BLOB UNIQUE NOT NULL, data BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS messages(id INTEGER PRIMARY KEY AUTOINCREMENT, contact INTEGER NOT NULL,
                 midx BLOB NOT NULL, out INTEGER NOT NULL, status INTEGER NOT NULL, data BLOB NOT NULL,
                 UNIQUE(contact, midx));
             CREATE INDEX IF NOT EXISTS messages_by_contact ON messages(contact, id);
             CREATE TABLE IF NOT EXISTS invites(tokx BLOB PRIMARY KEY, data BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS attachments(id INTEGER PRIMARY KEY AUTOINCREMENT, contact INTEGER NOT NULL,
                 out INTEGER NOT NULL, hx BLOB NOT NULL, state INTEGER NOT NULL, blobx BLOB NOT NULL, data BLOB NOT NULL);
             CREATE INDEX IF NOT EXISTS attachments_by_hash ON attachments(hx);
             CREATE TABLE IF NOT EXISTS packs(id INTEGER PRIMARY KEY AUTOINCREMENT, pos INTEGER NOT NULL, data BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS stickers(id INTEGER PRIMARY KEY AUTOINCREMENT, pack INTEGER NOT NULL,
                 pos INTEGER NOT NULL, data BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS groups(id INTEGER PRIMARY KEY AUTOINCREMENT, gx BLOB UNIQUE NOT NULL, data BLOB NOT NULL);
             CREATE TABLE IF NOT EXISTS outbox(id INTEGER PRIMARY KEY AUTOINCREMENT, contact INTEGER NOT NULL,
                 ax BLOB NOT NULL, data BLOB NOT NULL);",
        )?;
        std::fs::create_dir_all(dir.join("blobs"))?;
        // A record is inserted empty and filled in a second step; a crash
        // between the two leaves an empty row, which is cleared here.
        conn.execute_batch(
            "DELETE FROM contacts WHERE length(data)=0; DELETE FROM groups WHERE length(data)=0;
             DELETE FROM attachments WHERE length(data)=0; DELETE FROM packs WHERE length(data)=0;",
        )?;
        Ok(Store {
            dir: dir.to_path_buf(),
            conn,
            key: hkdf32(b"", &master, b"dchat-records-v1"),
            idx: hkdf32(b"", &master, b"dchat-index-v1"),
            master,
        })
    }

    /// Keyed hash used where SQLite needs something to look up by.
    fn blind(&self, kind: &str, value: &[u8]) -> Vec<u8> {
        hkdf32(&self.idx, value, kind.as_bytes()).to_vec()
    }

    fn seal<T: Serialize>(&self, aad: &[u8], v: &T) -> Vec<u8> {
        crypto::seal_random(&self.key, aad, &serde_json::to_vec(v).expect("serialisable"))
    }

    fn unseal<T: for<'a> Deserialize<'a>>(&self, aad: &[u8], data: &[u8]) -> Result<T> {
        Ok(serde_json::from_slice(&crypto::open_random(&self.key, aad, data)?)?)
    }

    // ------------------------------------------------------------- settings

    pub fn kv_set<T: Serialize>(&self, k: &str, v: &T) -> Result<()> {
        let kx = self.blind("kv", k.as_bytes());
        self.conn.execute(
            "INSERT INTO kv(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=?2",
            params![kx, self.seal(&kx, v)],
        )?;
        Ok(())
    }

    pub fn kv_get<T: for<'a> Deserialize<'a>>(&self, k: &str) -> Result<Option<T>> {
        let kx = self.blind("kv", k.as_bytes());
        let row: Option<Vec<u8>> =
            self.conn.query_row("SELECT v FROM kv WHERE k=?1", params![kx], |r| r.get(0)).optional()?;
        row.map(|d| self.unseal(&kx, &d)).transpose()
    }

    // ------------------------------------------------------------- contacts

    pub fn contact_put(&self, c: &mut Contact) -> Result<()> {
        let fpx = self.blind("contact", c.fp.as_bytes());
        if c.id == 0 {
            self.conn.execute("INSERT INTO contacts(fpx,data) VALUES(?1,?2)", params![fpx, Vec::<u8>::new()])?;
            c.id = self.conn.last_insert_rowid();
        }
        // The row number is sealed inside the record, so rows cannot be
        // swapped by someone editing the file.
        self.fill("contacts", c.id, "UPDATE contacts SET data=?2 WHERE id=?1", params![c.id, self.seal(&fpx, c)])
    }

    fn contact_row(&self, id: i64, fpx: Vec<u8>, data: Vec<u8>) -> Result<Contact> {
        let c: Contact = self.unseal(&fpx, &data)?;
        if c.id != id {
            bail!("the contact list has been tampered with");
        }
        Ok(c)
    }

    pub fn contact(&self, id: i64) -> Result<Option<Contact>> {
        let row: Option<(Vec<u8>, Vec<u8>)> = self
            .conn
            .query_row("SELECT fpx,data FROM contacts WHERE id=?1 AND length(data)>0", params![id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        row.map(|(f, d)| self.contact_row(id, f, d)).transpose()
    }

    pub fn contact_by_fp(&self, fp_hex: &str) -> Result<Option<Contact>> {
        let fpx = self.blind("contact", fp_hex.as_bytes());
        let row: Option<(i64, Vec<u8>)> = self
            .conn
            .query_row("SELECT id,data FROM contacts WHERE fpx=?1 AND length(data)>0", params![fpx], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        row.map(|(id, d)| self.contact_row(id, fpx.clone(), d)).transpose()
    }

    pub fn contacts(&self) -> Result<Vec<Contact>> {
        let mut st = self.conn.prepare("SELECT id,fpx,data FROM contacts WHERE length(data)>0 ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = vec![];
        for row in rows {
            let (id, f, d): (i64, Vec<u8>, Vec<u8>) = row?;
            out.push(self.contact_row(id, f, d)?);
        }
        Ok(out)
    }

    pub fn contact_delete(&self, id: i64) -> Result<()> {
        let blobs: Vec<String> = self.atts_where("contact=?1", params![id])?.into_iter().map(|a| a.blob).collect();
        self.conn.execute("DELETE FROM attachments WHERE contact=?1", params![id])?;
        for b in blobs {
            self.blob_remove_if_unused(&b)?;
        }
        self.conn.execute("DELETE FROM messages WHERE contact=?1", params![id])?;
        self.conn.execute("DELETE FROM outbox WHERE contact=?1", params![id])?;
        self.conn.execute("DELETE FROM contacts WHERE id=?1", params![id])?;
        Ok(())
    }

    // ------------------------------------------------------------- messages

    /// A message is tied to its chat and its direction.
    fn msg_aad(contact: i64, out: bool, midx: &[u8]) -> Vec<u8> {
        let mut aad = contact.to_be_bytes().to_vec();
        aad.push(out as u8);
        aad.extend_from_slice(midx);
        aad
    }

    /// Returns None if this message id is already stored for the contact.
    pub fn message_add(&self, contact: i64, mid: &str, out: bool, status: i32, ts: u64, text: &str) -> Result<Option<Message>> {
        self.message_add_full(contact, mid, out, status, ts, text, "text", None, 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn message_add_full(&self, contact: i64, mid: &str, out: bool, status: i32, ts: u64, text: &str,
        kind: &str, att: Option<i64>, dur: u64) -> Result<Option<Message>> {
        self.message_add_from(contact, mid, out, status, ts, text, kind, att, dur, "")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn message_add_from(&self, contact: i64, mid: &str, out: bool, status: i32, ts: u64, text: &str,
        kind: &str, att: Option<i64>, dur: u64, from: &str) -> Result<Option<Message>> {
        let midx = self.blind("mid", mid.as_bytes());
        let body = MessageBody { mid: mid.into(), ts, text: text.into(), kind: kind.into(), att, dur, from: from.into() };
        let n = self.conn.execute(
            "INSERT OR IGNORE INTO messages(contact,midx,out,status,data) VALUES(?1,?2,?3,?4,?5)",
            params![contact, midx, out, status, self.seal(&Self::msg_aad(contact, out, &midx), &body)],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let file = match att {
            Some(a) => self.att(a)?.map(|a| a.view()),
            None => None,
        };
        Ok(Some(Message { id: self.conn.last_insert_rowid(), contact, mid: mid.into(), out, status, ts,
            text: text.into(), kind: kind.into(), dur, file, from: from.into() }))
    }

    fn messages_where(&self, clause: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Message>> {
        let sql = format!("SELECT id,contact,midx,out,status,data FROM messages WHERE {clause}");
        let mut st = self.conn.prepare(&sql)?;
        let rows = st.query_map(p, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?;
        let mut out = vec![];
        for row in rows {
            let (id, contact, midx, o, status, data): (i64, i64, Vec<u8>, bool, i32, Vec<u8>) = row?;
            let b: MessageBody = self.unseal(&Self::msg_aad(contact, o, &midx), &data)?;
            let file = match b.att {
                Some(a) => self.att(a)?.filter(|a| a.contact == contact && a.mid == b.mid).map(|a| a.view()),
                None => None,
            };
            let kind = if b.kind.is_empty() { "text".to_string() } else { b.kind };
            out.push(Message { id, contact, mid: b.mid, out: o, status, ts: b.ts, text: b.text, kind, dur: b.dur, file, from: b.from });
        }
        Ok(out)
    }

    /// Newest `limit` messages, oldest first.
    pub fn messages(&self, contact: i64, limit: i64) -> Result<Vec<Message>> {
        let mut v = self.messages_where("contact=?1 ORDER BY id DESC LIMIT ?2", params![contact, limit])?;
        v.reverse();
        Ok(v)
    }

    pub fn message_by_mid(&self, contact: i64, mid: &str) -> Result<Option<Message>> {
        let midx = self.blind("mid", mid.as_bytes());
        Ok(self.messages_where("contact=?1 AND midx=?2", params![contact, midx])?.pop())
    }

    pub fn last_message(&self, contact: i64) -> Result<Option<Message>> {
        Ok(self.messages_where("contact=?1 ORDER BY id DESC LIMIT 1", params![contact])?.pop())
    }

    /// Messages for a contact in one of the given states, in sending order.
    pub fn messages_in(&self, contact: i64, out: bool, statuses: &[i32]) -> Result<Vec<Message>> {
        let list = statuses.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(",");
        self.messages_where(&format!("contact=?1 AND out=?2 AND status IN ({list}) ORDER BY id"), params![contact, out])
    }

    pub fn count(&self, contact: i64, out: bool, status: i32) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM messages WHERE contact=?1 AND out=?2 AND status=?3",
            params![contact, out, status],
            |r| r.get(0),
        )?)
    }

    /// Moves a message forward only; a late "Sent" never overwrites "Read".
    pub fn message_status(&self, contact: i64, mid: &str, out: bool, status: i32) -> Result<bool> {
        let midx = self.blind("mid", mid.as_bytes());
        let n = self.conn.execute(
            "UPDATE messages SET status=?4 WHERE contact=?1 AND midx=?2 AND out=?3 AND status<?4",
            params![contact, midx, out, status],
        )?;
        Ok(n > 0)
    }

    /// Sets a status outright (group messages can go back from the total view).
    pub fn message_set_status(&self, contact: i64, mid: &str, status: i32) -> Result<()> {
        let midx = self.blind("mid", mid.as_bytes());
        self.conn.execute("UPDATE messages SET status=?3 WHERE contact=?1 AND midx=?2 AND out=1", params![contact, midx, status])?;
        Ok(())
    }

    pub fn messages_delete(&self, contact: i64) -> Result<()> {
        self.conn.execute("DELETE FROM messages WHERE contact=?1", params![contact])?;
        Ok(())
    }

    // --------------------------------------------------------------- groups

    pub fn group_put(&self, g: &mut Group) -> Result<()> {
        let gx = self.blind("group", g.gid.as_bytes());
        if g.id == 0 {
            self.conn.execute("INSERT INTO groups(gx,data) VALUES(?1,?2)", params![gx, Vec::<u8>::new()])?;
            g.id = self.conn.last_insert_rowid();
        }
        self.fill("groups", g.id, "UPDATE groups SET data=?2 WHERE id=?1", params![g.id, self.seal(&gx, g)])
    }

    pub fn groups(&self) -> Result<Vec<Group>> {
        let mut st = self.conn.prepare("SELECT id,gx,data FROM groups WHERE length(data)>0 ORDER BY id")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = vec![];
        for row in rows {
            let (id, gx, data): (i64, Vec<u8>, Vec<u8>) = row?;
            let g: Group = self.unseal(&gx, &data)?;
            if g.id != id {
                bail!("the group list has been tampered with");
            }
            out.push(g);
        }
        Ok(out)
    }

    pub fn group(&self, id: i64) -> Result<Option<Group>> {
        Ok(self.groups()?.into_iter().find(|g| g.id == id))
    }

    pub fn group_by_gid(&self, gid: &str) -> Result<Option<Group>> {
        Ok(self.groups()?.into_iter().find(|g| g.gid == gid))
    }

    pub fn group_delete(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM groups WHERE id=?1", params![id])?;
        self.messages_delete(-id)
    }

    // --------------------------------------------------------------- outbox

    pub fn owed_add(&self, contact: i64, o: &Owed) -> Result<()> {
        let ax = self.blind("owed", o.ack.as_bytes());
        self.conn.execute(
            "INSERT INTO outbox(contact,ax,data) VALUES(?1,?2,?3)",
            params![contact, ax, self.seal(&Self::owed_aad(contact, &ax), o)],
        )?;
        Ok(())
    }

    /// What is owed is tied to the contact it is owed to.
    fn owed_aad(contact: i64, ax: &[u8]) -> Vec<u8> {
        [contact.to_be_bytes().as_slice(), ax].concat()
    }

    /// Everything still owed to a contact, oldest first.
    pub fn owed(&self, contact: i64) -> Result<Vec<Owed>> {
        let mut st = self.conn.prepare("SELECT ax,data FROM outbox WHERE contact=?1 ORDER BY id")?;
        let rows = st.query_map(params![contact], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = vec![];
        for row in rows {
            let (ax, data): (Vec<u8>, Vec<u8>) = row?;
            out.push(self.unseal(&Self::owed_aad(contact, &ax), &data)?);
        }
        Ok(out)
    }

    /// The contact confirmed receipt. Returns the group chat it belonged to
    /// (0 for none), or None if nothing was owed under that name.
    pub fn owed_done(&self, contact: i64, ack: &str) -> Result<Option<i64>> {
        let ax = self.blind("owed", ack.as_bytes());
        let row: Option<Vec<u8>> = self.conn
            .query_row("SELECT data FROM outbox WHERE contact=?1 AND ax=?2", params![contact, ax], |r| r.get(0)).optional()?;
        let Some(data) = row else { return Ok(None) };
        let o: Owed = self.unseal(&Self::owed_aad(contact, &ax), &data)?;
        self.conn.execute("DELETE FROM outbox WHERE contact=?1 AND ax=?2", params![contact, ax])?;
        Ok(Some(o.chat))
    }

    /// How many contacts have not confirmed this yet.
    pub fn owed_left(&self, ack: &str) -> Result<i64> {
        let ax = self.blind("owed", ack.as_bytes());
        Ok(self.conn.query_row("SELECT COUNT(*) FROM outbox WHERE ax=?1", params![ax], |r| r.get(0))?)
    }

    /// Stops owing anything from one group chat to one contact.
    pub fn owed_drop(&self, contact: i64, chat: i64) -> Result<()> {
        let mut st = self.conn.prepare("SELECT id,ax,data FROM outbox WHERE contact=?1")?;
        let rows: Vec<(i64, Vec<u8>, Vec<u8>)> =
            st.query_map(params![contact], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        for (id, ax, data) in rows {
            if self.unseal::<Owed>(&Self::owed_aad(contact, &ax), &data).is_ok_and(|o| o.chat == chat) {
                self.conn.execute("DELETE FROM outbox WHERE id=?1", params![id])?;
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------- attachments

    pub fn blob_path(&self, blob: &str) -> PathBuf {
        self.dir.join("blobs").join(blob)
    }

    pub fn att_put(&self, a: &mut Att) -> Result<()> {
        let hx = self.blind("att", a.hash.as_bytes());
        let blobx = self.blind("blob", a.blob.as_bytes());
        let state = if a.failed { 2 } else if a.done { 1 } else { 0 };
        if a.id == 0 {
            self.conn.execute(
                "INSERT INTO attachments(contact,out,hx,state,blobx,data) VALUES(?1,?2,?3,?4,?5,?6)",
                params![a.contact, a.out, hx, state, blobx, Vec::<u8>::new()],
            )?;
            a.id = self.conn.last_insert_rowid();
        }
        self.fill(
            "attachments",
            a.id,
            "UPDATE attachments SET state=?2, blobx=?3, data=?4 WHERE id=?1",
            params![a.id, state, blobx, self.seal(&hx, a)],
        )
    }

    fn atts_where(&self, clause: &str, p: &[&dyn rusqlite::ToSql]) -> Result<Vec<Att>> {
        let mut st = self.conn.prepare(&format!("SELECT id,hx,data FROM attachments WHERE length(data)>0 AND ({clause}) ORDER BY id"))?;
        let rows = st.query_map(p, |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = vec![];
        for row in rows {
            let (id, hx, data): (i64, Vec<u8>, Vec<u8>) = row?;
            let a: Att = self.unseal(&hx, &data)?;
            if a.id != id {
                bail!("the file list has been tampered with");
            }
            out.push(a);
        }
        Ok(out)
    }

    pub fn att(&self, id: i64) -> Result<Option<Att>> {
        Ok(self.atts_where("id=?1", params![id])?.pop())
    }

    /// Any complete copy of a file with this hash, to avoid storing it twice.
    pub fn att_complete(&self, hash: &str) -> Result<Option<Att>> {
        let hx = self.blind("att", hash.as_bytes());
        // Trust the sealed record, not the clear "state" column.
        Ok(self.atts_where("hx=?1 AND state=1", params![hx])?.into_iter().rfind(|a| a.done && !a.failed && a.hash == hash))
    }

    /// Fills a row that was just inserted empty. If that fails, the empty
    /// row is taken out again so it cannot block a later attempt.
    fn fill(&self, table: &str, id: i64, sql: &str, p: &[&dyn rusqlite::ToSql]) -> Result<()> {
        if let Err(e) = self.conn.execute(sql, p) {
            let _ = self.conn.execute(&format!("DELETE FROM {table} WHERE id=?1 AND length(data)=0"), params![id]);
            return Err(e.into());
        }
        Ok(())
    }

    /// A file this device sent to this contact; only those may be fetched.
    pub fn att_outgoing(&self, contact: i64, hash: &str) -> Result<Option<Att>> {
        let hx = self.blind("att", hash.as_bytes());
        // The sealed record, not the clear columns, says whose file it is.
        Ok(self
            .atts_where("contact=?1 AND out=1 AND hx=?2 AND state=1", params![contact, hx])?
            .into_iter()
            .rfind(|a| a.contact == contact && a.out && a.done && a.hash == hash))
    }

    /// Files from this contact that still have to be downloaded.
    pub fn atts_pending(&self, contact: i64) -> Result<Vec<Att>> {
        Ok(self
            .atts_where("contact=?1 AND out=0 AND state=0", params![contact])?
            .into_iter()
            .filter(|a| a.contact == contact && !a.out && !a.done)
            .collect())
    }

    /// The same, but only those the person (or the size rule) asked for.
    pub fn atts_wanted(&self, contact: i64) -> Result<Vec<Att>> {
        Ok(self.atts_pending(contact)?.into_iter().filter(|a| a.wanted).collect())
    }

    fn blob_remove_if_unused(&self, blob: &str) -> Result<()> {
        let blobx = self.blind("blob", blob.as_bytes());
        let n: i64 = self.conn.query_row("SELECT COUNT(*) FROM attachments WHERE blobx=?1", params![blobx], |r| r.get(0))?;
        if n == 0 {
            let _ = std::fs::remove_file(self.blob_path(blob));
        }
        Ok(())
    }

    // ------------------------------------------------------------- stickers

    pub fn pack_put(&self, p: &mut Pack) -> Result<()> {
        if p.id == 0 {
            let pos: i64 = self.conn.query_row("SELECT COALESCE(MAX(pos),0)+1 FROM packs", [], |r| r.get(0))?;
            self.conn.execute("INSERT INTO packs(pos,data) VALUES(?1,?2)", params![pos, Vec::<u8>::new()])?;
            p.id = self.conn.last_insert_rowid();
        }
        self.fill("packs", p.id, "UPDATE packs SET data=?2 WHERE id=?1", params![p.id, self.seal(b"pack", p)])
    }

    pub fn packs(&self) -> Result<Vec<Pack>> {
        let mut st = self.conn.prepare("SELECT id,data FROM packs WHERE length(data)>0 ORDER BY pos")?;
        let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = vec![];
        for row in rows {
            let (id, data): (i64, Vec<u8>) = row?;
            let mut p: Pack = self.unseal(b"pack", &data)?;
            p.id = id;
            out.push(p);
        }
        Ok(out)
    }

    pub fn pack(&self, id: i64) -> Result<Option<Pack>> {
        Ok(self.packs()?.into_iter().find(|p| p.id == id))
    }

    pub fn pack_delete(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM stickers WHERE pack=?1", params![id])?;
        self.conn.execute("DELETE FROM packs WHERE id=?1", params![id])?;
        Ok(())
    }

    /// Moves a pack one place up or down in the list.
    pub fn pack_move(&self, id: i64, up: bool) -> Result<()> {
        let mut st = self.conn.prepare("SELECT id,pos FROM packs ORDER BY pos")?;
        let list: Vec<(i64, i64)> = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        let Some(i) = list.iter().position(|x| x.0 == id) else { return Ok(()) };
        let j = if up { i.checked_sub(1) } else { (i + 1 < list.len()).then_some(i + 1) };
        if let Some(j) = j {
            self.conn.execute("UPDATE packs SET pos=?2 WHERE id=?1", params![list[i].0, list[j].1])?;
            self.conn.execute("UPDATE packs SET pos=?2 WHERE id=?1", params![list[j].0, list[i].1])?;
        }
        Ok(())
    }

    pub fn sticker_add(&self, pack: i64, image: &[u8]) -> Result<i64> {
        let pos: i64 = self.conn.query_row("SELECT COALESCE(MAX(pos),0)+1 FROM stickers WHERE pack=?1", params![pack], |r| r.get(0))?;
        let data = crypto::seal_random(&self.key, b"sticker", image);
        self.conn.execute("INSERT INTO stickers(pack,pos,data) VALUES(?1,?2,?3)", params![pack, pos, data])?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn sticker_ids(&self, pack: i64) -> Result<Vec<i64>> {
        let mut st = self.conn.prepare("SELECT id FROM stickers WHERE pack=?1 ORDER BY pos")?;
        let v = st.query_map(params![pack], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn sticker(&self, id: i64) -> Result<Vec<u8>> {
        let data: Vec<u8> = self.conn.query_row("SELECT data FROM stickers WHERE id=?1", params![id], |r| r.get(0))
            .optional()?.context("no such sticker")?;
        crypto::open_random(&self.key, b"sticker", &data)
    }

    /// Returns the pack the sticker was in.
    pub fn sticker_delete(&self, id: i64) -> Result<Option<i64>> {
        let pack: Option<i64> = self.conn.query_row("SELECT pack FROM stickers WHERE id=?1", params![id], |r| r.get(0)).optional()?;
        self.conn.execute("DELETE FROM stickers WHERE id=?1", params![id])?;
        Ok(pack)
    }

    // -------------------------------------------------------------- invites

    pub fn invite_add(&self, token: &[u8], expires: u64) -> Result<()> {
        let tokx = self.blind("invite", &crypto::invite_id(token));
        self.conn.execute(
            "INSERT INTO invites(tokx,data) VALUES(?1,?2)",
            params![tokx, self.seal(&tokx, &InviteBody { expires, used: false, token: hex::encode(token) })],
        )?;
        Ok(())
    }

    /// The token behind a public invite id, if it can still be used.
    pub fn invite_token(&self, id: &[u8; 16], now: u64) -> Option<Vec<u8>> {
        let tokx = self.blind("invite", id);
        let row: Option<Vec<u8>> = self
            .conn
            .query_row("SELECT data FROM invites WHERE tokx=?1", params![tokx], |r| r.get(0))
            .optional()
            .unwrap_or(None);
        match row.map(|d| self.unseal::<InviteBody>(&tokx, &d)) {
            Some(Ok(b)) if !b.used && b.expires > now => hex::decode(b.token).ok(),
            _ => None,
        }
    }

    /// Checks a token without spending it.
    pub fn invite_valid(&self, token: &[u8], now: u64) -> bool {
        self.invite_token(&crypto::invite_id(token), now).is_some_and(|t| t == token)
    }

    /// Spends a token. Returns false if it was unknown, used or expired.
    pub fn invite_use(&self, token: &[u8], now: u64) -> Result<bool> {
        if !self.invite_valid(token, now) {
            return Ok(false);
        }
        let tokx = self.blind("invite", &crypto::invite_id(token));
        self.conn.execute("DELETE FROM invites WHERE tokx=?1", params![tokx])?;
        Ok(true)
    }

    /// Destroys the key first, then the data, so nothing can be recovered.
    pub fn wipe(dir: &Path) -> Result<()> {
        let vault = vault_path(dir);
        if let Ok(len) = std::fs::metadata(&vault).map(|m| m.len()) {
            let _ = std::fs::write(&vault, vec![0u8; len as usize]);
        }
        let _ = std::fs::remove_file(&vault);
        for f in ["data.db", "data.db-wal", "data.db-shm"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        let _ = std::fs::remove_dir_all(dir.join("blobs"));
        if Self::exists(dir) || dir.join("data.db").exists() {
            bail!("could not remove all files");
        }
        Ok(())
    }
}

fn write_vault(dir: &Path, device_secret: &[u8], passcode: Option<&str>, master: &[u8; 32]) -> Result<()> {
    let salt: [u8; 16] = crypto::random();
    let mut k = kek(device_secret, passcode, &salt)?;
    let file = VaultFile {
        v: 1,
        salt: hex::encode(salt),
        passcode: passcode.is_some(),
        wrapped: hex::encode(crypto::seal_random(&k, b"dchat-vault-v1", master)),
    };
    k.zeroize();
    let tmp = dir.join("vault.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&file)?)?;
    std::fs::rename(&tmp, vault_path(dir))?;
    Ok(())
}

fn unwrap_master(dir: &Path, device_secret: &[u8], passcode: Option<&str>) -> Result<[u8; 32]> {
    let file = read_vault(dir)?;
    if file.passcode && passcode.is_none() {
        bail!("passcode needed");
    }
    let salt = hex::decode(&file.salt)?;
    let mut k = kek(device_secret, if file.passcode { passcode } else { None }, &salt)?;
    let m = crypto::open_random(&k, b"dchat-vault-v1", &hex::decode(&file.wrapped)?)
        .map_err(|_| anyhow!("wrong passcode"));
    k.zeroize();
    m?.try_into().map_err(|_| anyhow!("damaged key file"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dchat-test-{name}-{}", hex::encode(crypto::random::<6>())));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn passcode_and_reopen() {
        let d = tmp("vault");
        let s = Store::create(&d, b"device").unwrap();
        s.kv_set("name", &"Sara").unwrap();
        s.set_passcode(b"device", Some("1234")).unwrap();
        drop(s);
        assert!(Store::has_passcode(&d));
        assert!(Store::open(&d, b"device", Some("0000")).is_err());
        assert!(Store::open(&d, b"device", None).is_err());
        assert!(Store::open(&d, b"other device", Some("1234")).is_err());
        let s = Store::open(&d, b"device", Some("1234")).unwrap();
        assert_eq!(s.kv_get::<String>("name").unwrap().unwrap(), "Sara");
    }

    #[test]
    fn nothing_readable_on_disk() {
        let d = tmp("plain");
        let s = Store::create(&d, b"device").unwrap();
        let mut c = Contact { id: 0, fp: "ab".repeat(32), name: "Omar Visible".into(), pubkey: None,
            addrs: vec!["[2001:db8::1]:4000".into()], verified: false, token: None, created: 1, hidden: false, moved: vec![] };
        s.contact_put(&mut c).unwrap();
        s.message_add(c.id, "m1", true, status::WAITING, 5, "top secret words").unwrap();
        assert!(s.message_add(c.id, "m1", true, status::WAITING, 5, "again").unwrap().is_none());
        s.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        let raw = std::fs::read(d.join("data.db")).unwrap();
        for needle in ["Omar Visible", "top secret words", "2001:db8", &"ab".repeat(32)] {
            assert!(!raw.windows(needle.len()).any(|w| w == needle.as_bytes()), "{needle} is readable");
        }
        assert_eq!(s.messages(c.id, 10).unwrap()[0].text, "top secret words");
        assert!(s.message_status(c.id, "m1", true, status::READ).unwrap());
        assert!(!s.message_status(c.id, "m1", true, status::SENT).unwrap());
    }

    #[test]
    fn invites_are_single_use() {
        let d = tmp("invite");
        let s = Store::create(&d, b"device").unwrap();
        s.invite_add(b"tok1", 100).unwrap();
        s.invite_add(b"tok2", 100).unwrap();
        assert!(s.invite_use(b"tok1", 50).unwrap());
        assert!(!s.invite_use(b"tok1", 50).unwrap());
        assert!(!s.invite_use(b"tok2", 150).unwrap());
        assert!(!s.invite_use(b"nope", 50).unwrap());
    }
}
