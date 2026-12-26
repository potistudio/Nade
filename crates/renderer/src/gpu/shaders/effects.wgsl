// The layer effects, one entry point per pass. Their parameters are listed
// in `effects.rs`; the CPU versions in `nade_effects` are the reference.

// --- Blur & Sharpen ---------------------------------------------------------

/// 0, 1: step per sample; 2: samples.
@fragment
fn fs_directional_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let step = vec2<f32>(p(0u), p(1u));
	let count = i32(p(2u));
	let from_here = position.xy - step * f32(count - 1) * 0.5;
	var sum = vec4<f32>(0.0);
	for (var i = 0; i < count; i++) {
		sum += sample_fast(from_here + step * f32(i));
	}
	return keep(sum / f32(count));
}

/// 0, 1: center; 2: shrink (zoom) or angle (spin); 3: zoom; 4: samples.
@fragment
fn fs_radial_blur(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let center = vec2<f32>(p(0u), p(1u));
	let v = position.xy - center;
	let count = i32(p(4u));
	var sum = vec4<f32>(0.0);
	for (var i = 0; i < count; i++) {
		let t = f32(i) / f32(count - 1);
		if (p(3u) > 0.5) {
			sum += sample_fast(center + v * (1.0 - p(2u) * t));
		} else {
			let angle = (t - 0.5) * p(2u);
			let s = sin(angle);
			let c = cos(angle);
			sum += sample_fast(center + vec2<f32>(v.x * c - v.y * s, v.x * s + v.y * c));
		}
	}
	return keep(sum / f32(count));
}

/// 0: strength.
@fragment
fn fs_sharpen(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let xy = vec2<i32>(position.xy);
	let center = pixel_at(position);
	let average = (clamped(xy - vec2<i32>(1, 0)) + clamped(xy + vec2<i32>(1, 0))
		+ clamped(xy - vec2<i32>(0, 1)) + clamped(xy + vec2<i32>(0, 1))).rgb / 4.0;
	// See-through pixels gain no light past their alpha.
	let ceiling = select(max(center.rgb, vec3<f32>(center.a)), vec3<f32>(BRIGHTEST), center.a >= 1.0);
	let sharp = center.rgb + (center.rgb - average) * p(0u);
	return vec4<f32>(clamp(sharp, vec3<f32>(0.0), ceiling), center.a);
}

// --- Color Correction -------------------------------------------------------

/// 0: offset; 1: factor.
@fragment
fn fs_brightness_contrast(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply((c.rgb + p(0u) - 0.5) * p(1u) + 0.5, c.a);
}

fn rgb_to_hsl(c: vec3<f32>) -> vec3<f32> {
	let high = max(max(c.r, c.g), c.b);
	let low = min(min(c.r, c.g), c.b);
	let l = (high + low) / 2.0;
	let d = high - low;
	if (d <= 1e-6) {
		return vec3<f32>(0.0, 0.0, l);
	}
	let s = select(d / (high + low), d / (2.0 - high - low), l > 0.5);
	var h: f32;
	if (high == c.r) {
		h = (c.g - c.b) / d + select(0.0, 6.0, c.g < c.b);
	} else if (high == c.g) {
		h = (c.b - c.r) / d + 2.0;
	} else {
		h = (c.r - c.g) / d + 4.0;
	}
	return vec3<f32>(h / 6.0, s, l);
}

fn hue_channel(low: f32, high: f32, turn: f32) -> f32 {
	let t = modulo(turn, 1.0);
	if (t < 1.0 / 6.0) {
		return low + (high - low) * 6.0 * t;
	}
	if (t < 0.5) {
		return high;
	}
	if (t < 2.0 / 3.0) {
		return low + (high - low) * (2.0 / 3.0 - t) * 6.0;
	}
	return low;
}

fn hsl_to_rgb(c: vec3<f32>) -> vec3<f32> {
	if (c.y <= 1e-6) {
		return vec3<f32>(c.z);
	}
	let q = select(c.z + c.y - c.z * c.y, c.z * (1.0 + c.y), c.z < 0.5);
	let low = 2.0 * c.z - q;
	return vec3<f32>(hue_channel(low, q, c.x + 1.0 / 3.0), hue_channel(low, q, c.x), hue_channel(low, q, c.x - 1.0 / 3.0));
}

/// 0: hue shift in turns; 1: saturation factor; 2: lightness.
@fragment
fn fs_hue_saturation(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	// HSL is for colors up to 1: brighter light turns scaled down to it.
	let peak = max(max(max(c.r, c.g), c.b), 1.0);
	let hsl = rgb_to_hsl(c.rgb / peak);
	let turned = hsl_to_rgb(vec3<f32>(hsl.x + p(0u), clamp(hsl.y * p(1u), 0.0, 1.0), hsl.z));
	let lightness = p(2u);
	let lit = select(turned * (1.0 + lightness), turned + (1.0 - turned) * lightness, lightness >= 0.0);
	return premultiply(lit * peak, c.a);
}

/// 0: input black; 1: input span; 2: 1 / gamma; 3, 4: output range.
@fragment
fn fs_levels(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	let t = power((c.rgb - p(0u)) / p(1u), p(2u));
	return premultiply(p(3u) + (p(4u) - p(3u)) * t, c.a);
}

/// 0: gain; 1: offset; 2: 1 / gamma.
@fragment
fn fs_exposure(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply(power(c.rgb * p(0u) + p(1u), p(2u)), c.a);
}

/// 0: amount; [1]: black; [2]: white.
@fragment
fn fs_tint(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	let mapped = mix(params.v[1].rgb, params.v[2].rgb, luma(c.rgb));
	return premultiply(mix(c.rgb, mapped, p(0u)), c.a);
}

/// 0..6: reds, yellows, greens, cyans, blues, magentas.
@fragment
fn fs_black_and_white(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	let high = max(max(c.r, c.g), c.b);
	let low = min(min(c.r, c.g), c.b);
	let middle = c.r + c.g + c.b - high - low;
	var primary: f32;
	var secondary: f32;
	if (high == c.r) {
		primary = p(0u);
		secondary = select(p(5u), p(1u), c.g >= c.b);
	} else if (high == c.g) {
		primary = p(2u);
		secondary = select(p(3u), p(1u), c.r >= c.b);
	} else {
		primary = p(4u);
		secondary = select(p(3u), p(5u), c.r >= c.g);
	}
	return premultiply(vec3<f32>(low + (middle - low) * secondary + (high - middle) * primary), c.a);
}

/// 0: blend with the original.
@fragment
fn fs_invert(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply(mix(1.0 - c.rgb, c.rgb, p(0u)), c.a);
}

/// 0: steps.
@fragment
fn fs_posterize(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply(floor(c.rgb * p(0u) + 0.5) / p(0u), c.a);
}

/// 0: level.
@fragment
fn fs_threshold(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply(vec3<f32>(select(0.0, 1.0, luma(c.rgb) >= p(0u))), c.a);
}

/// 0 at `from_edge`, 1 at `to_edge`; a hard step when they meet.
fn ease(from_edge: f32, to_edge: f32, x: f32) -> f32 {
	if (to_edge <= from_edge) {
		return select(0.0, 1.0, x >= from_edge);
	}
	let t = clamp((x - from_edge) / (to_edge - from_edge), 0.0, 1.0);
	return t * t * (3.0 - 2.0 * t);
}

/// 0: amount; 1, 2: inner and outer edge.
@fragment
fn fs_vignette(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	let half_size = vec2<f32>(source_size()) / 2.0;
	let d = (position.xy - half_size) / max(half_size, vec2<f32>(1.0));
	let v = ease(p(1u), p(2u), length(d) / sqrt(2.0));
	let amount = p(0u);
	if (amount >= 0.0) {
		return premultiply(c.rgb * (1.0 - v * amount), c.a);
	}
	// Light brighter than white is not darkened.
	return premultiply(select(c.rgb, c.rgb + (1.0 - c.rgb) * v * -amount, c.rgb < vec3<f32>(1.0)), c.a);
}

// --- Distort ----------------------------------------------------------------

fn wave(shape: i32, phase: f32) -> f32 {
	switch shape {
		case 1: { return select(-1.0, 1.0, sin(phase) >= 0.0); }
		case 2: { return 2.0 / PI * asin(clamp(sin(phase), -1.0, 1.0)); }
		case 3: {
			let t = phase / TAU;
			return 2.0 * (t - floor(t + 0.5));
		}
		default: { return sin(phase); }
	}
}

/// 0: shape; 1: height; 2: width; 3: phase; 4, 5: direction; 6, 7: origin.
@fragment
fn fs_wave_warp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let direction = vec2<f32>(p(4u), p(5u));
	let along = dot(position.xy - vec2<f32>(p(6u), p(7u)), direction);
	let offset = p(1u) * wave(i32(p(0u)), TAU * along / p(2u) + p(3u));
	return sample_at(position.xy - vec2<f32>(-direction.y, direction.x) * offset);
}

/// 0, 1: center; 2: angle; 3: radius.
@fragment
fn fs_twirl(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let center = vec2<f32>(p(0u), p(1u));
	let v = position.xy - center;
	let distance = length(v);
	if (distance >= p(3u)) {
		return pixel_at(position);
	}
	let t = 1.0 - distance / p(3u);
	let s = sin(-p(2u) * t * t);
	let c = cos(-p(2u) * t * t);
	return sample_at(center + vec2<f32>(v.x * c - v.y * s, v.x * s + v.y * c));
}

/// 0, 1: center; 2: height; 3: radius.
@fragment
fn fs_bulge(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let center = vec2<f32>(p(0u), p(1u));
	let v = position.xy - center;
	let r = length(v) / p(3u);
	if (r >= 1.0) {
		return pixel_at(position);
	}
	let falloff = (1.0 - r * r) * (1.0 - r * r) * p(2u);
	let k = select(1.0 - falloff, 1.0 / (1.0 + falloff), falloff >= 0.0);
	return sample_at(center + v * k);
}

fn wrapped(xy: vec2<i32>) -> vec4<f32> {
	// At most one surface away (`%` is not defined for negative numbers).
	let size = source_size();
	let up = select(xy, xy + size, xy < vec2<i32>(0));
	return textureLoad(source, select(up, up - size, up >= size), 0);
}

/// 0, 1: shift, less than the surface size; 2: blend with the original.
@fragment
fn fs_offset(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let uv = position.xy - vec2<f32>(p(0u), p(1u)) - 0.5;
	let base = floor(uv);
	let f = uv - base;
	let xy = vec2<i32>(base);
	let top = mix(wrapped(xy), wrapped(xy + vec2<i32>(1, 0)), f.x);
	let bottom = mix(wrapped(xy + vec2<i32>(0, 1)), wrapped(xy + vec2<i32>(1, 1)), f.x);
	return mix(mix(top, bottom, f.y), pixel_at(position), p(2u));
}

/// 0, 1: center; 2, 3: normal of the mirror line.
@fragment
fn fs_mirror(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let normal = vec2<f32>(p(2u), p(3u));
	let side = dot(position.xy - vec2<f32>(p(0u), p(1u)), normal);
	if (side <= 0.0) {
		return pixel_at(position);
	}
	return sample_at(position.xy - 2.0 * side * normal);
}

// --- Generate, Noise & Grain ------------------------------------------------

/// 0: opacity; [1]: color.
@fragment
fn fs_fill(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let c = unpremultiply(pixel);
	return premultiply(mix(c.rgb, params.v[1].rgb, p(0u)), c.a);
}

/// 0, 1: start; 2, 3: end - start; [1], [2]: colors; 12: radial; 13: blend.
@fragment
fn fs_gradient_ramp(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let v = position.xy - vec2<f32>(p(0u), p(1u));
	let d = vec2<f32>(p(2u), p(3u));
	let length_sq = max(dot(d, d), 1e-6);
	let t = select(dot(v, d) / length_sq, length(v) / sqrt(length_sq), p(12u) > 0.5);
	let c = unpremultiply(pixel);
	let color = mix(params.v[1].rgb, params.v[2].rgb, clamp(t, 0.0, 1.0));
	return premultiply(mix(color, c.rgb, p(13u)), c.a);
}

/// Integer hash → 0..1.
fn hash(seed: u32) -> f32 {
	var value = seed;
	value ^= value >> 16u;
	value *= 0x7feb352du;
	value ^= value >> 15u;
	value *= 0x846ca68bu;
	value ^= value >> 16u;
	return f32(value >> 8u) / 16777216.0;
}

/// 0: amount; 1: color noise; 2, 3: high and low half of the seed.
@fragment
fn fs_noise(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let xy = vec2<u32>(position.xy);
	let seed = (u32(p(2u)) << 16u) | u32(p(3u));
	let base = ((xy.y * u32(source_size().x) + xy.x) * 3u) ^ seed;
	let channel = select(0u, 1u, p(1u) > 0.5);
	let grain = vec3<f32>(hash(base), hash(base + channel), hash(base + 2u * channel)) - 0.5;
	let c = unpremultiply(pixel);
	return premultiply(c.rgb + grain * p(0u), c.a);
}

// --- Stylize, Perspective ---------------------------------------------------

/// The layer's shadow before softening. 0, 1: offset; 2: opacity; [1]: color.
@fragment
fn fs_shadow(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let alpha = sample_at(position.xy - vec2<f32>(p(0u), p(1u))).a * p(2u);
	return keep(vec4<f32>(max(params.v[1].rgb, vec3<f32>(0.0)), 1.0) * alpha);
}

/// `source` over `second`.
@fragment
fn fs_over(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	return keep(pixel + textureLoad(second, vec2<i32>(position.xy), 0) * (1.0 - pixel.a));
}

/// The light that glows. 0: threshold.
@fragment
fn fs_highlights(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let c = unpremultiply(pixel_at(position));
	let peak = max(max(c.r, c.g), c.b);
	let strength = clamp((peak - p(0u)) / max(1.0 - p(0u), 1e-3), 0.0, 1.0) * c.a;
	return keep(vec4<f32>(c.rgb, 1.0) * strength);
}

/// Adds the glow in `second`. 0: intensity.
@fragment
fn fs_glow(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	let light = textureLoad(second, vec2<i32>(position.xy), 0);
	let color = pixel.rgb + light.rgb * p(0u);
	let alpha = min(pixel.a + light.a * p(0u) * (1.0 - pixel.a), 1.0);
	// Added color lifts the alpha it is premultiplied with.
	let peak = max(max(color.r, color.g), color.b);
	return keep(vec4<f32>(color, max(alpha, min(peak, 1.0))));
}

fn block(index: i32, count: i32, size: i32) -> vec2<i32> {
	return vec2<i32>(index * size / count, (index + 1) * size / count);
}

/// Mean of the block of columns each target column stands for.
@fragment
fn fs_mean_columns(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let xy = vec2<i32>(position.xy);
	let span = block(xy.x, i32(p(0u)), source_size().x);
	var sum = vec4<f32>(0.0);
	for (var x = span.x; x < span.y; x++) {
		sum += textureLoad(source, vec2<i32>(x, xy.y), 0);
	}
	return sum / f32(max(span.y - span.x, 1));
}

/// Mean of the block of rows each target row stands for.
@fragment
fn fs_mean_rows(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let xy = vec2<i32>(position.xy);
	let span = block(xy.y, i32(p(0u)), source_size().y);
	var sum = vec4<f32>(0.0);
	for (var y = span.x; y < span.y; y++) {
		sum += textureLoad(source, vec2<i32>(xy.x, y), 0);
	}
	return sum / f32(max(span.y - span.x, 1));
}

/// Blocks of one color. 0, 1: columns, rows; 2, 3: surface size; 4: take
/// the middle pixel of the full size `source` instead of a pixel per block.
@fragment
fn fs_mosaic(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let count = vec2<i32>(i32(p(0u)), i32(p(1u)));
	let size = vec2<i32>(i32(p(2u)), i32(p(3u)));
	let cell = min(vec2<i32>(position.xy) * count / size, count - 1);
	if (p(4u) > 0.5) {
		let columns = block(cell.x, count.x, size.x);
		let rows = block(cell.y, count.y, size.y);
		return textureLoad(source, vec2<i32>((columns.x + columns.y) / 2, (rows.x + rows.y) / 2), 0);
	}
	return textureLoad(source, cell, 0);
}

fn straight(xy: vec2<i32>) -> vec3<f32> {
	return unpremultiply(clamped(xy)).rgb;
}

/// 0: invert; 1: blend with the original.
@fragment
fn fs_find_edges(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let xy = vec2<i32>(position.xy);
	let tl = straight(xy + vec2<i32>(-1, -1));
	let t = straight(xy + vec2<i32>(0, -1));
	let tr = straight(xy + vec2<i32>(1, -1));
	let l = straight(xy + vec2<i32>(-1, 0));
	let r = straight(xy + vec2<i32>(1, 0));
	let bl = straight(xy + vec2<i32>(-1, 1));
	let b = straight(xy + vec2<i32>(0, 1));
	let br = straight(xy + vec2<i32>(1, 1));
	let gx = tr + 2.0 * r + br - tl - 2.0 * l - bl;
	let gy = bl + 2.0 * b + br - tl - 2.0 * t - tr;
	let magnitude = min(sqrt(gx * gx + gy * gy) / 2.0, vec3<f32>(1.0));
	let edges = select(1.0 - magnitude, magnitude, p(0u) > 0.5);
	let c = unpremultiply(pixel);
	return premultiply(mix(edges, c.rgb, p(1u)), c.a);
}

/// 0, 1: step towards the light; 2: contrast; 3: blend with the original.
@fragment
fn fs_emboss(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let pixel = pixel_at(position);
	if (pixel.a <= 0.0) { return pixel; }
	let step = vec2<f32>(p(0u), p(1u));
	let lit = luma(unpremultiply(sample_at(position.xy + step)).rgb);
	let shaded = luma(unpremultiply(sample_at(position.xy - step)).rgb);
	let grey = clamp(0.5 + (lit - shaded) * p(2u) * 2.0, 0.0, 1.0);
	let c = unpremultiply(pixel);
	return premultiply(mix(vec3<f32>(grey), c.rgb, p(3u)), c.a);
}

// --- Transition -------------------------------------------------------------

/// Anti-aliased step.
fn soft(distance: f32, feather: f32) -> f32 {
	return clamp(distance / max(feather, 1.0) + 0.5, 0.0, 1.0);
}

/// 0, 1: center; 2, 3: direction; 4: edge; 5: feather.
@fragment
fn fs_linear_wipe(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let along = dot(position.xy - vec2<f32>(p(0u), p(1u)), vec2<f32>(p(2u), p(3u)));
	return pixel_at(position) * soft(along - p(4u), p(5u));
}

/// 0, 1: center; 2: completion; 3: start; 4: mode; 5: feather.
@fragment
fn fs_radial_wipe(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let v = position.xy - vec2<f32>(p(0u), p(1u));
	let radius = length(v);
	// `atan2` has no answer at the center itself.
	let bearing = select(degrees(atan2(v.x, -v.y)), 0.0, radius == 0.0);
	var angle = modulo(bearing - p(3u), 360.0);
	let feather = p(5u);
	var coverage: f32;
	if (p(4u) == 2.0) {
		angle = min(angle, 360.0 - angle);
		coverage = soft(radians(angle - p(2u) * 180.0) * radius, feather);
	} else {
		if (p(4u) == 1.0) {
			angle = modulo(360.0 - angle, 360.0);
		}
		coverage = soft(radians(angle - p(2u) * 360.0) * radius, feather)
			* soft(radians(360.0 - angle) * radius, feather);
	}
	return pixel_at(position) * coverage;
}

/// 0, 1: center; 2, 3: direction; 4: width; 5: closed width; 6: feather.
@fragment
fn fs_venetian_blinds(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
	let along = dot(position.xy - vec2<f32>(p(0u), p(1u)), vec2<f32>(p(2u), p(3u)));
	let local = modulo(along, p(4u));
	return pixel_at(position) * soft(local - p(5u), p(6u)) * soft(p(4u) - local, p(6u));
}
