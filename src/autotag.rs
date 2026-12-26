//! Only after_move events for new MP3s can reach this worker. The persisted
//! inbox is for human review only, never a source of unattended writes.
use crate::{
    catalog, config_path, history, keychain,
    music::{self, Candidate, Fields},
    save_snapshot, tags,
};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::mpsc,
    time::SystemTime,
};
use tauri::{AppHandle, Manager, ipc::Channel};

type Res<T> = Result<T, String>;

#[derive(Clone, Serialize, Deserialize, Debug)]
pub(crate) struct Notice {
    path: String,
    title: String,
    channel: String,
    playlist: String,
    state: String,
    message: String,
}

// A non-string hint must never prevent a download from being recorded.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Hints {
    track: serde_json::Value,
    artist: serde_json::Value,
    album: serde_json::Value,
    playlist_index: serde_json::Value,
    playlist_id: serde_json::Value,
}

#[derive(PartialEq)]
struct Stamp {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64),
    digest: String,
}
fn stamp(path: &Path) -> Option<Stamp> {
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    let m = path.symlink_metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    Some(Stamp {
        size: m.len(),
        modified: m.modified().ok()?,
        #[cfg(unix)]
        identity: (m.dev(), m.ino()),
        // macOS can change ctime by adding com.apple.macl while a signed
        // app or its helpers read the file. Bind the job to actual bytes.
        digest: tags::file_digest(path).ok()?,
    })
}

pub(crate) struct Job {
    notice: Notice,
    hints: Hints,
    original: Option<Stamp>,
}
impl Job {
    pub(crate) fn new(
        root: &Path,
        raw: &Path,
        resolved: &str,
        hints: Hints,
        title: &str,
        channel: &str,
        playlist: &str,
    ) -> Option<Self> {
        let path = Path::new(resolved);
        // Permit the user's output folder alias, never a link below it.
        let root_abs = std::path::absolute(root).ok()?;
        let raw_abs = std::path::absolute(raw).ok()?;
        let canonical = root.canonicalize().ok()?;
        let relative = raw_abs
            .strip_prefix(&root_abs)
            .or_else(|_| raw_abs.strip_prefix(&canonical))
            .ok()?;
        if canonical.join(relative) != path || music::selected_path(path)? != path {
            return None;
        }
        Some(Self {
            notice: Notice {
                path: resolved.into(),
                title: title.into(),
                channel: channel.into(),
                playlist: playlist.into(),
                state: "review".into(),
                message: "Automatic check interrupted. Identify this MP3 by sound.".into(),
            },
            hints,
            original: stamp(path),
        })
    }

    fn process(
        &self,
        ledger: &Path,
        identify: impl FnOnce(&Path, &Fields, f64, &str) -> Res<Candidate>,
    ) -> Res<(String, Candidate)> {
        let path = Path::new(&self.notice.path);
        // Failed reads are a review outcome, never permission to skip a job.
        let original = self.original.as_ref().ok_or(
            "Could not verify the newly downloaded MP3. Check the file and its permissions.",
        )?;
        let snap = tags::inspect(path)?;
        if stamp(path).as_ref() != Some(original) {
            return Err("The downloaded file changed before identification.".into());
        }
        let mut fields = snap.fields.clone();
        for (dest, hint) in [
            (&mut fields.title, &self.hints.track),
            (&mut fields.artist, &self.hints.artist),
            (&mut fields.album, &self.hints.album),
        ] {
            if dest.is_empty() {
                *dest = hint.as_str().unwrap_or_default().trim().to_owned();
            }
        }
        let candidate = identify(path, &fields, snap.duration, &self.notice.playlist)?;
        if !candidate.confident || candidate.recording_id.is_empty() {
            return Err("Check the recording and release before saving.".into());
        }
        for (existing, proposed) in [
            (&snap.recording_id, &candidate.recording_id),
            (&snap.release_id, &candidate.release_id),
        ] {
            if !existing.is_empty() && !existing.eq_ignore_ascii_case(proposed) {
                return Err("Existing MusicBrainz identifiers disagree with the match.".into());
            }
        }
        if stamp(path).as_ref() != Some(original) {
            return Err("The downloaded file changed during identification.".into());
        }
        let message = match crate::restore::apply(ledger, path, &snap, &candidate) {
            Ok(backup) => format!(
                "Tagged {} by {}. Backup saved at {}",
                candidate.fields.title,
                candidate.fields.artist,
                backup.display()
            ),
            Err(e) if e == "There are no tag changes to save." => {
                "Tags already match MusicBrainz.".into()
            }
            Err(e) => return Err(e),
        };
        Ok((message, candidate))
    }
}

fn inbox(app: &AppHandle) -> Res<PathBuf> {
    Ok(config_path(app)?.with_file_name("music-reviews.json"))
}
fn read(file: &Path) -> Res<Vec<Notice>> {
    match fs::read(file) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| "Cannot read the music review list.".into())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e.to_string()),
    }
}
fn update(file: &Path, path: &str, add: Option<&Notice>) -> Res<()> {
    let _lock = history::lock(file)?;
    let mut rows = read(file)?;
    let len = rows.len();
    rows.retain(|r| r.path != path);
    if let Some(n) = add {
        rows.push(n.clone());
    } else if len == rows.len() {
        return Ok(());
    }
    save_snapshot(
        file,
        &serde_json::to_vec(&rows).map_err(|e| e.to_string())?,
        "music-reviews",
    )
}

#[tauri::command]
pub(crate) fn music_pending(app: AppHandle) -> Res<Vec<Notice>> {
    let rows = read(&inbox(&app)?)?;
    for row in &rows {
        allow(&app, row);
    }
    Ok(rows)
}
fn allow(app: &AppHandle, row: &Notice) {
    let p = Path::new(&row.path);
    if music::selected_path(p).as_deref() == Some(p)
        && let Ok(mut allowed) = app.state::<music::Session>().allowed.lock()
    {
        allowed.insert(p.to_owned());
    }
}
#[tauri::command]
pub(crate) fn music_dismiss(app: AppHandle, path: String) -> Res<()> {
    update(&inbox(&app)?, &path, None)
}

pub(crate) struct Sender {
    tx: mpsc::Sender<Job>,
    file: Res<PathBuf>,
    events: Option<Channel<Notice>>,
}
impl Sender {
    pub(crate) fn new(app: &AppHandle, tx: mpsc::Sender<Job>, events: Channel<Notice>) -> Self {
        Self {
            tx,
            file: inbox(app),
            events: Some(events),
        }
    }
    pub(crate) fn send(&self, job: Job) {
        if let Some(events) = &self.events {
            let mut row = job.notice.clone();
            row.state = "working".into();
            row.message = "Waiting for identification…".into();
            let _ = events.send(row);
        }
        // Retain interrupted checks as reviews even if the app closes mid-playlist.
        if let Ok(file) = &self.file {
            let _ = update(file, &job.notice.path, Some(&job.notice));
        }
        let _ = self.tx.send(job);
    }
}

// Require a verified preceding track in this same yt-dlp playlist and job.
// Never infer adjacency from download order alone or reuse a failed match.
struct Neighbor {
    playlist: String,
    position: u64,
    release: String,
}
impl Neighbor {
    fn confirmed(playlist: &str, position: Option<u64>, candidate: &Candidate) -> Option<Self> {
        let position = position?;
        if playlist.is_empty()
            || position == 0
            || candidate.release_id.is_empty()
            || candidate.fields.disc != "1"
            || candidate.fields.track.parse::<u64>().ok() != Some(position)
        {
            return None;
        }
        Some(Self {
            playlist: playlist.into(),
            position,
            release: candidate.release_id.clone(),
        })
    }
    fn adjacent(&self, playlist: &str, position: Option<u64>) -> Option<&str> {
        (playlist == self.playlist && position?.checked_sub(1) == Some(self.position))
            .then_some(&self.release)
    }
}

// Keep the downloaded-file identity checks around every retry. Never replay
// failed writes, invalid credentials, or ambiguous recording decisions.
fn retry<T>(mut attempt: impl FnMut() -> Res<T>, mut wait: impl FnMut(u64)) -> Res<T> {
    for seconds in [12, 24] {
        match attempt() {
            Err(e) if temporary_catalog_error(&e) => wait(seconds),
            result => return result,
        }
    }
    attempt()
}
fn temporary_catalog_error(message: &str) -> bool {
    matches!(
        message,
        "MusicBrainz is busy. Please try again later."
            | "Could not reach MusicBrainz."
            | "Could not read the MusicBrainz response."
    ) || message
        .strip_prefix("MusicBrainz returned HTTP ")
        .and_then(|s| s.strip_suffix('.'))
        .and_then(|s| s.parse::<u16>().ok())
        .is_some_and(|status| (500..600).contains(&status))
}

pub(crate) fn run(
    app: AppHandle,
    rx: mpsc::Receiver<Job>,
    session_key: String,
    session_user_key: String,
    events: Channel<Notice>,
    progress: Channel<String>,
) {
    let emit = |row: &Notice| {
        let _ = events.send(row.clone());
    };
    let mut previous: Option<Neighbor> = None;
    for job in rx {
        let mut row = job.notice.clone();
        row.state = "working".into();
        row.message = "Identifying by sound…".into();
        emit(&row);
        let _ = progress.send(format!("Identifying {} by sound…", row.title));
        let position = job.hints.playlist_index.as_u64().filter(|n| *n > 0);
        let playlist_id = job.hints.playlist_id.as_str().unwrap_or_default();
        let neighbor = previous.take();
        let prior = neighbor
            .as_ref()
            .and_then(|n| n.adjacent(playlist_id, position));
        let result = config_path(&app).and_then(|config| {
            let ledger = config.with_file_name("automatic-tags.json");
            job.process(&ledger, |p, hints, duration, playlist| {
                let keys = keychain::lookup_keys((&session_key, true), (&session_user_key, true))?
                    .ok_or("Enter your AcoustID keys.")?;
                let recordings = catalog::identify(p, &keys)?;
                drop(keys);
                retry(
                    || {
                        if stamp(p) != job.original {
                            return Err("The downloaded file changed during identification.".into());
                        }
                        catalog::automatic(&recordings, hints, duration, playlist, position, prior)
                    },
                    |seconds| {
                        let mut notice = job.notice.clone();
                        notice.state = "working".into();
                        notice.message =
                            format!("MusicBrainz unavailable. Retrying in {seconds} seconds…");
                        emit(&notice);
                        std::thread::sleep(std::time::Duration::from_secs(seconds));
                    },
                )
            })
        });
        match result {
            Ok((message, candidate)) => {
                previous = Neighbor::confirmed(playlist_id, position, &candidate);
                row.state = "tagged".into();
                row.message = message;
            }
            Err(message) => {
                row.state = "review".into();
                row.message = message;
            }
        }
        allow(&app, &row);
        if inbox(&app)
            .and_then(|file| update(&file, &row.path, (row.state == "review").then_some(&row)))
            .is_err()
        {
            row.message
                .push_str(" Could not save the review list. Check this file before quitting.");
            let _ = progress.send("Could not save music review status.".into());
        }
        emit(&row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DownloadOutcome;
    use serde_json::json;
    use std::process::Command;

    #[test]
    #[cfg(unix)]
    fn metadata_only_changes_are_safe_but_same_size_edits_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("song.mp3");
        fs::write(&path, b"test fixture").unwrap();
        let original = stamp(&path).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        xattr::set(&path, "user.rusty-test", b"metadata").unwrap();
        assert!(stamp(&path).as_ref() == Some(&original));
        fs::write(&path, b"edit fixture").unwrap();
        file.set_modified(original.modified).unwrap();
        assert!(stamp(&path).as_ref() != Some(&original));
    }
    #[test]
    fn invalid_download_reaches_review_without_a_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("empty.mp3");
        fs::write(&file, b"").unwrap();
        let job = Job::new(
            &root,
            &file,
            file.to_str().unwrap(),
            Hints::default(),
            "",
            "",
            "",
        )
        .unwrap();
        let failure = job
            .process(&root.join("history.json"), |_, _, _, _| {
                panic!("unexpected network access")
            })
            .unwrap_err();
        assert!(failure.contains("Could not verify"));
    }
    #[test]
    fn retries_only_temporary_catalog_failures_with_a_limit() {
        let mut delays = vec![];
        let mut replies = vec![
            Ok(42),
            Err("MusicBrainz returned HTTP 502.".into()),
            Err("MusicBrainz is busy. Please try again later.".into()),
        ];
        assert_eq!(
            retry(|| replies.pop().unwrap(), |seconds| delays.push(seconds)),
            Ok(42)
        );
        assert_eq!(delays, [12, 24]);
        let mut attempts = 0;
        let result: Res<()> = retry(
            || {
                attempts += 1;
                Err("Could not reach MusicBrainz.".into())
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(attempts, 3);
        for error in [
            "Uncertain title",
            "MusicBrainz returned HTTP 400.",
            "Could not save the MP3.",
            "AcoustID lookup failed.",
        ] {
            let result: Res<()> = retry(
                || Err(error.to_string()),
                |_| panic!("permanent failure retried"),
            );
            assert_eq!(result.unwrap_err(), error);
        }
    }
    #[test]
    fn playlist_context_requires_an_adjacent_confirmed_track() {
        let mut c = Candidate {
            fields: Fields {
                disc: "1".into(),
                track: "3".into(),
                ..Fields::default()
            },
            recording_id: "recording".into(),
            release_id: "album".into(),
            confident: true,
            reason: String::new(),
        };
        let previous = Neighbor::confirmed("playlist", Some(3), &c).unwrap();
        assert_eq!(previous.adjacent("playlist", Some(4)), Some("album"));
        assert_eq!(previous.adjacent("other", Some(4)), None);
        assert_eq!(previous.adjacent("playlist", Some(5)), None);
        assert!(Neighbor::confirmed("playlist", Some(4), &c).is_none());
        c.release_id.clear();
        assert!(Neighbor::confirmed("playlist", Some(3), &c).is_none());
    }
    fn completed(rec: &mut history::Recorder, path: &Path, fresh: bool) {
        rec.consume(r#"__YT_DLP_GUI_START__ {"title":"Video title","playlist_title":"Album"}"#);
        let output =
            json!({"filepath":path,"__real_download":fresh,"track":"Track","artist":"Artist"});
        rec.consume(&format!("__YT_DLP_GUI_FINISH__ {output}"));
    }
    #[test]
    fn absolute_output_from_relative_folder_is_accepted() {
        let dir = tempfile::tempdir_in(".").unwrap();
        let path = dir.path().canonicalize().unwrap().join("new.mp3");
        fs::write(&path, b"test fixture").unwrap();
        assert!(
            Job::new(
                Path::new(dir.path().file_name().unwrap()),
                &path,
                path.to_str().unwrap(),
                Hints::default(),
                "",
                "",
                ""
            )
            .is_some()
        );
    }
    #[test]
    fn only_new_local_mp3s_enter_the_worker_and_survive_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let file = root.join("pending.json");
        let path = root.join("A song.mp3");
        let video = root.join("other.mp4");
        fs::write(&path, b"test fixture").unwrap();
        fs::write(&video, b"video").unwrap();
        let (tx, rx) = mpsc::channel();
        let mut rec = history::Recorder::new(
            "https://example.org",
            root.to_str().unwrap(),
            Err("history unavailable".into()),
        );
        rec.music = Some(Sender {
            tx,
            file: Ok(file.clone()),
            events: None,
        });
        completed(&mut rec, &path, false);
        completed(&mut rec, &video, true);
        #[cfg(unix)]
        {
            let link = root.join("shortcut.mp3");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            completed(&mut rec, &link, true);
        }
        assert!(rx.try_recv().is_err());
        completed(&mut rec, &path, true);
        let job = rx.try_recv().unwrap();
        assert_eq!(job.hints.track, "Track");
        assert_eq!(job.notice.playlist, "Album");
        assert!(rec.finish(&Ok(DownloadOutcome::Cancelled)).is_err());
        assert!(rx.recv().is_err());
        let mut row = read(&file).unwrap().pop().unwrap();
        row.message = "Needs a release".into();
        update(&file, &row.path, Some(&row)).unwrap();
        let stored = read(&file).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].message, "Needs a release");
        update(&file, &row.path, None).unwrap();
        assert!(read(&file).unwrap().is_empty());
        assert_eq!(fs::read(path).unwrap(), b"test fixture");
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn automatic_tagging_verifies_backup_and_rejects_uncertainty_or_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let path = root.join("Audio.mp3");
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
                    "2",
                    "-c:a",
                    "libmp3lame"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let original = fs::read(&path).unwrap();
        let records = tempfile::tempdir().unwrap();
        let ledger = records.path().join("receipts.json");
        let job = Job::new(
            &root,
            &path,
            path.to_str().unwrap(),
            Hints::default(),
            "Video",
            "Channel",
            "Album",
        )
        .unwrap();
        let mut c = Candidate {
            fields: Fields {
                title: "Song".into(),
                artist: "Artist".into(),
                album: "Album".into(),
                album_artist: "Artist".into(),
                year: "2025".into(),
                disc: "1".into(),
                track: "1".into(),
            },
            recording_id: "aaaaaaaa-aaaa-4aaa-aaaa-aaaaaaaaaaaa".into(),
            release_id: "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb".into(),
            reason: String::new(),
            confident: false,
        };
        assert!(
            job.process(&ledger, |_, _, _, _| Err("No key".into()))
                .is_err()
        );
        assert!(job.process(&ledger, |_, _, _, _| Ok(c.clone())).is_err());
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        c.confident = true;
        job.process(&ledger, |_, fields, _, playlist| {
            assert!(fields.title.is_empty());
            assert_eq!(playlist, "Album");
            Ok(c.clone())
        })
        .unwrap();
        let tagged = tags::inspect(&path).unwrap();
        assert_eq!(tagged.fields, c.fields);
        assert_eq!(tagged.recording_id, c.recording_id);
        let backup = fs::read_dir(&root)
            .unwrap()
            .map(|f| f.unwrap().path())
            .find(|p| p != &path)
            .unwrap();
        assert_eq!(fs::read(backup).unwrap(), original);
        assert!(
            job.process(&ledger, |_, _, _, _| panic!("changed file reached network"))
                .is_err()
        );
        let other = Job::new(
            &root,
            &path,
            path.to_str().unwrap(),
            Hints::default(),
            "",
            "",
            "",
        )
        .unwrap();
        assert!(
            other
                .process(&ledger, |_, _, _, _| {
                    fs::write(&path, b"replaced").unwrap();
                    Ok(c)
                })
                .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), b"replaced");
    }
}
