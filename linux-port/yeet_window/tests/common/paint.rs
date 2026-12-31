//! Fills the window with a colour through Vulkan, on a software device only: it never touches a
//! graphics card.

use std::ffi::CStr;

use ash::vk;
use yeet_window::SURFACE_EXTENSIONS;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub struct Painter {
    _entry: ash::Entry,
    instance: ash::Instance,
    surfaces: ash::khr::surface::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    swapchains: ash::khr::swapchain::Device,
    queue: vk::Queue,
    pool: vk::CommandPool,
    surface: vk::SurfaceKHR,
    swapchain: vk::SwapchainKHR,
    images: Vec<vk::Image>,
    pub extent: vk::Extent2D,
    pub device_name: String,
}

fn load() -> Result<ash::Entry> {
    // SAFETY: the system's Vulkan loader by its soname, never unloaded; the symbol is
    // vkGetInstanceProcAddr.
    unsafe {
        let library = libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_NOW);
        let get = match library.is_null() {
            true => std::ptr::null_mut(),
            false => libc::dlsym(library, c"vkGetInstanceProcAddr".as_ptr()),
        };
        if get.is_null() {
            return Err("no Vulkan loader".into());
        }
        let get_instance_proc_addr =
            std::mem::transmute::<*mut libc::c_void, vk::PFN_vkGetInstanceProcAddr>(get);
        Ok(ash::Entry::from_static_fn(ash::StaticFn {
            get_instance_proc_addr,
        }))
    }
}

impl Painter {
    /// `make` makes the surface. Goes before the window does.
    pub fn new(
        make: impl FnOnce(
            vk::PFN_vkGetInstanceProcAddr,
            vk::Instance,
        ) -> std::result::Result<vk::SurfaceKHR, vk::Result>,
    ) -> Result<Self> {
        let entry = load()?;
        // SAFETY: valid usage throughout: every handle is made here and lives in `Painter`.
        unsafe {
            let offered = entry.enumerate_instance_extension_properties(None)?;
            let offers = |name: &CStr| {
                offered
                    .iter()
                    .any(|e| e.extension_name_as_c_str() == Ok(name))
            };
            // As the port will: the instance does not know the window yet.
            let mut extensions = vec![vk::KHR_SURFACE_NAME.as_ptr()];
            extensions.extend(
                SURFACE_EXTENSIONS
                    .iter()
                    .filter(|e| offers(e))
                    .map(|e| e.as_ptr()),
            );
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            let info = vk::InstanceCreateInfo::default()
                .application_info(&app)
                .enabled_extension_names(&extensions);
            let instance = entry.create_instance(&info, None)?;
            let physical = instance
                .enumerate_physical_devices()?
                .into_iter()
                .find(|&p| {
                    instance.get_physical_device_properties(p).device_type
                        == vk::PhysicalDeviceType::CPU
                })
                .ok_or("no software Vulkan device (lavapipe); set VK_DRIVER_FILES to its file")?;
            let device_name = instance
                .get_physical_device_properties(physical)
                .device_name_as_c_str()?
                .to_string_lossy()
                .into_owned();

            let surface = make(entry.static_fn().get_instance_proc_addr, instance.handle())?;
            let surfaces = ash::khr::surface::Instance::new(&entry, &instance);
            assert!(surfaces.get_physical_device_surface_support(physical, 0, surface)?);

            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(0)
                .queue_priorities(&[1.0])];
            let extensions = [vk::KHR_SWAPCHAIN_NAME.as_ptr()];
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&extensions);
            let device = instance.create_device(physical, &info, None)?;
            let queue = device.get_device_queue(0, 0);
            let pool = device.create_command_pool(&vk::CommandPoolCreateInfo::default(), None)?;
            let swapchains = ash::khr::swapchain::Device::new(&instance, &device);
            Ok(Self {
                _entry: entry,
                instance,
                surfaces,
                physical,
                device,
                swapchains,
                queue,
                pool,
                surface,
                swapchain: vk::SwapchainKHR::null(),
                images: Vec::new(),
                extent: vk::Extent2D::default(),
                device_name,
            })
        }
    }

    /// The extent as rust/yeet_vkdev/src/present.rs picks it.
    fn make_swapchain(&mut self, (width, height): (u32, u32)) -> Result<()> {
        // SAFETY: as in `new`; the old swap chain is not in use after the wait.
        unsafe {
            self.device.device_wait_idle()?;
            let caps = self
                .surfaces
                .get_physical_device_surface_capabilities(self.physical, self.surface)?;
            self.extent = match caps.current_extent.width {
                u32::MAX => vk::Extent2D { width, height },
                _ => caps.current_extent,
            };
            let format = self
                .surfaces
                .get_physical_device_surface_formats(self.physical, self.surface)?
                .into_iter()
                .find(|f| f.format == vk::Format::B8G8R8A8_UNORM)
                .ok_or("no B8G8R8A8_UNORM")?;
            let old = self.swapchain;
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count(caps.min_image_count.max(3))
                .image_format(format.format)
                .image_color_space(format.color_space)
                .image_extent(self.extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::TRANSFER_DST)
                .pre_transform(caps.current_transform)
                .composite_alpha(vk::CompositeAlphaFlagsKHR::OPAQUE)
                // Never waits for the compositor, which draws nothing for a hidden window.
                .present_mode(vk::PresentModeKHR::MAILBOX)
                .clipped(true)
                .old_swapchain(old);
            self.swapchain = self.swapchains.create_swapchain(&info, None)?;
            self.swapchains.destroy_swapchain(old, None);
            self.images = self.swapchains.get_swapchain_images(self.swapchain)?;
        }
        Ok(())
    }

    /// Presents one frame of `colour` at `size`.
    pub fn frame(&mut self, size: (u32, u32), colour: [f32; 4]) -> Result<()> {
        for _ in 0..5 {
            if self.images.is_empty() || (self.extent.width, self.extent.height) != size {
                self.make_swapchain(size)?;
            }
            match self.present(colour) {
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => self.images.clear(),
                other => return Ok(other?),
            }
        }
        Err("the swap chain stays out of date".into())
    }

    fn present(&mut self, colour: [f32; 4]) -> std::result::Result<(), vk::Result> {
        let d = &self.device;
        // SAFETY: as in `new`; every wait is over before a handle is used again.
        unsafe {
            let fence = d.create_fence(&vk::FenceCreateInfo::default(), None)?;
            let acquired = self.swapchains.acquire_next_image(
                self.swapchain,
                5_000_000_000,
                vk::Semaphore::null(),
                fence,
            );
            let index = match acquired {
                Ok((index, _)) => index,
                Err(e) => {
                    d.destroy_fence(fence, None);
                    return Err(e);
                }
            };
            d.wait_for_fences(&[fence], true, u64::MAX)?;
            d.destroy_fence(fence, None);
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            let commands = d.allocate_command_buffers(&info)?;
            let cmd = commands[0];
            let once = vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT;
            d.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default().flags(once))?;
            let range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let to = |from, to, source, target| {
                let barrier = vk::ImageMemoryBarrier::default()
                    .old_layout(from)
                    .new_layout(to)
                    .src_access_mask(source)
                    .dst_access_mask(target)
                    .image(self.images[index as usize])
                    .subresource_range(range);
                let all = vk::PipelineStageFlags::ALL_COMMANDS;
                let none = vk::DependencyFlags::empty();
                d.cmd_pipeline_barrier(cmd, all, all, none, &[], &[], &[barrier]);
            };
            let (none, write) = (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE);
            let written = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
            to(vk::ImageLayout::UNDEFINED, written, none, write);
            let image = self.images[index as usize];
            let value = vk::ClearColorValue { float32: colour };
            d.cmd_clear_color_image(cmd, image, written, &value, &[range]);
            to(written, vk::ImageLayout::PRESENT_SRC_KHR, write, none);
            d.end_command_buffer(cmd)?;
            let submit = vk::SubmitInfo::default().command_buffers(&commands);
            d.queue_submit(self.queue, &[submit], vk::Fence::null())?;
            d.queue_wait_idle(self.queue)?;
            let (chains, indices) = ([self.swapchain], [index]);
            let info = vk::PresentInfoKHR::default()
                .swapchains(&chains)
                .image_indices(&indices);
            let presented = self.swapchains.queue_present(self.queue, &info);
            d.queue_wait_idle(self.queue)?;
            d.free_command_buffers(self.pool, &commands);
            presented.map(|_| ())
        }
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        // SAFETY: every handle is ours and idle.
        unsafe {
            let _ = self.device.device_wait_idle();
            self.swapchains.destroy_swapchain(self.swapchain, None);
            self.surfaces.destroy_surface(self.surface, None);
            self.device.destroy_command_pool(self.pool, None);
            self.device.destroy_device(None);
            self.instance.destroy_instance(None);
        }
    }
}
