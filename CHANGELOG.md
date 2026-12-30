# Changelog

> English is the default changelog. See the [Chinese changelog](CHANGELOG-zh.md).

## v1.4.3

- Fixed CrossFire, QQ, VLC and other apps being marked as "Location unknown"; their install path, size, and migrate/uninstall actions now work normally.
- Some apps such as CrossFire no longer show a placeholder icon; Viap now finds the correct icon in the install folder.
- Steam's size no longer includes the game library, so the total at the bottom is no longer double-counted; batch migration selection and stopping mid-run are also more reliable.
- Before overwriting an existing destination folder, Viap now lists what it contains; with the Recycle Bin turned off, non-empty folders are no longer overwritten directly.

## v1.4.2

- Fixed desktop, downloads, documents, and other user folders showing English names after migration; previously migrated folders recover on the next launch.
- Broken records in Migration History now use an Actions menu to migrate again or delete the record.
- Force removal is more complete: locked files and their folders are deleted after the next restart; leftover scan covers updater folders, Store app data, shortcuts, startup entries, services, drivers, and scheduled tasks, all selectable for cleanup.
- Leftover cleanup follows the Recycle Bin setting without freezing on large folders; the report and scan dialogs follow the liquid glass look with a loading animation, and the update prompt now shows only the new version with a changelog link.

## v1.4.1

- NanoStat joins the More tools dialog: hardware monitoring with one-click memory release.
- Migrated items in the migration list now show their actual data size.
- The appearance rows in Settings now share a consistent look.

## v1.4.0

- English or 简体中文 can be chosen in the installer; portable builds follow the Windows display language until you pick one.
- The interface language can be switched anytime in Settings → Appearance, and Viap offers to restart right away so the change applies immediately.
- Steam games now show their own folders and sizes instead of the whole Steam library, and migrating one game no longer drags the entire library along.
- Other fixes: external links on the Settings page and in its dialogs now open correctly, long filter entries no longer wrap in dropdown menus, and the selected tab is easier to tell apart in glass mode.

## v1.3.4

- Fixed overwrite confirmation deleting the original folder when the two paths differ only in letter case.
- Migration backups are no longer cleaned up as leftovers, and more data is recoverable after an interruption.
- Folders holding only empty files no longer lose them, and links to network shares survive migration.
- Migration links are no longer cleaned up while the target drive is disconnected, and OneDrive on-demand files ask to be downloaded first.
- A portable single-exe app no longer claims its whole collection folder as size and migration scope; it stays listed with an unknown location.
- Error messages for locks, permissions and disk space are now accurate; unrelated running apps no longer false-positive as locks and removable drives no longer report a false space shortage.
- Restoring a large app no longer freezes the interface, and the migration dialog no longer stretches to full screen on long error text.
- The Settings summary card blends into the Liquid Glass appearance, and the add-folder notice now names the covered entry's group.

## v1.3.3

- Fixed apps that would not start after being moved to another drive: apps such as VS Code, Cursor and Discord could not read their own files once moved. Migration now handles this, and apps moved by earlier versions are repaired automatically on the next launch.
- Added the Trae / Trae CN data directories to Data Migration.

## v1.3.2

- The update prompt is now a dialog: read the release notes and decide in the same window, instead of a bar taking up the top of the app.
- Batch migration is more transparent: the confirmation shows the total size and the target drive's free space, and a per-item list explains any failures or skips afterwards. Also fixed batch migration hanging when the "program in use" prompt was closed.
- Selection is consistent across both lists: circles instead of boxes, clicking anywhere on a row selects it, and folders that no longer exist can no longer be selected.
- Fixed the title bar showing through the launch screen under the Liquid Glass appearance; also removed "Verify file integrity" from Settings → Security for now, as its results are not reliable enough yet.

## v1.3.1

- Polished the Liquid Glass appearance: the launch screen has its full background back, and dialogs, dropdowns and context menus now read as real translucent glass instead of stacked white patches. The Data Migration category rows no longer carry a background either.
- Fixed "Verify file integrity" (Settings → Security) reporting an incomplete signature on every official build.

## v1.3.0

- Added a "Liquid Glass" appearance toggle (Settings → Appearance), off by default. Turning it on gives the window a translucent glass look with a soft glow; turning it off restores the previous appearance immediately, and it works with both light and dark themes.
- App data covers more ground: Telegram was added to the chat apps and newer WeChat is now found as well — it keeps its storage location in its own config file rather than the registry, so a folder that had been moved was never detected before. The "AI tools" group now includes WorkBuddy, DeepSeek Harness, Kimi, ZCode, Chatbox, LM Studio, Codeium and more, including the `.<tool>` folders kept in your user directory. Only folders that really exist are listed, and apps you don't have no longer appear as unavailable rows.
- A folder no longer shows up twice: built-in rules take priority, and adding a custom folder that a built-in already covers now tells you so instead of adding a duplicate.
- Easier to reach our websites: the Viap row in Settings now opens the official site, and both LightC and BinlockX in "More Tools" have a website button.

## v1.2.2

- The portable build no longer reports a phantom update: it used to say "new version available" on every launch even when you were already on the latest package. The banner now appears only when a genuinely newer version exists, and tells you which version it is.
- Fixed the size reported for some small tools: a single executable sitting in a shared folder such as an installer collection used to be treated as one app, so the whole folder (tens of GB) counted as its size and a migration would have dragged unrelated files along. Such executables are no longer listed as separate apps.

## v1.2.1

- Fixed migrations failing with "error code 3" for deeply nested folders such as Yarn and npm caches, and migrated portable apps no longer go missing from the app list.
- Safer migrations: drive roots, the user profile root, Program Files roots and other system locations, as well as folders that are already a link, are refused; nested links are recreated on the target drive, an interrupted migration is rolled back on the next launch, and overwriting a leftover target moves it to the recycle bin so a misjudged overwrite can be undone.
- Faster migrations and roomier pages: scanning and lock checking share a single pass, the lock check shows progress and can be turned off, same-drive moves skip the pointless pre-checks.
- Stronger uninstall: Viap waits until the uninstaller has really finished before scanning for leftovers, related processes are listed and can be closed with one click, files that stay locked are queued for the next reboot and verified on the next launch, registry entries that need higher rights are retried with elevation and entries that are already gone are no longer reported as failures, app folders whose name contains words like windows or tauri are no longer mistaken for system folders and refused, and the report shows the real size before and after with the freed space; leftover scanning covers Start Menu, LocalLow and Program Files, matching services, drivers and scheduled tasks are listed, and MS Store apps are removed through the system component interface.

## v1.2.0

- Lost migration records can be rebuilt: pick the original folder on the Migration Records page, confirm, and the records are regenerated. Recovering the same folder twice is detected and skipped, and rebuilt records fill in their size automatically.
- Original and target paths in the migration records can be clicked to open their folder.
- You control the migration-data backup: turn automatic backup off or back up on demand, and import the backup with one click if the data folder is deleted; Settings also shows where the backup and config files live.
- Other improvements: changing the data folder moves only the application's own data and cleans up the leftovers, portable builds no longer leave a cache on the system drive, the layout follows the window width instead of a fixed content width, the window size is remembered, and the font size can go up to 20px.

## v1.1.11

### Highlights

- Switched the migration engine to the native CopyFileExW API: preserves file timestamps and NTFS alternate data streams, and significantly speeds up small-file-heavy migrations.
- Tuned migration concurrency: large files copy sequentially for peak SSD throughput, small files copy on a bounded 8-thread pool.
- Fixed migration backups not being removed: application directories now also get file-lock detection before migration (e.g. OneDrive shell-extension DLLs loaded by Explorer), backup deletion cleans up as much as possible, leftover backups are scheduled for auto-removal on reboot, and leftover backups are filtered from the app scanner so they are no longer misidentified as new apps.
- Refactored the migration engine into a more modular structure.
- Fixed broken links after in-app updates (e.g. opencode, Antigravity): the history page now offers one-click "re-migrate" on broken records (reuses the migration engine to move the updated version from the original path back to the target and rebuild the link; confirms before overwriting a non-empty target). Also fixed the link-status misclassification where an empty target with a fresh real directory at the original path was reported as "data lost", and added updater-component detection (Squirrel / electron-updater) that warns after migration that updates will require re-migration.

## v1.1.10

### Highlights

- Added categorized, collapsible application data management with lazy size scanning.
- Added focused application data templates for Cursor, Devin, VS Code, Ollama, and ComfyUI.
- Refined application data categories and removed non-core templates from the default list.
- Moved template management and folder size scanning into dedicated Rust modules.
- Locked migration actions during uninstall and optimized leftover scanning responsiveness.
- Simplified the application data list styling to match the standard row layout.


## v1.1.9 - 2026-10-14

- Fixed release signing for NSIS installers after Tauri bundle processing.

## v1.1.8 - 2026-07-24

- Added on-demand application data scanning to reduce HDD startup stalls.
- Improved migration safety, rollback behavior, and broken junction handling.
- Improved file integrity verification for signed release artifacts.

## v1.1.7 - 2026-07-16

- Added portable-mode settings and data compatibility.
- Preserved existing installation data when switching to portable mode or changing the data directory.

## v1.1.6 - 2026-07-16

- Added release artifact integrity verification.
- Improved forced uninstall safety and cleanup result reporting.

## v1.1.5 - 2026-07-14

- Added the offline WebView2 Windows installer.
- Added the portable ZIP release and portable data directory support.

## v1.1.4 - 2026-06-17

- Improved migration error messages, notifications, and developer directory detection.
- Added an update log entry in Settings.

## v1.1.3 - 2026-06-16

- Added configurable application font size with consistent list row scaling.

## v1.1.2 - 2026-06-16

- Improved startup rendering and application list snapshot performance.
- Improved migration, restore, and progress reporting reliability.

## v1.1.1 - 2026-06-08

- Added junction-based same-disk migration without administrator privileges.
- Improved cross-disk copy safety and rollback handling.

## v1.1.0 - 2026-06-08

- Added parallel file copying and fast same-disk moves.
- Improved forced deletion safeguards and migration error handling.

## v1.0.9 - 2026-06-07

- Fixed incorrect oversized results when portable applications were detected inside shared parent directories.
