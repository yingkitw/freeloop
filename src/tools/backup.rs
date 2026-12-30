use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

const BACKUP_DIR: &str = ".freeloop/backups";

/// Keep at most this many snapshots per workdir — `/undo` only ever reads
/// the newest per path, so the tail is preserved and growth stays bounded.
const MAX_BACKUPS: usize = 256;

/// Backup names double as their ordering key. Wall-clock nanoseconds can repeat
/// in a burst (and old backups used whole seconds), so keep a process-local
/// monotonic lower bound: every snapshot in this process gets a distinct,
/// increasing timestamp while remaining wall-clock ordered across restarts.
static LAST_BACKUP_TS: AtomicU64 = AtomicU64::new(0);

fn backup_timestamp() -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .min(u64::MAX as u128) as u64;
    let mut last = LAST_BACKUP_TS.load(Ordering::Relaxed);
    loop {
        let next = now.max(last.saturating_add(1));
        match LAST_BACKUP_TS.compare_exchange_weak(last, next, Ordering::Relaxed, Ordering::Relaxed)
        {
            Ok(_) => return next,
            Err(actual) => last = actual,
        }
    }
}

/// Snapshot `content` before overwrite; returns backup path relative to workdir when created.
pub fn snapshot_prior(workdir: &Path, file: &Path, content: &str) -> Result<Option<PathBuf>> {
    let rel = file
        .strip_prefix(workdir)
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| file.display().to_string());
    let ts = backup_timestamp();
    let safe = rel.replace('/', "__");
    let dest = workdir.join(BACKUP_DIR).join(format!("{safe}.{ts}.bak"));
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| parent.display().to_string())?;
        let _ = crate::tools::ensure_freeloop_dir(workdir);
    }
    fs::write(&dest, content.as_bytes()).with_context(|| dest.display().to_string())?;
    prune_backups(workdir);
    Ok(Some(
        dest.strip_prefix(workdir)
            .map(|p| p.to_path_buf())
            .unwrap_or(dest),
    ))
}

/// Drop oldest `.bak` files beyond `MAX_BACKUPS` (best-effort — pruning
/// failures must not fail a write).
fn prune_backups(workdir: &Path) {
    let dir = workdir.join(BACKUP_DIR);
    let Ok(rd) = fs::read_dir(&dir) else { return };
    let mut files: Vec<(u64, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let ts = name
                .strip_suffix(".bak")?
                .rsplit_once('.')?
                .1
                .parse::<u64>()
                .ok()?;
            Some((ts, e.path()))
        })
        .collect();
    if files.len() <= MAX_BACKUPS {
        return;
    }
    files.sort_by_key(|(ts, _)| *ts);
    for (_, path) in files.drain(..files.len() - MAX_BACKUPS) {
        let _ = fs::remove_file(path);
    }
}

fn safe_rel(rel: &str) -> String {
    rel.replace('/', "__")
}

/// Map `.freeloop/backups/foo__bar.ts.123.bak` → `foo/bar.ts`.
pub fn rel_from_backup_name(name: &str) -> Option<String> {
    let stem = name.strip_suffix(".bak")?;
    let (safe, ts) = stem.rsplit_once('.')?;
    if !ts.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(safe.replace("__", "/"))
}

/// Newest backup file for a workdir-relative path, if any.
pub fn latest_backup_for_rel(workdir: &Path, rel: &str) -> Result<Option<PathBuf>> {
    let dir = workdir.join(BACKUP_DIR);
    if !dir.is_dir() {
        return Ok(None);
    }
    let want = safe_rel(rel);
    let mut best: Option<(u64, PathBuf)> = None;
    for ent in fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
        let ent = ent?;
        if !ent.file_type()?.is_file() {
            continue;
        }
        let name = ent.file_name().to_string_lossy().into_owned();
        let Some(mapped) = rel_from_backup_name(&name) else {
            continue;
        };
        if mapped != rel && safe_rel(&mapped) != want {
            continue;
        }
        let stem = name.strip_suffix(".bak").unwrap_or(&name);
        let Some((_safe, ts)) = stem.rsplit_once('.') else {
            continue;
        };
        let Ok(ts) = ts.parse::<u64>() else {
            continue;
        };
        if best.as_ref().is_none_or(|(t, _)| ts > *t) {
            best = Some((ts, ent.path()));
        }
    }
    Ok(best.map(|(_, p)| p))
}

/// Restore workdir file from a backup snapshot.
pub fn restore_from_backup(workdir: &Path, rel: &str) -> Result<String> {
    let Some(backup) = latest_backup_for_rel(workdir, rel)? else {
        bail!("no backup for `{rel}`");
    };
    // Stream the copy rather than read_to_string+write: no whole-file
    // allocation, and binary backups restore byte-exact (a UTF-8 read
    // would have failed them outright).
    let dest = crate::config::resolve_work_output_path(workdir, Path::new(rel))?;
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).with_context(|| parent.display().to_string())?;
    }
    fs::copy(&backup, &dest).with_context(|| dest.display().to_string())?;
    Ok(format!("restored `{rel}` from {}", backup.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_keeps_newest_max_backups() {
        let dir = tmp("prune");
        for i in 0..(MAX_BACKUPS + 3) {
            let f = dir.join(format!("f{i}.txt"));
            snapshot_prior(&dir, &f, "v").unwrap();
        }
        let baks = dir.join(".freeloop/backups");
        let count = fs::read_dir(&baks).unwrap().count();
        assert_eq!(count, MAX_BACKUPS, "dir = {count} backups");
        // Undo path intact: newest snapshot for a recent file resolves.
        assert!(latest_backup_for_rel(&dir, "f258.txt").unwrap().is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_timestamps_are_unique_and_increasing_in_a_burst() {
        let stamps: Vec<u64> = (0..1_000).map(|_| backup_timestamp()).collect();
        assert!(stamps.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn backup_name_roundtrip() {
        assert_eq!(
            rel_from_backup_name("src__main.rs.1700000000.bak").as_deref(),
            Some("src/main.rs")
        );
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("freeloop-backup-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn snapshot_writes_bak_and_returns_rel_path() {
        let dir = tmp("snap");
        let file = dir.join("src/x.rs");
        let rel = snapshot_prior(&dir, &file, "v1").unwrap().unwrap();
        let bak = dir.join(&rel);
        assert!(rel.starts_with(".freeloop/backups/"), "rel = {rel:?}");
        assert_eq!(fs::read_to_string(&bak).unwrap(), "v1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn latest_backup_picks_highest_timestamp() {
        let dir = tmp("latest");
        let baks = dir.join(".freeloop/backups");
        fs::create_dir_all(&baks).unwrap();
        fs::write(baks.join("a.txt.100.bak"), "old").unwrap();
        fs::write(baks.join("a.txt.200.bak"), "new").unwrap();
        fs::write(baks.join("a.txt.notats.bak"), "junk").unwrap();
        let best = latest_backup_for_rel(&dir, "a.txt").unwrap().unwrap();
        assert!(best.ends_with("a.txt.200.bak"), "best = {best:?}");
        assert!(
            latest_backup_for_rel(&dir, "missing.txt")
                .unwrap()
                .is_none()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_round_trip_brings_back_prior_content() {
        let dir = tmp("rt");
        let file = dir.join("notes.md");
        fs::write(&file, "original").unwrap();
        snapshot_prior(&dir, &file, "original").unwrap();
        fs::write(&file, "overwritten").unwrap();
        let note = restore_from_backup(&dir, "notes.md").unwrap();
        assert!(note.contains("notes.md"));
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_without_backup_errors() {
        let dir = tmp("none");
        let err = restore_from_backup(&dir, "nope.txt").unwrap_err();
        assert!(format!("{err:#}").contains("no backup"), "err = {err:#}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_rejects_backup_that_maps_outside_workdir() {
        let dir = tmp("escape");
        let baks = dir.join(".freeloop/backups");
        fs::create_dir_all(&baks).unwrap();
        fs::write(baks.join("..__evil.txt.1.bak"), "payload").unwrap();
        assert!(restore_from_backup(&dir, "../evil.txt").is_err());
        assert!(!dir.join("../evil.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
