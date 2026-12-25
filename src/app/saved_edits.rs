//! Keeps unsaved edits across a crash or quit, as iD does. While there
//! are edits to save, they are written to ~/.config/brisk/edits-<server>.json
//! (mode 600) once each change settles, and when Brisk closes (the window's
//! button or Quit). The next time that server is opened, Brisk offers to
//! restore them.
//!
//! The file holds the undo and redo steps and the server's copy of each
//! entity they touch (with the nodes of touched ways), so restored edits
//! save and undo as before. Save's usual check then merges anything changed
//! on the server since. The file goes once there is nothing left to save:
//! after a save, after Clear, after undoing everything, or on Discard.
//!
//! Only a file this copy of Brisk wrote or restored is removed or written
//! over. If another copy has its own there, this one's edits are kept beside
//! it, in a file named `.other-copy-…`, until the usual name is free.
//!
//! Some servers' ids are only good for one run, so such a server's file
//! also keeps the server's id of each entity (see `backend::ExternalIds`),
//! and they are mapped back on restore. A server that is only viewed has
//! no file. Screenshot and benchmark runs neither read
//! nor write these files; `--fresh` leaves them alone too (it still offers
//! them).

use super::*;
use crate::osm::api::MAYBE_SAVED;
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
    /// The new node standing in for each node the server has deleted
    /// (`Store::gone`). A server with ids of its own never has any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<(Id, Node)>,
    /// Such nodes that came back (`Store::returned`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub returned: Vec<(Id, Node)>,
    /// Why these edits may be on the server already, if they may.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maybe_saved: Option<String>,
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
            gone: store.gone.iter().map(|(id, n)| (*id, n.clone())).collect(),
            returned: store.returned.iter().map(|(id, n)| (*id, n.clone())).collect(),
            maybe_saved: None,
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
                for (from, to) in &mut edit.joined {
                    (*from, *to) = (f(Kind::Way, *from)?, f(Kind::Way, *to)?);
                }
                for r in &mut edit.kept {
                    r.id = f(r.kind, r.id)?;
                }
                for (r, before, after) in &mut edit.changes {
                    r.id = f(r.kind, r.id)?;
                    for e in [before, after].into_iter().flatten() {
                        remap(e, &mut f)?;
                    }
                }
            }
        }
        store.gone = self.gone.into_iter().collect();
        store.returned = self.returned.into_iter().collect();
        // A node that loaded before you pressed Restore is on the server.
        let loaded: Vec<Id> = store.gone.keys().filter(|id| store.base.nodes.contains_key(id)).copied().collect();
        store.back_on_server(loaded);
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

type Digest = [u8; 32];

/// What the file at `path` holds, to tell whether it has been written since.
fn digest(path: &Path) -> Option<Digest> {
    use sha2::{Digest as _, Sha256};
    Some(Sha256::digest(std::fs::read(path).ok()?).into())
}

/// A second name beside `path`, for a copy of Brisk that finds another's
/// file there. No later run uses it again.
fn spare_path(path: &Path) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    path.with_file_name(format!("{stem}.other-copy-{}-{}.json", crate::datefmt::now(), std::process::id()))
}

/// Waits until `deadline` for the answer to the upload under way (of data
/// generation `gen`), on quitting: the server may well finish it, and its
/// edits mustn't be offered again. Returns how it went, or `None` if no
/// answer came.
pub(super) fn wait_for_upload(rx: &std::sync::mpsc::Receiver<Msg>, gen: u64, deadline: Instant) -> Option<Result<(), String>> {
    while let Ok(m) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match m {
            Msg::Uploaded { gen: g, result } if g == gen => return Some(result.map(drop)),
            Msg::BackendSaved { gen: g, result } if g == gen => return Some(result.map(drop)),
            // The server had newer copies, so nothing was sent.
            Msg::Remote { gen: g, .. } if g == gen => return Some(Err("the server had newer copies, so nothing was sent".into())),
            _ => {}
        }
    }
    None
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

/// What is kept while an upload is under way: Brisk may not last to hear
/// how it went.
pub(super) fn unanswered() -> String {
    format!("Brisk closed before the server had answered the last upload. {MAYBE_SAVED}: check the map before you upload them again.")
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
    /// The file as this copy last wrote or restored it: another copy of
    /// Brisk may have written it since.
    mine: Option<Digest>,
    /// The file as it was when `offer` was read.
    offered: Option<Digest>,
    /// Where this copy's edits are while the file is another copy's.
    spare: Option<PathBuf>,
    /// Why the last Restore failed, shown in the offer.
    restore_error: Option<String>,
    /// Why the edits may be on the server already, kept in the file.
    maybe_saved: Option<String>,
    /// Whether an upload is under way, and whether it was at the last write.
    under_way: bool,
    written_under_way: bool,
}

impl KeptEdits {
    pub(super) fn new(on: bool) -> Self {
        KeptEdits { on, server: None, path: None, offer: None, seen: None, changed_at: Instant::now(), done: None, mine: None, offered: None, spare: None, restore_error: None, maybe_saved: None, under_way: false, written_under_way: false }
    }

    /// Whether the file at the usual name is as this copy left it.
    fn owns(&self, path: &Path) -> bool {
        self.mine.is_some() && digest(path) == self.mine
    }

    /// Removes this copy's files. False if one couldn't be removed.
    fn remove_mine(&mut self) -> bool {
        let mut gone = true;
        if let Some(p) = self.path.as_deref().filter(|p| self.owns(p)) {
            if remove(p) {
                self.mine = None;
            } else {
                gone = false;
            }
        }
        if let Some(p) = &self.spare {
            if remove(p) {
                self.spare = None;
            } else {
                gone = false;
            }
        }
        gone
    }

    /// The edits are on the server now: the file goes at once, so a quit
    /// before the next look can't leave them to be offered (and created)
    /// again. If it can't be removed, the next look tries again.
    pub(super) fn uploaded(&mut self) {
        self.remove_mine();
        self.maybe_saved = None;
        self.under_way = false;
        self.seen = None;
        self.done = None;
    }

    /// An upload of the edits in `store` failed. Only a failure that may
    /// have saved them is kept: any other leaves an earlier such warning as
    /// true as it was.
    pub(super) fn upload_failed(&mut self, why: &str, store: &mut Store) {
        if why.contains(MAYBE_SAVED) {
            // Nothing is edited during an upload: these are what was sent.
            store.undo.iter_mut().for_each(|e| e.sent = true);
            self.maybe_saved = Some(format!("The last upload failed: {why}"));
            self.done = None;
        }
    }

    /// Writes or removes the file once the edits have settled, or at once
    /// when Brisk is `closing`.
    fn save(&mut self, store: &Store, server: &Server, ids: Option<&dyn ExternalIds>, now: Instant, closing: bool) -> Saved {
        let mut out = Saved::default();
        // Nothing is written over while the last run's edits are on offer.
        let Some(path) = self.path.clone().filter(|_| self.offer.is_none()) else { return out };
        // The warning is about the marked steps: once a new edit or a merge
        // has dropped the last of them, it goes.
        if !store.undo.iter().chain(&store.redo).any(|e| e.sent) {
            self.maybe_saved = None;
        }
        // Only edits count, not data loading in: that would restart the wait
        // for as long as the map loads.
        let key = (store.edits, store.undo.len(), store.redo.len());
        if self.seen != Some(key) {
            self.seen = Some(key);
            self.changed_at = now;
        }
        // Closing looks again even when nothing changed: the file may be
        // gone, or another copy's. An upload starting or ending changes what
        // the file says, so that can't wait either.
        if !closing && self.under_way == self.written_under_way {
            if self.done == Some(key) {
                return out;
            }
            if now.saturating_duration_since(self.changed_at) < SETTLE {
                out.again = Some(SETTLE);
                return out;
            }
        }
        self.written_under_way = self.under_way;
        let ok = if store.has_changes() {
            let mut f = EditsFile::from_store(store, server, ids, crate::datefmt::now());
            f.maybe_saved = self.maybe_saved.clone();
            // Brisk may not last to hear how the upload went. Its advice
            // covers an earlier upload's too.
            if self.under_way {
                f.maybe_saved = Some(unanswered());
                f.undo.iter_mut().for_each(|e| e.sent = true);
            }
            // Another copy's file is left as it is.
            let shared = !path.exists() || self.owns(&path);
            let to = match &self.spare {
                _ if shared => path.clone(),
                Some(p) => p.clone(),
                None => spare_path(&path),
            };
            match write(&to, &f) {
                Ok(()) if shared => {
                    self.mine = digest(&to);
                    // The usual name is free again: one file is enough.
                    if let Some(p) = self.spare.take() {
                        remove(&p);
                    }
                    true
                }
                Ok(()) => {
                    if self.spare.is_none() {
                        out.moved = Some(to.clone());
                    }
                    self.spare = Some(to);
                    true
                }
                Err(e) => {
                    eprintln!("couldn't save unsaved edits: {e}");
                    false
                }
            }
        } else {
            self.remove_mine()
        };
        if ok {
            self.done = Some(key);
        } else {
            // Not marked done: tried again after a while (the disk may have
            // been full), and again on quit.
            self.done = None;
            self.changed_at = now + RETRY.saturating_sub(SETTLE);
            out.again = Some(RETRY);
        }
        out
    }
}

/// What [`KeptEdits::save`] asks of the app.
#[derive(Default)]
struct Saved {
    /// When to look again.
    again: Option<std::time::Duration>,
    /// Another copy of Brisk has the usual file: where the edits went,
    /// the first time.
    moved: Option<PathBuf>,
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
            self.kept.remove_mine();
            let server = self.server_info();
            let path = if !server.supports(crate::osm::backend::Feature::EditTools) { None } else { crate::config_file(&file_name(server)) };
            // Kept for you to recover, not removed below as "no edits".
            let aside = path.as_deref().and_then(set_aside_unreadable);
            let offered = path.as_deref().and_then(digest);
            let offer = path.as_deref().and_then(|p| read(p, server));
            if let Some(to) = aside {
                self.status = format!("Unsaved edits from another version of Brisk couldn't be read: kept in {}", to.display());
            }
            self.kept = KeptEdits { server: Some(self.server), path, offer, offered, ..KeptEdits::new(true) };
        }
        if self.kept.offer.is_some() {
            self.restore_offer(ctx);
            return;
        }
        if let Some(again) = self.write_kept(false) {
            ctx.request_repaint_after(again);
        }
    }

    /// An upload or a plugin's save has started: the file says so at once.
    pub(super) fn upload_started(&mut self) {
        self.uploading = true;
        self.write_kept(false);
    }

    /// Writes or removes the file (see [`KeptEdits::save`]). It needs no
    /// frame, as Quit runs none. Returns when to look again.
    pub(super) fn write_kept(&mut self, closing: bool) -> Option<std::time::Duration> {
        // A server picked this frame isn't the one the file belongs to yet.
        if self.kept.server != Some(self.server) {
            return None;
        }
        self.kept.under_way = self.uploading;
        let store = self.original.as_ref().unwrap_or(&self.store);
        let ids = self.api.backend.as_ref().and_then(|c| c.external_ids());
        let server = self.server_info().clone();
        let saved = self.kept.save(store, &server, ids.as_deref(), Instant::now(), closing);
        if let Some(to) = saved.moved {
            self.status = format!("Another copy of Brisk has unsaved edits on this server: yours are kept in {}", to.display());
            // Closing shows no status line.
            eprintln!("{}", self.status);
        }
        saved.again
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
            if let Some(text) = &f.maybe_saved {
                ui.add_space(6.0);
                ui.colored_label(ui.visuals().warn_fg_color, text);
            }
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
                self.status = "Your last session's edits are kept on disk and will be offered again next time".into();
            }
            Some(Choice::Discard) => {
                self.kept.offer = None;
                // Not if another copy has written there since the offer.
                if let Some(p) = self.kept.path.as_deref().filter(|p| digest(p) == self.kept.offered) {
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
            self.swap_store(real);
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
                self.kept.mine = self.kept.offered;
                // Still said if these edits are offered once more.
                self.kept.maybe_saved = f.maybe_saved;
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

#[cfg(test)]
mod exit_tests {
    use super::*;
    use crate::osm::model::Node;
    use std::time::Duration;

    fn server() -> Server {
        Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() }
    }

    fn node(id: Id) -> Graph {
        let mut g = Graph::default();
        g.nodes.insert(id, Node { id, version: 1, lon: id as f64 * 0.001, lat: 0.0, tags: Tags::new() });
        g
    }

    fn loaded() -> Store {
        let mut s = Store::new();
        s.merge_loaded(node(1));
        s
    }

    fn path(tag: &str) -> PathBuf {
        crate::test_support::scratch_dir(tag).join("edits.json")
    }

    fn kept(path: &Path) -> KeptEdits {
        KeptEdits { path: Some(path.into()), ..KeptEdits::new(true) }
    }

    fn save(k: &mut KeptEdits, s: &Store, now: Instant, closing: bool) -> Saved {
        k.save(s, &server(), None, now, closing)
    }

    fn moved(dx: f64) -> Store {
        let mut s = loaded();
        s.move_node(1, dx, 0.0);
        s
    }

    fn lon(path: &Path) -> f64 {
        let mut s = Store::new();
        on_disk(path).unwrap().restore_into(&mut s, None).unwrap();
        s.cur.nodes[&1].lon
    }

    fn on_disk(path: &Path) -> Option<EditsFile> {
        read(path, &server())
    }

    #[test]
    fn closing_writes_an_edit_that_has_not_settled() {
        let path = path("exit-now");
        let mut k = kept(&path);
        let mut s = loaded();
        s.move_node(1, 0.5, 0.0);
        save(&mut k, &s, Instant::now(), true);
        assert_eq!(on_disk(&path).unwrap().undo.len(), 1);
    }

    #[test]
    fn tiles_that_keep_loading_do_not_hold_up_the_write() {
        let path = path("exit-tiles");
        let mut k = kept(&path);
        let mut s = loaded();
        s.move_node(1, 0.5, 0.0);
        let start = Instant::now();
        for i in 0..7 {
            s.merge_loaded(node(100 + i));
            save(&mut k, &s, start + Duration::from_millis(500 * i as u64), false);
        }
        assert!(on_disk(&path).is_some());
    }

    #[test]
    fn an_upload_removes_the_file_at_once() {
        let path = path("exit-upload");
        let mut k = kept(&path);
        let mut s = moved(0.5);
        save(&mut k, &s, Instant::now(), true);
        assert!(path.exists());
        s.clear();
        k.uploaded();
        assert!(!path.exists());
    }

    #[test]
    fn undoing_everything_removes_the_file() {
        let path = path("exit-undo");
        let mut k = kept(&path);
        let mut s = moved(0.5);
        save(&mut k, &s, Instant::now(), true);
        s.undo();
        save(&mut k, &s, Instant::now(), true);
        assert!(!path.exists());
    }

    #[test]
    fn a_copy_with_no_edits_leaves_anothers_file_alone() {
        let path = path("exit-two");
        let (mut one, mut two) = (kept(&path), kept(&path));
        save(&mut one, &moved(0.5), Instant::now(), true);
        save(&mut two, &loaded(), Instant::now(), false);
        save(&mut two, &loaded(), Instant::now() + SETTLE, false);
        save(&mut two, &loaded(), Instant::now(), true);
        two.uploaded();
        assert_eq!(lon(&path), 0.5);
    }

    #[test]
    fn closing_writes_again_if_the_file_has_gone() {
        let path = path("exit-gone");
        let mut k = kept(&path);
        let s = moved(0.5);
        save(&mut k, &s, Instant::now(), true);
        std::fs::remove_file(&path).unwrap();
        save(&mut k, &s, Instant::now(), true);
        assert_eq!(lon(&path), 0.5);
    }

    #[test]
    fn two_copies_with_edits_keep_both() {
        let path = path("exit-both");
        let (mut one, mut two) = (kept(&path), kept(&path));
        let first = moved(0.5);
        let mut second = moved(0.7);
        save(&mut one, &first, Instant::now(), true);
        let spare = save(&mut two, &second, Instant::now(), true).moved.expect("told where");
        assert_eq!((lon(&path), lon(&spare)), (0.5, 0.7));
        // Said once, and written to the same file from then on.
        second.move_node(1, 0.8, 0.0);
        assert!(save(&mut two, &second, Instant::now(), true).moved.is_none());
        save(&mut one, &first, Instant::now(), true);
        assert_eq!((lon(&path), lon(&spare)), (0.5, 0.8));
        // The first copy uploads: the second takes the usual name.
        one.uploaded();
        save(&mut two, &second, Instant::now(), true);
        assert_eq!(lon(&path), 0.8);
        assert!(!spare.exists());
    }
}

#[cfg(test)]
mod exit_upload_tests {
    use super::*;
    use std::sync::mpsc::channel;
    use std::time::Duration;

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn uploaded(gen: u64, ok: bool) -> Msg {
        Msg::Uploaded { gen, result: if ok { Ok((1, 1, Vec::new())) } else { Err("no".into()) } }
    }

    fn answer(msgs: Vec<Msg>) -> bool {
        let (tx, rx) = channel();
        msgs.into_iter().for_each(|m| tx.send(m).unwrap());
        matches!(wait_for_upload(&rx, 2, soon()), Some(Ok(())))
    }

    #[test]
    fn only_our_successful_answer_counts_as_saved() {
        assert!(answer(vec![uploaded(2, true)]));
        assert!(answer(vec![Msg::BackendSaved { gen: 2, result: Ok(("1".into(), "done".into())) }]));
        assert!(!answer(vec![uploaded(2, false)]));
        assert!(!answer(vec![Msg::BackendSaved { gen: 2, result: Err("no".into()) }]));
        // An older upload's answer, then ours.
        assert!(answer(vec![uploaded(1, false), uploaded(2, true)]));
        assert!(!answer(vec![uploaded(1, true), uploaded(2, false)]));
        // Newer copies on the server: nothing was sent.
        assert!(!answer(vec![Msg::Remote { gen: 2, remote: Vec::new(), nodes: Graph::default(), gone: Vec::new() }]));
    }

    #[test]
    fn no_answer_is_not_saved() {
        let (tx, rx) = channel();
        assert!(wait_for_upload(&rx, 2, Instant::now() + Duration::from_millis(20)).is_none());
        drop(tx);
        assert!(wait_for_upload(&rx, 2, soon()).is_none());
    }
}

#[cfg(test)]
mod maybe_saved_tests {
    use super::*;
    use std::time::Duration;

    const LOST: &str = "no reply. The edits may already be saved in changeset 42: check it before uploading again";
    const PLAIN: &str = "could not check the server: offline";

    fn path(tag: &str) -> PathBuf {
        crate::test_support::scratch_dir(tag).join("edits.json")
    }

    /// An app with one unsaved edit, kept at `path`.
    fn app(path: &Path) -> App {
        let mut app = super::super::test_app();
        app.kept = KeptEdits { server: Some(app.server), path: Some(path.into()), ..KeptEdits::new(true) };
        app.store.add_node(-0.1, 51.5, Tags::new());
        app.write_kept(true);
        app
    }

    fn text(app: &App, path: &Path) -> Option<String> {
        read(path, app.server_info()).expect("kept edits").maybe_saved
    }

    fn failed(app: &App, why: &str) -> Msg {
        Msg::Uploaded { gen: app.gen, result: Err(why.into()) }
    }

    fn remote(app: &App) -> Msg {
        Msg::Remote { gen: app.gen, remote: Vec::new(), nodes: Graph::default(), gone: Vec::new() }
    }

    /// `msg` arrives, and the frame looks at the edits (not closing).
    fn arrives(app: &mut App, msg: Msg) {
        app.tx.send(msg).unwrap();
        app.poll_messages();
        app.write_kept(false);
    }

    fn quit(app: &mut App, msg: Option<Msg>) {
        app.write_kept(true);
        if let Some(m) = msg {
            app.tx.send(m).unwrap();
        }
        app.finish_sending(Instant::now() + Duration::from_millis(50));
    }

    #[test]
    fn a_file_written_during_an_upload_says_so_until_it_is_answered() {
        let path = path("maybe-under-way");
        let mut app = app(&path);
        for end in [failed(&app, PLAIN), remote(&app)] {
            app.upload_started();
            assert_eq!(text(&app, &path), Some(unanswered()));
            assert!(unanswered().contains(MAYBE_SAVED));
            arrives(&mut app, end);
            assert_eq!(text(&app, &path), None);
        }
        app.upload_started();
        let ok = Msg::Uploaded { gen: app.gen, result: Ok((1, 1, Vec::new())) };
        app.tx.send(ok).unwrap();
        app.finish_sending(Instant::now() + Duration::from_secs(5));
        assert!(!path.exists());
    }

    #[test]
    fn a_warning_stays_until_a_success() {
        let path = path("maybe-stays");
        let mut first = app(&path);
        first.upload_started();
        let answer = failed(&first, LOST);
        arrives(&mut first, answer);
        // The frame after a failure has nothing to wait for.
        first.write_kept(true);
        let warned = Some(format!("The last upload failed: {LOST}"));
        assert_eq!(text(&first, &path), warned);
        first.upload_started();
        assert_eq!(text(&first, &path), Some(unanswered()));
        let answer = failed(&first, PLAIN);
        arrives(&mut first, answer);
        assert_eq!(text(&first, &path), warned);

        // Through a restore in a later run.
        let mut next = super::super::test_app();
        let offer = read(&path, next.server_info()).unwrap();
        next.kept = KeptEdits { server: Some(next.server), path: Some(path.clone()), offered: digest(&path), offer: Some(offer), ..KeptEdits::new(true) };
        next.restore_kept();
        next.store.add_node(-0.1, 51.5001, Tags::new());
        next.write_kept(true);
        assert_eq!(read(&path, next.server_info()).unwrap().undo.len(), 2);
        assert_eq!(text(&next, &path), warned);

        next.kept.uploaded();
        next.write_kept(true);
        assert_eq!(text(&next, &path), None);
    }

    #[test]
    fn a_quit_without_an_answer_leaves_the_warning() {
        let path = path("maybe-quit-silent");
        let mut app = app(&path);
        app.upload_started();
        quit(&mut app, None);
        assert_eq!(text(&app, &path), Some(unanswered()));
    }

    #[test]
    fn a_quit_that_is_answered_keeps_only_a_warning() {
        for (i, (why, kept)) in [(Some(PLAIN), None), (None, None), (Some(LOST), Some(format!("The last upload failed: {LOST}")))].into_iter().enumerate() {
            let path = path(&format!("maybe-quit-{i}"));
            let mut app = app(&path);
            app.upload_started();
            let msg = why.map_or_else(|| remote(&app), |w| failed(&app, w));
            quit(&mut app, Some(msg));
            assert_eq!(text(&app, &path), kept, "{i}");
        }
    }

    #[test]
    fn a_file_without_it_loads_and_is_written_without_it() {
        let path = path("maybe-old");
        let app = app(&path);
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(!json.contains("maybe_saved"));
        assert_eq!(text(&app, &path), None);
    }
}

#[cfg(test)]
mod swap_revision_tests {
    use super::*;
    use crate::osm::model::Node;

    #[test]
    fn restoring_while_the_original_shows_repeats_no_revision() {
        let mut app = crate::app::test_app();
        let mut g = Graph::default();
        g.nodes.insert(1, Node { id: 1, version: 1, lon: -0.1, lat: 51.5, tags: Tags::new() });
        app.store.merge_loaded(g);
        app.store.move_node(1, -0.1001, 51.5);
        app.toggle_original();
        let shown = app.store.revision;
        // A file the restore refuses: only the swap back changes the revision.
        app.kept.offer = Some(EditsFile::from_store(&app.store, &app.server_info().clone(), None, 100));
        app.restore_kept();
        assert!(!app.showing_original() && app.kept.offer.is_some());
        assert!(app.store.revision > shown);
    }
}

#[cfg(test)]
mod warning_lifetime_tests {
    use super::*;
    use crate::app::held_input::panel_harness::Window;
    use crate::osm::model::Node;

    const LOST: &str = "no reply. The edits may already be saved in changeset 42: check it before uploading again";

    fn path(tag: &str) -> PathBuf {
        crate::test_support::scratch_dir(tag).join("edits.json")
    }

    fn keep_at(app: &mut App, path: &Path) {
        app.kept = KeptEdits { server: Some(app.server), path: Some(path.into()), ..KeptEdits::new(true) };
    }

    fn add(app: &mut App, lat: f64) {
        app.store.add_node(-0.1, lat, Tags::new());
    }

    /// The upload of what is there fails in a way that may have saved it.
    fn fail(app: &mut App) {
        app.upload_started();
        app.tx.send(Msg::Uploaded { gen: app.gen, result: Err(LOST.into()) }).unwrap();
        app.poll_messages();
        app.write_kept(false);
    }

    fn warned(app: &mut App, path: &Path) -> bool {
        app.write_kept(true);
        read(path, app.server_info()).expect("kept edits").maybe_saved.is_some()
    }

    /// A window with two unsaved edits whose upload failed.
    fn failed(path: &Path) -> Window {
        let mut app = super::super::test_app();
        keep_at(&mut app, path);
        add(&mut app, 51.5);
        add(&mut app, 51.5001);
        fail(&mut app);
        assert!(warned(&mut app, path));
        Window::new(app)
    }

    fn clear(w: &mut Window) {
        for button in ["✖ Clear", "Clear edits"] {
            let p = w.at(button, 0);
            w.click(p);
        }
        assert!(w.app.store.undo.is_empty() && !w.app.store.redo.is_empty());
    }

    #[test]
    fn redo_after_clear_brings_the_warning_back() {
        let path = path("warning-redo");
        let mut w = failed(&path);
        clear(&mut w);
        w.app.write_kept(true);
        assert!(!path.exists());
        w.app.store.redo();
        assert!(warned(&mut w.app, &path));
    }

    #[test]
    fn a_new_edit_after_clear_has_no_warning() {
        for looked in [false, true] {
            let path = path(&format!("warning-clear-{looked}"));
            let mut w = failed(&path);
            clear(&mut w);
            if looked {
                w.app.write_kept(false);
            }
            add(&mut w.app, 51.5002);
            assert!(!warned(&mut w.app, &path), "looked in between: {looked}");
        }
    }

    #[test]
    fn a_new_edit_after_undoing_everything_has_no_warning() {
        let path = path("warning-undone");
        let mut app = failed(&path).app;
        app.store.undo();
        app.store.undo();
        add(&mut app, 51.5002);
        assert!(!warned(&mut app, &path));
    }

    #[test]
    fn a_new_edit_after_undoing_some_keeps_the_warning() {
        let path = path("warning-part");
        let mut app = failed(&path).app;
        app.store.undo();
        add(&mut app, 51.5002);
        assert!(warned(&mut app, &path));
    }

    #[test]
    fn a_merge_that_leaves_nothing_to_save_drops_the_warning() {
        // The server's copy is as you have it, or differs and you take it.
        for theirs_lat in [51.501, 51.502] {
            let path = path(&format!("warning-merge-{}", theirs_lat > 51.5015));
            let mut app = super::super::test_app();
            keep_at(&mut app, &path);
            let node = |version, lat| Node { id: 7, version, lon: -0.1, lat, tags: Tags::new() };
            let mut g = Graph::default();
            g.nodes.insert(7, node(1, 51.5));
            app.store.merge_loaded(g);
            app.store.move_node(7, -0.1, 51.501);
            fail(&mut app);
            let remote = vec![(ERef::node(7), Some(Entity::Node(node(2, theirs_lat))))];
            app.upload_started();
            app.tx.send(Msg::Remote { gen: app.gen, remote, nodes: Graph::default(), gone: Vec::new() }).unwrap();
            app.poll_messages();
            app.write_kept(false);
            if !app.conflicts.is_empty() {
                app.resolve_conflict(0, false);
                app.write_kept(false);
            }
            assert!(!app.store.has_changes());
            add(&mut app, 51.5002);
            assert!(!warned(&mut app, &path), "theirs at {theirs_lat}");
        }
    }
}

#[cfg(test)]
mod joined_ways_tests {
    use super::*;
    use crate::osm::model::{Node, Way};

    #[test]
    fn a_join_is_still_known_after_a_restart() {
        let mut g = Graph::default();
        for id in 1..=3 {
            g.put(Entity::Node(Node { id, version: 1, lon: id as f64 * 0.001, lat: 0.0, tags: Tags::new() }));
        }
        for (id, nodes) in [(10, vec![1, 2]), (11, vec![2, 3])] {
            g.put(Entity::Way(Way { id, version: 1, nodes, tags: Tags::new() }));
        }
        let mut s = Store::new();
        s.merge_loaded(g);
        s.join(&[10, 11]).unwrap();
        let server = Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
        let text = serde_json::to_string(&EditsFile::from_store(&s, &server, None, 0)).unwrap();
        let mut back = Store::new();
        serde_json::from_str::<EditsFile>(&text).unwrap().restore_into(&mut back, None).unwrap();
        assert_eq!(back.undo.last().unwrap().joined, [(11, 10)]);
        // A file from before joins were recorded.
        let old = text.replace(r#","joined":[[11,10]]"#, "");
        assert_ne!(old, text);
        let mut back = Store::new();
        serde_json::from_str::<EditsFile>(&old).unwrap().restore_into(&mut back, None).unwrap();
        assert!(back.undo.last().unwrap().joined.is_empty());
    }
}

#[cfg(test)]
mod sent_marks_tests {
    use super::*;
    use crate::osm::model::{Node, Way};

    const LOST: &str = "no reply. The edits may already be saved in changeset 42: check it before uploading again";

    fn node(id: Id, version: u32, lon: f64, lat: f64) -> Node {
        Node { id, version, lon, lat, tags: Tags::new() }
    }

    /// An app that has loaded `nodes` and `ways`, keeping its edits at a
    /// path of its own.
    fn app(tag: &str, nodes: impl IntoIterator<Item = Node>, ways: impl IntoIterator<Item = Way>) -> (App, PathBuf) {
        let path = crate::test_support::scratch_dir(tag).join("edits.json");
        let mut app = super::super::test_app();
        app.kept = KeptEdits { server: Some(app.server), path: Some(path.clone()), ..KeptEdits::new(true) };
        let mut g = Graph::default();
        nodes.into_iter().for_each(|n| g.put(Entity::Node(n)));
        ways.into_iter().for_each(|w| g.put(Entity::Way(w)));
        app.store.merge_loaded(g);
        (app, path)
    }

    /// An app with node 7 loaded.
    fn with_node_7(tag: &str) -> (App, PathBuf) {
        app(tag, [node(7, 1, -0.1, 51.5)], [])
    }

    /// `msg` answers an upload, and the frame looks at the edits.
    fn answer(app: &mut App, msg: Msg) {
        app.upload_started();
        app.tx.send(msg).unwrap();
        app.poll_messages();
        app.write_kept(false);
    }

    /// The upload's reply is lost.
    fn lose_reply(app: &mut App) {
        answer(app, Msg::Uploaded { gen: app.gen, result: Err(LOST.into()) });
    }

    /// Save finds that the server has `theirs` for node 7.
    fn server_has(app: &mut App, theirs: Option<Node>) {
        let remote = vec![(ERef::node(7), theirs.map(Entity::Node))];
        answer(app, Msg::Remote { gen: app.gen, remote, nodes: Graph::default(), gone: Vec::new() });
    }

    fn warned(app: &mut App, path: &Path) -> bool {
        app.write_kept(true);
        read(path, app.server_info()).expect("kept edits").maybe_saved.is_some()
    }

    fn marks(steps: &[Edit]) -> Vec<bool> {
        steps.iter().map(|e| e.sent).collect()
    }

    /// An edit from the lost upload is in redo when a merge finds the rest on
    /// the server: it may have been saved too.
    #[test]
    fn redo_after_a_merge_that_found_the_rest_keeps_the_warning() {
        let (mut app, path) = with_node_7("merge-redo");
        app.store.move_node(7, -0.1, 51.501);
        app.store.add_node(-0.1, 51.6, Tags::new());
        lose_reply(&mut app);
        app.store.undo();
        assert!(warned(&mut app, &path));
        server_has(&mut app, Some(node(7, 2, -0.1, 51.501)));
        assert!(app.conflicts.is_empty() && !app.store.has_changes());
        assert_eq!(app.store.redo.len(), 1);
        app.store.redo();
        assert!(warned(&mut app, &path), "the point was in the lost upload");
    }

    /// A turn refused after splitting puts redo back, marks and all.
    #[test]
    fn a_refused_turn_leaves_the_warning_with_the_edits_in_redo() {
        let nodes = [(1, 0.0, 0.0), (2, -0.001, 0.0), (3, 0.0, 0.001), (4, 0.001, 0.0)].map(|(id, lon, lat)| node(id, 1, lon, lat));
        let tags = [("highway", "primary"), ("oneway", "yes")].into_iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let (mut app, path) = app("refused-turn", nodes, [Way { id: 2, version: 1, nodes: vec![2, 1, 3, 1, 4, 1], tags }]);
        app.store.add_node(1.0, 1.0, Tags::new());
        lose_reply(&mut app);
        assert!(warned(&mut app, &path));
        app.store.undo();
        app.write_kept(false);
        let legs = crate::turns::legs(&app.store, 1, 30.0);
        let leg = |n: Id| legs.iter().find(|l| l.neighbour == n).unwrap().clone();
        assert!(crate::turns::cycle(&mut app.store, 1, &leg(2), &leg(3)).is_err());
        assert_eq!((app.store.undo.len(), app.store.redo.len()), (0, 1));
        app.store.redo();
        assert!(warned(&mut app, &path), "the same edits as before");
    }

    /// A merge takes the sent step out of the history: what is left was
    /// never sent.
    #[test]
    fn a_new_edit_left_alone_by_a_merge_has_no_warning() {
        let (mut app, path) = with_node_7("merged-delete");
        app.store.delete(ERef::node(7));
        lose_reply(&mut app);
        app.store.add_node(-0.1, 51.6, Tags::new());
        server_has(&mut app, None);
        assert!(app.conflicts.is_empty());
        assert_eq!((app.store.undo.len(), app.store.redo.len()), (1, 0));
        assert_eq!(app.store.undo[0].changes.len(), 1);
        assert!(!warned(&mut app, &path), "only the new point is left, never sent");
    }

    /// Each step is judged on its own: the sent move is on the server, though
    /// a later point is still to be saved.
    #[test]
    fn a_step_found_on_the_server_loses_its_mark_beside_unsaved_ones() {
        let (mut app, path) = with_node_7("found-step");
        app.store.move_node(7, -0.1, 51.501);
        lose_reply(&mut app);
        app.store.add_node(-0.1, 51.6, Tags::new());
        server_has(&mut app, Some(node(7, 2, -0.1, 51.501)));
        assert!(app.store.has_changes());
        assert_eq!(marks(&app.store.undo), [false, false]);
        assert!(!warned(&mut app, &path));
    }

    /// The server has the sent move, and you have moved the point on. With
    /// the second move undone, the choice finds the first one there.
    #[test]
    fn undoing_a_later_move_lets_the_choice_find_the_sent_one() {
        for keep_mine in [true, false] {
            let (mut app, path) = with_node_7(&format!("found-under-{keep_mine}"));
            app.store.move_node(7, -0.1, 51.501);
            lose_reply(&mut app);
            app.store.move_node(7, -0.1, 51.502);
            server_has(&mut app, Some(node(7, 2, -0.1, 51.501)));
            assert_eq!(app.conflicts.len(), 1);
            assert_eq!(marks(&app.store.undo), [true, false], "still differs");
            app.store.undo();
            app.after_history();
            app.resolve_conflict(0, keep_mine);
            assert_eq!(marks(&app.store.undo), [false]);
            app.store.add_node(-0.1, 51.6, Tags::new());
            assert!(!warned(&mut app, &path), "keep mine: {keep_mine}");
        }
    }

    /// Nodes 1 to 3 loaded, the first two on way 10.
    fn with_way(tag: &str) -> (App, PathBuf) {
        let nodes = (1..=3).map(|id| node(id, 1, id as f64 * 0.001, 51.5));
        app(tag, nodes, [Way { id: 10, version: 1, nodes: vec![1, 2], tags: Tags::new() }])
    }

    /// The point went up in the lost upload; you delete your copy, an
    /// unrelated merge follows, and you undo the deletion.
    #[test]
    fn a_sent_point_you_deleted_is_not_found_on_the_server() {
        let (mut app, path) = with_way("created-deleted");
        let p = app.store.add_node(0.01, 51.6, Tags::new());
        lose_reply(&mut app);
        app.store.delete(ERef::node(p));
        app.store.move_node(3, 0.003, 51.501);
        // Somebody else tagged node 3.
        let mut theirs = node(3, 2, 0.003, 51.5);
        theirs.tags.insert("name".into(), "x".into());
        let remote = vec![(ERef::node(3), Some(Entity::Node(theirs)))];
        let gen = app.gen;
        answer(&mut app, Msg::Remote { gen, remote, nodes: Graph::default(), gone: Vec::new() });
        assert!(app.conflicts.is_empty());
        app.store.undo();
        app.store.undo();
        assert_eq!(app.store.diff().len(), 1, "the point is to be created again");
        assert!(warned(&mut app, &path), "the point was in the lost upload, and nothing has looked for it");
    }

    /// The vertex went up in the lost upload, so your own upload is the
    /// newer copy; you take it, then undo that.
    #[test]
    fn undoing_use_theirs_after_a_lost_upload_warns_again() {
        let (mut app, path) = with_way("created-theirs");
        let v = app.store.insert_node(10, 1, 0.0015, 51.5003).unwrap();
        lose_reply(&mut app);
        assert!(warned(&mut app, &path));
        let mut nodes = Graph::default();
        for n in [node(1, 1, 0.001, 51.5), node(900, 1, 0.0015, 51.5003), node(2, 1, 0.002, 51.5)] {
            nodes.put(Entity::Node(n));
        }
        let theirs = Way { id: 10, version: 2, nodes: vec![1, 900, 2], tags: Tags::new() };
        let remote = vec![(ERef::way(10), Some(Entity::Way(theirs)))];
        let gen = app.gen;
        answer(&mut app, Msg::Remote { gen, remote, nodes, gone: Vec::new() });
        assert_eq!(app.conflicts.len(), 1);
        app.resolve_conflict(0, false);
        app.store.undo();
        assert!(app.store.diff().iter().any(|c| c.entity.eref() == ERef::node(v)), "the vertex is to be created again");
        assert!(warned(&mut app, &path), "the vertex was in the lost upload");
    }

    /// The first changeset was looked at and is empty, so you upload again,
    /// and Brisk closes before that upload is answered.
    #[test]
    fn a_second_upload_with_no_answer_is_said() {
        let (mut app, path) = with_way("second-unanswered");
        app.store.add_node(0.01, 51.6, Tags::new());
        lose_reply(&mut app);
        app.upload_started();
        app.write_kept(true);
        app.finish_sending(Instant::now());
        app.write_kept(true);
        let said = read(&path, app.server_info()).unwrap().maybe_saved;
        assert_eq!(said, Some(unanswered()));
    }
}
