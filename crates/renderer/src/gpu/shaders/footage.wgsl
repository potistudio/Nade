// A video frame's YUV planes as premultiplied scene-linear light (see
// `YuvPicture` in `nade_media`, which reads them the same way).
//
// `source` holds the samples of the Y, U and V planes one after another (or Y,
// then U and V in turn), in rows as wide as the picture. Samples deeper than 8
// bits have their high byte in green.
//
// Parameters: [0..17] the input view, as in `display.wgsl`; [18..20] color
// space → Rec.709, by rows; [21..23] codes → encoded RGB; [24] size of the
// picture and of the U and V planes; [25] pixels per color sample, whether
// the sRGB curve is taken off, whether there is an input view; [26] whether U
// and V come in turn.

fn code(index: u32) -> f32 {
	let width = textureDimensions(source).x;
	let bytes = round(textureLoad(source, vec2<u32>(index % width, index / width), 0).rg * 255.0);
	return bytes.r + bytes.g * 256.0;
}

/// Sample of U (0) or V (1), the edges repeated.
fn color_code(plane: u32, xy: vec2<i32>) -> f32 {
	let sizes = vec4<u32>(params.v[24]);
	let at = vec2<u32>(clamp(xy, vec2<i32>(0), vec2<i32>(sizes.zw) - 1));
	let luma_samples = sizes.x * sizes.y;
	if (params.v[26].x > 0.0) {
		return code(luma_samples + (at.y * sizes.z + at.x) * 2u + plane);
	}
	return code(luma_samples + (plane * sizes.w + at.y) * sizes.z + at.x);
}

fn color_at(plane: u32, position: vec2<f32>) -> f32 {
	let base = floor(position);
	let f = position - base;
	let xy = vec2<i32>(base);
	let top = mix(color_code(plane, xy), color_code(plane, xy + vec2<i32>(1, 0)), f.x);
	let bottom = mix(color_code(plane, xy + vec2<i32>(0, 1)), color_code(plane, xy + vec2<i32>(1, 1)), f.x);
	return mix(top, bottom, f.y);
}

@fragment
fn fs_footage(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let xy = vec2<u32>(position.xy);
	let step = params.v[25].xy;
	var codes = vec4<f32>(code(xy.y * u32(params.v[24].x) + xy.x), 0.0, 0.0, 1.0);
	if (step.x == 1.0) {
		codes.y = color_code(0u, vec2<i32>(xy));
		codes.z = color_code(1u, vec2<i32>(xy));
	} else {
		// Color samples sit on every other column, between two rows.
		let at = vec2<f32>(f32(xy.x) / step.x, (f32(xy.y) + 0.5) / step.y - 0.5);
		codes.y = color_at(0u, at);
		codes.z = color_at(1u, at);
	}
	let encoded = vec3<f32>(dot(params.v[21], codes), dot(params.v[22], codes), dot(params.v[23], codes));
	var light = clamp(encoded, vec3<f32>(0.0), vec3<f32>(1.0));
	if (params.v[25].z > 0.0) {
		light = srgb_to_linear(light);
	}
	light = matrix(5u, light);
	if (params.v[25].w > 0.0) {
		light = srgb_to_linear(display_code(light));
	}
	return keep(vec4<f32>(light, 1.0));
}
