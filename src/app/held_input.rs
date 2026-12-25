//! A click that arrives all in one frame, taken over two.
//!
//! A trackpad tap often gives egui the press and the release in one frame.
//! egui takes the focus from a text box when it draws it in that frame, so
//! whatever is drawn before the box and acts on the click replaces or
//! clears the box's text first. With the two in frames of their own,
//! everything typed is saved.

use super::*;

/// Where this frame's events have to stop while a box has the focus: the
/// index of the first that must wait for the next frame, if any. That is
/// the release of a button pressed earlier in the same frame, or a press
/// with typing before it in the same frame: egui drops such text, as the
/// box has lost the focus by the time it reads it. Everything from there on
/// waits, so the order of events is kept.
fn stop_at(events: &[egui::Event]) -> Option<usize> {
    let mut pressed_now = Vec::new();
    let mut typed = false;
    events.iter().position(|e| match e {
        egui::Event::PointerButton { button, pressed: true, .. } => {
            pressed_now.push(*button);
            typed
        }
        egui::Event::PointerButton { button, pressed: false, .. } => pressed_now.contains(button),
        egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Cut | egui::Event::Ime(_) | egui::Event::Key { pressed: true, .. } => {
            typed = true;
            false
        }
        _ => false,
    })
}

impl App {
    /// Puts the events held from the last frame in front of this one's, and
    /// holds back what `stop_at` says. With nothing focused and nothing
    /// held, every event goes straight through.
    pub(super) fn hold_taps(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if self.held_input.is_empty() && !ctx.wants_keyboard_input() {
            return;
        }
        // Held events go through the rule again, focus or not (a double tap
        // takes three frames).
        let mut events = std::mem::take(&mut self.held_input);
        events.append(&mut raw.events);
        if let Some(i) = stop_at(&events) {
            self.held_input = events.split_off(i);
        }
        raw.events = events;
    }

    /// Asks for the next frame while events are held, or the click would
    /// wait for the mouse to move. `update` calls this, not the hook: a
    /// request made before the pass can be dropped (when the frame was
    /// itself asked for at once, egui calls nobody, then forgets it as the
    /// pass begins).
    pub(super) fn wake_for_held(&self, ctx: &egui::Context) {
        if !self.held_input.is_empty() {
            crate::pacing::wake(ctx);
        }
    }
}

#[cfg(test)]
mod stop_tests {
    use super::stop_at;
    use eframe::egui::{self, Event, Key, PointerButton, Pos2};

    fn button(button: PointerButton, pressed: bool) -> Event {
        Event::PointerButton { pos: Pos2::ZERO, button, pressed, modifiers: Default::default() }
    }

    fn down() -> Event {
        button(PointerButton::Primary, true)
    }

    fn up() -> Event {
        button(PointerButton::Primary, false)
    }

    fn moved() -> Event {
        Event::PointerMoved(Pos2::new(5.0, 5.0))
    }

    fn key(pressed: bool) -> Event {
        Event::Key { key: Key::Backspace, physical_key: None, pressed, repeat: false, modifiers: Default::default() }
    }

    #[test]
    fn a_tap_stops_at_its_release() {
        assert_eq!(stop_at(&[moved(), down(), up()]), Some(2));
    }

    #[test]
    fn a_double_tap_takes_three_frames() {
        let mut events = vec![down(), up(), down(), up()];
        let mut frames = Vec::new();
        while let Some(i) = stop_at(&events) {
            let rest = events.split_off(i);
            frames.push(std::mem::replace(&mut events, rest));
        }
        frames.push(events);
        assert_eq!(frames, [vec![down()], vec![up(), down()], vec![up()]]);
    }

    #[test]
    fn typing_then_a_tap_stops_at_the_press_then_at_the_release() {
        for typing in [Event::Text("a".into()), Event::Paste("a".into()), Event::Cut, Event::Ime(egui::ImeEvent::Commit("a".into())), key(true)] {
            assert_eq!(stop_at(&[typing.clone(), moved(), down(), up()]), Some(2), "{typing:?}");
        }
        assert_eq!(stop_at(&[down(), up()]), Some(1));
        // A key let go, or typing after the press, is no reason to wait.
        assert_eq!(stop_at(&[key(false), down()]), None);
        assert_eq!(stop_at(&[down(), Event::Text("a".into())]), None);
    }

    #[test]
    fn a_press_a_release_or_a_drag_alone_goes_through() {
        assert_eq!(stop_at(&[moved(), down()]), None);
        assert_eq!(stop_at(&[moved(), up()]), None);
        assert_eq!(stop_at(&[down(), moved(), moved()]), None);
        assert_eq!(stop_at(&[moved(), moved()]), None);
        assert_eq!(stop_at(&[up(), down()]), None);
        assert_eq!(stop_at(&[]), None);
    }

    #[test]
    fn two_buttons_are_told_apart() {
        let (other_down, other_up) = (button(PointerButton::Secondary, true), button(PointerButton::Secondary, false));
        assert_eq!(stop_at(&[down(), other_up.clone()]), None);
        assert_eq!(stop_at(&[down(), other_down.clone(), other_up, up()]), Some(2));
        assert_eq!(stop_at(&[other_down, down(), up()]), Some(2));
    }
}

#[cfg(test)]
pub(super) mod panel_harness {
    //! The window's real panels in a headless egui context, driven with
    //! events that go through `raw_input_hook` as eframe's do.
    use crate::app::*;
    use eframe::egui::{Event, Pos2};

    pub(in crate::app) struct Window {
        pub(in crate::app) app: App,
        pub(in crate::app) ctx: egui::Context,
        /// Every piece of text the last frame drew, and where.
        pub(in crate::app) texts: Vec<(String, Rect)>,
        pub(in crate::app) map: Rect,
        time: f64,
    }

    fn collect(s: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match s {
            egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()))),
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
            _ => {}
        }
    }

    impl Window {
        pub(in crate::app) fn new(mut app: App) -> Self {
            app.origin = Some(app.cam.center);
            app.auto_load = false;
            app.rail_open = true;
            app.rail_prev = (app.rail_sel(), app.pane);
            let mut w = Window { app, ctx: Default::default(), texts: vec![], map: Rect::NOTHING, time: 0.0 };
            for _ in 0..3 {
                w.frame(vec![]);
            }
            w
        }

        pub(in crate::app) fn frame(&mut self, events: Vec<Event>) {
            self.time += 0.05;
            let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1400.0, 3000.0));
            let mut raw = egui::RawInput { screen_rect: Some(screen), time: Some(self.time), events, focused: true, ..Default::default() };
            let (app, map) = (&mut self.app, &mut self.map);
            eframe::App::raw_input_hook(app, &self.ctx, &mut raw);
            let out = self.ctx.run(raw, |ctx| {
                app.wake_for_held(ctx);
                egui::TopBottomPanel::top("toolbar").show(ctx, |ui| app.toolbar(ui));
                app.sync_rail();
                egui::SidePanel::left("rail").exact_width(48.0).resizable(false).show(ctx, |ui| app.rail(ui));
                if app.rail_open {
                    egui::SidePanel::left("panel").exact_width(420.0).show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| app.side_panel(ui, *map));
                    });
                }
                egui::CentralPanel::default().show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                    *map = rect;
                    app.map_rect = rect;
                    app.handle_map_input(ctx, &resp, rect);
                    app.draw_menu(ctx);
                });
                app.typing = ctx.wants_keyboard_input();
            });
            self.texts.clear();
            for s in &out.shapes {
                collect(&s.shape, &mut self.texts);
            }
        }

        /// The middle of the `nth` piece of text reading `text`.
        pub(in crate::app) fn at(&self, text: &str, nth: usize) -> Pos2 {
            self.texts
                .iter()
                .filter(|t| t.0 == text)
                .nth(nth)
                .unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts.iter().map(|t| &t.0).collect::<Vec<_>>()))
                .1
                .center()
        }

        pub(in crate::app) fn button(p: Pos2, pressed: bool) -> Event {
            Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
        }

        /// A click with press and release in frames of their own.
        pub(in crate::app) fn click(&mut self, p: Pos2) {
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![Self::button(p, true)]);
            self.frame(vec![Self::button(p, false)]);
            self.frame(vec![]);
        }

        pub(in crate::app) fn key_event(key: Key) -> Event {
            Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }
        }

        pub(in crate::app) fn key(&mut self, key: Key) {
            self.frame(vec![Self::key_event(key)]);
            self.frame(vec![]);
        }

        pub(in crate::app) fn typ(&mut self, s: &str) {
            self.frame(vec![Event::Text(s.into())]);
        }

        pub(in crate::app) fn focused(&self) -> bool {
            self.ctx.memory(|m| m.focused()).is_some()
        }
    }
}

#[cfg(test)]
mod tap_tests {
    //! Typing in a box and then tapping, with the real panels.
    use super::panel_harness::Window;
    use crate::app::*;
    use eframe::egui::{Event, Pos2};

    fn tags(kv: &[(&str, &str)]) -> Tags {
        kv.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// A selected pool (its tags are outdated) named "Old", and a cafe
    /// about 20 m east of it.
    fn window() -> (Window, Id, Id) {
        let mut app = test_app();
        let pool = app.store.add_node(-0.1, 51.5, tags(&[("amenity", "swimming_pool"), ("name", "Old")]));
        let cafe = app.store.add_node(-0.0998, 51.5, tags(&[("amenity", "cafe")]));
        app.selected = Some(ERef::node(pool));
        (Window::new(app), pool, cafe)
    }

    /// Types "NEW" after the name, then taps at `target`: once with the
    /// typing in an earlier frame and once in the tap's own frame. `after`
    /// checks what the tap did.
    fn type_then_tap(target: impl Fn(&Window, Id) -> Pos2, after: impl Fn(&Window, Id)) {
        for same_frame in [false, true] {
            let (mut w, pool, cafe) = window();
            let p = w.at("Old", 0);
            w.click(p);
            w.key(Key::End);
            let p = target(&w, cafe);
            w.frame(vec![Event::PointerMoved(p)]);
            let mut events = vec![Event::Text("NEW".into())];
            if !same_frame {
                w.frame(std::mem::take(&mut events));
            }
            events.extend([Window::button(p, true), Window::button(p, false)]);
            w.frame(events);
            for _ in 0..3 {
                w.frame(vec![]);
            }
            assert_eq!(w.app.store.cur.nodes[&pool].tags["name"], "OldNEW", "same frame: {same_frame}");
            after(&w, cafe);
        }
    }

    #[test]
    fn a_tap_on_upgrade_upgrades_and_keeps_the_name() {
        type_then_tap(
            |w, _| w.at("Upgrade the tags", 0),
            |w, _| {
                let tags = &w.app.store.cur.nodes[&w.app.selected.expect("still selected").id].tags;
                assert_eq!(tags.get("leisure").map(String::as_str), Some("swimming_pool"), "{tags:?}");
                assert!(!tags.contains_key("amenity"), "{tags:?}");
            },
        );
    }

    #[test]
    fn a_tap_on_the_text_tab_keeps_the_name() {
        type_then_tap(|w, _| w.at("Text", 0), |w, _| assert!(w.texts.iter().any(|t| t.0 == "Apply tags")));
    }

    #[test]
    fn a_tap_on_point_in_the_toolbar_keeps_the_name() {
        type_then_tap(|w, _| w.at("Point", 0), |w, _| assert_eq!(w.app.mode, Mode::AddPoint));
    }

    #[test]
    fn a_tap_on_a_rail_button_keeps_the_name() {
        // The second button, Background: under the toolbar, 36 high and 4 apart.
        type_then_tap(
            |w, _| pos2(24.0, w.map.top() + 8.0 + 40.0 + 18.0),
            |w, _| assert_eq!(w.app.pane, Pane::Background),
        );
    }

    #[test]
    fn a_tap_on_another_feature_keeps_the_name() {
        type_then_tap(
            |w, cafe| {
                let n = &w.app.store.cur.nodes[&cafe];
                w.app.cam.to_screen(project(n.lon, n.lat), w.map)
            },
            |w, cafe| assert_eq!(w.app.selected, Some(ERef::node(cafe))),
        );
    }

    #[test]
    fn nothing_is_held_without_focus() {
        let (mut w, ..) = window();
        let tap = || egui::RawInput { events: vec![Window::button(pos2(900.0, 900.0), true), Window::button(pos2(900.0, 900.0), false)], ..Default::default() };
        let mut raw = tap();
        eframe::App::raw_input_hook(&mut w.app, &w.ctx, &mut raw);
        assert_eq!(raw, tap());
    }

    /// A request from the hook can be dropped (see `wake_for_held`), so it
    /// makes none, and the one made during the pass gets through. A frame
    /// with no events of its own, so that egui asks for nothing itself.
    #[test]
    fn a_held_tap_asks_for_another_frame_during_the_pass() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let (mut w, ..) = window();
        let p = w.at("Old", 0);
        w.click(p);
        for _ in 0..20 {
            w.frame(vec![]);
        }
        let at_once = std::sync::Arc::new(AtomicUsize::new(0));
        let count = at_once.clone();
        w.ctx.set_request_repaint_callback(move |info| {
            if info.delay.is_zero() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let ctx = w.ctx.clone();
        let pass = |app: &App| {
            let _ = ctx.run(Default::default(), |ctx| app.wake_for_held(ctx));
            at_once.swap(0, Ordering::SeqCst)
        };
        let tap = vec![Window::button(pos2(900.0, 900.0), true), Window::button(pos2(900.0, 900.0), false)];
        let mut raw = egui::RawInput { events: tap, ..Default::default() };
        eframe::App::raw_input_hook(&mut w.app, &ctx, &mut raw);
        assert_eq!(w.app.held_input.len(), 1);
        assert_eq!(at_once.load(Ordering::SeqCst), 0, "asked for before the pass");
        assert!(pass(&w.app) > 0, "no frame asked for");
        w.app.held_input.clear();
        pass(&w.app);
        assert_eq!(pass(&w.app), 0, "nothing held, nothing asked");
    }
}
