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
            // Cut off by a quit, the token would stay valid.
            self.sends.run("a sign-out", move || crate::osm::oauth::revoke(&server, &token));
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
        self.upload_started();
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
        self.upload_started();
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
                        .iter()
                        .cloned()
                        .filter(|(r, e)| {
                            let mine = check.iter().find(|c| c.0 == *r).map(|c| c.1);
                            let members_differ = match (e, base_members.iter().find(|b| b.0 == *r)) {
                                (Some(Entity::Relation(theirs)), Some((_, loaded))) => &theirs.members != loaded,
                                _ => false,
                            };
                            e.as_ref().map(|e| e.version()) != mine || members_differ
                        })
                        .collect();
                    // A node of yours the server deleted would have the
                    // upload refused.
                    let mine: Vec<Entity> = create.iter().chain(&modify).cloned().collect();
                    let msg = match api.deleted_nodes(&mine, &remote, &nodes) {
                        Ok(gone) if changed.is_empty() && gone.is_empty() => None,
                        Ok(gone) => Some(Msg::Remote { gen, remote: changed, nodes, gone }),
                        Err(e) => Some(Msg::Uploaded { gen, result: Err(format!("could not check the server: {e}")) }),
                    };
                    if let Some(msg) = msg {
                        let _ = tx.send(msg);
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
                .map(|(cs, rows)| {
                    // No rows: the reply was lost, but the changeset has the edits.
                    let n = if rows.is_empty() { create.len() + modify.len() + delete.len() } else { rows.len() };
                    (cs, n, crate::osm::xml::skipped_deletes(&delete, &rows))
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::Uploaded { gen, result });
            crate::pacing::wake(&ctx);
        });
    }

    /// Merges newer server copies into the edits (iD's merge step).
    pub(super) fn merge_remote(&mut self, remote: Vec<(ERef, Option<Entity>)>, nodes: Graph, gone: Vec<Id>) {
        use crate::osm::merge::{merge, Merge};
        let replaced = self.store.stand_in_uses();
        // The check asked about the nodes of your ways: what it didn't find
        // deleted is there.
        let deleted: HashSet<Id> = remote.iter().filter(|(r, e)| r.kind == Kind::Node && e.is_none()).map(|(r, _)| r.id).chain(gone.iter().copied()).collect();
        let listed = self.store.diff().into_iter().filter_map(|c| match c.entity {
            Entity::Way(w) if c.kind != ChangeKind::Delete => Some(w.nodes),
            _ => None,
        });
        let there: Vec<Id> = listed.flatten().filter(|id| !deleted.contains(id)).collect();
        self.store.back_on_server(there);
        // Nodes the server's ways now use.
        self.store.merge_loaded(nodes);
        let mut merged = 0;
        self.conflicts.clear();
        let deleted = remote.iter().filter(|(r, e)| r.kind == Kind::Node && e.is_none()).map(|(r, _)| r.id);
        self.store.server_deleted(gone.iter().copied().chain(deleted));
        for (r, theirs) in remote {
            let Some(base) = self.store.base.get(r) else { continue };
            let mine = self.store.cur.get(r);
            match merge(&base, mine.as_ref(), theirs.as_ref()) {
                Merge::Clean(_) => {
                    self.store.keep(r, theirs);
                    merged += 1;
                }
                Merge::Conflict(reasons) => {
                    self.store.ask_again(r);
                    self.conflicts.push(Conflict { r, reasons, remote: theirs });
                }
            }
        }
        self.settle();
        self.store.found_on_server();
        self.redraw_from();
        let replaced = if self.store.stand_in_uses().is_subset(&replaced) { String::new() } else { format!("{REPLACED} ") };
        self.status = if !self.conflicts.is_empty() {
            format!("{replaced}Merged {merged} server changes; {} conflicts need your decision in Save.", self.conflicts.len())
        } else if merged == 0 && !gone.is_empty() {
            format!("{replaced}Press Upload again.")
        } else {
            format!("{replaced}{merged} of your edited features had newer server changes; merged them. Press Upload again.")
        };
        self.pane = Pane::Save;
        self.deselect();
    }

    /// `Store::settle` with the conflicts still to be decided.
    fn settle(&mut self) {
        let open = self.conflicts.iter().map(|c| c.r).collect();
        self.store.settle(&open);
    }

    pub(crate) fn resolve_conflict(&mut self, i: usize, keep_mine: bool) {
        if keep_mine && !self.conflicts[i].can_keep(&self.store) {
            return;
        }
        let replaced = self.store.stand_in_uses();
        let c = self.conflicts.remove(i);
        let label = if keep_mine { "Keep my version" } else { "Use the server's version" };
        self.status = format!("{label} of {}", c.r);
        if keep_mine {
            // A deletion you keep doesn't come back along with something else.
            if !self.store.cur.contains(c.r) {
                self.store.keep_deletion(c.r);
            }
            self.store.keep(c.r, c.remote);
        } else {
            let open = self.conflicts.iter().map(|o| (o.r, o.remote.clone())).collect();
            match self.store.use_theirs(c.r, c.remote.clone(), label, &open) {
                Ok(left) => {
                    if c.r.kind == Kind::Node && c.remote.is_none() && self.store.cur.contains(c.r) {
                        add_sentence(&mut self.status, "It stays on the map while a way loaded earlier still uses it.");
                    }
                    if !left.is_empty() {
                        let list: Vec<String> = left.iter().take(3).map(|r| r.to_string()).collect();
                        let more = if left.len() > 3 { format!(" and {} more", left.len() - 3) } else { String::new() };
                        add_sentence(&mut self.status, &format!("Other changes from the same edit are still to be saved: {}{more}.", list.join(", ")));
                    }
                }
                // Still to be decided.
                Err(why) => {
                    self.status = why;
                    self.conflicts.insert(i, c);
                }
            }
        }
        // What returned may have had a conflict of its own.
        self.drop_settled_conflicts();
        self.settle();
        self.store.found_on_server();
        self.redraw_from();
        if !self.store.stand_in_uses().is_subset(&replaced) {
            add_sentence(&mut self.status, REPLACED);
        }
    }

    /// Drops conflicts whose edit has gone, after undo or Clear say.
    pub(super) fn drop_settled_conflicts(&mut self) {
        // "Show original" has a store with no edits in it.
        if self.original.is_none() {
            let open = self.conflicts.len();
            drop_settled(&mut self.conflicts, &self.store);
            // Undo may have brought it back to what a sent step made.
            if self.conflicts.len() < open {
                self.store.found_on_server();
            }
        }
    }
}

const REPLACED: &str = "Points you use were deleted on the server; new ones take their place.";

/// Adds a sentence to the status line, which may or may not end in a stop.
fn add_sentence(status: &mut String, sentence: &str) {
    if !status.ends_with('.') {
        status.push('.');
    }
    status.push(' ');
    status.push_str(sentence);
}

impl Conflict {
    /// Whether "Keep mine" can be chosen: not for what the server has deleted
    /// and you still have.
    pub(super) fn can_keep(&self, store: &crate::osm::store::Store) -> bool {
        self.remote.is_some() || !store.cur.contains(self.r)
    }
}

/// A feature that is as it was loaded leaves nothing to choose between, nor
/// does one that you and the server have both deleted. A later edit of it is
/// checked against the server again.
fn drop_settled(conflicts: &mut Vec<Conflict>, store: &crate::osm::store::Store) {
    conflicts.retain(|c| store.base.get(c.r) != store.cur.get(c.r) && (c.remote.is_some() || store.cur.contains(c.r)));
}

#[cfg(test)]
mod merge_tests {
    use super::*;
    use crate::osm::model::Node;
    use crate::osm::store::Store;

    #[test]
    fn a_conflict_goes_when_its_edit_is_undone() {
        let node = Node { id: 1, version: 1, lon: 0.0, lat: 0.0, tags: Tags::new() };
        let mut g = Graph::default();
        g.put(Entity::Node(node.clone()));
        let mut s = Store::new();
        s.merge_loaded(g);
        s.move_node(1, 1.0, 0.0);
        let theirs = Some(Entity::Node(Node { version: 2, lon: 2.0, ..node }));
        let mut conflicts = vec![Conflict { r: ERef::node(1), reasons: Vec::new(), remote: theirs }];
        drop_settled(&mut conflicts, &s);
        assert_eq!(conflicts.len(), 1, "still edited");
        s.undo();
        drop_settled(&mut conflicts, &s);
        assert!(conflicts.is_empty());
        // Redo is unchanged, and Save checks it against the server again.
        assert_eq!(s.redo.len(), 1);
    }
}

#[cfg(test)]
mod refused_use_theirs_tests {
    use super::*;
    use crate::osm::model::{Member, Node, Relation, Way};

    #[test]
    fn the_conflict_stays_where_it_was() {
        let mut g = Graph::default();
        for id in 1..=2 {
            g.put(Entity::Node(Node { id, version: 1, lon: id as f64 * 0.001, lat: 0.0, tags: Tags::new() }));
        }
        let road: Tags = [("highway".to_string(), "primary".to_string())].into_iter().collect();
        g.put(Entity::Way(Way { id: 10, version: 1, nodes: vec![1, 2], tags: road }));
        let route = Relation { id: 90, version: 1, members: vec![Member { kind: Kind::Way, id: 10, role: String::new() }], tags: Tags::new() };
        g.put(Entity::Relation(route.clone()));
        let mut app = crate::app::test_app();
        app.store.merge_loaded(g);
        app.store.delete(ERef::relation(90));
        app.store.delete(ERef::way(10));
        let conflict = |r, remote| Conflict { r, reasons: Vec::new(), remote };
        let theirs = Some(Entity::Relation(Relation { version: 2, ..route }));
        // The others changed there: had both deleted them, they would go.
        let changed = |r| app.store.base.get(r);
        app.conflicts = vec![conflict(ERef::way(10), changed(ERef::way(10))), conflict(ERef::relation(90), theirs.clone()), conflict(ERef::node(1), changed(ERef::node(1)))];
        let steps = app.store.undo.len();
        app.resolve_conflict(1, false);
        assert_eq!(app.conflicts.iter().map(|c| c.r).collect::<Vec<_>>(), [ERef::way(10), ERef::relation(90), ERef::node(1)]);
        assert_eq!(app.conflicts[1].remote, theirs);
        assert_eq!(app.store.undo.len(), steps);
        assert_eq!(app.status, "relation 90 can't be brought back as the server has it, because you also changed or deleted its members. Undo that, or choose Keep mine.");
    }
}

/// "Keep mine" and "Use theirs" beside everything else that can be going on:
/// joins, things the server has deleted, other conflicts and undo.
#[cfg(test)]
mod save_conflict_tests {
    use super::*;
    use crate::osm::model::{Member, Node, Relation, Way};

    pub(super) const ROAD: &[(&str, &str)] = &[("highway", "residential")];
    const W: Kind = Kind::Way;

    pub(super) fn tg(t: &[(&str, &str)]) -> Tags {
        t.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    pub(super) fn node(id: Id) -> Entity {
        Entity::Node(Node { id, version: 1, lon: id as f64 * 0.001, lat: (id % 3) as f64 * 0.001, tags: Tags::new() })
    }

    pub(super) fn way(id: Id, version: u32, nodes: &[Id], t: &[(&str, &str)]) -> Entity {
        Entity::Way(Way { id, version, nodes: nodes.to_vec(), tags: tg(t) })
    }

    pub(super) fn rel(id: Id, version: u32, members: &[(Kind, Id, &str)], t: &[(&str, &str)]) -> Entity {
        let members = members.iter().map(|m| Member { kind: m.0, id: m.1, role: m.2.into() }).collect();
        Entity::Relation(Relation { id, version, members, tags: tg(t) })
    }

    /// Multipolygon 90 over rings `ids`.
    pub(super) fn mp(version: u32, ids: &[Id], landuse: &str) -> Entity {
        let members: Vec<_> = ids.iter().map(|&id| (W, id, "outer")).collect();
        rel(90, version, &members, &[("type", "multipolygon"), ("landuse", landuse)])
    }

    /// An app that has loaded nodes 1 to 9 and `es`.
    pub(super) fn app(es: Vec<Entity>) -> App {
        let mut g = Graph::default();
        (1..=9).map(node).chain(es).for_each(|e| g.put(e));
        let mut a = crate::app::test_app();
        a.store.merge_loaded(g);
        a
    }

    /// What Upload does once the server has answered: `newer` are what has
    /// another version there, `nodes` the points that came with them.
    pub(super) fn save(a: &mut App, newer: Vec<(ERef, Option<Entity>)>, nodes: &[Id]) {
        let mut g = Graph::default();
        nodes.iter().for_each(|&n| g.put(node(n)));
        a.merge_remote(newer, g, Vec::new());
    }

    pub(super) fn choose(a: &mut App, r: ERef, keep_mine: bool) {
        let i = a.conflicts.iter().position(|c| c.r == r).unwrap_or_else(|| panic!("no conflict on {r}: {}", a.status));
        assert!(!keep_mine || a.conflicts[i].can_keep(&a.store), "the button is greyed out for {r}");
        a.resolve_conflict(i, keep_mine);
    }

    pub(super) fn changes(a: &App) -> Vec<(ChangeKind, ERef)> {
        a.store.diff().iter().map(|c| (c.kind, c.entity.eref())).collect()
    }

    /// At every undo and redo position.
    fn no_empty_relation(a: &mut App) {
        let at = a.store.undo.len();
        for i in 0..=at + a.store.redo.len() {
            a.store.jump_to(i);
            assert!(a.store.cur.relations.values().all(|r| !r.members.is_empty()), "position {i}: {:?}", a.store.cur.relations);
        }
        a.store.jump_to(at);
    }

    fn members(a: &App, id: Id) -> Vec<Id> {
        a.store.cur.relations[&id].members.iter().map(|m| m.id).collect()
    }

    /// Every way has its nodes, at this and every undo and redo position.
    pub(super) fn whole(a: &mut App) {
        let mut undone = 0;
        loop {
            let g = &a.store.cur;
            for w in g.ways.values() {
                assert!(w.nodes.len() > 1 && w.nodes.iter().all(|n| g.nodes.contains_key(n)), "{undone} undone: way {} {:?}", w.id, w.nodes);
            }
            if a.store.undo().is_none() {
                break;
            }
            undone += 1;
        }
        while a.store.redo().is_some() {
            let g = &a.store.cur;
            assert!(g.ways.values().all(|w| w.nodes.iter().all(|n| g.nodes.contains_key(n))), "after redo");
        }
    }

    #[test]
    fn keep_mine_keeps_a_road_an_earlier_choice_touched() {
        let (n2, w) = (ERef::node(2), ERef::way(10));
        let mut a = app(vec![way(10, 1, &[1, 2], &[("highway", "residential"), ("name", "Old")])]);
        a.store.move_node(2, 0.0021, 0.0);
        a.store.set_tags(w, tg(&[("highway", "residential"), ("name", "Mine")]));
        save(&mut a, vec![(n2, None), (w, Some(way(10, 2, &[1, 3], &[("highway", "residential"), ("name", "Theirs")])))], &[]);
        choose(&mut a, n2, false);
        choose(&mut a, w, true);
        assert!(a.store.cur.contains(w), "{} -> {:?}", a.status, changes(&a));
        whole(&mut a);
    }

    #[test]
    fn use_theirs_on_what_the_server_deleted_leaves_only_your_changes() {
        // A road and a route you never touched.
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.move_node(2, 0.0021, 0.0);
        save(&mut a, vec![(ERef::node(2), None)], &[]);
        choose(&mut a, ERef::node(2), false);
        assert!(changes(&a).is_empty(), "{:?}", changes(&a));
        assert_eq!(a.store.cur.ways[&10].nodes, [1, 2]);
        assert!(a.status.contains("stays on the map"), "{}", a.status);
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD), rel(90, 1, &[(W, 10, "")], &[("type", "route")])]);
        a.store.set_tags(ERef::way(10), tg(&[("highway", "residential"), ("lit", "yes")]));
        save(&mut a, vec![(ERef::way(10), None)], &[]);
        choose(&mut a, ERef::way(10), false);
        assert!(changes(&a).is_empty(), "{:?}", changes(&a));
        assert_eq!(members(&a, 90), [10]);
    }

    #[test]
    fn a_returning_ring_is_as_its_own_conflict_has_it() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], &[]), way(11, 1, &[4, 5, 6, 7, 4], &[]), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        let ring = way(11, 2, &[4, 6, 7, 4], &[]);
        save(&mut a, vec![(ERef::node(5), None), (ERef::way(11), Some(ring)), (ERef::relation(90), Some(mp(2, &[10, 11], "meadow")))], &[]);
        choose(&mut a, ERef::relation(90), false);
        assert_eq!(a.store.cur.ways[&11].nodes, [4, 6, 7, 4]);
        assert!(changes(&a).is_empty(), "{:?}", changes(&a));
        whole(&mut a);
    }

    #[test]
    fn a_ring_that_comes_back_along_is_as_the_server_has_it_too() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], &[]), way(11, 1, &[5, 6, 7, 8, 5], &[]), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        // Someone took node 6 out of ring 11 and deleted it, and tagged ring 10.
        let tagged = way(10, 2, &[1, 2, 3, 1], &[("note", "x")]);
        save(&mut a, vec![(ERef::node(6), None), (ERef::way(10), Some(tagged)), (ERef::way(11), Some(way(11, 2, &[5, 7, 8, 5], &[])))], &[]);
        assert_eq!(a.conflicts.len(), 2);
        choose(&mut a, ERef::way(10), false);
        assert_eq!(a.store.cur.ways[&11].nodes, [5, 7, 8, 5]);
        whole(&mut a);
    }

    #[test]
    fn a_deletion_you_kept_stays() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], &[]), way(11, 1, &[4, 5, 6, 4], &[]), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        let tagged = way(10, 2, &[1, 2, 3, 1], &[("note", "x")]);
        save(&mut a, vec![(ERef::way(10), Some(tagged)), (ERef::relation(90), Some(mp(2, &[10, 11], "meadow")))], &[]);
        choose(&mut a, ERef::relation(90), true);
        choose(&mut a, ERef::way(10), false);
        assert!(!a.store.cur.contains(ERef::relation(90)), "{} -> {:?}", a.status, changes(&a));
    }

    #[test]
    fn undo_of_use_theirs_on_a_deleted_node_leaves_whole_ways() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(2, 0.0021, 0.0);
        let added = a.store.insert_node(10, 0, 0.0015, 0.0).unwrap();
        save(&mut a, vec![(ERef::node(2), None), (ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)))], &[]);
        choose(&mut a, ERef::node(2), false);
        choose(&mut a, ERef::way(10), true);
        assert!(a.store.cur.ways[&10].nodes.contains(&added) && !a.store.cur.ways[&10].nodes.contains(&2));
        whole(&mut a);
    }

    #[test]
    fn undo_never_leaves_a_road_without_a_node() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD), way(12, 1, &[4, 5], ROAD)]);
        a.store.delete(ERef::way(12));
        a.store.set_tags(ERef::way(10), tg(&[("highway", "residential"), ("name", "Mine")]));
        let theirs = way(10, 2, &[1, 2, 4], &[("highway", "residential"), ("name", "Theirs")]);
        save(&mut a, vec![(ERef::way(10), Some(theirs))], &[]);
        choose(&mut a, ERef::way(10), false);
        whole(&mut a);
    }

    #[test]
    fn a_restriction_keeps_its_from_road_after_keep_mine_on_the_joined_one() {
        // Someone reshaped the road that stayed, or the one it swallowed.
        for reshaped in [10, 11] {
            let rule = |to| rel(90, 2, &[(W, 11, "from"), (Kind::Node, 3, "via"), (W, to, "to")], &[("type", "restriction"), ("restriction", "no_left_turn")]);
            let ends: [Id; 2] = if reshaped == 10 { [1, 2] } else { [2, 3] };
            let mut a = app(vec![way(10, 1, &[1, 2], ROAD), way(11, 1, &[2, 3], ROAD), way(12, 1, &[3, 4], ROAD), way(13, 1, &[3, 5], ROAD), rule(12)]);
            a.store.join(&[10, 11]).unwrap();
            let shape = way(reshaped, 3, &[ends[0], 8, ends[1]], ROAD);
            save(&mut a, vec![(ERef::way(reshaped), Some(shape)), (ERef::relation(90), Some(rule(13)))], &[8]);
            choose(&mut a, ERef::way(reshaped), true);
            choose(&mut a, ERef::relation(90), false);
            // The joined road you kept holds that ground, so it is refused
            // rather than brought back short of its "from".
            assert_eq!(members(&a, 90), [10, 3, 12], "way {reshaped} reshaped");
            assert_eq!(a.conflicts.len(), 1, "{}", a.status);
            whole(&mut a);
        }
    }

    #[test]
    fn a_multipolygon_comes_back_with_the_piece_a_kept_join_swallowed() {
        for reshaped in [2, 3] {
            let pieces = [way(2, 1, &[1, 2], &[]), way(3, 1, &[2, 3], &[]), way(4, 1, &[3, 4, 1], &[])];
            let mut es = pieces.to_vec();
            es.push(mp(1, &[2, 3, 4], "grass"));
            let mut a = app(es);
            a.store.join(&[2, 3]).unwrap();
            a.store.delete(ERef::relation(90));
            let ends: [Id; 2] = if reshaped == 2 { [1, 2] } else { [2, 3] };
            let shape = way(reshaped, 2, &[ends[0], 8, ends[1]], &[]);
            save(&mut a, vec![(ERef::way(reshaped), Some(shape)), (ERef::relation(90), Some(mp(2, &[2, 3, 4], "meadow")))], &[8]);
            choose(&mut a, ERef::way(reshaped), true);
            choose(&mut a, ERef::relation(90), false);
            assert_eq!(members(&a, 90), [2, 3, 4], "way {reshaped} reshaped: {}", a.status);
            whole(&mut a);
        }
    }

    #[test]
    fn a_ring_returned_after_its_multipolygon_is_back_in_it() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], ROAD), way(11, 1, &[4, 5, 6, 4], ROAD), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        a.store.delete(ERef::way(11));
        let tagged = way(11, 2, &[4, 5, 6, 4], &[("highway", "primary")]);
        save(&mut a, vec![(ERef::way(11), Some(tagged)), (ERef::relation(90), Some(mp(2, &[10, 11], "meadow")))], &[]);
        choose(&mut a, ERef::relation(90), false);
        choose(&mut a, ERef::way(11), false);
        assert_eq!(members(&a, 90), [10, 11]);
        assert!(changes(&a).is_empty(), "{:?}", changes(&a));
    }

    #[test]
    fn your_road_stays_whole_on_a_deleted_point() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD), rel(90, 1, &[(W, 10, "")], &[("type", "route")])]);
        let end = a.store.add_node(0.0, 0.01, Tags::new());
        let mine = a.store.start_way(1, end);
        a.store.set_tags(ERef::way(mine), tg(ROAD));
        a.store.move_node(1, 0.0011, 0.0);
        // Someone merged node 1 into node 7.
        save(&mut a, vec![(ERef::node(1), None)], &[]);
        choose(&mut a, ERef::node(1), false);
        let new = a.store.cur.ways[&mine].nodes[0];
        assert!(new < 0 && a.store.cur.ways[&mine].nodes == [new, end], "{:?}", a.store.cur.ways[&mine]);
        assert_eq!(a.store.cur.nodes[&new].lon, 0.0011, "your road keeps its shape");
        assert_eq!(a.store.cur.ways[&10].nodes, [1, 2]);
        assert!(changes(&a).iter().all(|c| c.0 == ChangeKind::Create), "{:?}", changes(&a));
        whole(&mut a);
    }

    #[test]
    fn the_longer_road_is_named_after_two_joins() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD), way(11, 1, &[2, 3], ROAD), way(12, 1, &[3, 4], ROAD)]);
        a.store.join(&[11, 12]).unwrap();
        a.store.join(&[10, 11]).unwrap();
        save(&mut a, vec![(ERef::way(12), Some(way(12, 2, &[3, 4], &[("highway", "primary")])))], &[]);
        choose(&mut a, ERef::way(12), false);
        assert!(a.status.contains("way 10"), "{}", a.status);
    }

    #[test]
    fn keep_mine_leaves_what_only_the_server_changed() {
        let named = |v, ids: &[Id], name| way(10, v, ids, &[("highway", "residential"), ("name", name)]);
        let route = |v, ids: &[Id], name: &str| {
            let members: Vec<_> = ids.iter().map(|&id| (W, id, "")).collect();
            rel(90, v, &members, &[("type", "route"), ("name", name)])
        };
        let shop = |v, lon, name| Entity::Node(Node { id: 7, version: v, lon, lat: 0.0, tags: tg(&[("name", name)]) });
        let mut a = app(vec![named(1, &[1, 2], "Old"), way(11, 1, &[3, 4], ROAD), route(1, &[10], "Old"), shop(1, 0.0, "Old")]);
        for r in [ERef::way(10), ERef::relation(90), ERef::node(7)] {
            let mut t = a.store.cur.get(r).unwrap().tags().clone();
            t.insert("name".into(), "Mine".into());
            a.store.set_tags(r, t);
        }
        save(&mut a, vec![(ERef::way(10), Some(named(2, &[1, 8, 2], "Theirs"))), (ERef::relation(90), Some(route(2, &[10, 11], "Theirs"))), (ERef::node(7), Some(shop(2, 0.005, "Theirs")))], &[8]);
        let steps = a.store.undo.len();
        for r in [ERef::way(10), ERef::relation(90), ERef::node(7)] {
            choose(&mut a, r, true);
            assert_eq!(a.store.cur.get(r).unwrap().tags()["name"], "Mine", "{r}");
        }
        assert_eq!(a.store.cur.ways[&10].nodes, [1, 8, 2]);
        assert_eq!(members(&a, 90), [10, 11]);
        assert_eq!(a.store.cur.nodes[&7].lon, 0.005);
        assert_eq!(a.store.undo.len(), steps);
    }

    #[test]
    fn two_roads_on_a_deleted_point_decided_in_either_order() {
        for order in [[10, 11], [11, 10]] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[2, 4], ROAD)]);
            a.store.insert_node(10, 0, 0.0015, 0.0);
            a.store.insert_node(11, 0, 0.0035, 0.0);
            save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::way(11), Some(way(11, 2, &[3, 4], ROAD))), (ERef::node(2), None)], &[]);
            for id in order {
                choose(&mut a, ERef::way(id), true);
                whole(&mut a);
            }
            let stand_in = *a.store.cur.ways[&10].nodes.iter().find(|n| a.store.cur.ways[&11].nodes.contains(n)).unwrap();
            assert!(stand_in < 0 && !a.store.cur.contains(ERef::node(2)) && !a.store.base.nodes.contains_key(&2));
            while a.store.undo().is_some() {}
            assert!(changes(&a).is_empty(), "{:?}", changes(&a));
        }
    }

    #[test]
    fn use_theirs_on_a_way_takes_the_points_you_had_added_with_it() {
        for theirs in [Some(way(10, 2, &[1, 8, 2], ROAD)), None] {
            let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
            let loose = a.store.insert_node(10, 0, 0.0015, 0.0).unwrap();
            let named = a.store.insert_node(10, 0, 0.0012, 0.0).unwrap();
            a.store.set_tags(ERef::node(named), tg(&[("amenity", "bench")]));
            save(&mut a, vec![(ERef::way(10), theirs.clone())], &[8]);
            choose(&mut a, ERef::way(10), false);
            assert!(!a.store.cur.nodes.contains_key(&loose), "{:?}", changes(&a));
            assert!(a.store.cur.nodes.contains_key(&named), "a point of its own");
            whole(&mut a);
        }
    }

    #[test]
    fn a_node_the_server_added_to_a_way_was_never_deleted() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.delete(ERef::node(9));
        a.store.set_tags(ERef::way(10), tg(&[("highway", "primary")]));
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 9, 2], ROAD)))], &[9]);
        a.store.undo();
        whole(&mut a);
        // A way that arrives with a later load has its nodes too.
        a.store.delete(ERef::node(8));
        let mut g = Graph::default();
        g.put(way(12, 1, &[7, 8], ROAD));
        a.store.merge_loaded(g);
        whole(&mut a);
    }

    #[test]
    fn save_asks_about_a_loaded_point_your_new_road_uses() {
        use crate::osm::api::tests::{api, serve_seen};
        let mut a = app(Vec::new());
        let new = a.store.start_way(1, 2);
        a.store.set_tags(ERef::way(new), tg(ROAD));
        let there = r#"<osm><node id="1" version="1" lat="0.001" lon="0.001"/><node id="2" version="2" visible="false"/></osm>"#;
        let (url, seen) = serve_seen(vec![(200, there)]);
        a.api = api(url);
        a.start_upload(egui::Context::default());
        let Msg::Remote { remote, nodes, gone, .. } = a.rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() else { panic!("uploaded") };
        assert_eq!(*seen.lock().unwrap(), ["GET /api/0.6/nodes?nodes=1,2"]);
        assert_eq!(gone, [2]);
        a.merge_remote(remote, nodes, gone);
        assert!(a.conflicts.is_empty() && !a.store.cur.nodes.contains_key(&2), "{}", a.status);
        assert!(a.status.contains("new ones take their place"), "{}", a.status);
        whole(&mut a);
    }

    fn named(id: Id, version: u32, ids: &[Id], name: &str) -> Entity {
        way(id, version, ids, &[("highway", "residential"), ("name", name)])
    }

    #[test]
    fn a_stand_in_you_gave_a_meaning_outlives_its_road() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), named(11, 1, &[4, 5], "Old")]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.set_tags(ERef::way(11), tg(&[("highway", "residential"), ("name", "Mine")]));
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::node(2), None), (ERef::way(11), Some(named(11, 2, &[4, 5], "Theirs")))], &[]);
        choose(&mut a, ERef::way(10), true);
        let stand_in = *a.store.cur.ways[&10].nodes.iter().find(|n| **n < 0 && a.store.cur.nodes[n].lon == 0.002).unwrap();
        a.store.set_tags(ERef::node(stand_in), tg(&[("amenity", "bench")]));
        a.store.delete(ERef::way(10));
        assert!(a.store.cur.nodes.contains_key(&stand_in), "the bench stays when the road goes");
        choose(&mut a, ERef::way(11), true);
        assert!(a.store.cur.nodes.contains_key(&stand_in), "{:?}", changes(&a));
        whole(&mut a);
    }

    #[test]
    fn undo_of_a_kept_deletion_leaves_the_road_whole() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.delete(ERef::node(9));
        a.store.delete(ERef::way(10));
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 9, 2], ROAD)))], &[9]);
        choose(&mut a, ERef::way(10), true);
        assert_eq!(changes(&a).len(), 4, "{:?}", changes(&a));
        whole(&mut a);
    }

    #[test]
    fn roads_still_meet_after_a_restart_between_two_choices() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[2, 4], ROAD)]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.insert_node(11, 0, 0.0035, 0.0);
        let newer = || vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::way(11), Some(way(11, 2, &[3, 4], ROAD))), (ERef::node(2), None)];
        save(&mut a, newer(), &[]);
        choose(&mut a, ERef::way(10), true);
        let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
        let text = serde_json::to_string(&crate::app::saved_edits::EditsFile::from_store(&a.store, &server, None, 0)).unwrap();
        let mut b = crate::app::test_app();
        serde_json::from_str::<crate::app::saved_edits::EditsFile>(&text).unwrap().restore_into(&mut b.store, None).unwrap();
        save(&mut b, newer().into_iter().filter(|(r, _)| *r != ERef::way(10)).collect(), &[]);
        choose(&mut b, ERef::way(11), true);
        let (one, two) = (&b.store.cur.ways[&10].nodes, &b.store.cur.ways[&11].nodes);
        assert!(one.iter().any(|n| two.contains(n)), "{one:?} {two:?}");
        whole(&mut b);
    }

    #[test]
    fn a_tile_brings_a_road_on_a_point_you_deleted_and_got_back() {
        let mut a = app(Vec::new());
        a.store.delete(ERef::node(9));
        let loaded = a.store.base.get(ERef::node(9)).unwrap();
        a.store.use_theirs(ERef::node(9), Some(loaded), "x", &Default::default()).unwrap();
        let mut g = Graph::default();
        g.put(way(12, 1, &[7, 9], ROAD));
        a.store.merge_loaded(g);
        whole(&mut a);
    }

    #[test]
    fn a_point_you_deleted_that_their_relation_lists_was_never_deleted() {
        let stop = |v, ids: &[Id], name| {
            let members: Vec<_> = ids.iter().map(|&id| (Kind::Node, id, "stop")).collect();
            rel(90, v, &members, &[("type", "route"), ("name", name)])
        };
        let mut a = app(vec![stop(1, &[1], "Old")]);
        a.store.delete(ERef::node(9));
        a.store.set_tags(ERef::relation(90), tg(&[("type", "route"), ("name", "Mine")]));
        save(&mut a, vec![(ERef::relation(90), Some(stop(2, &[1, 9], "Old")))], &[9]);
        loop {
            let g = &a.store.cur;
            assert!(g.relations[&90].members.iter().all(|m| g.nodes.contains_key(&m.id)), "{:?}", changes(&a));
            if a.store.undo().is_none() {
                break;
            }
        }
    }

    #[test]
    fn the_new_half_of_a_split_road_is_not_asked_about() {
        let road = |id, nodes: &[Id]| way(id, 1, nodes, ROAD);
        // Nothing is listening: asking anything would fail.
        let api = crate::osm::api::tests::api("http://127.0.0.1:1".into());
        let theirs = [(ERef::way(10), Some(road(10, &[1, 2, 3, 4])))];
        let mine = [road(10, &[1, 2]), road(-5, &[2, 3, 4])];
        assert!(api.deleted_nodes(&mine, &theirs, &Graph::default()).unwrap().is_empty());
    }

    #[test]
    fn a_choice_that_rewrites_the_history_is_an_edit() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.delete(ERef::node(9));
        a.store.merge_loaded({
            let mut g = Graph::default();
            g.put(way(12, 1, &[7, 8], ROAD));
            g
        });
        let edits = a.store.edits;
        a.store.settle(&Default::default());
        assert_eq!(a.store.edits, edits, "nothing to rewrite");
        let mut g = Graph::default();
        g.put(way(13, 1, &[9, 8], ROAD));
        a.store.merge_loaded(g);
        assert!(a.store.edits > edits && a.store.cur.nodes.contains_key(&9) && changes(&a).is_empty(), "{:?}", changes(&a));
    }

    /// Road 10 (1 2 3) with `t` on node 2, which someone else deletes while
    /// you reshape the road and, if `mine`, change the node.
    fn deleted_point(t: &[(&str, &str)], mine: Option<&[(&str, &str)]>) -> App {
        let point = Entity::Node(Node { id: 2, version: 1, lon: 0.002, lat: 0.0, tags: tg(t) });
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), point]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        if let Some(mine) = mine {
            a.store.set_tags(ERef::node(2), tg(mine));
        }
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::node(2), None)], &[]);
        a
    }

    /// The tags of the points to be saved that have any.
    fn tagged(a: &App) -> Vec<Tags> {
        a.store.diff().iter().filter(|c| c.entity.eref().kind == Kind::Node && !c.entity.tags().is_empty()).map(|c| c.entity.tags().clone()).collect()
    }

    #[test]
    fn a_crossing_you_never_touched_does_not_come_back() {
        let mut a = deleted_point(&[("highway", "crossing")], None);
        choose(&mut a, ERef::way(10), true);
        assert!(tagged(&a).is_empty(), "{:?}", changes(&a));
        assert_eq!(a.store.cur.ways[&10].nodes.len(), 4);
        whole(&mut a);
    }

    #[test]
    fn keep_mine_is_refused_for_what_the_server_deleted() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.set_tags(ERef::way(10), tg(&[("highway", "primary")]));
        save(&mut a, vec![(ERef::way(10), None)], &[]);
        let (map, status) = (a.store.cur.clone(), a.status.clone());
        a.resolve_conflict(0, true);
        assert_eq!(a.conflicts.iter().map(|c| c.r).collect::<Vec<_>>(), [ERef::way(10)]);
        assert!(a.store.cur.ways == map.ways && a.status == status);
    }

    #[test]
    fn a_moved_vertex_stays_in_your_road_whichever_you_decide_first() {
        for order in [[(2, false), (10, true)], [(10, true), (2, false)]] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
            a.store.move_node(2, 0.0029, 0.0009);
            a.store.insert_node(10, 0, 0.0015, 0.0);
            save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::node(2), None)], &[]);
            for (id, keep) in order {
                choose(&mut a, if id == 2 { ERef::node(id) } else { ERef::way(id) }, keep);
            }
            let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[2]];
            assert!(n.id < 0 && (n.lon, n.lat) == (0.0029, 0.0009), "{order:?}: {n:?}");
            whole(&mut a);
        }
    }

    #[test]
    fn a_move_you_took_back_is_not_in_the_stand_in() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(2, 0.0029, 0.0009);
        save(&mut a, vec![(ERef::node(2), None)], &[]);
        a.store.undo();
        a.drop_settled_conflicts();
        a.store.insert_node(10, 1, 0.0025, 0.0);
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::node(2), None)], &[]);
        choose(&mut a, ERef::way(10), true);
        let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[1]];
        assert_eq!((n.lon, n.lat), (0.002, 0.002));
        whole(&mut a);
    }

    #[test]
    fn a_stand_in_is_where_you_had_the_node_at_the_choice() {
        // (moved before the save, then undone or dragged on, where the road goes)
        for (moved, drag, want) in [(true, false, (0.002, 0.002)), (true, true, (0.0021, 0.0007)), (false, true, (0.0021, 0.0007))] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
            a.store.insert_node(10, 0, 0.0015, 0.0);
            if moved {
                a.store.move_node(2, 0.0029, 0.0009);
            }
            let theirs = vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)))];
            a.merge_remote(theirs, Graph::default(), vec![2]);
            if drag {
                a.store.move_node(2, 0.0021, 0.0007);
            } else {
                a.store.undo();
                a.drop_settled_conflicts();
            }
            choose(&mut a, ERef::way(10), true);
            let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[2]];
            assert!(n.id < 0, "{n:?}");
            assert_eq!((n.lon, n.lat), want, "moved {moved}, dragged {drag}");
            whole(&mut a);
        }
    }

    #[test]
    fn a_stand_in_keeps_its_place_when_the_road_that_brought_it_leaves() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(20, 1, &[4, 5], ROAD)]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.add_node_to_way(20, 0, 2, 0.0045, 0.0);
        let theirs = vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::way(20), None), (ERef::node(2), None)];
        save(&mut a, theirs, &[]);
        a.store.move_node(2, 0.0021, 0.0007);
        choose(&mut a, ERef::node(2), false);
        choose(&mut a, ERef::way(20), false);
        choose(&mut a, ERef::way(10), true);
        let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[2]];
        assert!(n.id < 0, "{n:?}");
        // Road 20 had the new node from the merge on: only moving that one counts.
        assert_eq!((n.lon, n.lat), (0.0045, 0.0));
        whole(&mut a);
    }

    #[test]
    fn use_theirs_on_a_deletion_deletes_a_relation_it_empties() {
        let n = Kind::Node;
        for keep in [true, false] {
            let mut a = app(vec![way(3, 1, &[1, 3, 4], ROAD), rel(40, 1, &[(n, 1, "stop"), (W, 3, "")], &[("type", "route")])]);
            a.store.delete(ERef::node(1));
            let theirs = rel(40, 2, &[(n, 1, "stop")], &[("type", "route")]);
            save(&mut a, vec![(ERef::way(3), None), (ERef::relation(40), Some(theirs))], &[]);
            choose(&mut a, ERef::way(3), false);
            assert!(!a.store.cur.relations.contains_key(&40), "{:?}", a.store.cur.relations.get(&40));
            assert!(a.status.contains("relation 40"), "{}", a.status);
            choose(&mut a, ERef::relation(40), keep);
            if !keep {
                // Its stop is a point you deleted apart from it.
                assert_eq!(a.conflicts.len(), 1, "{}", a.status);
                choose(&mut a, ERef::relation(40), true);
            }
            assert_eq!(changes(&a), [(ChangeKind::Delete, ERef::node(1)), (ChangeKind::Delete, ERef::relation(40))]);
            no_empty_relation(&mut a);
            // Undone, it is the server's.
            while a.store.undo().is_some() {}
            assert_eq!((members(&a, 40), changes(&a)), (vec![1], Vec::new()));
        }
    }

    #[test]
    fn an_emptied_relation_leaves_one_you_have_not_changed() {
        let (r, n) = (Kind::Relation, Kind::Node);
        let mut a = app(vec![
            way(3, 1, &[3, 4], ROAD),
            rel(40, 1, &[(W, 3, ""), (n, 6, "stop")], &[("type", "route")]),
            rel(50, 1, &[(r, 40, "")], &[("type", "route_master")]),
            rel(60, 1, &[(r, 40, ""), (n, 5, "")], &[("type", "route_master")]),
        ]);
        a.store.remove_member(40, 1);
        a.store.set_tags(ERef::way(3), tg(&[("highway", "primary")]));
        save(&mut a, vec![(ERef::way(3), None)], &[]);
        choose(&mut a, ERef::way(3), false);
        assert!(a.store.cur.relations.keys().copied().eq([60]), "{:?}", a.store.cur.relations);
        assert_eq!(members(&a, 60), [5]);
        for id in [40, 50, 60] {
            assert!(a.status.contains(&format!("relation {id}")), "{}", a.status);
        }
        no_empty_relation(&mut a);
    }

    #[test]
    fn what_you_gave_a_stand_in_survives_use_theirs_on_the_old_node() {
        for bench in [true, false] {
            let mut a = deleted_point(&[], Some(&[("name", "Mine")]));
            choose(&mut a, ERef::way(10), true);
            let stand_in = a.store.gone[&2].id;
            if bench {
                a.store.set_tags(ERef::node(stand_in), tg(&[("amenity", "bench")]));
            } else {
                a.store.move_node(stand_in, 0.0021, 0.0004);
            }
            let mine = a.store.cur.nodes[&stand_in].clone();
            choose(&mut a, ERef::node(2), false);
            assert_eq!(a.store.cur.nodes[&stand_in], mine);
            whole(&mut a);
        }
    }
}

#[cfg(test)]
mod decision_step_tests {
    use super::save_conflict_tests::*;
    use super::*;
    use crate::osm::model::Node;
    use crate::app::Mode;
    use crate::geo::Camera;

    fn nd(id: Id, version: u32, t: &[(&str, &str)]) -> Entity {
        Entity::Node(Node { id, version, lon: id as f64 * 0.001, lat: (id % 3) as f64 * 0.001, tags: tg(t) })
    }

    pub(super) fn restart(a: &App) -> App {
        let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
        let text = serde_json::to_string(&crate::app::saved_edits::EditsFile::from_store(&a.store, &server, None, 0)).unwrap();
        let mut b = crate::app::test_app();
        serde_json::from_str::<crate::app::saved_edits::EditsFile>(&text).unwrap().restore_into(&mut b.store, None).unwrap();
        b
    }

    #[test]
    fn a_deletion_you_kept_stays_over_a_restart() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], &[]), way(11, 1, &[4, 5, 6, 4], &[]), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        let ring = || (ERef::way(10), Some(way(10, 2, &[1, 2, 3, 1], &[("note", "x")])));
        save(&mut a, vec![ring(), (ERef::relation(90), Some(mp(2, &[10, 11], "meadow")))], &[]);
        choose(&mut a, ERef::relation(90), true);
        let mut a = restart(&a);
        save(&mut a, vec![ring()], &[]);
        choose(&mut a, ERef::way(10), false);
        assert!(!a.store.cur.contains(ERef::relation(90)), "{} -> {:?}", a.status, changes(&a));
    }

    #[test]
    fn a_moved_vertex_keeps_its_place_over_a_restart_between_two_choices() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(2, 0.0029, 0.0009);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        let road = || (ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)));
        save(&mut a, vec![road(), (ERef::node(2), None)], &[]);
        choose(&mut a, ERef::node(2), false);
        let mut a = restart(&a);
        a.merge_remote(vec![road()], Graph::default(), vec![2]);
        choose(&mut a, ERef::way(10), true);
        let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[2]];
        assert_eq!((n.lon, n.lat), (0.0029, 0.0009));
    }

    #[test]
    fn f1_an_edit_undone_and_redone_is_not_dropped_by_another_choice() {
        let (shop, road) = (ERef::node(9), |name| [("highway", "residential"), ("name", name)]);
        let mut a = app(vec![way(10, 1, &[1, 2], &road("Old")), nd(9, 1, &[("shop", "bakery")])]);
        a.store.set_tags(ERef::way(10), tg(&road("Mine")));
        a.store.set_tags(shop, tg(&[("shop", "bakery"), ("opening_hours", "24/7")]));
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 2], &road("Theirs")))), (shop, None)], &[]);
        a.store.undo();
        a.after_history();
        a.store.redo();
        a.after_history();
        assert!(changes(&a).contains(&(ChangeKind::Modify, shop)));
        choose(&mut a, ERef::way(10), true);
        assert!(changes(&a).contains(&(ChangeKind::Modify, shop)) || a.status.contains("node 9"), "{} -> {:?}", a.status, changes(&a));
    }

    #[test]
    fn f2_a_road_drawn_after_the_choice_stays_where_it_was_drawn() {
        let road = |name| [("highway", "residential"), ("name", name)];
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[4, 5], &road("Old"))]);
        a.store.move_node(2, 0.0029, 0.0009);
        a.store.set_tags(ERef::way(11), tg(&road("Mine")));
        save(&mut a, vec![(ERef::node(2), None), (ERef::way(11), Some(way(11, 2, &[4, 5], &road("Theirs"))))], &[]);
        choose(&mut a, ERef::node(2), false);
        let seen = (a.store.cur.nodes[&2].lon, a.store.cur.nodes[&2].lat);
        let end = a.store.add_node(0.002, 0.005, Tags::new());
        let mine = a.store.start_way(2, end);
        choose(&mut a, ERef::way(11), true);
        let n = &a.store.cur.nodes[&a.store.cur.ways[&mine].nodes[0]];
        assert_eq!((n.lon, n.lat), seen, "node {}, {}", n.id, a.status);
    }

    #[test]
    fn a_drag_after_undoing_use_theirs_is_where_the_road_goes() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.move_node(2, 0.0021, 0.0001);
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD))), (ERef::node(2), None)], &[]);
        choose(&mut a, ERef::node(2), false);
        a.store.undo();
        a.after_history();
        a.store.move_node(2, 0.0029, 0.0009);
        choose(&mut a, ERef::way(10), true);
        let n = &a.store.cur.nodes[&a.store.cur.ways[&10].nodes[2]];
        assert_eq!((n.lon, n.lat), (0.0029, 0.0009));
    }

    #[test]
    fn f3_undo_leaves_no_loose_points_of_a_road_that_cannot_return() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.insert_node(10, 0, 0.0015, 0.0).unwrap();
        save(&mut a, vec![(ERef::way(10), None)], &[]);
        choose(&mut a, ERef::way(10), false);
        assert!(changes(&a).is_empty());
        a.store.undo();
        a.after_history();
        assert!(changes(&a).is_empty(), "{:?}", changes(&a));
    }

    #[test]
    fn f4_restored_edits_leave_a_loaded_road_whole() {
        let mut a = app(vec![way(11, 1, &[7, 9], ROAD)]);
        a.store.delete(ERef::way(11));
        let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
        let text = serde_json::to_string(&crate::app::saved_edits::EditsFile::from_store(&a.store, &server, None, 0)).unwrap();
        let file = || serde_json::from_str::<crate::app::saved_edits::EditsFile>(&text).unwrap();
        let now = || {
            let mut g = Graph::default();
            (1..=9).map(|i| nd(i, 1, &[])).chain([way(11, 1, &[7, 9], ROAD), way(12, 1, &[8, 9], ROAD)]).for_each(|e| g.put(e));
            g
        };
        // Restored first, loaded then: whole.
        let mut b = crate::app::test_app();
        file().restore_into(&mut b.store, None).unwrap();
        b.store.merge_loaded(now());
        assert!(b.store.cur.nodes.contains_key(&9));
        // Loaded first, restored then.
        let mut b = crate::app::test_app();
        b.store.merge_loaded(now());
        file().restore_into(&mut b.store, None).unwrap();
        assert!(b.store.cur.ways[&12].nodes.iter().all(|n| b.store.cur.nodes.contains_key(n)), "way 12 {:?} lacks a node", b.store.cur.ways[&12].nodes);
    }

    #[test]
    fn a_restore_over_a_loaded_map_leaves_whole_ways() {
        let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
        a.store.delete(ERef::node(9));
        let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
        let file = crate::app::saved_edits::EditsFile::from_store(&a.store, &server, None, 0);
        let mut b = app(vec![way(10, 2, &[1, 9, 2], ROAD)]);
        file.restore_into(&mut b.store, None).unwrap();
        whole(&mut b);
    }

    #[test]
    fn a_point_that_is_back_on_the_server_is_used_again() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), named(11, 1, &[4, 5], "Old")]);
        a.store.set_tags(ERef::way(10), tg(&[("highway", "primary")]));
        a.store.set_tags(ERef::way(11), tg(&[("highway", "residential"), ("name", "Mine")]));
        a.merge_remote(vec![(ERef::way(10), Some(way(10, 2, &[1, 3], &[("highway", "service")])))], Graph::default(), vec![2]);
        choose(&mut a, ERef::way(10), false);
        let mut b = restart(&a);
        let mut g = Graph::default();
        [node(1), node(2), node(3), way(20, 1, &[2, 3], ROAD)].into_iter().for_each(|e| g.put(e));
        b.store.merge_loaded(g);
        let end = b.store.add_node(0.0, 0.01, Tags::new());
        let mine = b.store.start_way(2, end);
        save(&mut b, vec![(ERef::way(11), Some(way(11, 2, &[4, 5], &[("highway", "residential"), ("name", "Old"), ("lit", "yes")])))], &[]);
        assert_eq!(b.store.cur.ways[&mine].nodes, [2, end], "{}", b.status);
    }

    #[test]
    fn a_tile_is_quick_after_undoing_a_deletion() {
        let mut g = Graph::default();
        for id in 10..=200_010 {
            g.put(Entity::Node(Node { id, version: 1, lon: (id % 4000) as f64 * 0.0001, lat: (id / 4000) as f64 * 0.0001, tags: Tags::new() }));
        }
        for w in 1..=20_000 {
            g.put(way(w, 1, &(w * 10..=w * 10 + 10).collect::<Vec<_>>(), ROAD));
        }
        let mut a = crate::app::test_app();
        a.store.merge_loaded(g);
        for i in 0..500 {
            if i % 5 == 0 {
                a.store.set_tags_many("many", (0..400).map(|k| (ERef::way(i * 30 + k + 1), tg(&[("name", &format!("s{i}"))]))).collect());
            } else {
                a.store.insert_node(15_000 + i, 3, 0.1, 0.1);
            }
        }
        let tile = |a: &mut App, id: Id| {
            let mut g = Graph::default();
            g.put(node(id));
            let t = std::time::Instant::now();
            a.store.merge_loaded(g);
            t.elapsed()
        };
        let before = (0..5).map(|i| tile(&mut a, 9_000_000 + i)).min().unwrap();
        a.store.delete(ERef::way(19_000));
        a.store.undo();
        let after = (5..10).map(|i| tile(&mut a, 9_000_000 + i)).min().unwrap();
        assert!(after < before * 20, "{before:?}, then {after:?} for each tile");
    }

    #[test]
    fn a_page_that_is_not_the_answer_deletes_no_points() {
        use crate::osm::api::tests::{api, serve_seen};
        for body in ["<html><body>Sign in to the wifi</body></html>", r#"<osm><node id="1" version="1" lat="0.001" lon="0.001"/>"#] {
            let mut a = app(vec![way(10, 1, &[1, 2], ROAD)]);
            let end = a.store.add_node(0.0, 0.01, Tags::new());
            let new = a.store.start_way(2, end);
            a.store.set_tags(ERef::way(new), tg(ROAD));
            let (url, _) = serve_seen(vec![(200, body)]);
            a.api = api(url);
            a.start_upload(egui::Context::default());
            match a.rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap() {
                Msg::Remote { remote, nodes, gone, .. } => a.merge_remote(remote, nodes, gone),
                Msg::Uploaded { result, .. } => assert!(result.is_err()),
                _ => panic!(),
            }
            assert_eq!(a.store.cur.ways[&new].nodes, [2, end], "{body}: {}", a.status);
        }
    }

    #[test]
    fn a_line_begun_on_a_point_the_server_deleted_has_its_nodes() {
        let mut a = app(Vec::new());
        let new = a.store.start_way(1, 2);
        a.store.set_tags(ERef::way(new), tg(ROAD));
        a.mode = Mode::DrawLine { way: None, last: Some(1), area: false };
        a.merge_remote(Vec::new(), Graph::default(), vec![1]);
        a.cam = Camera::new(0.0052, 0.0052, 18.0);
        a.index.rebuild(&a.store);
        a.on_click(crate::geo::project(0.0052, 0.0052), true, false);
        whole(&mut a);
    }

    #[test]
    fn f5_the_status_names_replaced_points_beside_a_merge() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[4, 5], ROAD)]);
        let end = a.store.add_node(0.002, 0.005, Tags::new());
        let mine = a.store.start_way(2, end);
        a.store.set_tags(ERef::way(11), tg(&[("highway", "residential"), ("name", "Mine")]));
        let theirs = way(11, 2, &[4, 5], &[("highway", "residential"), ("surface", "asphalt")]);
        a.merge_remote(vec![(ERef::way(11), Some(theirs))], Graph::default(), vec![2]);
        assert!(a.conflicts.is_empty() && a.store.cur.ways[&mine].nodes[0] < 0 && a.store.cur.ways[&10].nodes == [1, 2, 3]);
        assert!(a.status.contains("new ones take their place"), "{}", a.status);
    }

    pub(super) fn named(id: Id, version: u32, nodes: &[Id], name: &str) -> Entity {
        way(id, version, nodes, &[("highway", "residential"), ("name", name)])
    }

    #[test]
    fn a_deletion_you_kept_stays_at_the_next_save_too() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3, 1], &[]), way(11, 1, &[4, 5, 6, 4], &[]), mp(1, &[10, 11], "grass")]);
        a.store.delete(ERef::relation(90));
        save(&mut a, vec![(ERef::relation(90), Some(mp(2, &[10, 11], "meadow")))], &[]);
        choose(&mut a, ERef::relation(90), true);
        // Upload again: someone has tagged ring 10 meanwhile.
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 2, 3, 1], &[("note", "x")])))], &[]);
        choose(&mut a, ERef::way(10), false);
        assert!(!a.store.cur.contains(ERef::relation(90)), "{} -> {:?}", a.status, changes(&a));
    }

    #[test]
    fn redo_after_a_clean_merge_keeps_their_point() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.set_tags(ERef::way(10), tg(&[("highway", "residential"), ("lit", "yes")]));
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.undo();
        // Someone put node 9 into the road.
        save(&mut a, vec![(ERef::way(10), Some(way(10, 2, &[1, 2, 9, 3], ROAD)))], &[9]);
        assert!(a.conflicts.is_empty());
        a.store.redo();
        assert!(a.store.cur.ways[&10].nodes.contains(&9), "{:?}, never asked", a.store.cur.ways[&10].nodes);
    }
}

#[cfg(test)]
mod returned_point_tests {
    use super::decision_step_tests::{named, restart};
    use super::save_conflict_tests::*;
    use super::*;
    use crate::app::saved_edits::EditsFile;

    #[test]
    fn keep_mine_for_the_name_keeps_their_new_course_after_the_vertex_was_decided() {
        let named = |name| [("highway", "residential"), ("name", name)];
        for vertex_first in [false, true] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], &named("Old"))]);
            a.store.set_tags(ERef::way(10), tg(&named("Mine")));
            a.store.set_tags(ERef::node(2), tg(&[("highway", "crossing")]));
            // They lead the road round by 7 and 8, delete 2, and name the road.
            save(&mut a, vec![(ERef::node(2), None), (ERef::way(10), Some(way(10, 2, &[1, 7, 8, 3], &named("Theirs"))))], &[7, 8]);
            assert_eq!(a.conflicts[1].reasons, ["tag name: yours \"Mine\", server \"Theirs\""], "only the name is asked about");
            for (r, keep) in if vertex_first { [(ERef::node(2), false), (ERef::way(10), true)] } else { [(ERef::way(10), true), (ERef::node(2), false)] } {
                choose(&mut a, r, keep);
            }
            let w = &a.store.cur.ways[&10];
            assert_eq!(w.tags["name"], "Mine");
            assert_eq!(w.nodes, [1, 7, 8, 3], "vertex first: {vertex_first}");
        }
    }

    #[test]
    fn a_point_that_is_back_is_used_again_when_the_map_loaded_before_restore() {
        let named = |name| [("highway", "residential"), ("name", name)];
        for map_first in [false, true] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[4, 5], &named("Old"))]);
            a.store.set_tags(ERef::way(10), tg(&[("highway", "primary")]));
            a.store.set_tags(ERef::way(11), tg(&named("Mine")));
            a.merge_remote(vec![(ERef::way(10), Some(way(10, 2, &[1, 3], &[("highway", "service")])))], Graph::default(), vec![2]);
            choose(&mut a, ERef::way(10), false);
            let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
            let text = serde_json::to_string(&EditsFile::from_store(&a.store, &server, None, 0)).unwrap();
            let file: EditsFile = serde_json::from_str(&text).unwrap();
            // The deletion was reverted: point 2 is there again, with a road on it.
            let mut now = Graph::default();
            [node(1), node(2), node(3), way(20, 1, &[2, 3], ROAD)].into_iter().for_each(|e| now.put(e));
            let mut b = crate::app::test_app();
            if map_first { b.store.merge_loaded(now.clone()); }
            file.restore_into(&mut b.store, None).unwrap();
            if !map_first { b.store.merge_loaded(now); }
            let end = b.store.add_node(0.0, 0.01, Tags::new());
            let mine = b.store.start_way(2, end);
            let lit = [("highway", "residential"), ("name", "Old"), ("lit", "yes")];
            save(&mut b, vec![(ERef::way(11), Some(way(11, 2, &[4, 5], &lit)))], &[]);
            assert_eq!(b.store.cur.ways[&mine].nodes, [2, end], "map first: {map_first}; {}", b.status);
        }
    }

    #[test]
    fn the_status_says_points_were_replaced_only_when_they_were() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.set_tags(ERef::way(10), tg(&[("highway", "residential"), ("name", "Mine")]));
        // Someone took vertex 2 out of the road and deleted it.
        a.merge_remote(vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)))], Graph::default(), vec![2]);
        assert!(a.conflicts.is_empty());
        assert_eq!(a.store.cur.ways[&10].nodes, [1, 3], "it is as they left it, with no new point");
        assert!(!a.status.contains("new ones take their place"), "{}", a.status);
    }

    /// Every order of the two decisions, with and without an undo and redo or
    /// a restart between them, gives the same map and the same upload.
    #[test]
    fn a_road_you_only_tagged_takes_their_course_in_every_order() {
        let named = |name| [("highway", "residential"), ("name", name)];
        for drag in [false, true] {
            for theirs in [&[1, 7, 8, 3][..], &[1, 3]] {
                let server = || vec![(ERef::node(2), None), (ERef::way(10), Some(way(10, 2, theirs, &named("Theirs"))))];
                let mut first: Option<(Graph, Vec<(ChangeKind, ERef)>)> = None;
                for vertex_first in [false, true] {
                    for between in 0..3 {
                        let mut a = app(vec![way(10, 1, &[1, 2, 3], &named("Old"))]);
                        a.store.set_tags(ERef::way(10), tg(&named("Mine")));
                        if drag {
                            a.store.move_node(2, 0.0021, 0.0021);
                        } else {
                            a.store.set_tags(ERef::node(2), tg(&[("highway", "crossing")]));
                        }
                        save(&mut a, server(), &[7, 8]);
                        let order = if vertex_first { [(ERef::node(2), false), (ERef::way(10), true)] } else { [(ERef::way(10), true), (ERef::node(2), false)] };
                        choose(&mut a, order[0].0, order[0].1);
                        if between == 1 {
                            a.store.undo();
                            a.after_history();
                            a.store.redo();
                            a.after_history();
                        } else if between == 2 {
                            a = restart(&a);
                            let mut g = Graph::default();
                            [1, 3, 7, 8].into_iter().for_each(|n| g.put(node(n)));
                            a.store.merge_loaded(g);
                        }
                        // The next Upload asks again where a restart forgot.
                        if !a.conflicts.iter().any(|c| c.r == order[1].0) {
                            let asked = server().into_iter().filter(|x| x.0 == order[1].0).collect();
                            save(&mut a, asked, &[7, 8]);
                        }
                        choose(&mut a, order[1].0, order[1].1);
                        whole(&mut a);
                        assert!(a.conflicts.is_empty() && a.store.cur.ways[&10].nodes == theirs, "{:?}", a.store.cur.ways[&10].nodes);
                        let mut map = (*a.store.cur).clone();
                        // Nodes loaded or not by the way here.
                        map.nodes.retain(|n, _| theirs.contains(n));
                        let got = (map, changes(&a));
                        let want = first.get_or_insert_with(|| got.clone());
                        assert!(got.0.ways == want.0.ways && got.0.nodes == want.0.nodes && got.1 == want.1, "drag {drag}, vertex first {vertex_first}, between {between}: {:?} {:?}", got.1, want.1);
                    }
                }
            }
        }
    }

    /// A node you dragged and they deleted, its road decided first: after a
    /// restart the next Upload asks about it again, and can finish.
    #[test]
    fn a_dragged_node_they_deleted_is_asked_about_again_after_a_restart() {
        use crate::osm::api::tests::{api, serve_seen};
        let named = |name| [("highway", "residential"), ("name", name)];
        let mut a = app(vec![way(10, 1, &[1, 2, 3], &named("Old"))]);
        a.store.set_tags(ERef::way(10), tg(&named("Mine")));
        a.store.move_node(2, 0.0021, 0.0021);
        save(&mut a, vec![(ERef::node(2), None), (ERef::way(10), Some(way(10, 2, &[1, 3], &named("Theirs"))))], &[]);
        choose(&mut a, ERef::way(10), true);
        let mut a = restart(&a);
        const ROAD_10: &str = r#"<osm><node id="1" version="1" lat="0.001" lon="0.001"/><node id="3" version="1" lat="0" lon="0.003"/><way id="10" version="2"><nd ref="1"/><nd ref="3"/><tag k="highway" v="residential"/><tag k="name" v="Theirs"/></way></osm>"#;
        let holds = r#"<osm><changeset id="42" changes_count="1"/></osm>"#;
        let diff = r#"<diffResult><way old_id="10" new_id="10" new_version="3"/></diffResult>"#;
        let (url, seen) = serve_seen(vec![(410, ""), (200, ROAD_10), (200, ROAD_10), (200, "42"), (200, diff), (200, ""), (200, holds)]);
        a.api = api(url);
        let answer = |a: &mut App| {
            a.start_upload(egui::Context::default());
            assert!(a.uploading, "{}", a.status);
            a.rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap()
        };
        let Msg::Remote { remote, nodes, gone, .. } = answer(&mut a) else { panic!("uploaded: {:?}", seen.lock().unwrap()) };
        a.uploading = false;
        a.merge_remote(remote, nodes, gone);
        choose(&mut a, ERef::node(2), false);
        let Msg::Uploaded { result, .. } = answer(&mut a) else { panic!("asked again: {:?}", seen.lock().unwrap()) };
        assert!(result.is_ok(), "{:?}: {:?}", result.err(), seen.lock().unwrap());
    }

    #[test]
    fn the_status_of_a_node_that_stays_has_single_full_stops() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[4, 5], ROAD)]);
        a.store.move_node(2, 0.0021, 0.0021);
        a.store.set_tags(ERef::way(11), tg(&[("highway", "primary")]));
        a.store.merge_last_two("Both");
        save(&mut a, vec![(ERef::node(2), None)], &[]);
        choose(&mut a, ERef::node(2), false);
        assert!(a.status.ends_with("still uses it. Other changes from the same edit are still to be saved: way 11."), "{}", a.status);
    }

    #[test]
    fn a_decision_that_puts_a_new_point_in_says_so() {
        for (decided, keep) in [(ERef::way(10), true), (ERef::node(2), false)] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
            a.store.insert_node(10, 0, 0.0015, 0.0);
            a.store.move_node(2, 0.0021, 0.0021);
            save(&mut a, vec![(ERef::node(2), None), (ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)))], &[]);
            assert!(!a.status.contains("new ones take their place"), "{}", a.status);
            choose(&mut a, decided, keep);
            assert!(a.status.ends_with(". Points you use were deleted on the server; new ones take their place."), "{}", a.status);
        }
    }

    #[test]
    fn a_point_the_check_finds_is_used_again_and_keeps_its_stand_in() {
        let lit = [("highway", "residential"), ("name", "Old"), ("lit", "yes")];
        let named = |name| [("highway", "residential"), ("name", name)];
        let mut a = app(vec![way(11, 1, &[4, 5], &named("Old")), way(20, 1, &[2, 6], ROAD)]);
        a.store.set_tags(ERef::way(11), tg(&named("Mine")));
        let end = a.store.add_node(0.0, 0.01, Tags::new());
        let side = a.store.start_way(2, end);
        a.merge_remote(Vec::new(), Graph::default(), vec![2]);
        let stand_in = a.store.gone[&2].id;
        assert_eq!(a.store.cur.ways[&side].nodes, [stand_in, end]);
        assert!(a.status.contains("new ones take their place"), "{}", a.status);
        a.store.delete(ERef::way(side));
        // The deletion was reverted: the check asks about point 2 and finds it.
        let other = a.store.add_node(0.0, 0.012, Tags::new());
        let mine = a.store.start_way(2, other);
        save(&mut a, vec![(ERef::way(11), Some(way(11, 2, &[4, 5], &lit)))], &[]);
        assert_eq!(a.store.cur.ways[&mine].nodes, [2, other], "{}", a.status);
        // And deleted once more, after a restart.
        let mut b = restart(&a);
        let mut g = Graph::default();
        [node(2), node(6), way(20, 1, &[2, 6], ROAD)].into_iter().for_each(|e| g.put(e));
        b.store.merge_loaded(g);
        b.merge_remote(Vec::new(), Graph::default(), vec![2]);
        assert_eq!(b.store.cur.ways[&mine].nodes, [stand_in, other]);
    }

    /// The reviewer's case of the last round, whose stand-in is still in the
    /// history.
    #[test]
    fn a_point_that_arrives_is_used_again_though_the_history_has_its_stand_in() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), named(11, 1, &[4, 5], "Old")]);
        a.store.insert_node(10, 0, 0.0015, 0.0);
        a.store.set_tags(ERef::way(11), tg(&[("highway", "residential"), ("name", "Mine")]));
        a.merge_remote(vec![(ERef::way(10), Some(way(10, 2, &[1, 3], ROAD)))], Graph::default(), vec![2]);
        choose(&mut a, ERef::way(10), false);
        let mut b = restart(&a);
        let mut g = Graph::default();
        [node(1), node(2), node(3), way(20, 1, &[2, 3], ROAD)].into_iter().for_each(|e| g.put(e));
        b.store.merge_loaded(g);
        let end = b.store.add_node(0.0, 0.01, Tags::new());
        let mine = b.store.start_way(2, end);
        save(&mut b, vec![(ERef::way(11), Some(way(11, 2, &[4, 5], &[("highway", "residential"), ("name", "Old"), ("lit", "yes")])))], &[]);
        assert_eq!(b.store.cur.ways[&mine].nodes, [2, end], "{}", b.status);
    }
}

#[cfg(test)]
mod moved_then_deleted_tests {
    use super::save_conflict_tests::*;
    use super::*;

    #[test]
    fn a_point_that_returns_with_their_road_is_where_they_have_it() {
        // You move a road, then delete it after all.
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD), way(11, 1, &[5, 6], ROAD)]);
        let was: Vec<_> = [1, 2, 3].map(|n| (ERef::node(n), a.store.cur.get(ERef::node(n)))).to_vec();
        for n in [1, 2, 3] {
            let mut x = a.store.cur.nodes[&n].clone();
            x.lon += 0.0005;
            a.store.set_live(Entity::Node(x));
        }
        a.store.commit_applied("Move", was);
        a.store.delete(ERef::way(10));
        a.store.set_tags(ERef::way(11), tg(&[("highway", "residential"), ("name", "Mine")]));
        // Meanwhile somebody joins road 11 to the old road's end.
        save(&mut a, vec![(ERef::way(11), Some(way(11, 2, &[5, 6, 3], ROAD)))], &[3, 5, 6]);
        assert!(a.conflicts.is_empty());
        let n = &a.store.cur.nodes[&3];
        assert_eq!(n.lon, 0.003, "road 11's end moves: {:?}", changes(&a));
    }

    #[test]
    fn a_tile_with_a_road_on_a_point_you_moved_and_deleted() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(3, 0.0035, 0.0);
        a.store.delete(ERef::way(10));
        let mut g = Graph::default();
        [node(3), node(8), way(12, 1, &[3, 8], ROAD)].into_iter().for_each(|e| g.put(e));
        a.store.merge_loaded(g);
        assert!(!changes(&a).contains(&(ChangeKind::Modify, ERef::node(3))), "road 12's end is moved: {:?}", changes(&a));
    }

    /// Tags as well as a move, at every undo and redo position, with a newer
    /// server copy merged in between, and the road arriving after a restart.
    #[test]
    fn a_needed_point_is_as_loaded_from_the_step_that_deleted_it_on() {
        let road = || {
            let mut g = Graph::default();
            [node(3), node(8), way(12, 1, &[3, 8], ROAD)].into_iter().for_each(|e| g.put(e));
            g
        };
        for newer in [false, true] {
            let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
            a.store.set_tags(ERef::node(3), tg(&[("noexit", "yes")]));
            a.store.move_node(3, 0.0035, 0.0);
            a.store.delete(ERef::way(10));
            a.store.add_node(0.0, 0.01, tg(&[("amenity", "bench")]));
            let server = crate::osm::api::Server { name: "Test".into(), url: "http://localhost:3000".into(), ..Default::default() };
            let text = serde_json::to_string(&crate::app::saved_edits::EditsFile::from_store(&a.store, &server, None, 0)).unwrap();
            let mut b = crate::app::test_app();
            serde_json::from_str::<crate::app::saved_edits::EditsFile>(&text).unwrap().restore_into(&mut b.store, None).unwrap();
            b.store.merge_loaded(road());
            let mut loaded = b.store.base.nodes[&3].clone();
            if newer {
                loaded.version = 2;
                loaded.tags = tg(&[("barrier", "gate")]);
                save(&mut b, vec![(ERef::node(3), Some(Entity::Node(loaded.clone())))], &[]);
                loaded = b.store.base.nodes[&3].clone();
                assert_eq!(loaded.version, 2);
            }
            for position in [4, 2, 3, 0, 4, 1, 3] {
                b.store.jump_to(position);
                let n = &b.store.cur.nodes[&3];
                if position >= 3 {
                    assert_eq!(*n, loaded, "position {position}, newer {newer}");
                    assert!(!changes(&b).iter().any(|c| c.1 == ERef::node(3)), "position {position}");
                } else {
                    assert_eq!(n.lon, if position == 2 { 0.0035 } else { 0.003 }, "position {position}, newer {newer}");
                }
            }
        }
    }
}

#[cfg(test)]
mod both_deleted_tests {
    use super::save_conflict_tests::*;
    use super::*;

    #[test]
    fn a_point_both_deleted_stays_deleted() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(2, 0.0021, 0.0001);
        save(&mut a, vec![(ERef::node(2), None)], &[]);
        a.store.delete(ERef::node(2));
        a.drop_settled_conflicts();
        // Nothing is left to decide: the conflict goes by itself.
        assert!(a.conflicts.is_empty());
        assert!(!a.store.cur.contains(ERef::node(2)), "{}", a.status);
    }

    /// The button may be pressed before the list is looked over.
    #[test]
    fn use_theirs_on_a_point_both_deleted_does_nothing_to_the_map() {
        let mut a = app(vec![way(10, 1, &[1, 2, 3], ROAD)]);
        a.store.move_node(2, 0.0021, 0.0001);
        save(&mut a, vec![(ERef::node(2), None)], &[]);
        a.store.delete(ERef::node(2));
        let steps = a.store.undo.len();
        choose(&mut a, ERef::node(2), false);
        assert!(!a.store.cur.contains(ERef::node(2)), "{}", a.status);
        assert!(a.store.undo.len() <= steps, "a step for nothing");
        assert_eq!(a.status, "Use the server's version of node 2");
        whole(&mut a);
    }
}
