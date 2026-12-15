![Windows](https://img.shields.io/badge/platform-Windows-blue)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](LICENSE)

**English** | [简体中文](README.zh-CN.md)

# Codex Usage Fork

A lightweight Windows taskbar widget for remaining Codex, Claude Code, and Google Antigravity quotas and reset times.

[Download the latest release](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/releases/latest)

![Codex Usage with an orange segmented bar and a Chinese reset countdown](.github/taskbar-preview.png)

This fork is based on [upstream-ray/codex-usage-monitor](https://github.com/upstream-ray/codex-usage-monitor) v1.9.1 and uses its own version series, starting at `fork-v0.1.0`. It adds display and color options, improves proxy support, and fixes placement on monitors with different scaling settings.

## Features

- Shows remaining quota and reset times for the 5-hour and weekly windows your account reports.
- Segmented or continuous bars with a countdown or a reset time. When a service has one visible row, the bar and its label are centered together. You can keep the original bar height or stretch it.
- Default, orange, blue, and green (`#467A63`) for Codex. Antigravity has blue (default `#93A9D1`), blue violet, and rainbow. Rainbow works with both bar styles.
- A taskbar display selector that remembers your chosen monitor and restores placement after taskbar changes, with support for different scaling settings across monitors.
- Simplified Chinese and the upstream language options.
- Codex is enabled by default. You can also enable Claude Code and Google Antigravity, set low-quota alerts, and choose which services show the 5-hour row.
- Codex and Claude Code quota requests can use the Windows manual proxy when no proxy environment variable is set.

## Requirements

- Windows 10 or Windows 11.
- For Codex, sign in to the Codex CLI or app.
- For Claude Code, sign in to its CLI on Windows or in WSL. A Claude Desktop login alone is insufficient.
- For Antigravity, install the [official Antigravity CLI](https://antigravity.google/docs/getting-started/?tab=cli) version 1.5.22 or later and sign in with `agy`. [Quota lookup](https://antigravity.google/docs/cli/commands/usage/) requires a signed-in account.

## Download and install

Download `codex-usage.exe` from the [latest release](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/releases/latest) and run it from a folder you can write to. To upgrade a portable copy, exit the widget and replace its executable. Your settings carry over.

For a per-user installation with a Start menu shortcut, download `install.ps1` from the same release and run it in PowerShell.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\install.ps1
```

The installer verifies the download and installs to `%LOCALAPPDATA%\Programs\CodexUsage` without administrator access.

## Build from source

Build on Windows with Rust and the MSVC C++ build tools.

```powershell
cargo test --locked
cargo build --release --locked
```

Run `target\release\codex-usage.exe`.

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

Enable **Antigravity** under **Monitored services**, then choose **Antigravity refresh → Refresh now**. The widget reads Gemini quota from `agy usage --json`. Refresh is manual by default.

You can turn on either or both options under **Antigravity refresh**.

- **Automatic refresh** checks quota at the widget's refresh interval.
- **Refresh on quota reset** (source build) checks quota when you enable it, at startup, and when the 5-hour or weekly quota resets.

Drag the widget to adjust its position or move it to another taskbar. To select a secondary display, Windows must be set to show a taskbar on that display.

Left-click the tray icon to show or hide the widget. Refresh frequency, quota alerts, startup, and updates are also available from the right-click menu.

Settings are saved automatically in `%APPDATA%\CodexUsage\settings.json`. The fork shares this file with the upstream app; run one copy at a time.

When Codex weekly quota reaches 0%, **Usage display** offers **Use one Codex banked reset**. This requires the Codex CLI and an available reset on its signed-in account. The widget asks before using one.

## Troubleshooting

- **Antigravity quota unavailable:** run `agy --version` and `agy usage --json` in a terminal to check the CLI. If a refresh fails, the last successful reading for the current quota period can stay visible with a `~`. The tray tooltip shows the last successful update.
- **Codex or Claude Code shows `!`:** sign in again, then refresh the widget.
- **Codex or Claude Code shows a network error (`NET` / `网络`):** check your connection and proxy. These requests use proxy environment variables first, then the enabled Windows manual proxy.
- **Missing secondary taskbar:** enable taskbars on all displays in Windows taskbar settings, then select **Taskbar display** again.

For more help, see [Troubleshooting](docs/troubleshooting.md). To report a problem, open an [issue in this fork](https://github.com/RocktheVegetableMechanics/codex-usage-monitor/issues) with your Windows version, display scaling settings, and steps to reproduce it. Do not include credentials or tokens.

## Uninstall

Exit the app and delete the executable if you use the portable version. If you used the installer, uninstall **Codex Usage Fork** from **Windows Settings > Apps > Installed apps**. Settings are kept for a future reinstall. See [Installation](docs/installation.md) for details.

## License and credits

Released under the [MIT License](LICENSE), with the original license and copyright notices preserved.

Based on [upstream-ray/codex-usage-monitor](https://github.com/upstream-ray/codex-usage-monitor), which derives from [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor). Thanks to Craig Constable, upstream-ray, and the contributors to both projects.
