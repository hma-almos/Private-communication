# Security status

**This software has not had an independent security audit.** The SRS makes
that audit a condition of release (phase 5, "no open critical or high
findings"). It has to be done by people outside the project. Until then, do
not rely on Direct chat for anything sensitive.

What exists so far is an internal review, recorded below so an outside auditor
can start from it instead of from nothing.

## Reporting a problem

There is no public contact address yet. Before the source is published, the
owner needs to add one here (an address used only for security reports), say
how quickly reports are answered, and say whether reporters are credited.

## What an auditor should look at first

| Area | Where |
| --- | --- |
| Hybrid signatures and key agreement (Ed25519 + ML-DSA-65, X25519 + ML-KEM-768) | `core/src/crypto.rs` |
| Handshake, identity hiding, per-message key chain | `core/src/session.rs` |
| Handing an account to a new identity key | `core/src/succession.rs` |
| Device-to-device move and its check code | `core/src/transfer.rs` |
| Backup archive and recovery phrase | `core/src/archive.rs` |
| Media at rest, sticker checks | `core/src/blob.rs` |
| Sealed records, key wrapping, lookup hashes | `core/src/store.rs` |
| Listening, limits, sessions, files, groups, calls signalling | `core/src/node.rs` |
| Call set-up and address filtering, app lock | `app/lib/calls.dart`, `app/lib/main.dart` |

The design decisions and their known limits are in `README.md` under "How it
works" and "Where this differs from the SRS".

Two dependencies deserve their own attention: the post-quantum crates
`ml-kem` 0.3 and `ml-dsa` 0.1 are young releases, and this project has not
confirmed that either has been independently audited. `cargo audit` reports no
known vulnerability in any of the 166 locked crates (checked 14 December 2026).

## Internal review, December 2026

Three review passes were made by reviewers who had not written the code: one
on cryptography and storage, one on the network engine and the app, and one
that re-checked the fixes. They read the code; they did not run attacks. All
three were AI reviewers working for the author, so this is **not** the
independent audit.

### High (all fixed, fixes re-checked)

| Finding | Fix |
| --- | --- |
| The six-digit check code for moving an account could be forced to match by someone who had seen the transfer code and sat between the devices, giving them the whole account. | Each device now adds a random value, and the new device commits to its value before seeing the other. Neither side can steer the digits. Re-check: fixed. |
| The one-time invite token was sent to whoever answered the connection, before that party had proved who it was. Someone on the network path could take it and become the contact. | The token is never sent. It only keys the identity messages, so a party without it can neither read them nor use it. Re-check: core hole closed. |
| Any contact could add you to groups without asking. That planted up to 49 strangers per group as trusted peers (able to message, send files and call), and made your device connect to addresses the sender chose, for ever. | A new group is an invitation you must accept. Group-only members can do nothing but take part in that group. They are forgotten when the group is gone. Limits on groups, invitations and strangers. Re-check: partly fixed; see the Medium item below. |

### Medium

| Finding | Status |
| --- | --- |
| The new device accepted an account from anyone holding the transfer code, without a confirmation on that device. | Fixed: both devices must be confirmed; size is limited; the imported database is opened with untrusted-schema protection. |
| Stored records were not tied to their database rows, so someone able to edit the data file (without any key) could swap contacts, redirect queued messages or mislabel files. | Fixed for contacts, groups, files, message direction and queued group messages. Not covered: sticker rows, message order, and the status column. Whole-row rollback to an older version is still possible. SQLCipher would close the rest. |
| The admin of a group you already joined can add members without asking you again. Each becomes a connectable stranger. | Reduced: at most two addresses per such member, they are dialled once and then only about once a minute, they cannot supply address lists, and the chat shows "added N people". Still open as a design question: should additions need each member's consent? |
| Callers that had not yet proved themselves could tie up all incoming connection slots; limits trusted source addresses that could be faked. | Partly fixed: a caller must first prove it is at its address, and the limiter is bounded. Still open: an attacker with many real networks can fill the 64 waiting slots; no slots are reserved for known contacts. |
| A contact could make replies pile up in memory, and make the interface reload constantly. | Partly fixed: incoming frames are paced, a peer that stops reading is cut off, unknown groups cost nothing, and interface reloads are batched. The reply queue itself is still unbounded. |
| No limits on what a contact could make you store. | Partly fixed: files over 32 MB wait for a tap, at most 300 unfinished files per contact, at most 4 file streams served at once. Still open: no disk quota or free-space check; text messages are unlimited. |
| Addresses inside the other side's call description were not filtered. | Fixed for the description. Still open: addresses discovered during connectivity checks cannot be blocked at this level; that needs a change inside the media stack. |
| A small picture file could claim an enormous size and exhaust memory; a 64 MB sticker pack was unpacked automatically. | Fixed for pictures (refused above 40 megapixels, decoded at reduced size) and packs (16 MB limit). Still open: the pack preview loads every image at once. |
| Test switches (auto-answer calls, plain key file, loopback mode, another data folder) worked in release builds. | Fixed: they exist only in debug builds or builds made on purpose with a test flag. |
| App lock: the app stayed drawn underneath, notices could appear on the lock screen, unlimited passcode tries, passcode lost on move or restore without notice. | Mostly fixed: nothing underneath is drawn or exposed to screen readers, notices are cleared, wrong tries are slowed (5 free, then doubling waits up to an hour), and the app tells you to set a passcode again. Still open: while locked, the core keeps its keys in memory so messages can still arrive. |

### Low and informational

Fixed:

- Whether a given key is in your contact list could be probed by timing.
- Stored media cut short on disk went unnoticed.
- A confirm tap could be accepted before the check code was shown.
- The backup wrote a temporary database copy next to the backup file.
- A file sent by one contact could reveal whether you already had that file from another.
- File names could carry invisible direction marks or Windows device names.
- Android saving overwrote a file of the same name.
- A deleted contact's number could be reused.
- One bad download could restart the connection in a loop.
- A sticker pack's maker name was shown as if verified.
- A group member not in your contacts could carry any name without a marker.
- An invite could get stuck if the first connection dropped at the wrong moment.
- A crash at the wrong moment could leave an unreadable record.

Open, accepted for now:

- **Caller identity.** A device that answers your call and knows which contact
  you were calling can read your identity key and name (it cannot go further).
  Closing this needs a secret shared per contact, with a safe way to recover
  when one side loses it.
- **Timing.** How long a refused connection takes can hint at whether a given
  identity lives at an address.
- **Linkability.** The TLS certificate is the same for every caller until the
  app restarts, and the port never changes. An unaccepted invite carries the
  same public id on every attempt.
- **Readable metadata in the data file.** Which chat each message belongs to
  and its direction, message and file sizes, file states, group sizes, whether
  a passcode is set.
- **Sticker checks read only the file header.** The real decoding happens in
  the interface on bytes from a contact.
- **Memory hygiene.** Not every secret is wiped from memory after use. Setting
  a passcode does not change the storage key, so an old copy of the key file
  still opens the data with the device secret alone.
- **Device changes.** If the new key of a moved contact is already a separate
  contact of yours, the old key is not retired. More than eight moves while a
  contact is offline strands that contact.
- **Group removal takes effect per member** only once the admin's device has
  reached that member.
- **No migration.** Data written by builds before this review cannot be read
  by this one. There are no users yet, so none is provided.
- **32-bit devices** have not been considered.

### Fourth pass: re-check of the follow-up fixes

A fresh reviewer re-read the follow-up fixes. No critical or high finding.
Fixed from that pass:

- Two group members who exchanged codes could stay "group-only" to each other.
- Group-only members were redialled on events instead of by the clock; a
  group admin could use fast roster changes to make the device send many
  connection attempts. They are now dialled once when new and then at most
  once a minute, and at most 100 new ones are taken on per hour.
- One contact could use up the global limit on device changes. Each contact
  is now limited to three a day, checked before anything is changed.
- A crash or disk error could leave an empty record that blocked a contact,
  group, file or sticker pack.
- A stalled account transfer could wait for ever.
- A long burst of read receipts could be mistaken for a peer that is not
  reading.

Open from that pass, accepted for now:

- If the first, invite-keyed attempt is refused, the retry is keyed only to
  the listener's identity. So the "caller identity" weakness above also
  applies while an invite is being accepted.
- While waiting for an account transfer, callers are handled one at a time,
  so someone who can reach the port can delay the real old device.
- A contact you already have can present a fresh invite of yours without
  using it up; it stays valid until it expires.

These last fixes have been tested but not reviewed again.

## Before release

1. Independent audit of the areas above, and fixes until no critical or high
   finding is open.
2. Phase 0 on real networks: two devices on real carriers and home routers.
3. A run of the Android app on real phones. It has only ever been compiled.
4. A decision on the licence, a public source repository, and a security
   contact.
5. A release signing key for Android, kept off the build machine.
6. A second, independent rebuild that matches the published checksums
   (`tools/release.sh`; see "Reproducible builds" in `README.md`).
