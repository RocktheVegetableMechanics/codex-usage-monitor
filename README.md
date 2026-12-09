![Windows](https://img.shields.io/badge/platform-Windows-blue)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**English** | [简体中文](README.zh-CN.md)

# Codex Usage Fork

A lightweight Windows taskbar widget for remaining Codex, Claude Code, and Google Antigravity quotas and reset times.

- **Ready-to-run download:** [`fork-v0.1.5`](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/releases/tag/fork-v0.1.5) is the latest published version. Its Antigravity monitor uses Sidecar. The instructions below cover this release.
- **Build from source:** The [`maintenance/antigravity-cli` branch](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/tree/maintenance/antigravity-cli) uses the official Antigravity CLI (1.5.22 or later), adds optional automatic refresh, and updates the Codex green to `#467A63`. See that branch for build and setup instructions.

![Codex Usage with an orange segmented bar and a Chinese reset countdown](.github/taskbar-preview.png)

This fork is based on [upstream-ray/codex-usage-monitor](https://github.com/upstream-ray/codex-usage-monitor) v1.9.1 and uses its own version series, starting at `fork-v0.1.0`. It adds display and color options, improves proxy support, and fixes placement on monitors with different scaling settings.

## Features

- Shows remaining quota and reset times for the 5-hour and weekly windows your account reports.
- Segmented or continuous bars with a countdown or a reset time. Single rows are centered and can keep their original height or stretch.
- Default, orange, blue, and green for Codex. Antigravity has blue (default `#93A9D1`), blue violet, and rainbow.
- A taskbar display selector that remembers your chosen monitor and restores placement after taskbar changes, with support for different scaling settings across monitors.
- Simplified Chinese and the upstream language options.
- Optional Claude Code and Google Antigravity monitoring, low-quota alerts, and separate 5-hour display switches.
- Codex and Claude Code quota requests can use the Windows manual proxy when no proxy environment variable is set.

## Requirements

- Windows 10 or Windows 11.
- For Codex, sign in to the Codex CLI or app.
- To monitor Claude Code, sign in to its CLI. Credentials in WSL are also supported.
- For Gemini quota, use a signed-in Antigravity App that supports [Sidecars](https://antigravity.google/docs/sidecars/). The quota reader is included in the widget.

## Download and install

Download `codex-usage.exe` from this fork's [latest release](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/releases/latest) and run it from a folder you can write to.

If you use this fork's former `v1.10.0` release, download and replace the executable once to switch to the new version series. Existing settings are preserved. The old release remains available as a historical record.

For a per-user installation with a Start menu shortcut, download `install.ps1` from the same release and run:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

The installer checks the download and installs to `%LOCALAPPDATA%\Programs\CodexUsage` without administrator access. This fork is distributed through GitHub Releases; the WinGet package `Ray.CodexUsage` belongs to the upstream project.

## Use

Right-click the widget or its tray icon to open the menu.

| Option | What it changes |
| --- | --- |
| Display mode | Bar style, countdown or reset time, and single-row bar height |
| Color | Separate palettes for Codex and Antigravity |
| Taskbar display | The monitor whose taskbar hosts the widget |
| Settings → Language | The interface language, including Simplified Chinese |
| Usage display | Choose which services show 5-hour quota, and turn the weekly row on or off |
| Monitored services | Enable Codex, Claude Code, or Antigravity |

For first-time setup, choose **Monitored services → Set up Antigravity quota**, then restart Antigravity and turn on **Antigravity** in the widget. Keep Antigravity running while monitoring quota.

Drag the widget to adjust its position or move it to another taskbar. To select a secondary display, Windows must be set to show a taskbar on that display.

Left-click the tray icon to show or hide the widget. Refresh frequency, quota alerts, startup, and updates are also available from the right-click menu.

Settings are saved automatically in `%APPDATA%\CodexUsage\settings.json`. The fork shares this file with the upstream app; run one copy at a time.

When Codex weekly quota reaches 0%, **Usage display** offers **Use one Codex banked reset**. This requires the Codex CLI and an available reset on its signed-in account. The widget asks before using one.

## Troubleshooting

- **Antigravity: Not connected or Stale:** check that Antigravity is running and **Codex Usage Quota** is enabled. If you moved the executable, run setup again and restart Antigravity.

- **Missing credentials (`!`):** sign in to the relevant CLI or app, then refresh the widget.
- **Codex or Claude Code shows a network error (`NET` / `网络`):** check your connection and proxy. These requests use proxy environment variables first, then the enabled Windows manual proxy.
- **Missing secondary taskbar:** enable taskbars on all displays in Windows taskbar settings, then select **Taskbar display** again.
- **Update download fails:** download the executable from this fork's [Releases](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/releases) page and replace the old copy after exiting it.

For more help, see [Troubleshooting](docs/troubleshooting.md). To report a problem, open an [issue in this fork](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/issues) with your Windows version, display scaling settings, and steps to reproduce it. Do not include credentials or tokens.

## Build and contribute

Build on Windows with Rust and the MSVC C++ build tools:

```powershell
cargo test --locked
cargo build --release --locked
```

The executable is created at `target\release\codex-usage.exe`. Issues and pull requests for this fork are welcome; keep changes focused and describe how you checked them.

## Uninstall

Exit the app and delete the executable if you use the portable version. If you used the installer, uninstall **Codex Usage Fork** from **Windows Settings > Apps > Installed apps**. Settings are kept for a future reinstall. See [Installation](docs/installation.md) for details.

## License and credits

Released under the [MIT License](LICENSE), with the original license and copyright notices preserved.

Based on [upstream-ray/codex-usage-monitor](https://github.com/upstream-ray/codex-usage-monitor), which derives from [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor). Thanks to Craig Constable, upstream-ray, and the contributors to both projects.
