# Changelog

All notable changes to Brisk are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Brisk uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

[Unreleased]: https://github.com/JackW6809/brisk/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/JackW6809/brisk/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/JackW6809/brisk/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/JackW6809/brisk/releases/tag/v0.1.0
