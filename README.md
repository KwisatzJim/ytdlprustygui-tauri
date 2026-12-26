# YT-DLP Rusty GUI

A desktop front end for [yt-dlp](https://github.com/yt-dlp/yt-dlp), built with Rust and Tauri. Download video with audio to MP4, or extract audio to MP3.

## Screenshots

| Download | Options |
| --- | --- |
| ![Download tab with URL, format, and queue controls](docs/images/ytdlp-rusty-gui-download.png) | ![Options tab with quality, subtitle, metadata, cookie, and updater controls](docs/images/ytdlp-rusty-gui-options.png) |

## Features

- Choose video and audio formats before downloading video.
- Save a preferred video resolution, audio quality, audio language, and output folder.
- Switch between Light, Dark, and System appearance.
- Queue up to ten downloads and process them one at a time.
- Identify and tag MP3s with MusicBrainz, optional AcoustID fingerprints and Cover Art Archive artwork.
- Search local Download History by playlist, channel, title, URL, output path or error message.
- Download creator or automatic subtitles, with language and embedding controls.
- Embed thumbnails and metadata, or save a separate thumbnail image.
- Use cookies from an installed browser or a Netscape cookie file.
- Keep yt-dlp current automatically when its installation method supports app-managed updates.
- See live download progress and merging/conversion activity.
- Cancel a download and keep partial files for a later retry.

**Resolution:** selects the highest available resolution at or below your preference. If all available resolutions are higher, it selects the lowest. You can override the selected format.

**Audio quality:** High is the default. For video downloads, High/Low selects among the available audio formats within the language preference. For MP3, it controls conversion quality using the best available source; it cannot improve the original recording.

**Audio language:** For MP3, each video or playlist item uses the best audio-only track in your chosen language, including regional variants such as Brazilian Portuguese for Portuguese. If only a matching video-with-audio format exists, the app extracts its audio. If a language match is unavailable or you have no preference, yt-dlp uses its usual best audio source.

## Required tools

The app does not bundle these tools. Install them separately and make them available on your `PATH` (the folders your operating system searches for programs):

- **yt-dlp:** retrieves media. Follow its [installation instructions](https://github.com/yt-dlp/yt-dlp#installation).
- **FFmpeg and FFprobe:** merge video/audio and convert audio to MP3. Install the actual programs, not a Python package with a similar name. See [yt-dlp dependencies](https://github.com/yt-dlp/yt-dlp#dependencies).
- **For full YouTube support:** follow the [yt-dlp EJS setup guide](https://github.com/yt-dlp/yt-dlp/wiki/EJS) for a supported JavaScript runtime and the challenge-solving component.

Check the core tools in a terminal:

```sh
yt-dlp --version
ffmpeg -version
ffprobe -version
```

The app checks yt-dlp at startup and verifies that FFmpeg and FFprobe can run before each download. If either is missing or fails its check, the app explains what needs attention before fetching media. Each check has a five-second timeout. On macOS and Linux, the app reads your login-shell PATH at startup so desktop-launched builds can find Homebrew and other user-installed tools.

## Build and run

Install current stable Rust using [rustup](https://rustup.rs/), Git, and the [Tauri prerequisites for your operating system](https://v2.tauri.app/start/prerequisites/). These include platform build tools and system libraries; installing Rust alone is not sufficient.

Install the Tauri command-line tool:

```sh
cargo install tauri-cli --version "^2" --locked
```

Get this project:

```sh
git clone https://github.com/KwisatzJim/ytdlprustygui-tauri.git
cd ytdlprustygui-tauri
```

Run the development app:

```sh
cargo tauri dev
```

Build the app and installers for your current operating system:

```sh
cargo tauri build -- --locked
```

For a universal macOS release, run `scripts/build-signed-dmg.sh --notarize`. See [macOS release instructions](docs/MACOS_RELEASE.md) for prerequisites and Keychain setup. The script signs both the app and installer, staples Apple's tickets and checks the mounted copy.

With the default Cargo target directory, output is under **`target/release/bundle/`** in this repository. There is no `src-tauri/` subdirectory. Explicit cross-compilation targets or a custom `CARGO_TARGET_DIR` change the output location.

The frontend is plain HTML, CSS, and JavaScript; no `npm install` or frontend build step is required. Node.js is needed only to run the JavaScript tests below, unless you separately configure it as yt-dlp's JavaScript runtime.

## Using the app

1. Paste a video URL and choose an output folder.
2. Set your quality preferences and download type.
3. For **Video+Audio**, click **Fetch Formats**, then review or change the selected formats. For **Audio Only**, fetch is not required.
4. Click **Add to Queue** and watch the status. Video and audio transfers may report separate percentages; merging or conversion can continue after a transfer reaches 100%. After completion, use **Open Downloads Folder** to reveal the result.
5. Use **Cancel Download** to stop an active download. Partial files remain; retrying the same URL, folder, and formats may resume the transfer where yt-dlp supports it.

Changing the URL clears previously fetched formats. If a format lookup stalls, the app stops it after 45 seconds and makes the controls available again. Format tables start collapsed and can be expanded for more detail. The window grows downward as controls appear, up to the available screen space; longer content remains scrollable.

Options reports when preferences cannot be read or saved. Use **Retry Save** after resolving a save error. If preferences could not be read at startup, changes stay active for the current session and the app preserves the existing file.

### MusicBrainz

Open **MusicBrainz** and choose one or more MP3s, or select a successful MP3 from Download History that is still on disk. Check the suggested title, artist and album. Choose **Search MusicBrainz**. Clear the album field if you want to compare different releases. A recording can appear on several albums, so compare the release, track number, date and cover before saving.

**Tag new MP3s automatically** is opt-in. Enable it under MusicBrainz after setting up fpcalc and both AcoustID keys. Each new MP3 is checked as soon as yt-dlp finishes it, including individual playlist tracks. The next download job waits until the checks finish. Cancelling a download still allows checks for completed tracks. Skipped files, earlier downloads and videos are excluded.

Automatic matching compares up to eight plausible AcoustID recording IDs against MusicBrainz. It requires a single remaining recording scoring at least 0.90 and an official release. Track duration normally needs to agree within two seconds. A difference up to five seconds requires at least 0.95, agreement between recording and track titles, and corroborating artist and album details or matching recording and album artist credits. An unofficial release cannot supply tags but can still make a recording ambiguous.

A matching playlist title can narrow the album editions. On a single disc, the track position and the verified previous track in the same playlist can help settle a tie. If several editions have identical artist, title, album, album artist, year, disc and track, Rusty GUI writes the shared details and recording ID and leaves the release ID unset. It keeps conflicting tags for review. Existing artwork is preserved. Downloading artwork remains optional and manual.

For temporary MusicBrainz failures, the worker waits 12 seconds and then 24 seconds before two additional attempts. It reuses the fingerprint results. Downloads within the playlist can continue during the wait. Unresolved issues remain available for review.

Open **MusicBrainz → Automatically Tagged** for saved matches, their timestamps, paths and reasons. Choose **Restore Original** and confirm to undo an automatic edit. Keep the hidden backup beside the MP3. The app checks both files and refuses to overwrite later edits or restore damaged backups. Restore keeps the current file permissions and Finder tags. A successful restore removes the entry and retains the backup. The local file `automatic-tags.json` stores the history and file checksums separately from Download History. Only automatic writes made since 0.6.0 have restore records.

**MusicBrainz** shows the number of unresolved files. Ambiguous releases, missing credentials, lookup errors and interrupted checks stay in a local review list across restarts. Open the tab to see why, use **Identify by sound** or a text search and save your choice, or dismiss the review without changing the file. **Show all recent MP3s** includes successful files. Clearing Download History leaves this separate review list intact. The list stores file paths, titles, channels, playlist names and status in `music-reviews.json` alongside preferences.

**Look up new MP3s automatically** is the separate text-only option. It is off by default and is disabled while automatic tagging is enabled. When enabled, new successful MP3s are looked up in sequence after their download job finishes. Results are held for review during this session. This uses title and available artist and album details. It does not upload audio or change the MP3 automatically.

When the filename is misleading, use **Identify by sound**. Install Chromaprint with `brew install chromaprint` on macOS or the package providing `fpcalc` on Linux. In AcoustID settings, enter your [application key](https://acoustid.org/new-application) and your separate [personal user key](https://acoustid.org/api-key). The application key identifies the software. The user key identifies your account. [AcoustID requires both for lookups from January 1, 2027](https://acoustid.org/webservice#api-keys). If you previously saved only an application key, keep it and add the user key. Error 21 means the service requires a user key.

On macOS, save each key separately to Keychain. A blank field uses the saved value. Type a temporary override to use it for this session. Forgetting a saved key removes it locally without revoking it at AcoustID. On Linux, enter keys each session. The app calculates a fingerprint locally and sends it with the duration and credentials to AcoustID. MusicBrainz supplies recording and release details. Text search works without either key.

**Fill missing tags** keeps existing values. **Correct tags** can change existing values and recording identifiers after a second confirmation. Review the change list before confirming. Existing artwork stays in place. When a cover is available from the [Cover Art Archive](https://musicbrainz.org/doc/Cover_Art_Archive/API), you can choose whether to add it to an MP3 without artwork.

The writer checks for changes since the preview, verifies that audio bytes are unchanged, and keeps a hidden `.rusty-original-*.bak` beside the MP3. The app displays its path. To restore, keep the edited MP3 separately and copy the backup to the original filename. In Finder, press Command + Shift + period to show hidden files. Files with unsupported tags, multiple hard links or a symbolic link in place of the file are left untouched. Choose **Refresh tags** after external edits.

### Download History

Open **Download History** to see new activity on this device, newest first. Expand a row to see the original video and playlist links, channel or uploader, local date and time, and final file location when available. Use the copy buttons to reuse links. Search or filter by **Successful**, **Failed**, **Cancelled** or **Skipped**. Use **Show more** to see older entries.

Audio playlists produce one record per processed item. During a long playlist, use **Refresh** to see completed items. For selected tracks, the item number reflects the original playlist position. If the site supplies no position, the number is omitted. An existing file or empty playlist can appear as **Skipped**. An entry records the path at download time and stays unchanged if you later move the file.

New failed entries include the available error message with sensitive details filtered. Older entries remain readable. Missing error details from earlier versions cannot be recovered. Records are stored in `history.jsonl` alongside the app settings. On macOS the default directory is `~/Library/Application Support/com.jim.ytdlprustygui/`. History keeps recognized YouTube and numeric Vimeo page links. Direct media links and unknown page formats are omitted. Previously stored private links may still exist on disk until you clear history. Treat the file as private because it contains viewing history and local paths. **Clear History** asks for confirmation and removes the records only. Your downloads and preferences stay in place.

### Playlist limitations

Video format fetching accepts single videos and rejects playlist-only URLs. When a video URL also contains playlist parameters, Video+Audio fetches formats and downloads only that video.

Audio-only mode passes the URL to yt-dlp and processes every playlist item as a separate MP3. Playlist and release MP3s are grouped in a subfolder named from the source playlist. When available, the playlist ID distinguishes releases with the same name and the track number keeps the original order. Standalone tracks stay directly in the selected output directory. Existing files are not reorganized. Folder names describe the source and do not change embedded album tags. The app displays a reminder when Audio Only is selected. Playlist items run within one queued audio job; the app does not provide per-item playlist selection.

## Development checks

From the repository root:

```sh
cargo test --locked --lib
node --test tests/*.test.cjs
node --check frontend/main.js
git diff --check
```

Rust tests include a simulated downloader and cancellation of its child process on Unix. Restricted environments may block the process inspection needed for that test. These tests do not download real media. Use `--offline` with Cargo when dependencies are already cached.

## Distribution status

The app targets macOS and Linux. The GUI has been tested interactively on macOS, and the x86-64 AppImage has been built on Ubuntu and manually verified on Linux. Its bundled-library audit verified 178 libraries with none unresolved. Windows packages are not planned. Release notes should identify the platforms tested and how each installer is signed.

Download the current packages from the [latest YT-DLP Rusty GUI release](https://github.com/KwisatzJim/ytdlprustygui-tauri/releases/latest).

See [macOS release verification and installation](docs/MACOS_RELEASE.md) for the local Apple-silicon candidate and its signing status.

See [Linux release preparation](docs/LINUX_RELEASE.md) for the Ubuntu-server build and verification process.

### Linux AppImage troubleshooting

If AppImage bundling fails with `Strip call failed` and an unsupported `.relr.dyn` section, try skipping linuxdeploy's strip step:

```sh
NO_STRIP=true cargo tauri build -- --locked
```

This is a workaround for that packaging error, not a substitute for testing the resulting AppImage on the intended distributions.

## License

[MIT](LICENSE), copyright 2026 Jim Kelley. External tools retain their own licenses.
