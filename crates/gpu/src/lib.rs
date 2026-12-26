//! # GPU
//!
//! The GPU device frames are rendered on.
//!
//! The viewer draws with the device iced opened for the window. It hands
//! that device over with [`share`], so the preview renders on it and shows
//! its textures as they are, without reading them back. Work that waits for
//! its results (exports) opens a device of its own ([`GpuContext::open`]):
//! waiting on the shared one would hold up the window.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

/// A device and its queue. Clones refer to the same device.
#[derive(Debug, Clone)]
pub struct GpuContext {
	pub device: wgpu::Device,
	pub queue: wgpu::Queue,
	failed: Arc<AtomicBool>,
}

static SHARED: OnceLock<GpuContext> = OnceLock::new();

impl GpuContext {
	/// Takes over error reporting of `device`: an error is logged and marks
	/// the context as failed instead of ending the program.
	fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
		let failed = Arc::new(AtomicBool::new(false));
		let flag = Arc::clone(&failed);
		device.on_uncaptured_error(Arc::new(move |error: wgpu::Error| {
			flag.store(true, Ordering::Relaxed);
			tracing::error!("gpu: {error}");
		}));
		Self { device, queue, failed }
	}

	/// Opens a device of its own. `None` without a hardware GPU.
	pub fn open() -> Option<Self> {
		let adapter = hardware_adapter()?;
		let descriptor = wgpu::DeviceDescriptor {
			label: Some("Nade render device"),
			required_limits: wgpu::Limits::default(),
			..Default::default()
		};
		match pollster::block_on(adapter.request_device(&descriptor)) {
			Ok((device, queue)) => Some(Self::new(device, queue)),
			Err(error) => {
				tracing::warn!("gpu: cannot open {}: {error}", adapter.get_info().name);
				None
			}
		}
	}

	/// The window's device, once the viewer has shared it.
	pub fn shared() -> Option<Self> {
		SHARED.get().cloned()
	}

	/// Whether the device reported an error; what it draws cannot be trusted.
	pub fn has_failed(&self) -> bool {
		self.failed.load(Ordering::Relaxed)
	}
}

/// Hands over the window's device (the first one counts).
pub fn share(device: &wgpu::Device, queue: &wgpu::Queue) {
	SHARED.get_or_init(|| GpuContext::new(device.clone(), queue.clone()));
}

/// Whether there is a real GPU (software drivers lose to the CPU renderer).
pub fn has_hardware() -> bool {
	static FOUND: OnceLock<bool> = OnceLock::new();
	*FOUND.get_or_init(|| hardware_adapter().is_some())
}

fn hardware_adapter() -> Option<wgpu::Adapter> {
	// OpenGL is left out: opening EGL a second time next to the window's crashes.
	let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
		backends: wgpu::Backends::PRIMARY,
		..Default::default()
	});
	let options = wgpu::RequestAdapterOptions {
		power_preference: wgpu::PowerPreference::HighPerformance,
		..Default::default()
	};
	let adapter = pollster::block_on(instance.request_adapter(&options)).ok()?;
	(adapter.get_info().device_type != wgpu::DeviceType::Cpu).then_some(adapter)
}
