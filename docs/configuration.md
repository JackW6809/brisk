# Configuring Brisk

Brisk keeps its settings in `~/.config/brisk/`. Everything here is optional: with no files at all, Brisk offers a local test server and live OpenStreetMap.

## Servers (`servers.json`)

Servers are listed in `~/.config/brisk/servers.json`. This file is yours: it is never committed, so keep it mode 600.

```json
{ "servers": [
  { "name": "Local test server", "url": "http://localhost:3000", "token": "<OAuth2 token>", "live": false },
  { "name": "OpenStreetMap (live)", "url": "https://api.openstreetmap.org", "token": null, "live": true }
] }
```

The live entry is read-only until you sign in. The server in use is shown in the toolbar, in red when it's the live database.

## Signing in to OSM
In the Map data pane (F), **Sign in to …** opens the server's own sign-in page in your browser. It uses OAuth 2 with PKCE, like iD and JOSM, so Brisk never sees your password. On macOS the token is kept in your login Keychain (service "Brisk"), as are plugin sign-in sessions; elsewhere it goes in `~/.config/brisk/tokens.json` (mode 600). A token file from an older Brisk moves into the Keychain the first time Brisk reads it. **Sign out** forgets the token and asks the server to revoke it.

You can also sign in and out from a terminal:

```bash
brisk sign-in --server 1
```

```bash
brisk sign-out --server 1
```

Add `--no-browser` to `sign-in` to get a link to open yourself.

Each server needs an OAuth 2 client ID from an app you register on that server. [Registering an OAuth app](oauth.md) walks through it. In short:
- Add `"client_id": "…"` to the server's entry. Add `"auth_url"` too if its sign-in pages aren't at `url` (Brisk already knows this for openstreetmap.org and the OSM dev server).
- Register the app as a **public** client (untick *Confidential application*), with the redirect URI `http://127.0.0.1:8771/brisk/callback` and the permissions *Read user preferences*, *Modify the map* and *Modify notes*.
- If you signed in before notes came in, sign out and in again so Brisk gets *Modify notes* (`write_notes`); until then the server refuses note comments, and the note panel says so.
- A build can carry its own live-OSM client ID in `LIVE_CLIENT_ID` in `src/osm/oauth.rs`; the public build has none.
- A `"token"` written into servers.json wins over a saved sign-in.

## Imagery (`imagery.json`)

The easy way: open the Background pane (B), press **Add custom imagery…**, and enter a name, a tile URL and a max zoom. Brisk checks the URL (it must be http or https, with `{z}`, `{x}` and `{y}` or `{-y}`, or `{u}`), saves it and lists it with the built-in imagery. Pencil and bin buttons next to your own imagery change or delete it; deleting the imagery in use goes back to Bing Maps Aerial. An imagery offset follows a rename and is dropped on delete.

The pane saves to `~/.config/brisk/imagery.json`, and you can edit that file yourself too (Brisk won't overwrite a file it can't read). Templates use iD's placeholders: `{z} {x} {y}`, `{-y}`, `{u}` (Bing quadkey) and `{switch:a,b,c}`.

```json
[{"name": "Example pool", "url": "https://s{switch:1,2,3,4,5,6,7}.example.com/{z}/{x}/{y}.jpg", "max_zoom": 20}]
```

A source can also send request headers (`"headers": [["Name", "value"], ...]`), for servers that need a login. Those headers stay in your local file.

## Street-level photos

Mapillary needs your own client token, in `~/.config/brisk/mapillary_token` or `BRISK_MAPILLARY_TOKEN`. Brisk ships no token. Panoramax needs none.

## Update checks

Once a day Brisk asks GitHub for its newest release (`api.github.com`, nothing about you or your edits is sent). If there is a newer one, the status bar says so, with Download and Skip this version. The Help pane has "Check for updates…" and a switch to turn the daily check off; what it learned is kept in `~/.config/brisk/update_check.json`. `BRISK_NO_UPDATE_CHECK` turns it off for a run, and `--bench` and `--shot` never check.

## Other kinds of server
An entry can have a `"kind"`. With none, or a kind no plugin knows, it is a plain OSM API server. A plugin can add kinds of its own; every other key in the entry is kept as it is and handed to that plugin's backend, so a plugin can read its own settings from servers.json without Brisk knowing about them.

## Command-line options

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
| `BRISK_NO_UPDATE_CHECK` | Any value: don't look for a newer release in this run. | `src/update_check.rs` |
| `BRISK_DEBUG_MENU` | Any value: print when the right-click menu opens and closes, and why. | `src/app/menu_ui.rs` |

A plugin can have variables of its own; they are listed in its own README.
