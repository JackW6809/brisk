//! Keeps unsaved edits across a crash or quit, as iD does. While there
//! are edits to save, they are written to ~/.config/brisk/edits-<server>.json
//! (mode 600) once each change settles, and when Brisk closes. The next
//! time that server is opened, Brisk offers to restore them.
//!
//! The file holds the undo and redo steps and the server's copy of each
//! entity they touch (with the nodes of touched ways), so restored edits
//! save and undo as before. Save's usual check then merges anything changed
//! on the server since. The file goes once there is nothing left to save:
//! after a save, after Clear, after undoing everything, or on Discard.
//!
//! Some servers' ids are only good for one run, so such a server's file
//! also keeps the server's id of each entity (see `backend::ExternalIds`),
//! and they are mapped back on restore. A server that is only viewed has
//! no file. Screenshot and benchmark runs neither read
//! nor write these files; `--fresh` leaves them alone too (it still offers
//! them).

use super::*;
use crate::osm::backend::ExternalIds;
use crate::osm::Edit;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// How long the edits must stay unchanged before they are written.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(1);

/// How long after a failed write it is tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(10);

/// The answers to the restore offer.
enum Choice {
    Restore,
    Discard,
    Later,
}

/// The file format version.
const VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EditsFile {
    pub version: u32,
    /// The server, by its API URL and name.
    pub server_url: String,
    pub server_name: String,
    /// When it was written, in Unix seconds.
    pub saved_at: i64,
    /// The id the next new entity gets.
    pub next_id: Id,
    /// The server's copy of every entity the steps touch, and of the nodes
    /// of touched ways.
    pub base: Vec<Entity>,
    pub undo: Vec<Edit>,
    pub redo: Vec<Edit>,
    /// The notes kept with deletions (`Store::delete_notes`).
    #[serde(default)]
    pub delete_notes: Vec<(ERef, String)>,
    /// A server's own ids for the entities read from it, under the key
    /// its [`ExternalIds`] name (and anything else a build adds).
    #[serde(flatten)]
    pub ext: serde_json::Map<String, serde_json::Value>,
}

/// Calls `f` with every entity id `e` refers to: its own, its way's nodes,
/// its relation's members.
fn each_id(e: &Entity, f: &mut impl FnMut(Kind, Id)) {
    f(e.eref().kind, e.eref().id);
    match e {
        Entity::Node(_) => {}
        Entity::Way(w) => w.nodes.iter().for_each(|n| f(Kind::Node, *n)),
        Entity::Relation(r) => r.members.iter().for_each(|m| f(m.kind, m.id)),
    }
}

/// Changes every id in `e` with `f`.
fn remap(e: &mut Entity, f: &mut impl FnMut(Kind, Id) -> anyhow::Result<Id>) -> anyhow::Result<()> {
    match e {
        Entity::Node(n) => n.id = f(Kind::Node, n.id)?,
        Entity::Way(w) => {
            w.id = f(Kind::Way, w.id)?;
            for n in &mut w.nodes {
                *n = f(Kind::Node, *n)?;
            }
        }
        Entity::Relation(r) => {
            r.id = f(Kind::Relation, r.id)?;
            for m in &mut r.members {
                m.id = f(m.kind, m.id)?;
            }
        }
    }
    Ok(())
}

impl EditsFile {
    /// The edits in `store` to keep. `ids` gives the server's own id for
    /// each read entity, for a server that has them.
    pub fn from_store(store: &Store, server: &Server, ids: Option<&dyn ExternalIds>, now: i64) -> EditsFile {
        let edits = store.undo.iter().chain(&store.redo);
        let mut touched: BTreeSet<ERef> = BTreeSet::new();
        let mut ways: BTreeSet<Id> = BTreeSet::new();
        // Nodes of the ways as the history has them: a way that is only in
        // redo (drawn, then undone) is in neither graph, but its server
        // nodes must still be kept for Redo to give it its shape.
        let mut history_nodes: BTreeSet<Id> = BTreeSet::new();
        for (r, before, after) in edits.clone().flat_map(|e| &e.changes) {
            touched.insert(*r);
            for e in [before, after].into_iter().flatten() {
                if let Entity::Way(w) = e {
                    ways.insert(w.id);
                    history_nodes.extend(w.nodes.iter().copied());
                }
            }
        }
        // The roads a changed node sits on: some servers take a moved vertex
        // only through its parent ways, so they must be there even if their
        // area isn't loaded when the edits are restored.
        for r in &touched {
            if r.kind == Kind::Node {
                ways.extend(store.parent_ways(r.id).iter().copied());
            }
        }
        // Those ways, and a way's nodes, so a restored way is whole before
        // its area loads.
        let mut wanted = touched.clone();
        wanted.extend(ways.iter().map(|id| ERef::way(*id)));
        wanted.extend(history_nodes.into_iter().map(ERef::node));
        for id in ways {
            for w in [store.base.ways.get(&id), store.cur.ways.get(&id)].into_iter().flatten() {
                wanted.extend(w.nodes.iter().map(|n| ERef::node(*n)));
            }
        }
        let base: Vec<Entity> = wanted.into_iter().filter_map(|r| store.base.get(r)).collect();
        let undo = store.undo.clone();
        let redo = store.redo.clone();
        let mut delete_notes: Vec<(ERef, String)> = store.delete_notes.iter().map(|(r, n)| (*r, n.clone())).collect();
        delete_notes.sort();
        let mut ext = serde_json::Map::new();
        if let Some(map) = ids {
            let mut external: Vec<(Kind, Id, String)> = Vec::new();
            let mut seen: BTreeSet<(Kind, Id)> = BTreeSet::new();
            for (r, _) in &delete_notes {
                if r.id > 0 && seen.insert((r.kind, r.id)) {
                    if let Some(e) = map.external(r.kind, r.id) {
                        external.push((r.kind, r.id, e));
                    }
                }
            }
            let all = base.iter().chain(
                undo.iter().chain(&redo).flat_map(|e| &e.changes).flat_map(|(_, b, a)| [b, a]).flatten(),
            );
            for e in all {
                each_id(e, &mut |kind, id| {
                    if id > 0 && seen.insert((kind, id)) {
                        if let Some(e) = map.external(kind, id) {
                            external.push((kind, id, e));
                        }
                    }
                });
            }
            ext.insert(map.key().to_string(), serde_json::to_value(external).unwrap_or_default());
        }
        EditsFile {
            version: VERSION,
            server_url: server.url.clone(),
            server_name: server.name.clone(),
            saved_at: now,
            next_id: store.next_new_id(),
            base,
            undo,
            redo,
            delete_notes,
            ext,
        }
    }

    /// Whether this file is for `server`.
    pub fn is_for(&self, server: &Server) -> bool {
        self.version == VERSION && self.server_url == server.url && self.server_name == server.name
    }

    /// Puts the edits into `store` (which has no history). `ids` maps the
    /// saved server ids to this run's ids, for a server that has them.
    pub fn restore_into(mut self, store: &mut Store, ids: Option<&dyn ExternalIds>) -> anyhow::Result<()> {
        if !store.undo.is_empty() || !store.redo.is_empty() {
            anyhow::bail!("there are edits already");
        }
        if let Some(map) = ids {
            let saved: Vec<(Kind, Id, String)> = self.ext.get(map.key()).and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default();
            let ext: HashMap<(Kind, Id), String> = saved.into_iter().map(|(k, id, e)| ((k, id), e)).collect();
            let mut f = |kind: Kind, id: Id| -> anyhow::Result<Id> {
                if id <= 0 {
                    return Ok(id);
                }
                let e = ext.get(&(kind, id)).ok_or_else(|| anyhow::anyhow!("the server's id for {} wasn't saved", ERef { kind, id }))?;
                Ok(map.internal(kind, e))
            };
            for e in &mut self.base {
                remap(e, &mut f)?;
            }
            // A note whose id can't be mapped is dropped.
            self.delete_notes = std::mem::take(&mut self.delete_notes)
                .into_iter()
                .filter_map(|(r, n)| Some((ERef { id: f(r.kind, r.id).ok()?, ..r }, n)))
                .collect();
            for edit in self.undo.iter_mut().chain(&mut self.redo) {
                for (r, before, after) in &mut edit.changes {
                    r.id = f(r.kind, r.id)?;
                    for e in [before, after].into_iter().flatten() {
                        remap(e, &mut f)?;
                    }
                }
            }
        }
        store.restore_edits(self.base, self.undo, self.redo, self.next_id);
        store.delete_notes = self.delete_notes.into_iter().collect();
        Ok(())
    }
}

/// A file name for a server's edits: its URL and name, in safe characters,
/// and a short digest of both exactly, so two servers whose names look the
/// same once made safe ("Test A", "Test-A"; http and https) never share it.
pub fn file_name(server: &Server) -> String {
    use sha2::{Digest, Sha256};
    let url = server.url.split("://").nth(1).unwrap_or(&server.url);
    let mut slug = String::new();
    for c in format!("{url} {}", server.name).to_lowercase().chars() {
        if c.is_ascii_alphanumeric() || c == '.' {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_matches('-').chars().take(100).collect();
    let digest = Sha256::digest(format!("{}\n{}", server.url, server.name).as_bytes());
    let tag: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("edits-{slug}-{tag}.json")
}

/// Writes `f` to `path`, readable only by you.
pub fn write(path: &Path, f: &EditsFile) -> anyhow::Result<()> {
    crate::cookie_session::write_private(path, serde_json::to_string(f)?.as_bytes(), "json.tmp")
}

/// The edits kept at `path` for `server`, if there are any to restore.
pub fn read(path: &Path, server: &Server) -> Option<EditsFile> {
    let f: EditsFile = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    (f.is_for(server) && !f.undo.is_empty()).then_some(f)
}

/// Moves a file at `path` that this Brisk can't read (corrupt, or from an
/// older or newer Brisk) out of the way, so it isn't removed as "no edits".
/// Returns where it went.
pub fn set_aside_unreadable(path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(path).ok()?;
    let ok = serde_json::from_str::<EditsFile>(&text).is_ok_and(|f| f.version == VERSION);
    if ok {
        return None;
    }
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let to = path.with_file_name(format!("{stem}.unreadable-{}.json", crate::datefmt::now()));
    match std::fs::rename(path, &to) {
        Ok(()) => Some(to),
        Err(e) => {
            eprintln!("couldn't move unreadable saved edits aside: {e}");
            None
        }
    }
}

/// Removes the file; true once it is gone (or was never there).
fn remove(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
        Err(e) => {
            eprintln!("couldn't remove saved edits: {e}");
            false
        }
    }
}

/// "5 minutes ago" and the like.
fn ago(secs: i64) -> String {
    let (n, unit) = match secs.max(0) {
        s if s < 60 => return "moments ago".into(),
        s if s < 3600 => (s / 60, "minute"),
        s if s < 86_400 => (s / 3600, "hour"),
        s => (s / 86_400, "day"),
    };
    format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" })
}

/// The app's side: which server's file this is, what was last written,
/// and an offer to restore.
pub(crate) struct KeptEdits {
    /// Off for screenshot and benchmark runs.
    on: bool,
    /// The server index last looked at.
    server: Option<usize>,
    /// Its file (None for a server that is only viewed, which has no edits).
    path: Option<PathBuf>,
    /// Edits from an earlier run, waiting for Restore or Discard.
    offer: Option<EditsFile>,
    /// The edit state last seen, when it changed, and the one last acted on.
    seen: Option<(u64, usize, usize)>,
    changed_at: Instant,
    done: Option<(u64, usize, usize)>,
    /// Whether the file was written in this run.
    on_disk: bool,
    /// Why the last Restore failed, shown in the offer.
    restore_error: Option<String>,
}

impl KeptEdits {
    pub(super) fn new(on: bool) -> Self {
        KeptEdits { on, server: None, path: None, offer: None, seen: None, changed_at: Instant::now(), done: None, on_disk: false, restore_error: None }
    }

    /// The store was cleared (after an upload): its revision starts again,
    /// so a later edit state can look the same as the one last written,
    /// which would leave the old file and skip writing the new edits.
    pub(super) fn store_cleared(&mut self) {
        self.seen = None;
        self.done = None;
    }
}

impl App {
    /// Once a frame: looks for kept edits when a server opens, offers
    /// them, and writes (or removes) the file once the edits settle.
    pub(super) fn keep_edits(&mut self, ctx: &egui::Context) {
        if !self.kept.on {
            return;
        }
        if self.kept.server != Some(self.server) {
            // A switch needs no unsaved edits, so the last server's file goes.
            if let (true, Some(p)) = (self.kept.on_disk, &self.kept.path) {
                remove(p);
            }
            let server = self.server_info();
            let path = if !server.supports(crate::osm::backend::Feature::EditTools) { None } else { crate::config_file(&file_name(server)) };
            // Kept for you to recover, not removed below as "no edits".
            let aside = path.as_deref().and_then(set_aside_unreadable);
            let offer = path.as_deref().and_then(|p| read(p, server));
            if let Some(to) = aside {
                self.status = format!("Unsaved edits from another version of Brisk couldn't be read: kept in {}", to.display());
            }
            self.kept = KeptEdits { server: Some(self.server), path, offer, ..KeptEdits::new(true) };
        }
        if self.kept.offer.is_some() {
            self.restore_offer(ctx);
            return;
        }
        let Some(path) = self.kept.path.clone() else { return };
        let closing = ctx.input(|i| i.viewport().close_requested());
        let store = self.original.as_ref().unwrap_or(&self.store);
        let key = (store.revision, store.undo.len(), store.redo.len());
        if self.kept.seen != Some(key) {
            self.kept.seen = Some(key);
            self.kept.changed_at = Instant::now();
        }
        if self.kept.done == Some(key) {
            return;
        }
        if !closing && self.kept.changed_at.elapsed() < SETTLE {
            ctx.request_repaint_after(SETTLE);
            return;
        }
        if store.has_changes() {
            let ids = self.api.backend.as_ref().and_then(|c| c.external_ids());
            let f = EditsFile::from_store(store, self.server_info(), ids.as_deref(), crate::datefmt::now());
            match write(&path, &f) {
                Ok(()) => {
                    self.kept.on_disk = true;
                    self.kept.done = Some(key);
                }
                Err(e) => {
                    // Not marked done: tried again after a while (the disk
                    // may have been full), and again on quit.
                    eprintln!("couldn't save unsaved edits: {e}");
                    self.kept.changed_at = Instant::now() + RETRY.saturating_sub(SETTLE);
                    ctx.request_repaint_after(RETRY);
                }
            }
        } else if self.kept.on_disk || path.exists() {
            if remove(&path) {
                self.kept.done = Some(key);
                self.kept.on_disk = false;
            } else {
                // Left for now, so it isn't offered again next launch:
                // tried again after a while, and again on quit.
                self.kept.changed_at = Instant::now() + RETRY.saturating_sub(SETTLE);
                ctx.request_repaint_after(RETRY);
            }
        }
    }

    /// iD's "You have unsaved changes from a previous editing session".
    fn restore_offer(&mut self, ctx: &egui::Context) {
        let Some(f) = &self.kept.offer else { return };
        let steps = f.undo.len();
        let when = ago(crate::datefmt::now() - f.saved_at);
        let mut choice = None;
        egui::Modal::new(egui::Id::new("restore_edits")).show(ctx, |ui| {
            ui.set_max_width(380.0);
            ui.heading("Restore your edits?");
            ui.add_space(6.0);
            ui.label(format!(
                "You have unsaved edits on {} from a previous editing session ({steps} edit step{}, {when}). Do you want to restore them?",
                f.server_name,
                if steps == 1 { "" } else { "s" }
            ));
            if let Some(e) = &self.kept.restore_error {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().error_fg_color, format!("Couldn't restore them: {e}"));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if ui.button("Restore my edits").clicked() {
                    choice = Some(Choice::Restore);
                }
                if ui.button("Discard").clicked() {
                    choice = Some(Choice::Discard);
                }
                if self.kept.restore_error.is_some() && ui.button("Keep them for later").on_hover_text("Leave them on disk and offer them again next time. Edits made in this run aren't kept meanwhile.").clicked() {
                    choice = Some(Choice::Later);
                }
            });
        });
        match choice {
            Some(Choice::Restore) => self.restore_kept(),
            Some(Choice::Later) => {
                // Leave the file alone for the rest of this run.
                self.kept.offer = None;
                self.kept.path = None;
                self.kept.on_disk = false;
                self.status = "Your last session's edits are kept on disk and will be offered again next time".into();
            }
            Some(Choice::Discard) => {
                self.kept.offer = None;
                if let Some(p) = &self.kept.path {
                    remove(p);
                }
                self.status = "Discarded the edits from your last session".into();
            }
            None => {}
        }
    }

    fn restore_kept(&mut self) {
        let Some(f) = self.kept.offer.take() else { return };
        // Put back on the store with the edits, not a before-edits view.
        if let Some(real) = self.original.take() {
            self.store = real;
        }
        self.finish_move(false);
        let steps = f.undo.len();
        let ids = self.api.backend.as_ref().and_then(|c| c.external_ids());
        // A copy, so a failed restore can be offered again.
        let result = f.clone().restore_into(&mut self.store, ids.as_deref());
        match result {
            Ok(()) => {
                if self.origin.is_none() {
                    self.origin = Some(self.cam.center);
                }
                self.build_job = None;
                self.segs_rev = u64::MAX;
                self.after_history();
                self.status = format!("Restored {steps} edit step{} from your last session", if steps == 1 { "" } else { "s" });
                // Written again under this run's ids once it settles.
                self.kept.on_disk = true;
            }
            // Offered again, with the reason: the file stays untouched until
            // a Restore works or the user picks Discard or Keep for later.
            Err(e) => {
                self.status = format!("Couldn't restore your edits: {e}");
                self.kept.restore_error = Some(e.to_string());
                self.kept.offer = Some(f);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osm::model::{Node, Way};

    fn node(id: Id, lon: f64, lat: f64) -> Node {
        Node { id, version: 1, lon, lat, tags: Tags::new() }
    }

    /// A road (way 10, nodes 1-3), loaded from the server.
    fn loaded() -> Store {
        road([1, 2, 3], 10)
    }

    fn road(nodes: [Id; 3], way: Id) -> Store {
        let mut g = Graph::default();
        for (id, lon) in nodes.into_iter().zip([0.0, 0.001, 0.002]) {
            g.nodes.insert(id, node(id, lon, 0.0));
        }
        let mut tags = Tags::new();
        tags.insert("highway".into(), "residential".into());
        g.ways.insert(way, Way { id: way, version: 3, nodes: nodes.to_vec(), tags });
        let mut s = Store::new();
        s.merge_loaded(g);
        s
    }

    fn server() -> Server {
        Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() }
    }

    fn edited() -> Store {
        edit(loaded(), 2, 10)
    }

    /// Moves `mid`, names `way` and adds a point.
    fn edit(mut s: Store, mid: Id, way: Id) -> Store {
        s.move_node(mid, 0.001, 0.0005);
        let mut tags = s.cur.ways[&way].tags.clone();
        tags.insert("name".into(), "High Street".into());
        s.set_tags(ERef::way(way), tags);
        s.add_node(0.003, 0.0, Tags::new());
        s
    }

    fn round_trip(f: &EditsFile) -> EditsFile {
        serde_json::from_str(&serde_json::to_string(f).unwrap()).unwrap()
    }

    #[test]
    fn delete_notes_are_kept_with_the_edits() {
        let mut s = loaded();
        s.delete(ERef::node(3));
        s.delete_notes.insert(ERef::node(3), "closed".into());
        let f = round_trip(&EditsFile::from_store(&s, &server(), None, 100));
        assert_eq!(f.delete_notes, vec![(ERef::node(3), "closed".to_string())]);
        let mut back = Store::new();
        f.restore_into(&mut back, None).unwrap();
        assert_eq!(back.delete_note(ERef::node(3)), Some("closed"));
    }

    #[test]
    fn restored_edits_save_and_undo_as_before() {
        let s = edited();
        let f = round_trip(&EditsFile::from_store(&s, &server(), None, 100));
        assert_eq!(f.undo.len(), 3);
        // The touched road and its nodes, as the server has them.
        assert_eq!(f.base.len(), 4);

        let mut back = Store::new();
        f.restore_into(&mut back, None).unwrap();
        let ids = |s: &Store| {
            let mut d: Vec<_> = s.diff().into_iter().map(|c| (c.kind, c.entity)).collect();
            d.sort_by_key(|(_, e)| e.eref());
            d
        };
        assert_eq!(ids(&back), ids(&s));
        assert_eq!(back.feature_count(), s.feature_count());
        // A new entity doesn't take an id already used.
        assert_eq!(back.next_new_id(), s.next_new_id());
        // Undo works over the restored steps.
        assert_eq!(back.undo().as_deref(), Some("Add point"));
        assert_eq!(back.undo().as_deref(), Some("Change tags"));
        assert_eq!(back.undo().as_deref(), Some("Move node"));
        assert!(!back.has_changes());
        assert_eq!(back.cur.nodes[&2].lat, 0.0);
        assert!(back.redo().is_some());
    }

    #[test]
    fn restored_base_wins_over_newer_loaded_data() {
        let f = EditsFile::from_store(&edited(), &server(), None, 0);
        // The server's newer road loads before the edits are restored.
        let mut back = loaded();
        let mut newer = back.base.ways[&10].clone();
        newer.version = 4;
        newer.tags.insert("surface".into(), "asphalt".into());
        back.base.ways.insert(10, newer.clone());
        f.restore_into(&mut back, None).unwrap();
        // The edit is still based on what it was made on, so Save's check
        // sees version 4 on the server and merges it in.
        assert_eq!(back.base.ways[&10].version, 3);
        assert_eq!(back.cur.ways[&10].tags.get("name").map(String::as_str), Some("High Street"));
        // Later loads leave the edits alone.
        let mut g = Graph::default();
        g.ways.insert(10, newer);
        back.merge_loaded(g);
        assert_eq!(back.cur.ways[&10].version, 3);
    }

    /// A server's own ids, as a plugin would keep them.
    #[derive(Default)]
    struct Ids(std::sync::Mutex<(HashMap<(Kind, String), Id>, HashMap<(Kind, Id), String>, Id)>);

    impl ExternalIds for Ids {
        fn key(&self) -> &'static str {
            "server_ids"
        }

        fn external(&self, kind: Kind, id: Id) -> Option<String> {
            self.0.lock().unwrap().1.get(&(kind, id)).cloned()
        }

        fn internal(&self, kind: Kind, ext: &str) -> Id {
            let mut m = self.0.lock().unwrap();
            if let Some(id) = m.0.get(&(kind, ext.to_string())) {
                return *id;
            }
            m.2 += 1;
            let id = m.2;
            m.0.insert((kind, ext.to_string()), id);
            m.1.insert((kind, id), ext.to_string());
            id
        }
    }

    #[test]
    fn server_ids_are_mapped_to_this_run() {
        let map = Ids::default();
        let nodes = ["-2a", "-2b", "-2c"].map(|e| map.internal(Kind::Node, e));
        let way = map.internal(Kind::Way, "uuid-road");
        let s = edit(road(nodes, way), nodes[1], way);
        let f = round_trip(&EditsFile::from_store(&s, &server(), Some(&map), 0));
        assert_eq!(f.ext["server_ids"].as_array().map(Vec::len), Some(4));

        // Next run: the same entities get other ids.
        let next = Ids::default();
        for ext in ["other", "uuid-road"] {
            next.internal(Kind::Way, ext);
        }
        let mut back = Store::new();
        f.clone().restore_into(&mut back, Some(&next)).unwrap();
        let road_id = next.internal(Kind::Way, "uuid-road");
        assert_eq!(road_id, 2);
        let w = &back.cur.ways[&road_id];
        assert_eq!(w.tags.get("name").map(String::as_str), Some("High Street"));
        let exts: Vec<_> = w.nodes.iter().map(|n| next.external(Kind::Node, *n).unwrap()).collect();
        assert_eq!(exts, ["-2a", "-2b", "-2c"]);
        assert_eq!(back.cur.nodes[&w.nodes[1]].lat, 0.0005);
        // The new point keeps its negative id.
        assert!(back.cur.nodes.keys().any(|id| *id < 0));
        assert_eq!(back.diff().len(), 3);

        // Without the saved ids it can't be put back.
        let mut bare = f.clone();
        bare.ext.clear();
        assert!(bare.restore_into(&mut Store::new(), Some(&Ids::default())).is_err());
    }

    #[test]
    fn a_moved_vertex_keeps_its_roads() {
        let mut s = loaded();
        let mut n = s.cur.nodes[&2].clone();
        n.lat += 0.0001;
        s.commit("Move", vec![(ERef::node(2), Some(Entity::Node(n)))]);
        let f = EditsFile::from_store(&s, &server(), None, 0);
        let refs: Vec<ERef> = f.base.iter().map(|e| e.eref()).collect();
        assert!(refs.contains(&ERef::way(10)), "the road the vertex is on");
        for id in [1, 3] {
            assert!(refs.contains(&ERef::node(id)), "the road's other nodes");
        }
    }

    #[test]
    fn a_way_only_in_redo_keeps_its_nodes() {
        let mut s = loaded();
        // An edit that stays (a new point, on no road), then a new way from
        // node 1 to node 3, undone.
        let mut p = node(-2, 0.01, 0.01);
        p.tags.insert("amenity".into(), "bench".into());
        s.commit("Add point", vec![(ERef::node(-2), Some(Entity::Node(p)))]);
        let w = Way { id: -1, version: 0, nodes: vec![1, 3], tags: Tags::new() };
        s.commit("Add line", vec![(ERef::way(-1), Some(Entity::Way(w)))]);
        s.undo();
        assert_eq!((s.undo.len(), s.redo.len()), (1, 1));
        let f = EditsFile::from_store(&s, &server(), None, 0);
        let refs: Vec<ERef> = f.base.iter().map(|e| e.eref()).collect();
        for id in [1, 3] {
            assert!(refs.contains(&ERef::node(id)), "node {id} of the undone way");
        }
    }

    #[test]
    fn only_restores_into_an_empty_history() {
        let f = EditsFile::from_store(&edited(), &server(), None, 0);
        assert!(f.restore_into(&mut edited(), None).is_err());
    }

    #[test]
    fn file_is_per_server_and_private() {
        let osm = server();
        let other = Server { name: "Other".into(), url: "https://other.example/api".into(), ..Default::default() };
        let (a, b) = (file_name(&osm), file_name(&other));
        assert!(a.starts_with("edits-localhost-3000-test-") && a.ends_with(".json"), "{a}");
        assert!(b.starts_with("edits-other.example-api-other-"), "{b}");
        // Names that look alike once made safe still get their own file.
        let spaced_name = Server { name: "Test A".into(), ..osm.clone() };
        let dash = Server { name: "Test-A".into(), ..osm.clone() };
        assert_ne!(file_name(&spaced_name), file_name(&dash));
        let spaced = Server { name: format!("{} ", osm.name), ..osm.clone() };
        let https = Server { url: osm.url.replace("http://", "https://"), ..osm.clone() };
        for s in [&dash, &spaced, &https] {
            assert_ne!(file_name(s), a);
        }
        assert_eq!(file_name(&osm.clone()), a, "stable");

        let dir = std::env::temp_dir().join(format!("brisk-edits-test-{}", std::process::id()));
        let path = dir.join(file_name(&osm));
        let f = EditsFile::from_store(&edited(), &osm, None, 0);
        write(&path, &f).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert_eq!(read(&path, &osm), Some(f.clone()));
        // Not offered on another server, or with nothing to undo.
        assert_eq!(read(&path, &other), None);
        let empty = EditsFile { undo: Vec::new(), ..f };
        write(&path, &empty).unwrap();
        assert_eq!(read(&path, &osm), None);
        remove(&path);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_unreadable_file_is_set_aside_not_lost() {
        let dir = crate::test_support::scratch_dir("unreadable-edits");
        let path = dir.join(file_name(&server()));
        // Corrupt, and from another file version: both moved aside intact.
        for text in ["{not json".to_string(), serde_json::to_string(&EditsFile { version: VERSION + 1, ..EditsFile::from_store(&edited(), &server(), None, 0) }).unwrap()] {
            std::fs::write(&path, &text).unwrap();
            let to = set_aside_unreadable(&path).expect("moved aside");
            assert!(!path.exists());
            assert_eq!(std::fs::read_to_string(&to).unwrap(), text);
            std::fs::remove_file(to).unwrap();
        }
        // A good file stays where it is.
        write(&path, &EditsFile::from_store(&edited(), &server(), None, 0)).unwrap();
        assert_eq!(set_aside_unreadable(&path), None);
        assert!(path.exists());
        assert_eq!(set_aside_unreadable(&dir.join("missing.json")), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn ages_read_plainly() {
        assert_eq!(ago(5), "moments ago");
        assert_eq!(ago(60), "1 minute ago");
        assert_eq!(ago(7200), "2 hours ago");
        assert_eq!(ago(86_400 * 3), "3 days ago");
    }
}
