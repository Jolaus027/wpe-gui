# wpe-gui

A light desktop GUI for [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine): browse the
Wallpaper Engine wallpapers you are subscribed to on the Steam Workshop, apply them with one click and adjust
their settings. Written in Rust with [Slint](https://slint.dev).

## Features

- **Library** of your Workshop wallpapers with search, filters by type and tag, favorites and animated previews
- **Customize** the options a wallpaper's author exposes (colors, sliders, switches, lists…), saved per wallpaper
- **Music** tag for wallpapers that react to sound or show the song that is playing
- **Workshop presets** (variants of another wallpaper) are supported
- **Tray icon**, start at login and restoring the last wallpaper
- **Engine settings**: display, scaling, frame rate, sound, particles, mouse and parallax
- **Low memory use**: drawn in software without a GPU context; about 30 MB in the tray and 60 MB with the window
  open (measured with 70 wallpapers at 3440×1440)

New wallpapers are added in the Steam client: the app opens the Workshop there, and whatever you subscribe to
shows up in the library once Steam has downloaded it.

## Requirements

- [linux-wallpaperengine](https://github.com/Almamu/linux-wallpaperengine), either in `PATH` or in
  `~/.local/opt/linux-wallpaperengine/bin/` (preferred when both exist)
- Steam with [Wallpaper Engine](https://store.steampowered.com/app/431960/Wallpaper_Engine/) owned and installed
- `xrandr`, used to list the displays
- To build: Rust 1.95 or newer, a C compiler, and the fontconfig and freetype libraries

Developed and tested on KDE Plasma 6 (Wayland). Other desktops are untested.

## Install

```sh
git clone https://github.com/Jolaus027/wpe-gui.git
cd wpe-gui
./install.sh
```

This builds the app and installs it for the current user only: the program to `~/.local/bin/wpe-gui`, plus an
icon and a menu entry. No root access is needed. `./uninstall.sh` removes it again and keeps your settings.

## Good to know

- Only Steam's default library folder is searched (`~/.local/share/Steam` or `~/.steam/steam`). Wallpapers in
  another library folder or in the Flatpak version of Steam are not found.
- Customize offers "Size on screen" only if the engine has a `--zoom` option. The upstream engine doesn't have it
  at the time of writing, so the slider is hidden there.
- How well a wallpaper works depends on the engine. If one fails to start, the engine's log usually says why.

| What | Where |
|---|---|
| Settings | `~/.config/wpe-gui/config.json` |
| Workshop titles and previews | `~/.cache/wpe-gui/` |
| Engine log (and the previous one, `.prev`) | `~/.local/state/wpe-gui/linux-wallpaperengine.log` |

Options and environment variables:

- `wpe-gui --background` starts hidden in the tray and restores the last wallpaper
- `WPE_GUI_ENGINE=/path/to/engine` uses another engine
- `WPE_GUI_RENDERER=femtovg` draws the interface with OpenGL instead of in software

## Development

```sh
cargo test                                      # logic, plus starting and stopping a fake engine
cargo run -- --screenshot DIR [--small]         # render the interface to PNG files without opening a window
cargo run -- --dump-library                     # print the library as JSON
```

| File | Contents |
|---|---|
| `src/app.rs` | application controller: window, tray, status, starting wallpapers |
| `src/app/` | the parts of the window: Library page, selected wallpaper, Settings page, Customize panel, colors |
| `src/library.rs` | Workshop items, presets, tags |
| `src/properties.rs` | properties of wallpapers: values, labels, conditions |
| `src/engine.rs` | starting and stopping the engine |
| `src/media.rs` | thumbnails and animated previews |
| `src/details.rs` | Steam API, for items that are not downloaded yet |
| `ui/app.slint` | main window; the other `ui/*.slint` files are its parts |

The app began as a Python/PySide6 program. Comments that mention "the Python version" refer to it: the settings
and cache files are still compatible.

## License

Copyright (C) 2026 Jolaus027

This program is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
License as published by the Free Software Foundation, either version 3 of the License, or (at your option) any
later version. It is distributed without any warranty. See [LICENSE](LICENSE) for the full text.

This is an unofficial project. It is not affiliated with Wallpaper Engine, Valve or linux-wallpaperengine.
