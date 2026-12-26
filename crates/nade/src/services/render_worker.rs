use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use nade_core::FrameData;
use nade_renderer::{Compositor, Scene};
use std::thread::{self, JoinHandle};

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
///
/// 破棄するとスレッドの終わりを待つ。待たずにプロセスが終わると、スレッドが GPU の
/// 資源を片付けている最中にドライバーが外れて落ちる。
pub struct RenderWorker {
	/// 破棄が始まるまでは必ずある
	job_tx: Option<Sender<RenderJob>>,
	thread: Option<JoinHandle<()>>,
}

impl RenderWorker {
	pub fn start(render_tx: Sender<FrameData>) -> Self {
		let (job_tx, job_rx): (Sender<RenderJob>, Receiver<RenderJob>) = bounded(1);

		let thread = thread::Builder::new()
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

		Self {
			job_tx: Some(job_tx),
			thread: Some(thread),
		}
	}

	pub fn try_submit(&self, job: RenderJob) -> bool {
		let Some(job_tx) = &self.job_tx else { return false };
		match job_tx.try_send(job) {
			Ok(()) => true,
			Err(TrySendError::Full(_)) => false,
			Err(TrySendError::Disconnected(_)) => false,
		}
	}
}

impl Drop for RenderWorker {
	fn drop(&mut self) {
		// 送り手が消えると、スレッドは残りのジョブ（高々 1 件）を終えて抜ける
		self.job_tx = None;
		if let Some(thread) = self.thread.take() {
			let _ = thread.join();
		}
	}
}
