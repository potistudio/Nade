//! Solids: single-color rectangles that layers play from a solid asset.
//!
//! A solid asset owns the size and color ([`SolidSettings`]). Each layer made from it holds a
//! [`SolidSource`]: the asset ID and a copy of the settings, so a composition renders without
//! the asset list. [`crate::Project::set_solid_settings`] keeps every copy equal to the asset.

use nade_core::AssetId;

/// Size and color of a solid.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SolidSettings {
	/// Width in composition pixels.
	pub width: f32,
	/// Height in composition pixels.
	pub height: f32,
	/// RGBA, 0..1, in the same space as the other colors of a project.
	pub color: [f32; 4],
}

impl SolidSettings {
	pub fn new(width: f32, height: f32, color: [f32; 4]) -> Self {
		Self { width, height, color }
	}

	/// `[width, height]` in composition pixels.
	pub fn size(&self) -> [f32; 2] {
		[self.width, self.height]
	}
}

/// Solid drawn by a layer.
///
/// Serialized as the settings fields plus `asset`, so the inline solid of files before format 6
/// (`width`, `height`, `color` only) reads as a source without an asset.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SolidSource {
	/// Solid asset the layer plays. `None` when no asset backs the layer: a solid read from a
	/// file before format 6 (until [`crate::Project::open`] gives it an asset) or a layer built
	/// directly in code.
	#[serde(default, skip_serializing_if = "Option::is_none")]
	pub asset: Option<AssetId>,
	/// Copy of the asset's settings.
	#[serde(flatten)]
	pub settings: SolidSettings,
}

impl SolidSource {
	/// A layer source playing solid asset `asset`, whose settings are `settings`.
	pub fn from_asset(asset: AssetId, settings: SolidSettings) -> Self {
		Self {
			asset: Some(asset),
			settings,
		}
	}

	/// A solid no asset backs.
	pub fn unbacked(settings: SolidSettings) -> Self {
		Self { asset: None, settings }
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	/// The inline solid of a format 5 file reads as an unbacked source.
	#[test]
	fn inline_solids_read_without_an_asset() {
		let source: SolidSource = serde_json::from_str(r#"{"width":10.0,"height":20.0,"color":[1,0,0,1]}"#).unwrap();
		assert_eq!(
			source,
			SolidSource::unbacked(SolidSettings::new(10.0, 20.0, [1.0, 0.0, 0.0, 1.0]))
		);
	}

	#[test]
	fn backed_sources_round_trip() {
		let source = SolidSource::from_asset(AssetId::new(4), SolidSettings::new(10.0, 20.0, [0.5; 4]));
		let json = serde_json::to_string(&source).unwrap();
		assert!(json.contains(r#""asset":4"#), "{json}");
		assert_eq!(serde_json::from_str::<SolidSource>(&json).unwrap(), source);
	}
}
