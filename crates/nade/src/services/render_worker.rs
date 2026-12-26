use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use nade_core::FrameData;
use nade_renderer::{Compositor, Scene};
use std::thread;

/// 1フレーム分のレンダリング要求
pub struct RenderJob {
	pub scene: Scene,
}

/// 常駐レンダリングワーカー
///
/// フレームごとに `thread::spawn` する代わりに、専用スレッドがジョブを処理する。
/// チャンネル容量 1 なので、処理中に届いた最新フレームだけを 1 件キューできる。
/// ウィンドウの GPU デバイスで描く（GPU が無いか `NADE_CPU` があれば CPU）。
/// デコード済みフッテージ（動画デコーダ・静止画）はスレッド内で使い回す。
pub struct RenderWorker {
	job_tx: Sender<RenderJob>,
}

impl RenderWorker {
	pub fn start(render_tx: Sender<FrameData>) -> Self {
		let (job_tx, job_rx): (Sender<RenderJob>, Receiver<RenderJob>) = bounded(1);

		thread::Builder::new()
			.name("nade-render".into())
			.spawn(move || {
				let mut compositor = Compositor::on_cpu();
				let mut gpu_tried = std::env::var_os("NADE_CPU").is_some() || !nade_gpu::has_hardware();
				while let Ok(job) = job_rx.recv() {
					// ビューアが最初に描くまではウィンドウのデバイスが無い
					if !gpu_tried && let Some(context) = nade_gpu::GpuContext::shared() {
						compositor.use_gpu(context);
						gpu_tried = true;
						tracing::info!("rendering the preview on the GPU");
					}
					if render_tx.send(compositor.render_frame(&job.scene)).is_err() {
						break;
					}
				}
			})
			.expect("failed to spawn render worker");

		Self { job_tx }
	}

	pub fn try_submit(&self, job: RenderJob) -> bool {
		match self.job_tx.try_send(job) {
			Ok(()) => true,
			Err(TrySendError::Full(_)) => false,
			Err(TrySendError::Disconnected(_)) => false,
		}
	}
}
