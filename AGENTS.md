# Contributor guidance

The Rust backend lives in `src`. The HTML, CSS and plain JavaScript frontend lives in `frontend`.

Run `cargo test --locked --lib` and `node --test tests/*.test.cjs` from the repository root. Use test stubs and temporary directories for process and settings tests. Validate packaging without accessing personal browser profiles or contacting a real download service.

Download History uses structured yt-dlp output in `src/history.rs` and a separate `frontend/history.js` view. Keep download outcomes independent of history storage failures. Test with temporary directories, simulated events and silent local fixtures. Cover mixed playlist outcomes, pre-existing output files, URL privacy, clearing history and cancellation after an item succeeds. Keep cookies, raw command logs and stream links out of history.

For playlist changes, verify folder confinement, single-track output, and error attribution across consecutive failures. Keep compatibility with older history entries that have no error field. Use only sanitized error summaries in saved history.

MusicBrainz uses src/music.rs for Tauri commands and scoped previews, src/catalog.rs for network lookup and src/tags.rs for file edits. Keep lookups opt-in, keys out of settings and history, and writes bound to the reviewed file digest and candidate. Use generated silence for tag fixtures, offline provider responses for regular tests, and verify backup hashes, unchanged audio bytes and existing artwork. Run the ignored local fixture tests with cargo test --locked --lib -- --include-ignored when FFmpeg, FFprobe and yt-dlp are available.

Use src/keychain.rs for separate macOS AcoustID application and user credentials. Return only status to the webview, never a saved key. Exercise lookup selection using test doubles. Keep real keys out of fixtures, arguments, logs and app settings.

Automatic tagging in src/autotag.rs consumes only verified new MP3 completion events. Never infer permission to tag from a history scan, a restored review or a text match. Preserve manual preview checks and keep automatic tagging opt-in. Exercise incomplete editions, interrupted jobs, skipped paths, changed files, review persistence and backup verification with offline fixtures. Keep session keys out of job records, diagnostics and persistent state.

Keep recording disambiguation separate from release selection. Require matching original and tagged digests when restoring. Exercise interrupted publication and restore, competing unofficial recordings and equivalent editions. Test packaging with `python3 scripts/test-signed-dmg.py` before signing. Use the release script for signed builds. Apple submission is explicit via --notarize and a notarytool Keychain profile.

Test private direct URLs and selected playlist positions with offline events. Verify that failed edits leave no unreferenced backup and restore preserves newer file attributes. Test AcoustID error 21 with synthetic keys and keep both credentials out of diagnostics.
