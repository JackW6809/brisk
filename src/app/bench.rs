//! The `--bench` run and the `--shot` capture: dev harnesses driven from the
//! frame loop.

use super::*;

impl App {
    pub(super) fn start_bench(&mut self) {
        // A stamp left from before (an earlier run, then idle) would count
        // the whole gap as the first frame.
        self.pacer.restart_stamps();
        self.pacer.take_ticks();
        self.bench = Some(Bench {
            frame: 0,
            total: 600,
            start: self.cam,
            last: None,
            extra: 0,
            dts: Vec::new(),
            cpu: Vec::new(),
            steps: Vec::new(),
            t0: Instant::now(),
            trace: Vec::new(),
        });
    }

    pub(super) fn step_bench(&mut self, ctx: &egui::Context, stamp: Option<f64>, cpu_ms: f32, media_start: f64, prev_frame_ms: f32) {
        let Some(b) = &mut self.bench else { return };
        // BRISK_BENCH_TRACE=1: every frame's stamp, when update began on the
        // same clock, update's time and the whole previous frame's time.
        if bench_trace() {
            let at = stamp.unwrap_or(0.0);
            let causes: Vec<String> = ctx.repaint_causes().iter().map(|c| format!("{c}")).collect();
            b.trace.push(format!("[{at:.5},{media_start:.5},{cpu_ms:.3},{prev_frame_ms:.3},{:?}]", causes.join(" | ")));
        }
        // Frames are stamped like iD's bench stamps requestAnimationFrame
        // (bench/id_bench.html): with the time of the refresh the frame is
        // for, not the moment the code got to run. A frame that ran late
        // but in time is not a skipped refresh, and how long update took
        // is the cpu figure. With a display link that is the link's
        // timestamp; without one it is the time egui stamped the frame with
        // when it began, the closest thing eframe has to a rAF time.
        // (No stamp yet: the display link has not ticked.)
        if let Some(stamp) = stamp {
            match b.last.replace(stamp) {
                Some(last) if stamp <= last => b.extra += 1,
                Some(last) => {
                    b.dts.push((stamp - last) as f32 * 1000.0);
                    b.cpu.push(cpu_ms);
                    for &(name, v) in &self.frame_steps {
                        match b.steps.iter_mut().find(|s| s.0 == name) {
                            Some(s) => {
                                s.1 += v;
                                s.2 = s.2.max(v);
                            }
                            None => b.steps.push((name, v, v)),
                        }
                    }
                }
                None => {}
            }
        }
        b.frame += 1;
        let done = if bench_pinch() {
            // Zoom in and out at the start point by the clock, as a trackpad
            // pinch would: z17 -> z18 -> z16 -> z17, PINCH_CYCLES times.
            let secs = b.t0.elapsed().as_secs_f64().min(PINCH_PERIOD * PINCH_CYCLES);
            self.cam.center = b.start.center;
            self.cam.zoom = 17.0 + (secs / PINCH_PERIOD * std::f64::consts::TAU).sin();
            b.frame > 1 && secs >= PINCH_PERIOD * PINCH_CYCLES
        } else if bench_travel() {
            // Pan east by the clock, at z17, into areas not loaded yet.
            let secs = b.t0.elapsed().as_secs_f64().min(travel_secs());
            self.cam.center = [b.start.center[0] + TRAVEL_SPEED * secs, b.start.center[1]];
            self.cam.zoom = 17.0;
            b.frame > 1 && secs >= travel_secs()
        } else {
            // A loop around the start point, zooming between z16 and z18.
            let t = b.frame as f64 / b.total as f64 * std::f64::consts::TAU;
            let radius = 400.0; // Mercator metres
            self.cam.center = [b.start.center[0] + radius * t.sin(), b.start.center[1] + radius * (1.0 - t.cos())];
            self.cam.zoom = 17.0 + 1.0 * (2.0 * t).sin();
            b.frame > b.total
        };
        self.pacer.want_frame(ctx);
        if done && b.dts.is_empty() {
            // Every frame had no new stamp: the display link never ticked
            // (a hidden window, say), so there is nothing to report.
            println!("BENCH {{\"frames\":0,\"extra_frames\":{}}}", b.extra);
            self.cam = b.start;
            self.bench = None;
            self.bench_result = Some("no frames timed: the display never refreshed the window".into());
            if self.exit_after_bench {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if done {
            let mut d = b.dts.clone();
            d.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mean = d.iter().sum::<f32>() / d.len() as f32;
            let p95 = d[(d.len() as f32 * 0.95) as usize];
            let worst = *d.last().unwrap();
            let cpu = b.cpu.iter().sum::<f32>() / b.cpu.len() as f32;
            let mut c = b.cpu.clone();
            c.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let cpu95 = c[(c.len() as f32 * 0.95) as usize];
            let r = format!(
                "{} frames, {} segments\nmean {:.2} ms ({:.0} fps), p95 {:.2} ms, worst {:.2} ms\ncpu per frame: mean {:.3} ms, p95 {:.3} ms",
                d.len(),
                self.geo.segs.len(),
                mean,
                1000.0 / mean,
                p95,
                worst,
                cpu,
                cpu95
            );
            println!(
                "BENCH {{\"frames\":{},\"segments\":{},\"nodes\":{},\"ways\":{},\"mean_ms\":{:.3},\"p95_ms\":{:.3},\"worst_ms\":{:.3},\"cpu_mean_ms\":{:.4},\"cpu_p95_ms\":{:.4},\"extra_frames\":{}}}",
                d.len(),
                self.geo.segs.len(),
                self.store.cur.nodes.len(),
                self.store.cur.ways.len(),
                mean,
                p95,
                worst,
                cpu,
                cpu95,
                b.extra
            );
            // Per-frame times in order, for plotting.
            let frames: Vec<String> = b.dts.iter().map(|v| format!("{v:.2}")).collect();
            println!("BENCH_FRAMES [{}]", frames.join(","));
            if bench_trace() {
                println!("BENCH_TRACE [{}]", b.trace.join(","));
                let ticks: Vec<String> = self.pacer.take_ticks().iter().map(|t| format!("[{:.5},{:.5},{:.5},{}]", t.0, t.1, t.2, t.3 as u8)).collect();
                println!("BENCH_TICKS [{}]", ticks.join(","));
            }
            let n = b.cpu.len().max(1) as f32;
            for (name, total, worst) in &b.steps {
                println!("BENCH_STEP {name:<10} mean {:.3} ms  worst {:.3} ms", total / n, worst);
            }
            self.cam = b.start;
            self.bench = None;
            // What stopping costs: the checks over everything loaded.
            let c0 = Instant::now();
            self.run_checks();
            println!("BENCH_CHECKS {:.1} ms over {} ways", c0.elapsed().as_secs_f64() * 1000.0, self.store.cur.ways.len());
            self.bench_result = Some(r);
            if self.exit_after_bench {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

pub(crate) struct Bench {
    frame: usize,
    total: usize,
    start: Camera,
    /// The previous frame's stamp (see `step_bench`), in seconds.
    last: Option<f64>,
    /// Frames that ran for a stamp already seen: not from a refresh.
    extra: usize,
    dts: Vec<f32>,
    cpu: Vec<f32>,
    /// Per-step CPU time over the run: (step, total ms, worst ms).
    steps: Vec<(&'static str, f32, f32)>,
    /// When the run started (the travel benchmark moves by time).
    t0: Instant,
    /// BRISK_BENCH_TRACE rows: [stamp, update start, update ms, previous frame ms].
    trace: Vec<String>,
}

fn bench_trace() -> bool {
    std::env::var_os("BRISK_BENCH_TRACE").is_some()
}

/// BRISK_BENCH_TRAVEL=1 with --bench: instead of the preloaded loop, pan
/// east at a steady speed into areas not loaded yet, loading as in normal
/// use. Matches `runTravel()` in bench/id_bench.html.
pub(super) const TRAVEL_SECS: f64 = 30.0;

/// TRAVEL_SECS, or BRISK_BENCH_TRAVEL_SECS: a longer run loads more data,
/// for costs that grow with what is loaded.
fn travel_secs() -> f64 {
    std::env::var("BRISK_BENCH_TRAVEL_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(TRAVEL_SECS)
}

/// Mercator metres per second (about 150 m/s on the ground in the Midlands).
pub(super) const TRAVEL_SPEED: f64 = 250.0;

pub(super) fn bench_travel() -> bool {
    std::env::var_os("BRISK_BENCH_TRAVEL").is_some()
}

/// BRISK_BENCH_PINCH=1 with --bench: instead of the loop, zoom between z16
/// and z18 at the start point by the clock (a 5 s sine, three times), like a
/// trackpad pinch. Matches `runPinch()` in the iD comparison page.
pub(super) const PINCH_PERIOD: f64 = 5.0;
pub(super) const PINCH_CYCLES: f64 = 3.0;

pub(super) fn bench_pinch() -> bool {
    std::env::var_os("BRISK_BENCH_PINCH").is_some()
}

/// z16 tiles within about 2 km of a point (the benchmark loop plus its view).
pub(super) fn bench_area_tiles(lon: f64, lat: f64) -> Vec<(u32, u32)> {
    let c = project(lon, lat);
    let r = 2000.0 / crate::geo::ground_factor(lat);
    let a = unproject([c[0] - r, c[1] - r]);
    let b = unproject([c[0] + r, c[1] + r]);
    let (x0, y1) = lonlat_to_tile(a.0, a.1, LOAD_ZOOM);
    let (x1, y0) = lonlat_to_tile(b.0, b.1, LOAD_ZOOM);
    let mut out = Vec::new();
    for x in x0..=x1 {
        for y in y0..=y1 {
            out.push((x, y));
        }
    }
    out
}

impl App {
    /// `--shot`: once data and imagery have settled, capture the window to a PNG and exit.
    pub(super) fn screenshot_step(&mut self, ctx: &egui::Context, loading: bool) {
        let Some(path) = self.shot.clone() else { return };
        for ev in ctx.input(|i| i.raw.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = ev {
                let img = image::RgbaImage::from_raw(image.width() as u32, image.height() as u32, image.as_raw().to_vec());
                match img.map(|i| i.save(&path)) {
                    Some(Ok(())) => {
                        println!("SHOT {path}");
                        println!("ISSUES {}", self.issues.len());
                        for i in self.issues.iter().take(60) {
                            println!("  {} | {}", i.kind, i.message);
                        }
                    }
                    other => eprintln!("screenshot failed: {other:?}"),
                }
                self.shot = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                return;
            }
        }
        if self.shot_requested {
            ctx.request_repaint();
            return;
        }
        // With nothing loaded (every tile failed) there is no geometry to wait for.
        let all_failed = self.loaded.values().all(|s| matches!(s, TileLoad::Failed(_)));
        let drawn = self.segs_rev == self.store.revision || (self.origin.is_none() && all_failed);
        let overlays = self.plugins.iter().map(|p| p.loading()).sum::<usize>()
            + self.custom.loading()
            + self.qa.loading()
            + self.photos.loading();
        // Below the load zoom no data is asked for, so don't wait for any.
        let wants_data = !(self.auto_load && self.cam.zoom < LOAD_ZOOM as f64);
        let ready = !loading
            && (!self.loaded.is_empty() || !wants_data)
            && drawn
            && self.tiles.loading() == 0
            && overlays == 0
            && !self.inspector.taginfo.busy();
        self.idle_frames = if ready { self.idle_frames + 1 } else { 0 };
        if self.idle_frames == 10 {
            if self.original_on_load && self.store.has_changes() {
                self.original_on_load = false;
                self.toggle_original();
                self.idle_frames = 1;
                return;
            }
            let mut started = false;
            self.with_plugins(|p, app| started = started || p.bench_start(app, ctx));
            if started {
                self.idle_frames = 1;
                return;
            }
            if let Some([lon, lat]) = self.pick.take() {
                if self.index.revision != self.store.revision {
                    self.index.rebuild(&self.store);
                }
                // A suggestion marker there takes the click first, as on the map.
                let rect = self.map_rect;
                let tip = self.cam.to_screen(project(lon, lat), rect) - egui::vec2(0.0, 12.0);
                let mut marker = None;
                self.with_plugins(|p, app| marker = marker.take().or_else(|| p.bench_marker(app, ctx, tip, rect)));
                if let Some(what) = marker {
                    println!("PICK {what}");
                    self.idle_frames = 1;
                    return;
                }
                if self.qa_click(ctx, tip, rect) {
                    println!("PICK qa");
                    self.idle_frames = 1;
                    return;
                }
                let at = tip + egui::vec2(0.0, 12.0);
                if self.photo_click(ctx, Some(at), rect) {
                    println!("PICK photo");
                    self.idle_frames = 1;
                    return;
                }
                if let Some(f) = self.custom_at(at, rect) {
                    self.custom_select(f, at);
                    println!("PICK custom {f}");
                    self.idle_frames = 1;
                    return;
                }
                let mut picked = None;
                self.with_plugins(|p, app| picked = picked.take().or_else(|| p.bench_pick(app, ctx, at, rect)));
                if let Some(what) = picked {
                    println!("PICK {what}");
                    self.idle_frames = 1;
                    return;
                }
                self.selected = match self.pick(project(lon, lat)) {
                    Some(Hit::Node(n)) => Some(ERef::node(n)),
                    Some(Hit::Segment(w, _, _)) => Some(ERef::way(w)),
                    _ => None,
                };
                println!("PICK {:?}", self.selected);
                if self.menu_on_pick {
                    let w = project(lon, lat);
                    self.fake_right_click = Some((w, 0));
                }
                self.idle_frames = 1;
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        // ~3 s of quiet lets imagery tiles arrive.
        if self.idle_frames > 60 {
            self.shot_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
    }
}
