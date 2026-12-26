// Draws one source onto the canvas.
//
// Normal blending is left to the blend unit (source over). Other modes read
// a copy of the canvas from `second` and write the mixed pixel.
//
// Parameters: [0] opacity, blend mode, source encoding; [1] canvas → layer
// matrix; [2] its translation, half the layer size; [3] layer size, canvas
// pixels per layer pixel; [4] color, or the source's place on the canvas.

override MIX: bool = false;

/// How `source` stores its pixels.
const LINEAR: f32 = 0.0;
/// Premultiplied 8-bit sRGB codes.
const SRGB8: f32 = 1.0;
/// Premultiplied sRGB floats (text).
const SRGB_FLOAT: f32 = 2.0;

fn screen_channel(b: f32, s: f32) -> f32 {
	if (b > 1.0 || s > 1.0) {
		return max(b, s);
	}
	return b + s - b * s;
}

/// `BlendMode::channel` (straight light, backdrop below, source above).
fn blend_channel(mode: i32, b: f32, s: f32) -> f32 {
	switch mode {
		case 1: { return b + s; }
		case 2: { return screen_channel(b, s); }
		case 3: { return b * s; }
		case 4: {
			if (b <= 0.5) {
				return 2.0 * b * s;
			}
			return screen_channel(2.0 * b - 1.0, s);
		}
		case 5: { return max(b, s); }
		case 6: { return min(b, s); }
		case 7: { return abs(b - s); }
		default: { return s; }
	}
}

fn finish(position: vec4<f32>, shaded: vec4<f32>) -> vec4<f32> {
	let drawn = shaded * params.v[0].x;
	let empty = !any(drawn > vec4<f32>(0.0));
	let sa = clamp(drawn.a, 0.0, 1.0);
	let cs = min(max(drawn.rgb, vec3<f32>(0.0)), vec3<f32>(BRIGHTEST));
	if (!MIX) {
		if (empty) {
			return vec4<f32>(0.0);
		}
		return vec4<f32>(cs, sa);
	}
	let backdrop = textureLoad(second, vec2<i32>(position.xy), 0);
	if (empty) {
		return backdrop;
	}
	let ba = backdrop.a;
	let cb = backdrop.rgb;
	var straight_b = vec3<f32>(0.0);
	if (ba > 0.0) {
		straight_b = cb / ba;
	}
	// Light without alpha blends as the limit of alpha going to zero.
	let sa_mix = max(sa, 1e-12);
	let straight_s = cs / sa_mix;
	let mode = i32(params.v[0].y);
	let mixed = vec3<f32>(
		blend_channel(mode, straight_b.r, straight_s.r),
		blend_channel(mode, straight_b.g, straight_s.g),
		blend_channel(mode, straight_b.b, straight_s.b),
	);
	let color = cs * (1.0 - ba) + cb * (1.0 - sa) + sa_mix * ba * mixed;
	return keep(vec4<f32>(color, sa + ba * (1.0 - sa)));
}

/// Layer point (origin at its top left corner) under a canvas point.
fn to_local(position: vec4<f32>) -> vec2<f32> {
	let m = params.v[1];
	let point = position.xy;
	return vec2<f32>(m.x * point.x + m.z * point.y, m.y * point.x + m.w * point.y)
		+ params.v[2].xy + params.v[2].zw;
}

@fragment
fn fs_solid(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let local = to_local(position);
	let size = params.v[3].xy;
	let edge = clamp(min(local, size - local) * params.v[3].zw + 0.5, vec2<f32>(0.0), vec2<f32>(1.0));
	return finish(position, params.v[4] * edge.x * edge.y);
}

fn decode(pixel: vec4<f32>) -> vec4<f32> {
	let encoding = params.v[0].z;
	if (encoding == LINEAR) {
		return pixel;
	}
	if (pixel.a <= 0.0) {
		return vec4<f32>(0.0);
	}
	if (encoding == SRGB_FLOAT) {
		return vec4<f32>(srgb_to_linear(pixel.rgb / pixel.a) * pixel.a, pixel.a);
	}
	// The straight color, back on its 8-bit code.
	let codes = round(pixel * 255.0);
	let straight = min(floor((codes.rgb * 255.0 + floor(codes.a / 2.0)) / codes.a), vec3<f32>(255.0));
	return vec4<f32>(srgb_to_linear(straight / 255.0) * pixel.a, pixel.a);
}

fn texel(xy: vec2<i32>) -> vec4<f32> {
	return decode(at(xy));
}

/// `source` stretched over the layer, bilinear in linear light.
@fragment
fn fs_picture(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let size = vec2<f32>(source_size());
	let uv = to_local(position) * (size / params.v[3].xy) - 0.5;
	if (uv.x < -1.0 || uv.y < -1.0 || uv.x > size.x || uv.y > size.y) {
		return finish(position, vec4<f32>(0.0));
	}
	let base = floor(uv);
	let f = uv - base;
	let xy = vec2<i32>(base);
	let top = mix(texel(xy), texel(xy + vec2<i32>(1, 0)), f.x);
	let bottom = mix(texel(xy + vec2<i32>(0, 1)), texel(xy + vec2<i32>(1, 1)), f.x);
	return finish(position, mix(top, bottom, f.y));
}

/// `source` pixel for pixel, its corner at `[4].xy`.
@fragment
fn fs_place(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	return finish(position, texel(vec2<i32>(position.xy) - vec2<i32>(params.v[4].xy)));
}
