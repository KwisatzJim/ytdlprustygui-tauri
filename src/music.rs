use serde::{Deserialize, Serialize};
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fields {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub year: String,
    pub track: String,
    pub disc: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Candidate {
    pub fields: Fields,
    pub recording_id: String,
    pub release_id: String,
    pub reason: String,
    pub confident: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    pub recording_id: String,
    pub release_id: String,
    pub fields: Fields,
    pub digest: String,
    pub duration: f64,
    pub has_art: bool,
}

use crate::{catalog, history, tags};
use base64::Engine;
use std::{
    collections::{HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
pub(crate) struct Session {
    pub(crate) allowed: Mutex<HashSet<PathBuf>>,
    reviews: Mutex<HashMap<PathBuf, (String, Vec<Candidate>)>>,
    art: Mutex<HashMap<String, Vec<u8>>>,
}
type Res<T> = Result<T, String>;
fn session_error<T>(_: T) -> String {
    "Music session interrupted. Please reopen the app.".into()
}
fn mp3(p: &Path) -> bool {
    p.is_absolute()
        && p.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp3"))
}
// Resolve a selected folder alias once, including ~/tempDir on macOS.
// Keep the final component unchanged so the tag writer can reject a file symlink.
pub(crate) fn selected_path(p: &Path) -> Option<PathBuf> {
    if !mp3(p) {
        return None;
    }
    let file = p.parent()?.canonicalize().ok()?.join(p.file_name()?);
    file.symlink_metadata().ok()?.is_file().then_some(file)
}
fn authorized(app: &AppHandle, path: &str) -> Res<PathBuf> {
    let p = PathBuf::from(path);
    if !mp3(&p)
        || !app
            .state::<Session>()
            .allowed
            .lock()
            .map_err(session_error)?
            .contains(&p)
    {
        return Err("Choose this MP3 again before continuing.".into());
    }
    Ok(p)
}
async fn background<T: Send + 'static>(f: impl FnOnce() -> Res<T> + Send + 'static) -> Res<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(session_error)?
}

#[tauri::command]
pub async fn music_pick(app: AppHandle) -> Res<Vec<String>> {
    background(move || {
        let paths = app
            .dialog()
            .file()
            .add_filter("MP3 audio", &["mp3"])
            .blocking_pick_files()
            .unwrap_or_default();
        let mut out = vec![];
        for path in paths {
            let p = path.into_path().map_err(|_| "Select a local MP3 file.")?;
            if let Some(p) = selected_path(&p)
                && let Some(name) = p.to_str()
            {
                out.push(name.to_owned());
            }
        }
        app.state::<Session>()
            .allowed
            .lock()
            .map_err(session_error)?
            .extend(out.iter().map(PathBuf::from));
        Ok(out)
    })
    .await
}
#[tauri::command]
pub async fn music_recent(app: AppHandle) -> Res<Vec<serde_json::Value>> {
    background(move || {
        let entries: Vec<_> = history::music_files(&app)?
            .into_iter()
            .filter_map(|mut e| {
                let resolved = selected_path(Path::new(e["path"].as_str()?))?;
                e["path"] = serde_json::Value::String(resolved.to_str()?.to_owned());
                Some(e)
            })
            .collect();
        app.state::<Session>()
            .allowed
            .lock()
            .map_err(session_error)?
            .extend(
                entries
                    .iter()
                    .filter_map(|e| e["path"].as_str())
                    .map(PathBuf::from),
            );
        Ok(entries)
    })
    .await
}
#[tauri::command]
pub async fn music_tools() -> bool {
    tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("fpcalc")
            .arg("-version")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .is_ok_and(|r| r.is_ok_and(|o| o.status.success()))
}
#[tauri::command]
pub async fn music_inspect(app: AppHandle, path: String) -> Res<Snapshot> {
    let p = authorized(&app, &path)?;
    background(move || tags::inspect(&p)).await
}
fn checked(p: &Path, digest: &str) -> Res<Snapshot> {
    let snap = tags::inspect(p)?;
    if snap.digest != digest {
        return Err("File changed. Inspect it again before continuing.".into());
    }
    Ok(snap)
}
#[tauri::command]
pub async fn music_lookup(
    app: AppHandle,
    path: String,
    digest: String,
    query: Fields,
    api_key: String,
    use_saved_key: Option<bool>,
    user_key: Option<String>,
    use_saved_user_key: Option<bool>,
) -> Res<serde_json::Value> {
    let p = authorized(&app, &path)?;
    background(move || {
        let snap = checked(&p, &digest)?;
        let keys = crate::keychain::lookup_keys(
            (&api_key, use_saved_key.unwrap_or(false)),
            (
                user_key.as_deref().unwrap_or_default(),
                use_saved_user_key.unwrap_or(false),
            ),
        )?;
        let (candidates, warnings) = catalog::lookup(&p, &query, snap.duration, keys.as_ref())?;
        app.state::<Session>()
            .reviews
            .lock()
            .map_err(session_error)?
            .insert(p, (digest, candidates.clone()));
        Ok(serde_json::json!({"candidates":candidates,"warnings":warnings}))
    })
    .await
}

fn valid_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}
fn trusted_art(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.host_str().is_some_and(|h| {
            h == "coverartarchive.org" || h == "archive.org" || h.ends_with(".archive.org")
        })
}
fn cover(bytes: &[u8]) -> Res<Vec<u8>> {
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Unreadable cover")?;
    let (w, h) = reader.into_dimensions().map_err(|_| "Invalid cover art")?;
    if w == 0 || h == 0 || w > 1600 || h > 1600 {
        return Err("Cover dimensions outside safe limit".into());
    }
    let img = image::load_from_memory(bytes).map_err(|_| "Unreadable cover art")?;
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 92)
        .encode_image(&img.to_rgb8())
        .map_err(|_| "Cannot prepare album art")?;
    Ok(buf)
}
fn fetch_cover(id: &str) -> Res<Option<Vec<u8>>> {
    if !valid_id(id) {
        return Err("Invalid MusicBrainz release identifier".into());
    }
    let client = reqwest::blocking::Client::builder()
        .user_agent(concat!(
            "YTDLPRustyGUI/",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/KwisatzJim/ytdlprustygui-tauri)"
        ))
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::custom(|a| {
            if a.previous().len() < 6 && trusted_art(a.url()) {
                a.follow()
            } else {
                a.stop()
            }
        }))
        .build()
        .map_err(|_| "Could not initialize cover art service")?;
    let response = client
        .get(format!(
            "https://coverartarchive.org/release/{id}/front-500"
        ))
        .send()
        .map_err(|_| "Cover Art Archive unavailable")?;
    if response.status().as_u16() == 404 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("Cover art unavailable ({})", response.status()));
    }
    let mut bytes = Vec::new();
    response
        .take(4_000_001)
        .read_to_end(&mut bytes)
        .map_err(|_| "Incomplete cover image")?;
    if bytes.len() > 4_000_000 {
        return Err("Cover image too large".into());
    }
    cover(&bytes).map(Some)
}
#[tauri::command]
pub async fn music_art(app: AppHandle, release_id: String) -> Res<Option<String>> {
    background(move || {
        let state = app.state::<Session>();
        if !state
            .reviews
            .lock()
            .map_err(session_error)?
            .values()
            .any(|(_, cs)| cs.iter().any(|c| c.release_id == release_id))
        {
            return Err("Refresh the recording match first.".into());
        }
        let cached = state
            .art
            .lock()
            .map_err(session_error)?
            .get(&release_id)
            .cloned();
        let Some(data) = (match cached {
            Some(data) => Some(data),
            None => fetch_cover(&release_id)?,
        }) else {
            return Ok(None);
        };
        let url = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&data)
        );
        let mut cache = state.art.lock().map_err(session_error)?;
        if cache.len() >= 32 && !cache.contains_key(&release_id) {
            cache.clear()
        }
        cache.insert(release_id, data);
        Ok(Some(url))
    })
    .await
}
#[tauri::command]
pub async fn music_apply(
    app: AppHandle,
    path: String,
    digest: String,
    candidate: Candidate,
    overwrite: bool,
    artwork: bool,
) -> Res<String> {
    let p = authorized(&app, &path)?;
    background(move || {
        let state = app.state::<Session>();
        if !state
            .reviews
            .lock()
            .map_err(session_error)?
            .get(&p)
            .is_some_and(|(d, cs)| d == &digest && cs.contains(&candidate))
        {
            return Err("The proposed tags changed. Refresh this match before saving.".into());
        }
        let art = if artwork {
            Some(
                state
                    .art
                    .lock()
                    .map_err(session_error)?
                    .get(&candidate.release_id)
                    .cloned()
                    .ok_or("Preview the artwork again before saving.")?,
            )
        } else {
            None
        };
        let snap = checked(&p, &digest)?;
        let backup = tags::apply(&p, &snap, &candidate, overwrite, art.as_deref())?;
        state.reviews.lock().map_err(session_error)?.remove(&p);
        crate::autotag::music_dismiss(app.clone(), path).map_err(|_| {
            format!(
                "Tags saved. Backup at {}. Dismiss the remaining review manually.",
                backup.display()
            )
        })?;
        Ok(backup.to_string_lossy().into_owned())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn art_boundaries() {
        assert!(valid_id("dcd4b0af-6111-3ec0-a7ff-b0ae5b42dd50"));
        assert!(!valid_id("../../etc"));
        for url in [
            "http://archive.org/",
            "https://evilarchive.org/",
            "https://archive.org.attacker.invalid/",
            "https://archive.org:8443/",
        ] {
            assert!(!trusted_art(&url.parse().unwrap()))
        }
        assert!(trusted_art(
            &"https://ia800.us.archive.org/file".parse().unwrap()
        ));
        assert!(cover(b"<html>error</html>").is_err());
        let mut image = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(12, 12)
            .write_to(&mut image, image::ImageFormat::Png)
            .unwrap();
        let data = cover(image.get_ref()).unwrap();
        assert!(data.starts_with(&[255, 216]));
    }
    #[cfg(unix)]
    #[test]
    fn selected_folder_alias_is_resolved_but_file_alias_is_rejected() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().canonicalize().unwrap();
        let file = dir.join("test.mp3");
        std::fs::write(&file, b"test").unwrap();
        symlink(&dir, dir.join("alias")).unwrap();
        symlink(&file, dir.join("other.mp3")).unwrap();
        assert_eq!(selected_path(&dir.join("alias/test.mp3")), Some(file));
        assert!(selected_path(&dir.join("other.mp3")).is_none());
    }
    #[test]
    fn allowed_extensions() {
        assert!(mp3(&std::env::temp_dir().join("track.MP3")));
        assert!(!mp3(Path::new("relative.mp3")));
        assert!(!mp3(&std::env::temp_dir().join("video.mp4")));
    }
}
