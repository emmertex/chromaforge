//! Things the user must be told once, as data: the UI words them in the user's language
//! (`panels::notices` in the egui front end) and the CLI prints [`Notice::english`] on stderr.
//! Every notice is also logged in English as it is queued ([`crate::Session::notify`]): that
//! log line is all the MCP server shows, since it never takes the queue (bounded at 64).

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

/// An AI model the app carries on without when it can't be loaded, so nothing else would say
/// so ([`Notice::ModelRefused`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusedModel {
    /// Subject and Background masks fall back to the built-in method.
    Subject,
    /// Depth Range masks select nothing; Lens Blur estimates depth from the subject.
    Depth,
    /// Sky and Landscape selections fall back to the photo analysis.
    Scene,
    /// AI search and what is built on its index stop working.
    Search,
}

/// The latest failure to load one model, written by whichever thread loads it. The user is told
/// once: again only for another reason or folder, or after the model has loaded in between.
#[derive(Clone, Debug, Default)]
pub(crate) struct Refusal(Arc<Mutex<Option<Refused>>>);

#[derive(Debug)]
struct Refused {
    model: RefusedModel,
    why: String,
    folder: String,
    told: bool,
}

impl Refusal {
    pub(crate) fn set(&self, model: RefusedModel, why: &str, folder: &Path) {
        let folder = folder.display().to_string();
        let why = why.replace(&format!("{folder}{}", std::path::MAIN_SEPARATOR), "");
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|r| r.why == why && r.folder == folder) {
            return;
        }
        let new = Refused { model, why, folder, told: false };
        log::warn!("{}", new.notice().english());
        *slot = Some(new);
    }

    /// The model loaded, or is no longer the one in use.
    pub(crate) fn clear(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Why the model in use doesn't load (`None`: it does, or nothing has tried).
    pub(crate) fn why(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|r| r.why.clone())
    }

    /// The notice not handed out yet.
    pub(crate) fn take_untold(&self) -> Option<Notice> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let r = slot.as_mut().filter(|r| !r.told)?;
        r.told = true;
        Some(r.notice())
    }
}

impl Refused {
    fn notice(&self) -> Notice {
        Notice::ModelRefused { model: self.model, why: self.why.clone(), folder: self.folder.clone() }
    }
}

/// One thing to tell the user ([`crate::Session::take_notices`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// A library settings file (`file`) was damaged: it was moved aside as `kept` and the
    /// defaults of a new library stand in.
    SettingsSetAside { file: String, kept: String },
    /// A library settings file (`file`) exists but couldn't be read: the defaults stand in for
    /// now and the file is not overwritten.
    SettingsUnreadable { file: String, reason: String },
    /// Changes from the device `device` are stamped about `minutes` minutes in the future: they
    /// are held back (not lost) until this device's clock catches up, so its clock is wrong.
    SyncHeldFuture { device: String, minutes: u64 },
    /// The files of an installed AI model in `folder` were refused or couldn't be loaded (`why`).
    ModelRefused { model: RefusedModel, why: String, folder: String },
    /// A healing or fill spot is too large for this computer's memory: renders on screen leave it out, and a picture to be
    /// written fails. `photos`: the file names of the photos concerned, as far as they are known.
    SpotTooLarge { photos: Option<String> },
}

impl Notice {
    /// The notice in English, for the log and the command line.
    pub fn english(&self) -> String {
        match self {
            Notice::SettingsSetAside { file, kept } => {
                format!("{file} was damaged. It was moved aside as {kept}, and the settings of a new library are used.")
            }
            Notice::SettingsUnreadable { file, reason } => {
                format!("{file} couldn't be read ({reason}). The settings of a new library are used for now, and the file is not overwritten.")
            }
            Notice::SyncHeldFuture { device, minutes } => format!(
                "Changes from {device} are dated {minutes} minutes in the future, so they are held back until then. Set the clock on {device} to the right time."
            ),
            Notice::SpotTooLarge { photos } => {
                let on = photos.as_ref().map(|p| format!(" on {p}")).unwrap_or_default();
                format!(
                    "A healing or fill spot{on} is too large for this computer's memory, so it is left out of the picture on screen, and the picture can't be exported or printed with your edits. Make the spot smaller, or split it into several smaller ones."
                )
            }
            Notice::ModelRefused { model, why, folder } => match model {
                RefusedModel::Subject => format!(
                    "The Subject model couldn't be loaded ({why}), so Subject and Background masks use the simpler built-in method. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models."
                ),
                RefusedModel::Depth => format!(
                    "The depth model couldn't be loaded ({why}), so Depth Range masks select nothing and Lens Blur estimates depth from the subject. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models."
                ),
                RefusedModel::Scene => format!(
                    "The sky and landscape model couldn't be loaded ({why}), so those masks use the built-in photo analysis. If its files are damaged, delete {folder} and download the model again in Settings ▸ AI Models."
                ),
                RefusedModel::Search => format!(
                    "The search model in {folder} couldn't be loaded ({why}), so AI search and the features that use it don't work. If its files are damaged, remove the model in Settings ▸ AI Models and download it again."
                ),
            },
        }
    }
}

impl crate::Session {
    /// Notices not handed out yet (each is handed out once).
    pub fn take_notices(&mut self) -> Vec<Notice> {
        self.take_notices_holding_spots(false)
    }

    /// [`Self::take_notices`] for a front end that shows one spot window at a time: with `hold` (one is still up), the
    /// spots left out since are not taken, and are handed out together by a later call.
    pub fn take_notices_holding_spots(&mut self, hold: bool) -> Vec<Notice> {
        let mut out = std::mem::take(&mut self.notices);
        // (models are loaded on render and job threads, which have no session to tell)
        let models = [&self.segmenter.subject.refusal, &self.segmenter.depth.refusal, &self.segmenter.scene.refusal, &self.ml.refusal];
        out.extend(models.into_iter().filter_map(Refusal::take_untold));
        if !hold && let Some(photos) = lcc_pipeline::spot_memory::take_notice() {
            let n = self.spot_notice(&photos);
            log::warn!("{}", n.english());
            out.push(n);
        }
        out
    }

    /// The notice for spots left out of the photos `photos` (their ids).
    fn spot_notice(&self, photos: &[u64]) -> Notice {
        // (more names than this would not be read)
        const NAMED: usize = 3;
        let names: Vec<&str> = photos.iter().filter_map(|id| self.catalog.photo(lcc_catalog::PhotoId(*id))).map(|p| p.file_name.as_str()).collect();
        let more = if names.len() > NAMED { ", …" } else { "" };
        let photos = names.get(..names.len().min(NAMED)).filter(|n| !n.is_empty()).map(|n| format!("{}{more}", n.join(", ")));
        Notice::SpotTooLarge { photos }
    }

    /// Queues a notice for the user (an equal one still waiting is not repeated).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn notify(&mut self, n: Notice) {
        log::warn!("{}", n.english());
        if !self.notices.contains(&n) && self.notices.len() < 64 {
            self.notices.push(n);
        }
    }
}
