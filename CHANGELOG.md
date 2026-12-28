# Changelog

## 0.3.0 - Unreleased

Before upgrading, quit all Dial instances and back up the entire ai-usage folder. Avoid running different versions together or downgrading in place. By default, the Codex dashboard queries account usage through the local Codex CLI. Pause queries in Settings → Data & cache → Codex history.

- See Codex token activity for 1, 7 and 30 calendar days through the latest service date. Charts show gaps in coverage. If a query fails, Dial can show a saved snapshot for the same folder, account and user. Local estimates never fill missing account totals.
- See quota progress and live reset countdowns in the Windows tray popup and macOS menu. Tray refreshes use local data. Expired windows and stale selections clear when the underlying data becomes unavailable.
- Keep local Codex usage history after deleting session logs. Review unassigned history separately. When Dial detects multiple logins in one folder, it hides local details and tray quotas to protect privacy.
- Inspect saved history, export the current account snapshot and preview cleanup before confirming. Compare 30, 90 and 365 UTC days without scheduling deletion. A later query can restore deleted activity. Pause queries or query without saving for each folder.
- Keep the existing history format by default. Optional migration preserves the original and allows rollback while both copies remain unchanged. Recovery checks file integrity and stops account queries if a known history file is missing.
- Reduce double counting across overlapping logs. Exclude undated Claude usage from time windows and preserve known Codex session dates when timestamps are missing. Reuse unchanged scan cache entries and discard stale refreshes after a login or settings change.
- Linux DEB installations now receive a signed DEB update. AppImage installations continue to receive the signed AppImage.

## 0.2.0 - 2026-08-08

- Restore the Windows and Linux automatic-update dialog by serializing updater timestamps as RFC 3339, tolerating legacy Tauri date strings, and publishing manifests that remain compatible with already-installed clients.
- Preserve Codex quota identifiers and keep the main `codex` quota separate from named limits such as GPT-5.3-Codex-Spark, so a newer independent 100% allowance cannot replace the actual main quota.
- Rebuild the Codex scan cache with the corrected quota-bucket schema and cover both current quota selection and quota history with regression tests.

## 0.1.9 - 2026-08-06

- Rename the product and repository from AI Usage to Dial while retaining the existing application identifier and local data locations for seamless upgrades.
- Redesign the dashboard and settings experience with Vue 3 and Vite, compact navigation, segmented quota meters, responsive usage charts, and theme-aware branding assets.
- Keep official quota windows separate from local activity data, hide unavailable five-hour limits, and show an explicit history-pending state instead of inferring quota bars from recent sessions.
- Preserve scan cache diagnostics and cache rebuilding in the redesigned settings interface, and declare the Node.js versions required by the Vite toolchain.

## 0.1.8 - 2026-07-25

- Add a dedicated today token metric with period-share progress while keeping the latest token context in the featured summary.
- Show an explicit unavailable state when a provider has no reliable cost model instead of substituting token totals into cost cards.
- Add scan cache diagnostics and a per-provider cache rebuild action to Settings, including elapsed time, cache hits, reparses, deletions, and failures.
- Fix macOS provider defaults being mistaken for Windows paths because `darwin` contains the substring `win`.
- Add renderer contract tests for metric mappings and cache diagnostics, and ad-hoc sign plus strictly verify local macOS app bundles after packaging.

## 0.1.7 - 2026-07-18

- Add versioned per-file persistent scan caches for Codex, Claude Code, GitHub Copilot, Cursor, and ChatGPT so unchanged local data no longer needs to be parsed on every refresh.
- Invalidate changed, replaced, truncated, deleted, and SQLite sidecar-backed files safely, preserve the last complete cache after transient failures, and serialize concurrent refresh transactions.
- Add backend commands for forced cache rebuilds and scan diagnostics covering elapsed time, file counts, cache hits, reparses, deletions, failures, and cache writes.
- Harden signed updater releases with fail-closed artifact checks, cryptographic signature verification, draft-first publication, public download verification, and recoverable repair runs.

## 0.1.6 - 2026-07-16

- Add tray usage status with background refresh, provider-aware quota display, and synchronized language and settings behavior.
- Add a Windows tray popup with remaining usage, refresh and stale-data states, theme and accent support, and an action to open the main window.
- Improve Windows taskbar and tray icon rendering across common DPI scales, and keep the Windows release free of an extra console window.
- Serialize usage scans and reject stale refresh results so concurrent updates cannot overwrite newer data or compete for history writes.

## 0.1.5 - 2026-07-09

- Preserve Codex daily usage history in a Dial snapshot so deleted local Codex sessions no longer shrink previously observed trend totals.
- Add quota pace indicators with theoretical usage markers, headroom or overrun status, and projected exhaustion timing for usage windows.
- Update dependency versions for the Tauri app and fix Codex token count conversion with newer rusqlite releases.
- Add an in-app updater experience and reduce temporary release artifact retention to one day.

## 0.1.4 - 2026-07-04

- Improve usage accuracy for Claude Code, GitHub Copilot, Cursor, and ChatGPT with provider-specific local account metadata, local estimate labels, usage windows, and bounded scan limits.
- Add configurable auto refresh, provider visibility controls, richer usage summaries, safer chart tooltip rendering, and improved provider keyboard navigation.
- Harden settings persistence with invalid-settings quarantine, temporary-file writes, file syncing, and safer replacement behavior.
- Prepare release automation with scoped GitHub Actions permissions, CI checks, Dependabot updates, generated updater manifests, and release artifact upload support.
- Document estimate limitations, release signing flow, formatting and lint commands, and updater manifest dry runs.
