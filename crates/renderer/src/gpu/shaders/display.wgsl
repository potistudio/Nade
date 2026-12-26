// View transforms (see `nade_color`), and the finished frame through one,
// flattened over black, as 8-bit sRGB.
//
// Parameters: [0] program, gain, log range; [1] table sizes and look;
// [2] look numbers; [3..18] the five AgX matrices, by rows.
// `tables` holds the first table, the second one, then the look's curve.

const STANDARD: f32 = 0.0;
const BAKED: f32 = 1.0;

fn encode(linear: vec3<f32>) -> vec3<f32> {
	return clamp(linear_to_srgb(linear), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn log_encode(light: vec3<f32>) -> vec3<f32> {
	let range = params.v[0].zw;
	return (log2(max(light, vec3<f32>(1.17549435e-38))) - range.x) / (range.y - range.x);
}

fn log_decode(code: vec3<f32>) -> vec3<f32> {
	let range = params.v[0].zw;
	return exp2(code * (range.y - range.x) + range.x);
}

fn matrix(index: u32, color: vec3<f32>) -> vec3<f32> {
	let row = 3u + index * 3u;
	return vec3<f32>(
		dot(params.v[row].xyz, color),
		dot(params.v[row + 1u].xyz, color),
		dot(params.v[row + 2u].xyz, color),
	);
}

fn entry(offset: u32, size: u32, at: vec3<u32>) -> vec3<f32> {
	return tables[offset + at.x + size * (at.y + size * at.z)].rgb;
}

/// Tetrahedral interpolation, held at the edges.
fn table(offset: u32, size: u32, color: vec3<f32>) -> vec3<f32> {
	let scaled = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(size - 1u);
	let base = min(vec3<u32>(scaled), vec3<u32>(size - 2u));
	let f = scaled - vec3<f32>(base);
	// From one corner of the cell to the opposite one, along the axes in the
	// order of their fractions.
	var first = vec3<u32>(0u, 0u, 1u);
	var then = vec3<u32>(1u, 1u, 0u);
	var sorted = vec3<f32>(0.0);
	if (f.r > f.g) {
		if (f.g > f.b) {
			first = vec3<u32>(1u, 0u, 0u); then = vec3<u32>(1u, 1u, 0u); sorted = f.rgb;
		} else if (f.r > f.b) {
			first = vec3<u32>(1u, 0u, 0u); then = vec3<u32>(1u, 0u, 1u); sorted = f.rbg;
		} else {
			first = vec3<u32>(0u, 0u, 1u); then = vec3<u32>(1u, 0u, 1u); sorted = f.brg;
		}
	} else if (f.b > f.g) {
		first = vec3<u32>(0u, 0u, 1u); then = vec3<u32>(0u, 1u, 1u); sorted = f.bgr;
	} else if (f.b > f.r) {
		first = vec3<u32>(0u, 1u, 0u); then = vec3<u32>(0u, 1u, 1u); sorted = f.gbr;
	} else {
		first = vec3<u32>(0u, 1u, 0u); then = vec3<u32>(1u, 1u, 0u); sorted = f.grb;
	}
	return entry(offset, size, base) * (1.0 - sorted.x)
		+ entry(offset, size, base + first) * (sorted.x - sorted.y)
		+ entry(offset, size, base + then) * (sorted.y - sorted.z)
		+ entry(offset, size, base + vec3<u32>(1u)) * sorted.z;
}

fn curve_channel(offset: u32, value: f32) -> f32 {
	let range = params.v[2].xy;
	let count = u32(params.v[2].z);
	let position = clamp((value - range.x) / (range.y - range.x), 0.0, 1.0) * f32(count - 1u);
	let index = min(u32(position), count - 2u);
	return mix(tables[offset + index].x, tables[offset + index + 1u].x, position - f32(index));
}

fn look(log: vec3<f32>, curve: u32) -> vec3<f32> {
	let numbers = params.v[2];
	switch i32(params.v[1].z) {
		case 1: {
			return vec3<f32>(curve_channel(curve, log.r), curve_channel(curve, log.g), curve_channel(curve, log.b));
		}
		case 2: {
			return log_encode(vec3<f32>(dot(numbers.xyz, log_decode(log))));
		}
		default: {
			let contrasted = (log - numbers.x) * numbers.y + numbers.x;
			let grey = luma(contrasted);
			return grey + (contrasted - grey) * numbers.z;
		}
	}
}

fn agx(light: vec3<f32>) -> vec3<f32> {
	let base_size = u32(params.v[1].x);
	let luminance_size = u32(params.v[1].y);
	let luminance = base_size * base_size * base_size;
	let curve = luminance + luminance_size * luminance_size * luminance_size;
	var coordinates = log_encode(matrix(0u, light));
	if (params.v[1].z > 0.0) {
		let compensated = log_decode(table(luminance, luminance_size, coordinates));
		let log = log_encode(matrix(2u, matrix(1u, compensated)));
		let rec2020 = matrix(3u, log_decode(look(log, curve)));
		coordinates = log_encode(matrix(4u, rec2020));
	}
	// The table's code values are for a Rec.1886 display.
	return linear_to_srgb(power(table(0u, base_size, coordinates), 2.4));
}

/// sRGB code values (`0..=1`) scene-linear light is shown as.
fn display_code(linear: vec3<f32>) -> vec3<f32> {
	let light = linear * params.v[0].y;
	let program = params.v[0].x;
	var code: vec3<f32>;
	if (program == STANDARD) {
		code = encode(light);
	} else if (program == BAKED) {
		code = table(0u, u32(params.v[1].x), log_encode(light));
	} else {
		code = agx(light);
	}
	return clamp(code, vec3<f32>(0.0), vec3<f32>(1.0));
}

@fragment
fn fs_display(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	// Premultiplied, so light over black is the color itself.
	let code = display_code(pixel_at(position).rgb);
	return vec4<f32>(floor(code * 255.0 + 0.5) / 255.0, 1.0);
}
