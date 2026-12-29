//! OpenType-SVG glyphs, drawn with `resvg`.

use std::sync::{Arc, Mutex, PoisonError};

use nade_core::Affine;
use nade_typography::{LaidOutGlyph, Rect};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::{EntryColors, FOREGROUND};
use crate::cache::GlyphMaskCache;

/// Parsed copies kept per document (one per set of colors), so text in two palettes does not
/// parse its documents again and again.
const KEPT_TREES: usize = 4;

/// One document of an `SVG ` table. A document often holds many glyphs.
#[derive(Debug)]
pub(crate) struct SvgDocument {
	text: String,
	upem: f32,
	/// Palette entries the document names, sorted.
	entries: Vec<u16>,
	trees: Mutex<Vec<(EntryColors, Option<Arc<SvgTree>>)>>,
}

/// A parsed document in one set of colors.
#[derive(Debug)]
pub(crate) struct SvgTree {
	tree: usvg::Tree,
	/// Document units → em units.
	to_em: Affine,
}

#[derive(Debug)]
pub(crate) struct SvgSource {
	document: Arc<SvgDocument>,
	/// Element id of the glyph.
	id: String,
}

impl SvgSource {
	pub fn load(glyph: &LaidOutGlyph, font: &FontRef<'_>, cache: Option<&GlyphMaskCache>) -> Option<Self> {
		let data = font.svg().ok()?.glyph_data(GlyphId::new(glyph.glyph_id)).ok()??;
		let load = || SvgDocument::load(data, font);
		let document = match cache {
			Some(cache) => {
				let offset = (data.as_ptr() as usize).wrapping_sub(glyph.font_bytes.as_ptr() as usize);
				cache.svg_document(glyph, offset, load)?
			}
			None => Arc::new(load()?),
		};
		Some(Self {
			document,
			id: format!("glyph{}", glyph.glyph_id),
		})
	}

	pub fn entries(&self) -> &[u16] {
		&self.document.entries
	}

	pub fn tree(&self, colors: &EntryColors) -> Option<Arc<SvgTree>> {
		self.document.tree(colors)
	}

	/// Em box of the glyph; `None` when the document does not draw it.
	pub fn bounds(&self, tree: &SvgTree) -> Option<Rect> {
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
		attribute(root_tag(&self.document.text), "id") == Some(self.id.as_str())
	}

	/// Draws the pixels `region` through `matrix` (em → px).
	pub fn draw(&self, tree: &SvgTree, matrix: &Affine, region: [i32; 4]) -> Option<Vec<[u8; 4]>> {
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
}

impl SvgDocument {
	fn load(data: &[u8], font: &FontRef<'_>) -> Option<Self> {
		let text = if data.starts_with(&[0x1F, 0x8B]) {
			String::from_utf8(usvg::decompress_svgz(data).ok()?).ok()?
		} else {
			String::from_utf8(data.to_vec()).ok()?
		};
		let palettes = font.color_palettes();
		let defined = palettes.get(0).map_or(0, |palette| palette.colors().len());
		let mut entries = Vec::new();
		replace_colors(&text, &mut |entry| {
			// Entries the font does not define keep the fallback written in the document.
			if entry == FOREGROUND || usize::from(entry) < defined {
				entries.push(entry);
			}
			None
		});
		entries.sort_unstable();
		entries.dedup();
		Some(Self {
			text,
			upem: f32::from(font.head().ok()?.units_per_em().max(1)),
			entries,
			trees: Mutex::default(),
		})
	}

	/// Approximate heap bytes, parsed trees included.
	pub fn bytes(&self) -> usize {
		size_of::<Self>() + self.text.len() * (1 + KEPT_TREES)
	}

	fn tree(&self, colors: &EntryColors) -> Option<Arc<SvgTree>> {
		let mut trees = self.trees.lock().unwrap_or_else(PoisonError::into_inner);
		if let Some((_, tree)) = trees.iter().find(|(known, _)| known == colors) {
			return tree.clone();
		}
		let tree = self.parse(colors).map(Arc::new);
		if trees.len() >= KEPT_TREES {
			trees.remove(0);
		}
		trees.push((colors.clone(), tree.clone()));
		tree
	}

	fn parse(&self, colors: &EntryColors) -> Option<SvgTree> {
		let text = replace_colors(&self.text, &mut |entry| {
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
fn replace_colors(text: &str, color: &mut dyn FnMut(u16) -> Option<String>) -> String {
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
			(None, Some(fallback)) => result.push_str(&replace_colors(fallback, color)),
			(None, None) => result.push_str("none"),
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
		let replace = |text: &str| replace_colors(text, &mut known.clone());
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
	fn root_attributes() {
		let root = root_tag("<?xml?><svg stroke-width='3' viewBox = \"0 0 9 9\" id='glyph4'><g width='1'/></svg>");
		assert_eq!(attribute(root, "viewBox"), Some("0 0 9 9"));
		assert_eq!(attribute(root, "id"), Some("glyph4"));
		assert_eq!(attribute(root, "width"), None);
	}
}
