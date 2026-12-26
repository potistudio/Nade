//! 素材のファイルがディスク上で変わったのを見つける。
//!
//! 素材のフォルダを見張り（Subscription 用）、書き込まれたファイルを知らせる。
//! レンダラーは 1 フレームずつ書いていくので、書き込みが落ち着いてからまとめて届ける。
//! ネットワークドライブや別の OS が書いたファイルは通知が来ないことがあるため、
//! ウィンドウに戻ったときの見直しと Reload Footage が受け皿になる。
//! 見直し（[`rescan`]）は読んだファイルの変化と、連番のフォルダにあるフレームを調べる。
//! 素材を選び直す（[`replace`]）ときは、同じ移動で見つかる他の素材もつなぎ直す。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use nade_core::{AssetId, ImageSequence};
use nade_domain::{AssetType, Footage};
use nade_media::ImportSource;

use iced::futures::stream::BoxStream;
use iced::futures::{SinkExt, StreamExt};
use notify::event::{AccessKind, AccessMode, EventKind, ModifyKind};
use notify::{RecursiveMode, Watcher};

use crate::message::Message;

/// 最後の書き込みからこれだけ静かになったら知らせる
const SETTLE: Duration = Duration::from_millis(300);
/// 書き込みが止まなくても、最初の書き込みからこれだけ経ったら知らせる
const LONGEST_WAIT: Duration = Duration::from_secs(2);

/// 見張るフォルダ（並べ替え済み）。変わると Subscription が見張り直す
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FootageFolders(pub Vec<PathBuf>);

/// ファイルの中身が変わり得る出来事か（読んだだけ・属性だけの変更は数えない。
/// 自分が素材を読むたびに通知が来て読み直しが回り続けないように）
fn writes(kind: &EventKind) -> bool {
	match kind {
		EventKind::Create(_) | EventKind::Remove(_) => true,
		EventKind::Modify(ModifyKind::Metadata(_)) => false,
		EventKind::Modify(_) => true,
		EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
		EventKind::Access(_) | EventKind::Any | EventKind::Other => false,
	}
}

/// 素材のフォルダと、そのために見張っている場所（無い間は、ある所までさかのぼった親）
struct Watched {
	folder: PathBuf,
	place: Option<PathBuf>,
}

/// 見張っている場所。まだ無い（消された）フォルダは親を見張り、現れたら見張りを移して
/// そのフォルダを知らせる
struct Watches {
	watcher: notify::RecommendedWatcher,
	folders: Vec<Watched>,
	/// 実際のパス（シンボリックリンクを解いたもの）→ 素材が書くパス。
	/// macOS は実際のパスで知らせてくるので、素材のパスに戻して届ける
	aliases: Vec<(PathBuf, PathBuf)>,
	/// 最初の見張りを済ませた
	started: bool,
}

impl Watches {
	fn places(&self) -> BTreeSet<PathBuf> {
		self.folders
			.iter()
			.filter_map(|watched| watched.place.clone())
			.collect()
	}

	/// 見張る場所を今のディスクに合わせる。現れたフォルダを返す
	fn place(&mut self) -> Vec<PathBuf> {
		let before = self.places();
		let mut appeared = Vec::new();
		for watched in &mut self.folders {
			let target = watched
				.folder
				.ancestors()
				.find(|path| path.is_dir())
				.map(Path::to_path_buf);
			if self.started && watched.place != target && target.as_ref() == Some(&watched.folder) {
				appeared.push(watched.folder.clone());
			}
			watched.place = target;
		}
		self.started = true;
		let after = self.places();
		for old in before.difference(&after) {
			let _ = self.watcher.unwatch(old);
		}
		for new in after.difference(&before) {
			if let Err(error) = self.watcher.watch(new, RecursiveMode::NonRecursive) {
				tracing::warn!("footage watch: cannot watch {}: {error}", new.display());
			}
			if let Ok(real) = new.canonicalize()
				&& real != *new
				&& !self.aliases.iter().any(|(alias, _)| *alias == real)
			{
				self.aliases.push((real, new.clone()));
			}
		}
		appeared
	}

	/// 見張っていた場所が消された（見張りも一緒に消えている）
	fn forget(&mut self, path: &Path) {
		if path.is_dir() {
			return;
		}
		for watched in &mut self.folders {
			if watched.place.as_deref() == Some(path) {
				watched.place = None;
			}
		}
	}
}

/// 知らされたパスを、素材が書くパスに戻す
fn unalias(aliases: &[(PathBuf, PathBuf)], path: PathBuf) -> PathBuf {
	aliases
		.iter()
		.find_map(|(real, alias)| Some(alias.join(path.strip_prefix(real).ok()?)))
		.unwrap_or(path)
}

/// `folders` を見張り、書き込まれたファイルを [`Message::FootageChanged`] で届ける
pub fn watch(folders: &FootageFolders) -> BoxStream<'static, Message> {
	let folders = folders.0.clone();
	iced::stream::channel(
		8,
		move |mut output: iced::futures::channel::mpsc::Sender<Message>| async move {
			let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<PathBuf>();
			let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
				Ok(event) if writes(&event.kind) => {
					for path in event.paths {
						let _ = tx.send(path);
					}
				}
				Ok(_) => {}
				Err(error) => tracing::warn!("footage watch: {error}"),
			});
			let watcher = match watcher {
				Ok(watcher) => watcher,
				Err(error) => {
					tracing::warn!("footage watch: cannot watch folders: {error}");
					return;
				}
			};
			let mut watches = Watches {
				watcher,
				folders: folders
					.into_iter()
					.map(|folder| Watched { folder, place: None })
					.collect(),
				aliases: Vec::new(),
				started: false,
			};
			watches.place();

			while let Some(first) = rx.recv().await {
				let mut paths = BTreeSet::from([first]);
				// 書き込みが続く間は待ち、落ち着いたら 1 度に知らせる
				let deadline = tokio::time::Instant::now() + LONGEST_WAIT;
				loop {
					let wait = SETTLE.min(deadline.saturating_duration_since(tokio::time::Instant::now()));
					match tokio::time::timeout(wait, rx.recv()).await {
						Ok(Some(path)) => {
							paths.insert(path);
						}
						Ok(None) | Err(_) => break,
					}
				}
				let mut paths: BTreeSet<PathBuf> =
					paths.into_iter().map(|path| unalias(&watches.aliases, path)).collect();
				for path in &paths {
					watches.forget(path);
				}
				paths.extend(watches.place());
				if output
					.send(Message::FootageChanged(paths.into_iter().collect()))
					.await
					.is_err()
				{
					break;
				}
			}
		},
	)
	.boxed()
}

/// 見直す範囲
#[derive(Debug, Clone)]
pub enum Rescan {
	/// 見張りが書き込みを見たファイル
	Paths(Vec<PathBuf>),
	/// これまでに読んだすべてのファイル（ウィンドウに戻ってきた）
	Everything,
	/// 変わっていなくても、読んだすべてのファイルを読み直す（Reload Footage）
	Reload,
	/// プロジェクトを開いた: どの素材も大きさ・長さ・パスを読み直す（保存してから描き直されたかもしれない）
	Opened,
}

/// 見直すアセットの置き場所
#[derive(Debug, Clone, PartialEq)]
pub enum Location {
	/// 静止画・動画・音声のファイル
	File(PathBuf),
	Sequence(ImageSequence),
}

impl Location {
	/// 同じ素材を指しているか（連番は欠けを除いて比べる）
	pub fn same_place(&self, other: &Self) -> bool {
		match (self, other) {
			(Self::File(a), Self::File(b)) => a == b,
			(Self::Sequence(a), Self::Sequence(b)) => a.same_frames(b),
			_ => false,
		}
	}
}

/// 見直した結果
#[derive(Debug, Clone, Default)]
pub struct Rescanned {
	/// 前に読んだファイルが変わった（そこから描いたフレームは古い）
	pub files_changed: bool,
	/// 調べた連番アセットごとの、調べた連番（`missing` は今ディスクに無いフレーム。1 枚も無い連番は除く）
	pub sequences: Vec<(AssetId, ImageSequence)>,
	/// 調べたアセットごとの、調べた置き場所と、そこに素材が無いか
	pub offline: Vec<(AssetId, Location, bool)>,
	/// 書き直されたかもしれない素材を読み直した結果（大きさ・長さ・パス）
	pub reread: Vec<(AssetId, Footage)>,
	/// 見直しを頼んだときのプロジェクト（開き直す前の結果は当てない）
	pub generation: u64,
	/// 頼んだ順の番号（追い越された古い結果は当てない）
	pub ticket: u64,
}

/// `scope` のファイルと、その中に入る `footage` の置き場所を調べ直す。
/// ディスクを読むので UI スレッドの外で呼ぶ
pub fn rescan(scope: &Rescan, footage: Vec<(AssetId, Location)>) -> Rescanned {
	// 書き直されたかもしれないファイル（`everything`: どれも）
	let (files_changed, written, everything) = match scope {
		// 書き込みを見たファイルは、時刻と大きさが同じに見えても読み直す。まだ読んでいない
		// ファイル（新しいフレーム）も、素材の事実を読み直すきっかけになる
		Rescan::Paths(paths) => {
			let renewed = nade_media::renew(paths.iter().map(PathBuf::as_path));
			(!renewed.is_empty(), paths.clone(), false)
		}
		Rescan::Everything => {
			let changed = nade_media::refresh_all();
			(!changed.is_empty(), changed, false)
		}
		Rescan::Opened => (!nade_media::refresh_all().is_empty(), Vec::new(), true),
		Rescan::Reload => {
			nade_media::reload_all();
			(true, Vec::new(), true)
		}
	};
	let written_in = |folder: &Path| {
		everything
			|| written
				.iter()
				.any(|path| path.parent() == Some(folder) || path == folder)
	};
	let mut found = Rescanned {
		files_changed,
		..Rescanned::default()
	};
	let mut reread = |asset: AssetId, source: ImportSource| match probe(&source) {
		Ok(footage) => found.reread.push((asset, footage)),
		// 書いている途中のファイルは、書き終えたときにもう一度知らせが来る
		Err(error) => tracing::debug!("footage: cannot read {} again yet: {error:#}", source.display_name()),
	};
	let mut offline = Vec::new();
	let mut sequences = Vec::new();
	for (asset, location) in footage {
		match location {
			// ファイル 1 つなら調べるのは安いので毎回すべて
			Location::File(path) => {
				let absent = !path.exists();
				if !absent && (everything || written.contains(&path)) {
					reread(asset, ImportSource::File(path.clone()));
				}
				offline.push((asset, Location::File(path), absent));
			}
			Location::Sequence(sequence) => {
				// 書き込みのあったフォルダの連番だけ
				let in_scope = match scope {
					// フォルダそのものが現れた・消えたときも
					Rescan::Paths(_) => written_in(&sequence.directory),
					Rescan::Everything | Rescan::Reload | Rescan::Opened => true,
				};
				if !in_scope {
					continue;
				}
				let absent = match nade_media::frames_on_disk(&sequence) {
					Ok(frames) if frames.found => {
						// 範囲の外に描かれたフレームまで広がっている
						let on_disk = frames.sequence;
						if written_in(&sequence.directory) {
							reread(asset, ImportSource::Sequence(on_disk.clone()));
						}
						sequences.push((asset, on_disk));
						false
					}
					Ok(_) => true,
					Err(error) => {
						if error.kind() != std::io::ErrorKind::NotFound {
							tracing::warn!("footage: cannot list {}: {error}", sequence.directory.display());
						}
						true
					}
				};
				offline.push((asset, Location::Sequence(sequence), absent));
			}
		}
	}
	found.offline = offline;
	found.sequences = sequences;
	found
}

/// 差し替えの依頼（Replace Footage）
#[derive(Debug, Clone)]
pub struct Replacement {
	pub asset: AssetId,
	pub kind: AssetType,
	/// 今の置き場所
	pub old: Location,
	/// ファイルダイアログで選ばれたファイル
	pub picked: Vec<PathBuf>,
	/// 他の素材。今ディスクに無いものは、同じ移動先に見つかれば一緒につなぎ直す
	pub others: Vec<(AssetId, Location)>,
}

/// `request` の素材を選ばれたファイルへ向け直したもの（先頭が依頼の素材、続いて
/// 一緒につなぎ直せた見つからない素材）。ディスクを読むので UI スレッドの外で呼ぶ
pub fn replace(request: &Replacement) -> Result<Vec<(AssetId, Footage)>, String> {
	let source = picked_source(request)?;
	let footage = probe(&source).map_err(|error| format!("Couldn’t read “{}”: {error}", source.display_name()))?;
	let mut replaced = vec![(request.asset, footage)];

	// 名前が同じなら（フォルダごと動かした・ドライブが変わった）、同じ移動で他の素材も探す
	let new = location_of(&source);
	if same_names(&request.old, &new)
		&& let Some((old_root, new_root)) = moved_root(folder(&request.old), folder(&new))
	{
		for (asset, location) in &request.others {
			// 見つかっている素材はそのまま（見つからないかどうかは、記録ではなく今のディスクで見る）
			if is_on_disk(location) {
				continue;
			}
			let Some(mut moved) = moved_location(location, &old_root, &new_root) else {
				continue;
			};
			let found = match &mut moved {
				Location::File(path) => path.is_file(),
				// 欠けは移動先のフォルダで数え直す
				Location::Sequence(sequence) => match nade_media::frames_on_disk(sequence) {
					Ok(frames) if frames.found => {
						*sequence = frames.sequence;
						true
					}
					_ => false,
				},
			};
			if !found {
				continue;
			}
			match probe(&import_source(moved)) {
				Ok(footage) => replaced.push((*asset, footage)),
				Err(error) => tracing::warn!("footage: found a missing item but couldn’t read it: {error:#}"),
			}
		}
	}
	Ok(replaced)
}

/// File name of `path`.
fn file_name(path: &Path) -> String {
	path.file_name()
		.map(|name| name.to_string_lossy().into_owned())
		.unwrap_or_default()
}

/// Frame number of `frame`, a file of `sequence`.
fn frame_number(sequence: &ImageSequence, frame: &Path) -> i64 {
	file_name(frame)
		.strip_prefix(sequence.prefix.as_str())
		.and_then(|rest| rest.strip_suffix(sequence.suffix.as_str()))
		.and_then(|digits| digits.parse().ok())
		.unwrap_or(sequence.first)
}

fn is_on_disk(location: &Location) -> bool {
	match location {
		Location::File(path) => path.exists(),
		Location::Sequence(sequence) => nade_media::frames_on_disk(sequence).is_ok_and(|frames| frames.found),
	}
}

/// 選ばれたファイルから作る、依頼の素材と同じ種類の取り込み元
fn picked_source(request: &Replacement) -> Result<ImportSource, String> {
	match (&request.old, request.picked.as_slice()) {
		(_, []) => Err("No file was picked".to_string()),
		// 連番から 1 枚だけ選んだら、その名前の連番を今のフレーム範囲で読む（フォルダにあれば、その外のフレームまで）
		(Location::Sequence(old), [frame]) => {
			let padded = nade_media::sequence_of_frame(frame, old.first, old.last)
				.ok_or_else(|| "Pick a frame of an image sequence".to_string())?;
			// 0 で始まらない番号（f.11.png）は、桁埋めなしの連番かもしれない: ディスクで多く見つかるほう
			let mut candidates = vec![padded.clone()];
			if padded.padding > 1 {
				candidates.push(ImageSequence {
					padding: 1,
					..padded.clone()
				});
			}
			let mut best = None;
			for candidate in candidates {
				if candidate.file_name(frame_number(&candidate, frame)) != file_name(frame) {
					continue;
				}
				let frames = nade_media::frames_on_disk(&candidate).map_err(|error| error.to_string())?;
				let absent: i64 = frames.sequence.missing.iter().map(|[from, to]| to - from + 1).sum();
				let present = if frames.found {
					frames.sequence.frame_count() - absent
				} else {
					0
				};
				if best.as_ref().is_none_or(|(_, most)| present > *most) {
					best = Some((frames, present));
				}
			}
			let (frames, _) = best.ok_or_else(|| "Pick a frame of an image sequence".to_string())?;
			if !frames.found {
				return Err(format!("No frames of “{}”", frames.sequence.pattern_name()));
			}
			Ok(ImportSource::Sequence(frames.sequence))
		}
		// 何枚も選んだら、取り込みと同じく選んだフレームが連番になる
		(Location::Sequence(_), picked) => match nade_media::group_imports(picked.iter().cloned()).as_slice() {
			[ImportSource::Sequence(sequence)] => Ok(ImportSource::Sequence(sequence.clone())),
			_ => Err("Pick frames of one image sequence".to_string()),
		},
		(Location::File(_), [path]) if AssetType::from_path(path) == Some(request.kind) => {
			Ok(ImportSource::File(path.clone()))
		}
		(Location::File(_), _) => Err(format!("Pick one {} file", kind_name(request.kind))),
	}
}

fn kind_name(kind: AssetType) -> &'static str {
	match kind {
		AssetType::Video => "video",
		AssetType::Audio => "audio",
		_ => "image",
	}
}

fn probe(source: &ImportSource) -> anyhow::Result<Footage> {
	let probed = nade_media::probe_source(source)?;
	let sequence = match source {
		ImportSource::Sequence(sequence) => Some(sequence.clone()),
		ImportSource::File(_) => None,
	};
	Ok(Footage {
		path: source.probe_path(),
		info: probed.info,
		sequence,
		exr_passes: probed.exr_passes,
	})
}

fn location_of(source: &ImportSource) -> Location {
	match source {
		ImportSource::File(path) => Location::File(path.clone()),
		ImportSource::Sequence(sequence) => Location::Sequence(sequence.clone()),
	}
}

fn import_source(location: Location) -> ImportSource {
	match location {
		Location::File(path) => ImportSource::File(path),
		Location::Sequence(sequence) => ImportSource::Sequence(sequence),
	}
}

/// 置き場所のフォルダ
fn folder(location: &Location) -> &Path {
	match location {
		Location::File(path) => path.parent().unwrap_or(Path::new("")),
		Location::Sequence(sequence) => &sequence.directory,
	}
}

/// フォルダの中での名前が同じか（場所だけが変わった）
fn same_names(old: &Location, new: &Location) -> bool {
	match (old, new) {
		(Location::File(old), Location::File(new)) => old.file_name() == new.file_name(),
		(Location::Sequence(old), Location::Sequence(new)) => {
			old.prefix == new.prefix && old.suffix == new.suffix && old.padding == new.padding
		}
		_ => false,
	}
}

/// `old` から `new` への移動を、末尾の共通部分を除いた根元同士の置き換えとして返す
/// （`/mnt/a/shots/010` → `/media/b/shots/010` なら `/mnt/a` → `/media/b`）
fn moved_root(old: &Path, new: &Path) -> Option<(PathBuf, PathBuf)> {
	let old: Vec<_> = old.components().collect();
	let new: Vec<_> = new.components().collect();
	let shared = old
		.iter()
		.rev()
		.zip(new.iter().rev())
		.take_while(|(old, new)| old == new)
		.count();
	let old_root: PathBuf = old[..old.len() - shared].iter().collect();
	let new_root: PathBuf = new[..new.len() - shared].iter().collect();
	(old_root != new_root).then_some((old_root, new_root))
}

/// `location` を `old_root` の下から `new_root` の下へ動かした場所
fn moved_location(location: &Location, old_root: &Path, new_root: &Path) -> Option<Location> {
	Some(match location {
		Location::File(path) => Location::File(new_root.join(path.strip_prefix(old_root).ok()?)),
		Location::Sequence(sequence) => Location::Sequence(ImageSequence {
			directory: new_root.join(sequence.directory.strip_prefix(old_root).ok()?),
			..sequence.clone()
		}),
	})
}

#[cfg(test)]
mod tests {
	use super::*;

	fn png(path: &Path, size: u32) {
		std::fs::create_dir_all(path.parent().unwrap()).unwrap();
		image::RgbaImage::new(size, size).save(path).unwrap();
	}

	fn sequence(directory: PathBuf) -> ImageSequence {
		ImageSequence::from_numbers(directory, "f_".into(), ".png".into(), 3, [1, 3]).unwrap()
	}

	/// A footage folder that is not there yet is watched from its parent;
	/// once it appears (again, after being removed) it is watched itself and
	/// told about.
	#[test]
	fn folders_that_appear_later_are_watched() {
		let root = std::env::temp_dir().join(format!("nade-watch-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&root);
		std::fs::create_dir_all(&root).unwrap();
		let folder = root.join("shot").join("render");
		let (tx, rx) = std::sync::mpsc::channel::<PathBuf>();
		let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
			if let Ok(event) = event
				&& writes(&event.kind)
			{
				event.paths.into_iter().for_each(|path| tx.send(path).unwrap());
			}
		})
		.unwrap();
		let mut watches = Watches {
			watcher,
			folders: vec![Watched {
				folder: folder.clone(),
				place: None,
			}],
			aliases: Vec::new(),
			started: false,
		};
		// 届いた出来事をまとめて見張りに伝え、届いたパスと現れたフォルダを返す
		let settle = |watches: &mut Watches| {
			let mut paths = Vec::new();
			while let Ok(path) = rx.recv_timeout(Duration::from_millis(300)) {
				paths.push(path);
			}
			paths.iter().for_each(|path| watches.forget(path));
			let appeared = watches.place();
			(paths, appeared)
		};
		assert!(watches.place().is_empty(), "the first look tells nothing");
		assert_eq!(watches.folders[0].place.as_deref(), Some(root.as_path()));

		std::fs::create_dir(root.join("shot")).unwrap();
		std::fs::create_dir(&folder).unwrap();
		// 親の見張りが shot を見つけ、shot の見張りが render を見つける
		let mut appeared = Vec::new();
		for _ in 0..3 {
			appeared.extend(settle(&mut watches).1);
			if !appeared.is_empty() {
				break;
			}
		}
		assert_eq!(appeared, vec![folder.clone()]);

		std::fs::write(folder.join("f_001.png"), b"frame").unwrap();
		let (paths, _) = settle(&mut watches);
		assert!(paths.contains(&folder.join("f_001.png")), "{paths:?}");

		std::fs::remove_dir_all(&folder).unwrap();
		settle(&mut watches);
		assert_eq!(watches.folders[0].place.as_deref(), Some(root.join("shot").as_path()));
		std::fs::create_dir(&folder).unwrap();
		assert_eq!(settle(&mut watches).1, vec![folder.clone()]);
		std::fs::write(folder.join("f_002.png"), b"frame").unwrap();
		assert!(settle(&mut watches).0.contains(&folder.join("f_002.png")));
		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn footage_written_again_is_read_again() {
		let root = std::env::temp_dir().join(format!("nade-reread-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&root);
		let (still, frames) = (root.join("still.png"), root.join("frames"));
		png(&still, 4);
		png(&frames.join("f_001.png"), 4);
		png(&frames.join("f_003.png"), 4);
		let (a, b) = (AssetId::new(1), AssetId::new(2));
		let footage = || {
			vec![
				(a, Location::File(still.clone())),
				(b, Location::Sequence(sequence(frames.clone()))),
			]
		};
		let widths = |found: &Rescanned| -> Vec<(AssetId, u32)> {
			found
				.reread
				.iter()
				.map(|(id, footage)| (*id, footage.info.width))
				.collect()
		};

		// 書き込みの無いフォルダのものは読み直さない
		let found = rescan(&Rescan::Paths(vec![root.join("elsewhere.png")]), footage());
		assert!(found.reread.is_empty());

		png(&still, 8);
		png(&frames.join("f_001.png"), 16);
		let found = rescan(&Rescan::Paths(vec![still.clone(), frames.join("f_001.png")]), footage());
		assert_eq!(widths(&found), vec![(a, 8), (b, 16)]);
		assert_eq!(widths(&rescan(&Rescan::Reload, footage())), vec![(a, 8), (b, 16)]);
		// 開いたときは、読んだことのないファイルの素材も読み直す
		assert_eq!(widths(&rescan(&Rescan::Opened, footage())), vec![(a, 8), (b, 16)]);
		assert!(
			rescan(&Rescan::Everything, footage()).reread.is_empty(),
			"nothing changed"
		);
		let _ = std::fs::remove_dir_all(&root);
	}

	#[test]
	fn reported_real_paths_turn_back_into_footage_paths() {
		let aliases = [(PathBuf::from("/private/var/shots"), PathBuf::from("/var/shots"))];
		assert_eq!(
			unalias(&aliases, PathBuf::from("/private/var/shots/f_001.png")),
			PathBuf::from("/var/shots/f_001.png")
		);
		assert_eq!(
			unalias(&aliases, PathBuf::from("/other/f.png")),
			PathBuf::from("/other/f.png")
		);
	}

	/// Everything moved from `old` to `new`: picking one file there finds
	/// the other missing footage too.
	#[test]
	fn a_moved_file_brings_the_other_missing_footage_back() {
		let root = std::env::temp_dir().join(format!("nade-relink-{}", std::process::id()));
		let (old, new) = (root.join("old"), root.join("new"));
		png(&new.join("shots/a.png"), 4);
		png(&new.join("shots/b.png"), 4);
		for number in [1, 2, 3] {
			png(&sequence(new.join("shots/seq")).path(number), 2);
		}
		let request = Replacement {
			asset: AssetId::new(1),
			kind: AssetType::Image,
			old: Location::File(old.join("shots/a.png")),
			picked: vec![new.join("shots/a.png")],
			others: vec![
				(AssetId::new(2), Location::Sequence(sequence(old.join("shots/seq")))),
				(AssetId::new(3), Location::File(old.join("gone.png"))),
				// 見つかっている素材は動かさない
				(AssetId::new(4), Location::File(new.join("shots/b.png"))),
			],
		};
		let replaced = replace(&request).unwrap();
		assert_eq!(replaced.len(), 2, "gone.png is nowhere, b.png was never lost");
		assert_eq!(replaced[0].1.path, new.join("shots/a.png"));
		assert_eq!(replaced[0].1.info.width, 4);
		let moved = replaced[1].1.sequence.as_ref().unwrap();
		assert_eq!(moved.directory, new.join("shots/seq"));
		assert!(moved.missing.is_empty(), "frame 2 is there");

		// 別の名前を選んだら差し替えで、他の素材は探さない
		let replace_with_b = Replacement {
			picked: vec![new.join("shots/b.png")],
			..request.clone()
		};
		assert_eq!(replace(&replace_with_b).unwrap().len(), 1);

		// 種類の違うファイルは選べない
		let wrong_kind = Replacement {
			picked: vec![new.join("clip.mov")],
			..request
		};
		assert!(replace(&wrong_kind).is_err());
	}

	/// One frame picked for a sequence reads that name over the frame range
	/// the asset had, widened to the frames the folder holds past it.
	#[test]
	fn one_picked_frame_reads_the_frame_range_and_what_the_folder_adds() {
		let root = std::env::temp_dir().join(format!("nade-replace-sequence-{}", std::process::id()));
		let v2 = ImageSequence::from_numbers(root.join("v2"), "g_".into(), ".png".into(), 4, [1, 3]).unwrap();
		for number in [1, 3, 4] {
			png(&v2.path(number), 2);
		}
		let request = Replacement {
			asset: AssetId::new(1),
			kind: AssetType::ImageSequence,
			old: Location::Sequence(sequence(root.join("v1"))),
			picked: vec![v2.path(3)],
			others: Vec::new(),
		};
		let replaced = replace(&request).unwrap();
		let sequence = replaced[0].1.sequence.as_ref().unwrap();
		assert_eq!(
			(sequence.first, sequence.last),
			(1, 4),
			"frame 4 is rendered past the range"
		);
		assert_eq!(sequence.prefix, "g_");
		assert_eq!(sequence.missing, vec![[2, 2]]);
	}

	/// A frame of an unpadded sequence (`f.11.png` among `f.1`–`f.12`)
	/// reads it unpadded, not as `f.01.png`.
	#[test]
	fn a_picked_frame_of_an_unpadded_sequence_reads_it_unpadded() {
		let root = std::env::temp_dir().join(format!("nade-replace-unpadded-{}", std::process::id()));
		let frames = ImageSequence::from_numbers(root.join("v2"), "f.".into(), ".png".into(), 1, 1..=12).unwrap();
		for number in 1..=12 {
			png(&frames.path(number), 2);
		}
		let request = Replacement {
			asset: AssetId::new(1),
			kind: AssetType::ImageSequence,
			old: Location::Sequence(sequence(root.join("v1"))),
			picked: vec![frames.path(11)],
			others: Vec::new(),
		};
		let old = ImageSequence {
			first: 1,
			last: 12,
			..sequence(root.join("v1"))
		};
		let request = Replacement {
			old: Location::Sequence(old),
			..request
		};
		let replaced = replace(&request).unwrap();
		let sequence = replaced[0].1.sequence.as_ref().unwrap();
		assert_eq!(sequence.padding, 1);
		assert!(sequence.missing.is_empty());
		assert_eq!(replaced[0].1.path, frames.path(1));
	}

	#[test]
	fn moves_are_told_by_the_changed_root() {
		assert_eq!(
			moved_root(Path::new("/mnt/a/shots/010"), Path::new("/media/b/shots/010")),
			Some((PathBuf::from("/mnt/a"), PathBuf::from("/media/b")))
		);
		assert_eq!(moved_root(Path::new("/a/b"), Path::new("/a/b")), None);
		let moved = moved_location(
			&Location::File("/mnt/a/shots/020/plate.png".into()),
			Path::new("/mnt/a"),
			Path::new("/media/b"),
		);
		assert!(matches!(moved, Some(Location::File(path)) if path == Path::new("/media/b/shots/020/plate.png")));
		assert!(
			moved_location(
				&Location::File("/elsewhere/x.png".into()),
				Path::new("/mnt/a"),
				Path::new("/b")
			)
			.is_none()
		);
	}
}
