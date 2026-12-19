# Direct chat

Private messaging with no server in the middle. Two devices connect straight to
each other over IPv6, everything is encrypted, and all data stays on the
devices. Built from "Direct chat SRS" version 0.1.

This repository covers phases 0 to 4 of the SRS delivery plan: network proof,
secure text, media (files, voice messages, stickers), voice and video calls,
and account transfer, backup and groups.

Phase 5 (release) is **not complete**. Its exit test is an independent
security audit with no open critical or high findings, and that has not
happened. What has been done towards it: an internal security review with its
fixes, a dependency check, and a reproducible build of the core. See
`SECURITY.md` for the findings, what was fixed and what is still open.

## Layout

| Folder | What it is |
| --- | --- |
| `core/` | Rust library `dc_core`: identity, handshake, sessions, networking, storage. Also the `dchat` command-line client. |
| `app/` | Flutter app (Windows and Android) that calls the core through three C functions. |
| `tools/` | Build and test scripts. |

## Build and run

Needs Rust, Flutter and, for Android, the Android NDK.

```sh
# Windows app
cd core && cargo build --release && cd ../app && flutter build windows --release
app/build/windows/x64/runner/Release/direct_chat.exe

# Android app (Gradle's cache is kept in .cache/ inside this folder)
bash tools/build-android.sh apk

# Tests
cd core && cargo test          # unit tests + two real nodes over IPv6 loopback
                               # (tests/media.rs is the phase 2 exit test: a
                               #  40 MB file cut off twice must resume and verify)
bash tools/e2e.sh              # the real Windows app chatting with a CLI peer
bash tools/e2e.sh integration_test/call_test.dart
                               # phase 3 exit test: the app calls a second copy
                               # of itself, voice then video (build the release
                               # app first)
bash tools/e2e.sh integration_test/move_test.dart
                               # phase 4: the app takes over an account from an
                               # "old device" after both show the same check code
                               # (core/tests/transfer.rs is the phase 4 exit test)
```

To try two copies on one computer you need a test build. A release build
ignores the test switches on purpose.

```sh
cd app && flutter build windows --release --dart-define=DCHAT_TEST=true
DCHAT_LOOPBACK=1 build/windows/x64/runner/Release/direct_chat.exe &
DCHAT_DIR=/d/second DCHAT_LOOPBACK=1 build/windows/x64/runner/Release/direct_chat.exe
```

Then use **Add contact**: copy the code from one window and paste it into the
other. Rebuild without the flag before giving the app to anyone.

`dist/windows-test/` holds such a test build with two launchers,
"Start copy A.bat" and "Start copy B.bat". Each copy keeps its data in its own
folder next to the launcher.

### Release build and checksums

```sh
bash tools/release.sh            # core + Windows app into dist/, with SHA256SUMS
bash tools/release.sh android    # also the APK (needs a signing key, see the script)
```

Dependencies are locked (`core/Cargo.lock`, `app/pubspec.lock`) and the build
uses `--locked`. Build with Rust 1.99.1 and Flutter 3.35.3 to get the same
output. The core library is reproducible: two separate builds on this machine
gave the identical `dc_core.dll`. The Flutter parts of the app (the Windows
runner, the APK) have **not** been checked for reproducibility, and nobody
else has rebuilt any of it yet.

### Phase 0: test your real networks

This is the first thing the SRS asks for, and it needs two devices on real
networks, which could not be done on the build machine (it has no public IPv6
address).

```sh
dchat ./data init Sara
dchat ./data probe      # does this network have IPv6?
dchat ./data run        # then: invite / add <code> / send 1 hello
```

Run it on two machines, add each other, and note which network pairs connect.

## How it works

- **Identity.** Ed25519 plus ML-DSA-65 key pair made on the device. Both
  signatures must verify. No phone number, email or server.
- **Adding a contact.** A one-time code (text or QR) holds the identity
  fingerprint, a single-use token, the current addresses and an expiry time of
  24 hours. A used or expired code is refused. The token itself is never sent
  over the network: it only helps key the first handshake, so a device that
  intercepts the connection cannot take it.
- **Connection.** QUIC (TLS 1.3) on one IPv6-only UDP socket. No IPv4, no relay,
  no STUN or TURN. Both sides keep dialing each other's known addresses from
  their listening socket, which is what opens home-router firewalls.
- **Handshake.** Inside the QUIC stream: X25519 plus ML-KEM-768 key agreement,
  then each side proves its identity with a signature that is bound to the TLS
  session. The listener answers nothing identifying until the caller has proved
  it is an approved contact or holds a valid code. The caller's own identity
  message can only be opened by a device that knows the invite token or which
  identity was being called. Unknown callers must first prove they are at the
  address they claim, and are then rate-limited per network.
- **Messages.** Each message has its own key from a one-way chain. Messages are
  saved before sending, queued while the contact is offline, re-sent on
  reconnect and de-duplicated by the receiver. Receipts are signed.
- **Files.** A message only describes its file (name, size, SHA-256). The
  receiving device then asks for the bytes on a separate QUIC stream, by hash
  and offset, so chat is never stuck behind a large file. Files up to 32 MB
  arrive by themselves; larger ones wait until you tap Download. Progress is saved
  about every megabyte; after a break the transfer continues from there, and
  the finished file must match the hash or it is thrown away. Only files this
  device sent to that same contact can be asked for.
- **Media at rest.** Each file has its own random key and is stored as sealed
  64 KB chunks. Pictures, stickers and voice messages are decrypted into
  memory to show or play them; nothing readable is written to disk unless you
  choose "save".
- **Voice messages.** Recorded straight into memory as 16 kHz mono sound and
  encrypted before they are stored or sent. Hold to record, slide left to
  cancel, slide up to lock, listen before sending, 1x / 1.5x / 2x playback.
- **Stickers.** PNG, GIF or WebP (animated ones play), at most 1 MB and
  1024 px. Packs can be named, reordered and shared in a chat. A shared pack
  carries its maker's signature over its name and every image; the receiver
  checks size, format and signature before showing a preview, and a damaged
  pack is refused. The sticker maker crops a photo, removes a plain
  background, adds a white outline and text, all on the device.
- **Calls.** One-to-one voice and video over WebRTC (DTLS-SRTP), device to
  device. No STUN or TURN server is configured, and only direct IPv6 addresses
  are offered or accepted as candidates; IPv4, relayed and server-discovered
  ones are dropped on both sides. The offer, answer and candidates travel
  inside the encrypted chat session, and the core signs the DTLS certificate
  fingerprints in every offer and answer with the identity keys (and checks
  them on arrival), so the media can only be with the verified contact. During
  a video call the outgoing bitrate is watched; on a weak link the camera is
  paused so the voice continues, and it returns when the link recovers. The
  Calls tab keeps a local history.
- **Moving to a new device.** The new device makes a fresh identity key. The
  old key signs a statement handing the account over to it. The new device
  shows that statement whenever it connects; a contact who knew the old key
  switches to the new one, marks the contact "not verified" again with a
  notice in the chat, and from then on refuses the old key. Several moves form
  a chain, so a contact who was offline can follow more than one step. This is
  what makes a replaced, lost or stolen device unable to act as the user.
- **Direct transfer.** The new device shows a code (QR or text) with its
  address and a one-time secret. The old device connects, both run a fresh
  X25519 + ML-KEM-768 agreement mixed with that secret, and both show the same
  six digits. The digits also depend on a random value from each device, with
  the new device committing to its value first, so nobody in between can
  steer them. Nothing is sent or accepted until the person confirms the digits
  on both devices. Then the whole account (storage key, database, media) goes over as
  one encrypted archive, and the old device erases itself.
- **Backup.** The same archive written to a file, sealed with a key from a
  recovery phrase of ten groups of five characters (250 bits, through
  Argon2id). The phrase is shown once and never stored. Restoring a backup
  also takes a new identity key, so it doubles as "report a stolen device":
  contacts who hear from the restored account refuse the old device.
- **Groups.** Up to 50 members. One member (the maker) manages the group and
  is the only one who can add, remove or rename; members accept changes only
  from that person, over their own authenticated session, and only with a
  higher change number. Each group message is sent separately to every member
  over the pairwise encrypted sessions, and is "Delivered" once all have it.
  Being added to a group is an invitation: nothing is shared and nobody new
  can reach your device until you join. Members who never added each other
  can then connect, but only for that group: they cannot message, send files
  or call you directly, they are marked "not in your contacts", and they are
  forgotten when the group is gone. A removed member is told and is sent
  nothing afterwards.
- **Storage.** Every record is sealed with XChaCha20-Poly1305. The key is
  wrapped by a secret in the system key store, plus an optional passcode through
  Argon2id.

## Where this differs from the SRS

Review these before going further. They are choices made to get a working
phase 1, not final decisions.

1. **Session ratchet instead of Signal's Triple Ratchet.** The SRS asks for the
   Double Ratchet with a post-quantum ratchet. Here each connection does a fresh
   hybrid key agreement and is replaced hourly, and every message has its own
   chain key. That gives forward secrecy and recovery after a key theft, and it
   is enough because messages only travel while both devices are connected.
   It is not the Signal protocol. If you later add a "holds messages while I am
   offline" device, switch to libsignal (check the AGPL licence) or an audited
   equivalent.
2. **SQLite with sealed records instead of SQLCipher.** SQLCipher needs OpenSSL
   built from source, which failed on this machine (it needs Strawberry Perl).
   Row counts, row order and message status numbers are visible in the file;
   names, text, keys, addresses and times are not. Only `Store::connect` in
   `core/src/store.rs` has to change to move to SQLCipher.
3. **The outer TLS layer is not post-quantum.** The inner handshake is, and it
   protects the message content. Addresses and timing are visible either way.
4. **App lock is a passcode.** Biometrics are not wired in.
5. **A key change is accepted when the old key signed it.** The contact drops
   back to "not verified" and the chat says so, which is the warning the SRS
   asks for; sending is not blocked until the person reviews it. A new key
   with no signature from the old one is treated as a stranger and refused.
   If two different devices both claim to continue the same old key (the owner
   and a thief with the same backup), each contact follows whichever reaches
   it first and refuses the other. The safety number comparison is what tells
   the two apart, so re-verify after any move.
6. **Voice messages are uncompressed WAV, not Opus.** About 2 MB a minute,
   limited to 5 minutes. This kept recordings in memory on every platform
   without a native audio encoder. Switch to Opus when calls bring one in.
7. **Background removal is simple.** It clears the colour found around the
   photo's edge, with a strength slider. It works on plain backgrounds, not on
   busy ones; a real cut-out needs an on-device segmentation model.
8. **Pictures have no thumbnails.** A picture shows after the whole file has
   arrived. Videos are sent and saved as files; there is no in-app player.
9. **Call media is not post-quantum.** DTLS-SRTP uses classical key agreement.
   The SRS notes this itself: calls need a post-quantum step in the media
   stack, which WebRTC does not offer yet. Messages and files are covered.
10. **Incoming calls ring only while the app is open.** There is no Android
    foreground service yet, so the "rings with the screen off" test is not met.
11. **Speed targets were measured only on one computer.** Answer to connected
    media took about 0.1 s between two copies of the app on this PC (target:
    under 2 s). One-way delay, real-network set-up time and battery use have
    not been measured; they need two devices on real networks.
12. **Groups use pairwise sending, not sender keys.** The SRS describes sender
    keys handed out over pairwise sessions. With no server there is no shared
    channel to broadcast on, so every copy already travels over a pairwise
    session; sending each copy that way gives the same result ("a removed
    member cannot read new messages") with less machinery. The cost is one
    upload per member. Group chats are text only so far, have no read
    receipts, and every member learns the other members' addresses.
13. **A backup holds the old identity key.** Anyone with the file and the
    phrase can restore the account, so keep them apart. Messages sent after
    the backup was made are not in it, and the backup includes media, so it
    can be large.
14. **Transfer and restore need free space** for one extra copy of the account
    on each device while they run.

## Requirement status

| SRS item | Status |
| --- | --- |
| FR-01 account without phone, email or server | Done |
| FR-02 app lock, auto-lock timer | Passcode done, with slowed retries; biometrics not done |
| FR-03 one-time invite code or QR | Done. The app shows the QR; scanning with the camera is not built, so paste the code |
| FR-04 safety numbers, verified mark, key-change warning | Done, with the warning as described in difference 5 |
| FR-05 direct IPv6, no servers | Done |
| FR-06 connection test in plain words | Done for "does this network have IPv6". Incoming reachability is only known after a contact connects |
| FR-07 reconnect and announce new address | Built, tested only on loopback |
| FR-08 approved contacts only, rate limits | Done |
| FR-09 local network discovery | Not done |
| FR-10 messaging | Text, emoji, photos, videos and files. No replies, edits, reactions or delete yet |
| FR-11 Waiting, Sent, Delivered, Read; offline queue | Done |
| FR-12 resume transfers, verify hash | Done. Tested with 40 MB cut off twice, not yet with 1 GB over a real network |
| FR-13 disappearing messages | Not done |
| FR-14 private groups up to 50, admin controls | Done, text only (difference 12) |
| FR-15 search | Not done |
| FR-16 static and animated stickers | Done |
| FR-17 create a sticker from a photo | Done, with simple background removal (difference 7) |
| FR-18 packs: name and reorder | Done; packs survive restart and account transfer |
| FR-19 share a pack, preview, save, author signature | Done |
| FR-20 check imported packs | Done |
| FR-21 voice messages | Done, as WAV (difference 6). Recording and playback have not been tried with a real microphone |
| FR-22 one-to-one voice calls | Done; tied to the contact's identity key |
| FR-23 video calls, camera switch, adapts to network | Done. Camera switch is on phones. The weak-link rule is built but was not exercised on a bad network |
| FR-24 ring while the app is running | Rings while the app is open; not with the Android screen off (difference 10) |
| FR-25 group calls (Could) | Not done |
| FR-26 move the account with a code and a check code | Done. The app shows the QR; scanning is not built, so paste the code |
| FR-27 transfer everything, deactivate the old device, notify contacts | Done; contacts who are offline learn of it when the new device next reaches them |
| FR-28 encrypted backup with a recovery phrase | Done |
| FR-29 report a stolen device | Done by restoring a backup (see difference 5 for the limits) |
| FR-30 encrypt in transit and at rest | Done for what exists (see difference 2) |
| FR-31 no analytics or trackers | Done |
| FR-32 hide previews, block screenshots | Android blocks screenshots; there are no notifications yet |
| FR-33 no keys in logs or backups | The core writes no logs; Android backup is switched off |
| FR-34 open source, reproducible builds, audit | Not done. Prepared: locked dependencies, a release script with checksums, a reproducible core, and an internal review (`SECURITY.md`). Missing: the outside audit, publication, a licence decision, reproducibility of the app itself |
| FR-35 panic wipe | Done (Settings, "Erase everything") |

On Android, a received file is saved into the app's own files folder, because
there is no "save as" dialog there yet.

Also not built: the Android background service. On Android the app receives
messages only while it is open.

**This code has not had a security review.** The SRS requires an independent
audit before release; do not rely on it for anything sensitive until then.
