# Development roadmap

## Implemented since 0.2.2

- Apply the saved audio language to MP3 downloads, including each playlist item. Fall back to the usual best source when a matching track is unavailable.
- Keep MP3 conversion quality independent of source language selection.

## Local 0.3.2 changes

- Record each processed playlist item as it finishes, with local search, result filters, copyable source URLs and confirmed clearing.
- Keep prior successful items when later entries fail or the user cancels.

## Local 0.3.3 changes

- Show searchable error details for new failed downloads.
- Group MP3s by source playlist or release in the selected output directory.

## Local 0.4.0 changes

- Identify existing MP3s and optionally look up new MP3 downloads using MusicBrainz.
- Compare releases, preview artwork and optionally identify audio with a local Chromaprint fingerprint and an AcoustID client key.
- Confirm each change and verify the staged tags and audio against a backup before replacing the file.

## Local 0.4.1 changes

- Save, replace or forget the AcoustID application key in macOS Keychain. Keep text searches independent of fingerprinting.

## Local 0.5.0 changes

- Identify and tag confident new MP3s during playlist downloads with AcoustID and MusicBrainz. Keep unresolved reviews across restarts and retain original files as verified backups.

## Local 0.6.0 changes

- Compare competing recordings, equivalent editions, duration and playlist evidence, and retry temporary catalog outages.
- Explain automatic matches and restore verified originals from persistent history.
- Build and verify a Developer ID signed universal DMG with optional Apple notarization.

## Local 0.6.1 and 0.6.2 changes

- Verify downloaded file contents across metadata changes, review unreadable MP3s and keep Restore Original available when the last review closes.
- Mount the signed installer on an internal temporary path during release verification.

## 0.6.2 follow-up

- Limit saved links to recognized media pages and use original playlist positions.
- Keep current file attributes during restore and clean up unused backups after failed edits.
- Support separate AcoustID user and application keys.

## Next release verification

- Verify both credentials on a clean install and an upgrade with only the application key saved. Check missing-user-key feedback and manual text search.

- Test the packaged universal build on physical Intel hardware and a clean Mac with its own Keychain.

- Check an authorized multi-release playlist against live services and measure how many tracks still need a release choice.

- Check Keychain access after a signed in-place upgrade. Verify the MusicBrainz review screen on Linux.

- Verify native history dialogs and clipboard behavior on Linux. Check large playlists and permissions across app updates.
- Exercise the language picker in the packaged macOS and Linux apps using a multilingual video and a playlist with mixed language availability.
- Validate signed packaging and application launch on the supported macOS and Linux targets.
- Test manual format selection and queued cancellation with disposable media.
- Verify Windows process-tree cleanup before expanding platform support beyond macOS and Linux.
