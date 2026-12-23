# Sigil

A fast, clean price overlay for **Path of Exile 2**, written in Rust with [GPUI](https://gpui.rs).
Free and open source (MIT). Website: <https://poe2.pbcv.dev>

> This product isn't affiliated with or endorsed by Grinding Gear Games.

[![Sponsor Sigil on GitHub](https://img.shields.io/github/sponsors/DemOnJR?label=Sponsor&logo=githubsponsors&color=e8834a)](https://github.com/sponsors/DemOnJR)
[![Latest release](https://img.shields.io/github/release-date/DemOnJR/sigil?label=latest%20build)](https://github.com/DemOnJR/sigil/releases/latest)
[![MIT licence](https://img.shields.io/github/license/DemOnJR/sigil)](LICENSE)

## Install

Download `sigil.exe` from the [latest release](https://github.com/DemOnJR/sigil/releases/latest) and run it.
Sigil lives in the tray; its settings open from the tray icon. Run the game in **Windowed Fullscreen**.

Sigil updates itself: it checks the latest release at startup and every 30 minutes, verifies the
download (size and SHA-256) and restarts when no price popup is open. Both this and
"Start with Windows" are switches in Settings.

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
| `crates/app` | The overlay (`sigil.exe`): popup, settings, updater |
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

## Tests

```sh
cargo test --workspace
```

## Credits

Stash tab layouts in `crates/app/data/stash-tabs.json` come from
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
