//! GPU map renderer.
//!
//! Two instanced pipelines, both uploaded only when the data changes
//! (panning and zooming change one small uniform):
//!
//! * **Bands** - the tinted strip iD draws just inside an area's edge
//!   (`fill-partial`: a 60 px stroke clipped to the area, so 30 px inside).
//!   Each area edge is one trapezoid between the edge and its inward offset;
//!   neighbouring trapezoids share mitred corners, so they neither gap nor
//!   overlap.
//! * **Segments** - every way segment is one instance. The vertex shader
//!   expands it into a screen-space quad; the fragment shader draws a
//!   round-capped, anti-aliased line by distance to the segment, with
//!   optional dashes (measured along the whole way, as SVG does), one-way
//!   arrows every 36 px (as iD), or a dot (zero-length segment).
//!
//! Widths are in screen points like iD's CSS, with iD's "low-zoom" widths
//! below ~z17.

use eframe::egui;
use eframe::egui_wgpu::{self, wgpu};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use wgpu::util::DeviceExt;

/// `Seg::style` kinds (bits 0-3).
pub const KIND_LINE: u32 = 0;
pub const KIND_ARROWS: u32 = 1;
/// A dot only shown at z16+ (junction and end vertices).
pub const KIND_VERTEX: u32 = 2;
/// Bit 4: square (butt) dash ends instead of round.
pub const BUTT: u32 = 1 << 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Seg {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    pub color: u32,
    /// Width in points (normal zoom).
    pub width: f32,
    /// Distance along the way at p0, Mercator metres (for dashes and arrows).
    pub dist0: f32,
    /// kind | flags | dash_on*2 << 8 | dash_off*2 << 16 | low-zoom width*4 << 24.
    pub style: u32,
    /// A second dash pair after the first (iD's four-value dash arrays):
    /// on*2 | off*2 << 8, or 0.
    pub dash2: u32,
}

impl Seg {
    pub fn style(kind: u32, dash: Option<(f32, f32)>, low_width: f32) -> u32 {
        let (on, off) = dash.unwrap_or((0.0, 0.0));
        let q = |v: f32, k: f32| ((v * k).round() as u32).min(255);
        kind | q(on, 2.0) << 8 | q(off, 2.0) << 16 | q(low_width, 4.0) << 24
    }

    pub fn dash2(dash: Option<(f32, f32)>) -> u32 {
        let (on, off) = dash.unwrap_or((0.0, 0.0));
        let q = |v: f32| ((v * 2.0).round() as u32).min(255);
        q(on) | q(off) << 8
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Band {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    /// Inward mitre vectors at p0 and p1 (unit normal / cos(half angle)).
    pub m0: [f32; 2],
    pub m1: [f32; 2],
    pub color: u32,
    /// Widest the band may get, Mercator metres (about the area's inradius),
    /// so small areas fill instead of overlapping themselves.
    pub max_w: f32,
    /// Atlas slot + 1 of the fill pattern drawn over the colour, or 0.
    pub pattern: u32,
}

/// iD's 32 x 32 fill pattern images, in atlas order (8 per row).
pub const PATTERN_IMAGES: &[&str] = &[
    "bushes", "cemetery", "cemetery_buddhist", "cemetery_christian", "cemetery_jewish", "cemetery_muslim",
    "construction", "dots", "farmland", "farmyard", "flowers", "forest", "forest_broadleaved", "forest_leafless",
    "forest_needleleaved", "grass", "landfill", "lines", "orchard", "pond", "quarry", "vineyard", "waves", "wetland",
    "wetland_bog", "wetland_marsh", "wetland_reedbed", "wetland_swamp",
];

fn pattern_png(name: &str) -> &'static [u8] {
    macro_rules! p {
        ($($n:literal),*) => {
            match name {
                $($n => include_bytes!(concat!("../assets/patterns/", $n, ".png")),)*
                _ => &[],
            }
        };
    }
    p!(
        "bushes", "cemetery", "cemetery_buddhist", "cemetery_christian", "cemetery_jewish", "cemetery_muslim",
        "construction", "dots", "farmland", "farmyard", "flowers", "forest", "forest_broadleaved", "forest_leafless",
        "forest_needleleaved", "grass", "landfill", "lines", "orchard", "pond", "quarry", "vineyard", "waves", "wetland",
        "wetland_bog", "wetland_marsh", "wetland_reedbed", "wetland_swamp"
    )
}

/// The patterns packed into one RGBA atlas, 8 across.
fn pattern_atlas() -> (u32, u32, Vec<u8>) {
    let (w, h) = (8 * 32, PATTERN_IMAGES.len().div_ceil(8) as u32 * 32);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for (i, name) in PATTERN_IMAGES.iter().enumerate() {
        let Ok(img) = image::load_from_memory(pattern_png(name)) else { continue };
        let img = img.to_rgba8();
        let (ox, oy) = ((i % 8) as u32 * 32, (i / 8) as u32 * 32);
        for y in 0..32.min(img.height()) {
            for x in 0..32.min(img.width()) {
                let px = img.get_pixel(x, y).0;
                let o = (((oy + y) * w + ox + x) * 4) as usize;
                out[o..o + 4].copy_from_slice(&px);
            }
        }
    }
    (w, h, out)
}

/// One area: its polygon as a triangle fan (for the stencil clip) and its
/// band trapezoids.
#[derive(Clone, Copy, Debug)]
pub struct AreaDraw {
    /// min x, min y, max x, max y (Mercator metres relative to the origin).
    pub bbox: [f32; 4],
    pub fan: (u32, u32),
    pub band: (u32, u32),
}

/// Everything the GPU draws for the data.
#[derive(Default)]
pub struct Geometry {
    pub bands: Vec<Band>,
    /// Triangle-list vertices of every area's fan.
    pub fan: Vec<[f32; 2]>,
    pub areas: Vec<AreaDraw>,
    pub segs: Vec<Seg>,
    /// How many of `segs` (from the start) draw under the area fills: lines
    /// below layer 0, as iD's "covered" group.
    pub covered: u32,
    /// Ways hidden only because their multipolygon's group is hidden
    /// (untagged members): the app hides them from picking too.
    pub hidden_ways: std::collections::HashSet<crate::osm::Id>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Uniforms {
    /// View centre, Mercator metres relative to the data origin.
    pub center: [f32; 2],
    /// Viewport size in points.
    pub viewport: [f32; 2],
    /// Points per Mercator metre.
    pub scale: f32,
    /// Physical pixels per point (for anti-aliasing).
    pub ppp: f32,
    pub zoom: f32,
    /// 1.0 when iD would use its thinner "low-zoom" styles.
    pub low_zoom: f32,
}

const SHADER: &str = r#"
struct U {
    center: vec2<f32>,
    viewport: vec2<f32>,
    scale: f32,
    ppp: f32,
    zoom: f32,
    low_zoom: f32,
};
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var pat_tex: texture_2d<f32>;
@group(0) @binding(2) var pat_smp: sampler;

fn to_points(m: vec2<f32>) -> vec2<f32> {
    let d = (m - u.center) * u.scale;
    return vec2<f32>(u.viewport.x * 0.5 + d.x, u.viewport.y * 0.5 - d.y);
}

fn to_ndc(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p.x / u.viewport.x * 2.0 - 1.0, 1.0 - p.y / u.viewport.y * 2.0, 0.0, 1.0);
}

// ---------------------------------------------------------------- segments

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) p: vec2<f32>,
    @location(1) a: vec2<f32>,
    @location(2) b: vec2<f32>,
    @location(3) hw: f32,
    @location(4) color: vec4<f32>,
    @location(5) @interpolate(flat) style: u32,
    @location(6) d0: f32,
    @location(7) @interpolate(flat) dash2: u32,
};

@vertex
fn vs_main(
    @builtin(vertex_index) vi: u32,
    @location(0) p0: vec2<f32>,
    @location(1) p1: vec2<f32>,
    @location(2) color: u32,
    @location(3) width: f32,
    @location(4) dist0: f32,
    @location(5) style: u32,
    @location(6) dash2: u32,
) -> VOut {
    var out: VOut;
    let kind = style & 15u;
    if (kind == 2u && u.zoom < 16.0) {
        out.pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        return out;
    }
    let a = to_points(p0);
    let b = to_points(p1);
    var w = width;
    let lw = f32(style >> 24u) * 0.25;
    if (u.low_zoom > 0.5 && lw > 0.0) {
        w = lw;
    }
    var hw = max(w, 0.6) * 0.5;
    var pad = hw + 1.5 / u.ppp;
    var pad_along = pad;
    if (kind == 1u) {
        // Arrows are 12 x 6 points and can hang over the segment ends.
        hw = 3.0;
        pad = 4.0;
        pad_along = 8.0;
    }
    var dir = vec2<f32>(1.0, 0.0);
    let len = length(b - a);
    if (len > 1e-4) {
        dir = (b - a) / len;
    }
    let nrm = vec2<f32>(-dir.y, dir.x);
    var ends = array<f32, 6>(0.0, 0.0, 1.0, 0.0, 1.0, 1.0);
    var sides = array<f32, 6>(-1.0, 1.0, 1.0, -1.0, 1.0, -1.0);
    let e = ends[vi];
    let s = sides[vi];
    var base = a;
    var along = -pad_along;
    if (e > 0.5) {
        base = b;
        along = pad_along;
    }
    let p = base + dir * along + nrm * s * pad;
    out.pos = to_ndc(p);
    out.p = p;
    out.a = a;
    out.b = b;
    out.hw = hw;
    out.color = unpack4x8unorm(color);
    out.style = style;
    out.d0 = dist0 * u.scale;
    out.dash2 = dash2;
    return out;
}

fn arrow_alpha(in: VOut) -> f32 {
    let ab = in.b - in.a;
    let len = length(ab);
    if (len < 1e-3) {
        return 0.0;
    }
    let dir = ab / len;
    let rel = in.p - in.a;
    let local = dot(rel, dir);
    // Screen y points down, so flip to keep "left of travel" positive.
    let v = -(dir.x * rel.y - dir.y * rel.x);
    // Arrows sit at 18 + 36k points along the way; each belongs to the
    // segment its centre falls on.
    let along = in.d0 + local;
    let k = round((along - 18.0) / 36.0);
    let c = 18.0 + 36.0 * k - in.d0;
    if (c < 0.0 || c >= len) {
        return 0.0;
    }
    // iD's marker: viewBox 10 x 5 drawn at 12 x 6 points, refX 4.
    let x = (local - c) / 1.2 + 4.0;
    let y = abs(v / 1.2);
    let shaft = max(max(-x, x - 6.0), y - 0.5);
    let head = max(5.0 - x, (y - (10.0 - x) * 0.5) * 0.894);
    let d = min(shaft, head) * 1.2;
    return clamp(0.5 - d * u.ppp, 0.0, 1.0);
}

@fragment
fn fs_main(in: VOut) -> @location(0) vec4<f32> {
    let kind = in.style & 15u;
    var alpha = 0.0;
    if (kind == 1u) {
        alpha = arrow_alpha(in) * in.color.a;
    } else {
        let ab = in.b - in.a;
        let l2 = dot(ab, ab);
        var t = 0.0;
        if (l2 > 1e-8) {
            t = clamp(dot(in.p - in.a, ab) / l2, 0.0, 1.0);
        }
        let d = length(in.p - (in.a + ab * t));
        alpha = clamp((in.hw - d) * u.ppp + 0.5, 0.0, 1.0) * in.color.a;
        let on = f32((in.style >> 8u) & 255u) * 0.5;
        if (on > 0.0 && l2 > 1e-8) {
            var off = f32((in.style >> 16u) & 255u) * 0.5;
            var on2 = on;
            // The optional second pair (four-value dash arrays).
            var on_b = f32(in.dash2 & 255u) * 0.5;
            var off_b = f32((in.dash2 >> 8u) & 255u) * 0.5;
            if (u.low_zoom > 0.5) {
                on2 = on * 0.5;
                off = off * 0.5;
                on_b = on_b * 0.5;
                off_b = off_b * 0.5;
            }
            let len = sqrt(l2);
            let along = in.d0 + dot(in.p - in.a, ab) / len;
            let period = on2 + off + on_b + off_b;
            var m = along - floor(along / period) * period;
            var dash_len = on2;
            if (m >= on2 + off && on_b > 0.0) {
                m = m - (on2 + off);
                dash_len = on_b;
            }
            // Soft dash ends, one pixel wide.
            let edge = min(m, dash_len - m);
            alpha = alpha * clamp(edge * u.ppp + 0.5, 0.0, 1.0);
        }
    }
    if (alpha <= 0.0) {
        discard;
    }
    return vec4<f32>(in.color.rgb * alpha, alpha);
}

// ---------------------------------------------------------------- bands

struct BOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    /// Points from the data origin, so patterns stay fixed to the map.
    @location(1) pat: vec2<f32>,
    @location(2) @interpolate(flat) slot: u32,
};

@vertex
fn vs_band(
    @builtin(vertex_index) vi: u32,
    @location(0) p0: vec2<f32>,
    @location(1) p1: vec2<f32>,
    @location(2) m0: vec2<f32>,
    @location(3) m1: vec2<f32>,
    @location(4) color: u32,
    @location(5) max_w: f32,
    @location(6) pattern: u32,
) -> BOut {
    var out: BOut;
    if (u.zoom < 16.0) {
        out.pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
        return out;
    }
    // The stencil clip keeps the band inside the area, as iD's clip-path does.
    let w = 30.0 + 0.0 * max_w;
    let a = to_points(p0);
    let b = to_points(p1);
    // Mitre vectors are in map space (y up); flip y for screen.
    let ia = a + vec2<f32>(m0.x, -m0.y) * w;
    let ib = b + vec2<f32>(m1.x, -m1.y) * w;
    var corners = array<vec2<f32>, 6>(a, b, ib, a, ib, ia);
    out.pos = to_ndc(corners[vi]);
    out.color = unpack4x8unorm(color);
    out.pat = corners[vi] - to_points(vec2<f32>(0.0, 0.0));
    out.slot = pattern;
    return out;
}

@fragment
fn fs_band(in: BOut) -> @location(0) vec4<f32> {
    var c = vec4<f32>(in.color.rgb * in.color.a, in.color.a);
    if (in.slot > 0u) {
        // The pattern image over its colour, like iD's <pattern> (rect + image).
        let i = in.slot - 1u;
        let cell = vec2<f32>(f32(i % 8u), f32(i / 8u)) * 32.0;
        let local = in.pat - floor(in.pat / 32.0) * 32.0;
        let dims = vec2<f32>(textureDimensions(pat_tex));
        let img = textureSampleLevel(pat_tex, pat_smp, (cell + local) / dims, 0.0);
        c = vec4<f32>(img.rgb * img.a, img.a) + c * (1.0 - img.a);
    }
    return c;
}

// ---------------------------------------------------------------- stencil fans

@vertex
fn vs_fan(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> {
    return to_ndc(to_points(p));
}

@fragment
fn fs_fan() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}
"#;

/// Copies the off-screen map texture into egui's pass.
const BLIT: &str = r#"
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;

struct O {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> O {
    var xy = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    var o: O;
    o.pos = vec4<f32>(xy[vi], 0.0, 1.0);
    o.uv = vec2<f32>((xy[vi].x + 1.0) * 0.5, (1.0 - xy[vi].y) * 0.5);
    return o;
}

@fragment
fn fs(o: O) -> @location(0) vec4<f32> {
    return textureSample(tex, smp, o.uv);
}
"#;

/// Set when a map had more in it than one GPU buffer can hold.
static CUT_SHORT: AtomicBool = AtomicBool::new(false);

/// Whether some of the map was left undrawn since this was last asked.
pub fn take_cut_short() -> bool {
    CUT_SHORT.swap(false, Ordering::Relaxed)
}

/// How many items a buffer for `items` of `item_size` bytes is made to
/// hold, and how many of them go in it, given the device's largest buffer.
/// Rounded up to a power of two (so it grows rarely) as far as that allows.
fn buffer_capacity(items: usize, item_size: usize, max_bytes: u64) -> (usize, usize) {
    let max = (max_bytes / item_size as u64) as usize;
    (items.next_power_of_two().min(max), items.min(max))
}

struct InstanceBuf {
    buf: Option<wgpu::Buffer>,
    capacity: usize,
    count: u32,
}

impl InstanceBuf {
    fn new() -> Self {
        Self { buf: None, capacity: 0, count: 0 }
    }

    fn upload<T: bytemuck::Pod>(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, data: &[T], label: &str) {
        let (cap, fits) = buffer_capacity(data.len(), std::mem::size_of::<T>(), device.limits().max_buffer_size);
        if fits < data.len() {
            CUT_SHORT.store(true, Ordering::Relaxed);
        }
        let data = &data[..fits];
        self.count = data.len() as u32;
        if data.is_empty() {
            return;
        }
        if data.len() > self.capacity {
            self.buf = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: (cap * std::mem::size_of::<T>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            self.capacity = cap;
        }
        if let Some(buf) = &self.buf {
            queue.write_buffer(buf, 0, bytemuck::cast_slice(data));
        }
    }
}

struct GeoBufs {
    segs: InstanceBuf,
    covered: u32,
    bands: InstanceBuf,
    fan: InstanceBuf,
    areas: Vec<AreaDraw>,
}

impl GeoBufs {
    fn new() -> Self {
        Self { segs: InstanceBuf::new(), covered: 0, bands: InstanceBuf::new(), fan: InstanceBuf::new(), areas: Vec::new() }
    }

    fn upload(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, g: &Geometry) {
        self.segs.upload(device, queue, &g.segs, "brisk segments");
        self.covered = g.covered.min(g.segs.len() as u32);
        self.bands.upload(device, queue, &g.bands, "brisk bands");
        self.fan.upload(device, queue, &g.fan, "brisk fans");
        // An area whose outline or band didn't all fit is left out: drawing
        // past the end of a buffer is an error too.
        self.areas = g.areas.iter().filter(|a| a.fan.1 <= self.fan.count && a.band.1 <= self.bands.count).cloned().collect();
    }
}

const STENCIL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Stencil8;

/// The off-screen target the map is drawn into (colour + stencil).
struct Target {
    size: [u32; 2],
    color: wgpu::TextureView,
    stencil: wgpu::TextureView,
    blit_bg: wgpu::BindGroup,
}

/// GPU resources, kept in egui-wgpu's callback resources.
pub struct LineRenderer {
    format: wgpu::TextureFormat,
    lines: wgpu::RenderPipeline,
    bands_pipe: wgpu::RenderPipeline,
    fan_invert: wgpu::RenderPipeline,
    fan_clear: wgpu::RenderPipeline,
    blit: wgpu::RenderPipeline,
    blit_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    bind_group: wgpu::BindGroup,
    uniforms: wgpu::Buffer,
    /// The map, uploaded when the data changes.
    main: GeoBufs,
    /// Data added on its own, drawn over the map and under `live`.
    added: GeoBufs,
    added_rev: u64,
    /// What a drag is moving, uploaded every drag frame and drawn on top.
    live: GeoBufs,
    target: Option<Target>,
    pub uploaded_rev: u64,
}

fn stencil_state(compare: wgpu::CompareFunction, pass_op: wgpu::StencilOperation) -> wgpu::DepthStencilState {
    let face = wgpu::StencilFaceState { compare, fail_op: wgpu::StencilOperation::Keep, depth_fail_op: wgpu::StencilOperation::Keep, pass_op };
    wgpu::DepthStencilState {
        format: STENCIL_FORMAT,
        depth_write_enabled: false,
        depth_compare: wgpu::CompareFunction::Always,
        stencil: wgpu::StencilState { front: face, back: face, read_mask: 0xff, write_mask: 0xff },
        bias: wgpu::DepthBiasState::default(),
    }
}

impl LineRenderer {
    pub fn install(rs: &egui_wgpu::RenderState) {
        let device = &rs.device;
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("brisk map"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let blit_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("brisk blit"),
            source: wgpu::ShaderSource::Wgsl(BLIT.into()),
        });
        let uniforms = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("brisk uniforms"),
            contents: bytemuck::bytes_of(&Uniforms::zeroed_default()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("brisk bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let (pw, ph, pdata) = pattern_atlas();
        let pat_tex = device.create_texture_with_data(
            &rs.queue,
            &wgpu::TextureDescriptor {
                label: Some("brisk patterns"),
                size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &pdata,
        );
        let pat_view = pat_tex.create_view(&Default::default());
        let pat_smp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("brisk pattern sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("brisk bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&pat_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&pat_smp) },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("brisk layout"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let format = rs.target_format;
        let make = |vs: &str,
                    fs: &str,
                    stride: usize,
                    step: wgpu::VertexStepMode,
                    attrs: &[wgpu::VertexAttribute],
                    writes: wgpu::ColorWrites,
                    ds: wgpu::DepthStencilState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vs),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vs),
                    buffers: &[wgpu::VertexBufferLayout { array_stride: stride as u64, step_mode: step, attributes: attrs }],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: writes,
                    })],
                    compilation_options: Default::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(ds),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            })
        };
        use wgpu::{CompareFunction as C, StencilOperation as S};
        let seg_attrs = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32x2, 2 => Uint32, 3 => Float32, 4 => Float32, 5 => Uint32, 6 => Uint32
        ];
        let band_attrs = wgpu::vertex_attr_array![
            0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x2, 4 => Uint32, 5 => Float32, 6 => Uint32
        ];
        let fan_attrs = wgpu::vertex_attr_array![0 => Float32x2];
        let inst = wgpu::VertexStepMode::Instance;
        let vert = wgpu::VertexStepMode::Vertex;
        let all = wgpu::ColorWrites::ALL;
        let none = wgpu::ColorWrites::empty();
        let lines = make("vs_main", "fs_main", std::mem::size_of::<Seg>(), inst, &seg_attrs, all, stencil_state(C::Always, S::Keep));
        // Band pixels draw only inside the area (stencil set) and then clear
        // it, so overlapping trapezoids never darken a pixel twice.
        let bands_pipe = make("vs_band", "fs_band", std::mem::size_of::<Band>(), inst, &band_attrs, all, stencil_state(C::NotEqual, S::Zero));
        // Even-odd fill of the area polygon into the stencil.
        let fan_invert = make("vs_fan", "fs_fan", 8, vert, &fan_attrs, none, stencil_state(C::Always, S::Invert));
        let fan_clear = make("vs_fan", "fs_fan", 8, vert, &fan_attrs, none, stencil_state(C::Always, S::Zero));

        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("brisk blit bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("brisk blit layout"),
            bind_group_layouts: &[&blit_bgl],
            push_constant_ranges: &[],
        });
        let blit = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("brisk blit"),
            layout: Some(&blit_layout),
            vertex: wgpu::VertexState { module: &blit_module, entry_point: Some("vs"), buffers: &[], compilation_options: Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &blit_module,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: all,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("brisk blit sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        rs.renderer.write().callback_resources.insert(LineRenderer {
            format,
            lines,
            bands_pipe,
            fan_invert,
            fan_clear,
            blit,
            blit_bgl,
            sampler,
            bind_group,
            uniforms,
            main: GeoBufs::new(),
            added: GeoBufs::new(),
            added_rev: u64::MAX,
            live: GeoBufs::new(),
            target: None,
            uploaded_rev: u64::MAX,
        });
    }

    fn ensure_target(&mut self, device: &wgpu::Device, size: [u32; 2]) {
        if self.target.as_ref().is_some_and(|t| t.size == size) {
            return;
        }
        let tex = |format: wgpu::TextureFormat, usage: wgpu::TextureUsages, label: &str| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&wgpu::TextureViewDescriptor::default())
        };
        let color = tex(
            self.format,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            "brisk map colour",
        );
        let stencil = tex(STENCIL_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT, "brisk map stencil");
        let blit_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("brisk blit bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&color) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
            ],
        });
        self.target = Some(Target { size, color, stencil, blit_bg });
    }
}

impl Uniforms {
    fn zeroed_default() -> Self {
        Uniforms { center: [0.0; 2], viewport: [1.0; 2], scale: 1.0, ppp: 1.0, zoom: 18.0, low_zoom: 0.0 }
    }
}

/// One frame's draw call.
pub struct MapCallback {
    pub uniforms: Uniforms,
    pub geometry: Option<(u64, Arc<Geometry>)>,
    /// Geometry of data added on its own (numbered, uploaded when the number
    /// changes), drawn over `geometry`.
    pub added: Option<(u64, Arc<Geometry>)>,
    /// Drag-time geometry drawn over `geometry`, rebuilt every frame.
    pub live: Option<Arc<Geometry>>,
}

impl egui_wgpu::CallbackTrait for MapCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen: &egui_wgpu::ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        res: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let Some(r) = res.get_mut::<LineRenderer>() else { return Vec::new() };
        let u = &self.uniforms;
        queue.write_buffer(&r.uniforms, 0, bytemuck::bytes_of(u));
        if let Some((rev, g)) = &self.geometry {
            if *rev != r.uploaded_rev {
                r.uploaded_rev = *rev;
                r.main.upload(device, queue, g);
            }
        }
        match &self.added {
            Some((n, g)) => {
                if *n != r.added_rev {
                    r.added_rev = *n;
                    r.added.upload(device, queue, g);
                }
            }
            None => {
                r.added_rev = u64::MAX;
                r.added.segs.count = 0;
                r.added.covered = 0;
                r.added.areas.clear();
            }
        }
        match &self.live {
            Some(g) => r.live.upload(device, queue, g),
            None => {
                r.live.segs.count = 0;
                r.live.covered = 0;
                r.live.areas.clear();
            }
        }
        let size = [
            ((u.viewport[0] * u.ppp).round() as u32).max(1),
            ((u.viewport[1] * u.ppp).round() as u32).max(1),
        ];
        r.ensure_target(device, size);
        let t = r.target.as_ref().unwrap();

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("brisk map pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &t.color,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.stencil,
                depth_ops: None,
                stencil_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0), store: wgpu::StoreOp::Discard }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_bind_group(0, &r.bind_group, &[]);

        for b in [&r.main, &r.added, &r.live] {
            // Lines under the areas first (tunnels, waterways, ...).
            if let (Some(buf), n) = (&b.segs.buf, b.covered.min(b.segs.count)) {
                if n > 0 {
                    pass.set_pipeline(&r.lines);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..6, 0..n);
                }
            }
            // Areas: stencil the polygon, draw its band inside it, clear.
            if u.zoom >= 16.0 {
                if let (Some(fan), Some(bands)) = (&b.fan.buf, &b.bands.buf) {
                    let half = [u.viewport[0] * 0.5 / u.scale, u.viewport[1] * 0.5 / u.scale];
                    let view = [u.center[0] - half[0], u.center[1] - half[1], u.center[0] + half[0], u.center[1] + half[1]];
                    pass.set_stencil_reference(0);
                    for a in &b.areas {
                        if a.bbox[0] > view[2] || a.bbox[2] < view[0] || a.bbox[1] > view[3] || a.bbox[3] < view[1] {
                            continue;
                        }
                        pass.set_pipeline(&r.fan_invert);
                        pass.set_vertex_buffer(0, fan.slice(..));
                        pass.draw(a.fan.0..a.fan.1, 0..1);
                        pass.set_pipeline(&r.bands_pipe);
                        pass.set_vertex_buffer(0, bands.slice(..));
                        pass.draw(0..6, a.band.0..a.band.1);
                        pass.set_pipeline(&r.fan_clear);
                        pass.set_vertex_buffer(0, fan.slice(..));
                        pass.draw(a.fan.0..a.fan.1, 0..1);
                    }
                }
            }
            if let (Some(buf), n) = (&b.segs.buf, b.segs.count) {
                let first = b.covered.min(n);
                if n > first {
                    pass.set_pipeline(&r.lines);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..6, first..n);
                }
            }
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        res: &egui_wgpu::CallbackResources,
    ) {
        let Some(r) = res.get::<LineRenderer>() else { return };
        let Some(t) = &r.target else { return };
        pass.set_pipeline(&r.blit);
        pass.set_bind_group(0, &t.blit_bg, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// iD switches to thinner styles at or below this zoom (z17 near the poles
/// and equator-ish 18.5, by latitude).
pub fn low_zoom_threshold(lat: f64) -> f64 {
    let a = lat.abs().min(60.0);
    18.5 - (a / 60.0) * 1.5
}

#[cfg(test)]
mod buffer_size_tests {
    use super::*;

    #[test]
    fn a_buffer_is_never_bigger_than_the_device_allows() {
        let limit = 256 << 20;
        // 4,194,305 segments round up to 8,388,608, which is over.
        let (cap, fits) = buffer_capacity(4_194_305, 36, limit);
        assert_eq!(fits, 4_194_305);
        assert!(cap >= fits && cap as u64 * 36 <= limit);
        let (cap, fits) = buffer_capacity(10_000_000, 36, limit);
        assert!(fits == cap && cap as u64 * 36 <= limit);
        assert_eq!(buffer_capacity(1000, 36, limit), (1024, 1000));
    }
}
