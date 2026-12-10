//! The quads composed on the CPU, pixel by pixel, with the formulas the GPU
//! module's shader uses (`SHADER`), into an RGBA image: what the golden-image
//! tests compare and what a headless check of the shader is compared with.

use crate::glyphs::Atlas;
use crate::scene::{Kind, Quad};

/// An RGBA8 picture, sRGB-encoded, opaque where the background covered it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
    /// `width * height * 4` bytes.
    pub pixels: Vec<u8>,
}

impl Image {
    /// The pixel at (x, y).
    pub fn at(&self, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * self.width + x) * 4) as usize;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]]
    }

    /// The largest per-channel difference from `other`, and how many pixels
    /// differ by more than `tolerance`. Different sizes differ everywhere.
    pub fn diff(&self, other: &Image, tolerance: u8) -> (u8, usize) {
        if (self.width, self.height) != (other.width, other.height) {
            return (255, (self.width * self.height).max(other.width * other.height) as usize);
        }
        let mut max = 0u8;
        let mut over = 0;
        for (a, b) in self.pixels.chunks(4).zip(other.pixels.chunks(4)) {
            let d = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0);
            max = max.max(d);
            if d > tolerance {
                over += 1;
            }
        }
        (max, over)
    }
}

/// How much of a pixel a pattern quad covers, at the pixel's centre
/// (`lx`, `ly` from the quad's corner). The shader's `coverage`.
pub fn coverage(kind: Kind, lx: f32, ly: f32, w: f32, h: f32, param: f32) -> f32 {
    let t = param.max(1.0);
    match kind {
        Kind::Solid | Kind::Mask | Kind::Image => 1.0,
        Kind::Curly => {
            let amp = ((h - t) / 2.0).max(0.0);
            let period = (t * 6.0).max(4.0);
            let center = h / 2.0 + amp * (std::f32::consts::TAU * lx / period).sin();
            (t / 2.0 + 0.5 - (ly - center).abs()).clamp(0.0, 1.0)
        }
        Kind::Dotted => {
            if (lx / t).floor() as i64 % 2 == 0 { 1.0 } else { 0.0 }
        }
        Kind::Dashed => {
            if lx.rem_euclid(t * 5.0) < t * 3.0 { 1.0 } else { 0.0 }
        }
        Kind::Ring => {
            if lx < t || ly < t || lx > w - t || ly > h - t { 1.0 } else { 0.0 }
        }
        Kind::Disc => {
            let r = w.min(h) / 2.0;
            let d = ((lx - w / 2.0).powi(2) + (ly - h / 2.0).powi(2)).sqrt();
            (r - d + 0.5).clamp(0.0, 1.0)
        }
    }
}

/// Composes `quads` over transparent black, premultiplied, source over.
pub fn compose(quads: &[Quad], atlas: &Atlas, width: u32, height: u32) -> Image {
    let mut acc = vec![[0f32; 4]; (width * height) as usize];
    for q in quads {
        let [qx, qy, qw, qh] = q.rect;
        let x0 = qx.max(0.0) as u32;
        let y0 = qy.max(0.0) as u32;
        let x1 = ((qx + qw).min(width as f32)).max(0.0) as u32;
        let y1 = ((qy + qh).min(height as f32)).max(0.0) as u32;
        for y in y0..y1 {
            for x in x0..x1 {
                let lx = x as f32 + 0.5 - qx;
                let ly = y as f32 + 0.5 - qy;
                let src: [f32; 4] = match q.kind {
                    Kind::Mask | Kind::Image => {
                        let ax = (q.uv[0] + lx.floor()) as u32;
                        let ay = (q.uv[1] + ly.floor()) as u32;
                        if ax >= atlas.width || ay >= atlas.height {
                            continue;
                        }
                        let i = ((ay * atlas.width + ax) * 4) as usize;
                        let t = [atlas.pixels[i], atlas.pixels[i + 1], atlas.pixels[i + 2], atlas.pixels[i + 3]];
                        let t = t.map(|v| v as f32 / 255.0);
                        if q.kind == Kind::Mask {
                            let a = q.color[3] * t[3];
                            [q.color[0] * a, q.color[1] * a, q.color[2] * a, a]
                        } else {
                            t.map(|v| v * q.color[3])
                        }
                    }
                    k => {
                        let a = q.color[3] * coverage(k, lx, ly, qw, qh, q.param);
                        [q.color[0] * a, q.color[1] * a, q.color[2] * a, a]
                    }
                };
                if src[3] <= 0.0 {
                    continue;
                }
                let d = &mut acc[(y * width + x) as usize];
                for c in 0..4 {
                    d[c] = src[c] + d[c] * (1.0 - src[3]);
                }
            }
        }
    }
    let pixels = acc.iter().flat_map(|p| p.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
    Image { width, height, pixels }
}

/// The GPU module's shader (WGSL): the same quads, the same coverage, the
/// same blending (premultiplied source over), writing sRGB-encoded colour
/// to a Unorm target (or decoding it for an sRGB one, `u.srgb`).
pub const SHADER: &str = r#"
struct U { size: vec2<f32>, atlas: vec2<f32>, srgb: f32, pad: f32, pad2: vec2<f32> }
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var atlas: texture_2d<f32>;

struct In {
  @location(0) rect: vec4<f32>,
  @location(1) uv: vec4<f32>,
  @location(2) color: vec4<f32>,
  @location(3) kind: u32,
  @location(4) param: f32,
}

struct Out {
  @builtin(position) pos: vec4<f32>,
  @location(0) local: vec2<f32>,
  @location(1) @interpolate(flat) rect: vec4<f32>,
  @location(2) @interpolate(flat) uv: vec4<f32>,
  @location(3) @interpolate(flat) color: vec4<f32>,
  @location(4) @interpolate(flat) kind: u32,
  @location(5) @interpolate(flat) param: f32,
}

@vertex fn vs(@builtin(vertex_index) i: u32, q: In) -> Out {
  let corner = vec2<f32>(f32(i & 1u), f32((i >> 1u) & 1u));
  let p = q.rect.xy + corner * q.rect.zw;
  var o: Out;
  o.pos = vec4<f32>(p.x / u.size.x * 2.0 - 1.0, 1.0 - p.y / u.size.y * 2.0, 0.0, 1.0);
  o.local = corner * q.rect.zw;
  o.rect = q.rect;
  o.uv = q.uv;
  o.color = q.color;
  o.kind = q.kind;
  o.param = q.param;
  return o;
}

fn coverage(kind: u32, l: vec2<f32>, w: f32, h: f32, param: f32) -> f32 {
  let t = max(param, 1.0);
  if (kind == 3u) {
    let amp = max((h - t) / 2.0, 0.0);
    let period = max(t * 6.0, 4.0);
    let center = h / 2.0 + amp * sin(6.2831855 * l.x / period);
    return clamp(t / 2.0 + 0.5 - abs(l.y - center), 0.0, 1.0);
  }
  if (kind == 4u) {
    return select(0.0, 1.0, (i32(floor(l.x / t)) % 2) == 0);
  }
  if (kind == 5u) {
    let m = l.x - floor(l.x / (t * 5.0)) * (t * 5.0);
    return select(0.0, 1.0, m < t * 3.0);
  }
  if (kind == 6u) {
    return select(0.0, 1.0, l.x < t || l.y < t || l.x > w - t || l.y > h - t);
  }
  if (kind == 7u) {
    let r = min(w, h) / 2.0;
    let d = length(l - vec2<f32>(w / 2.0, h / 2.0));
    return clamp(r - d + 0.5, 0.0, 1.0);
  }
  return 1.0;
}

fn decode(c: f32) -> f32 {
  return select(pow((c + 0.055) / 1.055, 2.4), c / 12.92, c <= 0.04045);
}

@fragment fn fs(o: Out) -> @location(0) vec4<f32> {
  // The pixel's centre, from the quad's corner (the CPU rasterizer's lx, ly).
  let l = o.pos.xy - o.rect.xy;
  var src: vec4<f32>;
  if (o.kind == 1u || o.kind == 2u) {
    let texel = vec2<i32>(floor(o.uv.xy + floor(l)));
    let t = textureLoad(atlas, texel, 0);
    if (o.kind == 1u) {
      let a = o.color.a * t.a;
      src = vec4<f32>(o.color.rgb * a, a);
    } else {
      src = t * o.color.a;
    }
  } else {
    let a = o.color.a * coverage(o.kind, l, o.rect.z, o.rect.w, o.param);
    src = vec4<f32>(o.color.rgb * a, a);
  }
  if (u.srgb > 0.5 && src.a > 0.0) {
    // An sRGB target encodes what it is given: hand it linear values.
    let straight = src.rgb / src.a;
    src = vec4<f32>(vec3<f32>(decode(straight.r), decode(straight.g), decode(straight.b)) * src.a, src.a);
  }
  return src;
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_cover_what_they_should() {
        assert_eq!(coverage(Kind::Solid, 0.5, 0.5, 1.0, 1.0, 0.0), 1.0);
        // Dotted: on, off, on.
        assert_eq!(coverage(Kind::Dotted, 0.5, 0.5, 10.0, 1.0, 1.0), 1.0);
        assert_eq!(coverage(Kind::Dotted, 1.5, 0.5, 10.0, 1.0, 1.0), 0.0);
        assert_eq!(coverage(Kind::Dotted, 2.5, 0.5, 10.0, 1.0, 1.0), 1.0);
        // Dashed: three on, two off.
        let on: Vec<bool> = (0..10).map(|x| coverage(Kind::Dashed, x as f32 + 0.5, 0.5, 10.0, 1.0, 1.0) > 0.0).collect();
        assert_eq!(on, [true, true, true, false, false, true, true, true, false, false]);
        // A ring is hollow.
        assert_eq!(coverage(Kind::Ring, 0.5, 5.0, 10.0, 10.0, 1.0), 1.0);
        assert_eq!(coverage(Kind::Ring, 5.0, 5.0, 10.0, 10.0, 1.0), 0.0);
        // A disc is round.
        assert_eq!(coverage(Kind::Disc, 5.0, 5.0, 10.0, 10.0, 0.0), 1.0);
        assert_eq!(coverage(Kind::Disc, 0.5, 0.5, 10.0, 10.0, 0.0), 0.0);
        // A curly line crosses its middle and stays inside.
        let rows: Vec<f32> = (0..9).map(|y| coverage(Kind::Curly, 0.5, y as f32 + 0.5, 20.0, 9.0, 3.0)).collect();
        assert!(rows.iter().any(|c| *c > 0.9) && rows[0] < 0.5 && rows[8] < 0.5, "{rows:?}");
    }

    #[test]
    fn source_over_is_premultiplied() {
        let atlas = Atlas::new(1, 1);
        let q = |c: [f32; 4], x: f32| Quad { rect: [x, 0.0, 1.0, 1.0], uv: [0.0; 4], color: c, kind: Kind::Solid, param: 0.0 };
        let img = compose(&[q([1.0, 0.0, 0.0, 1.0], 0.0), q([0.0, 0.0, 1.0, 0.5], 0.0), q([0.0, 1.0, 0.0, 1.0], 1.0)], &atlas, 2, 1);
        assert_eq!(img.at(0, 0), [128, 0, 128, 255]);
        assert_eq!(img.at(1, 0), [0, 255, 0, 255]);
        assert_eq!(img.diff(&img, 0), (0, 0));
    }
}
