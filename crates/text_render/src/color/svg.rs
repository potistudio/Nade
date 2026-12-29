//! OpenType-SVG glyphs, drawn with `resvg`.

use std::collections::HashMap;
use std::io::Read;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

use nade_core::Affine;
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
/// Heap bytes of a parsed tree per byte of its text, roughly.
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
}

#[derive(Debug)]
pub(crate) struct SvgSource {
	/// The font's document without its other glyphs.
	text: String,
	/// Element id of the glyph.
	id: String,
	upem: f32,
	/// Palette entries the text names, sorted.
	entries: Vec<u16>,
	/// Em box of the glyph.
	bounds: Rect,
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
			id,
			upem: f32::from(font.head().ok()?.units_per_em().max(1)),
			entries,
			bounds: Rect::default(),
			trees: Mutex::default(),
		};
		// The box is that of the glyph in full color, whatever the colors make of it.
		let opaque: EntryColors = source.entries.iter().map(|entry| (*entry, BLACK)).collect();
		source.bounds = source.measure(&source.parse(&opaque)?)?;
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
		self.text.len() * (1 + KEPT_TREES * TREE_BYTES_PER_BYTE)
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
		let text = replace_colors(&self.text, 0, &mut |entry| {
			let index = colors.binary_search_by_key(&entry, |(entry, _)| *entry).ok()?;
			let [r, g, b, a] = colors[index].1;
			let byte = |value: f32| (value * 255.0).round() as u8;
			Some(format!("rgba({}, {}, {}, {a})", byte(r), byte(g), byte(b)))
		});
		let mut options = usvg::Options {
			default_size: usvg::Size::from_wh(self.upem, self.upem)?,
			..usvg::Options::default()
		};
		// Fonts are untrusted: a document never reads files.
		options.image_href_resolver.resolve_string = Box::new(|_, _| None);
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
		Some(SvgTree { tree, to_em })
	}
}

impl SvgDocument {
	fn load(data: &[u8]) -> Option<Self> {
		let text = if data.starts_with(&[0x1F, 0x8B]) {
			let mut text = String::new();
			// One byte more than allowed tells a document that is too long.
			let mut unpacked = flate2::read::GzDecoder::new(data).take(MAX_DOCUMENT_BYTES + 1);
			unpacked.read_to_string(&mut text).ok()?;
			text
		} else {
			String::from_utf8(data.to_vec()).ok()?
		};
		if text.len() as u64 > MAX_DOCUMENT_BYTES {
			tracing::debug!("SVG glyph document of more than {MAX_DOCUMENT_BYTES} bytes");
			return None;
		}
		Self::parse(text)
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
			let tag = text.get(range.start + 1..range.end)?;
			let end = tag.find(|ch: char| ch.is_whitespace() || matches!(ch, '/' | '>'))?;
			by_node.insert(node.id(), elements.len());
			elements.push(GlyphElement {
				id: id.value().to_string(),
				tag: tag[..end].to_string(),
				range,
				id_range: id.range(),
				is_shared: false,
			});
		}
		// `url(#id)`, `href="#id"`; a color like `#fff` hardly ever is an id, and does no harm.
		for (at, _) in text.match_indices('#') {
			let rest = &text[at + 1..];
			let end = rest
				.find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | '<' | '>' | ';' | '&'))
				.unwrap_or(rest.len());
			let Some(target) = by_id.get(&rest[..end]) else {
				continue;
			};
			for node in target.ancestors() {
				if let Some(index) = by_node.get(&node.id()) {
					let element: &mut GlyphElement = &mut elements[*index];
					element.is_shared |= !element.range.contains(&at);
				}
			}
		}
		drop(by_id);
		drop(document);
		Some(Self { text, elements })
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
/// `color(N)`, and `currentColor` / `context-fill` / `context-stroke` become
/// `color(FOREGROUND)`. Where `color` has none, the fallback (or the keyword) stays.
///
/// Fallbacks nested deeper than [`MAX_FALLBACK_DEPTH`] (`depth` is that of `text`) become `none`.
fn replace_colors(text: &str, depth: usize, color: &mut dyn FnMut(u16) -> Option<String>) -> String {
	const KEYWORDS: [&str; 3] = ["currentColor", "context-fill", "context-stroke"];
	const VARIABLE: &str = "var(";
	let mut result = String::with_capacity(text.len());
	let mut rest = text;
	loop {
		let next = KEYWORDS
			.iter()
			.chain([&VARIABLE])
			.filter_map(|token| rest.find(token).map(|at| (at, *token)))
			.min_by_key(|(at, _)| *at);
		let Some((at, token)) = next else {
			result.push_str(rest);
			return result;
		};
		result.push_str(&rest[..at]);
		let after = &rest[at + token.len()..];
		if token != VARIABLE {
			// `context-fill-opacity` is another property.
			let whole = !after.starts_with(|ch: char| ch == '-' || ch.is_alphanumeric());
			match whole.then(|| color(FOREGROUND)).flatten() {
				Some(replacement) => result.push_str(&replacement),
				None => result.push_str(token),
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
		assert_eq!(replace("var(--color7,currentColor)"), "FG");
		assert_eq!(replace("var(--color7)"), "none");
		assert_eq!(
			replace("fill:currentColor;context-fill-opacity"),
			"fill:FG;context-fill-opacity"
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

	#[test]
	fn root_attributes() {
		let root = root_tag("<?xml?><svg stroke-width='3' viewBox = \"0 0 9 9\" id='glyph4'><g width='1'/></svg>");
		assert_eq!(attribute(root, "viewBox"), Some("0 0 9 9"));
		assert_eq!(attribute(root, "id"), Some("glyph4"));
		assert_eq!(attribute(root, "width"), None);
	}
}
