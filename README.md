<p align="center">
  <img src="assets/icon.png" alt="Brisk app icon: a selected road with speed streaks" width="128">
</p>

<h1 align="center">Brisk 🗺️⚡</h1>

<p align="center"><strong>A fast, native OpenStreetMap editor, written in Rust and drawn on the GPU.</strong></p>

<p align="center">
  <img src="docs/images/editor.jpg" alt="Brisk editing a street: the map with iD-style roads and buildings, and the feature editor in the side panel" width="900">
</p>

If you've used [iD](https://www.openstreetmap.org/edit?editor=id), you already know how to use Brisk: the same presets, fields, map style and shortcuts. The difference is speed. Brisk is a desktop app with its own GPU renderer, so the map stays smooth however much data you load: about 2.6 ms a frame where iD in a browser stalls for hundreds of milliseconds ([numbers](docs/development.md#how-fast-is-it)).

## What it does

- **Edit like iD:** add points, lines and areas; split, merge, square, circularize, straighten, rotate and more; undo everything.
- **iD's presets and fields**, with taginfo suggestions, an opening-hours editor and a clickable turn-restriction diagram.
- **Safe saving:** conflicts are merged for you, issues are checked before upload, and unsaved edits survive a crash.
- **Imagery and photos:** Bing, Esri and your own sources (added in the Background pane) with offsets, plus Panoramax and Mapillary street-level photos.
- **QA layers:** OpenStreetMap notes and Osmose issues, right on the map.

See **[all features](docs/features.md)** for the full tour.

<p align="center">
  <img src="docs/images/turns.jpg" alt="Brisk's turn restriction editor: a junction diagram with allowed and banned turns" width="440">
  <img src="docs/images/imagery.jpg" alt="Brisk over aerial imagery, with the Background pane open" width="440">
</p>

## Get started

Ready-made builds for macOS, Windows and Linux are on the [releases page](https://github.com/JackW6809/brisk/releases). To build it yourself, you'll need [Rust](https://rustup.rs) (a recent stable toolchain).

```bash
git clone https://github.com/JackW6809/brisk.git
```

```bash
cd brisk && cargo run --release -- --server 1
```

`--server 1` picks live OpenStreetMap from the built-in list (server 0 is a [local test server](docs/development.md#a-local-osm-test-server) you probably aren't running yet). Brisk remembers the choice, and you can switch servers any time in the Map data pane (**F**). Zoom in to a town and the map data loads by itself from zoom 16. To start somewhere particular:

```bash
cargo run --release -- --server 1 --at -0.1276,51.5072,17
```

On a Mac, `scripts/bundle_macos.sh` builds a proper `Brisk.app` with its own Dock icon.

### On Windows

Install Rust with [rustup](https://rustup.rs) (the MSVC toolchain, which needs the Visual Studio C++ build tools), then use the same `cargo run --release -- --server 1`. Brisk keeps its settings in `%APPDATA%\Brisk` (what the docs call `~/.config/brisk`), and your sign-ins there are encrypted so only your Windows account can read them. Shortcuts use **Ctrl** where this page says `⌘`. "Show my location" isn't supported on Windows yet. The release build opens no console window; start it from a terminal and its commands (like `brisk sign-in`) still print there.

### Signing in to save edits

You can browse without an account. To save, Brisk signs in to OpenStreetMap through your browser, like iD and JOSM, so it never sees your password. For now you register your own (free) OAuth app on openstreetmap.org first, which takes about two minutes:

👉 **[Registering an OAuth app](docs/oauth.md)**

Then press **F** for the Map data pane and click **Sign in to OpenStreetMap**.

> Edits to openstreetmap.org are live for everyone. To practise, use the [OSM dev server](docs/oauth.md#the-osm-dev-server) or a [local test server](docs/development.md#a-local-osm-test-server).

## Handy shortcuts

| Key | | Key | |
| --- | --- | --- | --- |
| `1` `2` `3` | add point, line, area | `⌘Z` / `⇧⌘Z` | undo, redo |
| `⌘F` | search | `I` | issues |
| `F` | map data, sign in | `B` | background imagery |
| `X` `C` `Q` `O` | split, merge, square, circularize | `R` | ruler |
| Shift-drag | lasso select | right-click | everything that applies here |

Press **H** in the app for the full list.

## More

- **[All features](docs/features.md):** the complete tour of the editor.
- **[Configuring Brisk](docs/configuration.md):** servers, custom imagery (`imagery.json`), a Mapillary token, command-line options and environment variables.
- **[Registering an OAuth app](docs/oauth.md):** sign-in for openstreetmap.org, the dev server and local servers.
- **[Developing Brisk](docs/development.md):** plugins, a local OSM test server, benchmarks and a map of the code.

## Licence

Brisk is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT licence](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for inclusion in Brisk is dual-licensed in the same way, with no extra terms.

What Brisk bundles keeps its own licence. The presets and fields come from [iD](https://github.com/openstreetmap/iD) and its [tagging schema](https://github.com/openstreetmap/id-tagging-schema) (ISC). The icons come from Maki and Temaki (CC0), Font Awesome Free and Röntgen (CC BY 4.0), iD, and Pinhead (CC0). The details and the required notices are in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). Map data from OpenStreetMap is © OpenStreetMap contributors, under the [ODbL](https://www.openstreetmap.org/copyright).

Happy mapping! 🧭
