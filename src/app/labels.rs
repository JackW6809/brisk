//! Map labels: road names along the roads, place names and speed signs, and
//! the per-data cache that places them.

use super::*;

impl App {
    /// Road names along the longest on-screen segment of each named way
    /// (zoom 16.5+), skipping any that would overlap one already placed.
    pub(super) fn draw_labels(&self, painter: &egui::Painter, rect: Rect) {
        *self.label_space.borrow_mut() = Placed::default();
        if self.cam.zoom < 16.5 {
            return;
        }
        let font = egui::FontId::proportional(12.0);
        let low = self.cam.zoom <= crate::render::low_zoom_threshold(unproject(self.cam.center).1);
        // Labels keep clear of the map controls and scale bar.
        let t_pre = Instant::now();
        let mut placed = Placed::from_rects(self.control_zones(rect));
        // Time spent per sub-step this frame (see LABEL_STEPS), for profiling.
        let times = std::cell::Cell::new([0.0_f32; LABEL_STEPS.len()]);
        let add_time = |i: usize, ms: f32| {
            let mut t = times.get();
            t[i] += ms;
            times.set(t);
        };
        // Keep every label off the pins and vertex icons (iD puts their boxes
        // in its collision tree before placing any label).
        if self.cam.zoom >= 16.0 {
            for i in self.pois_in_view(rect, 0.0) {
                let id = &self.pois[i].0;
                if let Some(n) = self.store.cur.nodes.get(id) {
                    let p = self.cam.to_screen(project(n.lon, n.lat), rect);
                    if rect.contains(p) && self.point_as_vertex(*id) {
                        placed.push(Rect::from_center_size(p, egui::vec2(16.0, 16.0)));
                    } else if rect.contains(p) {
                        placed.push(Rect::from_min_max(p - egui::vec2(9.0, 26.0), p + egui::vec2(9.0, 1.0)));
                    }
                }
            }
            if self.cam.zoom >= 17.0 {
                for i in self.icon_vertices_in_view(rect, 8.0) {
                    if let Some(n) = self.store.cur.nodes.get(&self.icon_vertices[i].0) {
                        let p = self.cam.to_screen(project(n.lon, n.lat), rect);
                        placed.push(Rect::from_center_size(p, egui::vec2(16.0, 16.0)));
                    }
                }
            }
        }
        add_time(0, ms_since(t_pre));
        // Which ways get a name, their order and widths only change with the
        // data or the map settings, so they are worked out once, not every
        // frame. Each frame then only looks at the ways near the view.
        let mut cache = self.label_cache.borrow_mut();
        // Normally built with the geometry; a drag's split geometry needs a fresh one.
        if cache.as_ref().is_none_or(|c| c.key != self.geo_gen) {
            let t = Instant::now();
            *cache = Some(LabelCache::build(&self.store, &self.features, self.geo_gen));
            self.label_build_ms.set(ms_since(t));
        }
        let cache = cache.as_ref().unwrap();
        // Ways being dragged or moved have left their cached boxes.
        let moving = |id: Id| self.drag_scope.as_ref().is_some_and(|s| s.ways.contains(&id));
        // Members of a hidden multipolygon aren't drawn.
        let hidden = |id: Id| id >= 0 && self.geo.hidden_ways.contains(&id);
        // The view in world metres, with the line grid's margin.
        let near = |margin: f32| {
            let r = rect.expand(margin);
            let (a, b) = (self.cam.to_world(r.left_top(), rect), self.cam.to_world(r.right_bottom(), rect));
            [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]
        };
        let overlaps = |bb: &[f64; 4], v: &[f64; 4]| bb[0] <= v[2] && bb[2] >= v[0] && bb[1] <= v[3] && bb[3] >= v[1];
        // Every drawn line on screen, with half its drawn width, so a name
        // can keep off other roads as well as other labels.
        // Built the first time a label needs it: a frame with no named road
        // near the view never pays for it.
        let grid_view = near(LineGrid::CELL);
        let line_grid = std::cell::OnceCell::new();
        let lines = || {
            line_grid.get_or_init(|| {
                let t = Instant::now();
                // One buffer for every line's screen points.
                let mut buf: Vec<Pos2> = Vec::new();
                let g = LineGrid::build(rect, |add| {
                    for l in cache.lines.iter().filter(|l| !hidden(l.way) && (overlaps(&l.bbox, &grid_view) || moving(l.way))) {
                        buf.clear();
                        if let Some(w) = self.store.cur.ways.get(&l.way) {
                            buf.extend(w.nodes.iter().filter_map(|n| self.node_world(*n)).map(|p| self.cam.to_screen(p, rect)));
                        }
                        add(&buf, if low { l.half.1 } else { l.half.0 });
                    }
                });
                add_time(1, ms_since(t));
                g
            })
        };
        let ppp_bits = painter.ctx().pixels_per_point().to_bits();
        // Each letter's size, kept between frames (the font is fixed).
        let char_size = |c: char| {
            let mut m = cache.chars.borrow_mut();
            if m.0 != ppp_bits {
                m.0 = ppp_bits;
                m.1.clear();
            }
            *m.1.entry(c).or_insert_with(|| painter.layout_no_wrap(c.to_string(), font.clone(), Color32::BLACK).size())
        };
        let view_world = near(0.0);
        // The straight and curved passes' own time, less the grid's.
        let mut pts: Vec<Pos2> = Vec::new();
        for l in cache.named.iter().filter(|l| overlaps(&l.bbox, &view_world) || l.ways.iter().any(|w| moving(*w))) {
            // The whole road, its pieces joined (see label_chains).
            pts.clear();
            pts.extend(l.nodes.iter().filter_map(|n| self.node_world(*n)).map(|p| self.cam.to_screen(p, rect)));
            if pts.len() < 2 {
                continue;
            }
            // Roads wholly off screen need no label work.
            if !Rect::from_points(&pts).intersects(rect) {
                continue;
            }
            // The name's size is laid out once per font scale, not per frame.
            let size = match l.size.get() {
                Some((p, s)) if p == ppp_bits => s,
                _ => {
                    let s = painter.layout_no_wrap(l.wide.clone(), font.clone(), Color32::BLACK).size();
                    l.size.set(Some((ppp_bits, s)));
                    s
                }
            };
            let casing = if low { l.half.1 } else { l.half.0 };
            // Every segment, cut to the view, longest first: the label goes on
            // the first that fits, so it doesn't vanish when the longest
            // segment runs off screen.
            let view = rect.shrink(4.0);
            let mut segs: Vec<(Pos2, Pos2)> = straight_runs(&pts, 3.0)
                .into_iter()
                .filter_map(|(a, b)| clip_segment(a, b, view))
                .filter(|(a, b)| a.distance(*b) >= size.x + 16.0)
                .collect();
            segs.sort_by(|x, y| y.0.distance(y.1).total_cmp(&x.0.distance(x.1)));
            // The middle of each stretch first, then further out (as iD
            // tries 50%, 45%, 55%, ... along a line), so a pin or another
            // label at the middle doesn't cost the road its name.
            let spots = segs.iter().flat_map(|&(a, b)| {
                let len = a.distance(b);
                let room = ((len - size.x - 16.0) / 2.0).max(0.0);
                [0.0_f32, -0.5, 0.5, -1.0, 1.0].map(move |k| (a, b, a.lerp(b, 0.5 + k * room / len.max(1.0))))
            });
            // Road names sit beside the road, clear of the casing, as the
            // other editors draw them: below the text first, else above it, at
            // each spot in turn, wherever the label clears other labels and
            // every drawn line. Only if no spot clears the lines does it go
            // over one (below the text, as before), so no road loses its name.
            let spots: Vec<_> = spots.collect();
            let clear = spots.iter().flat_map(|&(a, b, centre)| [1.0_f32, -1.0].map(move |side| (a, b, centre, side, true)));
            let fallback = spots.iter().map(|&(a, b, centre)| (a, b, centre, 1.0_f32, false));
            let mut done = false;
            let (t_straight, grid_before) = (Instant::now(), times.get()[1]);
            for (a, b, centre, side, avoid_lines) in clear.chain(fallback) {
                let mut ang = (b.y - a.y).atan2(b.x - a.x);
                if ang.abs() > std::f32::consts::FRAC_PI_2 {
                    ang += std::f32::consts::PI;
                }
                let rot = egui::emath::Rot2::from_angle(ang);
                let mid = centre + rot * egui::vec2(0.0, side * (casing + 2.0 + size.y / 2.0));
                // Axis-aligned box of the rotated label.
                let (c, s) = (ang.cos().abs(), ang.sin().abs());
                let half = egui::vec2(c * size.x + s * size.y, s * size.x + c * size.y) / 2.0 + egui::vec2(2.0, 2.0);
                let bounds = Rect::from_center_size(mid, half * 2.0);
                if !view.contains_rect(bounds) || placed.intersects(bounds) || (avoid_lines && lines().hits(mid, ang, size / 2.0 + egui::vec2(1.5, 1.5), bounds)) {
                    continue;
                }
                placed.push(bounds);
                map_label_wide(painter, mid - rot * (size / 2.0), &l.wide, &font, ang);
                done = true;
                break;
            }
            add_time(2, (ms_since(t_straight) - (times.get()[1] - grid_before)).max(0.0));
            // No straight stretch has room (a roundabout, a slip road, a
            // winding lane): bend the name along the road, as iD and other
            // editors do, beside it and clear of other labels.
            if !done {
                let (t_curved, grid_before) = (Instant::now(), times.get()[1]);
                for avoid_lines in [true, false] {
                    let line_hit = std::cell::Cell::new(false);
                    let found = curved_label(&pts, &l.wide, &char_size, casing, view, &placed, |m, a, h, b| {
                        let hit = avoid_lines && lines().hits(m, a, h, b);
                        line_hit.set(line_hit.get() | hit);
                        hit
                    });
                    if let Some(chars) = found {
                        // Every halo first, then the letters, so no
                        // letter's halo covers its neighbour.
                        let galleys: Vec<_> = chars.iter().map(|(.., ch)| painter.layout_no_wrap(ch.to_string(), font.clone(), Color32::BLACK)).collect();
                        for ((pos, ang, _, _), g) in chars.iter().zip(&galleys) {
                            map_label_halo(painter, *pos, g, *ang);
                        }
                        for ((pos, ang, bounds, _), g) in chars.into_iter().zip(galleys) {
                            placed.push(bounds);
                            map_label_ink(painter, pos, g, ang);
                        }
                        break;
                    }
                    // Nothing fitted and no line was in the way: leaving the
                    // lines out would find nothing either.
                    if !line_hit.get() {
                        break;
                    }
                }
                add_time(3, (ms_since(t_curved) - (times.get()[1] - grid_before)).max(0.0));
            }
        }

        // A plugin's road signs (speed limits): a round sign on the road, as
        // on a UK speed limit sign, on the longest stretch with room, after
        // the names.
        let t_speed = Instant::now();
        if self.plugins.iter().any(|p| p.road_signs_on(self)) {
            let font = egui::FontId::proportional(11.0);
            let view = rect.shrink(4.0);
            // Some data cuts roads into short pieces: one sign per speed every
            // ~150 points is enough, or the map fills with repeats.
            let mut shown_at: Vec<(Pos2, String)> = Vec::new();
            // Only the ways in view: every loaded way each frame grows
            // slower the longer the map is panned.
            let mut ways: Vec<_> = self
                .ways_in_view(rect, 0.0)
                .iter()
                .filter_map(|id| self.store.cur.ways.get(id))
                .filter(|w| w.id < 0 || self.features.way_shown(w.id, &w.tags, w.is_closed()))
                .filter_map(|w| self.plugins.iter().find_map(|p| p.road_signs(&w.tags)).map(|s| (w, s)))
                .collect();
            ways.sort_by_key(|(w, _)| (-style::way_style(&w.tags).rank, w.id));
            for (w, (fwd, back)) in ways {
                let pts = self.way_screen(w.id, rect);
                if !Rect::from_points(&pts).intersects(rect) {
                    continue;
                }
                // One sign when both directions agree; otherwise a sign for
                // each direction on its own side of the road (traffic keeps
                // left, as in the UK) with an arrow along its direction.
                let split = fwd != back;
                let key = format!("{fwd:?}|{back:?}");
                let signs: Vec<(String, f32)> = if split {
                    [(fwd, 1.0_f32), (back, -1.0)].into_iter().filter_map(|(t, s)| t.map(|t| (t, s))).collect()
                } else {
                    vec![(fwd.unwrap_or_default(), 0.0)]
                };
                let galleys: Vec<_> = signs.iter().map(|(t, _)| painter.layout_no_wrap(t.clone(), font.clone(), Color32::BLACK)).collect();
                let widths: Vec<f32> = galleys.iter().map(|g| (g.size().x + 8.0).max(20.0)).collect();
                let need = widths.iter().cloned().fold(0.0, f32::max) + if split { 22.0 } else { 8.0 };
                let casing = style::way_style(&w.tags).casing.map_or(4.0, |c| if low { c.w_lo } else { c.w }) / 2.0;
                let mut segs: Vec<(Pos2, Pos2)> = straight_runs(&pts, 3.0)
                    .into_iter()
                    .filter_map(|(a, b)| clip_segment(a, b, view))
                    .filter(|(a, b)| a.distance(*b) >= need)
                    .collect();
                segs.sort_by(|x, y| y.0.distance(y.1).total_cmp(&x.0.distance(x.1)));
                // The middle first, then other points along each stretch, so a
                // road name at the middle doesn't leave the road without a sign.
                let spots = segs.iter().flat_map(|(a, b)| [0.5_f32, 0.25, 0.75, 0.12, 0.88].map(move |t| (a.lerp(*b, t), (*b - *a).normalized())));
                for (c, dir) in spots {
                    let left = egui::vec2(dir.y, -dir.x);
                    // Each sign: its centre, its box, and its arrow (tip, base).
                    let parts: Vec<(Pos2, Rect, Option<(Pos2, Pos2)>)> = signs
                        .iter()
                        .zip(&widths)
                        .map(|((_, side), w)| {
                            let at = c + left * (*side * (casing + 12.0));
                            let r = Rect::from_center_size(at, egui::vec2(*w, 20.0));
                            let arrow = (*side != 0.0).then(|| {
                                let go = dir * *side;
                                let base = at + go * (w / 2.0 + 3.0);
                                (base + go * 14.0, base)
                            });
                            (at, r, arrow)
                        })
                        .collect();
                    let boxes: Vec<Rect> = parts
                        .iter()
                        .map(|(_, r, a)| match a {
                            Some((tip, base)) => r.union(Rect::from_two_pos(*tip, *base).expand(4.0)).expand(1.0),
                            None => r.expand(1.0),
                        })
                        .collect();
                    if boxes.iter().any(|b| !view.contains_rect(*b) || placed.intersects(*b))
                        || shown_at.iter().any(|(p, t)| *t == key && p.distance(c) < 150.0)
                    {
                        continue;
                    }
                    for b in boxes {
                        placed.push(b);
                    }
                    shown_at.push((c, key.clone()));
                    let red = Color32::from_rgb(0xE6, 0x35, 0x1C);
                    for ((_, r, arrow), galley) in parts.into_iter().zip(galleys) {
                        painter.rect(r, egui::CornerRadius::same(10), Color32::WHITE, Stroke::new(2.5_f32, red), egui::StrokeKind::Inside);
                        painter.galley(r.center() - galley.size() / 2.0, galley, Color32::BLACK);
                        if let Some((tip, base)) = arrow {
                            // A shaft and a narrow head, haloed so it reads on
                            // dark and light maps alike.
                            let go = (tip - base).normalized();
                            let side = go.rot90() * 4.0;
                            let neck = tip - go * 6.0;
                            let head = vec![tip, neck + side, neck - side];
                            painter.line_segment([base, neck], Stroke::new(5.0_f32, Color32::WHITE));
                            painter.add(egui::Shape::convex_polygon(head.clone(), Color32::WHITE, Stroke::new(3.0_f32, Color32::WHITE)));
                            painter.line_segment([base, neck], Stroke::new(2.0_f32, red));
                            painter.add(egui::Shape::convex_polygon(head, red, Stroke::NONE));
                        }
                    }
                    break;
                }
            }
        }

        add_time(4, ms_since(t_speed));
        let t_places = Instant::now();
        let halo_text = |pos: Pos2, text: &str, align: egui::Align2, size: f32, placed: &mut Placed| {
            let font = egui::FontId::proportional(size);
            let galley = painter.layout_no_wrap(wide_spaces(text), font.clone(), Color32::BLACK);
            let r = align.anchor_size(pos, galley.size()).expand(2.0);
            if !rect.shrink(2.0).contains_rect(r) || placed.intersects(r) {
                return false;
            }
            placed.push(r);
            map_label_galley(painter, r.shrink(2.0).min, galley, 0.0);
            true
        };
        // Areas, then points (iD's label order): areas get the name in the
        // middle when the area is big enough on screen.
        let s2 = self.cam.scale() * self.cam.scale();
        for i in self.area_labels_in_view(rect, 0.0) {
            let (id, c, area) = &self.area_labels[i];
            let Some(w) = self.store.cur.ways.get(id) else { continue };
            // The name may have gone since the list was made.
            let Some(name) = w.tags.get("name") else { continue };
            let p = self.cam.to_screen(*c, rect);
            if !rect.contains(p) || area * s2 < 4000.0 {
                continue;
            }
            halo_text(p, name, egui::Align2::CENTER_CENTER, 12.0, &mut placed);
        }
        if self.cam.zoom >= 17.0 {
            // The most important places first, so a busy square names
            // Nelson's Column before the statue on top of it.
            // Only points on screen get a name, so only they are ranked (the
            // sort is stable, so their order is as if all were sorted).
            let mut order: Vec<(f32, Id)> = self
                .pois_in_view(rect, 0.0)
                .into_iter()
                .filter_map(|i| {
                    let id = &self.pois[i].0;
                    let n = self.store.cur.nodes.get(id)?;
                    rect.contains(self.cam.to_screen(project(n.lon, n.lat), rect)).then(|| (poi_rank(&n.tags), *id))
                })
                .collect();
            sort_by_rank(&mut order);
            for (_, id) in &order {
                let Some(n) = self.store.cur.nodes.get(id) else { continue };
                let Some(name) = crate::appearance::display_name(&n.tags) else { continue };
                let p = self.cam.to_screen(project(n.lon, n.lat), rect);
                if rect.contains(p) {
                    // iD: 15 points right of the node, level with the pin's head.
                    // Crowded on the right: the left of the pin, then below it.
                    let _ = halo_text(p + egui::vec2(15.0, -12.0), &name, egui::Align2::LEFT_CENTER, 11.5, &mut placed)
                        || halo_text(p + egui::vec2(-15.0, -12.0), &name, egui::Align2::RIGHT_CENTER, 11.5, &mut placed)
                        || halo_text(p + egui::vec2(0.0, 4.0), &name, egui::Align2::CENTER_TOP, 11.5, &mut placed);
                }
            }
        }
        add_time(5, ms_since(t_places));
        self.label_times.set(times.get());
        *self.label_space.borrow_mut() = placed;
    }

    /// Whether a box on screen meets a label drawn this frame (or a pin or
    /// control labels keep off), so a plugin's marks can keep clear of them.
    pub fn label_overlaps(&self, r: Rect) -> bool {
        self.label_space.borrow().intersects(r)
    }
}

/// Best-ranked first; places of equal rank (most data has no rank at all) go
/// by id. The points come from a hash map, whose order changes from run to
/// run, so without this a crowded spot named a different place each time.
pub(super) fn sort_by_rank(order: &mut [(f32, Id)]) {
    order.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
}

/// The names of `draw_labels`' timed sub-steps, in the order of `App::label_times`.
pub(super) const LABEL_STEPS: [&str; 6] = ["l-prepass", "l-grid", "l-straight", "l-curved", "l-speed", "l-places"];

/// The per-data part of `draw_labels`, kept between frames: named ways
/// best-ranked first, and every drawn line, each with its world bounding
/// box and half widths. Built with the map geometry (`geo_gen`), so zooming
/// and panning only look at the ways near the view.
pub(crate) struct LabelCache {
    /// The `geo_gen` it was built for.
    pub(super) key: u64,
    named: Vec<LabelWay>,
    lines: Vec<LabelWay>,
    /// Sizes of single letters, for curved names: (pixels_per_point bits, sizes).
    chars: std::cell::RefCell<(u32, HashMap<char, egui::Vec2>)>,
}

impl LabelCache {
    pub(super) fn build(store: &crate::osm::store::Store, features: &crate::features::Filter, key: u64) -> Self {
        let g = &store.cur;
        let bbox = |w: &crate::osm::model::Way| {
            let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
            for n in w.nodes.iter().filter_map(|n| g.nodes.get(n)) {
                let p = project(n.lon, n.lat);
                b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
            }
            b
        };
        let mut named_ways: Vec<(&crate::osm::model::Way, String)> = Vec::new();
        let mut lines = Vec::new();
        // New ways always show, so their group can't hide your own work.
        for w in g.ways.values().filter(|w| w.id < 0 || features.way_shown(w.id, &w.tags, w.is_closed())) {
            let name = crate::appearance::way_label(&w.tags);
            let line = !(w.is_closed() && style::is_area(&w.tags));
            if name.is_none() && !line {
                continue;
            }
            let st = style::way_style(&w.tags);
            let bb = bbox(w);
            if let Some(name) = name {
                named_ways.push((w, name));
            }
            if line {
                let pass = st.casing.unwrap_or(st.stroke);
                lines.push(LabelWay { way: w.id, ways: vec![w.id], nodes: Vec::new(), wide: String::new(), size: Default::default(), half: (pass.w / 2.0, pass.w_lo / 2.0), bbox: bb });
            }
        }
        // Some data cuts a road into many short ways (a roundabout
        // can be a dozen): join the pieces of one name end to end, so the
        // name goes on the whole road, once, as the web editors draw it.
        let mut named: Vec<(i32, LabelWay)> = label_chains(&named_ways)
            .into_iter()
            .map(|(w, name, nodes, ways)| {
                let st = style::way_style(&w.tags);
                let half = st.casing.map_or((4.0, 4.0), |c| (c.w, c.w_lo));
                let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
                for n in nodes.iter().filter_map(|n| g.nodes.get(n)) {
                    let p = project(n.lon, n.lat);
                    b = [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])];
                }
                (st.rank, LabelWay { way: w.id, ways, nodes, wide: wide_spaces(&name), size: Default::default(), half: (half.0 / 2.0, half.1 / 2.0), bbox: b })
            })
            .collect();
        named.sort_by_key(|(rank, l)| (-rank, l.way));
        LabelCache { key, named: named.into_iter().map(|(_, l)| l).collect(), lines, chars: Default::default() }
    }
}

pub(super) struct LabelWay {
    way: Id,
    /// Named roads: every way joined into the line, and its nodes in order.
    ways: Vec<Id>,
    nodes: Vec<Id>,
    /// The name with its spaces widened (see `wide_spaces`), as it is drawn.
    wide: String,
    /// `wide` laid out in the road-name font: (pixels_per_point bits, size).
    size: std::cell::Cell<Option<(u32, egui::Vec2)>>,
    /// Half the drawn width at normal and low zoom, in points.
    half: (f32, f32),
    /// Bounding box in world metres: min x, min y, max x, max y.
    bbox: [f64; 4],
}

/// How much a place's name should win a crowded spot: its
/// `importance` and `popularity` tags (some data has them), then a Wikidata entry (well-known places).
pub(super) fn poi_rank(tags: &Tags) -> f32 {
    let importance = match tags.get("importance").map(String::as_str) {
        Some("international") => 4.0,
        Some("national") => 3.0,
        Some("regional") => 2.0,
        Some("local") => 1.0,
        _ => 0.0,
    };
    let popularity = tags.get("popularity").and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0).clamp(0.0, 1.0);
    importance + popularity + if tags.contains_key("wikidata") { 0.5 } else { 0.0 }
}

/// Joins the named ways that share a name and meet end to end into one
/// line each: (the first way, the name, its nodes in order).
pub(super) fn label_chains<'a>(named: &[(&'a Way, String)]) -> Vec<(&'a Way, String, Vec<Id>, Vec<Id>)> {
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, (_, n)) in named.iter().enumerate() {
        by_name.entry(n.as_str()).or_default().push(i);
    }
    let mut out = Vec::new();
    let mut groups: Vec<_> = by_name.into_values().collect();
    groups.sort();
    for idx in groups {
        // Ends of the open ways, for joining.
        let mut ends: HashMap<Id, Vec<usize>> = HashMap::new();
        for &i in &idx {
            let w = named[i].0;
            if w.nodes.len() >= 2 && !w.is_closed() {
                ends.entry(w.nodes[0]).or_default().push(i);
                ends.entry(*w.nodes.last().unwrap()).or_default().push(i);
            }
        }
        let mut used: HashSet<usize> = HashSet::new();
        for &i in &idx {
            if !used.insert(i) {
                continue;
            }
            let (w, name) = (&named[i].0, &named[i].1);
            let mut chain = w.nodes.clone();
            let mut members = vec![w.id];
            if !w.is_closed() && chain.len() >= 2 {
                for forward in [true, false] {
                    loop {
                        let tip = if forward { *chain.last().unwrap() } else { chain[0] };
                        if chain.len() > 2 && chain[0] == *chain.last().unwrap() {
                            break;
                        }
                        let Some(&j) = ends.get(&tip).and_then(|v| v.iter().find(|j| !used.contains(j))) else { break };
                        used.insert(j);
                        members.push(named[j].0.id);
                        let mut more = named[j].0.nodes.clone();
                        if forward {
                            if more[0] != tip {
                                more.reverse();
                            }
                            chain.extend(more.into_iter().skip(1));
                        } else {
                            if *more.last().unwrap() != tip {
                                more.reverse();
                            }
                            more.pop();
                            more.extend(chain);
                            chain = more;
                        }
                    }
                }
            }
            out.push((*w, name.clone(), chain, members));
        }
    }
    out
}

/// A label bent along a line (`text` already widened): each character's
/// (top-left, angle, box, letter), placed beside the line, centred on the visible part, reading left
/// to right. None if the line is too short or too sharply bent, or a
/// character would leave `view`, hit a placed label or (via `hits`) a line.
pub(super) fn curved_label(
    pts: &[Pos2],
    text: &str,
    char_size: &dyn Fn(char) -> egui::Vec2,
    casing: f32,
    view: Rect,
    placed: &Placed,
    hits: impl Fn(Pos2, f32, egui::Vec2, Rect) -> bool,
) -> Option<Vec<(Pos2, f32, Rect, char)>> {
    let chars: Vec<(char, egui::Vec2)> = text.chars().map(|c| (c, char_size(c))).collect();
    let width: f32 = chars.iter().map(|(_, s)| s.x).sum();
    let height = chars.iter().map(|(_, s)| s.y).fold(0.0, f32::max);
    // The smoothed path below is never longer than the line itself, so a
    // line too short for the name can stop here, before any of that work.
    if pts.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>() < width + 16.0 - 0.01 {
        return None;
    }
    // The part of the line on screen.
    let path = longest_run_inside(pts, view);
    if path.len() < 2 || pts.iter().filter(|p| view.contains(**p)).nth(1).is_none() {
        return None;
    }
    // Round off the corners (a roundabout is a polygon): letters set
    // beside a sharp corner bunch up on its inside.
    let path = smooth_line(&path, 3);
    let mut cum = vec![0.0_f32];
    for w in path.windows(2) {
        cum.push(cum.last().unwrap() + w[0].distance(w[1]));
    }
    let total = *cum.last().unwrap();
    if total < width + 16.0 {
        return None;
    }
    // Every letter sits within this of the line, so only labels in reach
    // can be hit: test those, not every label on the map.
    let reach = casing + 2.0 + height + width.max(height) + 4.0;
    let placed: Vec<Rect> = placed.near(Rect::from_points(&path).expand(reach));
    let at = |d: f32| -> (Pos2, f32) {
        let i = cum.partition_point(|&c| c <= d).clamp(1, path.len() - 1);
        let (a, b) = (path[i - 1], path[i]);
        let seg = (cum[i] - cum[i - 1]).max(1e-3);
        let t = ((d - cum[i - 1]) / seg).clamp(0.0, 1.0);
        (a.lerp(b, t), (b.y - a.y).atan2(b.x - a.x))
    };
    // The middle first, then further out each way, every 12 points.
    let room = (total - width) / 2.0;
    let mut starts = vec![room];
    let mut off = 12.0;
    while off <= room - 4.0 && starts.len() < 40 {
        starts.push(room - off);
        starts.push(room + off);
        off += 12.0;
    }
    // Every spot on the inside of its bend, then every spot on the outside.
    for pass in 0..2 {
    for &start in &starts {
        // Read left to right: walk the line backwards if it runs leftwards.
        let (p0, _) = at(start);
        let (p1, _) = at(start + width);
        let reverse = p1.x < p0.x;
        // The inside of the bend first: it is shorter and usually quieter
        // (the middle of a roundabout), so the name reads more easily.
        let (pm, mut ang_m) = at(start + width / 2.0);
        if reverse {
            ang_m += std::f32::consts::PI;
        }
        let bend = p0.lerp(p1, 0.5) - pm;
        let normal = egui::vec2(-ang_m.sin(), ang_m.cos());
        let sides = if bend.length() > 2.0 && normal.dot(bend) < 0.0 { [-1.0_f32, 1.0] } else { [1.0_f32, -1.0] };
        {
            let side = sides[pass];
            let mut out = Vec::new();
            let mut d = 0.0;
            let mut last_ang: Option<f32> = None;
            let mut last_mid: Option<(Pos2, f32)> = None;
            let mut ok = true;
            for (ch, sz) in &chars {
                let along = if reverse { start + width - d - sz.x / 2.0 } else { start + d + sz.x / 2.0 };
                d += sz.x;
                // The letter sits on the chord across its own width, so a
                // bend under it turns it smoothly and keeps the spacing.
                let (pa, _) = at(along - sz.x / 2.0);
                let (pb, _) = at(along + sz.x / 2.0);
                let c = pa.lerp(pb, 0.5);
                let mut ang = (pb.y - pa.y).atan2(pb.x - pa.x);
                if reverse {
                    ang += std::f32::consts::PI;
                }
                // Too sharp a bend between letters reads badly.
                if let Some(l) = last_ang {
                    let turn = (ang - l + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
                    if turn.abs() > 0.6 {
                        ok = false;
                        break;
                    }
                }
                last_ang = Some(ang);
                let rot = egui::emath::Rot2::from_angle(ang);
                let mid = c + rot * egui::vec2(0.0, side * (casing + 2.0 + height / 2.0));
                // Beside a bend, letters on the inside crowd and on the
                // outside spread: only a gentle stretch keeps them readable.
                if let Some((last, last_w)) = last_mid {
                    let want = (last_w + sz.x) / 2.0;
                    let got = mid.distance(last);
                    if got < want * 0.7 || got > want * 1.5 + 1.0 {
                        ok = false;
                        break;
                    }
                }
                last_mid = Some((mid, sz.x));
                // The axis-aligned box of the turned letter.
                let (c, s) = (ang.cos().abs(), ang.sin().abs());
                let half = egui::vec2(c * sz.x + s * height, s * sz.x + c * height) / 2.0 + egui::vec2(1.0, 1.0);
                let bounds = Rect::from_center_size(mid, half * 2.0);
                if ch.is_whitespace() {
                    continue;
                }
                if !view.contains_rect(bounds) || placed.iter().any(|p| p.intersects(bounds)) || out.iter().rev().skip(3).any(|(_, _, b, _): &(Pos2, f32, Rect, char)| b.intersects(bounds.shrink(1.0))) || hits(mid, ang, egui::vec2(sz.x / 2.0, height / 2.0), bounds) {
                    ok = false;
                    break;
                }
                out.push((mid - rot * egui::vec2(sz.x / 2.0, height / 2.0), ang, bounds, *ch));
            }
            if ok && !out.is_empty() {
                return Some(out);
            }
        }
    }
    }
    None
}

/// Chaikin's corner cutting, `n` times: a smoother line through the same
/// ends.
pub(super) fn smooth_line(pts: &[Pos2], n: usize) -> Vec<Pos2> {
    let mut cur = pts.to_vec();
    for _ in 0..n {
        if cur.len() < 3 {
            break;
        }
        let mut next = vec![cur[0]];
        for w in cur.windows(2) {
            next.push(w[0].lerp(w[1], 0.25));
            next.push(w[0].lerp(w[1], 0.75));
        }
        next.push(*cur.last().unwrap());
        cur = next;
    }
    cur
}

/// The longest stretch of a line whose points are all inside `r`.
pub(super) fn longest_run_inside(pts: &[Pos2], r: Rect) -> Vec<Pos2> {
    let mut best: Vec<Pos2> = Vec::new();
    let mut cur: Vec<Pos2> = Vec::new();
    let len = |v: &[Pos2]| v.windows(2).map(|w| w[0].distance(w[1])).sum::<f32>();
    for p in pts {
        if r.contains(*p) {
            cur.push(*p);
        } else {
            if len(&cur) > len(&best) {
                best = std::mem::take(&mut cur);
            }
            cur.clear();
        }
    }
    if len(&cur) > len(&best) {
        best = cur;
    }
    best
}

/// A line's nearly straight stretches: from each start, points are added
/// while the line from the start to each of them stays within `tol` of every
/// point passed (a narrowing cone of directions). One pass, linear in the
/// number of points. A road drawn from many short pieces still gets a
/// stretch long enough for its name.
pub(super) fn straight_runs(pts: &[Pos2], tol: f32) -> Vec<(Pos2, Pos2)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < pts.len() {
        let a = pts[i];
        // Directions relative to the first piece, so angles don't wrap.
        let base = { let d = pts[i + 1] - a; d.y.atan2(d.x) };
        let (mut lo, mut hi) = (-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2);
        let mut j = i + 1;
        while j < pts.len() {
            let d = pts[j] - a;
            let r = d.length();
            if r > tol {
                let mut t = d.y.atan2(d.x) - base;
                if t > std::f32::consts::PI {
                    t -= std::f32::consts::TAU;
                } else if t < -std::f32::consts::PI {
                    t += std::f32::consts::TAU;
                }
                if t < lo || t > hi {
                    break;
                }
                let w = (tol / r).asin();
                lo = lo.max(t - w);
                hi = hi.min(t + w);
            }
            j += 1;
        }
        let end = (j - 1).max(i + 1);
        out.push((a, pts[end]));
        i = end;
    }
    out
}

/// A cheap multiplicative hash for the grid's small integer keys: the grid
/// is probed for every letter of every label, and SipHash dominated that.
#[derive(Default)]
pub(super) struct CellHasher(u64);

impl std::hash::Hasher for CellHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(5) ^ *b as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    fn write_i32(&mut self, i: i32) {
        self.0 = (self.0.rotate_left(5) ^ i as u32 as u64).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

/// The map's drawn lines as screen segments with half their drawn width,
/// bucketed into 64-point cells so a label only tests the lines near it.
/// The cells are a dense table over the view and a margin (stored flat, so
/// building it allocates three vectors, not one per cell); a segment or query
/// beyond the table lands in its border cells, which only ever adds
/// candidates, and every candidate is tested exactly.
pub(super) struct LineGrid {
    segs: Vec<(Pos2, Pos2, f32)>,
    /// Top-left corner of cell (0, 0).
    origin: Pos2,
    nx: usize,
    ny: usize,
    /// `starts[c]..starts[c + 1]` indexes `items` for cell `c` (y * nx + x).
    starts: Vec<u32>,
    items: Vec<u32>,
}

impl LineGrid {
    const CELL: f32 = 64.0;

    #[cfg(test)]
    pub(super) fn new(lines: impl Iterator<Item = (Vec<Pos2>, f32)>, view: Rect) -> Self {
        Self::build(view, |add| {
            for (pts, half) in lines {
                add(&pts, half);
            }
        })
    }

    /// Builds the grid from lines handed to `add` one at a time (so the caller
    /// can reuse one buffer for every line's points).
    pub(super) fn build(view: Rect, feed: impl FnOnce(&mut dyn FnMut(&[Pos2], f32))) -> Self {
        let mut segs: Vec<(Pos2, Pos2, f32)> = Vec::new();
        let near = view.expand(Self::CELL);
        feed(&mut |pts: &[Pos2], half: f32| {
            for w in pts.windows(2) {
                let Some((a, b)) = clip_segment(w[0], w[1], near) else { continue };
                segs.push((a, b, half));
            }
        });
        let origin = view.min - egui::vec2(Self::CELL * 2.0, Self::CELL * 2.0);
        let nx = ((view.width() / Self::CELL).ceil().max(0.0) as usize + 5).min(4096);
        let ny = ((view.height() / Self::CELL).ceil().max(0.0) as usize + 5).min(4096);
        let mut grid = LineGrid { segs, origin, nx, ny, starts: Vec::new(), items: Vec::new() };
        let ranges: Vec<[usize; 4]> = grid.segs.iter().map(|&(a, b, half)| grid.cell_range(Rect::from_two_pos(a, b).expand(half))).collect();
        let mut starts = vec![0u32; nx * ny + 1];
        for r in &ranges {
            for y in r[1]..=r[3] {
                for x in r[0]..=r[2] {
                    starts[y * nx + x + 1] += 1;
                }
            }
        }
        for c in 0..nx * ny {
            starts[c + 1] += starts[c];
        }
        let mut fill = starts.clone();
        let mut items = vec![0u32; starts[nx * ny] as usize];
        for (i, r) in ranges.iter().enumerate() {
            for y in r[1]..=r[3] {
                for x in r[0]..=r[2] {
                    let slot = &mut fill[y * nx + x];
                    items[*slot as usize] = i as u32;
                    *slot += 1;
                }
            }
        }
        grid.starts = starts;
        grid.items = items;
        grid
    }

    /// The cells (x0, y0, x1, y1) a rect touches, clamped into the table.
    fn cell_range(&self, r: Rect) -> [usize; 4] {
        let cell = |v: f32, o: f32, n: usize| ((v - o) / Self::CELL).floor().clamp(0.0, (n - 1) as f32) as usize;
        [cell(r.min.x, self.origin.x, self.nx), cell(r.min.y, self.origin.y, self.ny), cell(r.max.x, self.origin.x, self.nx), cell(r.max.y, self.origin.y, self.ny)]
    }

    /// Whether a label centred at `mid`, turned by `ang`, with half-size
    /// `half` (text plus a margin for its halo), overlaps any line, counting
    /// each line's drawn width (`bounds` is the label's axis-aligned box).
    /// The label's own road is 2 points clear of its box, so it never counts.
    pub(super) fn hits(&self, mid: Pos2, ang: f32, half: egui::Vec2, bounds: Rect) -> bool {
        let back = egui::emath::Rot2::from_angle(-ang);
        let [x0, y0, x1, y1] = self.cell_range(bounds);
        // A segment in several cells is tested once per cell: the answer is
        // the same each time, and that's cheaper than remembering which
        // segments were seen (this runs for every letter of a curved name).
        (y0..=y1).any(|y| {
            let row = y * self.nx;
            let (from, to) = (self.starts[row + x0] as usize, self.starts[row + x1 + 1] as usize);
            // Cells x0..=x1 of one row are contiguous in `items`.
            self.items[from..to].iter().any(|&i| {
                let (a, b, w) = self.segs[i as usize];
                let la = Pos2::ZERO + back * (a - mid);
                let lb = Pos2::ZERO + back * (b - mid);
                clip_segment(la, lb, Rect::from_center_size(Pos2::ZERO, (half + egui::vec2(w, w)) * 2.0)).is_some()
            })
        })
    }
}

/// The boxes already taken on the map (controls, pins, placed labels), with a
/// 64-point spatial hash so a new label tests the few boxes near it, not all
/// of them (there can be thousands of vertex icons and letters).
#[derive(Default)]
pub(super) struct Placed {
    rects: Vec<Rect>,
    cells: HashMap<(i32, i32), Vec<u32>, std::hash::BuildHasherDefault<CellHasher>>,
    /// Boxes too large to bucket (or not finite): always tested.
    big: Vec<u32>,
}

impl Placed {
    /// The cells a rect touches, or None if it is huge or not finite.
    fn cell_span(r: Rect) -> Option<(i32, i32, i32, i32)> {
        let c = |v: f32| (v / LineGrid::CELL).floor();
        let (x0, y0, x1, y1) = (c(r.min.x), c(r.min.y), c(r.max.x), c(r.max.y));
        let ok = |v: f32| v.is_finite() && v.abs() < 1.0e6;
        if !(ok(x0) && ok(y0) && ok(x1) && ok(y1)) || (x1 - x0 + 1.0) * (y1 - y0 + 1.0) > 400.0 {
            return None;
        }
        Some((x0 as i32, y0 as i32, x1 as i32, y1 as i32))
    }

    pub(super) fn from_rects(rects: Vec<Rect>) -> Self {
        let mut p = Placed::default();
        for r in rects {
            p.push(r);
        }
        p
    }

    pub(super) fn push(&mut self, r: Rect) {
        let i = self.rects.len() as u32;
        self.rects.push(r);
        match Self::cell_span(r) {
            Some((x0, y0, x1, y1)) => {
                for x in x0..=x1 {
                    for y in y0..=y1 {
                        self.cells.entry((x, y)).or_default().push(i);
                    }
                }
            }
            None => self.big.push(i),
        }
    }

    /// Whether any box intersects `b` (same as scanning every box).
    pub(super) fn intersects(&self, b: Rect) -> bool {
        if self.big.iter().any(|&i| self.rects[i as usize].intersects(b)) {
            return true;
        }
        match Self::cell_span(b) {
            Some((x0, y0, x1, y1)) => (x0..=x1).any(|x| (y0..=y1).any(|y| self.cells.get(&(x, y)).is_some_and(|v| v.iter().any(|&i| self.rects[i as usize].intersects(b))))),
            None => self.rects.iter().any(|r| r.intersects(b)),
        }
    }

    /// Every box that intersects `r` (in no particular order).
    pub(super) fn near(&self, r: Rect) -> Vec<Rect> {
        match Self::cell_span(r) {
            Some((x0, y0, x1, y1)) => {
                let mut idx: Vec<u32> = self.big.clone();
                for x in x0..=x1 {
                    for y in y0..=y1 {
                        if let Some(v) = self.cells.get(&(x, y)) {
                            idx.extend_from_slice(v);
                        }
                    }
                }
                idx.sort_unstable();
                idx.dedup();
                idx.into_iter().map(|i| self.rects[i as usize]).filter(|b| b.intersects(r)).collect()
            }
            None => self.rects.iter().copied().filter(|b| b.intersects(r)).collect(),
        }
    }
}

/// The part of the segment a-b inside `r` (Liang-Barsky), if any.
pub(super) fn clip_segment(a: Pos2, b: Pos2, r: Rect) -> Option<(Pos2, Pos2)> {
    let d = b - a;
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    for (p, q) in [(-d.x, a.x - r.min.x), (d.x, r.max.x - a.x), (-d.y, a.y - r.min.y), (d.y, r.max.y - a.y)] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                t0 = t0.max(t);
            } else {
                t1 = t1.min(t);
            }
        }
    }
    (t0 < t1).then(|| (a + d * t0, a + d * t1))
}

/// A map label as iD draws them: bold #333 text on a white halo
/// about 3 px wide. Brisk's font has no bold, so the text is drawn a few
/// times half a pixel apart; the halo is a ring of white copies.
pub(super) fn map_label(painter: &egui::Painter, origin: Pos2, text: &str, font: &egui::FontId, angle: f32) {
    map_label_wide(painter, origin, &wide_spaces(text), font, angle);
}

/// `map_label` for text already through `wide_spaces`.
pub(super) fn map_label_wide(painter: &egui::Painter, origin: Pos2, wide: &str, font: &egui::FontId, angle: f32) {
    let galley = painter.layout_no_wrap(wide.to_string(), font.clone(), Color32::BLACK);
    map_label_galley(painter, origin, galley, angle);
}

/// One laid-out galley serves the halo and the ink: their colours are set on
/// each shape, not baked into the layout.
pub(super) fn map_label_galley(painter: &egui::Painter, origin: Pos2, galley: Arc<egui::Galley>, angle: f32) {
    map_label_halo(painter, origin, &galley, angle);
    map_label_ink(painter, origin, galley, angle);
}

/// How many copies make the halo's ring.
const HALO_COPIES: usize = 16;

/// The halo's copy offsets: a ring of `HALO_COPIES` at 1.8 points.
pub(super) fn halo_offsets() -> impl Iterator<Item = egui::Vec2> {
    (0..HALO_COPIES).map(|i| {
        let a = i as f32 * std::f32::consts::TAU / HALO_COPIES as f32;
        egui::vec2(a.cos(), a.sin()) * 1.8
    })
}

/// A near-solid white halo, wide enough to read over busy imagery.
pub(super) fn map_label_halo(painter: &egui::Painter, origin: Pos2, galley: &Arc<egui::Galley>, angle: f32) {
    let halo_colour = Color32::from_white_alpha(235);
    for d in halo_offsets() {
        painter.add(egui::epaint::TextShape::new(origin + d, galley.clone(), halo_colour).with_angle(angle).with_override_text_color(halo_colour));
    }
}

pub(super) fn map_label_ink(painter: &egui::Painter, origin: Pos2, galley: Arc<egui::Galley>, angle: f32) {
    let ink = Color32::from_gray(0x22);
    let rot = egui::emath::Rot2::from_angle(angle);
    for d in [egui::vec2(0.0, 0.0), egui::vec2(0.5, 0.0), egui::vec2(0.0, 0.35)] {
        painter.add(egui::epaint::TextShape::new(origin + rot * d, galley.clone(), ink).with_angle(angle).with_override_text_color(ink));
    }
}

/// The glow round a POI pin: the pin's outline grown by `grow` points
/// about the centre of its head.
pub(super) fn pin_glow(painter: &egui::Painter, tip: Pos2, grow: f32, colour: Color32) {
    let outline = pin_outline();
    let (min_y, max_y) = outline.iter().fold((f32::MAX, f32::MIN), |(a, b), q| (a.min(q.y), b.max(q.y)));
    let head = egui::vec2(0.0, min_y + (max_y - min_y) * 0.35);
    let k = 1.0 + grow / 9.0;
    let pts: Vec<Pos2> = outline.iter().map(|q| tip + head + (*q - head) * k).collect();
    painter.add(egui::Shape::convex_polygon(pts, colour, Stroke::NONE));
}

/// Label text with doubled spaces: the map font's space is narrow, so
/// "Stirchley Lane" read as one word.
pub(super) fn wide_spaces(text: &str) -> String {
    // Also in display order: egui draws right-to-left scripts backwards.
    crate::fonts::visual(text).replace(' ', "  ")
}

#[cfg(test)]
mod label_tests {
    use super::*;

    #[test]
    pub(super) fn pieces_of_one_road_join_into_one_line_to_label() {
        let way = |id, nodes: Vec<Id>| Way { id, version: 1, nodes, tags: Tags::new() };
        // A ring cut into three pieces (one drawn backwards), and another road.
        let (a, b, c, d) = (way(1, vec![1, 2, 3]), way(2, vec![5, 4, 3]), way(3, vec![5, 6, 1]), way(4, vec![7, 8]));
        let named = vec![(&a, "Ring".to_string()), (&b, "Ring".to_string()), (&c, "Ring".to_string()), (&d, "Other".to_string())];
        let mut chains = label_chains(&named);
        chains.sort_by_key(|(w, _, _, _)| w.id);
        assert_eq!(chains.len(), 2);
        assert_eq!(chains[0].2, vec![1, 2, 3, 4, 5, 6, 1], "one closed line round the ring");
        assert_eq!(chains[1].2, vec![7, 8]);
        assert_eq!(chains[0].3, vec![1, 2, 3], "the ways joined");
    }

    #[test]
    pub(super) fn important_places_are_named_first() {
        let t = |kv: &[(&str, &str)]| kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Tags>();
        let column = poi_rank(&t(&[("importance", "international"), ("popularity", "1.0")]));
        let statue = poi_rank(&t(&[("tourism", "artwork")]));
        let cafe = poi_rank(&t(&[("popularity", "0.01")]));
        assert!(column > cafe && cafe > statue);
    }

    #[test]
    pub(super) fn equal_ranks_are_labelled_in_id_order() {
        let mut a = vec![(0.0, 9), (0.5, 4), (0.0, 2), (0.0, 7)];
        let mut b = vec![(0.0, 7), (0.0, 2), (0.5, 4), (0.0, 9)];
        sort_by_rank(&mut a);
        sort_by_rank(&mut b);
        assert_eq!(a, [(0.5, 4), (0.0, 2), (0.0, 7), (0.0, 9)]);
        assert_eq!(a, b, "the order of the input must not matter");
    }

    #[test]
    pub(super) fn smoothing_keeps_the_ends_and_cuts_corners() {
        let l = smooth_line(&[pos2(0.0, 0.0), pos2(10.0, 0.0), pos2(10.0, 10.0)], 1);
        assert_eq!(l.first(), Some(&pos2(0.0, 0.0)));
        assert_eq!(l.last(), Some(&pos2(10.0, 10.0)));
        assert!(!l.contains(&pos2(10.0, 0.0)), "the corner is cut");
    }

    #[test]
    pub(super) fn the_longest_stretch_on_screen() {
        let r = Rect::from_min_size(Pos2::ZERO, egui::vec2(100.0, 100.0));
        let pts = [pos2(10.0, 10.0), pos2(20.0, 10.0), pos2(200.0, 10.0), pos2(30.0, 50.0), pos2(90.0, 50.0), pos2(90.0, 90.0)];
        assert_eq!(longest_run_inside(&pts, r), vec![pos2(30.0, 50.0), pos2(90.0, 50.0), pos2(90.0, 90.0)]);
    }

    #[test]
    pub(super) fn labels_see_lines_across_their_turned_box() {
        let view = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        // A road running east-west at y = 100, 8 points wide.
        let g = LineGrid::new(std::iter::once((vec![Pos2::new(0.0, 100.0), Pos2::new(400.0, 100.0)], 4.0)), view);
        let half = egui::vec2(30.0, 7.0);
        let bounds = |mid: Pos2| Rect::from_center_size(mid, half * 2.0);
        // Level labels just above it, just below it, and on it.
        assert!(!g.hits(Pos2::new(200.0, 86.0), 0.0, half, bounds(Pos2::new(200.0, 86.0))));
        assert!(!g.hits(Pos2::new(200.0, 114.0), 0.0, half, bounds(Pos2::new(200.0, 114.0))));
        assert!(g.hits(Pos2::new(200.0, 92.0), 0.0, half, bounds(Pos2::new(200.0, 92.0))));
        // A steep label beside the road whose axis box overlaps it but whose
        // turned box doesn't reach it.
        let mid = Pos2::new(200.0, 60.0);
        let ang = std::f32::consts::FRAC_PI_2;
        assert!(!g.hits(mid, ang, half, Rect::from_center_size(mid, egui::vec2(14.0, 60.0) + egui::vec2(4.0, 4.0))));
        let mid = Pos2::new(200.0, 80.0);
        assert!(g.hits(mid, ang, half, Rect::from_center_size(mid, egui::vec2(18.0, 64.0))));
    }

    #[test]
    pub(super) fn the_halo_is_a_gapless_ring() {
        let offs: Vec<_> = halo_offsets().collect();
        assert_eq!(offs.len(), HALO_COPIES);
        let mut angles: Vec<f32> = offs.iter().map(|d| d.y.atan2(d.x).rem_euclid(std::f32::consts::TAU)).collect();
        for d in &offs {
            assert!((d.length() - 1.8).abs() < 1e-4);
        }
        angles.sort_by(f32::total_cmp);
        // Neighbouring copies are at most 30 degrees apart, the wrap included.
        let wrap = angles[0] + std::f32::consts::TAU - angles.last().unwrap();
        assert!(angles.windows(2).map(|w| w[1] - w[0]).chain([wrap]).all(|g| g <= 30.1_f32.to_radians()));
    }

    #[test]
    pub(super) fn a_line_too_short_for_the_name_gets_no_curve() {
        let view = Rect::from_min_size(Pos2::ZERO, egui::vec2(400.0, 400.0));
        let size = |_: char| egui::vec2(7.0, 12.0);
        let short = [pos2(10.0, 10.0), pos2(40.0, 10.0), pos2(40.0, 40.0)];
        assert!(curved_label(&short, "Long Road Name", &size, 4.0, view, &Placed::default(), |_, _, _, _| false).is_none());
        // A long gentle arc fits it.
        let arc: Vec<Pos2> = (0..=20).map(|i| pos2(50.0 + i as f32 * 12.0, 200.0 + (i as f32 * 0.15).sin() * 6.0)).collect();
        let got = curved_label(&arc, "Road", &size, 4.0, view, &Placed::default(), |_, _, _, _| false).expect("fits");
        assert_eq!(got.iter().map(|c| c.3).collect::<String>(), "Road");
    }

    #[test]
    pub(super) fn straight_runs_join_straight_pieces_and_split_at_bends() {
        // 2000 points on a straight line: one stretch end to end.
        let line: Vec<Pos2> = (0..2000).map(|i| pos2(i as f32, 0.2 * ((i % 2) as f32))).collect();
        assert_eq!(straight_runs(&line, 3.0), vec![(line[0], line[1999])]);
        // An L: two stretches, meeting at the corner.
        let l = [pos2(0.0, 0.0), pos2(50.0, 0.0), pos2(100.0, 0.0), pos2(100.0, 50.0), pos2(100.0, 100.0)];
        assert_eq!(straight_runs(&l, 3.0), vec![(l[0], l[2]), (l[2], l[4])]);
    }

    /// The grid before it was a dense table: hashed 64-point cells.
    struct RefGrid {
        segs: Vec<(Pos2, Pos2, f32)>,
        cells: HashMap<(i32, i32), Vec<usize>>,
    }

    impl RefGrid {
        fn new(lines: &[(Vec<Pos2>, f32)], view: Rect) -> Self {
            let mut g = RefGrid { segs: Vec::new(), cells: HashMap::new() };
            let near = view.expand(LineGrid::CELL);
            for (pts, half) in lines {
                for w in pts.windows(2) {
                    let Some((a, b)) = clip_segment(w[0], w[1], near) else { continue };
                    let i = g.segs.len();
                    g.segs.push((a, b, *half));
                    let r = Rect::from_two_pos(a, b).expand(*half);
                    let (x0, x1) = ((r.min.x / LineGrid::CELL).floor() as i32, (r.max.x / LineGrid::CELL).floor() as i32);
                    let (y0, y1) = ((r.min.y / LineGrid::CELL).floor() as i32, (r.max.y / LineGrid::CELL).floor() as i32);
                    for x in x0..=x1 {
                        for y in y0..=y1 {
                            g.cells.entry((x, y)).or_default().push(i);
                        }
                    }
                }
            }
            g
        }

        fn hits(&self, mid: Pos2, ang: f32, half: egui::Vec2, bounds: Rect) -> bool {
            let back = egui::emath::Rot2::from_angle(-ang);
            let (x0, x1) = ((bounds.min.x / LineGrid::CELL).floor() as i32, (bounds.max.x / LineGrid::CELL).floor() as i32);
            let (y0, y1) = ((bounds.min.y / LineGrid::CELL).floor() as i32, (bounds.max.y / LineGrid::CELL).floor() as i32);
            (x0..=x1).any(|x| {
                (y0..=y1).any(|y| {
                    self.cells.get(&(x, y)).into_iter().flatten().any(|&i| {
                        let (a, b, w) = self.segs[i];
                        let la = Pos2::ZERO + back * (a - mid);
                        let lb = Pos2::ZERO + back * (b - mid);
                        clip_segment(la, lb, Rect::from_center_size(Pos2::ZERO, (half + egui::vec2(w, w)) * 2.0)).is_some()
                    })
                })
            })
        }
    }

    /// A small deterministic random stream in 0..1.
    fn rng(seed: u64) -> impl FnMut() -> f32 {
        let mut s = seed;
        move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 40) as f32) / (1u64 << 24) as f32
        }
    }

    #[test]
    pub(super) fn the_dense_line_grid_answers_as_the_hashed_one_did() {
        let view = Rect::from_min_size(pos2(0.0, 0.0), egui::vec2(900.0, 600.0));
        let mut r = rng(7);
        // Lines from well off screen to well off screen, of varied widths.
        let lines: Vec<(Vec<Pos2>, f32)> = (0..300)
            .map(|_| {
                let (mut x, mut y) = (r() * 1400.0 - 250.0, r() * 1100.0 - 250.0);
                let pts = (0..2 + (r() * 6.0) as usize).map(|_| { x += r() * 200.0 - 100.0; y += r() * 200.0 - 100.0; pos2(x, y) }).collect();
                (pts, 1.0 + r() * 9.0)
            })
            .collect();
        let new = LineGrid::new(lines.iter().cloned(), view);
        let old = RefGrid::new(&lines, view);
        let (mut yes, mut no) = (0, 0);
        for _ in 0..20000 {
            let half = egui::vec2(3.0 + r() * 40.0, 3.0 + r() * 10.0);
            let ang = r() * std::f32::consts::TAU;
            let (c, s) = (ang.cos().abs(), ang.sin().abs());
            let b = egui::vec2(c * half.x + s * half.y, s * half.x + c * half.y);
            // Label centres anywhere that keeps the box in the view, as draw_labels requires.
            let mid = pos2(4.0 + b.x + r() * (892.0 - 2.0 * b.x).max(1.0), 4.0 + b.y + r() * (592.0 - 2.0 * b.y).max(1.0));
            let bounds = Rect::from_center_size(mid, b * 2.0);
            let (n, o) = (new.hits(mid, ang, half, bounds), old.hits(mid, ang, half, bounds));
            assert_eq!(n, o);
            if o { yes += 1 } else { no += 1 }
        }
        assert!(yes > 500 && no > 500, "{yes} hits, {no} misses");
    }

    #[test]
    pub(super) fn the_placed_grid_answers_as_a_scan_of_every_box() {
        let mut r = rng(11);
        let mut rects = Vec::new();
        let mut placed = Placed::default();
        for i in 0..3000 {
            // Mostly small boxes (letters, icons), some huge and some far off.
            let size = match i % 50 { 0 => egui::vec2(3000.0, 40.0), 1 => egui::vec2(f32::INFINITY, 5.0), _ => egui::vec2(4.0 + r() * 40.0, 4.0 + r() * 20.0) };
            let c = pos2(r() * 1400.0 - 200.0, r() * 900.0 - 200.0);
            let b = Rect::from_center_size(c, size);
            // Queries as the labels grow the set.
            let q = Rect::from_center_size(pos2(r() * 1200.0, r() * 800.0), egui::vec2(5.0 + r() * 150.0, 5.0 + r() * 40.0));
            assert_eq!(placed.intersects(q), rects.iter().any(|x: &Rect| x.intersects(q)));
            let mut near = placed.near(q);
            let mut want: Vec<Rect> = rects.iter().copied().filter(|x| x.intersects(q)).collect();
            let key = |a: &Rect, b: &Rect| (a.min.x, a.min.y, a.max.x, a.max.y).partial_cmp(&(b.min.x, b.min.y, b.max.x, b.max.y)).unwrap();
            near.sort_by(key);
            want.sort_by(key);
            assert_eq!(near, want);
            placed.push(b);
            rects.push(b);
        }
    }
}

#[cfg(test)]
mod removed_name_tests {
    use super::*;
    use crate::geo::unproject;
    use crate::osm::Tags;

    #[test]
    fn an_area_whose_name_was_just_removed_draws_no_label() {
        let mut app = crate::app::test_app();
        let c = app.cam.center;
        let ids: Vec<_> = [[-20.0, -20.0], [20.0, -20.0], [20.0, 20.0]]
            .iter()
            .map(|d| {
                let (lon, lat) = unproject([c[0] + d[0], c[1] + d[1]]);
                app.store.add_node(lon, lat, Tags::new())
            })
            .collect();
        let way = app.store.start_way(ids[0], ids[1]);
        app.store.append_to_way(way, ids[2]);
        app.store.append_to_way(way, ids[0]);
        // The list still has the area: the map hasn't been rebuilt yet.
        app.area_labels = vec![(way, c, 1.0e6)];
        let ctx = egui::Context::default();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0));
        let _ = ctx.run(Default::default(), |ctx| app.draw_labels(&ctx.layer_painter(egui::LayerId::background()), rect));
    }
}
