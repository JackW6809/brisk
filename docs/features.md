# Brisk features

A full tour of what Brisk does. For a short introduction, see the [README](../README.md).

If you've used iD, you'll feel at home: modes and Save along the top, map controls down the right edge of the map, and one side panel.

## Getting around
- **It remembers where you left off.** Brisk reopens on the same server and map view, with the same window size, imagery (and imagery offsets), overlays and map features. This is saved in `~/.config/brisk/session.json`. Start with `--fresh` to ignore it for one run.
- **Unsaved edits survive a crash or quit.** As in iD, while you have edits to save, Brisk keeps them on disk, one file per server (`~/.config/brisk/edits-….json`, mode 600). They are written a second after each change and when Brisk closes. If you close Brisk while an upload, a note, an Osmose mark or a sign-out is being sent, it waits up to 20 seconds for it. The next time you open that server, Brisk offers **Restore my edits** or **Discard**. If Brisk closed before an upload was answered, or couldn't tell whether it went through, the offer warns that the edits may already be saved. Restored edits save as usual, and undo and redo work over them. If the server's data changed meanwhile, Save merges it as it does any other time. The file goes after a save, after Clear, once everything is undone, or on Discard. `--fresh` leaves it alone. A view-only server has none. A second copy of Brisk on the same server leaves the first one's file alone, unless you pick **Restore my edits** or **Discard** when it offers those edits, and keeps its own edits in a file beside it (`….other-copy-….json`). The status line says where; Brisk doesn't offer that file by itself.
- **Pan and zoom** with drag and scroll, or the arrow keys (⌥ moves a whole screen). **⌘← / ⌘→** step back and forward through the map views you've visited.
- **Search (⌘F):** in the loaded data (nearest first, one row per street), names and other names (`alt_name`, `old_name`, translations, `ref`), addresses (`12 high st`, a postcode), ids such as `w123` or `way/123`, and `lat, lon`. On OSM, **Search worldwide…** finds places and addresses anywhere through OpenStreetMap's Nominatim, as iD does; it sends only what you typed, and only when you pick that row.
- **Coordinates:** the bottom-right corner shows `lat, lon` under the mouse, and **Shift+K** copies them.
- **Show my location:** on macOS, a button centres the map on where you are, with the accuracy circle.
- **Ruler (R):** measure distances on the map.
- Data loads by itself from zoom 16, in z16 tiles, up to 4 requests at a time.

## Street-level photos
In the Map data pane (F), on OSM servers only, as in iD:
- **Panoramax** needs no key. Its sequences show as green lines from zoom 10, and its photos as dots from zoom 16.
- **Mapillary** works the same way, but only with your own client token. Put it in `~/.config/brisk/mapillary_token` (or set `BRISK_MAPILLARY_TOKEN`). Brisk ships no token. Without one, the box is greyed out.
- **Click a dot** to see the photo in a window, with Previous and Next along its sequence, when and by whom it was taken, and a link to it on the web. A cone on the map shows which way it looks. 360° photos are shown flat (equirectangular).
- Photos are fetched in the background with a generic User-Agent, and a few are kept in memory. The layers count towards `imagery_used` when you save.
- On servers other than OSM the layers are off and nothing is fetched, so their data never goes to these services. Start with them on using `--photos`.

## Editing
- **Add** points, lines and areas (keys `1`, `2`, `3`). Lines snap to existing nodes and join existing ways. Areas close when you click the first node or press Enter.
- **Next house number**, as in JOSM and Rapid: after you add an address (a point with `addr:housenumber`), the next point you add with the Point tool gets the same address and the next house number. It copies every `addr:*` part except the house number, house name, unit, flats, door, floor and conscription number, and the preset's own tags such as `building=house`. A range (house number and last house number) steps as a range, so 19 to 21 becomes 23 to 25. Pick the step (+1, +2, -1 or -2) beside the address fields; +2 is the default and the choice is kept for the session. It is one undo step, like any added point. `12` goes to `14` (+2), `13` (+1) or `10` (-2). It stops before 1. A letter suffix is dropped: `12a` goes to `14`. A range or list steps from its top (up) or bottom (down) and keeps its width: `2-4` goes to `6-8`, and `2;4` to `6;8`. A value such as `Flat A` has no next number, so the point comes empty. Adding a point that isn't an address clears it, and so do undoing or clearing the address it came from and changing server. After a save it carries on from the saved address. It follows the area locks and Lock Geometry like any added point.
- **Reshape:** drag vertices and points; drag a midpoint, or double-click a selected way, to add a vertex. Only the selected line's vertices or a lone point can be dragged, so panning never grabs a node by accident.
- **Select several:** Shift-click adds a feature to the selection, or takes it out. **Shift-drag** draws a lasso, as in iD: on release, the points and vertices inside it are added to the selection. Hold **⌥** too and whole features are added instead: points, and lines and areas with every node inside. A lasso always adds to what's selected; click empty map to start again, or press Esc while drawing to drop it. As with clicks, it picks nothing below zoom 16 and skips hidden map features. The panel then lists their tags, and a change applies to all of them. On a view-only server you can lasso to look, but still not save.
- **Right angles while drawing:** hold **Shift** while drawing a line or area and the next segment snaps to the previous one, as in JOSM: straight on, straight back, or a right turn either way, whichever is nearest the mouse. Its length follows the mouse along that direction. A dashed guide and a small corner mark show it. The first segment has nothing to snap to, so Shift does nothing there. A node or way under the mouse wins: the line joins it as usual. Shift doesn't start a lasso or change the selection while drawing. Not on a view-only server, where drawing is off.
- **Select similar:** in the editor's tag list, the small ⌖ button on a tag row selects every feature in the map view with that tag (say `highway=residential`), and **Select same** (or Right-click, **Select same tags**) selects every feature in view with the same tags as this one. Same tags ignores `source`, `source:*`, `note`, `fixme`, `check_date`, `check_date:*`, `survey:date` and `created_by`. The result replaces the selection, with the feature you started from first, and the multi-selection panel then edits them all. In view means any part of the line or area is on screen. Like the lasso, it works only from zoom 16 (otherwise it is greyed out, with the reason), skips hidden map features, never picks relations, and stops at 2000. It works on view-only servers too, where you can select to look but not edit.
- **Operations:** Delete, **Split** (X), **Circularize** (O), **Square** (Q), **Disconnect** (D), **Extract** (E), **Merge** (C), **Reverse** (V), **Straighten** (S), **Move** (M), **Rotate** (Shift+R), and copy and paste roads (⌘C / ⌘V). Right-click a feature for a menu of what applies there. Right-click a multi-selection for Merge, Rotate and Delete. Right-click also offers **Select same tags**. An operation that can't run is greyed out, with the reason.
  - **Delete** on a multipolygon takes its untagged rings too, and on a road the crossings and signals that mean nothing without it. A crossing that is also a place of its own, such as a bench, stays. As in iD, a relation that isn't fully loaded can't be deleted.
  - **Disconnect** gives both points the tags. It refuses where it would part a relation's members or break a turn restriction.
  - **Reverse** turns every one-way key, such as `cycleway:left:oneway` and the conditional ones.
  - **Square** makes the corners of a line or area right angles, as iD does. Select a vertex to square just that corner. Corners more than 13° off square or straight are left alone, and plain nodes on straight sides are removed. One press is enough. The button is greyed out when the shape "is not squarish" (no corner is close enough, or squaring would put two points on top of each other) or "can't be made more square than it already is".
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

## The feature editor
Select something, and the side panel turns into an editor laid out like iD's:

- **Feature type:** the matched iD preset with its icon. **Change** opens a searchable picker. Switching type swaps the old type's tags for the new one's and keeps the rest, as iD does. The picker lists the last six types you chose first, newest first, then the common ones. Each server kind keeps its own list, in session.json.
- **Fields** from iD's tagging schema: text, number, combo, yes/no, one-way (with a Reverse button), structure, access, address, multi-value and more. As in iD, Name lists its translations, Wikidata shows the item's label and description (looked up on Wikidata, on OSM only) with a link, heights show the other unit (4.5 = 14′ 9″), a colour gets a swatch, and ids such as FHRS or Mapillary link to their record. **Add field…** offers the ones not shown yet.
- **Opening hours** (and other schedules) shown in words under the text. **Edit by day** sets each weekday and public holidays to open, closed or unset, with one or more time ranges, and writes text like `Mo-Fr 09:00-17:00; Sa 10:00-16:00; PH off`. Hours the grid can't show (months, sunrise, comments...) stay editable as text, and text that isn't opening_hours syntax is flagged with the reason.
- **Tags** as key/value boxes, or as plain text (one `key=value` per line).
- **Suggestions** from [taginfo](https://taginfo.openstreetmap.org), as in iD: popular values in combo lists, a list of matching values under plain text fields and raw tag values, and matching keys while you type a new key. Click one, or use ↓/↑ and Enter. Only the tag key and the text typed so far are sent, with a generic User-Agent, once typing pauses; names, addresses, contact details, dates, notes, links and ids are never looked up, and nothing is looked up on servers other than OSM. Replies are cached for the session, and with no network you just see no suggestions.
- **Turn restrictions:** select a junction to get a clickable north-up diagram. Click a road to choose where traffic comes from, then click a turn to cycle it: allowed → not allowed → only turn → allowed. A road that runs through the junction is split there for you, in the same undo step. A road that passes the junction more than once is split too, until each arm is a road of its own. **Via** shows turns through one or two short roads beyond the junction too (e.g. across a dual carriageway's gap): clicking those makes restrictions with via ways, and existing ones are drawn and listed. Hover a turn to see its route.
- **Outdated tags:** iD's deprecated-tag rules, with an **Upgrade the tags** button for one feature or for every outdated feature at once.
- **Relations:** see and edit memberships and members.

A text box applies its change when it loses focus or you press Enter, so one edit is one undo step. The first Esc only leaves the box.

## Saving
- One changeset per save, with `comment`, `source`, `imagery_used` and `created_by`.
- **Sources** work like iD's chips: Survey, Local Knowledge, Aerial Imagery, GPS, Street-Level Photos and more, or type your own. They're remembered for next time.
- **Conflicts are handled for you.** Before uploading, Brisk fetches the server's copy of everything you changed. Changes made on only one side are merged automatically. Real clashes are listed with **Keep mine**, which still keeps the other mapper's changes that don't clash with yours, and **Use theirs**. A point somebody else deleted that one of your roads needs is replaced by a new one. Something they deleted that you had changed can only be taken as deleted, with **Use theirs**.
- **Relations stay whole.** On test servers, where the `map` call sends only part of a relation, Brisk fetches relations again in full. It checks every edited relation against the server before uploading.
- Saving to **live OSM** needs an extra confirmation tick. After an upload, the data is reloaded so you see what the server really has.

## Notes and Osmose
iD's two QA layers are in the Map data pane (F), under **Data layers**. They're only on OSM servers.
- **OpenStreetMap notes (Shift+N):** the server's notes, from zoom 12. Open notes are red, notes closed in the last 7 days green. Click one to read its comments in the side panel, with links.
- Signed in, you can comment on a note, resolve it or reopen it. **Note** in the toolbar (or 4) adds a new one: click the map, describe the problem, then press **Add note**. Nothing is sent until you press the button.
- **Osmose issues:** quality checks from [Osmose](https://osmose.openstreetmap.fr), from zoom 14, coloured by level (red major, orange, yellow minor). Osmose checks live data, so it's only on live OSM. Click one for its explanation and the elements it's about; click an element to select it. **Fixed** and **Not an issue** tell Osmose, as in iD.
- Both load in the background once the map stops moving. Only the map area is sent (and an issue's id when you open or mark it), with a generic User-Agent. With no network the layer is just empty, with an error line in the pane.

## Looks like iD
The map follows iD's own CSS and SVG code:
- road widths, colours and dashes;
- one-way arrows and junction dots;
- the tinted band just inside each area, clipped with the GPU stencil buffer;
- iD's 32 px fill patterns (forest, farmland, wetland, cemetery and others);
- pins and preset icons;
- labels that keep clear of each other, and road names that move off other roads (above their own road if needed).

Arabic, Hebrew and CJK names are drawn with your system's fonts, and right-to-left names read the right way round.

Presets and icons come from iD and its tagging schema: Maki and Temaki (CC0), Font Awesome (CC BY 4.0), iD's own icons, Roentgen and Pinhead. To regenerate them, run `python3 scripts/gen_presets.py /path/to/iD`. It writes `assets/presets.json`. A preset without an icon gets iD's stand-in for its geometry (a marker, line, square or relation icon), so none shows a blank.

## Info panels

**⌘⇧M** opens the Measurement panel, as in iD. It shows what is selected: the kind of feature, its length (lines) or area and perimeter (closed areas), how many nodes it has, and its centroid as lat, lon. Everything is in metric with imperial beside it (m or km with ft or mi, m² or km² with sq ft, acres or sq mi). With several features selected it shows the total length, area and perimeter, the number of different nodes, and the centroid of those nodes. A relation shows the length of its member lines. Maths is on a sphere. It only reads, so it works in every mode.

**⌘⇧H** opens the History panel, for OpenStreetMap servers only. It shows the version, last editor, date and changeset of the selected feature. The loaded map data keeps only the version, so Brisk asks the server for `/api/0.6/<type>/<id>/history` in the background, once per feature, and keeps the answer. On live OSM, the changeset and a "View history" line link to openstreetmap.org; other servers show no links. A new feature says "Not saved yet". Other servers have no History panel and send no request. Both panels share one small window at the bottom left of the map.

---

## Imagery

Bing Maps Aerial is the default, using the same key-free template iD falls back to. Esri World Imagery and OSM Carto are built in, and an opacity slider is in the Background pane (B).

**Imagery Offset**, also in the Background pane, works like iD's. If the imagery doesn't line up with GPS traces or features you know, nudge it with the arrow buttons: half a screen point a click, or five with Shift. Or type metres east and north in the box, e.g. `1.5, -0.5`, and press Enter. Reset puts it back. It moves only the imagery, never the map data or other overlays, and nothing is downloaded again. Each imagery source keeps its own offset, and it is remembered in session.json. While the imagery in use is offset, a small orange label sits above the scale bar; click it to open the Background pane. There's no keyboard shortcut: iD's ⌥+arrows already pan the map by a screen in Brisk.

**Custom imagery:** press Add custom imagery… in the Background pane to add a source from a name and a tile URL template (`{z} {x} {y}`, `{-y}`, `{u}`, `{switch:a,b,c}`) and a max zoom. It is checked, saved in `imagery.json` and listed beside the built-in imagery, with buttons to edit or delete it. See [Configuring Brisk](configuration.md#imagery-imageryjson).
