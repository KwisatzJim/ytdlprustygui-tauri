//! Local download history. Only explicitly selected yt-dlp fields are retained.

use crate::{DownloadOutcome, DownloadState, config_path, save_snapshot};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::Url;

const PLAYLIST: &str = "__YT_DLP_GUI_PLAYLIST__ ";
const START: &str = "__YT_DLP_GUI_START__ ";
const FINISH: &str = "__YT_DLP_GUI_FINISH__ ";

/// Leave normal diagnostics and progress enabled. A JSON template escapes newlines
/// in titles, so each event is a single stdout line even for a multiline title.
pub(super) fn add_print_options(command: &mut tokio::process::Command) {
    command.args([
        "--print",
        "video:__YT_DLP_GUI_START__ %(.{title,webpage_url,channel,uploader,playlist_title,playlist_webpage_url,playlist_id,playlist_index})j",
        "--print",
        "after_move:__YT_DLP_GUI_FINISH__ %(.{filepath,__real_download,track,artist,album,playlist_index,playlist_id})j",
        "--print",
        "playlist:__YT_DLP_GUI_PLAYLIST__ %(.{title,webpage_url})j",
        "--no-simulate",
        "--no-quiet",
    ]);
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Success,
    Skipped,
    Failed,
    Cancelled,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct Entry {
    timestamp_ms: u64,
    status: Status,
    playlist_title: Option<String>,
    playlist_index: Option<u64>,
    playlist_url: Option<String>,
    title: Option<String>,
    video_url: Option<String>,
    channel: Option<String>,
    output_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Default, Deserialize)]
struct Metadata {
    title: Option<String>,
    webpage_url: Option<String>,
    channel: Option<String>,
    uploader: Option<String>,
    playlist_title: Option<String>,
    playlist_webpage_url: Option<String>,
    playlist_id: Option<serde_json::Value>,
    #[serde(default)]
    playlist_index: serde_json::Value,
}

// A direct media link can carry a private token in its path. Rebuild only
// known page shapes from validated identifiers, including for preflight errors.
fn page_url(raw: &str) -> Option<String> {
    let mut url = Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let host = url.host_str()?;
    let path = url.path();
    let valid_id = |value: &str| {
        !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    let valid_video = |value: &str| value.len() == 11 && valid_id(value);
    let youtube = matches!(
        host,
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    );
    let watch = youtube && path == "/watch";
    let playlist = youtube && path == "/playlist";
    let video = if host == "youtu.be" {
        path.strip_prefix('/').is_some_and(valid_video)
    } else if youtube {
        path.strip_prefix("/shorts/")
            .or_else(|| path.strip_prefix("/live/"))
            .is_some_and(valid_video)
    } else {
        matches!(host, "vimeo.com" | "www.vimeo.com")
            && path.strip_prefix('/').is_some_and(|id| {
                !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
            })
    };
    if !watch && !playlist && !video {
        return None;
    }
    let mut identifiers = Vec::new();
    for (key, value) in url.query_pairs() {
        let keep = match key.as_ref() {
            "v" => watch && valid_video(&value),
            "list" => youtube && valid_id(&value),
            "index" => youtube && value.parse::<u64>().is_ok_and(|n| n > 0),
            _ => false,
        };
        if keep {
            if identifiers.iter().any(|(name, _)| name == &key) {
                return None;
            }
            identifiers.push((key.into_owned(), value.into_owned()));
        }
    }
    if (watch && !identifiers.iter().any(|(k, _)| k == "v"))
        || (playlist && !identifiers.iter().any(|(k, _)| k == "list"))
    {
        return None;
    }
    url.set_fragment(None);
    url.set_query(None);
    if !identifiers.is_empty() {
        url.query_pairs_mut().extend_pairs(identifiers);
    }
    Some(url.into())
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.trim().is_empty())
}

// Save only the human-readable portion of a single error, never the command
// output tail. Stop at credential fields because values can span several words.
fn safe_error(message: &str) -> Option<String> {
    if message.chars().any(char::is_control) {
        return None;
    }
    let mut words = Vec::new();
    for word in message.split_whitespace() {
        let lower = word.to_ascii_lowercase();
        if [
            "cookie",
            "authorization",
            "auth:",
            "x-auth-",
            "bearer",
            "token",
            "password",
            "passwd",
            "pwd",
            "secret",
            "signature",
            "header",
            "api-key",
            "api_key",
            "apikey",
            "sessionid",
            "credential",
            "--",
        ]
        .iter()
        .any(|key| lower.contains(key))
            && !word.contains("://")
        {
            words.push("[details omitted]");
            break;
        }
        if word.contains(['/', '\\', '?', '@', '#', '%']) || word.len() > 96 {
            words.push("[redacted]");
        } else if word.contains('=') {
            words.push("[details omitted]");
            break;
        } else {
            words.push(word);
        }
    }
    let text = words.join(" ");
    nonempty(Some(text.chars().take(500).collect()))
}

fn job_error(error: &str) -> Option<String> {
    // The command error includes arbitrary stderr and stdout. Use just the exit
    // status if yt-dlp didn't emit an ERROR line. For local checks, keep only
    // an app-generated prefix, excluding any tool output.
    if let Some((status, _)) = error
        .strip_prefix("Download failed (")
        .and_then(|text| text.split_once("):"))
        && status.len() <= 64
        && status
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " :-".contains(c))
    {
        return Some(format!("yt-dlp exited with {status}"));
    }
    [
        "FFmpeg was not found",
        "FFprobe was not found",
        "FFmpeg failed its version check",
        "FFprobe failed its version check",
        "FFmpeg did not respond",
        "FFprobe did not respond",
        "Could not start FFmpeg",
        "Could not start FFprobe",
        "Choose a browser for cookies",
        "The selected cookie file is unavailable",
        "The selected cookie path is not a file",
        "Could not read the selected cookie file",
        "The cookie file is not in Netscape format",
        "Please fetch and select both video and audio formats",
        "Failed to execute yt-dlp",
        "Could not open download output pipe",
        "Could not duplicate download output pipe",
        "Could not read download output pipe",
        "Failed to read download output",
        "Failed to wait for yt-dlp",
    ]
    .into_iter()
    .find(|prefix| error.starts_with(prefix))
    .map(str::to_owned)
}

pub(super) struct Recorder {
    pub(super) music: Option<crate::autotag::Sender>,
    request: Option<String>,
    output_dir: PathBuf,
    pending: Option<Metadata>,
    item_started: bool,
    path: Result<PathBuf, String>,
    recorded: bool,
    failed: bool,
    error: Option<String>,
    playlist: Option<(Option<String>, Option<String>)>,
}

impl Recorder {
    pub(super) fn new(url: &str, output_dir: &str, path: Result<PathBuf, String>) -> Self {
        Self {
            music: None,
            request: page_url(url),
            output_dir: PathBuf::from(output_dir),
            pending: None,
            item_started: false,
            path,
            recorded: false,
            failed: false,
            error: None,
            playlist: None,
        }
    }

    /// A new video following an unfinished one indicates an item failure that
    /// yt-dlp continued past. A completed item never inherits a later failure.
    pub(super) fn consume(&mut self, line: &str) -> bool {
        // A progress redraw can precede ERROR or follow the prefix itself.
        if let Some(message) = line
            .strip_prefix("ERROR:")
            .or_else(|| line.strip_prefix("yt-dlp: error:"))
            .or_else(|| line.rsplit_once("\rERROR:").map(|(_, text)| text))
        {
            self.error = safe_error(message.trim_start());
            // Leave the full diagnostic available to the live download UI.
            return false;
        }
        // A private or unavailable video may fail during extraction, before a
        // structured video event exists. The progress counter counts selected
        // items and can differ from the source playlist index.
        if line
            .strip_prefix("[download] Downloading item ")
            .and_then(|text| text.split_once(" of "))
            .is_some_and(|(position, _)| position.parse::<u64>().is_ok())
        {
            if self.pending.is_some() || self.item_started {
                self.push(Status::Failed, None);
            }
            self.error = None;
            self.item_started = true;
            return false;
        }
        if let Some(payload) = line.strip_prefix(PLAYLIST) {
            if let Ok(info) = serde_json::from_str::<Metadata>(payload) {
                self.playlist = Some((info.title, info.webpage_url.as_deref().and_then(page_url)));
            }
            return true;
        }
        if let Some(payload) = line.strip_prefix(START) {
            if self.pending.is_some() {
                self.push(Status::Failed, None);
            }
            self.pending = serde_json::from_str(payload).ok();
            return true;
        }
        if let Some(payload) = line.strip_prefix(FINISH) {
            if self.pending.is_some() {
                #[derive(Deserialize)]
                struct Output {
                    filepath: Option<String>,
                    #[serde(flatten)]
                    hints: crate::autotag::Hints,
                    #[serde(rename = "__real_download")]
                    real_download: Option<bool>,
                }
                if let Ok(data) = serde_json::from_str::<serde_json::Value>(payload) {
                    // Keep the same structured index available to automatic tagging.
                    let index = data["playlist_index"].as_u64().filter(|n| *n > 0);
                    let Ok(output) = serde_json::from_value::<Output>(data) else {
                        return true;
                    };
                    if let Some(meta) = &mut self.pending
                        && let Some(index) = index
                    {
                        meta.playlist_index = index.into();
                    }
                    let path = output
                        .filepath
                        .as_deref()
                        .and_then(|path| self.output_path(path));
                    let status = if output.real_download == Some(true) {
                        Status::Success
                    } else {
                        Status::Skipped
                    };
                    if status == Status::Success
                        && let (Some(sender), Some(file), Some(raw), Some(meta)) = (
                            &self.music,
                            &path,
                            output.filepath.as_deref(),
                            &self.pending,
                        )
                        && let Some(job) = crate::autotag::Job::new(
                            &self.output_dir,
                            Path::new(raw),
                            file,
                            output.hints,
                            meta.title.as_deref().unwrap_or_default(),
                            meta.channel
                                .as_deref()
                                .or(meta.uploader.as_deref())
                                .unwrap_or_default(),
                            meta.playlist_title.as_deref().unwrap_or_default(),
                        )
                    {
                        sender.send(job);
                    }
                    self.push(status, path);
                }
            }
            return true;
        }
        false
    }

    fn output_path(&self, value: &str) -> Option<String> {
        let root = self.output_dir.canonicalize().ok()?;
        let file = Path::new(value).canonicalize().ok()?;
        if file.is_file() && file.starts_with(root) {
            file.to_str().map(str::to_owned)
        } else {
            None
        }
    }

    fn push(&mut self, status: Status, output_path: Option<String>) {
        let item_started = std::mem::take(&mut self.item_started);
        let mut metadata = self.pending.take().unwrap_or_default();
        let position = metadata.playlist_index.as_u64().filter(|n| *n > 0);
        if (item_started || position.is_some()) && metadata.playlist_title.is_none() {
            if let Some((title, url)) = &self.playlist {
                metadata.playlist_title = title.clone();
                metadata.playlist_webpage_url = url.clone();
            }
        }
        let playlist_title = nonempty(metadata.playlist_title);
        let playlist_url = metadata.playlist_webpage_url.as_deref().and_then(page_url);
        let playlist = item_started
            || position.is_some()
            || playlist_title.is_some()
            || playlist_url.is_some()
            || metadata.playlist_id.is_some()
            || (metadata.webpage_url.is_none()
                && self.request.as_ref().is_some_and(|url| {
                    Url::parse(url).is_ok_and(|url| {
                        url.path().ends_with("/playlist")
                            || url.query_pairs().any(|(k, _)| k == "list")
                    })
                }));
        let video_url = metadata
            .webpage_url
            .as_deref()
            .and_then(page_url)
            .or_else(|| if playlist { None } else { self.request.clone() });
        let playlist_url =
            playlist_url.or_else(|| if playlist { self.request.clone() } else { None });
        let (playlist_title, playlist_url) = if playlist {
            let context = (playlist_title, playlist_url);
            self.playlist = Some(context.clone());
            context
        } else {
            (playlist_title, playlist_url)
        };
        let error = self.error.take().filter(|_| status == Status::Failed);
        self.failed |= status == Status::Failed;
        let entry = Entry {
            timestamp_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64,
            status,
            playlist_title,
            playlist_index: position,
            playlist_url,
            title: nonempty(metadata.title),
            video_url,
            channel: nonempty(metadata.channel).or_else(|| nonempty(metadata.uploader)),
            output_path,
            error,
        };
        self.recorded = true;
        if let Ok(path) = &self.path {
            if let Err(error) = append(path, &entry) {
                self.path = Err(error);
            }
        }
    }

    pub(super) fn finish(
        mut self,
        outcome: &Result<DownloadOutcome, String>,
    ) -> Result<(), String> {
        if self.pending.is_none() && !self.item_started {
            // A nonzero exit can summarize a failure already reported for one
            // playlist item. Only add a job record for an otherwise unseen error.
            let already_recorded = (matches!(outcome, Ok(DownloadOutcome::Completed))
                && self.recorded)
                || (outcome.is_err() && self.failed);
            if self.error.is_none() && already_recorded {
                return self.path.map(|_| ());
            }
            if let Some((title, url)) = self.playlist.take() {
                self.pending = Some(Metadata {
                    playlist_title: title,
                    playlist_webpage_url: url,
                    ..Metadata::default()
                });
            }
        }
        match outcome {
            Ok(_) if self.error.is_some() => self.push(Status::Failed, None),
            Ok(DownloadOutcome::Completed) => self.push(Status::Skipped, None),
            Ok(DownloadOutcome::Cancelled) => self.push(Status::Cancelled, None),
            Err(error) => {
                if self.error.is_none() {
                    self.error = job_error(error);
                }
                self.push(Status::Failed, None);
            }
        }
        self.path.map(|_| ())
    }
}

pub(super) fn file(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    Ok(config_path(app)?.with_file_name("history.jsonl"))
}

fn read(path: &Path) -> Result<Vec<Entry>, String> {
    let _lock = lock(path)?;
    let file = match fs::symlink_metadata(path) {
        Ok(info) if info.is_file() => fs::File::open(path)
            .map_err(|error| format!("Could not read download history: {error}"))?,
        Ok(_) => return Err("Download history is not a regular file".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("Could not read download history: {error}")),
    };
    let mut entries = Vec::new();
    for line in io::BufReader::new(file).lines() {
        let line = line.map_err(|error| format!("Could not read download history: {error}"))?;
        let mut entry: Entry =
            serde_json::from_str(&line).map_err(|_| "Download history is unreadable")?;
        // Older rows can contain direct links. Filter them before display or copy.
        entry.video_url = entry.video_url.as_deref().and_then(page_url);
        entry.playlist_url = entry.playlist_url.as_deref().and_then(page_url);
        entries.push(entry);
    }
    entries.reverse();
    Ok(entries)
}

// Serialize changes across app instances. A separate lock survives a history
// reset and keeps a reader from seeing an in-progress append.
pub(super) fn lock(path: &Path) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let lock = options
        .open(path.with_extension("lock"))
        .map_err(|error| format!("Could not open history lock: {error}"))?;
    lock.lock()
        .map_err(|error| format!("Could not lock download history: {error}"))?;
    Ok(lock)
}

fn append(path: &Path, entry: &Entry) -> Result<(), String> {
    let _lock = lock(path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("Could not open download history: {error}"))?;
    let previous = file
        .metadata()
        .map_err(|error| format!("Could not inspect download history: {error}"))?
        .len();
    if previous > 0 {
        let mut last = [0];
        file.seek(SeekFrom::End(-1))
            .and_then(|_| file.read_exact(&mut last))
            .map_err(|error| format!("Could not inspect download history: {error}"))?;
        if last[0] != b'\n' {
            return Err("Download history has an incomplete record".into());
        }
    }
    let mut line = serde_json::to_vec(entry).map_err(|_| "Could not serialize download history")?;
    line.push(b'\n');
    if let Err(error) = file.write_all(&line).and_then(|_| file.sync_data()) {
        let _ = file.set_len(previous);
        return Err(format!("Could not save download history: {error}"));
    }
    Ok(())
}

#[tauri::command]
pub(super) fn load_history(app: tauri::AppHandle) -> Result<Vec<Entry>, String> {
    read(&file(&app)?)
}

#[tauri::command]
pub(super) fn clear_history(
    app: tauri::AppHandle,
    downloads: tauri::State<'_, DownloadState>,
) -> Result<(), String> {
    let active = downloads
        .0
        .lock()
        .map_err(|_| "Download state is unavailable")?;
    if active.is_some() {
        return Err("Wait for the active download to finish before clearing history".into());
    }
    let path = file(&app)?;
    let _lock = lock(&path)?;
    save_snapshot(&path, b"", "history")
}

pub(super) fn music_files(app: &tauri::AppHandle) -> Result<Vec<serde_json::Value>, String> {
    let mut seen = std::collections::HashSet::new();
    Ok(read(&file(app)?)?.into_iter().filter_map(|e| {
        let path = e.output_path?;
        if e.status != Status::Success || !path.to_ascii_lowercase().ends_with(".mp3") || !seen.insert(path.clone()) {return None;}
        Some(serde_json::json!({"path":path,"title":e.title.unwrap_or_default(),"channel":e.channel.unwrap_or_default(),"playlist":e.playlist_title.unwrap_or_default(),"timestamp_ms":e.timestamp_ms}))
    }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::FixtureDirectory;
    use serde_json::json;

    fn recorder(dir: &FixtureDirectory) -> Recorder {
        Recorder::new(
            "https://www.youtube.com/playlist?list=the-list&token=private",
            dir.0.to_str().unwrap(),
            Ok(dir.0.join("history.jsonl")),
        )
    }

    fn start(recorder: &mut Recorder, title: &str) {
        let metadata = json!({
            "title": title,
            "webpage_url": "https://www.youtube.com/watch?v=the-video01&key=private",
            "uploader": "Quartet",
            "playlist_title": "Favorites",
            "playlist_webpage_url": "https://www.youtube.com/playlist?list=the-list",
            "url": "https://example.test/media?token=private",
        });
        assert!(recorder.consume(&format!("{START}{metadata}")));
    }

    #[test]
    fn only_recognized_page_links_survive_history_storage_and_loading() {
        let dir = FixtureDirectory::new("history-private-links");
        let path = dir.0.join("history.jsonl");
        let direct = "https://media.example/private-link-id/movie.mp4";
        let new = || Recorder::new(direct, dir.0.to_str().unwrap(), Ok(path.clone()));
        new().finish(&Err("preflight failed".into())).unwrap();
        let mut rec = new();
        let event = json!({"webpage_url": direct, "playlist_webpage_url": direct});
        rec.consume(&format!("{START}{event}"));
        rec.consume(&format!("{FINISH}{}", json!({"__real_download": true})));
        rec.finish(&Ok(DownloadOutcome::Completed)).unwrap();
        assert!(
            !fs::read_to_string(&path)
                .unwrap()
                .contains("private-link-id")
        );
        let rows = read(&path).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|e| e.video_url.is_none() && e.playlist_url.is_none())
        );

        let legacy = json!({"timestamp_ms": 123, "status": "failed", "video_url": direct, "playlist_url": direct});
        fs::write(&path, format!("{legacy}\n")).unwrap();
        let rows = read(&path).unwrap();
        assert!(rows[0].video_url.is_none() && rows[0].playlist_url.is_none());
        for url in [
            "https://example.test/watch?v=the-video01",
            "https://youtube.com.evil.example/watch?v=the-video01",
            "https://www.youtube.com/private-link-id/movie.mp4",
            "https://www.youtube.com/watch?v=the-video01&v=the-video02",
            "https://youtu.be/the-video01/private",
            "https://vimeo.com/1234567/private",
        ] {
            assert!(page_url(url).is_none(), "{url}");
        }
        for url in [
            "https://youtu.be/the-video01",
            "https://www.youtube.com/shorts/the-video01",
            "https://www.youtube.com/live/the-video01",
            "https://vimeo.com/1234567",
        ] {
            assert_eq!(
                page_url(&format!("{url}?token=private#fragment")).as_deref(),
                Some(url)
            );
        }
    }

    #[test]
    fn selected_playlist_tracks_use_source_indices_even_on_failure() {
        let dir = FixtureDirectory::new("history-selected-tracks");
        let mut rec = recorder(&dir);
        rec.consume("[download] Downloading item 1 of 2");
        start(&mut rec, "Third");
        rec.consume(&format!(
            "{FINISH}{}",
            json!({"__real_download": true, "playlist_index": 3})
        ));
        rec.consume("[download] Downloading item 2 of 2");
        rec.consume(&format!(
            "{START}{}",
            json!({"title": "Fourth", "playlist_index": 4})
        ));
        rec.finish(&Err("conversion failed".into())).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].playlist_index, Some(3));
        assert_eq!(rows[0].playlist_index, Some(4));
        assert_eq!(rows[0].status, Status::Failed);
        assert_eq!(rows[1].status, Status::Success);
    }

    #[test]
    fn completed_track_is_readable_while_next_track_is_running() {
        let dir = FixtureDirectory::new("history");
        let path = dir.0.join("history.jsonl");
        let output = dir.0.join("Final 🎵.mp3");
        fs::write(&output, b"test").unwrap();
        let mut recorder = recorder(&dir);
        start(&mut recorder, "First\ntrack");
        let event = json!({"filepath": output, "__real_download": true});
        recorder.consume(&format!("{FINISH}{event}"));
        start(&mut recorder, "Second");
        let saved = read(&path).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].status, Status::Success);
        assert_eq!(saved[0].title.as_deref(), Some("First\ntrack"));
        assert_eq!(saved[0].channel.as_deref(), Some("Quartet"));
        assert_eq!(saved[0].playlist_title.as_deref(), Some("Favorites"));
        assert_eq!(
            saved[0].playlist_url.as_deref(),
            Some("https://www.youtube.com/playlist?list=the-list")
        );
        assert_eq!(
            saved[0].video_url.as_deref(),
            Some("https://www.youtube.com/watch?v=the-video01")
        );
        assert_eq!(
            saved[0].output_path.as_deref(),
            output.canonicalize().unwrap().to_str()
        );
        assert!(saved[0].timestamp_ms > 0);
        recorder.finish(&Ok(DownloadOutcome::Cancelled)).unwrap();
        let rows = read(&path).unwrap();
        assert_eq!(rows[0].status, Status::Cancelled);
        assert_eq!(rows[0].title.as_deref(), Some("Second"));
        assert_eq!(rows[1], saved[0]);
        let bytes = fs::read_to_string(&path).unwrap();
        assert!(!bytes.contains("=private"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn partial_playlist_has_one_failure_per_unavailable_item_and_no_duplicate_job_failure() {
        let dir = FixtureDirectory::new("history-partial");
        let mut recorder = recorder(&dir);
        let output = dir.0.join("video.mp4");
        fs::write(&output, b"test").unwrap();
        let event = json!({"filepath": output, "__real_download": true});
        recorder.consume("[download] Downloading item 1 of 5");
        start(&mut recorder, "First");
        recorder.consume(&format!("{FINISH}{event}"));
        recorder.consume("[download] Downloading item 2 of 5");
        recorder.consume("[download] Downloading item 3 of 5");
        recorder.consume("[download] Downloading item 4 of 5");
        start(&mut recorder, "Conversion failed");
        recorder.consume("[download] Downloading item 5 of 5");
        start(&mut recorder, "Last");
        recorder.consume(&format!("{FINISH}{event}"));
        recorder.finish(&Err("private diagnostics".into())).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].status, Status::Success);
        assert_eq!(rows[1].title.as_deref(), Some("Conversion failed"));
        assert_eq!(rows[4].status, Status::Success);
        for row in &rows[1..4] {
            assert_eq!(row.status, Status::Failed);
            assert_eq!(row.playlist_index, None);
            assert_eq!(row.playlist_title.as_deref(), Some("Favorites"));
            assert!(row.output_path.is_none());
        }
    }

    #[test]
    fn existing_outputs_are_skipped_for_single_and_merged_downloads() {
        let dir = FixtureDirectory::new("history-existing");
        let output = dir.0.join("Intro.mp3");
        fs::write(&output, b"test").unwrap();
        for (index, event) in [
            json!({"filepath": output, "__real_download": false}),
            json!({"filepath": output}),
        ]
        .into_iter()
        .enumerate()
        {
            let mut recorder = recorder(&dir);
            let metadata = json!({"title": "Intro", "webpage_url": format!("https://www.youtube.com/watch?v=the-video0{index}")});
            recorder.consume(&format!("{START}{metadata}"));
            recorder.consume(&format!("{FINISH}{event}"));
            recorder.finish(&Ok(DownloadOutcome::Completed)).unwrap();
        }
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_ne!(rows[0].video_url, rows[1].video_url);
        assert!(rows.iter().all(|entry| entry.status == Status::Skipped));
    }

    #[test]
    fn preflight_errors_and_empty_playlists_use_job_rows_without_diagnostics() {
        let dir = FixtureDirectory::new("history-before-metadata");
        let path = dir.0.join("history.jsonl");
        assert!(read(&path).unwrap().is_empty());
        recorder(&dir)
            .finish(&Err("private diagnostics".into()))
            .unwrap();
        let mut empty = recorder(&dir);
        empty.consume(&format!("{PLAYLIST}{}", json!({"title":"Empty list"})));
        empty.finish(&Ok(DownloadOutcome::Completed)).unwrap();
        let rows = read(&path).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, Status::Skipped);
        assert_eq!(rows[0].playlist_title.as_deref(), Some("Empty list"));
        assert_eq!(rows[1].status, Status::Failed);
        assert_eq!(
            rows[1].playlist_url.as_deref(),
            Some("https://www.youtube.com/playlist?list=the-list")
        );
        assert!(rows[1].video_url.is_none());
        assert!(!fs::read_to_string(path).unwrap().contains("private"));
        assert!(page_url("https://alice:secret@www.youtube.com/watch?v=the-video01").is_none());
        assert!(page_url("file:///tmp/video.mp4").is_none());
    }

    #[test]
    fn download_redraw_after_error_prefix_keeps_diagnostic() {
        let dir = FixtureDirectory::new("history-redraw");
        let mut rec = recorder(&dir);
        rec.consume("ERROR: \r[download] Got error: No such file or directory: /private/media");
        rec.finish(&Err("failure".into())).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(
            rows[0].error.as_deref(),
            Some("[download] Got error: No such file or directory: [redacted]")
        );
    }

    #[test]
    fn invalid_config_option_preserves_the_reason() {
        let dir = FixtureDirectory::new("history-config");
        let mut rec = recorder(&dir);
        rec.consume("yt-dlp: error: no such option: --old-flag");
        rec.finish(&Err("Download failed (exit status: 2):".into()))
            .unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(
            rows[0].error.as_deref(),
            Some("no such option: [details omitted]")
        );
    }

    #[test]
    fn incomplete_history_is_preserved_when_an_append_fails() {
        let dir = FixtureDirectory::new("history-incomplete");
        let path = dir.0.join("history.jsonl");
        fs::write(&path, b"{").unwrap();
        assert!(recorder(&dir).finish(&Err("failure".into())).is_err());
        assert_eq!(fs::read(path).unwrap(), b"{");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn downloader_preserves_live_diagnostics_and_saves_the_failure() {
        let dir = FixtureDirectory::new("history-pipes");
        let mut recorder = recorder(&dir);
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            printf '%s\n' '__YT_DLP_GUI_START__ {"title":"Example","channel":"Creator"}'
            printf '%s\n' '[download] 50%'
            printf '%s\n' 'ERROR: conversion failed' >&2
            exit 1
        "#,
        ]);
        let (_sender, receiver) = tokio::sync::oneshot::channel();
        let progress = std::sync::Mutex::new(Vec::new());
        let result = crate::run_download(
            command,
            |line| progress.lock().unwrap().push(line),
            receiver,
            Some(&mut recorder),
        )
        .await;
        assert!(result.as_ref().unwrap_err().contains("conversion failed"));
        assert!(
            progress
                .lock()
                .unwrap()
                .iter()
                .any(|line| line == "[download] 50%")
        );
        recorder.finish(&result).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, Status::Failed);
        assert_eq!(rows[0].title.as_deref(), Some("Example"));
        assert_eq!(rows[0].channel.as_deref(), Some("Creator"));
        assert_eq!(rows[0].error.as_deref(), Some("conversion failed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rapid_playlist_errors_remain_with_their_items_across_both_streams() {
        let dir = FixtureDirectory::new("history-errors");
        let mut recorder = recorder(&dir);
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args([
            "-c",
            r#"
            printf '%s\n' '[download] Downloading item 1 of 4'
            printf '%s\n' 'ERROR: [youtube] First: Video unavailable' >&2
            printf '%s\n' '[download] Downloading item 2 of 4'
            printf '%s\n' '__YT_DLP_GUI_START__ {"title":"Second"}'
            printf '%s\n' 'ERROR: Postprocessing: Conversion failed' >&2
            printf '%s\n' '[download] Downloading item 3 of 4'
            printf '%s\n' '__YT_DLP_GUI_START__ {"title":"Third"}'
            printf '%s\n' '__YT_DLP_GUI_FINISH__ {"__real_download":true}'
            printf '%s\n' '[download] Downloading item 4 of 4'
            printf '%s\n' 'ERROR: [youtube] Fourth: Private video' >&2
            exit 1
            "#,
        ]);
        let (_sender, receiver) = tokio::sync::oneshot::channel();
        let result = crate::run_download(command, |_| {}, receiver, Some(&mut recorder)).await;
        assert!(result.is_err());
        recorder.finish(&result).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[3].playlist_index, None);
        assert_eq!(
            rows[3].error.as_deref(),
            Some("[youtube] First: Video unavailable")
        );
        assert_eq!(rows[2].title.as_deref(), Some("Second"));
        assert_eq!(
            rows[2].error.as_deref(),
            Some("Postprocessing: Conversion failed")
        );
        assert_eq!(rows[1].status, Status::Success);
        assert!(rows[1].error.is_none());
        assert_eq!(rows[0].playlist_index, None);
        assert_eq!(
            rows[0].error.as_deref(),
            Some("[youtube] Fourth: Private video")
        );
    }

    #[test]
    fn only_bounded_redacted_error_text_reaches_history() {
        let dir = FixtureDirectory::new("history-redact");
        let path = dir.0.join("history.jsonl");
        let mut recorder = recorder(&dir);
        for (index, text) in [
            "Failed: https://user:private@example.test/media?sig=private HTTP Error 403",
            "Forbidden Cookie: SID=private; OTHER=private",
            "Denied Authorization: Bearer private",
            "Bad request --cookies /tmp/private.txt",
            "Failed token=private",
        ]
        .into_iter()
        .enumerate()
        {
            recorder.consume(&format!("[download] Downloading item {} of 5", index + 1));
            recorder.consume(&format!("ERROR: {text}"));
        }
        recorder.finish(&Err("raw private details".into())).unwrap();
        let bytes = fs::read_to_string(&path).unwrap();
        assert!(!bytes.contains("private"));
        assert!(!bytes.contains("example.test/media"));
        assert!(bytes.contains("HTTP Error 403"));
        assert!(safe_error("bad\u{1b}[31m").is_none());
        assert!(safe_error(&"word ".repeat(200)).unwrap().chars().count() <= 500);
    }

    #[test]
    fn older_history_loads_and_preflight_details_exclude_raw_output() {
        let dir = FixtureDirectory::new("history-legacy");
        let path = dir.0.join("history.jsonl");
        fs::write(&path, "{\"status\":\"failed\",\"timestamp_ms\":123}\n").unwrap();
        let rows = read(&path).unwrap();
        assert!(rows[0].error.is_none());
        recorder(&dir)
            .finish(&Err("FFmpeg failed its version check (1). private".into()))
            .unwrap();
        let rows = read(&path).unwrap();
        assert_eq!(
            rows[0].error.as_deref(),
            Some("FFmpeg failed its version check")
        );
        assert!(!fs::read_to_string(path).unwrap().contains("private"));
    }

    #[test]
    fn a_final_failed_item_is_kept_even_if_the_downloader_ignores_errors() {
        let dir = FixtureDirectory::new("history-ignored");
        let mut recorder = recorder(&dir);
        recorder.consume("[download] Downloading item 1 of 1");
        recorder.consume("ERROR: Video unavailable");
        recorder.finish(&Ok(DownloadOutcome::Completed)).unwrap();
        let rows = read(&dir.0.join("history.jsonl")).unwrap();
        assert_eq!(rows[0].status, Status::Failed);
        assert_eq!(rows[0].error.as_deref(), Some("Video unavailable"));
    }
}
