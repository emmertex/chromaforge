//! On-disk tile cache: `<dir>/<server id>/<z>/<x>/<y>.tile`, oldest-mtime eviction, stale-while-offline.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::GeoError;
use crate::mercator::TileKey;

pub const DEFAULT_MAX_BYTES: u64 = 512 * 1024 * 1024;
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
pub const MAX_TILE_BYTES: u64 = 4 * 1024 * 1024;

fn pid() -> u32 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::process::id()
    }
    #[cfg(target_arch = "wasm32")]
    {
        0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Cached {
    pub bytes: Vec<u8>,
    pub stale: bool,
}

#[derive(Debug, Clone)]
pub struct TileCache {
    dir: PathBuf,
    pub max_bytes: u64,
    pub max_age: Duration,
}

impl TileCache {
    pub fn new(dir: impl Into<PathBuf>) -> TileCache {
        TileCache { dir: dir.into(), max_bytes: DEFAULT_MAX_BYTES, max_age: DEFAULT_MAX_AGE }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, server: &str, k: TileKey) -> Option<PathBuf> {
        // Prevent path traversal outside dir.
        if server.is_empty() || !server.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return None;
        }
        Some(self.dir.join(server).join(k.z.to_string()).join(k.x.to_string()).join(format!("{}.tile", k.y)))
    }

    pub fn get(&self, server: &str, k: TileKey) -> Option<Cached> {
        let p = self.path(server, k)?;
        let meta = std::fs::metadata(&p).ok()?;
        if meta.len() == 0 || meta.len() > MAX_TILE_BYTES {
            return None;
        }
        let bytes = std::fs::read(&p).ok()?;
        #[allow(clippy::disallowed_methods)] // after a successful std::fs call: never reached in the browser
        let age = meta.modified().ok().and_then(|m| SystemTime::now().duration_since(m).ok()).unwrap_or_default();
        Some(Cached { bytes, stale: age > self.max_age })
    }

    pub fn put(&self, server: &str, k: TileKey, bytes: &[u8]) -> Result<(), GeoError> {
        if bytes.is_empty() || bytes.len() as u64 > MAX_TILE_BYTES {
            return Err(GeoError::Invalid("not a tile (empty or too large)".into()));
        }
        let p = self.path(server, k).ok_or_else(|| GeoError::Invalid(format!("bad tile server id `{server}`")))?;
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Unique temp file + atomic rename prevents partial/interleaved writes.
        static N: AtomicU64 = AtomicU64::new(0);
        let parent = p.parent().unwrap_or(&self.dir);
        let stem = format!("{}.tile", k.y);
        for _ in 0..100 {
            let tmp = parent.join(format!(".{stem}.{}.{}.part", pid(), N.fetch_add(1, Ordering::Relaxed)));
            let mut f = match std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            };
            let written = f.write_all(bytes).and_then(|()| f.flush());
            drop(f);
            if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, &p)) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
            return Ok(());
        }
        Err(GeoError::Invalid("no free temporary tile name".into()))
    }

    pub fn usage(&self) -> (u64, usize) {
        let files = self.files();
        (files.iter().map(|f| f.1).sum(), files.len())
    }

    fn files(&self) -> Vec<(PathBuf, u64, SystemTime)> {
        let mut out = Vec::new();
        let mut stack = vec![(self.dir.clone(), 0usize)];
        while let Some((d, depth)) = stack.pop() {
            if depth > 4 {
                continue;
            }
            let Ok(rd) = std::fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    stack.push((e.path(), depth + 1));
                } else if m.is_file() {
                    out.push((e.path(), m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
                }
            }
        }
        out
    }

    pub fn prune(&self) -> u64 {
        let mut files = self.files();
        let mut total: u64 = files.iter().map(|f| f.1).sum();
        if total <= self.max_bytes {
            return 0;
        }
        files.sort_by_key(|f| f.2);
        let mut freed = 0;
        for (p, len, _) in files {
            if total <= self.max_bytes {
                break;
            }
            if std::fs::remove_file(&p).is_ok() {
                total = total.saturating_sub(len);
                freed += len;
            }
        }
        freed
    }

    pub fn clear(&self) -> Result<(), GeoError> {
        match std::fs::remove_dir_all(&self.dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-geo-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn put_get_prune() {
        let d = tmp("ppp");
        let mut c = TileCache::new(&d);
        let k = TileKey { z: 1, x: 0, y: 1 };
        assert!(c.get("osm", k).is_none());
        c.put("osm", k, b"png").unwrap();
        assert_eq!(c.get("osm", k).unwrap(), Cached { bytes: b"png".to_vec(), stale: false });
        c.max_age = Duration::ZERO;
        // file times are coarse on some systems: wait until the tile is measurably older than zero
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !c.get("osm", k).unwrap().stale && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(c.get("osm", k).unwrap().stale);
        for y in 0..2 {
            c.put("osm", TileKey { z: 1, x: 1, y }, &[0u8; 100]).unwrap();
        }
        assert_eq!(c.usage(), (203, 3));
        c.max_bytes = 150;
        assert!(c.prune() >= 53);
        assert!(c.usage().0 <= 150);
        assert!(c.put("../x", k, b"a").is_err());
        assert!(c.get("..", k).is_none());
        assert!(c.put("osm", k, b"").is_err());
        c.clear().unwrap();
        assert_eq!(c.usage(), (0, 0));
        c.clear().unwrap();
    }

    #[test]
    fn concurrent_puts_of_one_tile_never_mix() {
        let d = tmp("concurrent");
        let c = TileCache::new(&d);
        let k = TileKey { z: 3, x: 2, y: 1 };
        let tiles: Vec<Vec<u8>> = (0..8u8).map(|i| vec![i; 256 * 1024]).collect();
        std::thread::scope(|s| {
            for t in &tiles {
                let c = &c;
                s.spawn(move || {
                    for _ in 0..10 {
                        c.put("osm", k, t).unwrap();
                    }
                });
            }
        });
        let got = c.get("osm", k).unwrap().bytes;
        assert!(tiles.contains(&got), "the cached tile is a mix of writes");
        assert_eq!(c.usage().1, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
