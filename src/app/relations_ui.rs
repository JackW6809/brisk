//! The feature editor's "Relations" and "Members" sections: membership
//! rows, member rows, roles and where a new member way is inserted.

use super::*;
use egui::RichText;

impl App {
    // ------------------------------------------------------------ relations

    fn relation_label(&self, rel: &crate::osm::Relation) -> String {
        use crate::presets::Geom;
        let kind = self
            .presets
            .match_tags(&rel.tags, Geom::Relation)
            .or_else(|| self.presets.match_tags(&rel.tags, Geom::Area))
            .map(|i| self.presets.get(i).name.clone())
            .unwrap_or_else(|| "Relation".into());
        match rel.tags.get("name").or_else(|| rel.tags.get("ref")) {
            Some(n) => format!("{n} ({kind})"),
            None => format!("{kind} {}", rel.id),
        }
    }

    /// A node member as iD lists it: its preset ("Maximum Speed
    /// Sign", "Point"), then its name if it has one.
    fn node_member_label(&self, n: &crate::osm::Node) -> String {
        let geom = if self.is_pin(n.id) || self.point_as_vertex(n.id) { crate::presets::Geom::Point } else { crate::presets::Geom::Vertex };
        let preset = self
            .presets
            .match_tags(&n.tags, geom)
            .or_else(|| self.presets.match_tags(&n.tags, crate::presets::Geom::Point))
            .map(|i| self.presets.get(i).name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Point".into());
        match n.tags.get("name") {
            Some(name) if !name.is_empty() => format!("{preset} {name}"),
            _ => preset,
        }
    }

    /// iD's "Relations" (memberships) and, for a relation, "Members" sections.
    pub(super) fn relations_ui(&mut self, ui: &mut egui::Ui, r: ERef, e: &Entity) {
        let enabled = self.can_edit();
        let mut select = None;
        let mut new_rel: Option<crate::osm::Relation> = None;
        let mut remove_member: Option<(Id, usize)> = None;

        if let Entity::Relation(rel) = e {
            egui::CollapsingHeader::new(RichText::new(format!("Members ({})", rel.members.len())).strong())
                .default_open(true)
                .show(ui, |ui| {
                    let mut remove = None;
                    for (i, m) in rel.members.iter().enumerate().take(200) {
                        ui.horizontal(|ui| {
                            let label = match m.kind {
                                Kind::Way => self.store.cur.ways.get(&m.id).map(crate::validate::describe_way),
                                Kind::Node => self.store.cur.nodes.get(&m.id).map(|n| self.node_member_label(n)),
                                Kind::Relation => self.store.cur.relations.get(&m.id).map(|x| self.relation_label(x)),
                            };
                            let loaded = label.is_some();
                            let text = label.unwrap_or_else(|| format!("{} {} (not loaded)", m.kind.as_str(), m.id));
                            if ui.add_enabled(loaded, egui::Link::new(text)).on_hover_text("Select").clicked() {
                                select = Some(ERef { kind: m.kind, id: m.id });
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add_enabled(enabled, egui::Button::new("×").small()).on_hover_text("Remove from relation").clicked() {
                                    remove = Some(i);
                                }
                                if let Some(new_role) = self.role_box(ui, rel.id, i, &m.role, enabled) {
                                    new_rel = with_role(&self.store, rel.id, i, new_role);
                                }
                            });
                        });
                    }
                    if rel.members.len() > 200 {
                        ui.small(format!("… and {} more", rel.members.len() - 200));
                    }
                    if let Some(i) = remove {
                        remove_member = Some((rel.id, i));
                    }
                });
        }

        // Relations this feature is in.
        let parents: Vec<crate::osm::Relation> = self
            .store
            .cur
            .relations
            .values()
            .filter(|rel| rel.members.iter().any(|m| m.kind == r.kind && m.id == r.id))
            .cloned()
            .collect();
        egui::CollapsingHeader::new(RichText::new(format!("Relations ({})", parents.len())).strong())
            .default_open(!parents.is_empty())
            .show(ui, |ui| {
                for rel in &parents {
                    for (i, m) in rel.members.iter().enumerate() {
                        if m.kind != r.kind || m.id != r.id {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            if ui.link(self.relation_label(rel)).on_hover_text("Select the relation").clicked() {
                                select = Some(ERef::relation(rel.id));
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add_enabled(enabled, egui::Button::new("×").small()).on_hover_text("Remove from this relation").clicked() {
                                    remove_member = Some((rel.id, i));
                                }
                                if let Some(role) = self.role_box(ui, rel.id, i, &m.role, enabled) {
                                    new_rel = with_role(&self.store, rel.id, i, role);
                                }
                            });
                        });
                    }
                }
                // Add to a relation: the loaded relations with a name, nearest first.
                let mut choices: Vec<(String, Id)> = self
                    .store
                    .cur
                    .relations
                    .values()
                    .filter(|rel| !parents.iter().any(|p| p.id == rel.id) && rel.id != r.id)
                    .filter(|rel| rel.tags.contains_key("name") || rel.tags.contains_key("ref") || rel.tags.contains_key("type"))
                    .map(|rel| (self.relation_label(rel), rel.id))
                    .collect();
                choices.sort();
                choices.truncate(300);
                ui.add_enabled_ui(enabled, |ui| {
                    egui::ComboBox::from_id_salt("add_rel")
                        .selected_text("Add to a relation…")
                        .width(ui.available_width())
                        .height(300.0)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(false, RichText::new("New relation…").strong()).clicked() {
                                let id = self.store.new_id();
                                new_rel = Some(crate::osm::Relation {
                                    id,
                                    version: 0,
                                    members: vec![crate::osm::Member { kind: r.kind, id: r.id, role: String::new() }],
                                    tags: Tags::new(),
                                });
                                select = Some(ERef::relation(id));
                            }
                            for (label, id) in &choices {
                                if ui.selectable_label(false, label).clicked() {
                                    if let Some(rel) = self.store.cur.relations.get(id) {
                                        let mut rel2 = rel.clone();
                                        // Like iD's actionAddMember: a way goes next to the
                                        // member way it joins, so a route stays in order.
                                        let ends = |w: Id| self.store.cur.ways.get(&w).and_then(|w| Some((*w.nodes.first()?, *w.nodes.last()?)));
                                        let at = match r.kind {
                                            Kind::Way => ends(r.id).map(|e| member_insert_index(&rel2.members, e, ends)),
                                            _ => None,
                                        };
                                        let m = crate::osm::Member { kind: r.kind, id: r.id, role: String::new() };
                                        rel2.members.insert(at.unwrap_or(rel2.members.len()), m);
                                        new_rel = Some(rel2);
                                    }
                                }
                            }
                        });
                });
            });

        if let Some(rel) = new_rel {
            let rr = ERef::relation(rel.id);
            let label = if self.store.cur.relations.contains_key(&rel.id) { "Change relation members" } else { "New relation" };
            self.store.commit(label, vec![(rr, Some(Entity::Relation(rel)))]);
            self.role_buf.clear();
            self.status = format!("{label}: {rr}");
        }
        if let Some((rel, i)) = remove_member {
            self.store.remove_member(rel, i);
            self.role_buf.clear();
            self.status = format!("Removed a member of {}", ERef::relation(rel));
            if self.store.cur.get(r).is_none() {
                // The selected relation lost its last member and was deleted.
                self.deselect();
            }
        }
        if let Some(sel) = select {
            if self.store.cur.get(sel).is_some() {
                let view = self.view;
                if sel.kind != Kind::Relation {
                    self.zoom_to(sel, view);
                }
                self.select_listed(vec![sel]);
            }
        }
    }

    /// A small role text box; returns the new role when it was changed.
    fn role_box(&mut self, ui: &mut egui::Ui, rel: Id, i: usize, role: &str, enabled: bool) -> Option<String> {
        let buf = self.role_buf.entry((rel, i)).or_insert_with(|| role.to_string());
        let resp = ui.add_enabled(enabled, egui::TextEdit::singleline(buf).hint_text("role").desired_width(80.0));
        if resp.lost_focus() && buf.trim() != role {
            return Some(buf.trim().to_string());
        }
        if !resp.has_focus() && buf != role {
            *buf = role.to_string();
        }
        None
    }
}

/// The relation with a member's role changed, made from the stored one:
/// the panel's own copy can be older than an edit made in this same frame.
fn with_role(store: &crate::osm::Store, rel: Id, member: usize, role: String) -> Option<crate::osm::Relation> {
    let mut rel = store.cur.relations.get(&rel)?.clone();
    rel.members.get_mut(member)?.role = role;
    Some(rel)
}

/// Where a way joining a relation goes (iD's actionAddMember "sensible
/// insert"): next to a member way it shares an end node with, on the side
/// where that way's run of joined members ends, so a route's ways stay in
/// order. A way that joins none goes last.
fn member_insert_index(members: &[crate::osm::Member], new: (Id, Id), ends: impl Fn(Id) -> Option<(Id, Id)>) -> usize {
    let way_ends = |i: usize| members.get(i).filter(|m| m.kind == Kind::Way).and_then(|m| ends(m.id));
    let has = |a: (Id, Id), n: Id| a.0 == n || a.1 == n;
    let touch = |a: (Id, Id), b: (Id, Id)| has(b, a.0) || has(b, a.1);
    let mut fallback = None;
    for (i, _) in members.iter().enumerate() {
        let Some(e) = way_ends(i) else { continue };
        if !touch(e, new) {
            continue;
        }
        let next = way_ends(i + 1).filter(|n| touch(e, *n));
        let prev = if i > 0 { way_ends(i - 1).filter(|p| touch(e, *p)) } else { None };
        // The new way must meet the end of the run, not where this way
        // meets its neighbour.
        let meets_free_end = |other: Option<(Id, Id)>| [e.0, e.1].into_iter().any(|n| has(new, n) && !other.is_some_and(|o| has(o, n)));
        if next.is_none() && meets_free_end(prev) {
            return i + 1;
        }
        if prev.is_none() && meets_free_end(next) {
            return i;
        }
        fallback.get_or_insert(i + 1);
    }
    fallback.unwrap_or(members.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_way_joins_a_route_next_to_the_way_it_meets() {
        let m = |id: Id| crate::osm::Member { kind: Kind::Way, id, role: String::new() };
        // Ways 1-2-3 run nodes 10-11-12-13; a stop node first.
        let ends = |w: Id| match w {
            1 => Some((10, 11)),
            2 => Some((11, 12)),
            3 => Some((12, 13)),
            4 => Some((13, 14)),
            5 => Some((9, 10)),
            6 => Some((50, 51)),
            7 => Some((12, 60)),
            _ => None,
        };
        let stop = crate::osm::Member { kind: Kind::Node, id: 1, role: "stop".into() };
        let route = vec![stop, m(1), m(2), m(3)];
        // Continuing past the last way: after it.
        assert_eq!(member_insert_index(&route, (13, 14), ends), 4);
        // Before the first way: before it, after the stop.
        assert_eq!(member_insert_index(&route, (9, 10), ends), 1);
        // Joining nothing: at the end.
        assert_eq!(member_insert_index(&route, (50, 51), ends), 4);
        // A branch from the middle goes after a way it meets.
        assert_eq!(member_insert_index(&route, (12, 60), ends), 3);
        // Reversed member ways work too.
        let rev = |w: Id| ends(w).map(|(a, b)| (b, a));
        assert_eq!(member_insert_index(&[m(3), m(2), m(1)], (9, 10), rev), 3);
    }
}

#[cfg(test)]
mod inspector_fix_tests {
    use super::*;

    #[test]
    fn a_role_change_keeps_a_tag_change_made_just_before() {
        let mut store = crate::osm::Store::new();
        let node = store.add_node(0.0, 0.0, Tags::new());
        let id = store.new_id();
        let r = ERef::relation(id);
        let members = vec![crate::osm::Member { kind: Kind::Node, id: node, role: String::new() }];
        let rel = crate::osm::Relation { id, version: 0, members, tags: Tags::new() };
        store.commit("New relation", vec![(r, Some(Entity::Relation(rel)))]);
        // The panel copied the relation here; then a field changed a tag.
        let tags: Tags = [("type".to_string(), "route".to_string())].into_iter().collect();
        store.set_tags(r, tags.clone());
        let new = with_role(&store, id, 0, "stop".into()).unwrap();
        assert_eq!((new.tags, new.members[0].role.as_str()), (tags, "stop"));
    }
}
