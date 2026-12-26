//! Each automatic edit has an adjacent, verified backup. The local receipt
//! is saved before the MP3 is replaced so an interrupted edit can be recovered.
use crate::{
    config_path, history,
    music::{self, Candidate, Fields, Snapshot},
    save_snapshot, tags,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager};

type Res<T> = Result<T, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Tagged {
    id: String,
    path: PathBuf,
    fields: Fields,
    reason: String,
    timestamp_ms: u64,
    backup: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    #[serde(flatten)]
    entry: Tagged,
    original_digest: String,
    tagged_digest: String,
    #[serde(default)]
    pending: bool,
    #[serde(default)]
    restoring: bool,
}

fn ledger(app: &AppHandle) -> Res<PathBuf> {
    Ok(config_path(app)?.with_file_name("automatic-tags.json"))
}

fn read(path: &Path) -> Res<Vec<Receipt>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Ok(info) if info.is_file() => (),
        _ => return Err("The automatic tag history is not a regular file.".into()),
    }
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let rows: Vec<Receipt> = serde_json::from_slice(&bytes)
        .map_err(|_| "The automatic tag history could not be read.")?;
    if rows.iter().any(|row| {
        row.entry.id.is_empty()
            || row.original_digest == row.tagged_digest
            || row.entry.backup.file_name().and_then(|name| name.to_str()) != Some(&row.entry.id)
    }) {
        return Err("The automatic tag history contains an invalid record.".into());
    }
    Ok(rows)
}

fn save(path: &Path, rows: &[Receipt]) -> Res<()> {
    let data = serde_json::to_vec(rows).map_err(|e| e.to_string())?;
    save_snapshot(path, &data, "automatic-tags")
}

pub(crate) fn apply(
    ledger: &Path,
    path: &Path,
    snap: &Snapshot,
    candidate: &Candidate,
) -> Res<PathBuf> {
    if !candidate.confident
        || candidate.recording_id.is_empty()
        || candidate.fields.title.is_empty()
        || candidate.fields.artist.is_empty()
        || candidate.fields.album.is_empty()
        || candidate.fields.album_artist.is_empty()
        || candidate.fields.year.is_empty()
        || candidate.fields.track.is_empty()
        || candidate.fields.disc.is_empty()
    {
        return Err("Check the recording and release before saving.".into());
    }
    let current = &snap.fields;
    let proposed = &candidate.fields;
    if [
        ("TIT2", &current.title, &proposed.title),
        ("TPE1", &current.artist, &proposed.artist),
        ("TALB", &current.album, &proposed.album),
        ("TPE2", &current.album_artist, &proposed.album_artist),
        ("TDRC", &current.year, &proposed.year),
        ("TRCK", &current.track, &proposed.track),
        ("TPOS", &current.disc, &proposed.disc),
    ]
    .into_iter()
    .any(|(key, old, new)| !old.is_empty() && !tags::matches_value(key, old, new))
        || (!snap.recording_id.is_empty()
            && !snap
                .recording_id
                .eq_ignore_ascii_case(&candidate.recording_id))
        || (!snap.release_id.is_empty()
            && !snap.release_id.eq_ignore_ascii_case(&candidate.release_id))
    {
        return Err(
            "Existing tags disagree with the proposed match. Review them before saving.".into(),
        );
    }
    let _lock = history::lock(ledger)?;
    let mut rows = read(ledger)?;
    let mut persisted = false;
    let result = tags::apply_with_receipt(
        path,
        snap,
        candidate,
        false,
        None,
        |backup, tagged_digest| {
            let id = backup
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("Could not identify the original backup.")?;
            if rows.iter().any(|row| row.entry.id == id) {
                return Err("Duplicate backup identifier.".into());
            }
            rows.push(Receipt {
                entry: Tagged {
                    id: id.into(),
                    path: path.into(),
                    fields: candidate.fields.clone(),
                    reason: candidate.reason.clone(),
                    timestamp_ms: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_millis() as u64,
                    backup: backup.into(),
                },
                original_digest: snap.digest.clone(),
                tagged_digest: tagged_digest.into(),
                pending: true,
                restoring: false,
            });
            save(ledger, &rows)?;
            persisted = true;
            Ok(())
        },
    );
    if persisted && let Some(mut row) = rows.pop() {
        // A failed second write leaves a recoverable receipt on disk. The
        // next listing can resolve it from the actual MP3 hash.
        if result.is_ok() {
            row.pending = false;
            rows.retain(|old| old.entry.path != path);
            rows.push(row);
        }
        let _ = save(ledger, &rows);
    }
    result
}

fn entries(file: &Path) -> Res<Vec<Tagged>> {
    let _lock = history::lock(file)?;
    let mut rows = read(file)?;
    let mut changed = false;
    // Only interrupted edits need a file read. Successful entries are
    // validated again by the writer when the user chooses Restore Original.
    for index in (0..rows.len()).rev() {
        let row = &rows[index];
        if !row.pending && !row.restoring {
            continue;
        }
        let Ok(digest) = tags::file_digest(&row.entry.path) else {
            continue;
        };
        if digest == row.tagged_digest {
            rows[index].pending = false;
            rows[index].restoring = false;
            changed = true;
        } else if digest == row.original_digest {
            rows.remove(index);
            changed = true;
        }
    }
    if changed {
        save(file, &rows)?;
    }
    Ok(rows
        .into_iter()
        .rev()
        .filter(|row| !row.pending && !row.restoring)
        .map(|row| row.entry)
        .collect())
}

fn undo(ledger: &Path, id: &str) -> Res<PathBuf> {
    let _lock = history::lock(ledger)?;
    let mut rows = read(ledger)?;
    let index = rows
        .iter()
        .position(|row| row.entry.id == id)
        .ok_or("This automatic tag entry is no longer available.")?;
    // A crash between the swap and the final save must leave a receipt that
    // entries() can reconcile against the actual file on the next launch.
    rows[index].restoring = true;
    save(ledger, &rows)?;
    let row = &rows[index];
    if let Err(error) = tags::restore(
        &row.entry.path,
        &row.entry.backup,
        &row.original_digest,
        &row.tagged_digest,
    ) {
        rows[index].restoring = false;
        let _ = save(ledger, &rows);
        return Err(error);
    }
    let row = rows.remove(index);
    save(ledger, &rows).map_err(|_| "Original restored, but the history could not be updated.")?;
    Ok(row.entry.path)
}

fn allow(app: &AppHandle, path: &Path) {
    if music::selected_path(path).as_deref() == Some(path)
        && let Ok(mut allowed) = app.state::<music::Session>().allowed.lock()
    {
        allowed.insert(path.to_owned());
    }
}

#[tauri::command]
pub(crate) async fn music_tagged(app: AppHandle) -> Res<Vec<Tagged>> {
    tauri::async_runtime::spawn_blocking(move || {
        let entries = entries(&ledger(&app)?)?;
        for entry in &entries {
            allow(&app, &entry.path);
        }
        Ok(entries)
    })
    .await
    .map_err(|_| "Could not open the automatic tag history.")?
}

#[tauri::command]
pub(crate) async fn music_restore(app: AppHandle, id: String) -> Res<()> {
    tauri::async_runtime::spawn_blocking(move || {
        let path = undo(&ledger(&app)?, &id)?;
        allow(&app, &path);
        Ok(())
    })
    .await
    .map_err(|_| "The restore operation was interrupted.")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn candidate() -> Candidate {
        Candidate {
            fields: Fields {
                title: "A track".into(),
                artist: "An artist".into(),
                album: "The album".into(),
                album_artist: "An artist".into(),
                year: "2020".into(),
                track: "3".into(),
                disc: "1".into(),
            },
            recording_id: "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa".into(),
            release_id: String::new(),
            reason: "Two editions share the same tags.".into(),
            confident: true,
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf, Snapshot) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("Fixture.mp3");
        let ledger = root.join("automatic-tags.json");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-loglevel",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "anullsrc=r=44100:cl=mono",
                    "-t",
                    "1",
                    "-c:a",
                    "libmp3lame",
                    "-id3v2_version",
                    "0"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let snapshot = tags::inspect(&path).unwrap();
        (dir, ledger, path, snapshot)
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn restore_is_byte_exact_and_keeps_the_backup_across_reloads() {
        let (_dir, ledger, path, before) = fixture();
        let original = fs::read(&path).unwrap();
        #[cfg(unix)]
        xattr::set(&path, "user.rusty-test", b"keep").unwrap();
        let matched = candidate();
        let backup = apply(&ledger, &path, &before, &matched).unwrap();
        let tagged = tags::inspect(&path).unwrap();
        assert_eq!(tagged.fields, matched.fields);
        assert_eq!(tagged.recording_id, matched.recording_id);
        assert!(tagged.release_id.is_empty());
        let mut rows = read(&ledger).unwrap();
        assert_eq!(rows.len(), 1);
        let receipt = rows.pop().unwrap();
        assert_eq!(receipt.original_digest, before.digest);
        assert_eq!(receipt.tagged_digest, tagged.digest);
        let row = receipt.entry;
        assert_eq!(row.backup, backup);
        assert_eq!(row.reason, matched.reason);
        assert_eq!(row.path, path);
        assert_eq!(row.fields, matched.fields);
        assert!(undo(&ledger, "bad-id").is_err());
        assert_eq!(undo(&ledger, &row.id).unwrap(), path);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&backup).unwrap(), original);
        assert!(read(&ledger).unwrap().is_empty());
        assert!(undo(&ledger, &row.id).is_err());
        #[cfg(unix)]
        assert_eq!(
            xattr::get(&path, "user.rusty-test").unwrap().unwrap(),
            b"keep"
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn restore_preserves_attribute_edits_made_after_tagging() {
        let (_dir, ledger, path, before) = fixture();
        xattr::set(&path, "user.rusty-label", b"old").unwrap();
        xattr::set(&path, "user.rusty-removed", b"old").unwrap();
        let backup = apply(&ledger, &path, &before, &candidate()).unwrap();
        let id = read(&ledger).unwrap().pop().unwrap().entry.id;

        xattr::set(&path, "user.rusty-label", b"new").unwrap();
        xattr::set(&path, "user.rusty-added", b"added").unwrap();
        xattr::remove(&path, "user.rusty-removed").unwrap();
        undo(&ledger, &id).unwrap();

        assert_eq!(fs::read(&path).unwrap(), fs::read(&backup).unwrap());
        assert_eq!(
            xattr::get(&path, "user.rusty-label").unwrap().unwrap(),
            b"new"
        );
        assert_eq!(
            xattr::get(&path, "user.rusty-added").unwrap().unwrap(),
            b"added"
        );
        assert_eq!(xattr::get(&path, "user.rusty-removed").unwrap(), None);
        assert_eq!(
            xattr::get(&backup, "user.rusty-label").unwrap().unwrap(),
            b"old"
        );
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn interrupted_publication_is_reconciled_from_the_mp3_hash() {
        let (_dir, ledger, path, before) = fixture();
        let backup = apply(&ledger, &path, &before, &candidate()).unwrap();
        let mut rows = read(&ledger).unwrap();
        rows[0].pending = true;
        save(&ledger, &rows).unwrap();
        assert_eq!(entries(&ledger).unwrap().len(), 1);
        assert!(!read(&ledger).unwrap()[0].pending);
        save(&ledger, &rows).unwrap();
        fs::copy(&backup, &path).unwrap();
        assert!(entries(&ledger).unwrap().is_empty());
        assert!(read(&ledger).unwrap().is_empty());
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn interrupted_restore_reconciles_both_sides_of_the_atomic_swap() {
        let (_dir, ledger, path, before) = fixture();
        let backup = apply(&ledger, &path, &before, &candidate()).unwrap();
        let mut rows = read(&ledger).unwrap();
        rows[0].restoring = true;
        save(&ledger, &rows).unwrap();
        // Before the swap, the tagged file remains eligible for restore.
        assert_eq!(entries(&ledger).unwrap().len(), 1);
        assert!(!read(&ledger).unwrap()[0].restoring);
        // After the swap but before saving the updated ledger, the original
        // is already present. Remove the stale row and retain the backup.
        save(&ledger, &rows).unwrap();
        let row = &rows[0];
        tags::restore(&path, &backup, &row.original_digest, &row.tagged_digest).unwrap();
        assert!(entries(&ledger).unwrap().is_empty());
        assert!(read(&ledger).unwrap().is_empty());
        assert_eq!(fs::read(&path).unwrap(), fs::read(&backup).unwrap());
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn edits_or_damaged_backups_block_restore_without_removing_the_receipt() {
        let (_dir, ledger, path, before) = fixture();
        let backup = apply(&ledger, &path, &before, &candidate()).unwrap();
        let tagged = fs::read(&path).unwrap();
        let original = fs::read(&backup).unwrap();
        let id = read(&ledger).unwrap().pop().unwrap().entry.id;
        fs::write(&path, b"changed recording").unwrap();
        assert!(undo(&ledger, &id).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"changed recording");
        assert!(!read(&ledger).unwrap()[0].restoring);
        fs::write(&path, &tagged).unwrap();
        fs::write(&backup, b"damaged backup").unwrap();
        assert!(undo(&ledger, &id).is_err());
        assert_eq!(fs::read(&path).unwrap(), tagged);
        fs::write(&backup, &original).unwrap();
        #[cfg(unix)]
        {
            let alias = backup.with_extension("saved");
            fs::rename(&backup, &alias).unwrap();
            std::os::unix::fs::symlink(&alias, &backup).unwrap();
            assert!(undo(&ledger, &id).is_err());
            assert_eq!(fs::read(&path).unwrap(), tagged);
            fs::remove_file(&backup).unwrap();
            fs::rename(&alias, &backup).unwrap();
        }
        assert_eq!(read(&ledger).unwrap().len(), 1);
        undo(&ledger, &id).unwrap();
        assert_eq!(fs::read(&path).unwrap(), original);
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn bad_history_or_conflicting_tags_prevent_publication() {
        let (_dir, ledger, path, before) = fixture();
        let original = fs::read(&path).unwrap();
        fs::write(&ledger, b"bad data").unwrap();
        assert!(apply(&ledger, &path, &before, &candidate()).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read(&ledger).unwrap(), b"bad data");

        let mut original_tags = candidate();
        original_tags.fields.artist = "Other artist".into();
        tags::apply(&path, &before, &original_tags, false, None).unwrap();
        let edited = tags::inspect(&path).unwrap();
        let good_ledger = ledger.with_file_name("second.json");
        assert!(apply(&good_ledger, &path, &edited, &candidate()).is_err());
        assert_eq!(tags::inspect(&path).unwrap(), edited);
        assert!(!good_ledger.exists());
    }
}
