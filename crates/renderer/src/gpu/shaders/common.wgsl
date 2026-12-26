// Shared by every fragment pass. Surfaces hold premultiplied scene-linear
// light in half floats, pixel centers sit on `.5`.

struct Params {
	v: array<vec4<f32>, 24>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var second: texture_2d<f32>;
@group(0) @binding(3) var smooth_sampler: sampler;
@group(0) @binding(4) var<storage, read> tables: array<vec4<f32>>;

const PI: f32 = 3.14159265358979;
const TAU: f32 = 6.28318530717959;
/// Largest half float: light beyond it would turn infinite.
const BRIGHTEST: f32 = 65504.0;

@vertex
fn vs_main(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
	// One triangle over the whole target; passes are cut out by the scissor.
	let corner = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
	return vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
}

/// Parameter `index`, counted in single floats.
fn p(index: u32) -> f32 {
	return params.v[index / 4u][index % 4u];
}

fn keep(pixel: vec4<f32>) -> vec4<f32> {
	return clamp(pixel, vec4<f32>(-BRIGHTEST), vec4<f32>(BRIGHTEST));
}

fn source_size() -> vec2<i32> {
	return vec2<i32>(textureDimensions(source));
}

fn pixel_at(position: vec4<f32>) -> vec4<f32> {
	return textureLoad(source, vec2<i32>(position.xy), 0);
}

/// Transparent outside the surface.
fn at(xy: vec2<i32>) -> vec4<f32> {
	let size = source_size();
	if (any(xy < vec2<i32>(0)) || any(xy >= size)) {
		return vec4<f32>(0.0);
	}
	return textureLoad(source, xy, 0);
}

/// Edges repeated.
fn clamped(xy: vec2<i32>) -> vec4<f32> {
	return textureLoad(source, clamp(xy, vec2<i32>(0), source_size() - 1), 0);
}

/// Bilinear sample, transparent outside.
fn sample_at(position: vec2<f32>) -> vec4<f32> {
	let uv = position - 0.5;
	let size = vec2<f32>(source_size());
	if (!(uv.x > -1.0 && uv.y > -1.0 && uv.x < size.x && uv.y < size.y)) {
		return vec4<f32>(0.0);
	}
	let base = floor(uv);
	let f = uv - base;
	let xy = vec2<i32>(base);
	let top = mix(at(xy), at(xy + vec2<i32>(1, 0)), f.x);
	let bottom = mix(at(xy + vec2<i32>(0, 1)), at(xy + vec2<i32>(1, 1)), f.x);
	return mix(top, bottom, f.y);
}

/// `sample_at` through the texture unit, for passes that average many
/// samples (its weights have 8 bits). The clamped sample fades out over the
/// pixel past the edge like one next to transparent pixels.
fn sample_fast(position: vec2<f32>) -> vec4<f32> {
	let size = vec2<f32>(source_size());
	let inside = clamp(position + 0.5, vec2<f32>(0.0), vec2<f32>(1.0))
		* clamp(size - position + 0.5, vec2<f32>(0.0), vec2<f32>(1.0));
	return textureSampleLevel(source, smooth_sampler, position / size, 0.0) * inside.x * inside.y;
}

/// Straight color and alpha; negative light is dropped.
fn unpremultiply(pixel: vec4<f32>) -> vec4<f32> {
	if (pixel.a <= 1e-6) {
		return vec4<f32>(0.0);
	}
	return vec4<f32>(max(pixel.rgb / pixel.a, vec3<f32>(0.0)), pixel.a);
}

fn premultiply(color: vec3<f32>, alpha: f32) -> vec4<f32> {
	return keep(vec4<f32>(max(color, vec3<f32>(0.0)) * alpha, alpha));
}

fn luma(color: vec3<f32>) -> f32 {
	return dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
}

/// Power of a value that is never negative.
fn power(value: vec3<f32>, exponent: f32) -> vec3<f32> {
	return select(vec3<f32>(0.0), pow(max(value, vec3<f32>(1e-30)), vec3<f32>(exponent)), value > vec3<f32>(0.0));
}

/// Remainder that is never negative.
fn modulo(value: f32, by: f32) -> f32 {
	return value - by * floor(value / by);
}

fn srgb_to_linear(encoded: vec3<f32>) -> vec3<f32> {
	let curve = pow(max((encoded + 0.055) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4));
	return select(curve, encoded / 12.92, encoded <= vec3<f32>(0.04045));
}

fn linear_to_srgb(linear: vec3<f32>) -> vec3<f32> {
	let curve = 1.055 * pow(max(linear, vec3<f32>(1e-30)), vec3<f32>(1.0 / 2.4)) - 0.055;
	return select(curve, linear * 12.92, linear <= vec3<f32>(0.0031308));
}
