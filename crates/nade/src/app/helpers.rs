//! アプリケーションの細かなヘルパー（オーディオのデバウンス・UI アニメーション・命名）。

use iced::Animation;
use iced::animation::Easing;
use iced::time::Duration;
use nade_core::{AssetId, CompositionId};
use nade_domain::{AssetType, Project};

/// 再生中にシークしたあと、音声を立ち上げ直すまでの待ち時間。
/// 再生ヘッドのドラッグ中にイベントごとに ffmpeg を起動しないためのデバウンス。
pub(super) const AUDIO_SEEK_SETTLE: Duration = Duration::from_millis(100);

pub(super) fn pill_animation(index: usize) -> Animation<f32> {
	Animation::new(index as f32)
		.duration(Duration::from_millis(nade_constants::style::MOTION_STANDARD_MS))
		.easing(Easing::EaseOutCubic)
}

pub(super) fn unique_composition_name(project: &Project) -> String {
	let existing: Vec<String> = project
		.compositions()
		.iter()
		.filter_map(|id| project.composition(id).map(|comp| comp.name().to_string()))
		.collect();

	unique_numbered_name("Composition", &existing)
}

pub(super) fn unique_object_name(project: &Project, composition_id: CompositionId) -> String {
	let existing: Vec<String> = project
		.composition(&composition_id)
		.map(|comp| comp.all_objects().map(|obj| obj.name().to_string()).collect())
		.unwrap_or_default();

	unique_numbered_name("Text", &existing)
}

pub(super) fn unique_asset_folder_name(project: &Project, parent: Option<AssetId>) -> String {
	let existing: Vec<String> = project
		.assets()
		.iter()
		.filter_map(|id| project.asset(*id))
		.filter(|asset| asset.parent == parent && asset.kind() == AssetType::Folder)
		.map(|asset| asset.name.clone())
		.collect();

	unique_numbered_name("New Folder", &existing)
}

pub(super) fn unique_numbered_name(base: &str, existing: &[String]) -> String {
	if !existing.iter().any(|name| name == base) {
		return base.to_string();
	}

	for index in 2.. {
		let candidate = format!("{base} {index}");
		if !existing.iter().any(|name| name == &candidate) {
			return candidate;
		}
	}

	unreachable!()
}
