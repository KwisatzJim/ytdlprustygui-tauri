//! Read and update only explicitly selected MP3s. Tag edits are staged beside
//! the source so the final rename stays on the same filesystem.
use crate::music::{Candidate, Fields, Snapshot};
use id3::frame::{ExtendedText, Picture, PictureType, UniqueFileIdentifier};
use id3::{ErrorKind, Tag, TagLike, Version};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::Builder;

const MAX_TAG_SIZE: u64 = 32 * 1024 * 1024;
const RECORDING_OWNER: &str = "http://musicbrainz.org";
const RELEASE_ID: &str = "MusicBrainz Album Id";

fn open_mp3(path: &Path) -> Result<File, String> {
    if path
        .extension()
        .is_none_or(|ext| !ext.eq_ignore_ascii_case("mp3"))
    {
        return Err("Select an absolute MP3 path.".into());
    }
    open_regular(path)
}

fn open_regular(path: &Path) -> Result<File, String> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Select an absolute MP3 path.".into());
    }
    for part in path.ancestors() {
        if part
            .symlink_metadata()
            .map_err(|e| e.to_string())?
            .is_symlink()
        {
            return Err("Choose an MP3 without symbolic links in its path.".into());
        }
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|e| e.to_string())?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() < 10 {
        return Err("Choose a regular, nonempty MP3.".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err("This MP3 has multiple hard links. Choose a separate copy.".into());
        }
    }
    Ok(file)
}

fn digest(file: &mut File, offset: u64) -> Result<String, String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    io::copy(file, &mut hash).map_err(|e| e.to_string())?;
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn file_digest(path: &Path) -> Result<String, String> {
    digest(&mut open_mp3(path)?, 0)
}

// Use the declared ID3 boundary, including any padding within the tag.
// Everything after it, including ID3v1 or other trailing metadata, is copied
// and verified byte for byte.
fn read_tag(file: &mut File) -> Result<(Tag, u64), String> {
    file.rewind().map_err(|e| e.to_string())?;
    let mut header = [0; 10];
    file.read_exact(&mut header).map_err(|e| e.to_string())?;
    let mut offset = 0;
    if header.starts_with(b"ID3") {
        if header[5] != 0 || header[6..].iter().any(|byte| byte & 0x80 != 0) {
            return Err("This MP3 uses an unsupported or damaged ID3 header.".into());
        }
        offset = 10
            + header[6..]
                .iter()
                .fold(0u64, |n, b| (n << 7) | u64::from(*b));
        if offset > MAX_TAG_SIZE || offset >= file.metadata().map_err(|e| e.to_string())?.len() {
            return Err("The ID3 tag is too large or incomplete.".into());
        }
    }
    file.rewind().map_err(|e| e.to_string())?;
    match id3::v1v2::read_from(&mut *file) {
        Ok(tag) => {
            // The decoder coalesces duplicate frames. Refuse lossy edits
            // instead of silently dropping data in the original tag.
            if offset > 0 && tag.version() != Version::Id3v22 {
                check_frames(file, offset, &tag)?;
            }
            Ok((tag, offset))
        }
        Err(e) if matches!(e.kind, ErrorKind::NoTag) && offset == 0 => Ok((Tag::new(), 0)),
        Err(e) => Err(format!("Could not read MP3 tags: {e}")),
    }
}

fn check_frames(file: &mut File, offset: u64, tag: &Tag) -> Result<(), String> {
    let invalid = "This MP3 contains duplicate, unsupported or incomplete ID3 frames.";
    file.seek(SeekFrom::Start(10)).map_err(|e| e.to_string())?;
    let mut bytes = vec![0; (offset - 10) as usize];
    file.read_exact(&mut bytes).map_err(|e| e.to_string())?;
    let mut remaining = bytes.as_slice();
    for frame in tag.frames() {
        let header = remaining.get(..10).ok_or(invalid)?;
        if &header[..4] != frame.id().as_bytes() || header[8..] != [0, 0] {
            return Err(invalid.into());
        }
        let size = if tag.version() == Version::Id3v24 {
            if header[4..8].iter().any(|byte| byte & 0x80 != 0) {
                return Err(invalid.into());
            }
            header[4..8]
                .iter()
                .fold(0usize, |n, b| (n << 7) | usize::from(*b))
        } else {
            u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize
        };
        remaining = remaining
            .get(10..)
            .and_then(|data| data.get(size..))
            .ok_or(invalid)?;
    }
    if remaining.iter().any(|byte| *byte != 0) {
        return Err(invalid.into());
    }
    Ok(())
}

fn fields(tag: &Tag) -> Fields {
    let text = |id| {
        tag.get(id)
            .and_then(|frame| frame.content().text())
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    let year = ["TDRC", "TYER", "TDRL"]
        .into_iter()
        .map(text)
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    Fields {
        title: text("TIT2"),
        artist: text("TPE1"),
        album: text("TALB"),
        album_artist: text("TPE2"),
        year: year.split('-').next().unwrap_or_default().to_owned(),
        track: text("TRCK"),
        disc: text("TPOS"),
    }
}

fn duration(path: &Path) -> Result<f64, String> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            "mp3",
            "-show_entries",
            "stream=codec_name,codec_type:format=duration",
            "-of",
            "json",
            "-i",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Could not run FFprobe: {e}"))?;
    let info: serde_json::Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "FFprobe could not read this MP3.")?;
    if !output.status.success()
        || !info["streams"].as_array().is_some_and(|streams| {
            streams
                .iter()
                .any(|s| s["codec_type"] == "audio" && s["codec_name"] == "mp3")
        })
    {
        return Err("FFprobe did not find MP3 audio.".into());
    }
    info["format"]["duration"]
        .as_str()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .ok_or_else(|| "Could not determine the MP3 duration.".into())
}

pub fn inspect(path: &Path) -> Result<Snapshot, String> {
    let mut file = open_mp3(path)?;
    let (tag, _) = read_tag(&mut file)?;
    let hash = digest(&mut file, 0)?;
    let duration = duration(path)?;
    if digest(&mut open_mp3(path)?, 0)? != hash {
        return Err("This MP3 changed while it was being read. Open it again.".into());
    }
    let (recording_id, release_id) = identifiers(&tag)?;
    Ok(Snapshot {
        recording_id,
        release_id,
        fields: fields(&tag),
        digest: hash,
        duration,
        has_art: tag.get("APIC").is_some(),
    })
}

fn identifiers(tag: &Tag) -> Result<(String, String), String> {
    let mut recording = String::new();
    let mut release = String::new();
    let read_id = |target: &mut String, value: &str| -> Result<(), String> {
        if !target.is_empty() && !target.eq_ignore_ascii_case(value) {
            return Err("The MP3 contains conflicting MusicBrainz IDs.".into());
        }
        *target = value.to_owned();
        Ok(())
    };
    for item in tag.unique_file_identifiers() {
        if item.owner_identifier == RECORDING_OWNER {
            let value = std::str::from_utf8(&item.identifier)
                .map_err(|_| "The existing MusicBrainz recording ID is unreadable.")?;
            read_id(&mut recording, value)?;
        }
    }
    for item in tag.extended_texts() {
        match item.description.to_ascii_lowercase().as_str() {
            "musicbrainz album id" | "musicbrainz release id" => {
                read_id(&mut release, &item.value)?
            }
            "musicbrainz track id" | "musicbrainz recording id" => {
                read_id(&mut recording, &item.value)?
            }
            _ => {}
        }
    }
    Ok((recording, release))
}

pub(crate) fn matches_value(key: &str, old: &str, new: &str) -> bool {
    old == new
        || (matches!(key, "TRCK" | "TPOS")
            && new.bytes().all(|b| b.is_ascii_digit())
            && !new.is_empty()
            && old.split('/').next().is_some_and(|n| {
                !n.is_empty() && n.trim_start_matches('0') == new.trim_start_matches('0')
            }))
}

fn update_identifiers(tag: &mut Tag, candidate: &Candidate, overwrite: bool) -> Result<(), String> {
    let proposed = &candidate.fields;
    let actual = fields(tag);
    let (recording, release) = identifiers(tag)?;
    let conflicting = (!recording.is_empty()
        && !recording.eq_ignore_ascii_case(&candidate.recording_id))
        || (!release.is_empty() && !release.eq_ignore_ascii_case(&candidate.release_id));
    let consistent = !proposed.title.is_empty()
        && !proposed.artist.is_empty()
        && !proposed.album.is_empty()
        && [
            ("TIT2", &actual.title, &proposed.title),
            ("TPE1", &actual.artist, &proposed.artist),
            ("TALB", &actual.album, &proposed.album),
            ("TPE2", &actual.album_artist, &proposed.album_artist),
            ("TDRC", &actual.year, &proposed.year),
            ("TRCK", &actual.track, &proposed.track),
            ("TPOS", &actual.disc, &proposed.disc),
        ]
        .into_iter()
        .all(|(key, existing, wanted)| wanted.is_empty() || matches_value(key, existing, wanted));
    if conflicting
        && (!overwrite
            || !consistent
            || candidate.recording_id.is_empty()
            || candidate.release_id.is_empty())
    {
        return Err("Existing MusicBrainz IDs disagree with this match. Review the complete match and confirm replacement.".into());
    }
    if !consistent {
        return Ok(());
    }
    if !candidate.recording_id.is_empty() && recording != candidate.recording_id {
        tag.add_frame(UniqueFileIdentifier {
            owner_identifier: RECORDING_OWNER.into(),
            identifier: candidate.recording_id.as_bytes().to_vec(),
        });
    }
    let mut replacements = Vec::new();
    for item in tag.extended_texts() {
        let value = match item.description.to_ascii_lowercase().as_str() {
            "musicbrainz album id" | "musicbrainz release id" => &candidate.release_id,
            "musicbrainz track id" | "musicbrainz recording id" => &candidate.recording_id,
            _ => continue,
        };
        if !value.is_empty() && &item.value != value {
            replacements.push(ExtendedText {
                description: item.description.clone(),
                value: value.clone(),
            });
        }
    }
    if release.is_empty() && !candidate.release_id.is_empty() {
        replacements.push(ExtendedText {
            description: RELEASE_ID.into(),
            value: candidate.release_id.clone(),
        });
    }
    for replacement in replacements {
        tag.add_frame(replacement);
    }
    Ok(())
}

fn update(
    tag: &mut Tag,
    candidate: &Candidate,
    overwrite: bool,
    art: Option<&[u8]>,
) -> Result<(), String> {
    let proposed = &candidate.fields;
    let current = fields(tag);
    let year_key = if tag.version() == Version::Id3v23 {
        "TYER"
    } else {
        "TDRC"
    };
    let year_key = ["TDRC", "TYER", "TDRL"]
        .into_iter()
        .find(|key| tag.get(*key).is_some())
        .unwrap_or(year_key);
    for (key, old, new) in [
        ("TIT2", &current.title, &proposed.title),
        ("TPE1", &current.artist, &proposed.artist),
        ("TALB", &current.album, &proposed.album),
        ("TPE2", &current.album_artist, &proposed.album_artist),
        (year_key, &current.year, &proposed.year),
        ("TRCK", &current.track, &proposed.track),
        ("TPOS", &current.disc, &proposed.disc),
    ] {
        let value = new.trim();
        if value.is_empty() || matches_value(key, old, value) || (!overwrite && !old.is_empty()) {
            continue;
        }
        if value.chars().any(char::is_control) || value.len() > 4096 {
            return Err("The proposed tag contains an invalid value.".into());
        }
        if tag
            .get(key)
            .is_some_and(|frame| frame.content().text().is_none())
        {
            return Err("This MP3 contains an unreadable text tag.".into());
        }
        tag.set_text(key, value);
    }
    if let Some(bytes) = art.filter(|_| tag.get("APIC").is_none()) {
        if fields(tag).album != proposed.album || proposed.album.is_empty() {
            return Err(
                "The proposed cover belongs to a different album. Review the album tag first."
                    .into(),
            );
        }
        if bytes.len() > 10 * 1024 * 1024
            || !bytes.starts_with(&[0xff, 0xd8, 0xff])
            || !bytes.ends_with(&[0xff, 0xd9])
        {
            return Err("The cover image is not a supported JPEG.".into());
        }
        tag.add_frame(Picture {
            mime_type: "image/jpeg".into(),
            picture_type: PictureType::CoverFront,
            description: String::new(),
            data: bytes.to_vec(),
        });
    }
    update_identifiers(tag, candidate, overwrite)
}

#[cfg(unix)]
fn copy_attributes(source: &File, target: &File) -> Result<(), String> {
    use xattr::FileExt;
    for name in source.list_xattr().map_err(|e| e.to_string())? {
        // The macOS Open panel attaches a per-file access grant. Only the OS
        // may issue it. Do not propagate it to a new inode or a backup.
        #[cfg(target_os = "macos")]
        if name == "com.apple.macl" {
            continue;
        }
        let value = source
            .get_xattr(&name)
            .map_err(|e| e.to_string())?
            .ok_or("A file attribute changed during tagging.")?;
        target
            .set_xattr(&name, &value)
            .map_err(|e| format!("Could not preserve file attributes: {e}"))?;
        if target.get_xattr(&name).map_err(|e| e.to_string())?.as_ref() != Some(&value) {
            return Err("Could not verify the copied file attributes.".into());
        }
    }
    Ok(())
}

pub fn apply(
    path: &Path,
    before: &Snapshot,
    candidate: &Candidate,
    overwrite: bool,
    art: Option<&[u8]>,
) -> Result<PathBuf, String> {
    apply_with_receipt(path, before, candidate, overwrite, art, |_, _| Ok(()))
}

pub(crate) fn apply_with_receipt(
    path: &Path,
    before: &Snapshot,
    candidate: &Candidate,
    overwrite: bool,
    art: Option<&[u8]>,
    commit: impl FnOnce(&Path, &str) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let mut source = open_mp3(path)?;
    source
        .try_lock()
        .map_err(|_| "This MP3 is busy. Try again later.")?;
    let metadata = source.metadata().map_err(|e| e.to_string())?;
    if metadata.permissions().readonly() {
        return Err("This MP3 is read-only.".into());
    }
    let (original, offset) = read_tag(&mut source)?;
    if digest(&mut source, 0)? != before.digest || fields(&original) != before.fields {
        return Err("This MP3 changed since review. Look it up again.".into());
    }
    let mut updated = original.clone();
    update(&mut updated, candidate, overwrite, art)?;
    if updated == original {
        return Err("There are no tag changes to save.".into());
    }
    if updated.version() == Version::Id3v22 {
        return Err("This older ID3 format needs manual review.".into());
    }
    let mut encoded = Vec::new();
    updated
        .write_to(&mut encoded, updated.version())
        .map_err(|e| e.to_string())?;
    if encoded.len() as u64 > MAX_TAG_SIZE {
        return Err("The resulting tag is too large.".into());
    }
    let parent = path.parent().ok_or("Missing MP3 folder.")?;
    let mut staged = Builder::new()
        .prefix(".rusty-tags-")
        .suffix(".mp3")
        .tempfile_in(parent)
        .map_err(|e| e.to_string())?;
    staged.write_all(&encoded).map_err(|e| e.to_string())?;
    source
        .seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    io::copy(&mut source, &mut staged).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    copy_attributes(&source, staged.as_file())?;
    staged
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|e| e.to_string())?;
    staged.as_file().sync_all().map_err(|e| e.to_string())?;
    let (verified, new_offset) = read_tag(staged.as_file_mut())?;
    if verified != updated
        || new_offset != encoded.len() as u64
        || digest(staged.as_file_mut(), new_offset)? != digest(&mut source, offset)?
        || (duration(staged.path())? - before.duration).abs() > 0.01
    {
        return Err("The updated MP3 failed verification. The original is intact.".into());
    }
    let mut backup = Builder::new()
        .prefix(".rusty-original-")
        .suffix(".bak")
        .tempfile_in(parent)
        .map_err(|e| e.to_string())?;
    source.rewind().map_err(|e| e.to_string())?;
    io::copy(&mut source, &mut backup).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    copy_attributes(&source, backup.as_file())?;
    backup.as_file().sync_all().map_err(|e| e.to_string())?;
    if digest(backup.as_file_mut(), 0)? != before.digest
        || digest(&mut open_mp3(path)?, 0)? != before.digest
    {
        return Err("The source changed during tagging. Look it up again.".into());
    }
    // The receipt needs the backup path before the swap. Keep automatic
    // cleanup armed until publication succeeds so a failed edit leaves no copy.
    commit(backup.path(), &digest(staged.as_file_mut(), 0)?)?;
    if digest(&mut open_mp3(path)?, 0)? != before.digest {
        return Err("The source changed during tagging. Look it up again.".into());
    }
    staged
        .persist(path)
        .map_err(|e| format!("Could not save the MP3: {e}"))?;
    backup.disable_cleanup(true);
    Ok(backup.path().to_path_buf())
}

pub(crate) fn restore(
    path: &Path,
    backup: &Path,
    original_digest: &str,
    tagged_digest: &str,
) -> Result<(), String> {
    let parent = path.parent().ok_or("Missing MP3 folder.")?;
    if backup.parent() != Some(parent)
        || !backup
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".rusty-original-") && name.ends_with(".bak"))
    {
        return Err("The original backup must be beside the MP3.".into());
    }
    let mut current = open_mp3(path)?;
    current
        .try_lock()
        .map_err(|_| "This MP3 is busy. Try again later.")?;
    let permissions = current.metadata().map_err(|e| e.to_string())?.permissions();
    if permissions.readonly() {
        return Err("This MP3 is read-only.".into());
    }
    let changed = "The MP3 changed after automatic tagging. Restore cancelled.";
    if digest(&mut current, 0)? != tagged_digest {
        return Err(changed.into());
    }
    let mut original = open_regular(backup)?;
    original
        .try_lock()
        .map_err(|_| "The backup is busy. Try again later.")?;
    let invalid = "The original backup failed verification. Restore cancelled.";
    if digest(&mut original, 0)? != original_digest {
        return Err(invalid.into());
    }
    let (_, current_offset) = read_tag(&mut current)?;
    let (_, original_offset) = read_tag(&mut original)?;
    if digest(&mut current, current_offset)? != digest(&mut original, original_offset)? {
        return Err(invalid.into());
    }
    let mut staged = Builder::new()
        .prefix(".rusty-restore-")
        .suffix(".mp3")
        .tempfile_in(parent)
        .map_err(|e| e.to_string())?;
    original.rewind().map_err(|e| e.to_string())?;
    io::copy(&mut original, &mut staged).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    // Restore the original bytes while preserving later filesystem edits.
    copy_attributes(&current, staged.as_file())?;
    staged
        .as_file()
        .set_permissions(permissions)
        .map_err(|e| e.to_string())?;
    staged.as_file().sync_all().map_err(|e| e.to_string())?;
    if digest(staged.as_file_mut(), 0)? != original_digest
        || digest(&mut open_regular(backup)?, 0)? != original_digest
    {
        return Err(invalid.into());
    }
    if digest(&mut open_mp3(path)?, 0)? != tagged_digest {
        return Err(changed.into());
    }
    staged
        .persist(path)
        .map_err(|e| format!("Could not restore the MP3: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
            release_id: "bbbbbbbb-bbbb-4bbb-bbbb-bbbbbbbbbbbb".into(),
            reason: String::new(),
            confident: true,
        }
    }

    #[test]
    fn protects_existing_fields_and_art_without_adding_conflicting_ids() {
        let mut tag = Tag::new();
        tag.set_artist("Original artist");
        tag.set_text("TRCK", "3/10");
        tag.set_text("TDRC", "2020-05-01");
        tag.add_frame(Picture {
            mime_type: "image/png".into(),
            picture_type: PictureType::CoverFront,
            description: String::new(),
            data: vec![1, 2, 3],
        });
        update(&mut tag, &candidate(), false, Some(&[0])).unwrap();
        assert_eq!(tag.artist(), Some("Original artist"));
        assert_eq!(tag.get("TRCK").unwrap().content().text(), Some("3/10"));
        assert_eq!(
            tag.get("TDRC").unwrap().content().text(),
            Some("2020-05-01")
        );
        assert_eq!(tag.pictures().next().unwrap().data, [1, 2, 3]);
        assert_eq!(tag.unique_file_identifiers().count(), 0);
        assert_eq!(tag.extended_texts().count(), 0);
        assert_eq!(tag.title(), Some("A track"));
    }

    #[test]
    fn preserve_zero_padded_track_numbers_and_totals() {
        assert!(matches_value("TRCK", "03/12", "3"));
        assert!(matches_value("TPOS", "01", "1"));
        assert!(!matches_value("TRCK", "03/12", "4"));
        assert!(!matches_value("TIT2", "03/12", "3"));
    }

    #[test]
    fn conflicting_ids_need_explicit_complete_correction() {
        let mut tag = Tag::new();
        let mut old = candidate();
        old.fields.artist = "Another artist".into();
        old.fields.track = "3/12".into();
        update(&mut tag, &old, false, None).unwrap();
        tag.set_text("TDRC", "2020-05-01");
        let mut next = candidate();
        next.recording_id = "cccccccc-cccc-4ccc-8ccc-cccccccccccc".into();
        next.release_id = "dddddddd-dddd-4ddd-8ddd-dddddddddddd".into();
        assert!(update(&mut tag.clone(), &next, false, None).is_err());
        let mut incomplete = next.clone();
        incomplete.fields.album.clear();
        assert!(update(&mut tag.clone(), &incomplete, true, None).is_err());
        update(&mut tag, &next, true, None).unwrap();
        assert_eq!(
            identifiers(&tag).unwrap(),
            (next.recording_id, next.release_id)
        );
        assert_eq!(tag.get("TRCK").unwrap().content().text(), Some("3/12"));
        assert_eq!(
            tag.get("TDRC").unwrap().content().text(),
            Some("2020-05-01")
        );
    }

    #[test]
    fn duplicate_id3_frames_are_not_silently_discarded() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap().join("duplicate.mp3");
        let mut tag = Tag::new();
        tag.set_title("First title");
        let mut encoded = Vec::new();
        tag.write_to(&mut encoded, Version::Id3v24).unwrap();
        let frame = encoded[10..].to_vec();
        assert!(frame.len() * 2 < 128);
        encoded[9] = (frame.len() * 2) as u8;
        encoded.extend_from_slice(&frame);
        encoded.extend_from_slice(&[0u8; 128]);
        fs::write(&path, encoded).unwrap();
        let mut file = open_mp3(&path).unwrap();
        assert!(read_tag(&mut file).unwrap_err().contains("duplicate"));
    }

    #[test]
    fn rejects_truncated_id3_and_symlinks() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().canonicalize().unwrap().join("broken.mp3");
        fs::write(&file, b"ID3\x04\0\0\0\0\0\x7fmore").unwrap();
        assert!(inspect(&file).is_err());
        #[cfg(unix)]
        {
            let alias = folder.path().canonicalize().unwrap().join("alias.mp3");
            std::os::unix::fs::symlink(&file, &alias).unwrap();
            assert!(open_mp3(&alias).is_err());
            let link = folder.path().canonicalize().unwrap().join("link");
            std::os::unix::fs::symlink(folder.path(), &link).unwrap();
            assert!(open_mp3(&link.join("broken.mp3")).is_err());
            fs::hard_link(
                &file,
                folder.path().canonicalize().unwrap().join("copy.mp3"),
            )
            .unwrap();
            assert!(open_mp3(&file).is_err());
        }
    }

    fn silence(path: &Path) {
        let status = Command::new("ffmpeg")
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
                "0",
            ])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn failed_edits_remove_their_backups_before_publication() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().canonicalize().unwrap().join("Fixture.mp3");
        silence(&path);
        let before = inspect(&path).unwrap();
        let original = fs::read(&path).unwrap();

        for _ in 0..2 {
            let result =
                apply_with_receipt(&path, &before, &candidate(), false, None, |backup, _| {
                    assert_eq!(fs::read(backup).unwrap(), original);
                    Err("Could not save the receipt.".into())
                });
            assert_eq!(result.unwrap_err(), "Could not save the receipt.");
            assert_eq!(fs::read(&path).unwrap(), original);
            assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
        }

        let result = apply_with_receipt(&path, &before, &candidate(), false, None, |backup, _| {
            assert_eq!(fs::read(backup).unwrap(), original);
            fs::write(&path, b"Changed while saving").unwrap();
            Ok(())
        });
        assert!(result.unwrap_err().contains("source changed"));
        assert_eq!(fs::read(&path).unwrap(), b"Changed while saving");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn silent_mp3_round_trip_preserves_payload_and_rolls_back() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder
            .path()
            .canonicalize()
            .unwrap()
            .join("Silent recording.mp3");
        silence(&path);
        #[cfg(unix)]
        xattr::set(&path, "user.rusty-test", b"archive").unwrap();
        let snapshot = inspect(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        let locked = open_mp3(&path).unwrap();
        locked.try_lock().unwrap();
        assert!(apply(&path, &snapshot, &candidate(), false, None).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        drop(locked);
        let mut image = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut image)
            .encode_image(&image::RgbImage::new(12, 12))
            .unwrap();
        let backup = apply(&path, &snapshot, &candidate(), false, Some(&image)).unwrap();
        #[cfg(unix)]
        for file in [&path, &backup] {
            assert_eq!(
                xattr::get(file, "user.rusty-test").unwrap().as_deref(),
                Some(b"archive".as_slice())
            );
        }
        assert_eq!(fs::read(&backup).unwrap(), bytes);
        let after = inspect(&path).unwrap();
        assert_eq!(after.fields, candidate().fields);
        assert!(after.has_art);
        let mut file = File::open(&path).unwrap();
        let (tag, offset) = read_tag(&mut file).unwrap();
        assert_eq!(tag.pictures().next().unwrap().data, image);
        assert_eq!(digest(&mut file, offset).unwrap(), snapshot.digest);
        assert!(apply(&path, &snapshot, &candidate(), true, None).is_err());
        assert_eq!(inspect(&path).unwrap(), after);
        fs::rename(backup, &path).unwrap();
        assert_eq!(inspect(&path).unwrap(), snapshot);
    }

    #[test]
    #[ignore = "requires local FFmpeg and FFprobe"]
    fn keeps_unrelated_frames_for_both_supported_versions() {
        let folder = tempfile::tempdir().unwrap();
        for version in [Version::Id3v23, Version::Id3v24] {
            let path = folder
                .path()
                .canonicalize()
                .unwrap()
                .join(format!("{version}.mp3"));
            silence(&path);
            let mut original = Tag::with_version(version);
            original.set_title("Old title");
            original.set_genre("Classical");
            original.add_frame(ExtendedText {
                description: "Source".into(),
                value: "Personal archive".into(),
            });
            original.write_to_path(&path, version).unwrap();
            let before = inspect(&path).unwrap();
            let backup = apply(&path, &before, &candidate(), true, None).unwrap();
            let saved = Tag::read_from_path(&path).unwrap();
            assert_eq!(saved.title(), Some("A track"));
            assert_eq!(saved.genre(), Some("Classical"));
            assert_eq!(saved.version(), version);
            assert!(
                saved
                    .extended_texts()
                    .any(|frame| frame.description == "Source")
            );
            assert_eq!(
                digest(&mut File::open(backup).unwrap(), 0).unwrap(),
                before.digest
            );
        }
    }
}
