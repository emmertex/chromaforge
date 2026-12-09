//! MIDI controller input (Windows and macOS; see `docs/midi.md` and `docs/control-surfaces.md` →
//! MIDI controllers). MIDI ports are exclusive on Windows, so the app opens only the ports it is
//! asked to: the ones a `midi.toml` names, and the ones Settings ▸ Controls uses as control
//! surfaces (`lcc_ui_egui::surface_midi`). A background thread keeps them open, re-scanning every
//! few seconds so a controller plugged in later is picked up, and lists every port it finds for
//! Settings ▸ Controls. A message the map binds goes to the UI thread as the map's action; any
//! other message from a port the surface uses goes there raw, for the surface engine.
//! Failing to open MIDI at all just means no controller: it never stops the app.

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, PoisonError, RwLock};

use lcc_engine::midi::{Action, Map};
use lcc_ui_egui::surface_midi::MidiPorts;

/// Raw messages for the surface engine: (port, bytes).
pub type Raw = Receiver<(String, Vec<u8>)>;

/// Re-reads the map file and swaps it in; the message says what happened.
pub type Reload = Box<dyn FnMut() -> Result<String, String>>;

/// The map the port thread is using now.
type Shared = Arc<RwLock<Arc<Map>>>;

/// Where the user's map lives: `$<PREFIX>_MIDI_MAP`, else `midi.toml` in the config folder.
fn map_path() -> Option<PathBuf> {
    lcc_brand::env_os("MIDI_MAP")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| lcc_engine::config::config_dir().map(|d| d.join("midi.toml")))
}

/// The map in `path`: `Ok(None)` when there is no file, an error saying what is wrong with it otherwise.
fn read_map(path: Option<PathBuf>) -> Result<Option<(Map, PathBuf)>, String> {
    let Some(path) = path else { return Ok(None) };
    // only a missing file means "no map"; a folder that cannot be inspected is an error, so a reload keeps the map in use
    if !path.try_exists().map_err(|e| format!("MIDI map {} could not be read: {e}", path.display()))? {
        return Ok(None);
    }
    let text = std::fs::read_to_string(&path).map_err(|e| format!("MIDI map {} could not be read: {e}", path.display()))?;
    let map = Map::from_toml(&text).map_err(|e| format!("MIDI map {} was not used: {e}", path.display()))?;
    Ok(Some((map, path)))
}

/// The map at startup: the user's file, or an empty map (MIDI off) without one or with a broken one,
/// plus a message for the user in that last case.
fn load_map() -> (Map, Option<String>) {
    match read_map(map_path()) {
        Ok(Some((map, path))) => {
            log::info!("MIDI map loaded from {} ({} bindings)", path.display(), map.len());
            (map, None)
        }
        Ok(None) => (Map::default(), None),
        Err(e) => (Map::default(), Some(format!("{e}. MIDI input is off."))),
    }
}

/// Re-read the map into `shared`. A file with a mistake leaves the map in use as it was.
fn reload(path: Option<PathBuf>, shared: &Shared) -> Result<String, String> {
    let (map, said) = match read_map(path)? {
        Some((map, path)) => {
            let said = format!("MIDI map reloaded from {} ({} bindings)", path.display(), map.len());
            (map, said)
        }
        None => (Map::default(), "No MIDI map file: MIDI input is off".to_string()),
    };
    *shared.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(map);
    Ok(said)
}

/// Start MIDI input. Returns the map's actions to apply, a reload function for the `midi.reload`
/// command, a message to show the user if the map file at startup was unusable, and the surface's
/// raw messages with the ports it shares with the port thread.
pub fn start(ctx: egui::Context) -> (Receiver<Action>, Reload, Option<String>, Raw, MidiPorts) {
    let (map, problem) = load_map();
    let shared: Shared = Arc::new(RwLock::new(Arc::new(map)));
    let (tx, rx) = channel::<Action>();
    let (raw_tx, raw_rx) = channel::<(String, Vec<u8>)>();
    let ports = MidiPorts::default();
    spawn(ctx, tx, raw_tx, Arc::clone(&shared), ports.clone());
    (rx, Box::new(move || reload(map_path(), &shared)), problem, raw_rx, ports)
}

/// Does the port thread need `name` open: the map names it, or the surface uses it?
#[cfg(any(windows, target_os = "macos", test))]
fn wanted(map: &Map, surface: &std::collections::BTreeSet<String>, name: &str) -> bool {
    (!map.is_empty() && map.wants_input(name)) || surface.contains(name)
}

#[cfg(any(windows, target_os = "macos"))]
fn spawn(ctx: egui::Context, tx: std::sync::mpsc::Sender<Action>, raw: std::sync::mpsc::Sender<(String, Vec<u8>)>, shared: Shared, ports: MidiPorts) {
    use std::collections::{BTreeMap, BTreeSet, HashMap};
    use std::sync::mpsc::Sender;
    use std::time::Duration;

    use lcc_ui_egui::surface_midi::PortInfo;
    use midir::{MidiInput, MidiInputConnection};

    /// How often the port list is checked for hot-plugged devices and for the ports Settings ▸
    /// Controls wants.
    const RESCAN: Duration = Duration::from_secs(1);

    struct Senders {
        tx: Sender<Action>,
        raw: Sender<(String, Vec<u8>)>,
        ctx: egui::Context,
        shared: Shared,
        wanted: Arc<RwLock<BTreeSet<String>>>,
    }

    fn scan(s: &Senders, ports: &MidiPorts, open: &mut HashMap<String, MidiInputConnection<()>>, errors: &mut BTreeMap<String, String>) {
        let map = Arc::clone(&s.shared.read().unwrap_or_else(PoisonError::into_inner));
        let surface = s.wanted.read().unwrap_or_else(PoisonError::into_inner).clone();
        // ports no longer wanted close even when the probe below fails
        open.retain(|name, _| wanted(&map, &surface, name));
        let Ok(probe) = MidiInput::new(&format!("{} probe", lcc_brand::DISPLAY_NAME)) else { return };
        let names: Vec<String> = probe.ports().iter().filter_map(|p| probe.port_name(p).ok()).collect();
        // closing a vanished port frees its slot, so it can be opened again later
        open.retain(|name, _| names.contains(name));
        errors.retain(|name, _| names.contains(name) && wanted(&map, &surface, name));
        for name in names.iter().filter(|n| wanted(&map, &surface, n)) {
            if open.contains_key(name) {
                continue;
            }
            let Ok(input) = MidiInput::new(lcc_brand::DISPLAY_NAME) else { continue };
            let Some(port) = input.ports().into_iter().find(|p| input.port_name(p).is_ok_and(|n| n == *name)) else { continue };
            let (tx, raw, ctx, shared, wanted_now, port_name) =
                (s.tx.clone(), s.raw.clone(), s.ctx.clone(), Arc::clone(&s.shared), Arc::clone(&s.wanted), name.clone());
            let conn = input.connect(
                &port,
                "app-in",
                move |_stamp, bytes, _| {
                    log::debug!("MIDI {port_name}: {bytes:02X?}");
                    // the map in use now, so a reload takes effect without reopening the port; what
                    // the map binds is its, the rest goes to the surface when it uses this port
                    let map = Arc::clone(&shared.read().unwrap_or_else(PoisonError::into_inner));
                    let action = if map.wants_input(&port_name) { lcc_engine::midi::parse(bytes).and_then(|msg| map.action(msg)) } else { None };
                    let sent = match action {
                        Some(action) => tx.send(action).is_ok(),
                        None => {
                            wanted_now.read().unwrap_or_else(PoisonError::into_inner).contains(&port_name)
                                && bytes.len() <= 3
                                && raw.send((port_name.clone(), bytes.to_vec())).is_ok()
                        }
                    };
                    if sent {
                        ctx.request_repaint();
                    }
                },
                (),
            );
            match conn {
                Ok(c) => {
                    log::info!("MIDI input opened: {name}");
                    errors.remove(name);
                    open.insert(name.clone(), c);
                }
                Err(e) => {
                    log::warn!("MIDI input {name} could not be opened: {e}");
                    errors.insert(name.clone(), e.to_string());
                }
            }
        }
        let found: Vec<PortInfo> =
            names.iter().map(|n| PortInfo { name: n.clone(), open: open.contains_key(n), error: errors.get(n).cloned() }).collect();
        let mut shown = ports.found.write().unwrap_or_else(PoisonError::into_inner);
        if *shown != found {
            *shown = found;
            s.ctx.request_repaint();
        }
    }

    let s = Senders { tx, raw, ctx, shared, wanted: Arc::clone(&ports.wanted) };
    let spawned = std::thread::Builder::new().name("midi-input".into()).spawn(move || {
        let mut open = HashMap::new();
        let mut errors = BTreeMap::new();
        loop {
            scan(&s, &ports, &mut open, &mut errors);
            std::thread::sleep(RESCAN);
        }
    });
    if let Err(e) = spawned {
        log::warn!("MIDI input thread could not start: {e}");
    }
}

/// No MIDI backend on this platform yet (Linux's needs ALSA, a C library).
#[cfg(not(any(windows, target_os = "macos")))]
fn spawn(
    _ctx: egui::Context,
    _tx: std::sync::mpsc::Sender<Action>,
    _raw: std::sync::mpsc::Sender<(String, Vec<u8>)>,
    _shared: Shared,
    _ports: MidiPorts,
) {
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` as file `name` in a Temp folder of its own, removed when the test ends.
    fn write(name: &str, text: &str) -> lcc_testkit::TempFile {
        let file = lcc_testkit::TempFile::new(&format!("app-midi-test-{name}"), name);
        std::fs::write(&file, text).unwrap();
        file
    }

    fn shared() -> Shared {
        Arc::new(RwLock::new(Arc::new(Map::default())))
    }

    fn bindings(shared: &Shared) -> usize {
        shared.read().unwrap().len()
    }

    #[test]
    fn ports_are_opened_for_the_map_or_the_surface() {
        let none = std::collections::BTreeSet::new();
        let surface = std::collections::BTreeSet::from(["X-TOUCH MINI".to_string()]);
        let empty = Map::default();
        assert!(!wanted(&empty, &none, "X-TOUCH MINI"), "nothing asks: the port stays free for other programs");
        assert!(wanted(&empty, &surface, "X-TOUCH MINI"));
        let map = Map::from_toml(
            r#"inputs = ["SMC-Mixer"]
bindings = [{ on = "note", number = 1, run = "library.next" }]"#,
        )
        .unwrap();
        assert!(wanted(&map, &none, "SMC-Mixer") && !wanted(&map, &none, "X-TOUCH MINI"));
    }

    #[test]
    fn no_file_means_no_map() {
        assert_eq!(read_map(None), Ok(None));
        assert_eq!(read_map(Some(PathBuf::from("/no/such/midi.toml"))), Ok(None));
    }

    #[test]
    fn reload_swaps_in_a_good_file_and_turns_midi_off_when_the_file_is_gone() {
        let shared = shared();
        let path = write("good.toml", r#"bindings = [{ on = "note", number = 1, run = "library.next" }]"#);
        assert!(reload(Some(path.to_path_buf()), &shared).unwrap().contains("1 bindings"));
        assert_eq!(bindings(&shared), 1);
        assert!(reload(Some(PathBuf::from("/no/such/midi.toml")), &shared).unwrap().contains("off"));
        assert_eq!(bindings(&shared), 0);
    }

    #[test]
    fn reload_keeps_the_map_in_use_when_the_file_has_a_mistake() {
        let shared = shared();
        let good = write("keep-good.toml", r#"bindings = [{ on = "note", number = 1, run = "library.next" }]"#);
        reload(Some(good.to_path_buf()), &shared).unwrap();
        let bad = write("keep-bad.toml", r#"bindings = [{ on = "note", number = 1, run = "no.such.command" }]"#);
        let e = reload(Some(bad.to_path_buf()), &shared).unwrap_err();
        assert!(e.contains("binding 1") && e.contains("no.such.command"), "{e}");
        assert_eq!(bindings(&shared), 1);
    }
}
