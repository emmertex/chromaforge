//! IMM-PUBLISH: Immich as a publish service. A published collection is an Immich album (found by
//! name, created when missing). Per service, what is sent:
//!
//! - `rendered`: the render made with the service's export settings (Immich shows the edit);
//! - `original`: the original file (and the photo's XMP as Immich's sidecar);
//! - `both`: both, stacked in Immich with the render on top.
//!
//! Before an upload the SHA-1 is checked with the server (`bulk-upload-check`), so Immich never
//! stores a duplicate: an asset already there is just put into the album. An original that is
//! already linked to an Immich asset (IMM-LINK, external libraries: shared originals) is never
//! uploaded. Removing a photo from the collection takes it out of the album; deleting its asset is a
//! separate option (`deleteRemoved`, off), and always goes to the trash.
//!
//! One asset per photo across a service's collections (issue #2501), as the Lightroom plug-in keeps
//! it: a photo another collection of the service already published, up to date, is put into this
//! collection's album as that asset, with no render and no upload ([`PublishService::reuse`]).
//! Re-publishing uploads the new render once and gives it every place the old render had (all its
//! albums, the service's other collections' and the user's own, its stack and shared links:
//! `PUT /assets/copy`); the old render then leaves them all, and the photo's links in the service's
//! other collections name the new render ([`Published::replaced`]). The old render goes to the
//! trash only when the app uploaded it ([`OWN_RENDER`]); any other stays in the timeline, outside
//! every album, and the app log names it.
//!
//! The album is remembered by id (a small state file per collection), so renaming the collection
//! (or moving it into another collection set: sets become name prefixes, `Set / Collection`)
//! renames the Immich album on the next run instead of creating a new one.
//!
//! Uploads are retried: a failed upload (server offline, 5xx, dropped connection) is tried again
//! with backoff, and each attempt first asks the server by checksum whether the bytes already
//! arrived, so a retry never stores a duplicate. A run cut short resumes where it stopped: photos
//! already sent are published, and the rest are found by checksum on the next run.
//!
//! Remote ids: `r:<render id>` and/or `o:<original id>`, joined by `+`, plus `u:r` when the app
//! uploaded that render itself ([`OWN_RENDER`]): only such a render is ever trashed. Immich 3.0
//! stopped returning an asset's `deviceId`, so the server can no longer say who uploaded it;
//! the remote id remembers. Ids without the mark (published before it, imported from
//! Lightroom, or a render that matched an asset already on the server) are never trashed.
//!
//! Sources: own design; Immich's public API documentation (plan/immich.md → Publish).

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use lcc_catalog::PhotoId;
use lcc_publish::{Capabilities, Comment, PublishError, PublishService, Published, Upload};
use serde::{Deserialize, Serialize};

use crate::ImmichError;
use crate::client::{Client, NewAsset, UploadData};
use crate::types::UploadCheck;

pub const KIND: &str = "immich";

/// What a service sends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendMode {
    #[default]
    Rendered,
    Original,
    Both,
}

/// An Immich publish service's settings (`ServiceConfig::settings`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PublishSettings {
    /// The connected account (`<url>#<user id>`).
    pub account: String,
    pub send: SendMode,
    /// Removing a photo from the collection also sends its asset to Immich's trash.
    pub delete_removed: bool,
}

/// What the service needs to know about a photo besides the render.
#[derive(Clone, Debug, Default)]
pub struct PhotoInfo {
    /// ISO 8601 capture (or import) time.
    pub created: String,
    pub favorite: bool,
    /// The original file (modes `original` / `both`).
    pub original: Option<PathBuf>,
    pub original_name: String,
    /// An Immich asset the original is already linked to (never uploaded again).
    pub linked: Option<String>,
    /// The photo's XMP, sent as the original's sidecar.
    pub xmp: Option<Vec<u8>>,
}

/// An asset a publish put in the album, and whether the app uploaded it (rather than finding it
/// on the server by checksum).
struct Sent {
    id: String,
    uploaded: bool,
}

pub struct ImmichPublish {
    client: Client,
    settings: PublishSettings,
    album_name: String,
    album: Option<String>,
    photos: HashMap<PhotoId, PhotoInfo>,
    device_id: String,
    /// Where the album's Immich id is remembered (rename instead of a new album).
    album_state: Option<PathBuf>,
    upload_retries: u32,
    upload_backoff: Duration,
}

/// Upload attempts after the first, and the first wait (doubling).
pub const UPLOAD_RETRIES: u32 = 3;
pub const UPLOAD_BACKOFF: Duration = Duration::from_secs(2);

fn err(e: ImmichError) -> PublishError {
    match e {
        ImmichError::Io(m) => PublishError::Io(m),
        e => PublishError::Service(e.to_string()),
    }
}

/// The media type an upload of a file called `name` is sent as.
pub fn mime_of(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "jxl" => "image/jxl",
        "webp" => "image/webp",
        "heic" | "heif" => "image/heif",
        _ => "application/octet-stream",
    }
}

/// `s` cut to at most `max` characters (never inside one).
fn clip(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// The part of a remote id that says the app uploaded its render (not a checksum match, not an
/// imported link). Older builds skip it, as they skip any part they don't know.
pub const OWN_RENDER: &str = "u:r";

/// Whether the app uploaded the render of remote id `id` itself ([`OWN_RENDER`]).
pub fn render_is_own(id: &str) -> bool {
    id.split('+').any(|part| part == OWN_RENDER)
}

/// `(render, original)` ids of a remote id.
pub fn parse_remote(id: &str) -> (Option<&str>, Option<&str>) {
    let (mut r, mut o) = (None, None);
    for part in id.split('+') {
        if let Some(x) = part.strip_prefix("r:") {
            r = Some(x);
        } else if let Some(x) = part.strip_prefix("o:") {
            o = Some(x);
        }
    }
    (r, o)
}

/// The remote id of a publish; `own`: the app uploaded the render itself.
fn remote_id(render: Option<&str>, original: Option<&str>, own: bool) -> String {
    let mut v = Vec::new();
    if let Some(r) = render {
        v.push(format!("r:{r}"));
    }
    if let Some(o) = original {
        v.push(format!("o:{o}"));
    }
    if render.is_some() && own {
        v.push(OWN_RENDER.to_string());
    }
    v.join("+")
}

impl ImmichPublish {
    /// `album_name`: the collection's name on the server; `device_id`: the app's id as a device.
    pub fn new(client: Client, settings: PublishSettings, album_name: &str, device_id: &str, photos: HashMap<PhotoId, PhotoInfo>) -> ImmichPublish {
        ImmichPublish {
            client,
            settings,
            album_name: album_name.to_string(),
            album: None,
            photos,
            device_id: device_id.to_string(),
            album_state: None,
            upload_retries: UPLOAD_RETRIES,
            upload_backoff: UPLOAD_BACKOFF,
        }
    }

    /// Remember the album's id in `path` (one file per published collection).
    pub fn with_album_state(mut self, path: PathBuf) -> ImmichPublish {
        self.album_state = Some(path);
        self
    }

    /// Upload retries and the first wait between them.
    pub fn with_upload_retry(mut self, retries: u32, backoff: Duration) -> ImmichPublish {
        self.upload_retries = retries.min(10);
        self.upload_backoff = backoff;
        self
    }

    fn remembered(&self) -> Option<String> {
        let b = std::fs::read(self.album_state.as_ref()?).ok()?;
        let id = String::from_utf8(b).ok()?.trim().to_string();
        (!id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')).then_some(id)
    }

    fn remember(&self, id: &str) {
        let Some(p) = &self.album_state else { return };
        let r = p.parent().map(std::fs::create_dir_all).unwrap_or(Ok(())).and_then(|_| std::fs::write(p, id));
        if let Err(e) = r {
            // not fatal: the album is found by name next time
            log::warn!("Immich publish: {}: {e}", p.display());
        }
    }

    /// The collection's album: the remembered one (renamed when the collection's name changed),
    /// else the album of that name, else a new one.
    fn album(&mut self) -> Result<String, PublishError> {
        if let Some(a) = &self.album {
            return Ok(a.clone());
        }
        let albums = self.client.albums().map_err(err)?;
        let known = self.remembered().and_then(|id| albums.iter().find(|a| a.id == id));
        let id = match known {
            Some(a) => {
                if a.album_name != self.album_name {
                    self.client.rename_album(&a.id, &self.album_name).map_err(err)?;
                }
                a.id.clone()
            }
            None => match albums.iter().find(|a| a.album_name == self.album_name) {
                Some(a) => a.id.clone(),
                None => self.client.create_album(&self.album_name).map_err(err)?.id,
            },
        };
        self.remember(&id);
        self.album = Some(id.clone());
        Ok(id)
    }

    /// The collection's album if it exists (remembered, else by name); never creates or renames one.
    fn existing_album(&mut self) -> Result<Option<String>, PublishError> {
        if let Some(a) = &self.album {
            return Ok(Some(a.clone()));
        }
        let albums = self.client.albums().map_err(err)?;
        let found = self
            .remembered()
            .and_then(|id| albums.iter().find(|a| a.id == id))
            .or_else(|| albums.iter().find(|a| a.album_name == self.album_name))
            .map(|a| a.id.clone());
        self.album = found.clone();
        Ok(found)
    }

    /// Retire the previous publication `prev` of this collection, now `render` / `original` (both already in
    /// `album`). The old render's places (every album, its stack, its shared links) go to the new render, then it
    /// leaves them all and, uploaded by the app, goes to the trash. Returns the old render when its places moved
    /// ([`Published::replaced`]). When they could not be moved, it only leaves this album, and is trashed only when
    /// it is in no other album, as before.
    ///
    /// The favourite is kept from either: `hearted` says whether the new render already has it (the photo's Pick
    /// flag, sent with the upload); when it hasn't and the old render has (set in Immich by someone), the new one
    /// gets it too, so a heart given in Immich survives a re-publish.
    fn retire(&self, prev: &str, render: Option<&str>, original: Option<&str>, hearted: bool, album: &str) -> Result<Option<String>, PublishError> {
        let (pr, po) = parse_remote(prev);
        let prev_own = render_is_own(prev);
        let mut out_of_album = Vec::new();
        let mut moved = None;
        if let Some(pr) = pr.filter(|x| Some(*x) != render && Some(*x) != original) {
            out_of_album.push(pr.to_string());
            if let Some(new) = render
                && !hearted
            {
                self.keep_heart(pr, new);
            }
            let copied = match render {
                // (`both` stacks the new render with the original itself: the old render's stack is that one)
                Some(new) => match self.client.copy_places(pr, new, self.settings.send != SendMode::Both) {
                    Ok(()) => true,
                    Err(e) => {
                        log::info!("Immich: could not move the places of the old render {pr} to {new}: {e}");
                        false
                    }
                },
                None => false,
            };
            if copied {
                // the new render is wherever the old one was: the old one leaves those albums (this one below)
                match self.client.albums_of(pr) {
                    Ok(albums) => {
                        for a in albums.iter().filter(|a| a.id != album) {
                            if let Err(e) = self.client.album_remove(&a.id, &[pr.to_string()]) {
                                log::info!("Immich: taking the old render {pr} out of album {}: {e}", a.id);
                            }
                        }
                    }
                    Err(e) => log::info!("Immich: could not look up the albums of {pr}: {e}"),
                }
                moved = Some(pr.to_string());
            }
            if !prev_own {
                log::info!("Immich: the old render {pr} was not uploaded by the app; not trashed");
            } else if !copied && self.in_other_albums(pr, album) {
                log::info!("Immich: the old render {pr} is in another album; not trashed");
            } else if let Err(e) = self.client.trash_assets(&[pr.to_string()]) {
                log::info!("Immich: trashing the old render: {e}");
            }
        }
        if let Some(po) = po.filter(|x| Some(*x) != original && Some(*x) != render) {
            out_of_album.push(po.to_string());
        }
        if !out_of_album.is_empty() {
            self.client.album_remove(album, &out_of_album).map_err(err)?;
        }
        Ok(moved)
    }

    /// Give `new` the favourite when `old` has it (a heart set in Immich). The copy of places leaves the favourite
    /// alone ([`Client::copy_places`]): it would replace the new render's instead of adding to it.
    fn keep_heart(&self, old: &str, new: &str) {
        match self.client.asset(old) {
            Ok(a) if a.is_favorite => {
                let u = crate::types::AssetUpdate { is_favorite: Some(true), ..Default::default() };
                if let Err(e) = self.client.update_asset(new, &u) {
                    log::info!("Immich: could not give {new} the favourite of the old render {old}: {e}");
                }
            }
            Ok(_) | Err(ImmichError::NotFound(_)) => {}
            Err(e) => log::info!("Immich: could not look up the old render {old}: {e}"),
        }
    }

    /// Whether `id` is in an album other than `own`: another collection (this catalog's, another
    /// service's, another machine's) publishes it too, or the user filed it somewhere. Trashing it
    /// would take it from there as well, so it is not trashed. Two collections whose renders are
    /// the same bytes share one asset (the server keeps one per checksum). A failed look-up counts
    /// as "yes": nothing is trashed on a guess.
    fn in_other_albums(&self, id: &str, own: &str) -> bool {
        match self.client.albums_of(id) {
            Ok(albums) => albums.iter().any(|a| a.id != own),
            Err(e) => {
                log::info!("Immich: could not look up the albums of {id}: {e}");
                true
            }
        }
    }

    fn send(
        &self,
        data: UploadData<'_>,
        sha1: String,
        name: &str,
        device_asset_id: &str,
        info: &PhotoInfo,
        sidecar: Option<&[u8]>,
    ) -> Result<Sent, PublishError> {
        let mut attempt = 0;
        loop {
            match self.try_send(data, &sha1, name, device_asset_id, info, sidecar) {
                Err(e) if e.retryable() && attempt < self.upload_retries => {
                    let wait = self.upload_backoff.saturating_mul(1 << attempt.min(8));
                    log::info!("Immich upload of {name}: {e}; retrying in {wait:?}");
                    std::thread::sleep(wait);
                    attempt += 1;
                }
                r => return r.map_err(err),
            }
        }
    }

    /// One attempt: the checksum check first, so an upload that reached the server before the
    /// connection dropped is found instead of sent again. (That one counts as not uploaded: the
    /// match can't tell the app's earlier attempt from an asset the user already had.)
    fn try_send(
        &self,
        data: UploadData<'_>,
        sha1: &str,
        name: &str,
        device_asset_id: &str,
        info: &PhotoInfo,
        sidecar: Option<&[u8]>,
    ) -> Result<Sent, ImmichError> {
        let r = self.client.upload_check(&[UploadCheck { id: "x".into(), checksum: sha1.into() }])?;
        if let Some(id) = r.into_iter().find(|x| x.action == "reject").and_then(|x| x.asset_id) {
            // the server keeps one asset per checksum (trash included), so the match is reused;
            // a trashed one is restored first instead of linking the album to a trashed asset
            let a = self.client.asset(&id)?;
            if a.is_trashed {
                self.client.restore_assets(std::slice::from_ref(&a.id))?;
            }
            return Ok(Sent { id: a.id, uploaded: false });
        }
        let up = NewAsset {
            data,
            file_name: name,
            mime: mime_of(name),
            device_asset_id,
            device_id: &self.device_id,
            created: &info.created,
            favorite: info.favorite,
            sidecar,
        };
        self.client.upload(&up).map(|(id, duplicate)| Sent { id, uploaded: !duplicate })
    }
}

impl PublishService for ImmichPublish {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities { comments: true, likes: true }
    }

    fn publish(&mut self, up: &Upload<'_>) -> Result<Published, PublishError> {
        let info =
            self.photos.get(&up.photo).cloned().unwrap_or_else(|| PhotoInfo { created: "1970-01-01T00:00:00.000Z".into(), ..Default::default() });
        let album = self.album()?;
        let mode = self.settings.send;
        let render = if mode != SendMode::Original {
            let sha = lcc_hash::sha1_bytes(up.bytes).to_base64();
            Some(self.send(UploadData::Bytes(up.bytes), sha, up.file_name, &format!("{}-render", up.photo.0), &info, None)?)
        } else {
            None
        };
        // the app's own render: uploaded now, or the same asset as the previous publish's own render
        // (an unchanged re-publish finds it by checksum)
        let own = render
            .as_ref()
            .is_some_and(|r| r.uploaded || up.previous.is_some_and(|prev| render_is_own(prev) && parse_remote(prev).0 == Some(r.id.as_str())));
        let render = render.map(|r| r.id);
        let original = if mode != SendMode::Rendered {
            match (&info.linked, &info.original) {
                (Some(id), _) => Some(id.clone()),
                (None, Some(path)) => {
                    let sha = lcc_hash::sha1_file(path).map_err(|e| PublishError::Io(format!("{}: {e}", path.display())))?.to_base64();
                    let name = if info.original_name.is_empty() { up.file_name.to_string() } else { info.original_name.clone() };
                    Some(self.send(UploadData::File(path), sha, &name, &format!("{}-original", up.photo.0), &info, info.xmp.as_deref())?.id)
                }
                (None, None) => return Err(PublishError::Io("the original file is not available".into())),
            }
        } else {
            None
        };
        let ids: Vec<String> = render.iter().chain(original.iter()).cloned().collect();
        self.client.album_add(&album, &ids).map_err(err)?;
        if let (Some(r), Some(o)) = (&render, &original)
            && r != o
        {
            // stacked: the render on top; an already-stacked pair is not an error worth failing for
            if let Err(e) = self.client.stack(&[r.clone(), o.clone()]) {
                log::info!("Immich stack: {e}");
            }
        }
        // re-publish: the new render takes the old one's places, and the old one leaves them
        let replaced = match up.previous {
            Some(prev) => self.retire(prev, render.as_deref(), original.as_deref(), info.favorite, &album)?,
            None => None,
        };
        Ok(Published { remote_id: remote_id(render.as_deref(), original.as_deref(), own), sidecars: Vec::new(), replaced })
    }

    fn reuse(&mut self, _photo: PhotoId, previous: Option<&str>, sibling: &str) -> Result<Option<Published>, PublishError> {
        let (r, o) = parse_remote(sibling);
        let mode = self.settings.send;
        // what the other collection sent is what this service sends now (the send mode changed since: published as usual)
        if r.is_some() != (mode != SendMode::Original) || o.is_some() != (mode != SendMode::Rendered) {
            return Ok(None);
        }
        // and it is still there, out of the trash. One that is gone means a render as usual: an asset deleted for good
        // answers 400 ("not found or no asset.read access"), else 404. Any other failure (the server, the key) fails
        // the photo, as a publish would: rendering anyway could leave a second asset beside the other collection's
        let mut hearted = false;
        for id in r.iter().chain(o.iter()) {
            match self.client.asset(id) {
                Ok(a) if !a.is_trashed => hearted |= Some(id) == r.as_ref() && a.is_favorite,
                Ok(_) => return Ok(None),
                Err(e @ (ImmichError::NotFound(_) | ImmichError::Status(400, _))) => {
                    log::info!("Immich: {id}, published in another collection, is gone: {e}");
                    return Ok(None);
                }
                Err(e) => return Err(err(e)),
            }
        }
        let album = self.album()?;
        let ids: Vec<String> = r.iter().chain(o.iter().filter(|x| Some(**x) != r)).map(|x| x.to_string()).collect();
        self.client.album_add(&album, &ids).map_err(err)?;
        let replaced = match previous {
            Some(prev) => self.retire(prev, r, o, hearted, &album)?,
            None => None,
        };
        // the same asset, so the same mark: the app uploaded it or it didn't
        Ok(Some(Published { remote_id: remote_id(r, o, render_is_own(sibling)), sidecars: Vec::new(), replaced }))
    }

    fn comments(&mut self, remote_id: &str) -> Result<Vec<Comment>, PublishError> {
        let Some(album) = self.existing_album()? else { return Ok(Vec::new()) };
        let (r, o) = parse_remote(remote_id);
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<(String, Comment)> = Vec::new();
        // the render and the original are both in the album: a comment may be on either
        for asset in r.iter().chain(o.iter().filter(|o| Some(**o) != r)) {
            for a in self.client.activities(&album, asset, "comment").map_err(err)? {
                let Some(text) = a.comment.as_deref().map(str::trim).filter(|t| !t.is_empty()) else { continue };
                if (!a.kind.is_empty() && a.kind != "comment") || !seen.insert(a.id.clone()) {
                    continue;
                }
                let user = a.user.unwrap_or_default();
                let author = [user.name.trim(), user.email.trim()].into_iter().find(|x| !x.is_empty()).unwrap_or_default();
                let date = a.created_at.filter(|d| !d.trim().is_empty()).map(|d| clip(&d, 64));
                out.push((date.clone().unwrap_or_default(), Comment { author: clip(author, 200), text: clip(text, 4000), date }));
            }
        }
        // ISO 8601 UTC strings sort by time; a stable sort keeps the server's order for equal ones
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, c)| c).collect())
    }

    fn remove(&mut self, id: &str) -> Result<(), PublishError> {
        let album = self.album()?;
        let (r, o) = parse_remote(id);
        let ids: Vec<String> = r.iter().chain(o.iter()).map(|x| x.to_string()).collect();
        if ids.is_empty() {
            return Ok(());
        }
        match self.client.album_remove(&album, &ids) {
            Ok(()) | Err(ImmichError::NotFound(_)) => {}
            Err(e) => return Err(err(e)),
        }
        if self.settings.delete_removed
            && let Some(r) = r
            && render_is_own(id)
            && !self.in_other_albums(r, &album)
        {
            // only renders: an original may be the one in the user's own library
            let mine = vec![r.to_string()];
            match self.client.trash_assets(&mine) {
                Ok(()) | Err(ImmichError::NotFound(_)) => {}
                Err(e) => return Err(err(e)),
            }
        }
        Ok(())
    }
}
