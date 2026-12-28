# TileStart

[简体中文](README.md) · **English**

TileStart brings the Windows 10 tile grid to Windows 11. Pin apps, files, folders and websites, then arrange them into groups you can open with the Windows key.

Built with Rust and GPUI, TileStart runs as a single native executable. No additional runtime is required.

## Installation

TileStart supports **Windows 10 version 1809 or later and Windows 11, x64**.

Download a package from [GitHub Releases](https://github.com/GitNewIt/TileStart/releases).

| Package | How to use it |
| --- | --- |
| `TileStart-x.y.z-win-x64-setup.exe` | Run the installer. The default installation is for your account and needs no administrator rights. You can also choose to start TileStart at sign-in and create a desktop shortcut. |
| `TileStart-x.y.z-win-x64-portable.zip` | Extract the archive and run `TileStart.exe`. |

Press **Win** or click **Start** to open TileStart. Hold **Shift** while pressing Win or clicking Start to open the original Windows Start menu.

### Display language

Open **Settings → General → Display language** and choose **System**, **简体中文**, **繁體中文** or **English**. The change takes effect immediately. If the interface opens in Chinese, run `TileStart.exe --settings` and select **English** in the first row.

By default, TileStart follows the Windows display language and falls back to English for unsupported languages. Existing group names and custom tile titles stay as you entered them.

## Screenshots

![TileStart in light mode](docs/screenshots/start-light.png)

| Dark mode with glass tiles | Full-size icons with titles on hover |
| --- | --- |
| ![Translucent tiles in dark mode](docs/screenshots/start-dark.png) | ![Icons filling their tiles](docs/screenshots/start-fill.png) |

| Settings | About and updates |
| --- | --- |
| ![TileStart settings](docs/screenshots/settings.png) | ![About and update controls](docs/screenshots/about.png) |

## Features

### Open Start and find apps

- Press **Win** or **Ctrl+Alt+Z** to toggle TileStart. You can also click the tray icon to open it. Windows shortcuts such as **Win+E** and **Win+D** keep working.
- Start typing to search. Press **Enter** to launch the first result. For Chinese names, you can search by pinyin initials, for example `wx` for 微信 (WeChat).
- **All apps** groups apps by letter, includes expandable Start menu folders and lists Microsoft Store apps. Click a letter heading to jump to another letter.
- Right-click an app to pin or unpin it, run it as administrator or open its file location. **Delete shortcut** moves the Start menu shortcut to the Recycle Bin and leaves the app installed. This option is unavailable for Store apps. Right-click a folder to pin or unpin it, pin all its apps as a new group or open its file location.
- The sidebar provides shortcuts to your user folder, Documents, Pictures, Windows Settings and power options including lock, sleep, sign out, restart and shut down.

### Organize tiles

- Drag an app from **All apps** or a file, folder or shortcut from File Explorer onto the tile grid.
- Drag tiles to rearrange them or move them between groups. Drop a tile on empty space to create a group. Click a group name to edit it, or hover over the group heading to reveal the delete button.
- Choose **Small**, **Medium**, **Wide** or **Large**. Each group uses a six-column grid by default. Medium, wide and large tiles align to a two-by-two grid.
- Right-click a tile to change its size, color, title or icon, edit its launch target and arguments, run it as administrator, open its file location or unpin it.
- Right-click an empty area of the grid to add a URL, path or live tile. Live tiles include a clock, calendar, CPU and memory monitor, and a slideshow from a folder you choose. The same menu lets you create groups, switch the icon layout or theme, and refresh the app list.

### Settings and multiple monitors

Right-click the tray icon and choose **Settings…**, open **TileStart settings…** from the tile grid menu or run `TileStart.exe --settings`. Changes apply immediately.

| Tab | Options |
| --- | --- |
| General | Choose the display language, start at sign-in, show the tray icon, add **Pin to TileStart** to File Explorer and choose whether to show newly pinned tiles. Configure the Windows key, Start button and global shortcut independently. TileStart warns you if the shortcut is unavailable. |
| Position | Align Start with the taskbar or Start button, or place it on the left, in the center or on the right. Adjust the gap from the taskbar and the app list width, and choose the monitor for keyboard shortcuts. |
| Appearance | Choose rounded or square corners, system, light or dark colors, acrylic blur, background color, image and opacity. Customize the sidebar, tile size, default color, titles and icon layout. Use **Preview** to see changes. |
| About | View the version, open the source repository and manage updates. |

Clicking a Start button opens TileStart on that monitor at its own DPI scale. Keyboard shortcuts can target the primary monitor or the one under the pointer. TileStart supports taskbars on all four edges. Drag an edge or corner to resize Start. When you release it, TileStart remembers the size and snaps back to the taskbar.

Tiles can be transparent with a background on hover, translucent like glass or solid like Windows 10 tiles. Set the small tile width to an even value from 30 to 60 pixels. Larger tiles and icons scale with it. You can place titles below icons, show them on hover or hide them.

## Updates

For an installed copy, open **Settings → About → Check for updates**. If a release is available, choose **Update now**. TileStart downloads the installer, verifies its SHA-256 checksum, installs the update and restarts with your tiles and settings intact.

Automatic checks are off by default. When enabled, TileStart checks GitHub Releases daily and displays a tray notification. You decide when to install. Portable users can check for updates and open the release page to download the new version.

## Build from source

Install the [Rust toolchain](https://rustup.rs/) with Rust 2024 edition support, the MSVC target, Visual Studio C++ build tools and the Windows SDK.

```powershell
cargo build --release
.\target\release\TileStart.exe
```

To build the installer, install [Inno Setup 6](https://jrsoftware.org/isinfo.php) with `winget install JRSoftware.InnoSetup`. The packaging script recreates `publish\` and `dist\` and places release packages in `dist\`.

```powershell
.\build.ps1                  # Portable ZIP and installer
.\build.ps1 -Version 2.0.0   # Override the package version
.\build.ps1 -SkipInstaller   # Portable ZIP only
```

For in-app updates, tag the GitHub release `vx.y.z` and upload the generated `TileStart-x.y.z-win-x64-setup.exe` and `latest.json` without renaming them. The updater reads `latest.json` first and falls back to the rate-limited GitHub API if it is missing. The updater skips drafts and prereleases.

## Project layout

```text
src/               Rust and GPUI source
locales/           Simplified Chinese, Traditional Chinese and English JSON files
assets/            App icon and other static assets
installer/         Inno Setup script and translations
docs/screenshots/  README screenshots
build.rs           Compiles translations, the Windows icon and version resources
build.ps1          Builds release packages
```

All three language files are compiled into the executable. When adding a message, use the same key and matching format arguments in each JSON file.

## Configuration

Both editions store data under `%APPDATA%\TileStart\`.

| Path | Contents |
| --- | --- |
| `config.json` | Settings, groups and tiles |
| `error.log` | Diagnostic messages |
| `Shortcuts\` | Copies of pinned shortcuts so tiles can still open their targets if the original shortcuts are removed |

## Known limitation

When an elevated window has focus, Windows may block the Windows key, Start button or outside clicks from reaching TileStart. **Settings → General → Run as administrator** is off by default. Changing privileges restarts TileStart and reopens Settings. Canceling the prompt keeps the previous setting.

If you also enable **Start at sign-in**, Windows may ask for approval once during setup or migration. Once the scheduled task is registered, Windows starts TileStart with administrator privileges at sign-in without another prompt. A manual launch may still prompt for approval. Declining runs that session with standard privileges. Apps launched from tiles may inherit administrator privileges.

## License

[MIT](LICENSE)
