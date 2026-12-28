# Sigil: PoE2 overlay for Windows and Linux

A fast, clean **price check overlay for Path of Exile 2** on **Windows** and **Linux** (Steam Proton, X11 and
Wayland): press Alt+E over an item for its price, and see prices on the items in your inventory and stash.
Written in Rust with [GPUI](https://gpui.rs): one small native program, no Electron, no Overwolf.
Free and open source (MIT). Website: <https://poe2.pbcv.dev>
([PoE2 overlay for Windows](https://poe2.pbcv.dev/windows), [PoE2 overlay for Linux](https://poe2.pbcv.dev/linux))

> This product isn't affiliated with or endorsed by Grinding Gear Games.

[![Sponsor Sigil on GitHub](https://img.shields.io/github/sponsors/DemOnJR?label=Sponsor&logo=githubsponsors&color=e8834a)](https://github.com/sponsors/DemOnJR)
[![Latest release](https://img.shields.io/github/release-date/DemOnJR/sigil?label=latest%20build)](https://github.com/DemOnJR/sigil/releases/latest)
[![MIT licence](https://img.shields.io/github/license/DemOnJR/sigil)](LICENSE)

## Install

**Windows:** download [`sigil.exe`](https://github.com/DemOnJR/sigil/releases/latest/download/sigil.exe) and run it.

**Ubuntu, Debian, Mint, Pop!_OS:** download [`sigil-poe2.deb`](https://github.com/DemOnJR/sigil/releases/latest/download/sigil-poe2.deb),
open it and press Install. Then start Sigil once from the app menu.

**Other Linux:** download [`sigil-linux-x86_64`](https://github.com/DemOnJR/sigil/releases/latest/download/sigil-linux-x86_64),
allow it to run (file properties, or `chmod +x`), and start it. See [Linux](#linux) for what it needs.

Sigil lives in the tray; its settings open from the tray icon. Run the game in **Windowed Fullscreen**.

Sigil updates itself: it checks the latest release at startup and every 30 minutes, verifies the
download (size and SHA-256) and restarts when no price popup is open. Both this and
"Start with Windows" ("Start when you sign in" on Linux) are switches in Settings.

To remove it, press **Uninstall** in Settings, About. It takes away the program, its settings and every
other file Sigil made.

## Linux

**The package** (`sigil-poe2.deb`, 64-bit, Ubuntu 22.04 or Debian 12 and newer) adds Sigil to the app menu,
puts a shortcut on the desktop, starts it when you sign in and installs what it needs. In a terminal:

```sh
curl -LO https://github.com/DemOnJR/sigil/releases/latest/download/sigil-poe2.deb
sudo apt install ./sigil-poe2.deb
```

It is called `sigil-poe2` because Debian's `sigil` is an e-book editor. Updates need no password: Sigil keeps
newer builds in `~/.local/share/sigil-poe2`. Removed with apt instead of its own Uninstall button, Sigil
leaves your settings in `~/.config/sigil`.

**The single file** is for every other distribution. It adds itself to the app menu and starts when you
sign in, from wherever you keep it:

```sh
curl -LO https://github.com/DemOnJR/sigil/releases/latest/download/sigil-linux-x86_64
chmod +x sigil-linux-x86_64
./sigil-linux-x86_64
```

- **The game** runs through Steam's Proton (or Wine) as an X11 window, on an X11 desktop or on Wayland with
  XWayland, which is what Proton does by default. Proton's own Wayland mode (`PROTON_ENABLE_WAYLAND=1`)
  gives other programs no way to see the game, so Sigil doesn't work with it.
- **The system** has glibc 2.35 or newer (any distribution since 2022), a Vulkan or OpenGL driver, and
  `libxkbcommon-x11`, which desktops usually have.
- **Prices on items in lists and tooltips** need Tesseract to read the names on screen; without it the rest
  still works. Ubuntu and Debian: `sudo apt install tesseract-ocr`. Fedora: `sudo dnf install tesseract`.
  Arch: `sudo pacman -S tesseract tesseract-data-eng`.
- **The tray icon** needs a desktop that shows them. GNOME needs the AppIndicator extension (Ubuntu has it).
  Without one, start Sigil from the app menu.
- Tested on Ubuntu with GNOME on Wayland. Others should work; please report what doesn't.

## How it works

1. Hover an item in game and press the price-check shortcut (Alt+E by default). Sigil sends one
   copy key press; the game copies the item text.
2. The text is parsed (`crates/item`) and its name hashed to a 64-bit id (`crates/proto`).
3. Sigil asks the Sigil price API for **that item only** and shows the price, 24 h change, a 7-day
   chart and a tier-coloured border.
4. Rares (priced by mods) get an optional live search on the official trade site from your own
   IP, rate-limited by the site's own `X-Rate-Limit-*` headers. It opens with what the price hangs
   on ticked: damage per second or defences, total life and resistances, high tiers, a unique's best
   rolls and what corruption added. The rest is a click away.

Prices come from GGG's Currency Exchange and [poe.ninja](https://poe.ninja/poe2).

## Rules

Sigil never reads or writes game memory, injects code, hooks rendering, sniffs packets or
sends input by itself. Every action starts with a player key press and sends at most one action.
It never asks for your password or `POESESSID` cookie.

## Workspace

| Crate | Role |
|---|---|
| `crates/app` | The overlay: popup, settings, updater |
| `crates/overlay-win` | The only game-facing code: window lookup, overlay styles, one input per key press |
| `crates/item` | Item text parser |
| `crates/proto` | Wire types, item ids, price tiers |
| `crates/vision` | Screen recognition for prices drawn on items |
| `crates/ninja` | poe.ninja client |
| `crates/trade` | Optional trade search and its rate limiter |

## Build (Windows)

Needs the MSVC Build Tools (C++ workload and Windows SDK):

```powershell
winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"
cargo run --release -p sigil
```

A build made this way calls itself "local" and never replaces itself with a release.
Settings are stored in `%APPDATA%\sigil\config\config.toml`.

## Build (Linux)

```sh
sudo apt install build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libfontconfig-dev
cargo run --release -p sigil
```

Settings are stored in `~/.config/sigil/config.toml`.

## Tests

```sh
cargo test --workspace
```

## Credits

Also in the app, in Settings, Credits.

Prices come from Grinding Gear Games' Currency Exchange and official trade site, and from
[poe.ninja](https://poe.ninja/poe2). The windows are drawn with [GPUI](https://gpui.rs) by Zed Industries
(Apache 2.0). On Linux, [Tesseract](https://github.com/tesseract-ocr/tesseract) (Apache 2.0) reads item names on
the screen.

Stash tab layouts in `crates/app/data/stash-tabs.json` and map modifiers in `crates/app/data/map-mods.json` come from
[poe2pricer](https://github.com/saxe78/poe2pricer) by saxe78 (MIT). Feature ideas from poe2pricer and
PoE Overlay II.

Which modifiers and properties a price check asks for (`crates/trade/src/choose.rs`) follows rules worked
out by [Exiled Exchange 2](https://github.com/Kvan7/Exiled-Exchange-2) (MIT, © 2020 Alexander Drozdov).
Its list of anoint recipes, checked against [poe2db](https://poe2db.tw), is in `crates/app/data/anoints.txt`.

## Contributors

Everyone who has committed to Sigil. Pull requests are welcome.

[![Contributors to Sigil](https://contrib.rocks/image?repo=DemOnJR/sigil)](https://github.com/DemOnJR/sigil/graphs/contributors)

## Supporters

Sigil is free and stays free. The server that fetches the prices every hour costs money to run, and
sponsors keep it running: [sponsor Sigil on GitHub](https://github.com/sponsors/DemOnJR).

People who sponsor the project are thanked here by name, unless they sponsor privately.

_No sponsors yet. The first name goes here._
