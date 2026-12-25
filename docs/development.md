# Developing Brisk

Building, testing, plugins, the local test server and benchmarks.

## Building and testing

```bash
cargo run --release
```

```bash
cargo test
```

`scripts/bundle_macos.sh` builds a release binary and wraps it as `target/release/Brisk.app`, with its own Dock and Finder icon. It signs the app with your Apple Development certificate if you have one, so macOS remembers its Keychain access from build to build. The icon is an iD-style selected road with speed streaks; it lives in `assets/icon.png` and is drawn by `scripts/make_icon.py` (needs Pillow).

## Plugins

A plugin is Rust code compiled into the app. It adds to the editor without the editor knowing about it: there are no dynamic libraries and no scripting. A plugin is a struct that implements `Plugin` (in `src/plugin.rs`). Every method has a do-nothing default, so it implements only what it needs. The plugin keeps its own state in its struct; each hook gets `&mut App`, and reaches the editor through `App`'s `pub` items.

To register one, build a binary that calls `brisk::run(vec![Box::new(MyPlugin::default())])` (the plain `src/main.rs` passes an empty list). That is the only place plugins are named. `plugin::install` then registers what concerns the whole process (server backends, how plugin data looks, inspector field types) before servers.json is read. With no plugins, Brisk is a plain OSM editor.

What a plugin can hook into:
- **Servers:** `server_backends` (a `ServerBackend` per `kind` string: connecting, whether saving is allowed, what the server supports), and `dataset` (presets, feature groups and inspector settings for a server). A `Dataset` can also mark features read-only (`read_only`): shown and selectable, but the inspector is read-only for them and they can't be deleted, moved, copied or reshaped, and no node can be added into their segments. Their points are not locked (a point shared with another feature still moves with it), but the first and last point of one can't be deleted. `pick_priority` makes a click prefer some ways over others where several are within reach (highest first, then nearest; default 0 for all).
- **How things look:** `appearance` (how its data is drawn), `field_types` (inspector field types by name), `road_signs`, and `draw` at a chosen `DrawSlot` of the map's drawing order.
- **Panes and windows:** `panes` and `pane_ui` (a side pane with a rail button), `pane_section` (add to or take over a part of the editor's own panes), `toolbar`, `control_buttons`, `banner`, `windows`.
- **Input:** `keys`, `shortcut_rows` (rows for the Help pane), `map_click`, `hover_hit`, `marker_hit`, `mode_click`, `dropped_files`, `on_escape`, `id_search`.
- **Editing rules:** `validate` and `extra_issues` (checks in the Issues pane), `save_blocked` (why saving or moving geometry is refused), `source_presets` (extra changeset sources), `inspector_ui`.
- **The app's life:** `parse_args` and `cli_command` (command line), `frame`, `start`, `after_load`, `refreshed`, `server_changed`, `saved`, `quitting` (Brisk is closing: finish work that mustn't be left half done, with a bounded wait, as quitting can't be refused), `save_session` and `load_session` (kept in session.json under the plugin's own keys), `bench_start`.
- **Demo mode:** `demo_blocked` and `demo_changed`.

Run `cargo doc --open` for the full list, with what each hook is asked and when.

**Demo mode** (`--demo`, or the switch in the Map data pane) hides everything plugins add: only OpenStreetMap and the local test server are offered, and the plugins' rows, panes and sources are left out. It stays on in session.json until you turn it off.

---

## A local OSM test server

The safest place to try edits is a full copy of the OSM website and API ([openstreetmap-website](https://github.com/openstreetmap/openstreetmap-website)) running in Docker. Set it up as its own Docker guide says, then, in its folder:

```bash
docker compose up -d        # API at http://localhost:3000
```

```bash
docker compose stop         # data is kept in a Docker volume
```

Make a test user there and give it the importer role, so rate limits don't apply, then register Brisk as an OAuth 2 app for it (see [Registering an OAuth app](oauth.md#a-local-test-server)).

To copy a real area in, read-only from live OSM and up to 64 z15 tiles:

```bash
cargo run --release -- seed --bbox -0.14,51.50,-0.11,51.52
```

### Data anywhere, on demand
`scripts/osm_ondemand.py` is a small proxy in front of the test server. It loads the area you browse as you go, so the local server works anywhere without copying the planet. Run it as a container beside the Docker server, which needs nothing else installed. Docker restarts it with the server, so there is no terminal to keep open:

```bash
docker compose -f docker/osm-ondemand/compose.yaml up -d --build   # http://localhost:3001 -> web:3000
```

It joins the `openstreetmap-website_default` network, keeps its downloads in `~/osm-test-server/ondemand`, and uses the Docker socket to run its SQL in the database container. Its log is `docker logs -f osm-ondemand`. After changing the script, run the same command again to rebuild it, and stop it with `docker compose -f docker/osm-ondemand/compose.yaml down`.

To run it outside Docker instead, it needs Python 3 and `osmium-tool` (`brew install osmium-tool`):

```bash
python3 scripts/osm_ondemand.py serve        # http://localhost:3001 -> :3000
```

Every request goes to the server unchanged. Before a map call (`/api/0.6/map?bbox=…`, the call Brisk and iD load data with), the proxy imports each z15 tile in the box that isn't loaded yet:
- The data comes from [Geofabrik](https://download.geofabrik.de) extracts, never the live OSM API. For each tile the proxy picks the smallest Geofabrik region that holds it, downloads that region's `.osm.pbf` at most once a day, and cuts the tile out with `osmium extract --strategy complete_ways`.
- The tile is written straight into the database with SQL. Anything already there (from a neighbouring tile, the initial import or a local edit) is skipped, so a way crossing a tile edge is stored once and comes back whole. Imported data belongs to user 1 and import changeset 1, so both must exist: on a fresh server, make the test user first and save one small edit with it before using the proxy.
- If a tile can't be imported (its region is too big, Geofabrik can't be reached, changeset 1 is missing), the map call is answered with error 503 and the reason, not with an empty map. The import is tried again after 5 minutes.
- Once an hour, tiles not requested for 24 hours are purged, from the current and history tables. What a live tile, a kept way or a kept relation still uses stays, and so does anything edited or created locally.
- Tiles touching a pinned box (`OSM_ONDEMAND_PINNED="W,S,E,N"`, none by default) are pinned. They count as loaded, so nothing is imported over the benchmark data, and they are never purged.

The first map call in a new region waits for the download: about 20 s for a county-sized region (25 MB). After that, a new tile takes about 1 s more than a plain map call (0.5–0.9 s to cut and import it), and a loaded tile costs nothing extra. Which tile brought in what is kept in an `ondemand` schema in the same database. Downloads live in `~/osm-test-server/ondemand`: the Geofabrik index (3.5 MB) and one `.osm.pbf` per region used, deleted after 3 days unused. Regions over 2 GB are refused (`OSM_ONDEMAND_MAX_PBF_MB` to change), as is a download that would leave under 3 GB free.

To use it in Brisk, point the local server's entry in `~/.config/brisk/servers.json` at the proxy port:

```json
{ "name": "Local test server", "url": "http://localhost:3001", "token": "<OAuth2 token>", "live": false }
```

A `"token"` in that entry carries over as it is. A token from **Sign in** is kept per URL, so with the new URL, sign in once more (the sign-in pages go through the proxy too). Alternatively, add the proxy as an extra entry and keep `:3000` for the plain server. For iD, use `http://localhost:3001` as its API URL.

Other commands (with the container, run them in it: `docker exec osm-ondemand python3 /app/osm_ondemand.py status`):

```bash
python3 scripts/osm_ondemand.py status                       # tiles, entities, cache size
```

```bash
python3 scripts/osm_ondemand.py load --bbox=W,S,E,N          # import an area now
```

```bash
python3 scripts/osm_ondemand.py purge --max-age-hours 24     # purge now
```

### Self-test
`brisk selftest` runs Brisk's own edit operations against the local server, uploads them and reads them back. It refuses to run against a live server. It covers:
- move, tags, insert and delete vertex, a new joined way, split and circularize;
- a server-side change while edits are pending: merge, clash, and a new relation;
- a turn restriction added, changed and removed, with a road split at the junction.

---

## How fast is it?

`bench/id_bench.html` runs stock iD 2.42.3 against the same local server along the same 600-frame pan/zoom path as `brisk --bench --at lon,lat,zoom` (open the page with `?at=lon,lat,zoom` for the same area). To run it, serve the page with the `id-bench` launch config (port 8765) and call `await runBench()` in the page.

That loop preloads its area, so it measures drawing alone. To measure loading too, `BRISK_BENCH_TRAVEL=1 brisk --server 1 --at -1.899,52.48,17 --bench --vsync` pans east at a steady 250 Mercator m/s (about 150 m/s on the ground) for 30 s on live OSM, loading as it goes. It moves by the clock, so a slow frame doesn't shorten the trip. Its iD twin is `await runTravel()` in `id_bench.html?live`. Call `showAll()` there first: iD hides crowded features by itself, and Brisk draws everything. iD in a hidden tab or window is throttled, so time it in a visible window.

**Results** (8 Dec 2026, M4 Pro, 1440×920, local copy of a town centre, 400 m circle at z16–18):

| | Brisk | iD 2.42.3 (browser) |
| --- | --- | --- |
| data drawn | 66,888 nodes / 10,236 ways (100,080 segments) | ~19,000 entities |
| mean frame | 2.6 ms vsync off (8.3 ms = 120 Hz with vsync) | 8.3 ms median |
| worst frame | 16.6 ms (20 ms vsync) | 383 ms |
| frames over 33 ms | 0 | 15 (5 over 100 ms, 1.5 s stalled) |
| CPU per frame | 1.4 ms mean | — |

While you move the map, iD slides the old SVG with a CSS transform and redraws in bursts. Those bursts are the stalls.

## Finding your way around the code

| file | what's in it |
| --- | --- |
| `src/main.rs`, `src/run.rs` | command line: the app, `seed`, `selftest`, `sign-in`, `sign-out`, and any a plugin adds |
| `src/app/session.rs` | remembers the last session |
| `src/app/sends.rs` | notes, Osmose marks and sign-outs being sent: a quit waits for them and the upload under way, 20 s at most |
| `src/app/mod.rs` | the window: input, drawing, loading, upload, merge, benchmark |
| `src/app/held_input.rs` | a tap that arrives in one frame while a text box has the focus is taken over two |
| `src/app/panes.rs` | toolbar, side-panel panes, map controls, search, status bar |
| `src/app/menu_ui.rs` | the right-click menu |
| `src/app/ops_ui.rs`, `src/osm/ops.rs` | Square, Merge, Rotate and Extract |
| `src/app/tools.rs` | map views, Ruler, Move, copy and paste |
| `src/app/turns_ui.rs`, `src/turns.rs` | turn restriction diagram and rules |
| `src/app/review_ui.rs`, `src/review.rs`, `src/export.rs` | review changes before Save, undo history list, export edits (.osc, GeoJSON) |
| `src/plugin.rs` | the plugin trait and what a plugin can hook into |
| `src/osm/` | entities, edit store with undo/redo, XML, API client, OAuth, three-way merge |
| `src/render.rs`, `src/style.rs` | the wgpu renderer and iD-style styling |
| `src/geo.rs`, `src/index.rs`, `src/tiles.rs` | projection and camera, picking grid, imagery tiles |
| `src/imagery_offset.rs`, `src/app/imagery_offset_ui.rs` | imagery offset (metres to Mercator, the Background pane section, the map label) |
| `src/fonts.rs` | system fallback fonts for other scripts |
| `src/editor.rs` | the feature editor |
| `src/opening_hours.rs` | reading, checking and writing opening hours for the day grid |
| `src/presets.rs`, `src/upgrade.rs`, `src/taginfo.rs` | iD presets, outdated-tag upgrades, taginfo keys and values |
| `src/validate.rs` | iD-style issue checks |
| `src/notes.rs`, `src/osmose.rs`, `src/app/qa_ui.rs` | OpenStreetMap notes and Osmose issues layers |
| `src/features.rs` | Map features groups |
| `src/region.rs`, `src/region_borders.rs`, `src/location.rs` | country lookup (mph or km/h) and iD's borders for it, "Show my location" |
| `src/datefmt.rs` | dates and times in this computer's format |
| `src/streetlevel.rs`, `src/app/photos_ui.rs` | street-level photos: Panoramax and Mapillary coverage, the photo viewer |
| `src/seed.rs`, `src/selftest.rs` | test-server seeding and the self-test |
| `scripts/` | preset generator, local test server tools, icon, Mac bundle |
