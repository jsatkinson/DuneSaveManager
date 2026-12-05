## [1.1.0] - 2026-12-05

### Added
- **Multiple environments** (`FLS_retail`, `FLS_beta`, ...). When a save from another environment is found (a `game.db` in a sibling `FLS_*` folder) or the vault holds snapshots taken from one, a dropdown appears next to LIVE SAVE with the environments (`Retail`, `Beta`, ...; Retail is always there). It switches the live save, the Save snapshot form and the snapshot grid, which shows only the selected environment's snapshots. The choice is remembered between runs; the first time, the environment you played most recently is selected. The environment name is brighter in the save path. Without other environments nothing changes in the UI.
- **Load into another environment.** Alt+click on **Load** loads a snapshot into a different environment than the one it was taken from (the tooltip says so). With two environments the other one is chosen automatically; with more, a picker asks. A confirmation warns that the content may not match, your save in the target environment is backed up there first, and the app switches to that environment, highlighting the dropdown and the path in blue for a moment. The snapshot stays in the environment it came from. If the target has no save folder yet it is created as `FLS_<env>\<same Steam ID as Retail>`.
- Blue glow (about 1.5 s) as feedback: around the character name and level after any load, around the snapshot cards whenever the environment changes (dropdown or alt+click load), and, after an alt+click load, on the dropdown and the environment name in the path.
- Command line: `--env <name>` (which environment a command works in), `load <name> --into <env>`, `config env <name|auto>`. `list` shows the selected environment's snapshots when there is more than one; `info`, `config show` and `detect` show environment information.
- Snapshots record the environment they were taken from (`source_env` in `meta.json`). Snapshots made before this version count as Retail.

### Changed
- The window title now shows the version, e.g. "Dune Solo Save Manager v1.1.0".

### Fixed
NULL issue on Custom Settings that equal 0

## [1.0.3] - 2026-11-30

### Added

- **Rename a snapshot.** Each card has a pen button next to Delete that opens a rename dialog. The command line tool has the same as `DuneSaveManagerCLI rename <name> <new-name>`.
- **Screenshots setting** (Settings > Enable screenshots, on by default; CLI: `config screenshots on|off`). When off, snapshots are saved without a screenshot and everything screenshot-related is hidden: the screenshot options in the save form, the thumbnails and the Screenshot button on the cards, the extra screenshot folders, and the screenshots in the HTML gallery. Existing screenshots are kept on disk and show up again when the setting is turned back on.

### Changed
- **Delete autosaves** only deletes the automatic backups of the selected environment (all of them when there is only one).
- The **Yes** button in the "Permanently delete" confirmations (a snapshot, or all automatic backups) is now red.

## [1.0.2] - 2026-11-19

### Added
- **Theme setting** in Settings: Auto (follow Windows), Dark or Light. The choice is saved between runs and applies immediately, without pressing Apply.
- **Light theme colors.** The accent, status, error and button colors now have light-mode versions with higher contrast. Dark mode looks the same as before.
- **App icon:** a sand-gold "S" drawn in the style of the Dune film title lettering. It is used for the window, taskbar and Alt+Tab, and is embedded in the `.exe` for Explorer.
- **Automatic settings migration.** On first launch, settings from older versions (`config.json`, `window.json`) are imported into `settings.toml` without any prompt. Migration works from v1.0.0.

### Changed
- All settings (save location, Steam profile, vault, screenshot folders, SQL overrides, game log path, theme, window size and position) now live in a single `settings.toml` in the config folder (`%APPDATA%\DuneSaveManager`), shared by the GUI and the CLI. Each part is written separately, so the GUI, the window tracker and the CLI no longer overwrite each other's values.
- The app now follows the Windows light/dark setting live, including the title bar, instead of relying on defaults.
- The theme is applied before the first frame, so there is no dark flash on startup when Light is selected.
- The success message in the status bar now uses the same green as the "Game closed" indicator.
- `config reset` in the CLI now resets only the settings and keeps the theme and window size.
- The build now includes a `build.rs` step that embeds the icon (new Windows-only build dependency: `winresource`). The `toml` crate is a new dependency.

### Notes
- Migrated files are renamed to `*.json.migrated` and kept as a backup. A legacy file that cannot be parsed is left untouched.
- Downgrading is not supported: older versions do not read `settings.toml`. To go back, rename the `*.json.migrated` files to `.json`.
- If embedding the exe icon fails, the build prints a warning and continues. Only the file icon in Explorer is missing.
- If you force a theme that differs from Windows and then change the Windows theme, the title bar may briefly flicker before it is corrected.


# Footnotes
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
