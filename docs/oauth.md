# Registering an OAuth app

To save edits, Brisk has to sign in to the map server. It does this the same way iD and JOSM do: it opens the server's own sign-in page in your browser, so Brisk never sees your password.

For that, the server needs to know about Brisk. You tell it by registering an **OAuth 2 application** on your own account. It takes about two minutes and you only do it once per server. Brisk doesn't ship a shared app for openstreetmap.org yet, so for now everyone registers their own.

You don't need any of this to browse the map. Brisk works read-only without signing in.

## OpenStreetMap (openstreetmap.org)

1. Sign in at [openstreetmap.org](https://www.openstreetmap.org).
2. Open your account menu (top right) → **My Settings** → **OAuth 2 applications**, then click **Register new application**. The direct link is <https://www.openstreetmap.org/oauth2/applications/new>.
3. Fill in the form:

   | Field | Value |
   | --- | --- |
   | Name | `Brisk` (anything you'll recognise) |
   | Redirect URIs | `http://127.0.0.1:8771/brisk/callback` |
   | Confidential application? | **Untick it.** Brisk is a desktop app, so it's a *public* client and uses PKCE instead of a secret. |
   | Permissions | Tick **Read user preferences**, **Modify the map** and **Modify notes**. Leave the rest unticked. |

   Copy the redirect URI exactly: `127.0.0.1`, not `localhost`, port `8771`, no slash at the end.

4. Click **Register**. The next page shows a **Client ID**, a long string of letters and numbers. Copy it. (There is no secret to keep, because the app is public.)
5. Put the client ID in Brisk's server list, `~/.config/brisk/servers.json`. Create the file if it doesn't exist:

   ```json
   { "servers": [
     { "name": "OpenStreetMap", "url": "https://api.openstreetmap.org", "live": true,
       "client_id": "PASTE-YOUR-CLIENT-ID-HERE" }
   ] }
   ```

   This file only holds the ID, which isn't a secret. Your sign-in token goes to the macOS Keychain (or `~/.config/brisk/tokens.json`, mode 600, on other systems), never into this file.

6. Restart Brisk, open the **Map data** pane (press **F**) and click **Sign in to OpenStreetMap**. Your browser opens openstreetmap.org and asks you to allow Brisk. Click **Authorize**, and the page tells you to go back to Brisk. You're signed in.

You can also sign in from a terminal. `--server` is the entry's position in `servers.json`, counting from 0:

```bash
brisk sign-in --server 0
```

Add `--no-browser` to print the link instead of opening it.

> **Live data is real.** Everything you save to openstreetmap.org is public and shows up on the map for everyone. Brisk asks you to tick an extra confirmation before each save to a live server. To practise, use the dev server or a local test server below.

## The OSM dev server

`master.apis.dev.openstreetmap.org` is a public sandbox with its own accounts and data. Register an app there the same way, at <https://master.apis.dev.openstreetmap.org/oauth2/applications/new>, and add an entry:

```json
{ "name": "OSM dev server", "url": "https://master.apis.dev.openstreetmap.org", "live": false,
  "client_id": "YOUR-DEV-SERVER-CLIENT-ID" }
```

## A local test server

On a copy of the OSM website running on your machine (see [Developing Brisk](development.md#a-local-osm-test-server)), sign in as your test user, open `http://localhost:3000/oauth2/applications/new`, and fill in the same form. Then:

```json
{ "name": "Local test server", "url": "http://localhost:3000", "live": false,
  "client_id": "YOUR-LOCAL-CLIENT-ID" }
```

## Other servers

Any server running the OSM API and website software works the same way. If its sign-in pages are on a different address from its API, add `"auth_url": "https://…"` with the address of the website.

## Something went wrong?

| What you see | What to do |
| --- | --- |
| The Map data pane says *Sign-in isn't set up for this server yet* | The server's entry has no `"client_id"`. Check the spelling, that `servers.json` is valid JSON, and restart Brisk. |
| The browser says *The redirect uri included is not valid* | The redirect URI in the app doesn't match. Edit the app on the website and set it to exactly `http://127.0.0.1:8771/brisk/callback`. |
| The browser asks for a client secret, or says *invalid client* | The app was registered as confidential. Register a new one with *Confidential application?* unticked. |
| Signing in works, but saving or note comments are refused | A permission is missing. Edit the app (or register a new one) with all three permissions, then **Sign out** and sign in again in Brisk. |
| The browser can't reach `127.0.0.1:8771` | Something else is using port 8771, or Brisk was closed before you clicked Authorize. Close the other program, or start the sign-in again. |

**Sign out** in the Map data pane forgets the token and asks the server to revoke it. You can also revoke Brisk's access at any time on the website, under **My Settings** → **OAuth 2 applications** → *Authorized applications*.
