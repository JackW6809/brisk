<p align="center">
  <img src="assets/icon.png" alt="Brisk app icon: a selected road with speed streaks" width="160">
</p>

<h1 align="center">Brisk 🗺️⚡</h1>

<p align="center"><strong>A fast, native OpenStreetMap editor, written in Rust and drawn on the GPU.</strong></p>

Brisk is a desktop map editor that feels like iD but is much faster. The panels use [egui](https://github.com/emilk/egui), and the map has its own [wgpu](https://wgpu.rs) renderer. Every way segment goes to the GPU once; after that, panning and zooming change only one small uniform. So the map stays smooth however much data you load. For comparison, iD rebuilds SVG in the page.

It edits **OpenStreetMap**. Other map servers can be added as [plugins](#plugins).

---

## Quick start

You'll need a recent Rust toolchain.

```bash
cargo run --release                                   # opens on a view of the whole world
```

```bash
cargo run --release -- --at -0.1276,51.5072,17 --server 0   # lon,lat,zoom and which server to use
```

```bash
cargo test
```

With no `servers.json` yet, see [Servers and signing in](#servers-and-signing-in) below.

### A proper Mac app

To build a release binary and wrap it as `target/release/Brisk.app`, with its own Dock and Finder icon:

```bash
scripts/bundle_macos.sh
```

The icon is an iD-style selected road with speed streaks. It lives in `assets/icon.png` and is drawn by `scripts/make_icon.py` (needs Pillow).

---

## A quick tour

If you've used iD, you'll feel at home: modes and Save along the top, map controls down the right edge of the map, and one side panel.

### Getting around
- **It remembers where you left off.** Brisk reopens on the same server and map view, with the same window size, imagery (and imagery offsets), overlays and map features. This is saved in `~/.config/brisk/session.json`. Start with `--fresh` to ignore it for one run.
- **Unsaved edits survive a crash or quit.** As in iD, while you have edits to save, Brisk keeps them on disk, one file per server (`~/.config/brisk/edits-….json`, mode 600). They are written a second after each change and when Brisk closes. The next time you open that server, Brisk offers **Restore my edits** or **Discard**. Restored edits save as usual, and undo and redo work over them. If the server's data changed meanwhile, Save merges it as it does any other time. The file goes after a save, after Clear, once everything is undone, or on Discard. `--fresh` leaves it alone. A view-only server has none.
- **Pan and zoom** with drag and scroll, or the arrow keys (⌥ moves a whole screen). **⌘← / ⌘→** step back and forward through the map views you've visited.
- **Search (⌘F):** in the loaded data (nearest first, one row per street), names and other names (`alt_name`, `old_name`, translations, `ref`), addresses (`12 high st`, a postcode), ids such as `w123` or `way/123`, and `lat, lon`. On OSM, **Search worldwide…** finds places and addresses anywhere through OpenStreetMap's Nominatim, as iD does; it sends only what you typed, and only when you pick that row.
- **Coordinates:** the bottom-right corner shows `lat, lon` under the mouse, and **Shift+K** copies them.
- **Show my location:** on macOS, a button centres the map on where you are, with the accuracy circle.
- **Ruler (R):** measure distances on the map.
- Data loads by itself from zoom 16, in z16 tiles, up to 4 requests at a time.

### Street-level photos
In the Map data pane (F), on OSM servers only, as in iD:
- **Panoramax** needs no key. Its sequences show as green lines from zoom 10, and its photos as dots from zoom 16.
- **Mapillary** works the same way, but only with your own client token. Put it in `~/.config/brisk/mapillary_token` (or set `BRISK_MAPILLARY_TOKEN`). Brisk ships no token. Without one, the box is greyed out.
- **Click a dot** to see the photo in a window, with Previous and Next along its sequence, when and by whom it was taken, and a link to it on the web. A cone on the map shows which way it looks. 360° photos are shown flat (equirectangular).
- Photos are fetched in the background with a generic User-Agent, and a few are kept in memory. The layers count towards `imagery_used` when you save.
- On servers other than OSM the layers are off and nothing is fetched, so their data never goes to these services. Start with them on using `--photos`.

### Editing
- **Add** points, lines and areas (keys `1`, `2`, `3`). Lines snap to existing nodes and join existing ways. Areas close when you click the first node or press Enter.
- **Next house number**, as in JOSM and Rapid: after you add an address (a point with `addr:housenumber`), the next point you add with the Point tool gets the same address and the next house number. It copies every `addr:*` part except the house number, house name, unit, flats, door and floor, and the preset's own tags such as `building=house`. A range (house number and last house number) steps as a range, so 19 to 21 becomes 23 to 25. Pick the step (+1, +2, -1 or -2) beside the address fields; +2 is the default and the choice is kept for the session. It is one undo step, like any added point. `12` goes to `14` (+2), `13` (+1) or `10` (-2). It stops before 1. A letter suffix is dropped: `12a` goes to `14`. A range or list steps from its top (up) or bottom (down) and keeps its width: `2-4` goes to `6-8`, and `2;4` to `6;8`. A value such as `Flat A` has no next number, so the point comes empty. Adding a point that isn't an address clears it, and so do undoing or clearing the address it came from and changing server. After a save it carries on from the saved address. It follows the area locks and Lock Geometry like any added point.
- **Reshape:** drag vertices and points; drag a midpoint, or double-click a selected way, to add a vertex. Only the selected line's vertices or a lone point can be dragged, so panning never grabs a node by accident.
- **Select several:** Shift-click adds a feature to the selection, or takes it out. **Shift-drag** draws a lasso, as in iD: on release, the points and vertices inside it are added to the selection. Hold **⌥** too and whole features are added instead: points, and lines and areas with every node inside. A lasso always adds to what's selected; click empty map to start again, or press Esc while drawing to drop it. As with clicks, it picks nothing below zoom 16 and skips hidden map features. The panel then lists their tags, and a change applies to all of them. On a view-only server you can lasso to look, but still not save.
- **Right angles while drawing:** hold **Shift** while drawing a line or area and the next segment snaps to the previous one, as in JOSM: straight on, straight back, or a right turn either way, whichever is nearest the mouse. Its length follows the mouse along that direction. A dashed guide and a small corner mark show it. The first segment has nothing to snap to, so Shift does nothing there. A node or way under the mouse wins: the line joins it as usual. Shift doesn't start a lasso or change the selection while drawing. Not on a view-only server, where drawing is off.
- **Select similar:** in the editor's tag list, the small ⌖ button on a tag row selects every feature in the map view with that tag (say `highway=residential`), and **Select same** (or Right-click, **Select same tags**) selects every feature in view with the same tags as this one. Same tags ignores `source`, `source:*`, `note`, `fixme`, `check_date`, `check_date:*`, `survey:date` and `created_by`. The result replaces the selection, with the feature you started from first, and the multi-selection panel then edits them all. In view means any part of the line or area is on screen. Like the lasso, it works only from zoom 16 (otherwise it is greyed out, with the reason), skips hidden map features, never picks relations, and stops at 2000. It works on view-only servers too, where you can select to look but not edit.
- **Operations:** Delete, **Split** (X), **Circularize** (O), **Square** (Q), **Disconnect** (D), **Extract** (E), **Merge** (C), **Reverse** (V), **Straighten** (S), **Move** (M), **Rotate** (Shift+R), and copy and paste roads (⌘C / ⌘V). Right-click a feature for a menu of what applies there. Right-click a multi-selection for Merge, Rotate and Delete. Right-click also offers **Select same tags**. An operation that can't run is greyed out, with the reason.
  - **Square** makes the corners of a line or area right angles, as iD does. Select a vertex to square just that corner. Corners more than 13° off square or straight are left alone, and a shape with none close enough is "not squarish". Plain nodes on straight sides are removed.
  - **Merge** joins lines that meet end to end into one. The oldest way is kept, lines are reversed as needed, and tags and relation memberships move to it. It refuses when tags conflict (it names the tag), when the ways' relations differ, or when it would break a turn restriction. It also merges points into a line or area: the way takes their tags, and the points go.
  - **Rotate** turns the selection round its centre as you move the mouse. Click to place it, Esc to put it back. It's one undo step. R is the Ruler, so Rotate is Shift+R.
  - **Extract** pulls a tagged vertex out as a point beside the line, with its tags. A plain node takes its place in the line. A vertex that's part of a turn restriction can't be extracted.
  - A server can offer fewer of them: one with no areas gets Rotate only, and a view-only server gets none. Rotate is refused while Lock Geometry is on or a closed area locks the geometry.
- **Undo and redo** with ⌘Z and Shift-⌘Z. The tooltip names the step. **Clear** undoes all your edits at once, after asking, and Redo can bring them back.
- **Undo history** is the small arrow beside Redo. It lists every step by the name the Undo tooltip shows, newest first. The current step is marked and undone steps are grey. Click a step to undo or redo to just after it, in one go. Not on a view-only server.
- **Review changes** is in the Save pane, above the upload button. It lists the features you added, changed and deleted, each as its preset and name, ref or id. A changed feature shows its tag changes (old → new, added, removed) and a note when only its geometry changed. Click a row to select the feature and zoom to it. A deleted one is only listed. A moved vertex shows as a change to its road. Not on a view-only server.
- **Export edits** (in the Save pane, next to Review changes) writes your unsaved changes to a file on this computer with a save dialog. **.osc** is the osmChange document an upload would send, with negative ids for new features. **GeoJSON** is a FeatureCollection of the added and changed features, with their tags as properties plus `@id`, `@type`, `@change` and `@version`. Deleted features are not in it; they are listed by id in a top-level `deleted` list. Nothing is sent anywhere, so the data stays local.
- **Issues (I):** iD-style checks on your edits, or on everything loaded: missing tags, crossing ways, overlapping buildings, disconnected roads, almost-junctions, unclosed areas, very close points, over-long tags and duplicate turn restrictions. Errors block Save; warnings don't. Click an issue to jump to it.

Press **H** in the app for the full list of keyboard shortcuts.

### The feature editor
Select something, and the side panel turns into an editor laid out like iD's:

- **Feature type:** the matched iD preset with its icon. **Change** opens a searchable picker. Switching type swaps the old type's tags for the new one's and keeps the rest, as iD does. The picker lists the last six types you chose first, newest first, then the common ones. Each server kind keeps its own list, in session.json.
- **Fields** from iD's tagging schema: text, number, combo, yes/no, one-way (with a Reverse button), structure, access, address, multi-value and more. As in iD, Name lists its translations, Wikidata shows the item's label and description (looked up on Wikidata, on OSM only) with a link, heights show the other unit (4.5 = 14′ 9″), a colour gets a swatch, and ids such as FHRS or Mapillary link to their record. **Add field…** offers the ones not shown yet.
- **Opening hours** (and other schedules) shown in words under the text. **Edit by day** sets each weekday and public holidays to open, closed or unset, with one or more time ranges, and writes text like `Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off`. Hours the grid can't show (months, sunrise, comments...) stay editable as text, and text that isn't opening_hours syntax is flagged with the reason.
- **Tags** as key/value boxes, or as plain text (one `key=value` per line).
- **Suggestions** from [taginfo](https://taginfo.openstreetmap.org), as in iD: popular values in combo lists, a list of matching values under plain text fields and raw tag values, and matching keys while you type a new key. Click one, or use ↓/↑ and Enter. Only the tag key and the text typed so far are sent, with a generic User-Agent, once typing pauses; names, addresses, contact details, dates, notes, links and ids are never looked up, and nothing is looked up on servers other than OSM. Replies are cached for the session, and with no network you just see no suggestions.
- **Turn restrictions:** select a junction to get a clickable north-up diagram. Click a road to choose where traffic comes from, then click a turn to cycle it: allowed → not allowed → only turn → allowed. A road that runs through the junction is split there for you, in the same undo step. **Via** shows turns through one or two short roads beyond the junction too (e.g. across a dual carriageway's gap): clicking those makes restrictions with via ways, and existing ones are drawn and listed. Hover a turn to see its route.
- **Outdated tags:** iD's deprecated-tag rules, with an **Upgrade the tags** button for one feature or for every outdated feature at once.
- **Relations:** see and edit memberships and members.

A text box applies its change when it loses focus or you press Enter, so one edit is one undo step.

### Saving
- One changeset per save, with `comment`, `source`, `imagery_used` and `created_by`.
- **Sources** work like iD's chips: Survey, Local Knowledge, Aerial Imagery, GPS, Street-Level Photos and more, or type your own. They're remembered for next time.
- **Conflicts are handled for you.** Before uploading, Brisk fetches the server's copy of everything you changed. Changes made on only one side are merged automatically. Real clashes are listed with **Keep mine** and **Use theirs**.
- **Relations stay whole.** On test servers, where the `map` call sends only part of a relation, Brisk fetches relations again in full. It checks every edited relation against the server before uploading.
- Saving to **live OSM** needs an extra confirmation tick. After an upload, the data is reloaded so you see what the server really has.

### Notes and Osmose
iD's two QA layers are in the Map data pane (F), under **Data layers**. They're only on OSM servers.
- **OpenStreetMap notes (Shift+N):** the server's notes, from zoom 12. Open notes are red, notes closed in the last 7 days green. Click one to read its comments in the side panel, with links.
- Signed in, you can comment on a note, resolve it or reopen it. **Note** in the toolbar (or 4) adds a new one: click the map, describe the problem, then press **Add note**. Nothing is sent until you press the button.
- **Osmose issues:** quality checks from [Osmose](https://osmose.openstreetmap.fr), from zoom 14, coloured by level (red major, orange, yellow minor). Osmose checks live data, so it's only on live OSM. Click one for its explanation and the elements it's about; click an element to select it. **Fixed** and **Not an issue** tell Osmose, as in iD.
- Both load in the background once the map stops moving. Only the map area is sent (and an issue's id when you open or mark it), with a generic User-Agent. With no network the layer is just empty, with an error line in the pane.

### Looks like iD
The map follows iD's own CSS and SVG code:
- road widths, colours and dashes;
- one-way arrows and junction dots;
- the tinted band just inside each area, clipped with the GPU stencil buffer;
- iD's 32 px fill patterns (forest, farmland, wetland, cemetery and others);
- pins and preset icons;
- labels that keep clear of each other, and road names that move off other roads (above their own road if needed).

Arabic, Hebrew and CJK names are drawn with your system's fonts, and right-to-left names read the right way round.

Presets and icons come from iD and its tagging schema: Maki and Temaki (CC0), Font Awesome (CC BY 4.0), iD's own icons, Roentgen and Pinhead. To regenerate them, run `python3 scripts/gen_presets.py /path/to/iD`. It writes `assets/presets.json`. A preset without an icon gets iD's stand-in for its geometry (a marker, line, square or relation icon), so none shows a blank.

---

## Servers and signing in

Servers are listed in `~/.config/brisk/servers.json`. This file is yours: it is never committed, so keep it mode 600.

```json
{ "servers": [
  { "name": "Local test server", "url": "http://localhost:3000", "token": "<OAuth2 token>", "live": false },
  { "name": "OpenStreetMap (live)", "url": "https://api.openstreetmap.org", "token": null, "live": true }
] }
```

The live entry is read-only until you sign in. The server in use is shown in the toolbar, in red when it's the live database.

### Signing in to OSM
In the Map data pane (F), **Sign in to …** opens the server's own sign-in page in your browser. It uses OAuth 2 with PKCE, like iD and JOSM, so Brisk never sees your password. On macOS the token is kept in your login Keychain (service "Brisk"), as are plugin sign-in sessions; elsewhere it goes in `~/.config/brisk/tokens.json` (mode 600). A token file from an older Brisk moves into the Keychain the first time Brisk reads it. **Sign out** forgets the token and asks the server to revoke it.

You can also sign in and out from a terminal:

```bash
brisk sign-in --server 1
```

```bash
brisk sign-out --server 1
```

Add `--no-browser` to `sign-in` to get a link to open yourself.

A few setup notes:
- Each server needs an OAuth 2 client ID: add `"client_id": "…"` to its entry. Add `"auth_url"` too if its sign-in pages aren't at `url`. For live OSM, Brisk works this out for you.
- Register the app as a **public** client. Use the redirect URI `http://127.0.0.1:8771/brisk/callback` and the permissions *Read user preferences*, *Modify the map* and *Modify notes*.
- Brisk asks for *Modify notes* (`write_notes`) since notes came in. If you signed in before that, sign out and in again to comment on or add notes; until then the server refuses, and the note panel says so.
- Brisk's own live-OSM client ID goes in `LIVE_CLIENT_ID` in `src/osm/oauth.rs`.
- A `"token"` written into servers.json wins over a saved sign-in.

### Other kinds of server
An entry can have a `"kind"`. With none, or a kind no plugin knows, it is a plain OSM API server. A plugin can add kinds of its own; every other key in the entry is kept as it is and handed to that plugin's backend, so a plugin can read its own settings from servers.json without Brisk knowing about them.

---

## Plugins

A plugin is Rust code compiled into the app. It adds to the editor without the editor knowing about it: there are no dynamic libraries and no scripting. A plugin is a struct that implements `Plugin` (in `src/plugin.rs`). Every method has a do-nothing default, so it implements only what it needs. The plugin keeps its own state in its struct; each hook gets `&mut App`, and reaches the editor through `App`'s `pub` items.

To register one, build a binary that calls `brisk::run(vec![Box::new(MyPlugin::default())])` (the plain `src/main.rs` passes an empty list). That is the only place plugins are named. `plugin::install` then registers what concerns the whole process (server backends, how plugin data looks, inspector field types) before servers.json is read. With no plugins, Brisk is a plain OSM editor.

What a plugin can hook into:
- **Servers:** `server_backends` (a `ServerBackend` per `kind` string: connecting, whether saving is allowed, what the server supports), and `dataset` (presets, feature groups and inspector settings for a server).
- **How things look:** `appearance` (how its data is drawn), `field_types` (inspector field types by name), `road_signs`, and `draw` at a chosen `DrawSlot` of the map's drawing order.
- **Panes and windows:** `panes` and `pane_ui` (a side pane with a rail button), `pane_section` (add to or take over a part of the editor's own panes), `toolbar`, `control_buttons`, `banner`, `windows`.
- **Input:** `keys`, `shortcut_rows` (rows for the Help pane), `map_click`, `hover_hit`, `marker_hit`, `mode_click`, `dropped_files`, `on_escape`, `id_search`.
- **Editing rules:** `validate` and `extra_issues` (checks in the Issues pane), `save_blocked` (why saving or moving geometry is refused), `source_presets` (extra changeset sources), `inspector_ui`.
- **The app's life:** `parse_args` and `cli_command` (command line), `frame`, `start`, `after_load`, `refreshed`, `server_changed`, `saved`, `save_session` and `load_session` (kept in session.json under the plugin's own keys), `bench_start`.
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

Make a test user there and give it the importer role, so rate limits don't apply, then register Brisk as an OAuth 2 app for it (see [Signing in to OSM](#signing-in-to-osm)).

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
- The tile is written straight into the database with SQL. Anything already there (from a neighbouring tile, the initial import or a local edit) is skipped, so a way crossing a tile edge is stored once and comes back whole. Imported data belongs to user 1 and import changeset 1.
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

---

## Info panels

**⌘⇧M** opens the Measurement panel, as in iD. It shows what is selected: the kind of feature, its length (lines) or area and perimeter (closed areas), how many nodes it has, and its centroid as lat, lon. Everything is in metric with imperial beside it (m or km with ft or mi, m² or km² with sq ft, acres or sq mi). With several features selected it shows the total length, area and perimeter, the number of different nodes, and the centroid of those nodes. A relation shows the length of its member lines. Maths is on a sphere. It only reads, so it works in every mode.

**⌘⇧H** opens the History panel, for OpenStreetMap servers only. It shows the version, last editor, date and changeset of the selected feature. The loaded map data keeps only the version, so Brisk asks the server for `/api/0.6/<type>/<id>/history` in the background, once per feature, and keeps the answer. On live OSM, the changeset and a "View history" line link to openstreetmap.org; other servers show no links. A new feature says "Not saved yet". Other servers have no History panel and send no request. Both panels share one small window at the bottom left of the map.

---

## Imagery

Bing Maps Aerial is the default, using the same key-free template iD falls back to. Esri World Imagery and OSM Carto are built in, and an opacity slider is in the Background pane (B).

**Imagery Offset**, also in the Background pane, works like iD's. If the imagery doesn't line up with GPS traces or features you know, nudge it with the arrow buttons: half a screen point a click, or five with Shift. Or type metres east and north in the box, e.g. `1.5, -0.5`, and press Enter. Reset puts it back. It moves only the imagery, never the map data or other overlays, and nothing is downloaded again. Each imagery source keeps its own offset, and it is remembered in session.json. While the imagery in use is offset, a small orange label sits above the scale bar; click it to open the Background pane. There's no keyboard shortcut: iD's ⌥+arrows already pan the map by a screen in Brisk.

To add your own sources, list them in `~/.config/brisk/imagery.json`. Templates use iD's placeholders: `{z} {x} {y}`, `{-y}`, `{u}` (Bing quadkey) and `{switch:a,b,c}`.

```json
[{"name": "Example pool", "url": "https://s{switch:1,2,3,4,5,6,7}.example.com/{z}/{x}/{y}.jpg", "max_zoom": 20}]
```

A source can also send request headers (`"headers": [["Name", "value"], ...]`), for servers that need a login. Those headers stay in your local file.

---

## Handy command-line options

| option | what it does |
| --- | --- |
| `--at lon,lat,zoom` | start somewhere else |
| `--fresh` | ignore the saved session for this run (saved edits are still offered) |
| `--demo` | show only OpenStreetMap and the local test server; hide everything plugins add |
| `--server N` | pick a server from servers.json |
| `--bench [--vsync]` | load, run 600 benchmark frames, print BENCH JSON, exit |
| `--shot out.png` | save a screenshot and exit |
| `--size 900,700` | window size, in points |
| `--select way/123` | select a feature once it has loaded |
| `--search text` / `--combo key` | open the type picker with a search, or a field's list; `--combo key:TEXT`, `value:KEY=TEXT` or `field:KEY=TEXT` shows a box's taginfo suggestions for that text |
| `--scroll N` | scroll the side panel down N points (for screenshots of long panels) |
| `--pane name` | open a side pane by its id (a plugin's panes too) |
| `--turn-from N` / `--turn-via 0-2` | with `--select node/…`: show the turns from the road whose next node is N, through up to that many via ways |

`--shot` and `--bench` never read or change the saved session.

The **Developer** section of the Map data pane shows frame times in the status bar and has a pan/zoom benchmark.

## Environment variables

| variable | what it does | read in |
| --- | --- | --- |
| `BRISK_MAPILLARY_TOKEN` | Your Mapillary client token, if you don't use `~/.config/brisk/mapillary_token`. | `src/streetlevel.rs` |
| `BRISK_DATE_LOCALE` | Overrides the region used for date and time formats, e.g. `en_US`. | `src/datefmt.rs` |
| `BRISK_NO_DISPLAY_LINK` | Any value: on macOS, don't pace frames with the display link; repaint as fast as asked. | `src/pacing.rs` |
| `BRISK_BENCH_TRAVEL` | Any value, with `--bench`: pan steadily and load as it goes, instead of the preloaded loop. | `src/app/mod.rs` |
| `BRISK_PROF` | Any value: print the steps of every frame that takes over 16 ms to stderr. | `src/app/mod.rs` |
| `BRISK_DEBUG_MENU` | Any value: print when the right-click menu opens and closes, and why. | `src/app/menu_ui.rs` |

A plugin can have variables of its own; they are listed in its own README.

---

## Finding your way around the code

| file | what's in it |
| --- | --- |
| `src/main.rs`, `src/run.rs` | command line: the app, `seed`, `selftest`, `sign-in`, `sign-out`, and any a plugin adds |
| `src/app/session.rs` | remembers the last session |
| `src/app/mod.rs` | the window: input, drawing, loading, upload, merge, benchmark |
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
| `src/region.rs`, `src/location.rs` | rough country lookup (mph or km/h), "Show my location" |
| `src/datefmt.rs` | dates and times in this computer's format |
| `src/streetlevel.rs`, `src/app/photos_ui.rs` | street-level photos: Panoramax and Mapillary coverage, the photo viewer |
| `src/seed.rs`, `src/selftest.rs` | test-server seeding and the self-test |
| `scripts/` | preset generator, local test server tools, icon, Mac bundle |

---

## Licence

Brisk is licensed under either of

- the Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE)), or
- the MIT licence ([LICENSE-MIT](LICENSE-MIT)),

at your option. Unless you say otherwise, any contribution you submit for inclusion in Brisk is dual-licensed in the same way, with no extra terms.

What Brisk bundles keeps its own licence. The presets and fields come from [iD](https://github.com/openstreetmap/iD) and its [tagging schema](https://github.com/openstreetmap/id-tagging-schema) (ISC). The icons come from Maki and Temaki (CC0), Font Awesome Free and Röntgen (CC BY 4.0), iD, and Pinhead (CC0). The details and the required notices are in [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md). Map data from OpenStreetMap is © OpenStreetMap contributors, under the [ODbL](https://www.openstreetmap.org/copyright).

---

Happy mapping! 🧭
