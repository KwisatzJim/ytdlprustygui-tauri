use crate::{
    keychain::Keys,
    music::{Candidate, Fields},
};
use reqwest::blocking::{Client, RequestBuilder};
use serde_json::Value;
use std::{
    collections::{HashSet, VecDeque},
    io::Read,
    path::Path,
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

const MUSICBRAINZ: &str = "https://musicbrainz.org/ws/2/recording";
const ACOUSTID: &str = "https://api.acoustid.org/v2/lookup";
const RESPONSE_LIMIT: u64 = 2 * 1024 * 1024;
const CACHE_LIFETIME: Duration = Duration::from_secs(300);

// Serialize requests per service, including cache misses from concurrent jobs.
// Keep only MusicBrainz searches in memory. A fingerprint and both AcoustID keys are
// sent in a POST request and never become a cache key or a diagnostic.
#[derive(Default)]
struct Service {
    next: Option<Instant>,
    cache: VecDeque<(Instant, String, Value)>,
}

static MUSIC: Mutex<Service> = Mutex::new(Service {
    next: None,
    cache: VecDeque::new(),
});
static FINGERPRINTS: Mutex<Service> = Mutex::new(Service {
    next: None,
    cache: VecDeque::new(),
});

fn retry_after(
    status: u16,
    header: Option<&str>,
    retry: &mut Option<RequestBuilder>,
) -> (Duration, Option<RequestBuilder>) {
    let delay = header
        .and_then(|seconds| seconds.parse::<u64>().ok())
        .unwrap_or(10)
        .clamp(2, 3600);
    // Retry a temporary MusicBrainz outage once. Avoid waiting through longer
    // pauses and never retry a 429.
    let next = if status == 503 && delay <= 15 {
        retry.take()
    } else {
        None
    };
    (Duration::from_secs(delay), next)
}

fn request(builder: RequestBuilder, query: Option<&str>) -> Result<Value, String> {
    let (service, name, interval) = if query.is_some() {
        (&MUSIC, "MusicBrainz", Duration::from_millis(1100))
    } else {
        (&FINGERPRINTS, "AcoustID", Duration::from_millis(400))
    };
    let mut state = service.lock().map_err(|_| "Catalog service unavailable")?;
    state
        .cache
        .retain(|(time, _, _)| time.elapsed() < CACHE_LIFETIME);
    if let Some(key) = query
        && let Some((_, _, value)) = state.cache.iter().find(|(_, q, _)| q == key)
    {
        return Ok(value.clone());
    }
    if let Some(wait) = state
        .next
        .and_then(|t| t.checked_duration_since(Instant::now()))
    {
        if wait > interval {
            return Err(format!("{name} is busy. Please try again later."));
        }
        thread::sleep(wait);
    }
    let mut retry = query.and_then(|_| builder.try_clone());
    let mut current = builder;
    let response = loop {
        state.next = Some(Instant::now() + interval);
        let response = current
            .send()
            .map_err(|_| format!("Could not reach {name}."))?;
        let status = response.status();
        if !matches!(status.as_u16(), 429 | 503) {
            break response;
        }
        let (delay, next) = retry_after(
            status.as_u16(),
            response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()),
            &mut retry,
        );
        state.next = Some(Instant::now() + delay);
        if let Some(next) = next {
            drop(response);
            thread::sleep(delay);
            current = next;
            continue;
        }
        return Err(format!("{name} is busy. Please try again later."));
    };
    let status = response.status();
    let http_error = || format!("{name} returned HTTP {}.", status.as_u16());
    if !status.is_success() && !(query.is_none() && status.is_client_error()) {
        return Err(http_error());
    }
    let mut data = Vec::new();
    response
        .take(RESPONSE_LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| format!("Could not read the {name} response."))?;
    if data.len() as u64 > RESPONSE_LIMIT {
        return Err(format!("{name} returned too much data."));
    }
    let value: Value = serde_json::from_slice(&data).map_err(|_| {
        if status.is_success() {
            format!("Invalid {name} response.")
        } else {
            http_error()
        }
    })?;
    if !status.is_success() {
        return Err(user_key_error(&value).unwrap_or_else(http_error));
    }
    if let Some(key) = query {
        if !value.is_object() {
            return Err("MusicBrainz did not return a valid response.".into());
        }
        if state.cache.len() == 16 {
            state.cache.pop_front();
        }
        state
            .cache
            .push_back((Instant::now(), key.to_owned(), value.clone()));
    }
    Ok(value)
}

fn fingerprint(path: &Path) -> Result<(String, String), String> {
    let mut child = Command::new("fpcalc")
        .arg("-json")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Install Chromaprint (fpcalc) to identify tracks by sound.")?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() < Duration::from_secs(30) => {
                thread::sleep(Duration::from_millis(40));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("The local audio fingerprint could not be calculated.".into());
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|_| "Could not read the audio fingerprint.")?;
    // Some versions of fpcalc signal an early end of file after printing a
    // valid fingerprint. Check the returned data rather than the exit code.
    parse_fingerprint(&output.stdout)
}

fn parse_fingerprint(data: &[u8]) -> Result<(String, String), String> {
    let info: Value =
        serde_json::from_slice(data).map_err(|_| "No audio fingerprint was produced.")?;
    let seconds = info["duration"]
        .as_f64()
        .filter(|n| *n >= 1.0 && *n < 86400.0)
        .ok_or("The fingerprint has no usable duration.")?;
    let code = info["fingerprint"]
        .as_str()
        .filter(|s| {
            (8..=16384).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_=".contains(&b))
        })
        .ok_or("The audio fingerprint is incomplete.")?;
    Ok((seconds.round().to_string(), code.to_owned()))
}

fn id(value: &Value) -> Option<&str> {
    value["id"].as_str().filter(|s| {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    })
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn fingerprint_request(
    client: &Client,
    keys: &Keys,
    duration: &str,
    fingerprint: &str,
) -> Result<RequestBuilder, String> {
    let sensitive = |key: &str| {
        let mut header =
            reqwest::header::HeaderValue::from_str(key).map_err(|_| "Check your AcoustID keys.")?;
        header.set_sensitive(true);
        Ok::<_, String>(header)
    };
    Ok(client
        .post(ACOUSTID)
        .header("Acoustid-App-Key", sensitive(&keys.application)?)
        .header("Acoustid-User-Key", sensitive(&keys.user)?)
        .form(&[
            ("format", "json"),
            ("meta", "recordingids"),
            ("duration", duration),
            ("fingerprint", fingerprint),
        ]))
}

fn fingerprint_response(client: &Client, path: &Path, keys: &Keys) -> Result<Value, String> {
    let (duration, fingerprint) = fingerprint(path)?;
    request(
        fingerprint_request(client, keys, &duration, &fingerprint)?,
        None,
    )
}

fn user_key_error(data: &Value) -> Option<String> {
    let code = &data["error"]["code"];
    (code == 21 || code == "21" || code == "user_key_required")
        .then(|| "AcoustID requires a user key. Enter your AcoustID user key.".into())
}

const PLAUSIBLE_SCORE: f64 = 0.75;
const AUTOMATIC_SCORE: f64 = 0.90;

fn recording_ids(data: &Value) -> Result<Vec<String>, String> {
    if data["status"] != "ok" {
        return Err(user_key_error(data).unwrap_or_else(|| {
            "AcoustID lookup failed. Check your application and user keys.".into()
        }));
    }
    let mut ids = Vec::new();
    for result in array(&data["results"]) {
        if result["score"].as_f64().unwrap_or_default() < PLAUSIBLE_SCORE {
            continue;
        }
        for recording in array(&result["recordings"]) {
            if let Some(id) = id(recording)
                && !ids.iter().any(|s| s == id)
            {
                ids.push(id.to_owned());
            }
        }
    }
    if ids.is_empty() {
        return Err("AcoustID found no reliable recording for this fingerprint.".into());
    }
    Ok(ids)
}

fn automatic_recordings(data: &Value) -> Result<Vec<(String, f64)>, String> {
    let mut recordings = Vec::<(String, f64)>::new();
    for recording in recording_ids(data)? {
        recordings.push((recording, 0.0));
    }
    for result in array(&data["results"]) {
        let score = result["score"]
            .as_f64()
            .filter(|score| (0.0..=1.0).contains(score))
            .ok_or("AcoustID returned an invalid match score.")?;
        if score < PLAUSIBLE_SCORE {
            continue;
        }
        let entries = array(&result["recordings"]);
        if entries.is_empty() || entries.iter().any(|item| id(item).is_none()) {
            return Err("AcoustID returned an incomplete recording match.".into());
        }
        for (recording, best) in &mut recordings {
            if entries
                .iter()
                .any(|entry| id(entry) == Some(recording.as_str()))
            {
                *best = best.max(score);
            }
        }
    }
    // The search endpoint is limited to eight IDs. Never silently discard a contender.
    if recordings.len() > 8 {
        return Err("AcoustID found too many possible recordings. Choose the correct one.".into());
    }
    if !recordings
        .iter()
        .any(|(_, score)| *score >= AUTOMATIC_SCORE)
    {
        return Err("AcoustID could not identify the recording confidently.".into());
    }
    Ok(recordings)
}

fn phrase(value: &str) -> String {
    // Lucene quoted phrases still need literal quotes and backslashes escaped.
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(180)
        .collect::<String>()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
}

fn search(query: &Fields, ids: &[String]) -> Result<String, String> {
    if !ids.is_empty() {
        return Ok(ids
            .iter()
            .take(8)
            .map(|id| format!("rid:{id}"))
            .collect::<Vec<_>>()
            .join(" OR "));
    }
    let title = phrase(&query.title);
    if title.is_empty() {
        return Err("Enter a track title or use an AcoustID fingerprint.".into());
    }
    let mut terms = vec![format!("recording:\"{title}\"")];
    for (field, value) in [("artist", &query.artist), ("release", &query.album)] {
        let text = phrase(value);
        if !text.is_empty() {
            terms.push(format!("{field}:\"{text}\""));
        }
    }
    Ok(terms.join(" AND "))
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(500)
        .collect()
}

fn credit(value: &Value) -> String {
    array(&value["artist-credit"])
        .iter()
        .map(|part| {
            let mut name = text(&part["name"]);
            if name.is_empty() {
                name = text(&part["artist"]["name"]);
            }
            name.push_str(part["joinphrase"].as_str().unwrap_or_default());
            name
        })
        .collect()
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    let a = normalized(a);
    !a.is_empty() && a == normalized(b)
}

fn number(value: &str) -> Option<u64> {
    value
        .split('/')
        .next()?
        .trim()
        .parse::<u64>()
        .ok()
        .filter(|number| *number > 0)
}

fn match_number(input: &str, candidate: &str) -> bool {
    input.trim().is_empty() || number(input).is_some_and(|n| Some(n) == number(candidate))
}

fn year(release: &Value) -> String {
    let date = release["date"].as_str().unwrap_or_default();
    date.split('-')
        .next()
        .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or_default()
        .to_owned()
}

fn candidates(data: &Value, query: &Fields, duration: f64, ids: &[String]) -> Vec<Candidate> {
    ranked_candidates(data, query, duration, ids, false)
        .into_iter()
        .map(|item| item.candidate)
        .take(30)
        .collect()
}

fn matches_hint(hint: &str, value: &str) -> bool {
    let canonical = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    };
    hint.trim().is_empty() || canonical(hint) == canonical(value)
}

fn matches_hints(query: &Fields, fields: &Fields) -> bool {
    matches_hint(&query.title, &fields.title)
        && matches_hint(&query.artist, &fields.artist)
        && matches_hint(&query.album, &fields.album)
        && matches_hint(&query.album_artist, &fields.album_artist)
        && matches_hint(&query.year, &fields.year)
        && match_number(&query.track, &fields.track)
        && match_number(&query.disc, &fields.disc)
}

// Missing details cannot rule out another edition. Only a known mismatch
// excludes it from consideration before the completeness check.
fn compatible_hints(query: &Fields, fields: &Fields) -> bool {
    let mut known = query.clone();
    for (hint, value) in [
        (&mut known.album, &fields.album),
        (&mut known.album_artist, &fields.album_artist),
        (&mut known.year, &fields.year),
        (&mut known.track, &fields.track),
        (&mut known.disc, &fields.disc),
    ] {
        if value.trim().is_empty() {
            hint.clear();
        }
    }
    matches_hints(&known, fields)
}

struct Match {
    candidate: Candidate,
    official: bool,
    difference: Option<f64>,
    matching_titles: bool,
}

fn ranked_candidates(
    data: &Value,
    query: &Fields,
    duration: f64,
    ids: &[String],
    automatic: bool,
) -> Vec<Match> {
    let recordings = array(&data["recordings"]);
    let complete = data["count"].as_u64() == Some(recordings.len() as u64);
    let mut results = Vec::new();
    let mut seen = HashSet::new();
    for rec in recordings {
        let Some(recording_id) = id(rec) else {
            continue;
        };
        if !ids.is_empty() && !ids.iter().any(|s| s == recording_id) {
            continue;
        }
        let artist = credit(rec);
        let title = text(&rec["title"]);
        if title.is_empty() || artist.trim().is_empty() {
            continue;
        }
        for release in array(&rec["releases"]) {
            let Some(release_id) = id(release) else {
                continue;
            };
            let album = text(&release["title"]);
            let album_artist = credit(release);
            for medium in array(&release["media"]) {
                let disc = medium["position"]
                    .as_u64()
                    .filter(|n| *n > 0)
                    .map(|n| n.to_string())
                    .unwrap_or_default();
                let tracks = array(&medium["track"]);
                for track in tracks {
                    let mut track_title = text(&track["title"]);
                    if track_title.is_empty() {
                        track_title = title.clone();
                    }
                    let track_no = number(&text(&track["number"]))
                        .or_else(|| track["position"].as_u64().filter(|n| *n > 0))
                        .or_else(|| {
                            if tracks.len() != 1 {
                                return None;
                            }
                            medium["track-offset"].as_u64()?.checked_add(1)
                        })
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    if !automatic
                        && !seen.insert((recording_id, release_id, disc.clone(), track_no.clone()))
                    {
                        continue;
                    }
                    let matching_titles =
                        !text(&track["title"]).is_empty() && matches_hint(&title, &track_title);
                    let fields = Fields {
                        title: track_title,
                        artist: artist.clone(),
                        album: album.clone(),
                        album_artist: album_artist.clone(),
                        year: year(release),
                        track: track_no,
                        disc: disc.clone(),
                    };
                    let length = track["length"].as_f64().or_else(|| rec["length"].as_f64());
                    let difference = length.map(|ms| (duration - ms / 1000.0).abs());
                    let duration_ok = difference.is_some_and(|d| d <= 2.0 && duration > 0.0)
                        && length.is_some_and(|ms| ms > 0.0);
                    if automatic
                        && (!compatible_hints(query, &fields)
                            || (length.is_some_and(|ms| ms > 0.0)
                                && difference.is_some_and(|d| d > 5.0)))
                    {
                        continue;
                    }
                    let artist_ok = same(&fields.artist, &query.artist);
                    let title_ok = same(&fields.title, &query.title);
                    let album_ok = same(&fields.album, &query.album);
                    let matching_tags = title_ok
                        && artist_ok
                        && album_ok
                        && (query.year.trim().is_empty() || query.year.trim() == fields.year)
                        && (query.album_artist.trim().is_empty()
                            || same(&fields.album_artist, &query.album_artist))
                        && match_number(&query.track, &fields.track)
                        && match_number(&query.disc, &fields.disc);
                    let score = 8 * u8::from(album_ok)
                        + 4 * u8::from(artist_ok)
                        + 4 * u8::from(title_ok)
                        + 2 * u8::from(duration_ok)
                        + u8::from(matching_tags);
                    let tags_match = if automatic {
                        !fields.album.is_empty()
                    } else {
                        ids.is_empty() && matching_tags
                    };
                    let confident = complete
                        && tags_match
                        && (automatic || duration_ok)
                        && release["status"] == "Official"
                        && !fields.track.is_empty()
                        && !fields.disc.is_empty()
                        && !fields.year.is_empty();
                    let source = if ids.is_empty() {
                        "MusicBrainz"
                    } else {
                        "AcoustID fingerprint"
                    };
                    let reason = match difference {
                        Some(d) => format!("{source} · duration differs by {d:.1} s"),
                        None => format!("{source} · duration unavailable"),
                    };
                    results.push((
                        score,
                        Match {
                            official: release["status"] == "Official",
                            difference: difference.filter(|_| length.is_some_and(|ms| ms > 0.0)),
                            matching_titles,
                            candidate: Candidate {
                                recording_id: recording_id.into(),
                                release_id: release_id.into(),
                                fields,
                                reason,
                                confident,
                            },
                        },
                    ));
                }
            }
        }
    }
    // Count all matching editions before limiting the manual preview list.
    if !automatic
        && results
            .iter()
            .filter(|(_, c)| c.candidate.confident)
            .count()
            != 1
    {
        for (_, candidate) in &mut results {
            candidate.candidate.confident = false;
        }
    }
    results.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    results
        .into_iter()
        .map(|(_, candidate)| candidate)
        .collect()
}

fn verify_recordings(data: &Value, recordings: &[(String, f64)]) -> Result<(), String> {
    let records = array(&data["recordings"]);
    if records.len() != recordings.len()
        || data["count"].as_u64() != Some(records.len() as u64)
        || data["offset"].as_u64().unwrap_or(0) != 0
        || recordings.iter().any(|(key, _)| {
            records
                .iter()
                .filter(|r| id(r) == Some(key.as_str()))
                .count()
                != 1
        })
    {
        return Err("MusicBrainz returned incomplete or conflicting recording results.".into());
    }
    for record in records {
        let releases = array(&record["releases"]);
        if text(&record["title"]).is_empty()
            || credit(record).trim().is_empty()
            || releases.is_empty()
            || record["release-count"]
                .as_u64()
                .is_some_and(|count| count != releases.len() as u64)
            || releases.iter().any(|release| {
                id(release).is_none()
                    || release["status"].as_str().is_none_or(str::is_empty)
                    || array(&release["media"]).is_empty()
                    || array(&release["media"])
                        .iter()
                        .any(|medium| array(&medium["track"]).is_empty())
            })
        {
            return Err("MusicBrainz returned incomplete release details.".into());
        }
    }
    Ok(())
}

fn confirm_album_artist(
    candidate: &mut Candidate,
    query: &Fields,
    lookup: &mut impl FnMut(&str) -> Result<Value, String>,
) -> Result<(), String> {
    if !candidate.fields.album_artist.trim().is_empty() {
        return Ok(());
    }
    // A recording's artist may differ from the release credit on a compilation.
    let release = lookup(&candidate.release_id)?;
    let artist = credit(&release);
    if id(&release) != Some(candidate.release_id.as_str())
        || release["status"] != "Official"
        || text(&release["title"]) != candidate.fields.album
        || year(&release) != candidate.fields.year
        || artist.trim().is_empty()
        || !matches_hint(&query.album_artist, &artist)
    {
        return Err("MusicBrainz could not confirm the album artist for this release.".into());
    }
    candidate.fields.album_artist = artist;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn automatic_candidate(
    data: &Value,
    query: &Fields,
    duration: f64,
    recordings: &[(String, f64)],
    playlist: &str,
    position: Option<u64>,
    neighbor: Option<&str>,
    mut release_lookup: impl FnMut(&str) -> Result<Value, String>,
) -> Result<Candidate, String> {
    verify_recordings(data, recordings)?;
    let ids = recordings
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let mut matches = ranked_candidates(data, query, duration, &ids, true);
    let mut context = "";
    // Playlist metadata can disambiguate editions of a recording. It cannot
    // establish that a different artist, cover or mix was the one downloaded.
    let Some(first) = matches.first() else {
        return Err("No recording agrees with the existing tags and duration.".into());
    };
    let recording = first.candidate.recording_id.clone();
    if matches
        .iter()
        .any(|item| item.candidate.recording_id != recording)
    {
        return Err("AcoustID found several possible recordings. Choose the correct one.".into());
    }
    // Release status governs which edition can supply tags. It says nothing
    // about whether a competing recording could be the one in the MP3.
    matches.retain(|item| item.official);
    if matches.is_empty() {
        return Err("No official release agrees with the existing tags and duration.".into());
    }
    let score = recordings
        .iter()
        .find(|(id, _)| id == &recording)
        .map(|(_, score)| *score)
        .unwrap_or_default();
    if score < AUTOMATIC_SCORE {
        return Err("The remaining recording has a weak AcoustID fingerprint.".into());
    }
    if matches.len() > 1
        && !playlist.trim().is_empty()
        && matches
            .iter()
            .any(|item| matches_hint(playlist, &item.candidate.fields.album))
    {
        // An arbitrary playlist name is neutral. Only a positive album match
        // provides evidence about the release.
        matches.retain(|item| {
            let album = &item.candidate.fields.album;
            album.is_empty() || matches_hint(playlist, album)
        });
        context = " · playlist album";
        if matches.len() > 1
            && let Some(index) = position.filter(|n| *n > 0)
            && matches.iter().all(|item| {
                item.candidate.fields.disc == "1"
                    && !item.candidate.fields.album.is_empty()
                    && !item.candidate.fields.track.is_empty()
            })
        {
            let at_position = |item: &Match| number(&item.candidate.fields.track) == Some(index);
            if matches.iter().any(at_position) {
                matches.retain(at_position);
                context = " · playlist album and track position";
            }
            if matches.len() > 1
                && let Some(id) = neighbor.filter(|s| !s.is_empty())
                && matches
                    .iter()
                    .any(|item| item.candidate.release_id == id && at_position(item))
            {
                matches.retain(|item| item.candidate.release_id == id && at_position(item));
                context = " · playlist position and previous track’s release";
            }
        }
    }
    for item in &mut matches {
        let candidate = &mut item.candidate;
        if !candidate.confident || duration <= 0.0 {
            return Err("MusicBrainz returned incomplete release details.".into());
        }
        confirm_album_artist(candidate, query, &mut release_lookup)?;
        let difference = item
            .difference
            .ok_or("MusicBrainz did not provide a track duration.")?;
        if difference > 2.0 {
            let corroborated = !query.title.is_empty()
                && !query.artist.is_empty()
                && (!query.album.is_empty()
                    || (!playlist.trim().is_empty()
                        && matches_hint(playlist, &candidate.fields.album)));
            let consistent_credit =
                matches_hint(&candidate.fields.artist, &candidate.fields.album_artist);
            if difference > 5.0
                || score < 0.95
                || !item.matching_titles
                || !(corroborated || consistent_credit)
            {
                return Err(
                    "The duration differs by more than two seconds. Check this recording.".into(),
                );
            }
        }
    }
    let mut chosen = matches.remove(0);
    if !matches.is_empty() {
        let mut ids = HashSet::from([chosen.candidate.release_id.clone()]);
        if matches.iter().any(|item| {
            item.candidate.fields != chosen.candidate.fields
                || !ids.insert(item.candidate.release_id.clone())
        }) {
            return Err("Choose a release. The available editions disagree about the tags.".into());
        }
        chosen.candidate.release_id.clear();
        context = " · identical tags across editions, release ID omitted";
    }
    let difference = chosen.difference.unwrap_or_default();
    chosen.candidate.reason = format!(
        "AcoustID {:.0}% · MusicBrainz official release · duration differs by {difference:.1} s{context}",
        score * 100.0
    );
    Ok(chosen.candidate)
}

fn recording_url(terms: &str) -> Result<reqwest::Url, String> {
    let mut url = reqwest::Url::parse(MUSICBRAINZ).map_err(|_| "Invalid MusicBrainz endpoint.")?;
    url.query_pairs_mut()
        .append_pair("query", terms)
        .append_pair("fmt", "json")
        .append_pair("limit", "25");
    // Use the same space encoding as MusicBrainz's documented examples.
    // Literal plus signs are already encoded as %2B by query_pairs_mut.
    if let Some(query) = url.query() {
        url.set_query(Some(&query.replace('+', "%20")));
    }
    Ok(url)
}

fn client() -> Result<Client, String> {
    Client::builder()
        .user_agent(concat!(
            "YTDLPRustyGUI/",
            env!("CARGO_PKG_VERSION"),
            " (https://github.com/KwisatzJim/ytdlprustygui-tauri)"
        ))
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|_| "Could not start the music lookup.".into())
}

fn recording_response(client: &Client, terms: &str) -> Result<Value, String> {
    let data = request(client.get(recording_url(terms)?), Some(terms))?;
    if !data["recordings"].is_array() {
        return Err("MusicBrainz did not return recording results.".into());
    }
    Ok(data)
}

fn release_response(client: &Client, release_id: &str) -> Result<Value, String> {
    let url =
        format!("https://musicbrainz.org/ws/2/release/{release_id}?inc=artist-credits&fmt=json");
    request(client.get(&url), Some(&url))
}

pub(crate) fn identify(path: &Path, keys: &Keys) -> Result<Vec<(String, f64)>, String> {
    automatic_recordings(&fingerprint_response(&client()?, path, keys)?)
}

pub fn automatic(
    recordings: &[(String, f64)],
    query: &Fields,
    duration: f64,
    playlist: &str,
    position: Option<u64>,
    neighbor: Option<&str>,
) -> Result<Candidate, String> {
    let client = client()?;

    let ids = recordings
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    let terms = search(query, &ids)?;
    let data = recording_response(&client, &terms)?;
    automatic_candidate(
        &data,
        query,
        duration,
        recordings,
        playlist,
        position,
        neighbor,
        |release_id| release_response(&client, release_id),
    )
}

pub fn lookup(
    path: &Path,
    query: &Fields,
    duration: f64,
    keys: Option<&Keys>,
) -> Result<(Vec<Candidate>, Vec<String>), String> {
    let client = client()?;
    let mut warnings = Vec::new();
    let mut ids = Vec::new();
    if let Some(keys) = keys {
        match fingerprint_response(&client, path, keys).and_then(|data| recording_ids(&data)) {
            Ok(found) => ids = found,
            Err(message) => warnings.push(message),
        }
    }
    let terms = search(query, &ids).map_err(|e| warnings.first().cloned().unwrap_or(e))?;
    let data = recording_response(&client, &terms)?;
    let matches = candidates(&data, query, duration, &ids);
    if matches.is_empty() {
        warnings.push("No release with matching track details was found.".into());
    }
    Ok((matches, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fingerprint_request_keeps_both_keys_in_sensitive_headers_only() {
        let keys = Keys {
            application: "demo-app".into(),
            user: "demo-user".into(),
        };
        let request = fingerprint_request(&client().unwrap(), &keys, "123", "fingerprint")
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(request.url().as_str(), ACOUSTID);
        for (header, key) in [
            ("Acoustid-App-Key", &keys.application),
            ("Acoustid-User-Key", &keys.user),
        ] {
            let value = &request.headers()[header];
            assert_eq!(value.to_str().unwrap(), key);
            assert!(value.is_sensitive());
            assert!(
                !request
                    .body()
                    .unwrap()
                    .as_bytes()
                    .unwrap()
                    .windows(key.len())
                    .any(|bytes| bytes == key.as_bytes())
            );
        }
    }

    #[test]
    fn manual_and_automatic_lookups_report_missing_user_keys_without_echoing_details() {
        let data = json!({"status":"error","error":{"code":21,"message":"private test value"}});
        let expected = "AcoustID requires a user key. Enter your AcoustID user key.";
        assert_eq!(recording_ids(&data).unwrap_err(), expected);
        assert_eq!(automatic_recordings(&data).unwrap_err(), expected);
    }

    #[test]
    fn preserves_literal_plus_signs_and_encodes_spaces_in_search() {
        let terms = "recording:\"A + B\" AND artist:\"First\"";
        let url = recording_url(terms).unwrap();
        assert!(url.as_str().contains("A%20%2B%20B"));
        assert_eq!(url.query_pairs().next().unwrap().1, terms);
    }

    #[test]
    fn temporary_outage_retries_once_and_respects_server_delays() {
        let client = Client::new();
        let mut retry = Some(client.get(MUSICBRAINZ));
        assert!(retry_after(429, Some("5"), &mut retry).1.is_none());
        assert!(retry_after(503, Some("60"), &mut retry).1.is_none());
        let (wait, next) = retry_after(503, None, &mut retry);
        assert_eq!(wait, Duration::from_secs(10));
        assert!(next.is_some());
        assert!(retry_after(503, Some("2"), &mut retry).1.is_none());
    }

    fn recording() -> Value {
        json!({
            "count": 1, "recordings": [{
                "id": "12345678-1234-4234-9234-123456789abc",
                "title": "Evening", "length": 182000,
                "artist-credit": [{"name": "First", "joinphrase": " & "}, {"name": "Second"}],
                "releases": [{
                    "id": "abcdef01-1234-4234-9234-123456789abc",
                    "status": "Official", "title": "Example", "date": "2024-03-20",
                    "artist-credit": [{"artist": {"name": "Various Artists"}}],
                    "media": [{"position": 2, "track-offset": 4, "track": [{"number":"5"}]}]
                }]
            }]
        })
    }

    fn query() -> Fields {
        Fields {
            title: "Evening".into(),
            artist: "First & Second".into(),
            album: "Example".into(),
            disc: "2/2".into(),
            track: "05/12".into(),
            ..Fields::default()
        }
    }

    #[test]
    fn extracts_release_credits_and_numbers_from_recording_search() {
        let data = recording();
        let item = &candidates(&data, &query(), 181.7, &[])[0];
        assert!(item.confident);
        assert_eq!(item.fields.artist, "First & Second");
        assert_eq!(item.fields.album_artist, "Various Artists");
        assert_eq!(item.fields.disc, "2");
        assert_eq!(item.fields.track, "5");
        assert_eq!(item.fields.year, "2024");
    }

    #[test]
    fn conflicting_editions_or_missing_evidence_require_review() {
        let mut data = recording();
        let mut other = data["recordings"][0]["releases"][0].clone();
        other["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        data["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(other);
        let matches = candidates(&data, &query(), 182.0, &[]);
        assert_eq!(matches.len(), 2);
        assert!(matches.iter().all(|c| !c.confident));
        let mut data = recording();
        assert!(!candidates(&data, &query(), 192.0, &[])[0].confident);
        assert!(
            !candidates(
                &data,
                &Fields {
                    track: "6".into(),
                    ..query()
                },
                182.0,
                &[]
            )[0]
            .confident
        );
        assert!(
            !candidates(
                &data,
                &Fields {
                    album: String::new(),
                    ..query()
                },
                182.0,
                &[]
            )[0]
            .confident
        );
        data["count"] = json!(33);
        assert!(!candidates(&data, &query(), 182.0, &[])[0].confident);
    }

    #[test]
    fn fingerprint_skips_wrong_titles_and_requires_release_review() {
        let data = recording();
        let ids = [id(&data["recordings"][0]).unwrap().to_owned()];
        let wrong = Fields {
            title: "Untitled".into(),
            ..Fields::default()
        };
        assert_eq!(search(&wrong, &ids).unwrap(), format!("rid:{}", ids[0]));
        let matches = candidates(&data, &wrong, 182.0, &ids);
        assert_eq!(matches[0].fields.title, "Evening");
        assert!(!matches[0].confident);
        assert!(candidates(&data, &wrong, 182.0, &["other".into()]).is_empty());
    }

    #[test]
    fn fingerprint_accepts_only_usable_duration_and_public_recording_ids() {
        let data = br#"{"duration":184.6,"fingerprint":"AQAB1234test"}"#;
        assert_eq!(
            parse_fingerprint(data).unwrap(),
            ("185".into(), "AQAB1234test".into())
        );
        assert!(parse_fingerprint(br#"{"duration":0,"fingerprint":"AQAB1234test"}"#).is_err());
        assert!(parse_fingerprint(br#"{"duration":123,"fingerprint":""}"#).is_err());
        let id = "12345678-1234-4234-9234-123456789abc";
        let data = json!({
            "status":"ok", "results":[
                {"score":0.99, "recordings":[{"id":id},{"id":id},{"id":"not a recording"}]},
                {"score":0.2, "recordings":[{"id":"99999999-1234-4234-9234-123456789abc"}]}
            ]
        });
        assert_eq!(recording_ids(&data).unwrap(), [id]);
    }

    #[test]
    fn automatic_keeps_all_plausible_recordings_and_requires_a_strong_match() {
        let first = "12345678-1234-4234-9234-123456789abc";
        let second = "99999999-1234-4234-9234-123456789abc";
        let mut data = json!({"status":"ok","results":[
            {"score":0.90,"recordings":[{"id":first}]},
            {"score":0.74,"recordings":[{"id":second}]}
        ]});
        assert_eq!(automatic_recordings(&data).unwrap()[0].0, first);
        data["results"][0]["score"] = json!(0.89);
        assert!(automatic_recordings(&data).is_err());
        data["results"][0]["score"] = json!(1.0);
        data["results"][1]["score"] = json!(0.75);
        assert_eq!(automatic_recordings(&data).unwrap().len(), 2);
        data["results"][1]["recordings"] = json!([{"id":first}]);
        assert_eq!(automatic_recordings(&data).unwrap()[0].0, first);
        data["results"][1]["recordings"] = json!([]);
        assert!(automatic_recordings(&data).is_err());
        data["results"][1]["recordings"] = json!([{"id":"bad"}]);
        assert!(automatic_recordings(&data).is_err());
        data["status"] = json!("error");
        assert!(automatic_recordings(&data).is_err());
    }

    fn auto(
        data: &Value,
        query: &Fields,
        duration: f64,
        playlist: &str,
    ) -> Result<Candidate, String> {
        automatic_candidate(
            data,
            query,
            duration,
            &[("12345678-1234-4234-9234-123456789abc".into(), 0.90)],
            playlist,
            None,
            None,
            |_| Err("No release details available.".into()),
        )
    }

    #[test]
    fn missing_album_artist_uses_verified_release_credit() {
        let mut data = recording();
        let release = data["recordings"][0]["releases"][0].clone();
        data["recordings"][0]["releases"][0]["artist-credit"] = Value::Null;
        let resolve = |details: &Value, hints: &Fields| {
            automatic_candidate(
                &data,
                hints,
                182.0,
                &[("12345678-1234-4234-9234-123456789abc".into(), 0.90)],
                "Example",
                None,
                None,
                |id| {
                    assert_eq!(id, "abcdef01-1234-4234-9234-123456789abc");
                    Ok(details.clone())
                },
            )
        };
        assert_eq!(
            resolve(&release, &query()).unwrap().fields.album_artist,
            "Various Artists"
        );
        assert!(
            resolve(
                &release,
                &Fields {
                    album_artist: "Other".into(),
                    ..query()
                }
            )
            .is_err()
        );
        for key in ["id", "status", "date", "title", "artist-credit"] {
            let mut incomplete = release.clone();
            incomplete[key] = Value::Null;
            assert!(resolve(&incomplete, &query()).is_err());
        }
    }

    #[test]
    fn incomplete_competing_edition_cannot_be_treated_as_a_mismatch() {
        let mut data = recording();
        let mut other = data["recordings"][0]["releases"][0].clone();
        other["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        let releases = data["recordings"][0]["releases"].as_array_mut().unwrap();
        releases.push(other.clone());
        data["recordings"][0]["releases"][1]["date"] = Value::Null;
        let hints = Fields {
            year: "2024".into(),
            ..query()
        };
        assert!(auto(&data, &hints, 182.0, "Example").is_err());
        data["recordings"][0]["releases"][1] = other;
        let medium = &mut data["recordings"][0]["releases"][1]["media"][0];
        medium["track-offset"] = Value::Null;
        medium["track"][0]["number"] = Value::Null;
        assert!(auto(&data, &hints, 182.0, "Example").is_err());
        data["recordings"][0]["releases"][1]["title"] = json!("Different");
        assert!(auto(&data, &hints, 182.0, "Example").is_ok());
    }

    #[test]
    fn automatic_accepts_one_complete_official_release_without_text_hints() {
        let data = recording();
        let result = auto(&data, &Fields::default(), 181.7, "Weekend favorites").unwrap();
        assert!(result.confident);
        assert_eq!(result.fields.album, "Example");
        assert_eq!(result.fields.track, "5");
        assert_eq!(result.fields.disc, "2");
        assert!(auto(&data, &query(), 184.0, "").is_ok());
        assert!(auto(&data, &query(), 184.1, "").is_err());
        assert!(auto(&data, &query(), 0.0, "").is_err());
    }

    #[test]
    fn automatic_rejects_conflicting_hints_even_when_the_playlist_matches() {
        let data = recording();
        for hints in [
            Fields {
                artist: "Other".into(),
                ..query()
            },
            Fields {
                title: "Other".into(),
                ..query()
            },
            Fields {
                album: "Other".into(),
                ..query()
            },
            Fields {
                year: "2025".into(),
                ..query()
            },
            Fields {
                album_artist: "Other".into(),
                ..query()
            },
            Fields {
                track: "6".into(),
                ..query()
            },
            Fields {
                disc: "1".into(),
                ..query()
            },
        ] {
            assert!(auto(&data, &hints, 182.0, "Example").is_err());
        }
    }

    #[test]
    fn playlist_breaks_only_a_unique_release_tie() {
        let mut data = recording();
        let mut other = data["recordings"][0]["releases"][0].clone();
        other["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        other["title"] = json!("Collection");
        data["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(other);
        let hints = Fields::default();
        assert!(auto(&data, &hints, 182.0, "").is_err());
        assert!(auto(&data, &hints, 182.0, "Favorites").is_err());
        assert_eq!(
            auto(&data, &hints, 182.0, "  COLLECTION ")
                .unwrap()
                .fields
                .album,
            "Collection"
        );
        assert_eq!(
            auto(&data, &query(), 182.0, "Collection")
                .unwrap()
                .fields
                .album,
            "Example"
        );
        data["recordings"][0]["releases"][1]["title"] = json!("Example");
        assert!(
            auto(&data, &query(), 182.0, "Example")
                .unwrap()
                .release_id
                .is_empty()
        );
    }

    #[test]
    fn automatic_rejects_incomplete_or_unofficial_results() {
        let reject = |data: &Value| assert!(auto(data, &Fields::default(), 182.0, "").is_err());
        let mut data = recording();
        data["count"] = json!(2);
        reject(&data);
        data = recording();
        data["recordings"][0]["release-count"] = json!(2);
        reject(&data);
        data = recording();
        data["recordings"][0]["length"] = Value::Null;
        reject(&data);
        data = recording();
        data["recordings"][0]["id"] = json!("99999999-1234-4234-9234-123456789abc");
        reject(&data);
        for field in ["status", "date", "title", "artist-credit", "id", "media"] {
            let mut data = recording();
            data["recordings"][0]["releases"][0][field] = Value::Null;
            reject(&data);
        }
        data = recording();
        data["recordings"][0]["releases"][0]["status"] = json!("Bootleg");
        reject(&data);
        data = recording();
        data["recordings"][0]["releases"][0]["media"][0]["position"] = Value::Null;
        reject(&data);
        data = recording();
        data["recordings"][0]["releases"][0]["media"][0]["track"] = json!([{}, {}]);
        reject(&data);
    }

    fn decide(
        data: &Value,
        hints: &Fields,
        duration: f64,
        scores: &[(String, f64)],
        position: Option<u64>,
        neighbor: Option<&str>,
    ) -> Result<Candidate, String> {
        automatic_candidate(
            data,
            hints,
            duration,
            scores,
            "Example",
            position,
            neighbor,
            |_| Err("No release details available.".into()),
        )
    }

    #[test]
    fn longer_duration_requires_extra_evidence() {
        let mut data = recording();
        let release = &mut data["recordings"][0]["releases"][0];
        release["media"][0]["track"][0]["title"] = json!("Evening");
        release["artist-credit"] = json!([{"name":"First & Second"}]);
        let mut scores = vec![("12345678-1234-4234-9234-123456789abc".into(), 0.95)];
        let blank = Fields::default();
        let matched = decide(&data, &blank, 184.7, &scores, None, None).unwrap();
        assert!(matched.reason.contains("2.7 s"));
        assert!(decide(&data, &blank, 187.0, &scores, None, None).is_ok());
        assert!(decide(&data, &blank, 187.1, &scores, None, None).is_err());
        scores[0].1 = 0.94;
        assert!(decide(&data, &blank, 184.7, &scores, None, None).is_err());
        scores[0].1 = 0.99;
        let mut conflicting = data.clone();
        conflicting["recordings"][0]["releases"][0]["media"][0]["track"][0]["title"] =
            json!("Evening (live)");
        assert!(decide(&conflicting, &blank, 184.7, &scores, None, None).is_err());
        data["recordings"][0]["releases"][0]["artist-credit"] = json!([{"name":"Various Artists"}]);
        assert!(decide(&data, &blank, 184.7, &scores, None, None).is_err());
        assert!(decide(&data, &query(), 184.7, &scores, None, None).is_ok());
    }

    #[test]
    fn several_recordings_require_positive_exclusion_and_a_strong_survivor() {
        let mut data = recording();
        let mut other = data["recordings"][0].clone();
        other["id"] = json!("99999999-1234-4234-9234-123456789abc");
        other["title"] = json!("Evening (live)");
        other["artist-credit"] = json!([{"name":"Another artist"}]);
        other["releases"][0]["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        data["recordings"].as_array_mut().unwrap().push(other);
        data["count"] = json!(2);
        let mut scores = vec![
            ("12345678-1234-4234-9234-123456789abc".into(), 0.97),
            ("99999999-1234-4234-9234-123456789abc".into(), 0.80),
        ];
        let blank = Fields::default();
        assert!(decide(&data, &blank, 182.0, &scores, None, None).is_err());
        assert!(decide(&data, &query(), 182.0, &scores, None, None).is_ok());
        data["recordings"][1]["length"] = json!(209000);
        assert!(decide(&data, &blank, 182.0, &scores, None, None).is_ok());
        scores[0].1 = 0.89;
        assert!(decide(&data, &blank, 182.0, &scores, None, None).is_err());
        scores[0].1 = 0.97;
        data["recordings"][1]["length"] = Value::Null;
        assert!(decide(&data, &blank, 182.0, &scores, None, None).is_err());
        data["recordings"][1]["releases"][0]["status"] = json!("Bootleg");
        assert!(decide(&data, &query(), 182.0, &scores, None, None).is_ok());
        data["recordings"][1]["releases"] = Value::Null;
        assert!(decide(&data, &query(), 182.0, &scores, None, None).is_err());
        assert!(decide(&recording(), &query(), 182.0, &scores, None, None).is_err());
    }

    #[test]
    fn unofficial_editions_can_still_identify_a_competing_recording() {
        let mut data = recording();
        let mut other = data["recordings"][0].clone();
        other["id"] = json!("99999999-1234-4234-9234-123456789abc");
        other["releases"][0]["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        data["recordings"].as_array_mut().unwrap().push(other);
        data["count"] = json!(2);
        let scores = [
            ("12345678-1234-4234-9234-123456789abc".into(), 0.98),
            ("99999999-1234-4234-9234-123456789abc".into(), 0.98),
        ];
        for status in ["Bootleg", "Promotional"] {
            data["recordings"][1]["releases"][0]["status"] = json!(status);
            data["recordings"][1]["length"] = json!(182000);
            let error = decide(&data, &query(), 182.0, &scores, None, None).unwrap_err();
            assert!(error.contains("several possible recordings"));
            data["recordings"][1]["length"] = json!(220000);
            let selected = decide(&data, &query(), 182.0, &scores, None, None).unwrap();
            assert_eq!(selected.recording_id, scores[0].0);
        }

        // A's bootleg is a duration match even though its official edition
        // is longer. B's official edition must not win solely on that basis.
        data["recordings"][0]["releases"][0]["media"][0]["track"][0]["length"] = json!(200000);
        let mut bootleg = data["recordings"][0]["releases"][0].clone();
        bootleg["id"] = json!("abcdef03-1234-4234-9234-123456789abc");
        bootleg["status"] = json!("Bootleg");
        bootleg["media"][0]["track"][0]["length"] = json!(180000);
        data["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(bootleg);
        data["recordings"][1]["releases"][0]["status"] = json!("Official");
        data["recordings"][1]["length"] = json!(180000);
        let error = decide(&data, &query(), 180.0, &scores, None, None).unwrap_err();
        assert!(error.contains("several possible recordings"));

        // Once the recording is known, only its official edition can supply tags.
        let mut one = recording();
        let mut unofficial = one["recordings"][0]["releases"][0].clone();
        unofficial["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        unofficial["status"] = json!("Bootleg");
        one["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(unofficial);
        let selected = auto(&one, &query(), 182.0, "").unwrap();
        assert_eq!(selected.release_id, "abcdef01-1234-4234-9234-123456789abc");
    }

    #[test]
    fn playlist_position_and_neighbor_require_matching_album_and_track() {
        let mut data = recording();
        let first = &mut data["recordings"][0]["releases"][0];
        first["media"][0]["position"] = json!(1);
        let mut other = first.clone();
        other["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        other["media"][0]["track"][0]["number"] = json!("6");
        other["date"] = json!("2023");
        data["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(other);
        let scores = [("12345678-1234-4234-9234-123456789abc".into(), 0.97)];
        let blank = Fields::default();
        assert!(decide(&data, &blank, 182.0, &scores, None, None).is_err());
        assert_eq!(
            decide(&data, &blank, 182.0, &scores, Some(5), None)
                .unwrap()
                .fields
                .year,
            "2024"
        );
        let neighbor = Some("abcdef02-1234-4234-9234-123456789abc");
        data["recordings"][0]["releases"][1]["media"][0]["track"][0]["number"] = json!("5");
        assert!(decide(&data, &blank, 182.0, &scores, Some(5), None).is_err());
        let chosen = decide(&data, &blank, 182.0, &scores, Some(5), neighbor).unwrap();
        assert_eq!(Some(chosen.release_id.as_str()), neighbor);
        assert!(decide(&data, &blank, 182.0, &scores, Some(6), neighbor).is_err());
        assert!(decide(&data, &blank, 182.0, &scores, None, neighbor).is_err());
        assert!(
            automatic_candidate(
                &data,
                &blank,
                182.0,
                &scores,
                "Favorites",
                Some(5),
                neighbor,
                |_| { Err("No release details available.".into()) }
            )
            .is_err()
        );
        data["recordings"][0]["releases"][1]["title"] = json!("Other");
        assert_eq!(
            decide(&data, &blank, 182.0, &scores, Some(5), neighbor)
                .unwrap()
                .fields
                .album,
            "Example"
        );
    }

    #[test]
    fn equivalent_releases_preserve_only_shared_ids_and_fields() {
        let mut data = recording();
        let mut other = data["recordings"][0]["releases"][0].clone();
        other["id"] = json!("abcdef02-1234-4234-9234-123456789abc");
        data["recordings"][0]["releases"]
            .as_array_mut()
            .unwrap()
            .push(other);
        let shared = auto(&data, &Fields::default(), 182.0, "").unwrap();
        assert_eq!(
            auto(&data, &Fields::default(), 182.0, "Favorites").unwrap(),
            shared
        );
        assert_eq!(shared.recording_id, "12345678-1234-4234-9234-123456789abc");
        assert!(shared.release_id.is_empty());
        assert!(shared.reason.contains("identical tags"));
        data["recordings"][0]["releases"][1]["artist-credit"] = json!([{"name":"Other"}]);
        assert!(auto(&data, &Fields::default(), 182.0, "").is_err());
    }

    #[test]
    fn search_escapes_phrases_and_omits_unneeded_fields() {
        let input = Fields {
            title: "This \"one\"".into(),
            artist: "Person".into(),
            album_artist: "Private".into(),
            ..Fields::default()
        };
        assert_eq!(
            search(&input, &[]).unwrap(),
            r#"recording:"This \"one\"" AND artist:"Person""#
        );
        assert!(search(&Fields::default(), &[]).is_err());
    }
}
