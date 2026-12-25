# Changelog

All notable changes to Brisk are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Brisk uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0] - 2026-12-25

### Added

- For dataset plugins: a dataset can fix a line's shape, so it gets no new points and can't be split or disconnected. It can also stop a point being moved or a feature being deleted, and say why.
- For dataset plugins: `dropped_on` lets a dataset handle a node dropped on a way or another node, instead of connecting them. A group in the Map features pane can have a swatch of several colours.
- For plugins: a plugin can offer its own place search, which the search box then uses instead of Nominatim, and can finish its work when Brisk quits. `App::add_data_now` adds a few features and shows them at once.

### Changed

- Selecting or deselecting a feature no longer opens or folds the left panel. When the panel is open, it shows the selected feature. A feature you have just drawn still opens it, so you can choose what it is.
- In the Text view of the tags, a value with a quote mark or a backslash is now shown as in iD: in quotes, with a backslash before each of those. Quotes you type around a whole value are no longer saved as part of it, as long as any quote mark or backslash in it also has a backslash before it. One-line JSON objects and lists are still shown as they are.
- For dataset plugins: the preset fields and the panel for several selected features now follow `tag_len_limit`; before, they always stopped at 255 characters. `editor::set_value` no longer cuts a long value.
- For plugins: `Store::insert_node`, `add_node_to_way` and `circularize` now add the point to every way on that edge, and the new `…_where` functions let you leave ways out. `Store::rebase` and `osm::merge::keep_mine` are gone (use `Store::keep` and `osm::merge::onto`), and `osm::ops::square_points` takes one more argument.

### Fixed

- Undo and redo after newer server changes are merged in no longer remove other mappers' changes. A feature deleted on the server can't come back by undo.
- **Use theirs** gives you the server's version. A feature you had deleted comes back with what it needs (its nodes, its places in relations, the rings of a multipolygon); for something deleted on the server, only that goes (and a relation it leaves empty), and your roads stay whole. If your other edits make it impossible, nothing changes and Brisk says why. Otherwise it names what else of the same edit is still to be saved, and a conflict goes once you undo its edit.
- **Keep mine** no longer throws away what the other mapper changed elsewhere in the same feature; only where you both changed the same thing (the same tag, the position or shape, or a relation's members) does yours win. A point deleted on the server that one of your roads needs, even a new road, is replaced by a new one where you had put it, so the upload is no longer refused.
- An answer that isn't map data now stops the upload with an error. Before, everything you had changed could look deleted on the server.
- If the reply to an upload is lost, Brisk checks the changeset before it says the upload failed. If it can't tell, it says that the edits may already be uploaded. The offer to restore them at the next start says so too, also when Brisk was closed or crashed before the server answered. Before, uploading again could create everything twice.
- Quitting with Cmd-Q keeps your unsaved edits and session, and waits up to 20 seconds for an upload, note, Osmose mark or sign-out that is being sent. Loading tiles no longer delay the save to disk, and uploaded edits aren't offered again.
- Two copies of Brisk on the same server no longer overwrite or remove each other's unsaved edits by themselves. If both have some, the second keeps its own in a file beside the first's and says where, but doesn't offer to restore that file next time. A second copy that you open while the first has unsaved edits still offers to restore or discard them.
- Splitting a road keeps turn restrictions, lane connectivity and destination signs right, and routes get the new part everywhere they use the road, in the right order. Step and parking counts are shared between the parts by length.
- The turn editor splits a road that passes a junction more than once, or a two-way loop that starts and ends there, until each arm is its own road. It no longer changes a rule on a road that runs on through the junction without being split there, as that rule covers several turns. A new restriction goes on the road you clicked, and clicking the same spot again changes that turn, also where two roads share a stretch or the turn goes through a short road between (before, this could make a second rule). One you turn off is also taken out of any relation that listed it.
- A point added on an edge that several ways share, by hand or by **Circularize**, now goes into every one of them.
- **Reverse** turns every one-way key, including `cycleway:left:oneway` and the conditional ones. It keeps the side of a railway switch.
- Deleting a multipolygon also takes its untagged rings, and deleting a road takes the crossings and signals that mean nothing without it. A crossing that is also a place of its own, such as a bench, stays. As in iD, a relation that isn't fully loaded can't be deleted.
- As in iD, deleting a building also takes its entrances, even one with the address, unless a path still uses them. Deleting any way takes the points on it that have nothing but a tag such as `source`. Before, these stayed behind as loose points.
- **Disconnect** copies the tags to both points. As in iD, it is refused where it would part the members of a relation.
- **Square**, **Straighten** and **Circularize** now refuse shapes they would break. **Square** no longer moves the tip of a narrow spike onto the next point. It is greyed out where it would put two points on top of each other, and when there is nothing left to square: one press is enough, also for a building with an entrance or a joined path on a straight side.
- A line or area you draw, or a point of one that you drag, no longer joins a cafe or shop point that happens to be beside it.
- A point you deleted comes back when a road that loads later turns out to use it.
- Turn restrictions can't be changed while **Original** is showing, where the change was thrown away.
- Tabbing out of an inspector box keeps the keyboard focus, also with several features selected, and so does removing a tag, or a feature from a relation, with the keyboard. The next letters or Backspace no longer run map shortcuts that straighten or delete the road. Undo and redo also work while a button or a tick box has the focus.
- Text typed just before you click or tap another control is kept. A role edit no longer undoes another edit made at the same moment, and a tag upgrade is no longer undone by one.
- With several features selected, you can no longer use + and - on numbers that differ, or add to a list such as **Cuisines** where it differs. Both gave every feature the same value.
- Leaving a contact field without changing it no longer overwrites another contact tag (such as `contact:website` beside `website`), and the Text view keeps values with line breaks. Tabbing through a field no longer cuts values over 255 characters.
- Enter in a list field saves the listed value you typed in full, not a longer one that starts the same. Enter in an empty type search changes nothing.
- Upgrading old tags keeps the kind of car park. The next house number no longer copies the last building's conscription number.
- After you rename a key, Tab goes to its own value. Fields such as payment and diet now show when the feature has their tags.
- No more crashes on a search starting with a letter outside A to Z (such as É or 東), on removing the name from a labelled area, or on pressing Delete while dragging a node. A failed imagery tile can no longer crash Brisk either.
- **Load data in view** on a zoomed-out map no longer tries to list billions of tiles. A map too big to draw is cut short with a message.
- A closed way with an area tag is drawn and edited as an area even with a barrier or boundary tag too, such as a fenced school.
- A protected area or national park drawn as one closed way is now an area, and so is a closed coastline with a `place=islet` or `place=island` tag. They were drawn and edited as lines.
- Deleting is much faster when many relations are loaded. With a large area loaded, the map no longer gets slow after you delete something with many points, such as a large wood, or many buildings at once.
- After you move far away, roads are drawn in their real place at high zoom.
- The borders of the UK and the US states (for mph or km/h, and regional presets) are now the same as iD's. This fixes places near a border, such as parts of Texas and Alaska.
- On a Mac whose region isn't its language's own, dates now follow the region.
- Marking an Osmose issue as **Fixed** or **Not an issue** now works.
- The first Esc in a text box only leaves the box, so the note you are writing and the selection stay. A link in a note keeps its closing bracket.
- Picking a feature that the map hides, from search, issues, a relation or the changes to review, now says why it can't be selected.
- In the search results, a long title or line no longer runs past the edge of the list. It is cut off with "…".
- A road or path in use is no longer hidden with past and future features because of an old railway tag.
- Street-level photos with a long id now open; before, the id was rounded. A photo sequence or feature history that failed to load is asked for again.
- GPX and KML files in UTF-16 now open, and those in Western encodings no longer lose track and place names with accents. A # or ? in a file name is part of the name.
- A GeoJSON line or area that runs past 180° longitude stays whole. The points past it were dropped without a word.
- After switching servers with the map zoomed in close, the last server's roads no longer stay on screen while your edits go to the new one.
- On Windows, a window last closed on a screen that is gone now opens on the main one.
- The on-demand local test server no longer shows an empty map when an import fails, or clears an area you have just opened. Its documented settings now also work when it runs in Docker.
- For dataset plugins: the inspector no longer offers to upgrade tags when `outdated_tags` is off, and the button is greyed out on read-only features.

## [0.2.0] - 2026-12-18

### Added

- Custom imagery: add, edit and delete your own imagery sources in the Background pane. Each source is checked, then saved to `imagery.json`, which only you can read. Brisk never overwrites a file it can't read. Your sources are listed with the built-in imagery.
- From z18, a point that faces a direction is drawn as an icon circle on its node, with its view cone, as in iD. Its icon stays visible when you hover over it or select it. Nodes on ways keep their vertex presets.
- Dropping a dragged node on another node connects them. Dropping it on a road adds it to the road. The node snaps and the target is highlighted, in red where it can't connect. Hold Option to turn snapping off.
- Merge (C) connects two or more selected nodes.
- The Save pane lists your saved changeset comments, and can keep the comment and sources for the next upload.
- Update checker: once a day Brisk checks GitHub for a newer release and shows it in the status bar, with Download, Skip this version and close. The Help pane has "Check for updates…" and a switch for the daily check. Set `BRISK_NO_UPDATE_CHECK` to turn the check off for a run.
- For dataset plugins: a dataset can mark features read-only. They are shown and can be selected, and the inspector is read-only. They can't be deleted, moved, copied or reshaped, though shared points still move, and first and last points can't be deleted.
- For dataset plugins: `pick_priority` lets clicks prefer some ways over others.

### Changed

- Circularize works on a loop made of several ways.
- Coarser imagery stands in when the deepest tiles fail.
- Brisk is faster with a large area loaded. Pins, view cones, place names and label spacing look only at points near the view, which roughly halves frame CPU with about a million segments loaded.
- The Tags panel is easier to read.

### Fixed

- Long tag values now get through.
- A typed JSON value keeps its box until it is saved.
- Preset fields stay at 255 characters.
- The mode hint and the "zoom in" message keep clear of the search box and of each other.

## [0.1.1] - 2026-12-13

### Changed

- The macOS release is signed and notarised with a Developer ID, so there is no more Open Anyway step.

## [0.1.0] - 2026-12-13

### Added

- First public release, with builds for macOS, Windows and Linux.

[Unreleased]: https://github.com/JackW6809/brisk/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/JackW6809/brisk/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/JackW6809/brisk/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/JackW6809/brisk/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/JackW6809/brisk/releases/tag/v0.1.0
