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
