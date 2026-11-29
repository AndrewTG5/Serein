//! GPU adapter selection and device configuration for the window surface.
//!
//! wgpu's `LowPower` hint ranks the integrated GPU above the discrete one on every platform,
//! but the display is usually wired to the discrete card. On Wayland that combination fails
//! outright: the compositor cannot import buffers from a GPU that drives no output, which
//! surfaces as `importing the supplied dmabufs failed` and then a panic inside `egui-wgpu`
//! (`The surface isn't supported by this adapter`). Rank presentable Vulkan adapters by device
//! capability so Serein never picks a device the window cannot use.

use eframe::wgpu;

/// Apply Vulkan-only rendering and memory hints while preserving eframe's device requirements.
pub fn setup() -> eframe::egui_wgpu::WgpuSetupCreateNew {
	let mut setup = eframe::egui_wgpu::WgpuSetupCreateNew::without_display_handle();
	setup.instance_descriptor.backends = wgpu::Backends::VULKAN;
	setup.native_adapter_selector = Some(std::sync::Arc::new(|adapters, surface| {
		select(adapters, surface)
	}));
	let device_descriptor = setup.device_descriptor;
	setup.device_descriptor = std::sync::Arc::new(move |adapter| {
		let mut descriptor = device_descriptor(adapter);
		configure_memory(&mut descriptor);
		descriptor
	});
	setup
}

fn configure_memory(descriptor: &mut wgpu::DeviceDescriptor<'_>) {
	// Smaller suballocation blocks, not a cap on texture sizes or total memory.
	descriptor.memory_hints = wgpu::MemoryHints::MemoryUsage;
}

/// Software rasterizers report themselves as either a CPU device or a well-known adapter name.
fn software(info: &wgpu::AdapterInfo) -> bool {
	const NAMES: [&str; 5] = [
		"microsoft basic render",
		"llvmpipe",
		"swiftshader",
		"software adapter",
		"software rasterizer",
	];
	info.device_type == wgpu::DeviceType::Cpu || {
		let name = info.name.to_ascii_lowercase();
		NAMES.iter().any(|known| name.contains(known))
	}
}

/// Sort key for an adapter; lower is better.
fn rank(info: &wgpu::AdapterInfo) -> (u8, u8) {
	let device = match info.device_type {
		wgpu::DeviceType::DiscreteGpu => 0,
		wgpu::DeviceType::IntegratedGpu => 1,
		wgpu::DeviceType::VirtualGpu => 2,
		wgpu::DeviceType::Other => 3,
		wgpu::DeviceType::Cpu => 4,
	};
	// Only after a real GPU: a software rasterizer is slower however it presents.
	(u8::from(software(info)), device)
}

/// Describes an adapter for settings and bug reports.
pub fn describe(info: &wgpu::AdapterInfo) -> String {
	format!("{} ({:?})", info.name, info.backend)
}

/// Picks the Vulkan adapter used for the window surface, or explains why none of them works.
fn select(
	adapters: &[wgpu::Adapter],
	surface: Option<&wgpu::Surface<'_>>,
) -> Result<wgpu::Adapter, String> {
	// An adapter without surface formats cannot configure the swapchain; egui would panic later.
	let mut usable: Vec<&wgpu::Adapter> = adapters
		.iter()
		.filter(|adapter| {
			surface.is_none_or(|surface| !surface.get_capabilities(adapter).formats.is_empty())
		})
		.collect();
	usable.sort_by_key(|adapter| rank(&adapter.get_info()));
	let Some(adapter) = usable.first() else {
		let available = adapters
			.iter()
			.map(|adapter| describe(&adapter.get_info()))
			.collect::<Vec<_>>()
			.join(", ");
		return Err(if available.is_empty() {
			"no Vulkan GPU adapter found; install a Vulkan graphics driver".to_owned()
		} else {
			format!("no Vulkan GPU adapter can draw this window; found {available}")
		});
	};
	let info = adapter.get_info();
	eprintln!("[Serein] GPU adapter: {}", describe(&info));
	if software(&info) {
		eprintln!(
			"[Serein] GPU adapter is a software Vulkan rasterizer; install the GPU's Vulkan driver"
		);
	}
	Ok((*adapter).clone())
}

#[cfg(test)]
mod tests {
	use super::*;

	fn info(device_type: wgpu::DeviceType, backend: wgpu::Backend) -> wgpu::AdapterInfo {
		wgpu::AdapterInfo::new(device_type, backend)
	}

	fn named(
		name: &str,
		device_type: wgpu::DeviceType,
		backend: wgpu::Backend,
	) -> wgpu::AdapterInfo {
		let mut info = info(device_type, backend);
		info.name = name.to_owned();
		info
	}

	#[test]
	fn vulkan_is_the_only_enabled_backend() {
		assert_eq!(
			wgpu::Instance::enabled_backend_features(),
			wgpu::Backends::VULKAN
		);
	}

	#[test]
	fn memory_policy_preserves_device_requirements() {
		let inherited = wgpu::DeviceDescriptor {
			label: Some("inherited device"),
			required_features: wgpu::Features::TEXTURE_COMPRESSION_BC,
			required_limits: wgpu::Limits {
				max_texture_dimension_2d: 8192,
				max_bind_groups: 3,
				..Default::default()
			},
			memory_hints: wgpu::MemoryHints::Manual {
				suballocated_device_memory_block_size: 16 * 1024 * 1024..48 * 1024 * 1024,
			},
			..Default::default()
		};
		let mut descriptor = inherited.clone();
		configure_memory(&mut descriptor);
		assert_eq!(descriptor.label, inherited.label);
		assert_eq!(descriptor.required_features, inherited.required_features);
		assert_eq!(descriptor.required_limits, inherited.required_limits);
		assert!(matches!(
			descriptor.memory_hints,
			wgpu::MemoryHints::MemoryUsage
		));
	}

	#[test]
	fn discrete_gpu_outranks_integrated_and_software() {
		let discrete = info(wgpu::DeviceType::DiscreteGpu, wgpu::Backend::Vulkan);
		let integrated = info(wgpu::DeviceType::IntegratedGpu, wgpu::Backend::Vulkan);
		let cpu = info(wgpu::DeviceType::Cpu, wgpu::Backend::Vulkan);
		let llvmpipe = named(
			"llvmpipe (LLVM 20.1.2, 256 bits)",
			wgpu::DeviceType::Other,
			wgpu::Backend::Vulkan,
		);
		let swiftshader = named(
			"SwiftShader Device",
			wgpu::DeviceType::VirtualGpu,
			wgpu::Backend::Vulkan,
		);
		assert!(rank(&discrete) < rank(&integrated));
		assert!(rank(&integrated) < rank(&cpu));
		assert!(rank(&integrated) < rank(&llvmpipe));
		assert!(rank(&integrated) < rank(&swiftshader));
		assert!(!software(&discrete) && !software(&integrated));
		assert!(software(&cpu) && software(&llvmpipe) && software(&swiftshader));
	}
}
