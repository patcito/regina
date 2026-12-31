struct B { rect: vec4<f32>, uv: vec4<f32>, a: vec4<f32> }
@group(0) @binding(0) var<uniform> b: B;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct O { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }

@vertex fn vs(@builtin(vertex_index) i: u32) -> O {
  let c = vec2<f32>(f32(i & 1u), f32((i >> 1u) & 1u));
  var o: O;
  o.pos = vec4<f32>(mix(b.rect.x, b.rect.z, c.x), mix(b.rect.y, b.rect.w, c.y), 0.0, 1.0);
  o.uv = vec2<f32>(mix(b.uv.x, b.uv.z, c.x), mix(b.uv.y, b.uv.w, c.y));
  return o;
}

@fragment fn fs(i: O) -> @location(0) vec4<f32> {
  let t = textureSample(tex, samp, i.uv);
  let a = t.a * b.a.x;
  return vec4<f32>(t.rgb * a, a);
}
