//! Server kinds other than OpenStreetMap. A plugin supplies one
//! [`ServerBackend`] per `kind` string used in servers.json; a server whose
//! kind has no backend is a plain OSM API server.
//!
//! The backends are registered once, at start (see `crate::plugin::install`),
//! into a process-wide list: worker threads and the command line build
//! `Api`s and read servers.json too, and have no `App` to ask.

use super::api::Server;
use super::model::Graph;
use super::store::Store;
use anyhow::Result;
use std::sync::{Arc, OnceLock};

/// A save prepared on the UI thread, to run on a worker thread. Gives back
/// two pieces of text for the status line (a transaction id and its status).
pub type SaveJob = Box<dyn FnOnce() -> Result<(String, String), String> + Send>;

/// What the editor offers only where the server has it. A plain OSM server
/// has all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    /// The editing tools: the review list, the undo history list and the
    /// operations of the right-click menu. Off for a server that is only
    /// viewed.
    EditTools,
    /// The operations that only OpenStreetMap data takes (Square, Merge,
    /// Extract).
    OsmOps,
    /// Services that know OpenStreetMap data only: street-level photos,
    /// notes, Osmose, a feature's OSM history and the worldwide place search.
    OsmServices,
    /// The whole right-click menu: Disconnect at a vertex and Reverse as
    /// well (some editors offer fewer).
    FullMenu,
    /// Areas can be drawn (the Area tool, key 3).
    DrawAreas,
    /// The changeset comment is cut at the OSM API's 255 characters.
    CommentLimit,
}

/// One kind of server: what it can do and how to talk to it.
pub trait ServerBackend: Send + Sync {
    /// The `kind` string in servers.json this backend serves.
    fn kind(&self) -> &str;

    /// Opens a connection to `server` (no network traffic yet).
    fn connect(&self, server: &Server) -> Arc<dyn Connection>;

    /// Whether Brisk may save edits to `server`.
    fn can_upload(&self, _server: &Server) -> bool {
        false
    }

    /// The status line when a save to a server that can't take one is tried.
    fn read_only_message(&self, server: &Server) -> String {
        format!("{} is read-only: edits can't be saved.", server.name)
    }

    /// Whether `server` has `feature`. By default a server of a kind a
    /// plugin adds has the tools and areas and the comment limit, and none
    /// of the OSM-only things.
    fn supports(&self, _server: &Server, feature: Feature) -> bool {
        matches!(feature, Feature::EditTools | Feature::FullMenu | Feature::DrawAreas | Feature::CommentLimit)
    }

    /// Text for the Save pane's checkbox that has to be ticked before an
    /// upload to `server`, if it needs one (live OSM always does).
    fn save_confirm(&self, _server: &Server) -> Option<String> {
        None
    }

    /// A note for the Save pane when saving to `server` isn't possible.
    fn save_note(&self, _server: &Server) -> Option<String> {
        None
    }

    /// True if the server has no source field in a save, so the chosen
    /// sources are put at the end of the comment.
    fn sources_in_comment(&self, _server: &Server) -> bool {
        false
    }

    /// The status line after a save to `server` went through: the
    /// transaction id and its status text (maybe empty).
    fn saved_message(&self, server: &Server, id: &str, status: &str) -> String {
        let status = if status.is_empty() { String::new() } else { format!(", status {status}") };
        format!("Saved to {}: transaction {id}{status}. Reloading the map.", server.name)
    }

    /// Ids a relation may give the node with these tags when it couldn't
    /// place it (the node wasn't in the relation's tile), so the node can be
    /// found by them once loaded.
    fn node_aliases(&self, _tags: &super::model::Tags) -> Vec<super::model::Id> {
        Vec::new()
    }

    /// Servers to add to the list from servers.json, which is `existing`.
    /// Not asked in demo mode.
    fn extra_servers(&self, _existing: &[Server]) -> Vec<Server> {
        Vec::new()
    }
}

/// A server's own ids for what it hands out, when they aren't numbers and
/// differ from run to run: the editor keeps its own numbers for them and
/// saves unsaved edits with the server's ids, to map them back.
pub trait ExternalIds: Send + Sync {
    /// The key the ids are kept under in a saved-edits file.
    fn key(&self) -> &'static str;
    /// The server's id for an entity read from it.
    fn external(&self, kind: super::model::Kind, id: super::model::Id) -> Option<String>;
    /// The editor's id for the server's (the same one every time).
    fn internal(&self, kind: super::model::Kind, external: &str) -> super::model::Id;
}

/// A connection to one server of a non-OSM kind (held by `Api`). Called from
/// worker threads, so it may block.
pub trait Connection: Send + Sync {
    /// For a plugin to get back at its own connection type.
    fn as_any(&self) -> &dyn std::any::Any;

    /// Everything in a bbox (min_lon, min_lat, max_lon, max_lat).
    fn read_map(&self, bbox: (f64, f64, f64, f64)) -> Result<Graph>;

    /// A complete line saying who is signed in (or that the session works).
    fn whoami(&self) -> Result<String>;

    /// Why the OSM changeset calls (create, upload) don't work on this
    /// server, as an error message.
    fn changeset_refusal(&self) -> String;

    /// Gets ready for use (starts signing in, say), without waiting for it.
    /// Called when the server is opened.
    fn warm_up(&self) {}

    /// The next read must come from the server, not a cache.
    fn refresh(&self) {}

    /// Drops the cached sign-in, so the next call signs in again. Waits for
    /// any sign-in already running, so call it off the UI thread.
    fn forget_session(&self) {}

    /// The server's own ids, if it has them (see [`ExternalIds`]).
    fn external_ids(&self) -> Option<Arc<dyn ExternalIds>> {
        None
    }

    /// Builds the save request for the edits in `store`. `comment` already
    /// has the sources in it; `imagery` names what was used. The job it
    /// gives back does the sending.
    fn prepare_save(&self, _store: &Store, _comment: &str, _imagery: &[String]) -> Result<SaveJob> {
        anyhow::bail!("this server can't be saved to")
    }
}

static BACKENDS: OnceLock<Vec<Box<dyn ServerBackend>>> = OnceLock::new();

/// Registers the backends for the whole process. Only the first call
/// counts: later ones (several tests, say) are ignored.
pub fn register(list: Vec<Box<dyn ServerBackend>>) {
    let _ = BACKENDS.set(list);
}

fn all() -> &'static [Box<dyn ServerBackend>] {
    BACKENDS.get().map_or(&[], Vec::as_slice)
}

/// The backend for a `kind`, if a plugin supplies one.
pub fn backend_for(kind: Option<&str>) -> Option<&'static dyn ServerBackend> {
    let kind = kind?;
    all().iter().find(|b| b.kind() == kind).map(|b| &**b)
}

/// Servers the backends add to those in servers.json.
pub(crate) fn extra_servers(existing: &[Server]) -> Vec<Server> {
    all().iter().flat_map(|b| b.extra_servers(existing)).collect()
}

/// The aliases the backends know for a node with these tags.
pub(crate) fn node_aliases(tags: &super::model::Tags) -> Vec<super::model::Id> {
    all().iter().flat_map(|b| b.node_aliases(tags)).collect()
}
