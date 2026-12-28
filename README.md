# Dial

[![GitHub](https://img.shields.io/badge/GitHub-peipeitu%2Fdial-24292f?logo=github)](https://github.com/peipeitu/dial)
[![Issues](https://img.shields.io/github/issues/peipeitu/dial)](https://github.com/peipeitu/dial/issues)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

Dial is a small cross-platform Tauri desktop dashboard for AI coding usage statistics. It reads Codex account token activity through the official app-server and reads local data for session details and other providers.

## Upgrading to 0.3.0

1. **Quit every running copy of Dial from the tray menu and privately back up the entire `ai-usage` folder before upgrading.** Closing the window leaves Dial running. The usual locations are `%APPDATA%\ai-usage` on Windows, `$XDG_CONFIG_HOME/ai-usage` (normally `~/.config/ai-usage`) on Linux and `~/Library/Application Support/ai-usage` on macOS.
2. Keep one version active. Older builds can overwrite newer history, discard account snapshots or bypass folder protections. Avoid downgrading in place. If you need to return to an older build, quit all instances, preserve the complete newer folder separately and use the intact pre-upgrade backup with the older build. Changes since that backup will be absent.
3. The Codex dashboard queries the service through your signed-in Codex CLI by default, even on first launch with scheduled refresh off. To stop future queries for a folder, open **Settings → Data & cache → Codex history → View inventory**, select **Pause account queries**, preview and confirm. This leaves existing data in place. See [folder controls](#controlling-future-collection-and-local-visibility).

Dial reuses existing settings and history. No manual migration is required. The first scan may rebuild caches and use extra disk space. Deleting session logs leaves retained history in place. [History migration](#optional-history-migration-and-rollback) is optional and its rollback changes the storage format only.

## Supported AI Sources

- Codex
  - Reads local Codex data from `CODEX_HOME` when set.
  - Defaults to `~/.codex`.
  - Shows the local sign-in name when available. Any plan inferred from session logs is labeled as local.
  - Reads account token totals and daily history using the official `account/usage/read` method through an installed Codex CLI. Sign in to that Codex home with ChatGPT; API-key-only login cannot provide this activity.
  - Shows the last 1, 7, and 30 calendar days ending at the latest service-reported date, plus a visible “Data through” date. These are service date buckets, not rolling-hour windows; the service may lag behind today.
  - By default, caches the last successful account snapshot separately from local estimates when Dial can identify the Codex home, account and user. A failed query shows a matching snapshot marked as cached, or an unavailable state. A newer successful response replaces the snapshot, including downward corrections. A delayed scan keeps a more recently fetched snapshot for the same identity. Missing dates are unknown and partial totals show returned-day coverage.
  - Token totals and token charts do not depend on local session files. Model/workspace details and recent sessions still describe local records and may be incomplete after deletion. The service does not document a guarantee that deleted sessions remain in account history forever.
  - Does not estimate dollar costs from account token activity.
- Claude Code
  - Reads local Claude Code session logs from `CLAUDE_CONFIG_DIR` or `CLAUDE_HOME` when set.
  - Defaults to `~/.claude`.
  - Aggregates assistant message usage from Claude Code JSONL logs.
  - Matches Claude plan labels to the latest unambiguous telemetry email when available. This label cannot establish who owns earlier sessions.
- GitHub Copilot
  - Reads local VS Code Copilot extension storage from `GITHUB_COPILOT_HOME` or `COPILOT_HOME` when set.
  - Defaults to VS Code/Copilot global storage, such as `~/Library/Application Support/Code/User/globalStorage/github.copilot-chat` on macOS.
  - Aggregates recognized local Copilot chat usage fields and falls back to text-length token estimates when explicit token usage is unavailable.
- Cursor
  - Reads local Cursor editor storage from `AI_USAGE_CURSOR_HOME` or `CURSOR_HOME` when set.
  - Defaults to Cursor global storage, such as `~/Library/Application Support/Cursor/User/globalStorage` on macOS.
  - Aggregates recognized local Cursor chat/composer usage fields and falls back to text-length token estimates when explicit token usage is unavailable.
- ChatGPT
  - Reads local ChatGPT data from `AI_USAGE_CHATGPT_HOME` or `CHATGPT_HOME` when set.
  - Defaults to common ChatGPT desktop app storage, such as `~/Library/Application Support/com.openai.chat` on macOS.
  - Can also read ChatGPT export folders that include `conversations.json`.
  - Aggregates recognized local/exported conversation fields and falls back to text-length token estimates when explicit token usage is unavailable.
  - Shows local activity-based usage-window estimates when official quota data is unavailable.

## Accuracy Notes

- Dial makes read-only Codex account usage requests through the locally installed official CLI using its existing login. It does not upload local session logs. Other providers use local files.
- Codex account token activity is not a billing statement or a quota percentage. If it is unavailable, Dial shows a matching cached snapshot when the folder policy permits, or marks the result unavailable. Local estimates never substitute for account totals.
- Claude Code, GitHub Copilot, Cursor, and ChatGPT token/activity numbers are local estimates. The app shows token usage for these providers instead of dollar costs unless a reliable price model is available.
- Claude Code quota cards and tray values are rolling local estimates. The countdown indicates when the oldest observation leaves the window. ChatGPT shows activity counts. Copilot and Cursor have no quota panel.
- Local token charts use calendar days. A conversation summary contributes to a specific day only when no positive token event exists and both timestamps fall on that day. Unassignable usage can still count toward local lifetime totals. Future samples are excluded. Account charts use service dates and skip missing days in averages and comparisons.
- Codex quota windows come from local session snapshots. Refreshing the tray alone does not run an account token query. A refresh drops expired windows. Without a valid reset time, each observation expires after one window duration.

### Overlapping local records

Dial caches files independently and checks for overlap within each provider before calculating totals and activity. Claude Code uses explicit session and message identifiers, keeping separate workspaces, subagents, models and requests distinct. Copilot, Cursor and ChatGPT require matching conversation and message identifiers with consistent timing, role and usage. Ambiguous copies can still count more than once. Cursor composer summaries can overlap message details. Codex preserves each thread’s attribution when multiple threads share one local log.

## Local data

Dial keeps the existing `ai-usage` configuration directory. It stores settings, retained Codex history and per-provider scan caches there. Local aggregates are scoped to a data directory and may span multiple logins. Account token snapshots use a separate identity key. These files can contain names, identifiers, paths and session metadata. Treat them as private.

Dial uses a sibling `usage-history.json.lock` file to coordinate history updates across instances. The file remains after the lock is released. Dial skips the write and warns if it cannot read the history or obtain the lock for an update. It can still display a successful account query. On Unix, newly written settings, history and cache files are accessible only to their owner. Parser upgrades can cause a one-time rescan of local files.

### Account changes and retained history

- Use a separate data directory for each login. Dial checks shared settings and changes to previously scanned, enabled Codex data on focus and about every three seconds. These checks run locally. A detected switch clears affected results and cancels stale work. Refresh to load current data. A rapid switch back can escape detection if no other snapshot was saved. Changes in external credential stores may be invisible.
- Hiding the main window clears dashboard results and pauses its scans. The tray can still refresh local quotas. Reopening checks settings and starts a fresh dashboard scan, including a Codex account request when Codex is selected and queries are allowed, even with scheduled refresh off.
- Codex account snapshots are keyed by the exact home path, account ID and user subject. Ambiguous keys, inconsistent claims and logins that change during a query cannot use an offline snapshot. If the CLI is managing sign-in outside the local file, a successful response can be shown for that refresh only. Dial does not store access or refresh tokens in its history.
- Local sessions, workspaces, quota observations and historical maxima belong to the directory. When Dial detects multiple logins there, it hides those details and stops merging local history for that directory. Account totals remain subject to the folder query policy. This also applies to tray quotas. When Dial confirms two distinct logins in one directory, it saves a shared-directory marker so isolation survives restarts, including offline and tray-only switches. A failed write can leave the marker in memory until the next retry. Old local records alone cannot reveal prior logins.
- Other providers aggregate local data across the selected roots. Display names and plans are hints. Conflicting identities can result in a generic provider label. Refreshing clears previous dashboard results and tray values while the new lookup runs.
- Signing out, removing source logs and rebuilding the scan cache do not erase retained Codex history. There is no automatic reassignment, purge or account retention deadline. Dial leaves unreadable history, unknown fields, duplicate keys and malformed object structures untouched. See [upgrade and backup precautions](#upgrading-to-030).

### Reviewing saved Codex history

In **Settings → Data & cache → Codex history**, select **View inventory** to see counts across directories and date coverage per saved account snapshot. Rows have no names or identifiers. The inventory reads the local history and storage metadata without starting scans, contacting the service or changing history.

**View unassigned history** shows the selected Codex directory's retained daily token highs and counts of sessions by creation date. A missing value is different from zero. These local aggregates can span logins, even when hidden on the dashboard. Anyone with access to this app can reveal them. Dates and counts can disclose activity. The preview closes on focus loss, navigation away, hiding the window or detected context changes. Account actions are separate from this read-only preview.

### Exporting and cleaning the current Codex snapshot

Enable Codex, sign in and open **View inventory → Current Codex account**. Select an action and **Preview impact**. Dial resolves the current folder, account and user locally. It cannot select an account by the position of an anonymous row. The preview makes no service request. If the login, history or applicable UTC cutoff changes, open a new preview. You can review folder controls even after removing the last snapshot.

- **Export account snapshot** opens a folder chooser after confirmation. Dial creates a new plaintext `dial-usage-*.json` containing the UTC fetch time, daily token counts and the lifetime total if available. It excludes account identifiers, credentials, paths and session records. Keep these activity dates and values private. Publication requires a filesystem that supports hard links. Existing files are never overwritten. A forced exit can leave a private temporary file in the chosen directory.
- **Simulate automatic retention (read only)** compares 30, 90 and 365 UTC calendar days through today. Each row shows its cutoff and how many recorded days fall inside or outside the window. A zero-token day counts. Gaps do not. The preview reports the active snapshot, any known inactive copy, the presence of a lifetime total and the folder policy separately. It refuses future-dated active records. There is no confirmation step. Dial saves no rule and deletes nothing, even if all days fall outside a window. The next service response may include older days again.
- **Keep the last 30, 90 or 365 UTC days** removes earlier service dates once. Today counts as one calendar day. Missing dates do not extend the range. The fetch time and lifetime total remain, so the latter can still include older usage. If all days would be removed, review the separate delete action. There is no scheduled purge.
- **Delete entire account snapshot** removes daily records, fetch time and lifetime total from the active file. It leaves the query policy unchanged. **Delete and pause** also blocks subsequent account queries for every login in this folder. Dial records protection and any pause before replacing the active history. If interrupted, the snapshot can remain with protection and pause already enabled. Reopen the inventory to check.
- **Clean the other copy** requires a separate preview and confirmation. It removes only this account's complete snapshot from the verified inactive format, including the original when v2 is active. It preserves the active file, other accounts and unassigned records. An unknown, missing or modified copy cannot be cleaned. Cleaning the original blocks direct rollback. Migrating again can copy any records still present in the active file.

Quit other instances before cleaning. For a lasting local removal, use **Delete and pause**, then preview the other copy separately. Check both results. Cleanup cannot be undone in Dial. It leaves session logs, retained local records, scan caches, backups, exports and remote data in place. It does not securely erase disk blocks. A forced exit during replacement can leave a private temporary file. Older builds, manually restoring files and external tools can bypass these controls.

### Controlling future collection and local visibility

Use the same inventory to preview and confirm a folder policy. It persists across restarts, storage switches, rebuilds and window reopening. Each folder is independent. All three modes allow local scans and tray refreshes, subject to directory protection. Switching modes keeps existing snapshots.

| Folder policy | Account query | Account snapshot on refresh |
| --- | --- | --- |
| Normal / resume | Yes | Save identifiable results and allow matching offline fallback. Service history can return after cleanup. |
| Live only | Yes | Display only the current response. No saved fallback or new account snapshot. |
| Paused | No | No account totals, saved fallback or new account snapshot. |

A query already sent cannot be recalled. A stale response cannot publish to the updated history. Dial checks the policy before invoking the CLI and stops if it cannot read the manifest. If a managed folder is opened through a different path or its location cannot be verified, return to the original path. Keep the state file with the history. Older builds may still make requests.

**Restore local details and tray quotas** applies only to a protection created by a single-login deletion with a verifiable owner digest. It requires the original account and user, no conflicting evidence and a separate confirmation. It keeps the query policy and does not recreate a snapshot. Choose this only for a folder you know has never been shared. Untagged logs can contain someone else's activity. A missing identity stays hidden. Detecting a different login permanently isolates local details. Older protection markers with unknown origin and confirmed mixed folders cannot be unlocked. Use a separate folder per login.

### Optional history migration and rollback

The default remains `usage-history.json`. Dial also maintains `usage-history.state.json` alongside it. This file tracks the selected format, write revisions, file digests, protection and query policies. Policy changes and snapshot deletion retain SHA-256 digests of folder paths and, when applicable, the login selector for isolation even after resuming. These markers contain no raw login IDs or paths. Someone who knows likely values can compare guesses. Keep these files private and back them up together while all instances are closed.

- To migrate, quit other Dial instances, especially older builds. In **Settings → Data & cache → Codex history → View inventory**, review the migration warning and confirm. This creates a second private copy in `usage-history.v2.json`, checks all accounts and unassigned records, then switches the active file. The original stays unchanged during ordinary v2 writes. Only a separate, confirmed copy cleanup can remove its account snapshot. Allow space for both histories and a temporary file.
- To test the switch and return immediately, turn off automatic refresh first. Reopen the inventory and choose rollback before refreshing, reopening the main window or otherwise updating history. The original and the staged copy must still match their initial contents. Rollback keeps the inactive copy and the isolation markers. A subsequent migration can reuse that file.
- After a new v2 history write, direct rollback is blocked to avoid discarding updates. If an older build edits the frozen original, or a selected file is missing or damaged, Dial stops using that history. Quit all instances and preserve the whole set before investigating. Removing the state file or restoring only one file can lose isolation evidence or make the history unreadable.
- A concurrent writer or storage switch can invalidate an in-flight result, even if the original format has already been restored. Refresh to query again. The lock coordinates cooperating versions only. File digests check consistency and do not encrypt data.

### Diagnosing and restoring history state

On ordinary history updates Dial writes compact JSON and calculates the active file checksum while writing. Existing indented files remain readable. Opening the inventory does not convert them. The full active history is still replaced on each update. When v2 is active, its frozen original is checked on read.

After a successful history state update, Dial stores a local recovery point in `usage-history.checkpoint.json`. It contains a copy of the state metadata, including privacy rules and directory digests, plus checksums of the history files. It contains no usage payload or credentials. Treat it as private and include it when backing up the whole configuration directory.

If the inventory cannot open, **Settings → Data & cache → Codex history → View inventory** shows a diagnosis. When the state file is missing or cannot be parsed and the completed checkpoint matches both history files, use **Preview recovery**. Review the counts for all folders, quit other Dial instances, then use **Confirm recovery**. Dial preserves a damaged original byte for byte in a separate `usage-history.damaged-*.json` and restores the state only. A new backup is synced to a private temporary file before publication via a hard link. If space, permissions, hard-link support or a conflicting backup prevents publication, recovery stops before replacing the damaged state. An existing identical backup can be reused. Restoring a missing state file needs no damaged-file backup. Reopen the inventory to check isolation and query settings. Future refreshes follow the recovered policy.

If the checkpoint or migration state shows that `usage-history.json` previously existed and that file is missing, Dial stops the refresh before querying the account. This prevents another login from replacing lost history with a new snapshot. A folder protection marker saved before the first history write can still be used. A checkpoint cannot recreate missing usage records.

A missing state file with a checkpoint blocks account requests, even when only legacy history exists. A readable conflicting primary, changed history, invalid checkpoint or incomplete write cannot authorize recovery. Without a verified recovery point, quit all instances and preserve the whole directory before investigating a complete trusted backup. Avoid deleting individual files. Legacy installations without a checkpoint remain compatible. If both metadata files are missing and there is no v2 file, Dial cannot distinguish this from a legacy installation. Checksums detect accidental changes and do not authenticate a manually restored set.

### Refresh and storage behavior

- Settings edits are applied in order. Each write merges the changed fields with the latest settings on disk. If another instance edits the same field, the last successful write wins. Running windows check for valid external settings on focus and in the background. Picking a directory uses the same save path. A later scan failure leaves the confirmed directory in place.
- Each provider runs one scan at a time. Compatible requests share the result. A stronger request, such as rebuilding during a normal scan, gets one follow-up scan. The tray can use a dashboard result. A tray-only scan never requests Codex account activity.
- Switching providers, changing the selected data directory or changing the chart period invalidates affected requests. Cancellation is checked between files and while waiting for Codex CLI replies. A partial scan displays a warning and leaves the last complete disk cache in place.
- Scan caches use one SQLite file per provider under `ai-usage/scan-cache/` with the extension `.dial-cache`. The existing sibling `.json.lock` coordinates writers across processes. A competing scan can read a consistent snapshot and show fresh results without publishing its changes.
- Each input file has an independent cache row. A complete scan commits updates and deletions together. An unchanged scan does not rewrite entries. SQLite can roll back an interrupted transaction on the next writable open. Fingerprints still include file identity, size, modification time and relevant SQLite WAL or rollback journals. Use **Rebuild cache** when an external tool preserves all observable metadata.
- On first use, Dial imports matching entries from the previous v2 JSON cache and reparses changed inputs. Old JSON remains untouched for compatibility and takes additional space. After import, the SQLite cache takes precedence. Earlier formats and incompatible parsers require a rescan. An inaccessible or unrecognized database is left in place and Dial can still scan the source files.
- Both cache formats can include private session metadata. Keep database files, their journals and legacy JSON private. Settings and retained usage history remain separate from the disposable scan cache.

## Current Scope

- Supports Windows and Linux release packages through Tauri. macOS can be built locally, but no macOS release package is published yet.
- Uses a Vue 3 + Vite renderer inside Tauri, with a centered header and provider switcher.
- Includes settings for Codex directory, Claude Code directory, GitHub Copilot directory, Cursor directory, ChatGPT directory, theme, accent color, chart period, enabled providers, and auto-refresh interval.
- Defaults to a 30-day chart period.
- Auto refresh can be disabled or configured in minutes. Manual refresh resets the auto-refresh countdown.
- Shows remaining usage in the system tray, with quota progress and live reset countdowns embedded in the macOS menu and shown in a Windows popup.
- Closing the main window keeps Dial running in the system tray. On macOS, it also hides the Dock icon; choosing “Open Dial” in the menu restores the window and Dock icon. Use “Quit” in the tray menu to exit completely.

## Development

Prerequisites: Node.js `^20.19.0` or `>=22.12.0`, Rust, and the platform dependencies required by Tauri 2.

```sh
npm install
npm run dev
```

`npm run dev` starts the Vite development server through Tauri. Use `npm run frontend:build` to build only the renderer into `dist/`.

If a local build after moving or renaming the checkout reports missing Tauri permissions under the previous path, use a fresh Cargo target directory for the build. The generated files under `src-tauri/target` are separate from the private `ai-usage` configuration directory.

Run tests:

```sh
npm test
```

### Native desktop acceptance

With a clean checkout, install the locked dependencies using `npm ci`. Use a native Rust host with Cargo, rustfmt and Clippy installed. On Windows use an interactive session with MSVC build tools, the Windows SDK and WebView2. On Linux install the Tauri build libraries and desktop tools. The following packages cover Debian Bookworm and the Ubuntu job.

```sh
sudo apt-get update
sudo apt-get install -y build-essential pkg-config libssl-dev file libwebkit2gtk-4.1-dev \
  libayatana-appindicator3-dev librsvg2-dev patchelf xvfb xauth x11-utils dbus-daemon openbox fonts-dejavu-core
```

Run as a regular desktop user. Without a Linux display the runner starts Xvfb, Openbox and a private D-Bus session with software rendering. It leaves the WebKit sandbox enabled.

```sh
npm run test:native -- --check
npm run test:native
```

The first command reports prerequisites and skips the tests. The second runs preflight, default tests and build, formatting, both Clippy configurations and the desktop test, in that order. A failure stops the run and marks remaining steps as skipped. The runner prints the host and Rust target, isolates provider and configuration directories, and uses a separate native build cache. Run on each OS being evaluated. Cross-compilation alone cannot verify a WebView or system tray.

[Native desktop acceptance](.github/workflows/native-acceptance.yml) runs only when dispatched manually. Windows and Ubuntu run independently, each starting with a clean dependency install. A failed job fails the workflow without cancelling the other platform. This workflow has read-only repository access, requires no signing credentials and never packages or publishes releases.

To run just the desktop scenario from a graphical session with `rustc` on PATH, use the following command.

```sh
npm run test:desktop
```

The command builds a debug-only binary with bundled Vite assets under `src-tauri/target/desktop-acceptance`. It starts a visible test window, operates the actual WebView controls, checks tray state through IPC and verifies local files and request counts. Let both test windows manage focus until the runner exits. It exercises offline fallback, retention simulation, live and paused policies, recovery of a missing state file, selective deletion, local visibility, a login switch and closing and reopening the window.

While a rebuild is blocked the test starts a second app with its own WebView. It reads the shared offline snapshot and confirms a pause from that window. The first window must reject the old confirmation and stop its query before the RPC timeout. During migration the test process deliberately exits with code 86. The runner verifies the interruption marker and reopens the same temporary profile to retry migration and roll back. Both launches must pass. A native fixture handles all account requests. The test build bypasses CLI discovery and uses a separate temporary configuration. Production builds exclude the test command. The desktop scenario runs separately from `npm test`, which includes a native subprocess test without a GUI.

### Synthetic benchmarks

Run the optional synthetic usage benchmarks with the same development dependencies.

```sh
npm run bench:usage
```

The frontend benchmark checks five 90-day chart models and two 512-point quota histories. The Rust test generates 420 days of Claude Code logs in a temporary directory and compares cold, cached, incremental and forced scans. It checks totals, cache reuse and full result equality across equivalent scans. Timings are diagnostic and exclude WebView rendering. The benchmark selects only the synthetic test and does not require a Codex login.

To compare whole-file JSON with a 64-shard prototype and exercise legacy imports, process crashes and concurrent writers against the same 420-day workload, run the isolated cache suite.

```sh
npm run bench:cache
```

The suite runs serially and uses synthetic files. Its SQLite counters measure inserted, updated and deleted rows and the encoded entry size. Physical disk traffic also includes indexes, pages and rollback journals. The sharding experiment measures storage operations only. See the [performance and recovery results](docs/usage-review.md) for the test boundaries.

To measure Codex history updates, offline refresh, retention preview and checkpoint recovery with four synthetic accounts, 1,825 days per account and 29,200 sessions, run the release benchmark.

```sh
npm run bench:history
```

The three cases cover legacy storage and v2 with either a compact or an indented frozen original. The benchmark reports elapsed microseconds and counts bytes in each synced JSON file, including temporary checkpoint states. Device traffic can differ due to filesystem metadata, caching and journaling. It calls the provider with synthetic service responses and excludes external CLI latency and WebView rendering.

The same command also runs a test-only SQLite experiment against the legacy JSON writer. It holds the session count constant across one and four folders, verifies complete history after each transaction, measures database pages written and pre-commit journal size separately, and reopens the database after process exits on either side of commit. No application code reads this database. The experiment and write-side retention tests use temporary data only. See the [measurements and tradeoffs](docs/usage-review.md).

Run formatting and lint checks:

```sh
npm run fmt:check
npm run lint
```

## Feedback

Bug reports, feature requests, and usage questions are welcome in [GitHub Issues](https://github.com/peipeitu/dial/issues).

## License

This project is licensed under the [MIT License](LICENSE).

## Packaging

Build all artifacts from the repository root after installing dependencies.

### macOS

No macOS package is published for now. macOS distribution needs a Developer ID certificate, signing, and notarization to avoid Gatekeeper warnings, and the updater flow also needs a separate signed macOS artifact.

For local self-use, you can build an ad-hoc signed app on your own Mac. This validates the local bundle structure but does not replace Developer ID signing or notarization:

```sh
npm run package:mac
```

Output:

- `src-tauri/target/release/bundle/macos/Dial.app`

The packaging command applies an ad-hoc signature and runs strict `codesign` verification before it succeeds.

Install from the local app bundle:

```sh
cp -R "src-tauri/target/release/bundle/macos/Dial.app" /Applications/
open "/Applications/Dial.app"
```

If macOS blocks a trusted local build, clear the quarantine attribute:

```sh
xattr -dr com.apple.quarantine "/Applications/Dial.app"
open "/Applications/Dial.app"
```

This local build command is not used for release publishing.

### Windows

```sh
npm run package:win
```

Output:

- `src-tauri/target/release/bundle/nsis/Dial_<version>_<arch>-setup.exe`
- `src-tauri/target/release/bundle/nsis/Dial_<version>_<arch>-setup.exe.sig`

Install:

1. Run the generated `.exe` installer.
2. Follow the installer prompts.
3. Launch `Dial` from the Start menu or desktop shortcut.

The `.sig` file is used by the in-app updater to verify Windows updates. It is generated when `TAURI_SIGNING_PRIVATE_KEY` is set.

Unsigned Windows builds may show a SmartScreen warning. Use an Authenticode code-signing certificate in CI or your local certificate store for public distribution.

### Linux

```sh
npm run package:linux
```

Outputs:

- `src-tauri/target/release/bundle/appimage/Dial_<version>_<arch>.AppImage`
- `src-tauri/target/release/bundle/appimage/Dial_<version>_<arch>.AppImage.sig`
- `src-tauri/target/release/bundle/deb/Dial_<version>_<arch>.deb`
- `src-tauri/target/release/bundle/deb/Dial_<version>_<arch>.deb.sig` (required for the updater)

If the local bundler omits the DEB signature, sign the final DEB with the same updater key. For a local key file, use `env -u TAURI_SIGNING_PRIVATE_KEY npx tauri signer sign --private-key-path "$HOME/.tauri/dial.key" <path-to-deb>`. The signed Linux workflow handles this fallback automatically.

Install AppImage:

```sh
chmod +x src-tauri/target/release/bundle/appimage/Dial_*_amd64.AppImage
./src-tauri/target/release/bundle/appimage/Dial_*_amd64.AppImage
```

Install Debian package:

```sh
sudo apt install ./src-tauri/target/release/bundle/deb/Dial_*_amd64.deb
```

Package filenames include the current package version and target architecture, so adjust the examples if your generated filename differs.

### Auto Updates

Automatic updates are enabled only for Windows and Linux release builds. macOS is intentionally not wired to the updater or release packaging yet.

Starting with 0.3.0, `latest.json` maps `linux-x86_64-deb` to the Debian package and its own `.deb.sig` signature. Both `linux-x86_64-appimage` and the legacy `linux-x86_64` key point to the same AppImage and signature. Windows uses `windows-x86_64` for the NSIS installer. The three updater signatures are independent of Windows Authenticode, Debian repository signing and optional AppImage GPG signing.

Keep the existing production signing key for upgrades. Installed clients trust the corresponding embedded public key. Generate a new key only when setting up a separate update channel for the first time.

```sh
npx tauri signer generate -w ~/.tauri/dial.key
```

Keep the private key secret. Build Windows or Linux releases with the public key embedded and the private key available for artifact signing:

```sh
export AI_USAGE_UPDATER_PUBLIC_KEY="content of the generated public key"
export TAURI_SIGNING_PRIVATE_KEY="$HOME/.tauri/dial.key"
npm run package:linux
```

On Windows PowerShell:

```powershell
$env:AI_USAGE_UPDATER_PUBLIC_KEY="content of the generated public key"
$env:TAURI_SIGNING_PRIVATE_KEY="C:\Users\you\.tauri\dial.key"
npm run package:win
```

The app checks `https://github.com/peipeitu/dial/releases/latest/download/latest.json`. Tagged GitHub Actions releases require updater signing and always generate and upload this manifest.

Tagged releases require these GitHub Actions repository secrets:

- `AI_USAGE_UPDATER_PUBLIC_KEY`: the complete contents of `dial.key.pub`.
- `TAURI_SIGNING_PRIVATE_KEY`: the complete contents of `dial.key`, not a local file path.
- `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: the private-key password when the key is encrypted; omit it for an unencrypted key.

Tagged builds fail before packaging when the public or private key is missing. For 0.3.0, CI verifies the Windows installer, AppImage and DEB against the configured public key before uploading them to a draft release. After publishing, CI checks both the tag-specific and client-facing `latest` manifests and verifies the public downloads and signatures. A failed public verification returns a newly published release to draft.

Linux AppImage GPG signing is optional and separate from the updater signature. To enable it for a local build, use the following command.

```sh
SIGN=1 SIGN_KEY="your-gpg-key-id" APPIMAGETOOL_FORCE_SIGN=1 npm run package:linux
```

#### Signed rehearsal without publishing

Run [Build](.github/workflows/build.yml) manually on the reviewed **branch** with `platform=all`, `package=true`, `repair_release=false` and `release_tag` empty. Never select a tag for a rehearsal. A tag or repair dispatch enables the release job. Check the commit SHA and confirm that **Package signed** ran on both platforms, **Package unsigned** was skipped and the release job was skipped. Download both artifact archives within one day.

Extract the three installers and their matching `.sig` files into an empty `release-artifacts` directory. With `AI_USAGE_UPDATER_PUBLIC_KEY` set to the public key trusted by the previous release, run these local checks. The `--tag` argument supplies an expected version and creates no Git tag.

```sh
npm run release:check -- --tag v0.3.0 --latest-tag v0.2.0
npm run updater:verify-signatures -- --artifacts release-artifacts --tag v0.3.0
npm run updater:latest -- --artifacts release-artifacts --output release-artifacts/latest.json --release-notes release-artifacts/notes.md --repo peipeitu/dial --tag v0.3.0
```

Compare `notes.md` with the version entry in [CHANGELOG.md](CHANGELOG.md). The update dialog uses the first paragraph. Inspect each platform URL and signature in `latest.json`. The generated URLs point to future release assets. Keep the public updater feed unchanged during testing. Use disposable profiles and synthetic data for upgrade trials. Check Windows, AppImage and DEB separately, including settings, retained history and the account query policy. Verifying a manifest alone does not exercise installation.

For the v0.2.0 installer trial, dispatch [Native desktop acceptance](.github/workflows/native-acceptance.yml) on the same branch with the successful Build run ID as `upgrade_run`. An empty input runs the ordinary desktop suite. The trial checks the source revision, pins the previous installers by SHA-256 and verifies all three candidate signatures with the public key from the old DEB. Fresh hosted VMs start the previous release, generate synthetic history, remove its source, install the selected update and verify data preservation and backup restoration. The Linux build and trial use Ubuntu 24.04 so bundled AppImage libraries remain compatible with that system. AppImage runs in extract-and-run mode. This tests the installer paths separately from the public in-app update prompt.

#### Repairing an existing release

A normal rerun verifies the public assets and leaves an existing published release intact. Repair mode can replace live assets. Use it only for a confirmed problem with an existing release. Run the workflow from `main` and replace `vX.Y.Z` with the exact source tag.

```sh
gh workflow run build.yml --ref main -f platform=all -f package=true -f repair_release=true -f release_tag=vX.Y.Z
```

A published target must be the current GitHub Latest release. A draft may resume an interrupted repair only if it is at least as recent as the current Latest release. Repair uses workflow tooling from `main` to build application source from `release_tag`. Publication jobs share a repository-wide queue and check GitHub Latest again immediately before publishing to prevent moving the updater channel backwards.
