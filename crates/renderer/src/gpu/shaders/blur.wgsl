// Box blur along one axis (outside counts as transparent). Every invocation
// slides the box over a run of pixels, so the cost hardly depends on the
// radius.

struct Params {
	/// Axis (0 = rows, 1 = columns), radius.
	v: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var source: texture_2d<f32>;
@group(0) @binding(2) var target_surface: texture_storage_2d<rgba16float, write>;

const RUN: i32 = 64;

@compute @workgroup_size(8, 8)
fn blur(@builtin(global_invocation_id) id: vec3<u32>) {
	let size = vec2<i32>(textureDimensions(source));
	let vertical = params.v.x > 0.5;
	let radius = i32(params.v.y);
	let length = select(size.x, size.y, vertical);
	let lines = select(size.y, size.x, vertical);
	let line = i32(id.y);
	let start = i32(id.x) * RUN;
	if (line >= lines || start >= length) {
		return;
	}
	let norm = 1.0 / f32(2 * radius + 1);
	var sum = vec4<f32>(0.0);
	for (var i = max(start - radius, 0); i <= min(start + radius, length - 1); i++) {
		sum += textureLoad(source, select(vec2<i32>(i, line), vec2<i32>(line, i), vertical), 0);
	}
	for (var i = start; i < min(start + RUN, length); i++) {
		let mean = sum * norm;
		// Adding and taking off leaves tiny negative rests.
		let clean = select(mean, vec4<f32>(0.0), mean < vec4<f32>(1e-6));
		textureStore(target_surface, select(vec2<i32>(i, line), vec2<i32>(line, i), vertical), clean);
		let entering = i + radius + 1;
		if (entering < length) {
			sum += textureLoad(source, select(vec2<i32>(entering, line), vec2<i32>(line, entering), vertical), 0);
		}
		let leaving = i - radius;
		if (leaving >= 0) {
			sum -= textureLoad(source, select(vec2<i32>(leaving, line), vec2<i32>(line, leaving), vertical), 0);
		}
	}
}
