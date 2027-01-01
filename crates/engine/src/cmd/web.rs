//! Web module commands (P3.6): generate a static web gallery ([`lcc_webgallery`]) from photos,
//! write it to a folder or upload it over SFTP, and keep saved galleries and upload servers.
//!
//! - `web.preview {settings?, ids?}` → the generated pages without rendering any image.
//! - `web.export {dir, settings?, ids?}` → writes the site (pages + rendered JPEGs) into `dir`.
//! - `web.upload {server, settings?, ids?, password?}` → checks the server, renders and uploads over SFTP.
//! - `web.shareImmich {account?, album?, expiresDays?, password?, allowDownload?, showMetadata?}` →
//!   IMM-SHARELINK: uploads the large images to a new Immich album and returns its shared link.
//! - [`prepare`] + [`WebJob::run`]: the same three outputs, run off the UI thread by the app.
//! - `web.galleries` / `web.saveGallery` / `web.deleteGallery`: saved galleries.
//! - `web.servers` / `web.saveServer` / `web.deleteServer`: upload presets; passwords and key
//!   passphrases go to the keychain (service [`SFTP_SERVICE`]), never into the presets file.
//!
//! Saved galleries are saved creations in the catalog (collections of kind `web` holding the
//! gallery settings and its photos; they show in the Collections panel). Upload servers live in
//! `<config>/web.json` next to `connections.json`; galleries an older build kept there move into
//! the catalog the first time the gallery commands run. Commands that take a secret are not
//! journaled and no result contains one.

use std::collections::BTreeMap;
use std::path::PathBuf;

use lcc_catalog::PhotoId;
use lcc_credentials::{Key, Secret};
use lcc_webgallery::sftp::{self, Auth, Server};
use lcc_webgallery::{GalleryPhoto, GallerySettings, MetadataMode, Site};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::creations;
use crate::export::{ExportFormat, ExportOptions, MetadataPolicy, Resize, ResizeMode, SharpenFor, Watermark};
use crate::{Result, Session};
use lcc_layout::CreationKind;
use lcc_layout::tokens::{Place, expand_in};

/// Keychain service for SFTP passwords / key passphrases (account = `user@host:port`).
pub const SFTP_SERVICE: &str = "web-sftp";

/// A saved gallery as older builds kept it in `web.json` (read once, to move it into the catalog).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SavedGallery {
    pub name: String,
    pub settings: GallerySettings,
    pub ids: Vec<u64>,
}

/// `<config>/web.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct WebStore {
    pub galleries: Vec<SavedGallery>,
    pub servers: Vec<Server>,
}

fn store_path(s: &Session) -> Option<PathBuf> {
    s.remote.connections_path.as_ref().and_then(|p| p.parent()).map(|d| d.join("web.json"))
}

fn load(s: &Session) -> std::result::Result<WebStore, String> {
    let Some(path) = store_path(s) else { return Ok(WebStore::default()) };
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(WebStore::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn save(s: &Session, st: &WebStore) -> std::result::Result<(), String> {
    let path = store_path(s).ok_or("no settings folder to save web galleries in")?;
    let bytes = serde_json::to_vec_pretty(st).map_err(|e| e.to_string())?;
    crate::export::write_file_durable(&path.to_string_lossy(), &bytes)
}

/// Moves galleries an older build kept in `web.json` into the catalog (once; servers stay).
fn migrate_galleries(s: &mut Session, c: &str) -> Result<()> {
    let mut st = load(s).map_err(|e| bad(c, e))?;
    if st.galleries.is_empty() {
        return Ok(());
    }
    for g in std::mem::take(&mut st.galleries) {
        if g.name.trim().is_empty() || creations::find_creation(s, CreationKind::Web, &g.name).is_some() {
            continue;
        }
        let photos = g.ids.iter().map(|i| PhotoId(*i)).filter(|i| s.catalog.photo(*i).is_some()).collect();
        let settings = serde_json::to_value(&g.settings).map_err(|e| bad(c, e.to_string()))?;
        creations::save_settings(s, CreationKind::Web, &g.name, settings, photos)?;
    }
    save(s, &st).map_err(|e| bad(c, e))
}

/// The saved gallery a `gallery` param names: a collection id, or a name.
fn find_gallery(s: &Session, p: &Value, c: &str) -> Result<Option<creations::SavedCreation>> {
    let found = match p.get("gallery") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => creations::creations_of(s, Some(CreationKind::Web)).into_iter().find(|g| Some(g.id.0) == n.as_u64()),
        Some(Value::String(name)) => creations::find_creation(s, CreationKind::Web, name),
        Some(_) => return Err(bad(c, "`gallery` is a saved gallery's name or id")),
    };
    found.map(Some).ok_or_else(|| bad(c, format!("no saved web gallery {}", p["gallery"])))
}

/// `settings` param (partial objects merge over the defaults), or a saved gallery by `gallery`
/// (name or collection id).
fn settings_param(s: &Session, p: &Value, c: &str) -> Result<GallerySettings> {
    let base = match find_gallery(s, p, c)? {
        Some(g) => GallerySettings::saved(&g.settings),
        None => GallerySettings::default(),
    };
    match p.get("settings") {
        None | Some(Value::Null) => Ok(base),
        Some(v @ Value::Object(_)) => base.merged(v).map_err(|e| bad(c, e)),
        Some(_) => Err(bad(c, "`settings` must be an object")),
    }
}

/// Target photos: `ids`, else a saved `gallery`'s photos, else the selection, else every visible
/// photo.
fn photo_ids(s: &mut Session, p: &Value) -> Result<Vec<PhotoId>> {
    if !super::names_photos(p)
        && let Ok(Some(g)) = find_gallery(s, p, "web")
        && !g.photos.is_empty()
    {
        return Ok(g
            .photos
            .into_iter()
            .filter(|id| s.catalog.photo(*id).is_some_and(|ph| !ph.deleted))
            .take(lcc_webgallery::site::MAX_PHOTOS.saturating_add(1))
            .collect());
    }
    let t = s.targets(p)?;
    let t = if t.len() > 1 || super::names_photos(p) { t } else { s.visible().to_vec() };
    Ok(t.into_iter()
        .filter(|id| s.catalog.photo(*id).is_some_and(|ph| !ph.deleted))
        .take(lcc_webgallery::site::MAX_PHOTOS.saturating_add(1))
        .collect())
}

/// The token fields of one photo.
fn fields(s: &Session, id: PhotoId) -> BTreeMap<String, String> {
    let mut f = BTreeMap::new();
    let Some(p) = s.catalog.photo(id) else { return f };
    let m = &p.meta;
    let mut put = |k: &str, v: String| {
        if !v.trim().is_empty() {
            f.insert(k.to_string(), v);
        }
    };
    put("title", m.title.clone());
    put("caption", m.caption.clone());
    put("filename", p.file_name.clone());
    put("date", p.captured.clone().unwrap_or_default().chars().take(10).collect());
    put("camera", m.camera.clone());
    put("lens", m.lens.clone());
    put("copyright", m.copyright.clone());
    put("creator", m.creator.clone());
    // what an exported file lists: keywords marked "don't include on export" stay out of the page
    // the gallery uploads (FX-141)
    put("keywords", s.catalog.export_keywords(&m.keywords).flat.join(", "));
    put("rating", if p.rating > 0 { "★".repeat(usize::from(p.rating.min(5))) } else { String::new() });
    put("iso", m.iso.map(|i| format!("ISO {i}")).unwrap_or_default());
    put("aperture", m.aperture.filter(|a| a.is_finite()).map(|a| format!("f/{a:.1}")).unwrap_or_default());
    put("shutter", if m.shutter.is_empty() || m.shutter.ends_with('″') { m.shutter.clone() } else { format!("{} s", m.shutter) });
    put("focal", m.focal_mm.filter(|a| a.is_finite()).map(|a| format!("{a:.0} mm")).unwrap_or_default());
    f
}

fn image_options(g: &GallerySettings, long_edge: u32, large: bool) -> ExportOptions {
    let mut o = ExportOptions {
        format: ExportFormat::Jpeg,
        quality: if large { g.output.quality } else { g.output.quality.min(85) },
        resize: Some(Resize { mode: ResizeMode::LongEdge, value: long_edge as f32, height: long_edge, dont_enlarge: true }),
        sharpen: if g.output.sharpen { SharpenFor::Screen } else { SharpenFor::None },
        metadata: match (large, g.output.metadata) {
            (false, _) => MetadataPolicy::None,
            (true, MetadataMode::All) => MetadataPolicy::All,
            (true, MetadataMode::CopyrightOnly) => MetadataPolicy::Copyright,
        },
        remove_location: g.output.metadata != MetadataMode::All,
        ..ExportOptions::default()
    };
    if large && !g.output.watermark.trim().is_empty() {
        o.watermark = Some(Watermark { text: g.output.watermark.trim().to_string(), ..Watermark::default() });
    }
    o
}

/// The titles and captions by the current text codes, which every module shares. A gallery that keeps the earlier
/// rules is left to fill them itself.
fn fill_captions(s: &Session, g: &GallerySettings, ids: &[PhotoId], mut photos: Vec<GalleryPhoto>) -> Vec<GalleryPhoto> {
    if !g.text_codes.is_current() {
        return photos;
    }
    // the templates as the site has them
    let info = g.sanitized().image_info;
    for (n, (id, out)) in ids.iter().zip(&mut photos).enumerate() {
        let Some(p) = s.catalog.photo(*id) else { continue };
        let values = creations::photo_info_at(&s.catalog, p, g.text_codes, n.saturating_add(1));
        out.filled = Some(lcc_webgallery::Filled {
            title: expand_in(Place::Web, &info.title, &values),
            caption: expand_in(Place::Web, &info.caption, &values),
        });
    }
    photos
}

/// The site for `ids` (pages only; [`Site::images`] still to render).
fn build(s: &mut Session, g: &GallerySettings, ids: &[PhotoId]) -> std::result::Result<Site, String> {
    let probe = image_options(g, g.output.large_size, true);
    let photos: Vec<GalleryPhoto> = ids
        .iter()
        .map(|id| {
            let aspect = s.catalog.photo(*id).map(|p| crate::export::output_size(p, &probe)).map(|(w, h)| w as f32 / h.max(1) as f32).unwrap_or(1.5);
            GalleryPhoto { fields: fields(s, *id), aspect, filled: None }
        })
        .collect::<Vec<_>>();
    let photos = fill_captions(s, g, ids, photos);
    lcc_webgallery::generate(g, &photos)
}

fn secret_key(server: &Server) -> Key {
    let port = if server.port == 0 { 22 } else { server.port };
    Key::new(SFTP_SERVICE, &format!("{}@{}:{port}", server.user.trim(), server.host.trim()))
}

/// How to log in to `server`: `password` if given, else the saved password or key passphrase.
pub(crate) fn server_auth(s: &mut Session, server: &Server, password: Option<&str>, c: &str) -> Result<Auth> {
    let secret = match password {
        Some(pw) => Some(pw.to_string()),
        None => s.secret_store().ok().and_then(|st| st.get(&secret_key(server)).ok().flatten()).map(|x| x.expose().to_string()),
    };
    if server.key_file.trim().is_empty() {
        Ok(Auth::Password(secret.ok_or_else(|| bad(c, "no password: give `password` or save one with web.saveServer"))?))
    } else {
        let pem = std::fs::read_to_string(server.key_file.trim()).map_err(|e| bad(c, format!("{}: {e}", server.key_file.trim())))?;
        Ok(Auth::Key { pem, passphrase: secret })
    }
}

/// `p.server`: a saved upload server's name or an inline server object.
pub(crate) fn server_param(s: &Session, p: &Value, c: &str) -> Result<Server> {
    match p.get("server") {
        Some(Value::String(name)) => {
            let st = load(s).map_err(|e| bad(c, e))?;
            st.servers.into_iter().find(|x| x.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| bad(c, format!("no upload server `{name}`")))
        }
        Some(v @ Value::Object(_)) => serde_json::from_value(v.clone()).map_err(|e| bad(c, format!("invalid `server`: {e}"))),
        _ => Err(bad(c, "missing `server` (a saved server's name or {host, port, user, path, keyFile})")),
    }
}

fn preview(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.preview";
    let g = settings_param(s, p, ID)?;
    let ids = photo_ids(s, p)?;
    let site = build(s, &g, &ids).map_err(|e| bad(ID, e))?;
    let files: Vec<Value> =
        site.files.iter().map(|f| json!({"path": f.path, "bytes": f.bytes.len(), "text": String::from_utf8_lossy(&f.bytes)})).collect();
    let images: Vec<Value> =
        site.images.iter().map(|r| json!({"path": r.path, "photo": ids.get(r.photo).map(|i| i.0), "longEdge": r.long_edge})).collect();
    Ok(json!({"settings": g, "photos": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "files": files, "images": images}))
}

/// Where a prepared web job goes.
enum Target {
    Folder { dir: String },
    Sftp { server: Server, auth: Auth },
    Immich { client: Box<lcc_immich::Client>, album: String, options: lcc_immich::share::ShareOptions },
}

/// One image of the site to render: its path, whether it is a large image, the photo's capture time.
struct ImageJob {
    path: String,
    /// The photo's file name, for what is said about it.
    name: String,
    large: bool,
    created: String,
    work: crate::export::PreparedExport,
    foot: Footprint,
}

/// What an image of a gallery holds ([`gallery_need`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Footprint {
    /// Its encoded bytes, as they wait to be written.
    encoded: u64,
    /// Pixels and longest side of its render.
    pixels: u64,
    edge: u64,
    /// Pixels of the photo it comes from.
    source: u64,
}

/// Pixels of a gallery's JPEG that are counted as one byte: every encoded image is held until the last is made, then
/// written or sent together, at half a byte a pixel. An estimate, high for photographs at quality 80 to 95 (the raws
/// measured came to a tenth of it).
const JPEG_PIXELS_PER_BYTE: u64 = 2;

impl Footprint {
    /// An image `long_edge` long from a photo of `pw` by `ph` pixels.
    fn of(long_edge: u32, pw: u32, ph: u32) -> Self {
        let (pixels, edge) = image_footprint(long_edge, pw, ph);
        // (a photo of no known size is as large as its render)
        let source = match u64::from(pw).saturating_mul(u64::from(ph)) {
            0 => pixels,
            known => known,
        };
        Self { encoded: pixels.div_ceil(JPEG_PIXELS_PER_BYTE), pixels, edge, source }
    }
}

/// An image `long_edge` long (never larger than its photo, which is `pw` by `ph`): its pixels and longest side.
fn image_footprint(long_edge: u32, pw: u32, ph: u32) -> (u64, u64) {
    let longest = pw.max(ph);
    if pw == 0 || ph == 0 {
        // (a photo of no known size, or of one side only: counted square)
        let edge = u64::from(long_edge);
        return (edge.saturating_mul(edge), edge);
    }
    let k = (f64::from(long_edge) / f64::from(longest)).min(1.0);
    // (a float to integer conversion saturates, and takes NaN to nothing)
    let (w, h) = ((f64::from(pw) * k).ceil() as u64, (f64::from(ph) * k).ceil() as u64);
    (w.saturating_mul(h), w.max(h))
}

/// What a gallery holds at its peak: its `pages` (bytes), every encoded image, and the one render being made (the
/// largest of them, from the largest photo).
fn gallery_need(pages: u64, feet: impl Iterator<Item = Footprint>) -> u64 {
    let (encoded, pixels, edge, source) =
        feet.fold((0u64, 0u64, 0u64, 0u64), |(e, p, d, s), f| (e.saturating_add(f.encoded), p.max(f.pixels), d.max(f.edge), s.max(f.source)));
    pages.saturating_add(encoded).saturating_add(crate::creations::render_transient_from(pixels, edge, source, crate::export::OutputDepth::U8))
}

/// A web export, upload or Immich share set up from the session ([`prepare`]); [`WebJob::run`]
/// renders and writes / uploads without the session, so the UI runs it on a worker thread.
pub struct WebJob {
    target: Target,
    pages: Vec<(String, Vec<u8>)>,
    images: Vec<ImageJob>,
    photos: usize,
    /// What the job is counted for in the shared memory pool, until it is dropped.
    _claim: crate::job_memory::Claim,
}

/// The pages of the site for `ids` and its images, ready to render.
fn prepare_site(s: &mut Session, g: &GallerySettings, ids: &[PhotoId], c: &str) -> Result<(Vec<(String, Vec<u8>)>, Vec<ImageJob>)> {
    let site = build(s, g, ids).map_err(|e| bad(c, e))?;
    let pages: Vec<(String, Vec<u8>)> = site.files.into_iter().map(|f| (f.path, f.bytes)).collect();
    let mut images = Vec::with_capacity(site.images.len());
    for (seq, r) in site.images.iter().enumerate() {
        let id = ids.get(r.photo).copied().ok_or_else(|| bad(c, "internal: image for an unknown photo"))?;
        let o = image_options(g, r.long_edge, r.large);
        let name = s.catalog.photo(id).map_or_else(|| r.path.clone(), |p| p.file_name.clone());
        // a video clip shows as its poster frame (the page's image), not a movie under the image's name
        let work = crate::export::prepare_still(s, id, &o, seq).map_err(|e| bad(c, crate::export::per_file(&name, &e)))?;
        let created = s.catalog.photo(id).map(|p| p.captured.clone().unwrap_or_else(|| p.imported.clone())).unwrap_or_default();
        // a year or a month alone (`1983-04`) is sent as the start of its period, a time the server reads
        let created = lcc_catalog::dates::capture_start(&created).into_owned();
        let (pw, ph) = s.catalog.photo(id).map_or((0, 0), |p| (p.width, p.height));
        let foot = Footprint::of(r.long_edge, pw, ph);
        let created = if created.len() == 19 { format!("{created}.000Z") } else { created };
        images.push(ImageJob { path: r.path.clone(), name, large: r.large, created, work, foot });
    }
    Ok((pages, images))
}

/// The Immich account `account` (or the only connected one).
fn immich_account(s: &mut Session, p: &Value, c: &str) -> Result<String> {
    let accs = s.immich_accounts().map_err(|e| bad(c, e))?;
    match str_param(p, "account") {
        Some(id) => accs.get(id).map(|a| a.id.clone()).ok_or_else(|| bad(c, format!("no connected account `{id}`"))),
        None => match accs.immich.as_slice() {
            [one] => Ok(one.id.clone()),
            [] => Err(bad(c, "no Immich account is connected (immich.connect)")),
            _ => Err(bad(c, "several accounts are connected: give `account`")),
        },
    }
}

/// `expiresDays` (1…3650) → an ISO 8601 UTC time that many days from now.
fn expiry(p: &Value, c: &str) -> Result<Option<String>> {
    match p.get("expiresDays") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let d = v.as_u64().filter(|d| (1..=3650).contains(d)).ok_or_else(|| bad(c, "`expiresDays` must be 1…3650"))?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|x| x.as_secs() as i64).unwrap_or(0);
            Ok(Some(format!("{}.000Z", lcc_catalog::dates::civil(now.saturating_add(d as i64 * 86_400)))))
        }
    }
}

fn flag(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}

/// Set up `web.export`, `web.upload` or `web.shareImmich` (command id `c`) from its params.
pub fn prepare(s: &mut Session, c: &str, p: &Value) -> Result<WebJob> {
    let g = settings_param(s, p, c)?;
    let target = match c {
        "web.export" => {
            let dir = str_param(p, "dir").map(str::trim).filter(|d| !d.is_empty()).ok_or_else(|| bad(c, "missing `dir`"))?.to_string();
            Target::Folder { dir }
        }
        "web.upload" => {
            let server = server_param(s, p, c)?;
            let auth = server_auth(s, &server, str_param(p, "password"), c)?;
            Target::Sftp { server, auth }
        }
        "web.shareImmich" => {
            let account = immich_account(s, p, c)?;
            let album = str_param(p, "album")
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string)
                .or_else(|| [&g.site.collection_title, &g.site.title].into_iter().map(|t| t.trim()).find(|t| !t.is_empty()).map(str::to_string))
                .unwrap_or_else(|| "Shared photos".into());
            let options = lcc_immich::share::ShareOptions {
                expires_at: expiry(p, c)?,
                password: str_param(p, "password").map(str::to_string).filter(|x| !x.is_empty()),
                allow_download: flag(p, "allowDownload", true),
                show_metadata: flag(p, "showMetadata", true),
                description: Some(g.site.description.clone()).filter(|d| !d.trim().is_empty()),
            };
            let (_, client) = s.immich_client(&account).map_err(|e| bad(c, e.to_string()))?;
            Target::Immich { client: Box::new(client), album, options }
        }
        _ => return Err(bad(c, "not a web output command")),
    };
    let ids = photo_ids(s, p)?;
    let (pages, mut images) = prepare_site(s, &g, &ids, c)?;
    match &target {
        Target::Folder { dir } => {
            for rel in pages.iter().map(|x| &x.0).chain(images.iter().map(|x| &x.path)) {
                let path = std::path::Path::new(dir).join(rel).to_string_lossy().to_string();
                s.check_write_target(&path).map_err(|e| bad(c, e))?;
            }
        }
        // Immich gets the large images only: the shared album is the gallery
        Target::Immich { .. } => {
            images.retain(|x| x.large);
            if images.is_empty() {
                return Err(bad(c, "no photos to share"));
            }
        }
        Target::Sftp { .. } => {}
    }
    let claim = crate::job_memory::claim_here(
        s.job_memory_override,
        gallery_need(pages.iter().map(|(_, b)| b.len() as u64).fold(0, u64::saturating_add), images.iter().map(|i| i.foot)),
        "web gallery",
    )
    .map_err(|r| crate::creations::PrepareError::Refusal(r).into_engine("this gallery", "choose fewer photos or a smaller image size"))?;
    Ok(WebJob { target, pages, images, photos: ids.len(), _claim: claim })
}

/// The device id Immich records for photos the app shares.
const SHARE_DEVICE: &str = "desktop-share";

impl WebJob {
    /// Take the privacy decisions of every image again, from the session as it is as the run starts
    /// ([`crate::export::refresh_privacy_all`]). The gallery's pages were written at [`prepare`] and are not made
    /// again; the images are rendered later on a worker, which has no session.
    pub fn refresh_privacy(&mut self, s: &Session) {
        crate::export::refresh_privacy_all(self.images.iter_mut().map(|im| &mut im.work), s);
    }

    /// Steps [`Self::run`] reports progress over (images to render, plus one for writing / sending).
    pub fn steps(&self) -> usize {
        self.images.len().saturating_add(1)
    }

    /// Render the images, then write, upload or share; `progress(done, total)` returning false
    /// cancels. The result is the command's.
    pub fn run(self, progress: &mut dyn FnMut(usize, usize) -> bool) -> std::result::Result<Value, String> {
        let total = self.steps();
        let WebJob { target, pages, images, photos, _claim } = self;
        // a server that can't take the upload says so now, not after every image has been rendered
        if let Target::Sftp { server, auth } = &target {
            sftp::check(server, auth.clone())?;
        }
        let mut rendered: Vec<(String, Vec<u8>, String)> = Vec::with_capacity(images.len());
        // what the renders reported without failing, once per photo (its thumbnail and large image say the same)
        let mut warnings = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for (k, im) in images.into_iter().enumerate() {
            if !progress(k, total) {
                return Err("web gallery cancelled".into());
            }
            let photo = im.work.photo;
            let e = im.work.run().map_err(|e| crate::export::per_file(&im.name, &e))?;
            for w in &e.warnings {
                let line = super::publish::named_warning(&e.file_name, w);
                if seen.insert((photo, line.clone())) {
                    warnings.push(line);
                }
            }
            let file = e.into_contents().map_err(|e| crate::export::per_file(&im.name, &e))?;
            rendered.push((im.path, file, im.created));
        }
        progress(total.saturating_sub(1), total);
        let mut v = match target {
            Target::Folder { dir } => {
                let mut bytes = 0usize;
                let mut files = 0usize;
                for (rel, data) in pages.iter().map(|(a, b)| (a, b)).chain(rendered.iter().map(|(a, b, _)| (a, b))) {
                    let path = std::path::Path::new(&dir).join(rel).to_string_lossy().to_string();
                    crate::export::write_file(&path, data)?;
                    bytes = bytes.saturating_add(data.len());
                    files += 1;
                }
                let index = std::path::Path::new(&dir).join("index.html").to_string_lossy().to_string();
                json!({"dir": dir, "index": index, "files": files, "photos": photos, "bytes": bytes})
            }
            Target::Sftp { server, auth } => {
                let files: Vec<(String, Vec<u8>)> = pages.into_iter().chain(rendered.into_iter().map(|(a, b, _)| (a, b))).collect();
                // the host key must already be pinned (web.hostKey / web.trustServer): never trusted on first use
                let done = sftp::upload(&server, auth, &files, &mut |_, _| true)?;
                json!({"server": server.name, "host": server.host, "path": server.path, "files": done.files, "bytes": done.bytes,
                    "photos": photos, "fingerprint": done.fingerprint})
            }
            Target::Immich { client, album, options } => {
                let items: Vec<lcc_immich::share::ShareItem> = rendered
                    .into_iter()
                    .map(|(path, bytes, created)| {
                        let file_name = path.rsplit('/').next().unwrap_or("photo.jpg").to_string();
                        lcc_immich::share::ShareItem { file_name, bytes, created }
                    })
                    .collect();
                let r =
                    lcc_immich::share::share_photos(&client, &album, SHARE_DEVICE, &items, &options, &mut |_, _| true).map_err(|e| e.to_string())?;
                json!({"album": album, "albumId": r.album_id, "linkId": r.link_id, "url": r.url, "uploaded": r.uploaded,
                    "duplicates": r.duplicates, "photos": photos, "expiresAt": options.expires_at, "password": options.password.is_some()})
            }
        };
        crate::export_warnings::put_warnings(&mut v, &warnings);
        progress(total, total);
        Ok(v)
    }
}

fn run_now(s: &mut Session, c: &str, p: &Value) -> Result<Value> {
    let mut job = prepare(s, c, p)?;
    job.refresh_privacy(s);
    job.run(&mut |_, _| true).map_err(|e| bad(c, e))
}

fn galleries_json(s: &Session) -> Value {
    let v: Vec<Value> = creations::creations_of(s, Some(CreationKind::Web))
        .into_iter()
        .map(|g| json!({"id": g.id.0, "name": g.name, "settings": GallerySettings::saved(&g.settings), "ids": g.photos.iter().map(|i| i.0).collect::<Vec<_>>()}))
        .collect();
    json!(v)
}

fn galleries(s: &mut Session, _: &Value) -> Result<Value> {
    migrate_galleries(s, "web.galleries")?;
    Ok(galleries_json(s))
}

fn servers_json(st: &WebStore) -> Value {
    json!(st.servers)
}

fn save_gallery(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.saveGallery";
    let name = str_param(p, "name").map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(ID, "missing `name`"))?.to_string();
    let mut settings = settings_param(s, p, ID)?;
    migrate_galleries(s, ID)?;
    let ids: Option<Vec<PhotoId>> =
        if super::names_photos(p) { Some(s.targets(p)?.into_iter().filter(|i| s.catalog.photo(*i).is_some()).collect()) } else { None };
    let held = creations::find_creation(s, CreationKind::Web, &name);
    // a script's own settings saved over a gallery keep its text-code rules unless they say otherwise (those taken
    // from a `gallery` come with that one's)
    let from_a_gallery = p.get("gallery").is_some_and(|v| !v.is_null());
    let says = p.get("settings").is_some_and(|v| v.get("textCodes").is_some());
    if let Some(g) = &held
        && !from_a_gallery
        && !says
    {
        settings.text_codes = GallerySettings::saved(&g.settings).text_codes;
    }
    let settings = serde_json::to_value(&settings).map_err(|e| bad(ID, e.to_string()))?;
    match held {
        Some(g) => creations::update_settings(s, g.id, CreationKind::Web, settings, ids)?,
        None => {
            creations::save_settings(s, CreationKind::Web, &name, settings, ids.unwrap_or_default())?;
        }
    }
    Ok(galleries_json(s))
}

fn delete_gallery(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.deleteGallery";
    let name = str_param(p, "name").ok_or_else(|| bad(ID, "missing `name`"))?;
    migrate_galleries(s, ID)?;
    let g = creations::find_creation(s, CreationKind::Web, name).ok_or_else(|| bad(ID, format!("no saved web gallery `{name}`")))?;
    s.commit("Delete Web Gallery", lcc_catalog::Op::RemoveAlbum { id: g.id })?;
    Ok(galleries_json(s))
}

fn save_server(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.saveServer";
    let server = server_param(s, p, ID)?;
    if server.name.trim().is_empty() || server.host.trim().is_empty() || server.user.trim().is_empty() {
        return Err(bad(ID, "an upload server needs `name`, `host` and `user`"));
    }
    if let Some(pw) = str_param(p, "password") {
        let store = s.secret_store().map_err(|e| bad(ID, e))?;
        store.set(&secret_key(&server), &Secret::new(pw)).map_err(|e| bad(ID, e.to_string()))?;
    }
    let mut st = load(s).map_err(|e| bad(ID, e))?;
    match st.servers.iter_mut().find(|x| x.name.eq_ignore_ascii_case(server.name.trim())) {
        Some(x) => {
            // re-saving the same host keeps its confirmed host key
            let mut server = server;
            if server.known_fingerprint.trim().is_empty() && server.host.trim() == x.host.trim() && server.port == x.port {
                server.known_fingerprint = std::mem::take(&mut x.known_fingerprint);
            }
            *x = server
        }
        None => st.servers.push(server),
    }
    save(s, &st).map_err(|e| bad(ID, e))?;
    Ok(servers_json(&st))
}

fn host_key(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.hostKey";
    let server = server_param(s, p, ID)?;
    let fp = sftp::host_key(&server).map_err(|e| bad(ID, e))?;
    let pinned = server.known_fingerprint.trim();
    Ok(json!({"host": server.host, "port": server.port, "fingerprint": fp, "pinned": pinned, "matches": !pinned.is_empty() && pinned == fp}))
}

fn trust_server(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.trustServer";
    let name = str_param(p, "name").ok_or_else(|| bad(ID, "missing `name`"))?;
    let fp = str_param(p, "fingerprint").map(|f| f.trim().to_string()).unwrap_or_default();
    if !fp.starts_with("SHA256:") {
        return Err(bad(ID, "`fingerprint` must be the SHA256:… fingerprint web.hostKey showed"));
    }
    let mut st = load(s).map_err(|e| bad(ID, e))?;
    let x = st.servers.iter_mut().find(|x| x.name.eq_ignore_ascii_case(name.trim())).ok_or_else(|| bad(ID, format!("no upload server `{name}`")))?;
    x.known_fingerprint = fp;
    save(s, &st).map_err(|e| bad(ID, e))?;
    Ok(servers_json(&st))
}

fn delete_server(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "web.deleteServer";
    let name = str_param(p, "name").ok_or_else(|| bad(ID, "missing `name`"))?;
    let mut st = load(s).map_err(|e| bad(ID, e))?;
    let Some(pos) = st.servers.iter().position(|x| x.name.eq_ignore_ascii_case(name.trim())) else {
        return Err(bad(ID, format!("no upload server `{name}`")));
    };
    let gone = st.servers.remove(pos);
    if let Ok(store) = s.secret_store() {
        let _ = store.delete(&secret_key(&gone));
    }
    save(s, &st).map_err(|e| bad(ID, e))?;
    Ok(servers_json(&st))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "web.preview", "Preview Web Gallery", [], None,
            "{settings?: partial web gallery settings {template: grid|square|track|single, site: {title, collectionTitle, description, contact, link}, palette: {background, text, detailText, cell, cellHover, border, accent}, appearance: {columns, thumbSize, cellNumbers, photoBorders, borderWidth, imagePageSize, thumbCaptions}, imageInfo: {title, caption} (text codes as on printed pages: {title} {caption} {filename} {date} {date:%Y} {camera} {lens} {exposure} {keywords} {location} {city} {seq} and more), textCodes: 2 (the default) | 1 (the rules of galleries saved before, which a saved one keeps), output: {largeSize, quality, metadata: all|copyrightOnly, watermark, sharpen}}, gallery?: saved gallery name, ids?: photo ids (default: the selection, or every visible photo)} → {settings, photos, files: [{path, bytes, text}], images: [{path, photo, longEdge}]}; renders nothing",
            always, preview),
        cmd!(query "web.export", "Export Web Gallery", [], None,
            "{dir, settings?, gallery?, ids?}: writes index.html, content/, assets/ and the rendered images/ into dir → {dir, index, files, photos, bytes, warnings?: [text] (what an image's render left out without failing)}",
            always, |s, p| run_now(s, "web.export", p)),
        cmd!(query "web.upload", "Upload Web Gallery", [], None,
            "{server: saved server name | {host, port?, user, path, keyFile?, knownFingerprint?}, password?, settings?, gallery?, ids?}: renders the gallery and uploads it over SFTP (the host key must be pinned first: web.hostKey shows it, web.trustServer or knownFingerprint pins it; an unpinned or changed key refuses before logging in) → {host, path, files, bytes, photos, fingerprint, warnings?}",
            always, |s, p| run_now(s, "web.upload", p)),
        cmd!(query "web.shareImmich", "Share via Immich", [], None,
            "{account?: connected Immich account (default: the only one), album?: album name (default: the collection or site title), expiresDays?: 1…3650, password?, allowDownload?: true, showMetadata?: true, settings?, gallery?, ids?}: renders the gallery's large images, uploads them to a new Immich album and creates a shared link (IMM-SHARELINK) → {album, albumId, url, uploaded, photos, expiresAt, warnings?}",
            always, |s, p| run_now(s, "web.shareImmich", p)),
        cmd!(query "web.galleries", "Saved Web Galleries", [], None, "{} → [{id, name, settings, ids}] (saved creations of kind web)", always, galleries),
        cmd!(
            "web.saveGallery",
            "Save Web Gallery",
            [],
            None,
            "{name, settings?, gallery?, ids?}: adds or replaces a saved gallery: a collection holding the settings and its photos (replaced only when ids are given) → galleries",
            always,
            save_gallery
        ),
        cmd!("web.deleteGallery", "Delete Web Gallery", [], None, "{name} → galleries", always, delete_gallery),
        cmd!(query "web.servers", "Web Upload Servers", [], None, "{} → [{name, host, port, user, path, keyFile, knownFingerprint}] (never a password)", always,
            |s, _| Ok(servers_json(&load(s).map_err(|e| bad("web.servers", e))?))),
        cmd!(query "web.saveServer", "Save Web Upload Server", [], None,
            "{server: {name, host, port?, user, path, keyFile?}, password?: kept in the keychain} → servers", always, save_server),
        cmd!(query "web.hostKey", "Show Upload Server Host Key", [], None,
            "{server: saved server name | {host, port?}}: connects without logging in → {host, port, fingerprint, pinned, matches}", always, host_key),
        cmd!(query "web.trustServer", "Trust Upload Server Host Key", [], None,
            "{name, fingerprint: SHA256:… as web.hostKey showed, confirmed by the user}: pins the saved server's host key → servers", always, trust_server),
        cmd!(query "web.deleteServer", "Delete Web Upload Server", [], None, "{name}: also forgets its keychain secret → servers", always, delete_server),
    ]
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use crate::Session;
    use crate::remote::MemorySecrets;

    /// The test's folder in Temp, removed when the test ends.
    fn temp_dir(tag: &str) -> lcc_testkit::TempDir {
        lcc_testkit::TempDir::new(&format!("lcc-web-{tag}"))
    }

    /// A demo session keeping its connections in a fresh folder. The folder comes first: bound
    /// first, it is dropped after the session.
    fn session(tag: &str) -> (lcc_testkit::TempDir, Session) {
        let dir = temp_dir(tag);
        let mut s = Session::with_demo();
        s.remote.connections_path = Some(dir.join("connections.json"));
        s.set_secret_store(Arc::new(MemorySecrets::default()));
        (dir, s)
    }

    /// A gallery takes its images' privacy choices again as its run starts (FX-243): with all metadata kept, a place
    /// marked private between `prepare` and the run leaves the position out of the large image.
    #[test]
    fn a_prepared_gallery_takes_the_privacy_choices_it_starts_with() {
        let (dir, mut s) = session("privacy");
        let id = s.visible().first().map(|i| i.0).unwrap();
        s.execute("photo.setMeta", &json!({"ids": [id], "gps": [48.8566, 2.3522]})).unwrap();
        let out = dir.join("site");
        let mut job = super::prepare(
            &mut s,
            "web.export",
            &json!({"dir": out.to_string_lossy(), "ids": [id], "settings": {"output": {"metadata": "all", "largeSize": 400}}}),
        )
        .unwrap();
        let positions =
            |job: &super::WebJob| job.images.iter().map(|im| im.work.render_metadata().is_some_and(|m| m.gps.is_some())).filter(|p| *p).count();
        assert_eq!(positions(&job), 1, "the thumbnail carries no metadata, the large image all of it");
        s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
        job.refresh_privacy(&s);
        assert_eq!(positions(&job), 0, "the private place's position is out");
    }

    /// An image is as large as its photo or the long edge asks, whichever is less: the sides at, one below and one
    /// above the photo's own.
    #[test]
    fn an_image_is_never_counted_larger_than_its_photo() {
        use super::image_footprint;
        assert_eq!(image_footprint(1600, 4000, 3000), (1600 * 1200, 1600), "scaled down, the aspect kept");
        assert_eq!(image_footprint(1600, 3000, 4000), (1200 * 1600, 1600), "a portrait the same");
        assert_eq!(image_footprint(1600, 1600, 1000), (1600 * 1000, 1600), "at the photo's own size");
        assert_eq!(image_footprint(1599, 1600, 1000), (1599 * 1000, 1599), "one below it (the short side rounds up)");
        assert_eq!(image_footprint(1601, 1600, 1000), (1600 * 1000, 1600), "one above it: not enlarged");
        assert_eq!(image_footprint(1600, 0, 0), (1600 * 1600, 1600), "a photo of no known size is counted square");
        assert_eq!(image_footprint(1600, 1000, 0), (1600 * 1600, 1600), "a photo with one side missing is no better known");
        assert_eq!(image_footprint(0, 4000, 3000), (0, 0), "an image of no size holds nothing");
    }

    #[test]
    fn a_gallery_is_counted_for_its_pages_its_images_and_one_render() {
        use super::{Footprint, gallery_need};
        let f = |encoded, pixels, edge, source| Footprint { encoded, pixels, edge, source };
        let render = |pixels, edge, source| crate::creations::render_transient_from(pixels, edge, source, crate::export::OutputDepth::U8);
        assert_eq!(gallery_need(0, std::iter::empty()), 0, "nothing to hold");
        // the images' bytes add up; the render is that of the largest image from the largest photo, not their sum
        let feet = [f(10, 1_000_000, 1000, 0), f(20, 400_000, 800, 45_000_000), f(30, 2_000_000, 1600, 0)];
        assert_eq!(gallery_need(5, feet.into_iter()), 5 + 60 + render(2_000_000, 1600, 45_000_000));
        assert_eq!(gallery_need(5, feet[..1].iter().copied()), 5 + 10 + render(1_000_000, 1000, 0));
        assert_eq!(gallery_need(u64::MAX, [f(u64::MAX, 1, 1, 0)].into_iter()), u64::MAX, "saturates");
        // an encoded image is counted at half a byte a pixel (rounded up), and a photo of no size is as large as its render
        let a = Footprint::of(1600, 4000, 3000);
        assert_eq!((a.pixels, a.encoded, a.source), (1600 * 1200, 1600 * 1200 / 2, 4000 * 3000));
        assert_eq!(Footprint::of(3, 1, 1).encoded, 1, "rounds up");
        let unknown = Footprint::of(1600, 0, 0);
        assert_eq!((unknown.pixels, unknown.source), (1600 * 1600, 1600 * 1600));
    }

    /// A gallery the computer cannot hold is refused as a resource limit, before anything is made or written.
    #[test]
    fn a_gallery_too_large_for_memory_is_refused_and_writes_nothing() {
        let (dir, mut s) = session("memory");
        let ids: Vec<u64> = s.visible().iter().take(2).map(|i| i.0).collect();
        let out = dir.join("site");
        s.job_memory_override = Some(1);
        let r = s.execute("web.export", &json!({"dir": out.to_string_lossy(), "ids": ids, "settings": {"output": {"largeSize": 400}}}));
        match r {
            Err(crate::EngineError::ResourceLimit { refusal, msg }) => {
                assert!(refusal.needed > 1 && refusal.granted == 1, "{refusal:?}");
                assert!(msg.contains("this gallery") && msg.contains("smaller image size"), "{msg}");
            }
            other => panic!("not a resource limit: {other:?}"),
        }
        assert!(!out.exists(), "nothing is written");
    }

    /// A photo that can't be rendered is named by its file name, not by the gallery's own name for the image.
    #[test]
    fn a_gallery_names_the_photo_whose_spot_is_too_large() {
        let (dir, mut s) = session("spot-names");
        let id = s.visible()[0];
        let mut d = (*s.develop_of(id).expect("develop")).clone();
        d.spots = vec![lcc_develop::Spot {
            points: vec![lcc_geom::Point::new(0.43, 0.57)],
            size: 0.05,
            source_offset: Some(lcc_geom::Point::new(0.2, 0.0)),
            ..Default::default()
        }];
        s.set_develop(id, d, "Heal").expect("set");
        let name = s.catalog.photo(id).expect("photo").file_name.clone();
        let out = dir.join("site");
        lcc_pipeline::spot_memory::hold_notices_for_test();
        lcc_pipeline::spot_memory::limit_for_test(Some(1));
        let refused = s.execute("web.export", &json!({"dir": out.to_string_lossy(), "ids": [id.0], "settings": {"output": {"largeSize": 400}}}));
        lcc_pipeline::spot_memory::limit_for_test(None);
        let e = refused.expect_err("the spot can't be healed").to_string();
        assert!(e.contains(&format!("{name}: ")) && e.contains("healing or fill spot"), "{e}");
        assert!(!e.contains("images/"), "{e}");
        assert!(!out.exists(), "nothing is written");
    }

    #[test]
    fn preview_lists_pages_and_saved_galleries_round_trip_without_secrets() {
        // preview lists pages and images for the visible photos
        {
            let (_dir, mut s) = session("preview");
            let n = s.visible().len();
            let v = s.execute("web.preview", &json!({"settings": {"template": "square", "site": {"title": "Demo <b>"}}})).unwrap();
            assert_eq!(v["photos"].as_array().unwrap().len(), n);
            assert_eq!(v["images"].as_array().unwrap().len(), n * 2);
            let index = v["files"].as_array().unwrap().iter().find(|f| f["path"] == "index.html").unwrap();
            assert!(index["text"].as_str().unwrap().contains("Demo &lt;b&gt;"));
            assert!(s.execute("web.preview", &json!({"settings": 3})).is_err());
            assert!(s.execute("web.preview", &json!({"gallery": "missing"})).is_err());
        }
        // saved galleries and servers round trip without secrets
        {
            let (dir, mut s) = session("saved");
            s.execute("web.saveGallery", &json!({"name": "Trip", "settings": {"site": {"title": "Trip"}}})).unwrap();
            let g = s.execute("web.galleries", &json!({})).unwrap();
            assert_eq!(g[0]["settings"]["site"]["title"], "Trip");
            let v = s.execute("web.preview", &json!({"gallery": "trip", "settings": {"template": "track"}})).unwrap();
            assert_eq!(v["settings"]["site"]["title"], "Trip");
            assert_eq!(v["settings"]["template"], "track");
            s.execute(
                "web.saveServer",
                &json!({"server": {"name": "Home", "host": "example.org", "user": "ann", "path": "/www"}, "password": "hunter2"}),
            )
            .unwrap();
            let file = std::fs::read_to_string(dir.join("web.json")).unwrap();
            assert!(file.contains("example.org") && !file.contains("hunter2"));
            assert!(!s.execute("web.servers", &json!({})).unwrap().to_string().contains("hunter2"));
            s.execute("web.deleteServer", &json!({"name": "home"})).unwrap();
            s.execute("web.deleteGallery", &json!({"name": "Trip"})).unwrap();
            assert!(s.execute("web.deleteGallery", &json!({"name": "Trip"})).is_err());
            assert!(s.execute("web.saveServer", &json!({"server": {"name": "x"}})).is_err());
        }
    }

    /// What an image's render left out without failing (here Lens Blur with no depth model) is in the result, once
    /// per photo, not once for each size of it.
    #[test]
    fn a_web_export_reports_what_a_render_left_out() {
        let (dir, mut s) = session("warnings");
        let id = s.visible()[0];
        let p = json!({"dir": dir.join("site").to_string_lossy(), "ids": [id.0], "settings": {"output": {"largeSize": 400}, "appearance": {"thumbSize": 100}}});
        let v = s.execute("web.export", &p).unwrap();
        assert!(v.get("warnings").is_none(), "{v}");
        s.selection = crate::Selection::single(id);
        s.execute("lensBlur.set", &json!({"amount": 60})).unwrap();
        let v = s.execute("web.export", &p).unwrap();
        let warnings = v["warnings"].as_array().unwrap();
        assert_eq!(warnings.len(), 1, "{v}");
        assert!(warnings[0].as_str().unwrap().contains(lcc_pipeline::lens_blur::NO_MODEL_WARNING), "{v}");
    }

    #[test]
    fn export_writes_a_complete_site_also_off_the_session() {
        // export writes a complete site
        {
            let (dir, mut s) = session("export");
            let ids: Vec<u64> = s.visible().iter().take(2).map(|i| i.0).collect();
            let out = dir.join("site");
            let v = s
                .execute(
                    "web.export",
                    &json!({"dir": out.to_string_lossy(), "ids": ids, "settings": {"output": {"largeSize": 400, "watermark": "© me"}, "appearance": {"thumbSize": 100}}}),
                )
                .unwrap();
            assert_eq!(v["photos"], 2);
            for f in ["index.html", "assets/gallery.css", "assets/gallery.js", "content/0002.html", "images/large/0001.jpg", "images/thumb/0002.jpg"]
            {
                assert!(out.join(f).is_file(), "{f}");
            }
            let jpg = std::fs::read(out.join("images/large/0001.jpg")).unwrap();
            assert_eq!(&jpg[..2], &[0xff, 0xd8]);
            assert!(s.execute("web.export", &json!({})).is_err());
        }
        // prepared export runs off the session and share needs an account
        {
            let (dir, mut s) = session("prepared");
            let ids: Vec<u64> = s.visible().iter().take(1).map(|i| i.0).collect();
            let out = dir.join("site");
            let job = super::prepare(&mut s, "web.export", &json!({"dir": out.to_string_lossy(), "ids": ids})).unwrap();
            assert_eq!(job.steps(), 3, "thumbnail + large + write");
            let mut seen = Vec::new();
            let v = std::thread::spawn(move || {
                job.run(&mut |d, _| {
                    seen.push(d);
                    true
                })
            })
            .join()
            .unwrap()
            .unwrap();
            assert_eq!(v["photos"], 1);
            assert!(out.join("index.html").is_file());
            let job = super::prepare(&mut s, "web.export", &json!({"dir": out.to_string_lossy(), "ids": ids})).unwrap();
            assert!(job.run(&mut |_, _| false).is_err(), "cancelled");
            let r = s.execute("web.shareImmich", &json!({"ids": ids}));
            assert!(r.unwrap_err().to_string().contains("no Immich account"));
            assert!(s.execute("web.shareImmich", &json!({"ids": ids, "expiresDays": 0})).is_err());
            assert!(super::prepare(&mut s, "web.nope", &json!({})).is_err());
        }
    }

    /// A gallery's images carry the metadata export's own policy gives their setting (FX-241): thumbnails none, large
    /// images everything under "All", and under "Copyright only" the copyright alone with the location removed.
    #[test]
    fn gallery_images_follow_the_export_metadata_policy() {
        use lcc_webgallery::{GallerySettings, MetadataMode};
        let (_dir, mut s) = session("metadata-policy");
        let id = s.visible()[0];
        let mut meta = s.catalog.photo(id).unwrap().meta.clone();
        meta.copyright = "GalleryCopyright".into();
        meta.title = "GalleryTitle".into();
        meta.gps = Some((48.8566, 2.3522));
        meta.city = "GalleryCity".into();
        s.catalog.apply(lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).unwrap();
        let photo = s.catalog.photo(id).unwrap().clone();
        for mode in [MetadataMode::All, MetadataMode::CopyrightOnly] {
            let mut g = GallerySettings::default();
            g.output.metadata = mode;
            let all = mode == MetadataMode::All;
            // thumbnails carry none, whatever the setting
            let thumb = crate::export::export_metadata(&photo, &s.catalog, &super::image_options(&g, 100, false));
            assert!(thumb.is_none(), "{mode:?}: a thumbnail carries metadata");
            let large = crate::export::export_metadata(&photo, &s.catalog, &super::image_options(&g, 400, true)).expect("the large image's metadata");
            assert_eq!(large.copyright.as_deref(), Some("GalleryCopyright"), "{mode:?}");
            assert_eq!(large.title.is_some(), all, "{mode:?}: the title");
            assert_eq!((large.gps.is_some(), large.city.is_some()), (all, all), "{mode:?}: the position and place");
        }
    }

    #[test]
    fn a_server_that_cannot_be_reached_fails_before_anything_renders() {
        let (_dir, mut s) = session("upload-first");
        let p = json!({"server": {"host": "127.0.0.1", "port": 1, "user": "u", "path": "g"}, "password": "x"});
        let job = super::prepare(&mut s, "web.upload", &p).unwrap();
        assert!(job.steps() > 1, "images to render");
        let mut asked = 0;
        let e = job
            .run(&mut |_, _| {
                asked += 1;
                true
            })
            .unwrap_err();
        assert!(e.contains("cannot connect"), "{e}");
        assert_eq!(asked, 0, "rendering started");
        assert!(s.execute("web.upload", &json!({"server": {"host": "127.0.0.1", "user": "u"}})).is_err(), "no password");
    }

    /// A new gallery fills its captions by the current text codes; one saved before they were recorded keeps the
    /// results it had until it is switched over.
    #[test]
    fn a_gallery_saved_before_keeps_its_captions() {
        let (dir, mut s) = session("codes");
        let id = s.visible().first().map(|i| i.0).unwrap();
        s.execute("photo.setMeta", &json!({"ids": [id], "title": "Pier"})).unwrap();
        let captions = json!({"imageInfo": {"title": "{title}{nope}", "caption": "{filename:x}"}, "output": {"largeSize": 400}});
        std::fs::write(dir.join("web.json"), json!({"galleries": [{"name": "Old", "settings": captions, "ids": [id]}]}).to_string()).unwrap();
        // listing the galleries moves the old ones into the catalog
        s.execute("web.galleries", &json!({})).unwrap();
        let page = |s: &mut Session, p: serde_json::Value| {
            let v = s.execute("web.preview", &p).unwrap();
            let index = v["files"].as_array().unwrap().iter().find(|f| f["path"] == "index.html").unwrap();
            (v["settings"]["textCodes"].clone(), index["text"].as_str().unwrap().to_string())
        };
        let (codes, old) = page(&mut s, json!({"gallery": "Old"}));
        assert_eq!(codes, 1);
        assert!(old.contains("Pier") && !old.contains("{nope}"), "an unknown code was blank: {old}");
        let (codes, switched) = page(&mut s, json!({"gallery": "Old", "settings": {"textCodes": 2}}));
        assert_eq!(codes, 2);
        assert!(switched.contains("Pier{nope}"), "{switched}");
        let (codes, new) = page(&mut s, json!({"ids": [id], "settings": captions}));
        assert_eq!(codes, 2);
        assert!(new.contains("Pier{nope}"), "{new}");
        // saving a gallery again keeps what it was saved with, also with a script's own settings
        let codes_of = |s: &mut Session, name: &str| {
            let all = s.execute("web.galleries", &json!({})).unwrap();
            all.as_array().unwrap().iter().find(|g| g["name"] == name).unwrap()["settings"]["textCodes"].clone()
        };
        s.execute("web.saveGallery", &json!({"name": "Old", "gallery": "Old"})).unwrap();
        assert_eq!(codes_of(&mut s, "Old"), 1);
        s.execute("web.saveGallery", &json!({"name": "Old", "settings": captions})).unwrap();
        assert_eq!(codes_of(&mut s, "Old"), 1);
        s.execute("web.saveGallery", &json!({"name": "New", "settings": captions})).unwrap();
        assert_eq!(codes_of(&mut s, "New"), 2);
        s.execute("web.saveGallery", &json!({"name": "Old", "settings": {"textCodes": 2}})).unwrap();
        assert_eq!(codes_of(&mut s, "Old"), 2);
        // a new gallery numbers its photos and says nothing of a private place
        let placed = json!({"ids": [id], "settings": {"imageInfo": {"title": "n{seq}", "caption": "in {city}."}}});
        s.execute("photo.setMeta", &json!({"ids": [id], "gps": [48.8566, 2.3522], "city": "Paris"})).unwrap();
        let (_, open) = page(&mut s, placed.clone());
        assert!(open.contains("n001") && open.contains("in Paris."), "{open}");
        s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
        let (_, private) = page(&mut s, placed);
        assert!(private.contains("in .") && !private.contains("Paris"), "{private}");
    }

    #[test]
    fn galleries_are_catalog_creations_and_old_ones_move_in() {
        let (dir, mut s) = session("migrate");
        let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
        let old = json!({"galleries": [{"name": "Old", "settings": {"site": {"title": "Old"}}, "ids": ids}], "servers": [{"name": "Home", "host": "example.org", "user": "ann", "path": "/www"}]});
        std::fs::write(dir.join("web.json"), old.to_string()).unwrap();
        let g = s.execute("web.galleries", &json!({})).unwrap();
        assert_eq!(g[0]["name"], "Old");
        assert_eq!(g[0]["ids"].as_array().unwrap().len(), 2);
        let id = g[0]["id"].as_u64().unwrap();
        let a = s.catalog.album(lcc_catalog::AlbumId(id)).unwrap();
        assert_eq!(a.creation.as_ref().unwrap().kind, "web");
        // moved: the file keeps the server only, a second call adds nothing
        let file = std::fs::read_to_string(dir.join("web.json")).unwrap();
        assert!(!file.contains("\"Old\"") && file.contains("example.org"), "{file}");
        assert_eq!(s.execute("web.galleries", &json!({})).unwrap().as_array().unwrap().len(), 1);
        // a saved gallery's photos are the gallery's
        let v = s.execute("web.preview", &json!({"gallery": id})).unwrap();
        assert_eq!(v["photos"].as_array().map(Vec::len), Some(2));
        assert_eq!(v["settings"]["site"]["title"], "Old");
        s.execute("web.deleteGallery", &json!({"name": "old"})).unwrap();
        assert!(s.catalog.album(lcc_catalog::AlbumId(id)).is_none());
    }
}
