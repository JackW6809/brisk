//! The OSM account and save flow: sign-in, whoami, uploading, a plugin
//! server's own save and merging remote changes after a conflict.

use super::*;

impl App {
    /// Opens the server's sign-in page in the browser and waits for it on a
    /// worker thread.
    pub(super) fn start_sign_in(&mut self, ctx: egui::Context) {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.signing_in = Some(cancel.clone());
        self.whoami = None;
        let index = self.server;
        let server = self.servers[index].clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = crate::osm::oauth::sign_in(&server, cancel.clone(), crate::osm::oauth::open_browser).and_then(|token| {
                let mut s = server.clone();
                s.token = Some(token.clone());
                let name = Api::new(s).whoami()?;
                Ok((token, name))
            });
            // Cancelled while the token exchange or who-am-I check ran.
            let result = if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                Err(anyhow::anyhow!("sign-in cancelled"))
            } else {
                result
            };
            let _ = tx.send(Msg::SignedIn { server: index, result: result.map_err(|e| e.to_string()) });
            crate::pacing::wake(&ctx);
        });
    }

    /// Asks the server who the token belongs to, on a worker thread.
    pub fn check_whoami(&mut self, ctx: egui::Context) {
        self.whoami_worker(ctx, false);
    }

    /// "Check session": drops the cached sign-in and checks again.
    /// Both happen on the worker thread, since dropping the sign-in may wait
    /// for a helper that is still running.
    pub fn recheck_session(&mut self, ctx: egui::Context) {
        self.whoami_worker(ctx, true);
    }

    pub(super) fn whoami_worker(&mut self, ctx: egui::Context, forget_session: bool) {
        self.whoami = Some("Checking sign-in…".into());
        let api = self.api.clone();
        let server = self.server;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if forget_session {
                if let Some(b) = &api.backend {
                    b.forget_session();
                }
            }
            // A plugin server answers with a whole sentence.
            let plugin_server = api.backend.is_some();
            let text = match api.whoami() {
                Ok(n) if plugin_server => n,
                Ok(n) => format!("Signed in as {n}"),
                Err(e) => format!("Sign-in not working: {e}"),
            };
            let _ = tx.send(Msg::WhoAmI { server, text });
            crate::pacing::wake(&ctx);
        });
    }

    /// Forgets the saved sign-in for the current server and asks the server
    /// to revoke it.
    pub(super) fn sign_out(&mut self) {
        let index = self.server;
        let server = self.servers[index].clone();
        if let Err(e) = crate::osm::oauth::store_token(&server.url, None) {
            self.status = format!("Could not forget the sign-in: {e}");
            return;
        }
        if let Some(token) = server.token.clone() {
            std::thread::spawn(move || crate::osm::oauth::revoke(&server, &token));
        }
        let s = &mut self.servers[index];
        s.token = None;
        s.token_from_brisk = false;
        self.api = Api::new(self.servers[index].clone());
        self.whoami = None;
        self.status = format!("Signed out of {}", self.servers[index].name);
    }

    /// Saves to a plugin server that takes saves, the way the plugin does
    /// it (one request, say).
    pub(super) fn start_plugin_save(&mut self, conn: std::sync::Arc<dyn crate::osm::backend::Connection>, ctx: egui::Context) {
        let server = self.server_info().clone();
        if !server.can_upload() {
            self.status = server.backend().map_or_else(|| format!("{} is read-only in Brisk.", server.name), |b| b.read_only_message(&server));
            return;
        }
        let comment = self.comment_with_sources();
        let mut imagery: Vec<String> = Vec::new();
        let name = self.tiles.sources[self.tiles.source].name.clone();
        if name != "None" {
            imagery.push(name);
        }
        imagery.extend(self.source_tag.split(';').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
        let job = match conn.prepare_save(&self.store, &comment, &imagery) {
            Ok(j) => j,
            Err(e) => {
                self.status = format!("Can't save: {e}");
                return;
            }
        };
        self.uploading = true;
        self.status = format!("Saving to {}…", server.name);
        let (tx, gen) = (self.tx.clone(), self.gen);
        std::thread::spawn(move || {
            let result = job();
            let _ = tx.send(Msg::BackendSaved { gen, result });
            crate::pacing::wake(&ctx);
        });
    }

    pub(super) fn start_upload(&mut self, ctx: egui::Context) {
        if let Some(lock) = self.save_block() {
            self.status = lock.upload;
            return;
        }
        if self.moving.is_some() {
            self.status = "Place or cancel the move (click, or Esc) before saving".into();
            return;
        }
        // The checks wait for the map to be still: run them now if they are
        // behind, so a save never goes out past an error they would find.
        if self.issues_rev != self.store.revision {
            self.run_checks();
            if self.save_issues.iter().any(|i| i.blocks_upload()) {
                self.status = "Fix the errors listed under Save before saving".into();
                return;
            }
        }
        if let Some(conn) = self.api.backend.clone() {
            return self.start_plugin_save(conn, ctx);
        }
        let diff = self.store.diff();
        let mut create = Vec::new();
        let mut modify = Vec::new();
        let mut delete = Vec::new();
        for c in diff {
            match c.kind {
                ChangeKind::Create => create.push(c.entity),
                ChangeKind::Modify => modify.push(c.entity),
                ChangeKind::Delete => delete.push(c.entity),
            }
        }
        let mut tags = Tags::new();
        // The API refuses a changeset tag over 255 characters; cut it
        // short as iD does rather than fail the upload.
        let cut = |s: &str| s.trim().chars().take(crate::validate::MAX_TAG_CHARS).collect::<String>();
        tags.insert("comment".into(), cut(&self.comment));
        tags.insert("created_by".into(), USER_AGENT.to_string());
        if !self.source_tag.trim().is_empty() {
            tags.insert("source".into(), cut(&self.source_tag));
        }
        let imagery = self.tiles.sources[self.tiles.source].name.clone();
        let used: Vec<&str> = std::iter::once(imagery.as_str()).filter(|i| *i != "None").chain(self.photos_imagery_used()).collect();
        if !used.is_empty() {
            tags.insert("imagery_used".into(), cut(&used.join(";")));
        }
        self.uploading = true;
        self.status = "Checking the server for newer changes…".into();
        // Like iD: fetch the server's copy of everything modified or deleted,
        // and merge before uploading if any of it changed.
        let check: Vec<(ERef, u32)> = modify.iter().chain(delete.iter()).map(|e| (e.eref(), e.version())).collect();
        // Members of edited relations as loaded, to catch a copy that was
        // loaded with members missing (same version, fewer members).
        let base_members: Vec<(ERef, Vec<crate::osm::Member>)> = check
            .iter()
            .filter_map(|(r, _)| match self.store.base.get(*r) {
                Some(Entity::Relation(rel)) => Some((*r, rel.members)),
                _ => None,
            })
            .collect();
        let api = self.api.clone();
        let tx = self.tx.clone();
        let gen = self.gen;
        std::thread::spawn(move || {
            let refs: Vec<ERef> = check.iter().map(|c| c.0).collect();
            match api.latest(&refs) {
                Ok((remote, nodes)) => {
                    let changed: Vec<(ERef, Option<Entity>)> = remote
                        .into_iter()
                        .filter(|(r, e)| {
                            let mine = check.iter().find(|c| c.0 == *r).map(|c| c.1);
                            let members_differ = match (e, base_members.iter().find(|b| b.0 == *r)) {
                                (Some(Entity::Relation(theirs)), Some((_, loaded))) => &theirs.members != loaded,
                                _ => false,
                            };
                            e.as_ref().map(|e| e.version()) != mine || members_differ
                        })
                        .collect();
                    if !changed.is_empty() {
                        let _ = tx.send(Msg::Remote { gen, remote: changed, nodes });
                        crate::pacing::wake(&ctx);
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Msg::Uploaded { gen, result: Err(format!("could not check the server: {e}")) });
                    crate::pacing::wake(&ctx);
                    return;
                }
            }
            let result = api
                .upload_changes(&tags, &create, &modify, &delete)
                .map(|(cs, rows)| (cs, rows.len(), crate::osm::xml::skipped_deletes(&delete, &rows)))
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Uploaded { gen, result });
            crate::pacing::wake(&ctx);
        });
    }

    /// Merges newer server copies into the edits (iD's merge step).
    pub(super) fn merge_remote(&mut self, remote: Vec<(ERef, Option<Entity>)>, nodes: Graph) {
        use crate::osm::merge::{merge, Merge};
        // Nodes the server's ways now use.
        self.store.merge_loaded(nodes);
        let mut merged = 0;
        self.conflicts.clear();
        for (r, theirs) in remote {
            let Some(base) = self.store.base.get(r) else { continue };
            let mine = self.store.cur.get(r);
            match merge(&base, mine.as_ref(), theirs.as_ref()) {
                Merge::Clean(local) => {
                    self.store.rebase(r, theirs, local, "Merge server changes");
                    merged += 1;
                }
                Merge::Conflict(reasons) => self.conflicts.push(Conflict { r, reasons, remote: theirs }),
            }
        }
        self.status = if self.conflicts.is_empty() {
            format!("{merged} of your edited features had newer server changes; merged them. Press Upload again.")
        } else {
            format!("Merged {merged} server changes; {} conflicts need your decision in Save.", self.conflicts.len())
        };
        self.pane = Pane::Save;
        self.deselect();
    }

    pub(crate) fn resolve_conflict(&mut self, i: usize, keep_mine: bool) {
        let c = self.conflicts.remove(i);
        let mine = self.store.cur.get(c.r);
        let local = if keep_mine { crate::osm::merge::keep_mine(mine.as_ref(), c.remote.as_ref()) } else { c.remote.clone() };
        let label = if keep_mine { "Keep my version" } else { "Use the server's version" };
        self.store.rebase(c.r, c.remote, local, label);
        self.status = format!("{label} of {}", c.r);
    }
}
