//! OpenType-SVG glyphs, drawn with `resvg`.

use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use nade_core::Affine;
use nade_typography::color_font::MAX_BITMAP_SIDE;
use nade_typography::{BLACK, LaidOutGlyph, Rect};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg::{self, roxmltree};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::{EntryColors, FOREGROUND};
use crate::cache::GlyphMaskCache;

/// Parsed copies kept per glyph (one per set of colors), so a glyph in a few palettes is not
/// parsed again and again. Glyphs of a cacheable size are not even parsed for every picture.
const KEPT_TREES: usize = 4;
/// Heap bytes of a parsed tree per byte of its text, roughly (embedded images are kept as they
/// are).
const TREE_BYTES_PER_BYTE: usize = 10;
/// Largest document accepted, unpacked.
const MAX_DOCUMENT_BYTES: u64 = 64 << 20;
/// Deepest nesting of color fallbacks followed.
const MAX_FALLBACK_DEPTH: usize = 16;

/// One document of an `SVG ` table. A document often holds many glyphs.
#[derive(Debug)]
pub(crate) struct SvgDocument {
	text: String,
	/// The glyphs' elements, in document order.
	elements: Vec<GlyphElement>,
	/// Where the root element takes the text color: after its tag name. `None` when it has a
	/// `color` of its own.
	color_at: Option<usize>,
}

/// An element with an id of the form `glyphN`.
#[derive(Debug)]
struct GlyphElement {
	id: String,
	range: Range<usize>,
	/// Its `id` attribute.
	id_range: Range<usize>,
	/// Tag name with its prefix, such as `svg:path`.
	tag: String,
	/// Something outside of the element refers to it or into it.
	is_shared: bool,
}

/// A glyph's own document in one set of colors.
#[derive(Debug)]
struct SvgTree {
	tree: usvg::Tree,
	/// Document units → em units.
	to_em: Affine,
	/// Bytes of the compressed documents embedded in it, unpacked.
	unpacked: usize,
}

#[derive(Debug)]
pub(crate) struct SvgSource {
	/// The font's document without its other glyphs.
	text: String,
	/// See [`SvgDocument`].
	color_at: Option<usize>,
	/// Element id of the glyph.
	id: String,
	upem: f32,
	/// Palette entries the text names, sorted.
	entries: Vec<u16>,
	/// Em box of the glyph.
	bounds: Rect,
	/// See [`SvgTree`].
	unpacked: usize,
	/// Most recently used last.
	trees: Mutex<Vec<(EntryColors, Option<Arc<SvgTree>>)>>,
}

impl SvgSource {
	pub fn load(glyph: &LaidOutGlyph, font: &FontRef<'_>, cache: Option<&GlyphMaskCache>) -> Option<Self> {
		let data = font.svg().ok()?.glyph_data(GlyphId::new(glyph.glyph_id)).ok()??;
		let document = match cache {
			Some(cache) => {
				let offset = (data.as_ptr() as usize).wrapping_sub(glyph.font_bytes.as_ptr() as usize);
				cache.svg_document(glyph, offset, || SvgDocument::load(data))?
			}
			None => Arc::new(SvgDocument::load(data)?),
		};
		let id = format!("glyph{}", glyph.glyph_id);
		let text = document.glyph_text(&id);
		let palettes = font.color_palettes();
		let defined = palettes.get(0).map_or(0, |palette| palette.colors().len());
		let mut entries = Vec::new();
		replace_colors(&text, 0, &mut |entry| {
			// Entries the font does not define keep the fallback written in the document.
			if entry == FOREGROUND || usize::from(entry) < defined {
				entries.push(entry);
			}
			None
		});
		entries.sort_unstable();
		entries.dedup();
		let mut source = Self {
			text,
			// Glyphs are only cut out below the root element.
			color_at: document.color_at,
			id,
			upem: f32::from(font.head().ok()?.units_per_em().max(1)),
			entries,
			bounds: Rect::default(),
			unpacked: 0,
			trees: Mutex::default(),
		};
		// The box is that of the glyph in full color, whatever the colors make of it.
		let opaque: EntryColors = source.entries.iter().map(|entry| (*entry, BLACK)).collect();
		let tree = source.parse(&opaque)?;
		source.bounds = source.measure(&tree)?;
		source.unpacked = tree.unpacked;
		Some(source)
	}

	pub fn entries(&self) -> &[u16] {
		&self.entries
	}

	pub fn bounds(&self) -> Rect {
		self.bounds
	}

	/// Approximate heap bytes, parsed trees included.
	pub fn bytes(&self) -> usize {
		let images = embedded_bytes(&self.text);
		let tree = (self.text.len() - images + self.unpacked) * TREE_BYTES_PER_BYTE + images;
		self.text.len() + KEPT_TREES * tree
	}

	/// Em box of the glyph; `None` when the document does not draw it.
	fn measure(&self, tree: &SvgTree) -> Option<Rect> {
		let bounds = match self.node(tree) {
			Some(node) => node.abs_layer_bounding_box()?.to_rect(),
			None if self.is_whole_document() => tree.tree.root().abs_layer_bounding_box().to_rect(),
			None => return None,
		};
		super::map_rect(
			&Rect::new(bounds.left(), bounds.top(), bounds.right(), bounds.bottom()),
			&tree.to_em,
		)
	}

	fn node<'t>(&self, tree: &'t SvgTree) -> Option<&'t usvg::Node> {
		tree.tree.node_by_id(&self.id)
	}

	/// The glyph is the root element itself.
	fn is_whole_document(&self) -> bool {
		attribute(root_tag(&self.text), "id") == Some(self.id.as_str())
	}

	/// Draws the pixels `region` in `colors` through `matrix` (em → px).
	pub fn draw(&self, colors: &EntryColors, matrix: &Affine, region: [i32; 4]) -> Option<Vec<[u8; 4]>> {
		let tree = &*self.tree(colors)?;
		let mut pixmap = Pixmap::new((region[2] - region[0]) as u32, (region[3] - region[1]) as u32)?;
		let to_region = Affine::translate(-region[0] as f32, -region[1] as f32)
			.then_apply(*matrix)
			.then_apply(tree.to_em);
		let to_region = Transform::from_row(
			to_region.a,
			to_region.b,
			to_region.c,
			to_region.d,
			to_region.tx,
			to_region.ty,
		);
		match self.node(tree) {
			Some(node) => {
				// `render_node` applies the node's own transform and moves its box to the origin:
				// add what its parents do and undo the move.
				let parents = match node {
					usvg::Node::Group(group) => group.abs_transform().pre_concat(group.transform().invert()?),
					_ => node.abs_transform(),
				};
				let bounds = node.abs_layer_bounding_box()?;
				let transform = to_region.pre_concat(parents).pre_translate(bounds.x(), bounds.y());
				resvg::render_node(node, transform, &mut pixmap.as_mut())?;
			}
			None if self.is_whole_document() => resvg::render(&tree.tree, to_region, &mut pixmap.as_mut()),
			None => return None,
		}
		Some(
			pixmap
				.pixels()
				.iter()
				.map(|pixel| [pixel.red(), pixel.green(), pixel.blue(), pixel.alpha()])
				.collect(),
		)
	}

	fn tree(&self, colors: &EntryColors) -> Option<Arc<SvgTree>> {
		let mut trees = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
		let kept = match trees.iter().position(|(known, _)| known == colors) {
			Some(index) => trees.remove(index),
			None => {
				if trees.len() >= KEPT_TREES {
					trees.remove(0);
				}
				(colors.clone(), self.parse(colors).map(Arc::new))
			}
		};
		let tree = kept.1.clone();
		trees.push(kept);
		tree
	}

	fn parse(&self, colors: &EntryColors) -> Option<SvgTree> {
		let mut color = |entry: u16| {
			let index = colors.binary_search_by_key(&entry, |(entry, _)| *entry).ok()?;
			let [r, g, b, a] = colors[index].1;
			let byte = |value: f32| (value * 255.0).round() as u8;
			Some(format!("rgba({}, {}, {}, {a})", byte(r), byte(g), byte(b)))
		};
		let (head, tail) = self.text.split_at(self.color_at.unwrap_or(0));
		let mut text = replace_colors(head, 0, &mut color);
		// What `currentColor` stands for, unless an element further down has another `color`.
		if self.color_at.is_some()
			&& let Some(foreground) = color(FOREGROUND)
		{
			text.push_str(&format!(" color=\"{foreground}\""));
		}
		text.push_str(&replace_colors(tail, 0, &mut color));
		let mut options = usvg::Options {
			default_size: usvg::Size::from_wh(self.upem, self.upem)?,
			..usvg::Options::default()
		};
		// Fonts are untrusted: a document never reads files.
		options.image_href_resolver.resolve_string = Box::new(|_, _| None);
		let unpacked = Arc::new(AtomicU64::new(0));
		options.image_href_resolver.resolve_data = embedded_image_resolver(unpacked.clone());
		let tree = match usvg::Tree::from_str(&text, &options) {
			Ok(tree) => tree,
			Err(error) => {
				tracing::debug!("Unreadable SVG glyph document: {error}");
				return None;
			}
		};
		// Without a size of its own, a document with a view box fills the em square.
		let root = root_tag(&self.text);
		let sized = ["width", "height"]
			.iter()
			.any(|name| attribute(root, name).is_some_and(|value| !value.trim_end().ends_with('%')));
		let to_em = if attribute(root, "viewBox").is_some() && !sized {
			let size = tree.size();
			let scale = 1.0 / size.width().max(size.height());
			Affine::translate((1.0 - size.width() * scale) * 0.5, (1.0 - size.height() * scale) * 0.5)
				.then_apply(Affine::scale(scale, scale))
		} else {
			Affine::scale(1.0 / self.upem, 1.0 / self.upem)
		};
		Some(SvgTree {
			tree,
			to_em,
			unpacked: unpacked.load(Ordering::Relaxed) as usize,
		})
	}
}

impl SvgDocument {
	fn load(data: &[u8]) -> Option<Self> {
		let text = if is_packed(data) {
			unpack(data, MAX_DOCUMENT_BYTES)?
		} else if data.len() as u64 <= MAX_DOCUMENT_BYTES {
			data.to_vec()
		} else {
			tracing::debug!("SVG glyph document of more than {MAX_DOCUMENT_BYTES} bytes");
			return None;
		};
		Self::parse(String::from_utf8(text).ok()?)
	}

	/// Finds the glyphs of a document.
	fn parse(text: String) -> Option<Self> {
		let options = roxmltree::ParsingOptions {
			allow_dtd: true,
			..roxmltree::ParsingOptions::default()
		};
		let document = roxmltree::Document::parse_with_options(&text, options)
			.inspect_err(|error| tracing::debug!("Unreadable SVG glyph document: {error}"))
			.ok()?;
		let root = document.root_element();
		let color_at = match root.has_attribute("color") {
			true => None,
			false => Some(root.range().start + 1 + tag_name(&text[root.range()])?.len()),
		};
		let mut elements = Vec::new();
		// Index into `elements` by node, and nodes by their id.
		let mut by_node = HashMap::new();
		let mut by_id = HashMap::new();
		for node in document.descendants().filter(roxmltree::Node::is_element) {
			let Some(id) = node.attribute_node("id") else {
				continue;
			};
			by_id.entry(id.value()).or_insert(node);
			let is_glyph = id
				.value()
				.strip_prefix("glyph")
				.is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
			if !is_glyph {
				continue;
			}
			let range = node.range();
			by_node.insert(node.id(), elements.len());
			elements.push(GlyphElement {
				id: id.value().to_string(),
				tag: tag_name(text.get(range.clone())?)?.to_string(),
				range,
				id_range: id.range(),
				is_shared: false,
			});
		}
		// Elements referred to from outside of them.
		let mut targets: Vec<Range<usize>> = Vec::new();
		let mut refer = |at: usize, id: &str| {
			let Some(target) = by_id.get(id) else {
				return;
			};
			if !target.range().contains(&at) {
				targets.push(target.range());
			}
			for node in target.ancestors() {
				if let Some(index) = by_node.get(&node.id()) {
					let element: &mut GlyphElement = &mut elements[*index];
					element.is_shared |= !element.range.contains(&at);
				}
			}
		};
		for node in document.descendants() {
			for attribute in node.attributes() {
				let at = attribute.range().start;
				if attribute.name() == "href"
					&& let Some(id) = attribute.value().trim().strip_prefix('#')
				{
					refer(at, id);
				}
				url_references(attribute.value()).for_each(|id| refer(at, id));
			}
			// Style sheets.
			if node.is_text() {
				url_references(node.text().unwrap_or_default()).for_each(|id| refer(node.range().start, id));
			}
		}
		drop(by_id);
		drop(document);
		// Whoever refers to an element needs the glyphs inside of it, too. Both lists are in
		// document order and elements nest, so the target reaching furthest tells.
		targets.sort_unstable_by_key(|range| range.start);
		let mut targets = targets.into_iter().peekable();
		let mut end = 0;
		for element in &mut elements {
			while let Some(target) = targets.next_if(|target| target.start <= element.range.start) {
				end = end.max(target.end);
			}
			element.is_shared |= element.range.end <= end;
		}
		Some(Self {
			text,
			elements,
			color_at,
		})
	}

	/// Approximate heap bytes.
	pub fn bytes(&self) -> usize {
		size_of::<Self>() + self.text.len() + self.elements.len() * (size_of::<GlyphElement>() + 16)
	}

	/// The document without the glyphs `id` does not need, so drawing one glyph of a big font
	/// never parses all of them. The glyph's element is always a group: the opacity, clip and
	/// mask of any other element would be left on a nameless group around it.
	fn glyph_text(&self, id: &str) -> String {
		let Some(own) = self.elements.iter().find(|element| element.id == id) else {
			return self.text.clone();
		};
		let within = |inner: &Range<usize>, outer: &Range<usize>| outer.start <= inner.start && inner.end <= outer.end;
		let mut result = String::with_capacity(own.range.len() + 256);
		let mut from = 0;
		for element in &self.elements {
			let range = &element.range;
			if range.start < from {
				continue;
			}
			if range == &own.range {
				let (prefix, name) = own.tag.split_once(':').unwrap_or(("", &own.tag));
				if !matches!(name, "g" | "svg" | "use") {
					let group = if prefix.is_empty() {
						"g".to_string()
					} else {
						format!("{prefix}:g")
					};
					result.push_str(&self.text[from..range.start]);
					result.push_str(&format!("<{group} id=\"{id}\">"));
					result.push_str(&self.text[range.start..own.id_range.start]);
					result.push_str(&self.text[own.id_range.end..range.end]);
					result.push_str(&format!("</{group}>"));
					from = range.end;
				}
			} else if !element.is_shared && !within(&own.range, range) && !within(range, &own.range) {
				result.push_str(&self.text[from..range.start]);
				from = range.end;
			}
		}
		result.push_str(&self.text[from..]);
		result
	}
}

/// The data is compressed with gzip.
fn is_packed(data: &[u8]) -> bool {
	data.starts_with(&[0x1F, 0x8B])
}

/// Unpacks gzip `data` of at most `limit` bytes; never takes more memory than that.
fn unpack(data: &[u8], limit: u64) -> Option<Vec<u8>> {
	let mut unpacked = Vec::new();
	// One byte more than allowed tells a document that is too long.
	let mut reader = flate2::read::GzDecoder::new(data).take(limit + 1);
	reader.read_to_end(&mut unpacked).ok()?;
	if unpacked.len() as u64 > limit {
		tracing::debug!("SVG glyph document of more than {limit} bytes");
		return None;
	}
	Some(unpacked)
}

/// Accepts the images a font has to be able to embed, PNG and JPEG, up to [`MAX_BITMAP_SIDE`]
/// (decoding takes memory by their size, not by that of the file), and SVG. Compressed SVG is
/// unpacked here, since `usvg` does so without a limit: together at most [`MAX_DOCUMENT_BYTES`]
/// for one resolver, counted in `unpacked`.
fn embedded_image_resolver(unpacked: Arc<AtomicU64>) -> usvg::ImageHrefDataResolverFn<'static> {
	let resolve = usvg::ImageHrefResolver::default_data_resolver();
	Box::new(move |mime, mut data, options| {
		if is_packed(&data) {
			let left = MAX_DOCUMENT_BYTES.saturating_sub(unpacked.load(Ordering::Relaxed));
			data = Arc::new(unpack(&data, left)?);
			// Packed twice: `usvg` would unpack it once more.
			if is_packed(&data) {
				return None;
			}
			unpacked.fetch_add(data.len() as u64, Ordering::Relaxed);
		}
		let kind = resolve(mime, data, options)?;
		let is_accepted = match &kind {
			usvg::ImageKind::PNG(data) | usvg::ImageKind::JPEG(data) => {
				imagesize::blob_size(data).is_ok_and(|size| size.width.max(size.height) <= MAX_BITMAP_SIDE as usize)
			}
			usvg::ImageKind::SVG(_) => true,
			usvg::ImageKind::GIF(_) | usvg::ImageKind::WEBP(_) => false,
		};
		is_accepted.then_some(kind)
	})
}

/// Bytes of `text` in base64 encoded images, each of them counted once.
fn embedded_bytes(text: &str) -> usize {
	let mut rest = text;
	let mut bytes = 0;
	while let Some((_, data)) = rest.split_once(";base64,") {
		let length = data.find(['"', '\'', ')', '<']).unwrap_or(data.len());
		bytes += length;
		rest = &data[length..];
	}
	bytes
}

/// Ids in the `url(#id)`s of an attribute value or a style sheet, quoted or not. Those in comments
/// count, too: a needless one does no harm, and an unfinished one never hides the next.
fn url_references(text: &str) -> impl Iterator<Item = &str> {
	text.split("url(")
		.skip(1)
		.filter_map(|rest| rest.split_once(')'))
		.filter_map(|(url, _)| url.trim().trim_matches(['"', '\'']).trim().strip_prefix('#'))
}

/// Name, with its prefix, of the element starting `text`.
fn tag_name(text: &str) -> Option<&str> {
	let tag = text.strip_prefix('<')?;
	Some(&tag[..tag.find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '>'))?])
}

/// The document's `<svg …>` start tag.
fn root_tag(text: &str) -> &str {
	let Some(start) = text.find("<svg") else {
		return "";
	};
	let end = text[start..].find('>').map_or(text.len(), |end| start + end);
	&text[start..end]
}

/// Value of the attribute `name` of a start tag.
fn attribute<'t>(tag: &'t str, name: &str) -> Option<&'t str> {
	let mut rest = tag;
	while let Some(at) = rest.find(name) {
		let separated = rest[..at].ends_with(|ch: char| ch.is_ascii_whitespace());
		let after = &rest[at + name.len()..];
		let value = after.trim_start().strip_prefix('=').map(str::trim_start);
		if separated
			&& let Some(value) = value
			&& let Some(quote) = value.chars().next().filter(|quote| matches!(quote, '"' | '\''))
		{
			return value[1..].split(quote).next();
		}
		rest = after;
	}
	None
}

/// `text` with the colors only the font knows written out: `var(--colorN, fallback)` becomes
/// `color(N)`, and `context-fill` / `context-stroke` become `color(FOREGROUND)`. Where `color`
/// has none, the fallback (or the keyword) stays. `currentColor` also asks for the foreground,
/// but stays for `usvg` to resolve, spelled the way it knows.
///
/// Fallbacks nested deeper than [`MAX_FALLBACK_DEPTH`] (`depth` is that of `text`) become `none`.
fn replace_colors(text: &str, depth: usize, color: &mut dyn FnMut(u16) -> Option<String>) -> String {
	const VARIABLE: &str = "var(";
	const CURRENT: &str = "currentColor";
	const TOKENS: [&str; 4] = [VARIABLE, CURRENT, "context-fill", "context-stroke"];
	let next_token = |text: &str| {
		text.match_indices(['v', 'c', 'C']).find_map(|(at, _)| {
			let tail = &text.as_bytes()[at..];
			let is_next = |token: &&str| {
				tail.get(..token.len())
					.is_some_and(|start| start.eq_ignore_ascii_case(token.as_bytes()))
			};
			Some((at, TOKENS.into_iter().find(|token| is_next(token))?))
		})
	};
	let mut result = String::with_capacity(text.len());
	let mut rest = text;
	loop {
		let Some((at, token)) = next_token(rest) else {
			result.push_str(rest);
			return result;
		};
		result.push_str(&rest[..at]);
		let after = &rest[at + token.len()..];
		if token != VARIABLE {
			let found = &rest[at..at + token.len()];
			// `context-fill-opacity` is another property.
			let is_whole = !after.starts_with(|ch: char| ch == '-' || ch.is_alphanumeric());
			match is_whole.then(|| color(FOREGROUND)) {
				// `color="currentColor"` is the color of the parent, which `usvg` calls `inherit`.
				Some(_) if token == CURRENT && sets_color(&result) => result.push_str("inherit"),
				Some(_) if token == CURRENT => result.push_str(CURRENT),
				Some(Some(replacement)) => result.push_str(&replacement),
				_ => result.push_str(found),
			}
			rest = after;
			continue;
		}
		let Some(end) = closing_parenthesis(after) else {
			result.push_str(&rest[at..]);
			return result;
		};
		let (name, fallback) = match after[..end].split_once(',') {
			Some((name, fallback)) => (name, Some(fallback.trim())),
			None => (&after[..end], None),
		};
		let entry = name
			.trim()
			.strip_prefix("--color")
			.and_then(|entry| entry.parse::<u16>().ok());
		match (entry.and_then(&mut *color), fallback) {
			(Some(replacement), _) => result.push_str(&replacement),
			(None, Some(fallback)) if depth < MAX_FALLBACK_DEPTH => {
				result.push_str(&replace_colors(fallback, depth + 1, color));
			}
			(None, _) => result.push_str("none"),
		}
		rest = &after[end + 1..];
	}
}

/// `text` ends where the value of the attribute or property `color` starts.
fn sets_color(text: &str) -> bool {
	let text = text.trim_end().trim_end_matches(['"', '\'']).trim_end();
	text.strip_suffix(['=', ':'])
		.and_then(|text| text.trim_end().strip_suffix("color"))
		.is_some_and(|text| !text.ends_with(|ch: char| ch == '-' || ch.is_alphanumeric()))
}

/// Index of the `)` closing a parenthesis opened just before `text`.
fn closing_parenthesis(text: &str) -> Option<usize> {
	let mut depth = 0;
	for (index, byte) in text.bytes().enumerate() {
		match byte {
			b'(' => depth += 1,
			b')' if depth == 0 => return Some(index),
			b')' => depth -= 1,
			_ => {}
		}
	}
	None
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn font_colors_are_written_into_the_document() {
		let known = |entry: u16| match entry {
			0 => Some("P0".to_string()),
			FOREGROUND => Some("FG".to_string()),
			_ => None,
		};
		let replace = |text: &str| replace_colors(text, 0, &mut known.clone());
		assert_eq!(replace("a var(--color0, red) b"), "a P0 b");
		assert_eq!(replace("var( --color0 )"), "P0");
		assert_eq!(replace("var(--color7, rgb(1, 2, 3));x"), "rgb(1, 2, 3);x");
		assert_eq!(replace("var(--color7, var(--color0))"), "P0");
		assert_eq!(replace("var(--color7,context-fill)"), "FG");
		assert_eq!(replace("var(--color7,CURRENTCOLOR)"), "currentColor");
		assert_eq!(replace("color=\"currentColor\""), "color=\"inherit\"");
		assert_eq!(replace("stop-color: currentcolor"), "stop-color: currentColor");
		assert_eq!(replace("var(--color7)"), "none");
		assert_eq!(
			replace("fill:currentColor;fill:context-stroke;context-fill-opacity"),
			"fill:currentColor;fill:FG;context-fill-opacity"
		);
		assert_eq!(replace("broken var(--color0"), "broken var(--color0");
	}

	#[test]
	fn endless_color_fallbacks_do_not_overflow() {
		let text = format!("{}red{}", "var(--color7,".repeat(100_000), ")".repeat(100_000));
		assert_eq!(replace_colors(&text, 0, &mut |_| None), "none");
	}

	#[test]
	fn oversized_documents_are_refused() {
		use std::io::Write;
		let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
		let block = vec![b' '; 1 << 20];
		for _ in 0..=MAX_DOCUMENT_BYTES >> 20 {
			packed.write_all(&block).unwrap();
		}
		assert!(SvgDocument::load(&packed.finish().unwrap()).is_none());
	}

	#[test]
	fn a_glyph_is_cut_out_of_its_document() {
		let document = SvgDocument::parse(
			"<svg><defs><path id='p'/></defs>\
			<g id='glyph1'><use href='#p'/></g>\
			<g id='glyph2'><linearGradient id='lg'/></g>\
			<g><path id='glyph3' opacity='.5' fill='url(#lg)'/><path id='glyph4'/></g></svg>"
				.to_string(),
		)
		.unwrap();
		// Glyph 2 stays: glyph 3 uses its gradient.
		let shared = "<g id='glyph2'><linearGradient id='lg'/></g>";
		assert_eq!(
			document.glyph_text("glyph1"),
			format!("<svg><defs><path id='p'/></defs><g id='glyph1'><use href='#p'/></g>{shared}<g></g></svg>")
		);
		assert_eq!(
			document.glyph_text("glyph3"),
			format!(
				"<svg><defs><path id='p'/></defs>{shared}\
				<g><g id=\"glyph3\"><path  opacity='.5' fill='url(#lg)'/></g></g></svg>"
			)
		);
	}

	/// A glyph needs what is inside of the elements it refers to, other glyphs included.
	#[test]
	fn glyphs_inside_a_shared_element_are_kept() {
		let base = "<g id='base'><path id='glyph1'/><g id='glyph2'><path id='glyph3'/></g></g>";
		let text = format!("<svg>{base}<g id='glyph4'><use href='#base'/></g><g id='glyph5'/></svg>");
		let document = SvgDocument::parse(text).unwrap();
		assert_eq!(
			document.glyph_text("glyph4"),
			format!("<svg>{base}<g id='glyph4'><use href='#base'/></g></svg>")
		);
	}

	#[test]
	fn only_images_of_a_sane_size_are_decoded() {
		let png = |side: u32| {
			let mut data = b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR".to_vec();
			data.extend(side.to_be_bytes());
			data.extend(side.to_be_bytes());
			data.extend([8, 0, 0, 0, 0, 0, 0, 0, 0]);
			Arc::new(data)
		};
		let resolve = embedded_image_resolver(Arc::default());
		let options = usvg::Options::default();
		assert!(resolve("image/png", png(MAX_BITMAP_SIDE), &options).is_some());
		assert!(resolve("image/png", png(MAX_BITMAP_SIDE + 1), &options).is_none());
		assert!(resolve("text/plain", png(60_000), &options).is_none());
		assert!(resolve("image/png", Arc::new(b"no image".to_vec()), &options).is_none());
		assert!(resolve("image/gif", Arc::new(b"GIF89a\x01\0\x01\0".to_vec()), &options).is_none());
	}

	/// Compressed documents inside of a document share one limit.
	#[test]
	fn embedded_documents_are_unpacked_up_to_a_limit() {
		use std::io::Write;
		let pack = |data: &[u8]| {
			let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
			packed.write_all(data).unwrap();
			Arc::new(packed.finish().unwrap())
		};
		let svg = |padding: u64| {
			let mut text = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'/>".to_string();
			text.extend(std::iter::repeat_n(' ', padding as usize));
			text
		};
		let small = pack(svg(0).as_bytes());
		let half = pack(svg(MAX_DOCUMENT_BYTES / 2).as_bytes());
		let options = usvg::Options::default();
		for mime in ["image/svg+xml", "text/plain"] {
			let unpacked = Arc::new(AtomicU64::new(0));
			let resolve = embedded_image_resolver(unpacked.clone());
			assert!(resolve(mime, half.clone(), &options).is_some());
			assert!(resolve(mime, half.clone(), &options).is_none());
			assert!(resolve(mime, small.clone(), &options).is_some());
			assert_eq!(
				unpacked.load(Ordering::Relaxed),
				MAX_DOCUMENT_BYTES / 2 + 2 * svg(0).len() as u64
			);
			assert!(resolve(mime, pack(&small), &options).is_none());
		}
	}

	#[test]
	fn embedded_images_are_counted_apart() {
		assert_eq!(embedded_bytes("<image href=\"data:image/png;base64,AAAA\"/>"), 4);
		assert_eq!(embedded_bytes("<path/>"), 0);
		// Never more than there is, whatever the text looks like.
		let text = ";base64,".repeat(20);
		assert!(embedded_bytes(&text) < text.len());
		assert_eq!(embedded_bytes(";base64,AA<g/>;base64,B"), 3);
	}

	#[test]
	fn references_are_read_like_the_parser_does() {
		let ids = |text| url_references(text).collect::<Vec<_>>();
		assert_eq!(ids("fill:url(#a);mask: url( '#b' ) url(\"#c\")"), ["a", "b", "c"]);
		assert!(ids("#a url(b) url(#c").is_empty());
		assert_eq!(ids("/* url( */ .a{fill:url(#a)}"), ["a"]);
		// Written with a character reference, and in a style sheet.
		for reference in [
			"<use id='glyph2' href='#gl&#121;ph1'/>",
			"<style>.a{fill:url(#glyph1)}</style><path id='glyph2' class='a'/>",
		] {
			let text = format!("<svg><path id='glyph1'/><path id='glyph3'/>{reference}</svg>");
			let cut = SvgDocument::parse(text).unwrap().glyph_text("glyph2");
			assert!(cut.contains("glyph1") && !cut.contains("glyph3"), "{cut}");
		}
	}

	/// Comments and values made of the characters references start with take linear time.
	#[test]
	fn endless_references_are_read_once() {
		let start = std::time::Instant::now();
		for token in ["#", "url(", "url(#"] {
			let noise = token.repeat(1 << 18);
			let text = format!("<svg><!--{noise}--><path id='glyph1' class='{noise}'/></svg>");
			assert!(SvgDocument::parse(text).is_some());
		}
		// Well under a second; minutes when every token reads the rest of the text.
		assert!(start.elapsed().as_secs() < 20);
	}

	#[test]
	fn root_attributes() {
		let root = root_tag("<?xml?><svg stroke-width='3' viewBox = \"0 0 9 9\" id='glyph4'><g width='1'/></svg>");
		assert_eq!(attribute(root, "viewBox"), Some("0 0 9 9"));
		assert_eq!(attribute(root, "id"), Some("glyph4"));
		assert_eq!(attribute(root, "width"), None);
	}
}
