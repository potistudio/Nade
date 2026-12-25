//! 素材のファイルがディスク上で変わったのを見つける。
//!
//! 素材のフォルダを見張り（Subscription 用）、書き込まれたファイルを知らせる。
//! レンダラーは 1 フレームずつ書いていくので、書き込みが落ち着いてからまとめて届ける。
//! ネットワークドライブや別の OS が書いたファイルは通知が来ないことがあるため、
//! ウィンドウに戻ったときの見直しと Reload Footage が受け皿になる。
//! 見直し（[`rescan`]）は読んだファイルの変化と、連番のフォルダにあるフレームを調べる。

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use nade_core::{AssetId, ImageSequence};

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
			let mut watcher = match watcher {
				Ok(watcher) => watcher,
				Err(error) => {
					tracing::warn!("footage watch: cannot watch folders: {error}");
					return;
				}
			};
			for folder in &folders {
				if let Err(error) = watcher.watch(folder, RecursiveMode::NonRecursive) {
					tracing::warn!("footage watch: cannot watch {}: {error}", folder.display());
				}
			}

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
				if output
					.send(Message::FootageChanged(paths.into_iter().collect()))
					.await
					.is_err()
				{
					break;
				}
			}
			drop(watcher);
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
}

/// 見直すアセットの置き場所
#[derive(Debug, Clone)]
pub enum Location {
	/// 静止画・動画・音声のファイル
	File(PathBuf),
	Sequence(ImageSequence),
}

/// 見直した結果
#[derive(Debug, Clone, Default)]
pub struct Rescanned {
	/// 前に読んだファイルが変わった（そこから描いたフレームは古い）
	pub files_changed: bool,
	/// 調べた連番アセットごとの、今ディスクに無いフレーム（1 枚も無い連番は除く）
	pub sequences: Vec<(AssetId, Vec<[i64; 2]>)>,
	/// 調べたアセットごとの、素材がディスクに無いか
	pub offline: Vec<(AssetId, bool)>,
}

/// `scope` のファイルと、その中に入る `footage` の置き場所を調べ直す。
/// ディスクを読むので UI スレッドの外で呼ぶ
pub fn rescan(scope: &Rescan, footage: Vec<(AssetId, Location)>) -> Rescanned {
	let files_changed = match scope {
		Rescan::Paths(paths) => nade_media::refresh(paths.iter().map(PathBuf::as_path)),
		Rescan::Everything => nade_media::refresh_all(),
		Rescan::Reload => {
			nade_media::reload_all();
			true
		}
	};
	let mut found = Rescanned {
		files_changed,
		..Rescanned::default()
	};
	for (asset, location) in footage {
		match location {
			// ファイル 1 つなら調べるのは安いので毎回すべて
			Location::File(path) => found.offline.push((asset, !path.exists())),
			Location::Sequence(sequence) => {
				// 書き込みのあったフォルダの連番だけ
				let in_scope = match scope {
					Rescan::Paths(paths) => paths
						.iter()
						.any(|path| path.parent() == Some(sequence.directory.as_path())),
					Rescan::Everything | Rescan::Reload => true,
				};
				if !in_scope {
					continue;
				}
				match nade_media::frames_on_disk(&sequence) {
					Ok(frames) if frames.found => {
						found.sequences.push((asset, frames.missing));
						found.offline.push((asset, false));
					}
					Ok(_) => found.offline.push((asset, true)),
					Err(error) => {
						if error.kind() != std::io::ErrorKind::NotFound {
							tracing::warn!("footage: cannot list {}: {error}", sequence.directory.display());
						}
						found.offline.push((asset, true));
					}
				}
			}
		}
	}
	found
}
