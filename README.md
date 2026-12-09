![Windows](https://img.shields.io/badge/platform-Windows-blue)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**English** | [简体中文](README.zh-CN.md)

# Codex Usage Fork

A lightweight Windows taskbar widget that shows your remaining Codex quota and when it resets. It stays directly in the taskbar, so you can check your balance at a glance.

![Codex Usage with an orange segmented bar and a Chinese reset countdown](.github/taskbar-preview.png)

This fork is based on [upstream-ray/codex-usage-monitor](https://github.com/upstream-ray/codex-usage-monitor) v1.9.1 and uses its own version series, starting at `fork-v0.1.0`. It adds display and color options, improves proxy support, and fixes placement on monitors with different scaling settings.

## Features

- Remaining quota for the 5-hour and weekly windows. Both the bar and percentage decrease from 100% to 0% as you use the service.
- Four display modes: segmented or continuous bars, each with a countdown or reset time.
- Default, orange, blue, and green (`#467A63`) colors for Codex.
- A taskbar display selector that remembers your chosen monitor and restores placement after taskbar changes, with support for different scaling settings across monitors.
- Simplified Chinese and the upstream language options.
- Optional Claude Code and Google Antigravity monitoring, low-quota alerts, and separate 5-hour display switches.
- Windows system proxy support for usage requests when no proxy environment variable is set.

## Requirements

- Windows 10 or Windows 11.
- Codex CLI or the Codex app installed and signed in.
- To monitor Claude Code, sign in to its CLI. Credentials in WSL are also supported.
- To monitor Gemini quota, install the [official Antigravity CLI](https://antigravity.google/docs/install/?tab=cli) version 1.5.22 or later and sign in by running `agy`.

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
| Language | The interface language, including Simplified Chinese |
| Usage display | Choose which services show 5-hour quota, and turn the weekly row on or off |
| Monitored services | Enable Codex, Claude Code, or Antigravity |

Enable **Antigravity** under **Monitored services**, then choose **Antigravity refresh → Refresh now** in the same menu. The widget reads quota from `agy usage --json`. Refresh is manual by default. Enable **Automatic refresh** in the same submenu to use the widget's refresh interval.

Drag the widget to adjust its position or move it to another taskbar. To select a secondary display, Windows must be set to show a taskbar on that display.

Left-click the tray icon to show or hide the widget. Refresh frequency, quota alerts, startup, and updates are also available from the right-click menu.

Settings are saved automatically in `%APPDATA%\CodexUsage\settings.json`. The fork shares this file with the upstream app; run one copy at a time.

When Codex weekly quota reaches 0%, **Usage display** offers **Use one Codex banked reset**. This requires the Codex CLI and an available reset on its signed-in account. The widget asks before using one.

## Troubleshooting

- **Antigravity quota unavailable:** run `agy --version` to check the installation, sign in with `agy`, then refresh. If a query fails, the widget can show the last successful reading for the current quota period with `~`. Hover over the tray icon to see when it was updated.

- **Missing credentials (`!`):** sign in to the relevant CLI or app, then refresh the widget.
- **Network error (`NET` / `网络`):** check your connection and proxy. Usage requests use proxy environment variables first, then the enabled Windows manual proxy. PAC scripts are not supported.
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
