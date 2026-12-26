# Universal macOS releases

Use a Mac with Xcode, an unlocked Developer ID Application certificate and private key, Rust and Tauri CLI 2. Install both targets once.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
```

Use an existing notarytool Keychain profile or create one with `xcrun notarytool store-credentials "MyProfile"` and follow the prompts. Store only the profile name in `~/.config/ytdlprustygui/notary-profile` as one line of plain text. Alternatively set `NOTARY_PROFILE` for the build. If multiple signing identities exist, set `SIGNING_IDENTITY` to the full certificate name.

Run this from the repository root for a release that you authorize submitting to Apple.

```sh
scripts/build-signed-dmg.sh --notarize
```

The script builds the universal app with Tauri signing deferred, then applies Developer ID signing with hardened runtime and a secure timestamp. It sends an app archive and the signed disk image to Apple separately. It staples both tickets, verifies Gatekeeper acceptance, mounts the image read-only to check the bundled app, and writes SHA256SUMS. The early Tauri message about skipping signing applies only to the intermediate bundle. No Apple password environment variables are required.

Omit `--notarize` for signing alone. This skips Apple submissions and Gatekeeper acceptance checks. Use `OUTPUT_DIR` to change the destination parent from `target/macos-distribution`. Each run creates a fresh directory. For an already built universal bundle of the current version, set `APP_PATH` to its absolute path.

## Install and test

Open the verified DMG and drag the app to Applications after quitting the previous version. Install yt-dlp, FFmpeg and FFprobe following the README. Sound matching also needs Chromaprint (fpcalc) and separate AcoustID application and user keys. A change of signing identity may prompt for Keychain access. Test preferences, history, MP3 processing, restore and cancellation on each supported architecture.

## Historical 0.3.0 verification record

Verified on 2026-09-18:

- Version: 0.3.0; architecture: arm64 (Apple silicon).
- DMG: `target/release/bundle/dmg/YT-DLP Rusty GUI_0.3.0_aarch64.dmg`.
- `hdiutil verify`: passed.
- `codesign --verify --deep --strict --verbose=2`: passed for both the build output and the app mounted from the DMG.
- Signature: ad hoc, with sealed resources and hardened runtime; no Developer ID or notarization.
- Tests: 33 JavaScript tests and 21 Rust tests passed.
- SHA-256: `19acf865d5e695d130d27d2e3321d899c7224efe081faa5636aaf22dba2717a8`.
- Packaged app: manually confirmed for tabs, yt-dlp updating, format fetching, and Firefox cookies.

The Linux x86-64 AppImage has separate verification; Intel macOS is not currently offered. This candidate is prepared for the GitHub `v0.3.0` release.
