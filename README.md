# Obtainit

An [Obtainium](https://github.com/ImranR98/Obtainium)-style updater for **Linux and Windows** desktops.
This fork is tested and released for **Linux only**; the Windows code is inherited and untested.
A macOS version is being tried out, see [macOS test build](#macos-test-build).
Track apps on GitHub, GitLab, Codeberg/Forgejo or any download page, and install new releases as
soon as they're published.

- **Engine:** [lifter](https://github.com/cjrh/lifter) (Rust), turned into a library: `crates/lifter-core`
- **UI:** Material 3 (Google's [`@material/web`](https://github.com/material-components/material-web)
  components and the same seed-color theming that Flutter apps like Autonomix and Obtainium use)
- **Shell:** [Tauri 2](https://tauri.app): small native binary, system tray, notifications

## Features

**Sources**
- GitHub (with optional token), GitLab (incl. self-hosted), Codeberg / Forgejo / Gitea
- Any web page: lifter's HTML method (CSS selector + link regex + optional version selector)
- Any JSON API: lifter's `api_json` method (JSONPath for version, URLs and commit)

**What it can install**

| Linux | Windows |
|---|---|
| AppImage (+ app menu entry) | Setup `.exe` (silent install for NSIS, Inno Setup, Squirrel, WiX) |
| Portable binaries into `~/.local/bin` | MSI (`msiexec /passive`) |
| Binaries pulled out of `.tar.gz/.xz/.zst/.bz2/.zip/.gz` (lifter) | MSIX |
| Whole archives unpacked to a folder (+ menu entry) | Portable `.exe` and `.zip` apps (+ Start menu shortcut) |
| `.deb`, `.rpm`, Arch packages (via `pkexec`, like Autonomix) | |
| Flatpak bundles (user install), Snaps | |

**Per-app options (Obtainium's, plus lifter's)**
- Include prereleases · fall back to older releases · verify GitHub's "latest" tag
- **Projects with tags but no releases** (like Blender): version from the git tags, files from a download link you set
- Filter release titles / notes by regex (invertible) · sort by date, version or API order
- Minimum release age · use latest file upload as release date
- Version from tag, title or date · version extraction regex + match group · "any change" mode (for `nightly` tags, with commit tracking)
- File-name filter regex (invertible) · automatic OS/CPU matching (lifter's scoring) · force an install type
- Files to extract from archives and rename (lifter's `target_filename(s)_to_extract_from_archive` / `desired_filename`)
- Silent install / custom installer arguments · menu shortcut · SHA-256 verification (GitHub digests)
- Use a copy you installed another way: **I already have it** finds it in your app menu
- Track-only · exempt from background updates · skip notifications · ignore a version
- Custom launch command · command to run after each update

**App-wide**
- Background checks on a schedule, notifications, optional automatic updates
- Tray icon, close-to-tray, start with the system (hidden)
- Search, filter chips, categories, favorites, sorting, "Update all"
- Import Obtainit backups, **Obtainium exports**, **lifter.config** files, or URL lists
- Export to Obtainit JSON or **lifter.config** (to run the same downloads headless with `lifter`)
- Logs page (lifter-core's messages included)
- Works down to phone-width windows; compact list option

**Themes**
- Auto / Light / Dark mode, with a separate theme for the light and the dark slot
- Material You default themes generated from any palette color, plus an optional separate accent color
- Templates: Paper, Solarized, Nord, Rosé Dawn, Black (OLED), Dracula, Catppuccin Mocha, Midnight
- Custom themes: pick background, surface, text and accent from a full RGB/HSV spectrum picker,
  with a live preview of the whole app and contrast warnings; or duplicate a template and tweak it

**Updates itself**
- Listed among your apps, so you can see update checks working; remove it if you like
- Checks github.com/AquaOctet/Obtainit releases on startup and on the app schedule
- Detects how it was installed (AppImage, .deb, .rpm, Windows setup, MSI), downloads the matching
  prebuilt file, verifies its SHA-256, installs it and restarts (optionally fully automatic)

## Layout

```
crates/lifter-core/   lifter's engine as a library: http (retry/backoff), scrape (json/html),
                      assets (platform scoring), archive (extraction), version, config (lifter.config)
src-tauri/src/
  sources/            GitHub, GitLab, Forgejo, HTML, JSON
  resolve.rs          release filtering pipeline + asset ranking
  install/            portable (lifter), linux (AppImage/deb/rpm/pacman/flatpak/snap), macos, windows
  ops.rs              check / download / verify / install / uninstall
  scheduler.rs        background checks, notifications, auto-updates
  import_export.rs    Obtainit, Obtainium, lifter.config, URL lists
src/                  Svelte 5 + Material 3 UI
```

## Security

This is a maintained fork of [Shantil-K/Obtainit](https://github.com/Shantil-K/Obtainit). Differences:

- Updates itself only from this fork, and only when the release file has a SHA-256 digest.
- Installs in the background only files with a published checksum (GitHub provides them; GitLab,
  Forgejo and web pages don't, so those updates are announced instead).
- GitLab and Forgejo tokens go only to the host set next to them. For a self-hosted server, change it.
- Never overwrites a file or folder it didn't install, and unattended updates can't add new program names.
- Imports drop commands, file lists and insecure options; reinstall an imported app to manage its files.
- `settings.json` holds access tokens in plain text, readable only by your user.

A checksum proves the download matches the release, not that the release is trustworthy: apps run
with your permissions, and system packages install as root. Only add projects you trust.

## Private GitHub repositories

One login covers every repository you can see. Install the [GitHub CLI](https://cli.github.com), then:

```bash
gh auth login
```

In Obtainit, turn on **Settings → Access tokens → Use my GitHub CLI login**. Obtainit asks `gh` for
the login when it needs it, sends it only to GitHub's API, and doesn't save it. That login can
usually change your repositories too; Obtainit only reads.

To give Obtainit less access, leave the switch off and paste a fine-grained token with
**Contents: Read-only**. Each one covers a single account or organization, which may have to approve it.

## Building

Requirements: Rust (stable), Node 20+, and the [Tauri prerequisites](https://tauri.app/start/prerequisites/)
(on Debian/Ubuntu: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev`).

```bash
npm ci --ignore-scripts
npm run tauri dev        # run with hot reload
npm run tauri build      # Linux: .deb, .rpm, .AppImage   Windows: NSIS .exe, .msi
```

Windows installers must be built on Windows, and Mac apps on a Mac.

Tests:

```bash
cargo test                                         # unit tests
cargo test -p obtainit -- --ignored --nocapture    # real downloads/installs into temp folders
```

UI preview in a normal browser with a fake backend: `VITE_MOCK=1 npx vite`, then open
`http://localhost:1420/?page=app&id=ripgrep` (also `?page=add`, `?page=settings`, `?theme=dark`).

## macOS test build

For Apple Silicon (M1 and newer), macOS 11 or later. It isn't part of the releases yet: open the newest
green *Build* run in the Actions tab and download `obtainit-macos-test` (you need to be signed in to GitHub).

1. Unzip it, open the `.dmg` and drag Obtainit to Applications.
2. Open it. macOS blocks it, because it isn't signed with a paid Apple developer account.
3. Go to *System Settings → Privacy & Security*, scroll down and choose **Open Anyway**. This is needed once.

It installs apps from `.dmg`, `.zip` and `.tar.gz` files into `~/Applications`, and command-line tools into
`~/.local/bin`. It refuses an app whose code signature is damaged, and an update signed by a different
developer than the copy you have. `.pkg` installers aren't supported.

## Releases and lifter updates

```bash
scripts/release.sh prepare patch   # or minor / major / 1.2.3; then open and merge a pull request
scripts/release.sh tag             # tags merged main
```

The tag makes `.github/workflows/build.yml` build the Linux packages and draft a GitHub release. Test
the files, then publish the draft: installed copies offer it as an update from then on. Check that a
file was built here with `gh attestation verify <file> --repo AquaOctet/Obtainit`.

To see what changed in upstream lifter, run *Check upstream lifter* from the Actions tab. If
cjrh/lifter has a release newer than the one in `crates/lifter-core/UPSTREAM`, it opens a pull request
listing the changed engine files and commits. lifter-core is lifter's engine restructured as a library, so
upstream changes are ported by hand on that branch. Merging the PR releases nothing: when you are
ready, cut a release as above.

One-time repository setting for the bot PRs: *Settings → Actions → General → Workflow permissions →
"Allow GitHub Actions to create and approve pull requests"*.

## Where things are stored

| | Linux | Windows |
|---|---|---|
| Apps & settings | `~/.config/obtainit/` | `%APPDATA%\obtainit\` |
| Log | `~/.local/share/obtainit/obtainit.log` | `%APPDATA%\obtainit\obtainit.log` |
| Single binaries (default) | `~/.local/bin` | `%LOCALAPPDATA%\Obtainit\bin` |
| AppImages / unpacked apps (default) | `~/Applications` | `%LOCALAPPDATA%\Obtainit\Apps` |

## License

AGPL-3.0-or-later, because the engine comes from lifter (AGPL-3.0).
