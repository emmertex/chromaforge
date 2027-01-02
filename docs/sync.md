# Device sync

Peer-to-peer LAN sync of catalogs or selected collections without a central server. User guide: `docs/manual-site/src/content/docs/sync/devices.mdx`.

## Components

| Component | Path |
|---|---|
| mDNS discovery, 6-digit pairing, commit-then-reveal auth + encryption (X25519, Ed25519, ChaCha20-Poly1305) | `crates/peer` (`lcc-peer`) |
| Replicated state model, group/collections/grants/takes, per-photo records, HLC, pills, wire messages (pure data) | `crates/sync` (`lcc-sync`) |
| Catalog replica, change tracking, remote apply, exchange threads, file transfers | `crates/engine/src/device_sync/` |
| `sync.*` commands (UI, CLI, MCP) | `crates/engine/src/cmd/device_sync.rs` |
| Settings ▸ Sync UI, new-collection prompt, top-bar waiting count | `crates/ui-egui/src/panels/peer_sync.rs` |
| Camera roll review, Modern library collection picker | `crates/ui-egui/src/import_screen.rs`, `crates/ui-egui/src/modern_sources.rs` |
| Grid cell and collection row pills | `crates/ui-egui/src/panels/sync_pill.rs` |

## Data model

- **Group modes**:
  - **Catalogue**: one keeper retains its catalog; joining devices start empty; all collections listed everywhere.
  - **Collections**: each device keeps its own catalog and lists only permitted collections.
- **Collection ownership & grants**: each collection has one owner (device or Immich server). Unfiled photos per device form `unfiled:<device>`.
  - Grants: `none` (unshared), `preview` (previews + edits, no adds), `serve` (originals + edits, no adds), `sync` (bidirectional adds + originals).
  - Takes (clamped by grant): `none`, `thumbnails` (small previews, edits return; `preview` grant allows it, Immich albums don't offer it), `previews` (edits return), `fullQuality` (originals + edits return), `fullSync` (bidirectional adds).
  - `sync.take {from: <device>, take}` stores a level for everything from a device (`Replica::everything`). A collection of that device follows it exactly while a level is stored and the collection isn't in `Replica::by_hand`: it takes the level, as far as allowed, when it is told of, allowed, or allowed more or less. `sync.take {collection, take}` puts a collection in that set, also at the level in force; `{collection, same: true}` takes it out. The first time a level is stored, the collections that differ from the one shown until then go into the set, so nothing lowers them. Both are this device's alone (never sent), and are dropped with the collection or the other device, and all when this device leaves, is removed or joins a group. With no level stored (older replicas), `sync.status` gives the one most collections have in `everything`, the device is not in `everythingChosen`, and new collections aren't taken by themselves. `byHand` on a collection says it is in the set. Immich albums are no part of this (`same` is refused for one).
- **Undecided collections**: collections created in Catalogue mode stay *undecided* until answered via `sync.allow` or `sync.skip`.
- **Per-photo merge**: develop settings, rating, flag, label, and metadata merge field-by-field via hybrid logical clock (HLC, latest wins). What a photo had before it was first shared counts as older than any edit: see *A photo both devices had*.

## A photo both devices had

What was on a photo before it was first shared counts as old, on every device. A field's **first word** is its value
when the photo first enters a device's replica: stamped `t = 2` on its own, `t = 1` at a **first meeting** (a photo held
here without an entry that another device brings, into whosever collection), and stamp zero when it is the default.
Every edit beats a first word. A first word's `c` says whether another device has heard it (`Replica::confirmed`); it
plays no part in which of two values is the later one.

- Two first words: the later `t` wins, then the higher device id. So where both set something at a first meeting, the
  device that brings the photo wins; where both had entered it on their own before hearing of each other, the device
  ids decide, the same on both.
- `meta` (title, caption, keywords, location, creator, copyright) is one field, joined part by part when one side of it
  is a first word nobody has heard: empty parts are filled, lists (keywords, supplemental categories, subject codes) are
  put together. The location is one part, taken whole, and between two devices a location removed stays removed. A value
  that is more than what came is stamped as an edit and sent back.
- A photo of a device's own that isn't deleted has the first word "not deleted", so a deletion made before the other
  device heard of its copy takes nothing from it: the photo is listed again where it was deleted. Deleted again, it goes
  from both. A deletion that is itself a first word never deletes a live copy of a device's own, heard or not, however
  its entry is stamped. A copy sync brought (under `<library>/Synced/`) has no such word, so deletions reach it.
- An edit that replaces a first word of this device's own is kept as a version when nobody had heard it, or when what
  replaces it is a first word too.
- `rating`, `flag` and `label` are never joined: the later stamp wins.

After that the latest change wins, as everywhere. What this doesn't cover:

- An edit of `meta` made before a device has heard the other's, where the other's is no longer a first word nobody has
  heard, replaces that `meta` whole, as any two edits made apart do: a caption the other had before sharing can go.
- A device that joins its own `meta` with a first word stamps the result as an edit, which replaces an edit the sender
  made in between.
- A confirmation lost on the way can bring a removed keyword, caption or deletion back once.
- With three devices, a first word that one of them has heard isn't joined at another that has an edit of its own. Where
  two of them each join their own `meta` with the sharer's before hearing of each other, the later join wins and the
  other's parts go.
- A first word is marked heard once the other side has taken the batch, even where it couldn't write the value.
- A value one device passes on for another, on any release, is no longer a first word at the next: only the device that
  made it says so.
- With three devices, a location, caption or keyword removed by an edit comes back when a third brings the photo with its
  own first word and meets it at a device that has no note of the removal.
- A location removed before sharing counts as a value that was set: where the remover's word wins, the other's position
  goes.
- A replica lost and started again enters its photos anew: what it holds counts as first words again.
- A deletion made before sharing on a device that already had the photo in its replica is an edit with its own time: it
  reaches a copy that an earlier release entered, and a newer one whose "not deleted" a third device has already heard.
- A device on an earlier release stamps what it holds as new when it enters a photo, and doesn't join.

## A photo removed and imported again

A photo that comes back by import is newly met, so its blank rating, flag and edits don't replace another device's.

- When the catalogue's scan finds a photo gone (`catalog::forget_removed`), its replica entry is forgotten. Its
  membership records stay.
- A photo with a membership record and no entry was here before: it is entered as at a first meeting (*A photo both
  devices had*). Where the other device holds something, that comes back to the photo; what only the imported file has
  reaches the other; later edits win as usual.
- An undo of the removal brings back the same photo id: the forgotten entry, kept in memory, is put back as it was. A
  removal never seen by a session (the app was closed first) is found by its key having no photo.
- The other device sends its record again when the photo goes back into a collection it had left, or when it receives
  first-meeting values and holds later ones that differ (`Replica::answer_first_meeting`). A device on an earlier build
  keeps its values but doesn't send them until it changes the photo.
- A deletion follows the first-meeting rule too: a copy deleted on the other device while the photo was gone here is
  listed again.

## A photo removed on the sharer

A device that only has a photo's thumbnail or preview takes it out of its catalogue, with those files, once the photo
was removed where it came from (`device_sync/cleanup.rs`). Removing it from the catalogue and taking it out of the last
shared collection look the same here: a membership record switched off. All of these must hold, else the photo stays:

- Every membership record of it is off and the latest was made by another device, one of them in a collection still
  shared with and taken by this device (not deleted, its grant not withdrawn, its owner still in the group). Records
  of this device's own "not in a collection" group don't count as made elsewhere.
- It is listed under `<library>/Synced/` with no file there, its original was never held here (`have` below `full`: such
  a file is lost or on a drive that is away), and it is not an Immich photo.
- It is in no album, Quick Collection or stack, has no virtual copy, named version or companion file, wasn't put into
  Recently Deleted here, isn't being edited or transferred, and no undo or redo step names it.
- Nothing set here is waiting: not to be looked at by the scan, and not to be confirmed by the device that removed it
  or a collection's owner.

The look runs after the catalogue scan of `sync.tick`, so it also takes what an older build left behind, with the
sharer away. It takes up to 5,000 photos a tick. The replica's line is written first, then the catalogue, as for a
received batch; it is no undo step.

The replica's entry is kept, as that of a photo told of but not listed (`Replica::shelve`), with every value and stamp.
When the photo goes into a collection again (an undo, a re-add, an import and share) it is listed from those, its
thumbnail is fetched again, and the values are sent to the device that put it back. "Not in a collection" leaves such a
photo out, so it isn't offered back as this device's own. Not kept: what doesn't sync (history, automatic versions).

## Photo identity

`device_sync::record::key_of` assigns keys:
- `sha1:<hex>`: SHA-1 of original bytes (computed on import, back-filled in background, or read from Immich asset checksum for link-only photos). Unifies local files and Immich links.
- Fallback (before SHA-1 is known or on older replicas): catalog content hash of original.
- The key stays when the app writes metadata into a JPEG original (`Photo.sha1` is the photo's name, not its file's checksum). The file is then sent with a checksum of its own (*Exchange protocol*, 6).
- Unkeyed (not synced): virtual copies, duplicate-byte imports, link-only photos without checksum.

Rekeying (`Replica::rekey`):
- Once SHA-1 is computed (or on opening a content-hash replica), records, collection memberships, and per-peer queues move to `sha1:<hex>` and field-merge any existing record under that key.
- Catalogs store a content-hash lookup table for SHA-1-keyed photos. Incoming SHA-1 records include their content hash; a receiver holding only the content hash merges locally without trusting the claim, hashes its own file, and rekeys to its computed SHA-1. A receiver that lists the photo but doesn't hold its original has nothing to hash and takes the SHA-1 as told. Link-only photos omit content hash, SHA-1, and size.
- The content hash changes when metadata is written into the file. The replica therefore keeps the key a photo had before it was rekeyed (`PhotoEntry.was`), sends it with the record when the content hash no longer says so (`was` in the photo's facts, ignored by older builds), and goes on understanding it from other devices. A device that takes the photo over keeps that name too, or else the content hash it was told, and passes it on (`catalog::keep_was`): a third device may hear of the photo from there first.
- Incoming photos with a SHA-1 key are immediately checked against connected Immich servers by checksum (linked instead of re-uploaded). Link-only photos fetch originals from Immich, not peers.

## Immich collections

- **Settings**: `immich.collections {account, on}` exposes each album as `immich:<user id>:<album id>` inside set `immich:<user id>` ("Immich"), owner `immich:<user id>`, fixed grant `sync`.
- **Takes**: `none`, `previews` (Immich link-only), or `fullQuality` (`Replica::set_take` rejects `fullSync`). Albums appear under on-demand album folder `"Immich"` (one per account).
- **Sync behavior**: worker polls server albums ~every 60 s (`sync.immichRefresh` for immediate); imports use standard Immich `link`/`copy` + `immich.fetchOriginal`. Members are never sent to peers (`Replica::tells`) or fetched from peers (`may_fetch`, `depth_from_peers`); collection items and photo records still sync.
- **Mutations**: adding a photo checks Immich by checksum, links or uploads once, then adds to album. Removing from collection removes from album. Server-deleted albums are removed from device lists (photos remain).
- **Sharing accounts**: private by default (`Replica::private_immich`, local state). `immich.share {account, on}` sends URL, user id, name, pinned cert, and API key via `Batch::accounts` (encrypted/authenticated peer channel only, once per session per peer) into `lcc-credentials` and settings; never written to replica, journal, logs, or command results. Existing accounts for the same Immich user are kept. Disabling share does not revoke keys already sent (revoke in Immich).
- **Account identity**: catalog links use `<url>#<user id>`; sync identifies accounts by Immich user UUID alone so LAN/public URLs share collections.

## Camera roll

- **Settings**: `sync.cameraRoll {on, folder?}` creates `Camera Roll - {Device Name}` (`id: roll:<device>`, `kind: cameraRoll`, grant `none`, tracks device name).
- **Watcher**: worker checks folder stamp ~every 30 s (`sync.cameraRollScan` for immediate) and imports in place. Android watches MediaStore `DCIM/Camera` via `crates/android-host` and `sync.cameraRollSeen`.
- **Deduplication**: SHA-1 keys match Immich app uploads. Importing a file onto an existing Immich link-only photo attaches the local file.

## Pills

Format: two letters + optional arrow (`RF ↓`), monochrome. Cached per replica generation (`Session::sync_pill`, `Session::sync_collection_pill`):
- Origin: **L**ocal, **R**emote, **I**mmich, **E**qual (all devices).
- Local depth: **F**ull, **P**review, **T**humbnail, **N**one.
- Sync direction: `↑` (local ahead), `↓` (remote ahead), none (in step); arrow pulses during transfer.

## Exchange protocol

1. Starts on demand (`sync.find`, or at launch if paired). App uses `Reach::Lan` (`with_default_peers`); all other sessions bind `127.0.0.1` (`Reach::Loopback`).
2. Per-peer thread: handshake hello (app version, clock, group, invitation) → record batch exchange until quiescent → missing file transfers (thumbnails, smart previews or originals) in 1 MiB frames into resumable `.part` files.
3. Threads never access the catalog directly; `sync.tick` (called 1/s by app while sync runs) services requests on the single catalog writer.
   - What a round costs follows what came. The library is walked (`catalog::reconcile`) after records, members,
     collections or the catalogue changed, not after files arrived or an empty batch was confirmed. The catalogue's scan
     looks at the photos that changed (`Catalog::photos_touched_since`) and compares the albums itself, so albums
     changing with each batch of photo details doesn't make it look at every photo.
4. Trigger cadence: ~2 s after local change, 20 s idle (the device with the lower id; the other too once it has had no exchange started for 40 s), or immediate via **Sync Now**. A gap of over 10 s between ticks (the app was in the background, the machine asleep) makes every saved address and every device due at once.
   - What `sync.status` says of each device (`links.<id>`): `running`, `last`, `error`, `interrupted`, `unheard` (tries in a row without an answer), and `sent`,
     `received`, `files`, which go up while an exchange runs and are kept until a later one moves something.
   - Once both have said hello in the same group, a session that doesn't answer in time (30 s) or a connection that
     drops (`lcc_peer::Error::Io`) is an interruption (`interrupted`, no `error`): the next exchange carries on. Three in
     a row in which nothing moved become the `error`. Anything else is an `error`.
   - One exchange at a time is in charge of a device (`Hub::running`: its number), the newest started or answered. Only
     that one writes the device's status and counts and frees it, under that lock, so one whose connection dropped can
     end at any time without a say in how the next one goes. One started here that is past the hellos takes charge when
     no other goes on.
   - A timeout or a lost or unanswered connection before both hellos is no `error` for a device that was interrupted or
     has synced since the app started (a note of files that didn't come is no error in the way of this): it is
     `interrupted`, and after ten such tries in a row no longer (it is away; `last` says when it synced). If it still
     shows as online then and the last try got no connection at all, `sync.status` gives why as its `error`: it is there
     and can't be reached. (Connected and nothing said is an app in the background.) They don't count towards the three, nor start their count again. With nothing before it, it is an `error`. This app being
     too busy to say its own hello is nothing at all.
   - `last` is set only by an exchange with something to exchange (both in the same group); a hello that finds otherwise
     clears it. Changing or leaving the catalogue's sync clears `links`.
   - The next exchange clears `interrupted` and the old `error` once it is past the hellos, not when it starts; `error`
     then names the files that failed to come, if any.
   - `catalogue.details` (and `details` on each collection) is `{have, want}`: of the photos this device takes from
     other devices' collections, how many it has the record of. Memberships are sent before records.
   - A device that answers `NotHere` with `later: false` lacks the file. That is kept in memory (`Lib::lacking`, by
     device, photo and depth) until the file comes ("later" doesn't end it); the file is still asked for again every
     10 minutes. A photo every one of whose owners lacks it at the depth wanted now is counted as `gone` in that level
     of `catalogue.progress` (and of each collection's), and in `catalogue.lacks.<device>.<depth>`. After a start the
     first exchanges learn it again.
5. Peer input is hostile: a message is an error, never a panic, when cut short, naming a depth other than `none`/`thumb`/`preview`/`full`, asking for more than `MAX_GETS` (64) files, or declaring a file larger than `proto::max_blob(depth)` (`MAX_THUMB` 32 MiB for a thumbnail, else `MAX_BLOB`); checked before any byte is read, and by the sender before sending.
6. Checking what arrives: a preview by its header; an original against its key, or against `Blob.sha1` when the sender states one.
   - The sender hashes a JPEG original before it sends it (`wire::look`). A file that is no longer the one its key names, but is the one the catalog describes (its content hash), had metadata written into it: it goes with the SHA-1 it has now. One that neither describes was changed by another program and not reloaded since, or is damaged: it is answered "not here". Other formats are sent unread, for the receiver to check.
   - `Get.restated` says that the asker understands `Blob.sha1` and `Wait`. All are additions to protocol 3: an older build of the same release doesn't send the first, and is told "not here" for a rewritten original (it asks again after 10 minutes) instead of being sent a file it would call damaged.
   - While a file is hashed the asker is told to wait (`Wait`, every 2 s), as it gives up on an answer after 10 or 30 s. An older build can't be told: a file that takes longer than 5 s to hash is "not here" for it.
   - A rewritten original is only sent under a `sha1:` key. A content-hash key goes with the bytes: with others the photo would become another one on the device that asked.
   - The receiver keeps the key and records the content hash, size and dimensions of the file that came (`catalog::original_arrived`), so it can pass the file on.
   - A file that fails its check is thrown away, logged and named as the device's error until it comes whole (for 11 minutes at most, unless it fails again: `Hub::failed_from`); the files after it still come. It is not asked for again for 10 minutes, or at once from its start when it was carried on from a `.part` file.
7. One file doesn't hold up the rest:
   - The `.part` file is tried before the file is asked for, and opened when the file's turn to be received comes, so no more than one is open per exchange however many are asked for ahead. One that can't be written here, or can't take its place once it came, is named and left for 10 minutes; the rest go on. Only a full drive ends the exchange.
   - One exchange at a time receives a photo's file. Another doesn't ask for it meanwhile; what it had asked for already, or what comes after the first put it in place, is read and dropped.
   - The protocol has no message for a file that stops being readable halfway, so that ends the exchange, as a lost connection does. The next one carries on from the `.part` file. The sender reads the first MiB from there before it announces the file, and answers "not here" if it can't.
   - When an exchange ends in a file without a byte more of it than before, the asker leaves that file for 10 minutes too, and the next exchange starts with the others (an older sender announces a file it can't read). If it was the connection that dropped, the file is named as the device's error only when that happens to it a second time in a row (`Hub::broke_again`).
   - On Windows a photo's file in `Synced` gets a name Windows allows (`what?.jpg` becomes `what-.jpg`).
8. Pace of the file transfers (all on the asking side; a sender only has to answer its messages in turn):
   - A turn is planned as up to 512 thumbnails, or 24 previews or originals (`catalog::wants`). After 3 s nothing more
     is asked for: what is on its way comes, then records are exchanged again.
   - Thumbnails are asked for ahead: the next `Gets` is sent while the last one's files are still coming, with at most
     128 files on their way. Previews and originals are asked for only once nothing else is.
   - After 64 files in a row answered "later" (still being made) no more is asked for in that turn.

## Thumbnails and previews

- How much of a photo a device holds is a `Depth` (`lcc_sync::pill`): `none` < `thumb` < `preview` < `full`.
  `Depth::LEVELS` lists the levels; the per-collection progress on the Sync screen ("Thumbnails 900 / 5,000 ·
  Previews …", `device_sync::progress`) counts each.
- A **thumbnail** is a small smart preview: the same `.lcsp` format (`smart::encode_as` with `smart::THUMB`:
  512 px long edge, 4:2:0 chroma, JPEG quality 80, mattes shrunk to a quarter of that), so it opens and edits like a
  smart preview, at its size. (Thumbnails made before the 512 px size were 1024 px, 4:4:4: they stay where they are. A
  proxy is current by its encoding version, not its size, so the builder does not remake them and a device that
  has one does not ask for another; they are replaced only when a thumbnail is deleted and made again.) It is kept in `<catalogue>/Thumbnails/<xx>/`, named like the smart preview, so a photo
  can hold both; a smart preview wins when there is one. A photo with only a thumbnail renders from it by the
  smart-preview path (`MediaCache::source_ref_plain`, and the render worker's fallback `smart::thumb_beside`);
  `Session::sync_thumbnail_only` tells such a photo apart.
- A device asks for the depth it takes; the device with the original serves the file it has
  (`catalog::locate`). The device holding the originals **builds ahead** (`device_sync::build`): from
  `sync.tick`, at most every 10 s and only after the replica or the catalogue changed, it queues each photo
  whose thumbnail or smart preview another device of the group takes (a device that takes the originals gets
  neither) and that it hasn't found built this session. Half the cores (at most 4, 2 on Android) build them,
  one photo per worker, each a one-thread pool at background priority (`lcc_sysmem::background_thread_priority`:
  nice 10 on Linux and Android, the lowest priority short of idle on Windows), decoding a photo once for both
  proxies. A file that is complete and of the current encoding (`smart::is_current`) is left as it is. A proxy
  asked for before it is built goes to the front of the queue and is answered "later"; one whose original
  can't be read is answered "not here" and tried again after 10 minutes.

## Opening a thumbnail-only photo

- The loupe and Develop call `Session::sync_view(id, zoomed, after, now)` for the photo on screen every frame (map
  lookups, the frame clock). Once the photo has been on screen for `after` without a break (Settings ▸ Sync ▸
  *Download full preview after*, 0–5 s, 2 s by default), or at once when it is zoomed in beyond fit, it calls
  `sync_open`; until then it says how long is left and the app draws a frame then. A photo swiped past sooner is
  never asked for, and coming back to it starts the wait again.
- `Session::sync_open(id)` asks for the photo's smart preview when this device holds only its thumbnail (`sync_thumbnail_only`). The photo goes first in
  `Lib::opened` (memory only, the latest 16, most recent first). `Lib::depth_wanted` / `Lib::depth_from_peers` raise
  an opened photo to `Depth::Preview`; the collection's take, the replica and the Sync screen's counts are not
  touched (`progress` counts by what the collections take), so the preview is an extra, not a change of level.
- `catalog::wants` puts the opened photos first (latest first), ahead of the bulk thumbnails, in the next batch of
  an exchange. `fetch` asks for files a few at a time (up to 64 thumbnails, 3 previews or 1 original per `Gets`, see
  *Exchange protocol*, 8), and `sync_open` sets `Hub::replan`: before it asks for more the fetch asks the session for
  the list again (`Job::Wants`, which clears the flag), so the photo on screen waits behind at most the files already
  asked for (128 thumbnails, three previews or one original); once the turn's 3 s have passed it can also wait for the other side's turn. The other
  side sends everything a `Gets` names, so a request can't be cut short; the protocol is unchanged. `sync_open` calls `sync_now`, and `tick`
  starts an exchange with each reachable device that has not said it lacks an opened photo
  (`Lib::open_pending`; again every 5 s while one stays unanswered, `OPEN_RETRY`). A device that says "not
  here" (`Job::Missing`) is not asked again for 10 minutes or until the photo is opened again.
- The keeper sends it: `Collection::may_fetch` lets a device that takes Thumbnails be sent the preview (the owner's
  grant already allows previews); never the original. A preview not built yet is built at once (`build::urgent`).
- When it arrives (`Job::Got`) the photo is `Depth::Preview`, leaves
  `opened`, and the caches learn at once: `Availability::found` for the file's path, the decoded thumbnail source is
  dropped (`MediaCache::forget`), and `MediaCache::arrival` is part of a non-grid render's key, so the open editor
  renders again from the smart preview. Edits are stored in normalized coordinates (crop, masks, spots, gradients)
  or as fractions of the long edge, so they mean the same on the larger picture.
- `Session::sync_preview_state(id)` says what the editor's badge shows for a thumbnail-only photo
  (`PreviewFetch`): `Thumbnail` (not asked yet), `Fetching` (a device of the group is reachable and hasn't said it
  lacks the photo) or `Offline` (none is: edits go on the thumbnail and sync back as usual). `None` once the preview
  is held. The loupe draws it as a small pill at the top of the canvas.

## Previews kept on open

- A photo holding a preview (`have == Depth::Preview`) that no collection takes at a preview (`depth_wanted`), and
  that isn't a link-only Immich photo, holds it "on open" (`device_sync::kept`). Each such preview's size and when
  its photo was last on screen are in `<catalogue>/sync/previews.json` (a small file of its own: viewing a photo
  doesn't rewrite the replica; written with the replica's saves, at most every 5 s). `kept::sweep`, when the
  catalog opens, lists any on-open preview the file lacks (one held before the file existed, one a collection
  stopped taking) as viewed then, and drops entries whose photo no longer holds a preview.
- Budget: Settings ▸ Sync ▸ *Previews kept on this device* (`set_sync_preview_keep_mb`; Automatic or a size).
  Automatic (`kept::automatic_bytes`) is 1/20 of the drive's size, between 1 GB and 16 GB, and never more than
  half of (free space + what the previews take), so it scales with each device's storage and gives space back
  on a nearly full one.
- `kept::evict` runs when the catalog opens, after an on-open preview arrives and when the budget changes. Least
  recently viewed first until the previews fit: the file is deleted, `have` goes back to `Depth::Thumb` (or
  `None` when the thumbnail is gone too, which is then fetched again), `Availability::removed` and
  `MediaCache::forget` tell the caches. Never the photo on screen or two either side of it in the view's order,
  one whose edits a device hasn't confirmed (`photo_ahead`), nor one whose file is travelling (`Hub::moving`).
- An evicted photo is wanted no more than its collections take, so it is fetched again only when it is opened
  and lingered on again. Other devices don't track what this one holds (`Item::Photo::here` isn't read): one that
  asks this device for the preview is told it isn't here, as for any file it lacks.

## Pairing by address

`sync.pairAddress {address}` (`Service::pair_address`) pairs with a device mDNS doesn't find, on the same path as `sync.pair`:

- The address goes through `parse_address`; the lookup (at most 3 s) and the connection (5 s) are on the pairing's thread. A pairing cancelled meanwhile stops before the other device is asked.
- Nothing about who may pair changes: the other device must be looking for devices (its Sync tab is open), both people confirm the code, and nothing is stored before both did. With no advertised id to compare with, the device that answers is refused if it is this one, or if it is known here under another key.
- The side that typed stores what was typed as the peer's `address`, in place of an older one. It also sends its listening port (`port` in the pairing request, only when dialling a typed address); the other side stores the connection's source IP with that port, if it has no address for the device yet. Nothing but the port is taken from the message, and a loopback or link-local source is not stored. Versions before the field ignore it and don't send it: then only the typing side has an address.
- One is enough: a device starts exchanges only with devices it can reach, and an exchange carries changes both ways whoever starts it. The regular look-in every 20 s is the job of the device with the lower id; the other looks in too when that one hasn't called for 40 s, so it also does when that one has no way to reach it. Both starting at once is answered "busy" to the higher id.
- `pairing.problem` in `sync.status` names a failure there is something to do about: `unreachable`, `notLooking`, `itself`.

## Saving the replica

`device_sync::store`, with the line format in `lcc_sync::log`.

- A line holds the changed photos, memberships and collections in full, the small parts of the replica (devices,
  cursors and hashes held only when they changed), a checksum, the `epoch` of the `replica.json` it follows and
  `cat`: the number of the catalog's last record once the changes the line goes with are written.
- A received batch is answered, which confirms it to the sender, only once it is on disk in both. The order: what
  isn't saved yet gets its line, the batch is applied in memory, its line is written and synced, then the catalog.
  Killed in between, the line is ahead of the catalog, is not used, and the batch comes again.
- The batch's catalog changes go to the catalog's log as one op. An op over about 4 MB is written as several
  records; the line names the last, so a kill in between leaves the line unused. What the written records hold then
  looks like changes made here: the sender's values,
  unless the sender has changed them since.
- A line that can't be written takes the batch back (inverse changes in the catalog, the replica as on disk), so
  neither holds it.
- A batch that isn't taken is not confirmed and comes again. While a backup runs, or a slider is dragged on a photo
  the batch holds, it only waits: no error. A drive that is full or can't be written is the link's error. Either way
  the device skips its own fetch, still hands over the turn and serves the other side's files, and the exchange does
  not count as a sync. An empty batch with nothing to save is always taken.
- A choice made here (joining or leaving a group, what is shared or taken) is added and synced at once; anything
  else at most 5 s later.
- Loading reads `replica.json`, then the log's lines of its `epoch`. It stops at a torn or damaged line, or one
  whose `cat` is past the catalog's. A damaged line with more behind it has the log copied to
  `replica.log.damaged`; the log stays until the whole file is written again, and nothing is added to it. Lines past the catalog's are also cut off as the library opens, whether or not sync runs:
  their numbers go to other changes.
- A `replica.json` or log that can't be read (anything but not being there) is left as it is: nothing is written
  or removed, sync is off for that library (its exchanges aren't answered) and it is read again every 5 s. The
  reason, naming the file, is on each link and in `sync.status` as `catalogue.error`. Only a `replica.json` that
  was read and doesn't parse is set aside (`replica.json.damaged`).
- The whole file is written again, after the catalog, and the log emptied: as the library is closed or the app
  quits, and when the log is over half its size (at least 4 MB).
- A version of the app from before the log reads `replica.json` only. After a kill it can see a replica much older
  than the catalog: everything since the last close or compaction, which can be days, not the 5 s it was before.

## Opening a large library

Reading the replica and comparing it with the catalogue takes seconds with tens of thousands of photos. From
`OPEN_APART` photos on, the tick does both on a thread (`device_sync::opening`), with a copy of the catalogue taken as it
starts, and the library is shown and used meanwhile.

- Until it is done nothing is sent or taken in: what other devices ask waits in the job queue.
- What is changed here meanwhile is found by the tick's next look, which compares only what changed since the copy.
- A command that needs the replica (sharing, pairing) waits for it.

## Files on disk

- `Chromaforge/sync/peers.json`: device identity and paired peers. `listenPort` is the TCP port the listener was on: the service picks a free one on the first run, saves it, and binds it again at every start (if it is taken, a new free one is picked, saved and logged), so a manual address on another device keeps working; `sync.status` lists this machine's non-loopback, non-link-local IPv4 addresses as `addresses` (`ip:port`), shown under This Device. The listener is IPv4 only on purpose (a global IPv6 address has no NAT in front of it), so IPv6 addresses aren't listed; a typed one is still dialled. An optional per-peer `address`, set by a pairing by address or in Settings ▸ Sync (sync command `sync.setAddress`) and left out when unset, is `host:port`, tried every 60 s when mDNS hasn't found the device (a hostname is looked up for at most 3 s, so a slow lookup doesn't hold up the other devices' checks; a reply makes it online for 90 s, a failure drops it at once; pairing again from the found list keeps it; connections still go through the paired handshake).
- `<catalogue>/sync/replica.json`: catalog replica (group, collections, records), whole.
- `<catalogue>/sync/replica.log`: what changed in it since, a line per save ([Saving the replica](#saving-the-replica)).
- `<catalogue>/sync/previews.json`: previews kept on open, by photo key: last viewed (Unix ms) and size.
- `<catalogue>/Synced/`: peer-fetched originals and previews.
- `<catalogue>/Smart Previews/`, `<catalogue>/Thumbnails/`: smart previews and thumbnails, made here or fetched.

## Known limits

Tracked in [gaps.md](gaps.md) (gaps 31–33):
- Virtual copies, versions, history, and hierarchical keyword trees do not sync.
- Requires matching `lcc_sync::proto::VERSION` (3 since thumbnails; older refused with "update the app on both devices") and `lcc_sync::proto::release_line` (first two version numbers; patch releases sync, #1294). Pairing `lcc-peer-v2` (≥26.47.0) rejects ≤26.46 ("connection closed" on older peer).
- Max clock skew: 5 minutes (refused with error beyond that).
- mDNS is LAN only (devices across a VPN are paired by address); mDNS is IPv4 on one interface without RFC 6762 probing; untested against Apple Bonjour / Android NSD.
- Re-importing identical bytes maps to the existing photo, not a new one.
- Tested over loopback on a single machine only; untested between separate physical devices.
