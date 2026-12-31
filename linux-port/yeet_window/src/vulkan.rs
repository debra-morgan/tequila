//! The `VkSurfaceKHR` of the window. From PengVIn, which makes its surfaces on the same two
//! extensions; written for a caller that loads Vulkan itself, as rust/yeet_vkdev does.

use std::ffi::CStr;

use ash::vk;
use ash::vk::Handle as _;

use crate::{NativeWindow, Window};

/// The instance extensions a surface may need, next to `VK_KHR_surface`: of these, the instance
/// is made with every one the loader offers, as the window may come later than the instance.
pub const SURFACE_EXTENSIONS: [&CStr; 2] = [vk::KHR_WAYLAND_SURFACE_NAME, vk::KHR_XCB_SURFACE_NAME];

impl Window {
    /// The one of [`SURFACE_EXTENSIONS`] this window's surface needs.
    pub fn surface_extension(&self) -> &'static CStr {
        match self.native() {
            NativeWindow::Wayland { .. } => vk::KHR_WAYLAND_SURFACE_NAME,
            NativeWindow::X11 { .. } => vk::KHR_XCB_SURFACE_NAME,
        }
    }

    /// # Safety
    /// `get` is the loader's `vkGetInstanceProcAddr`, `instance` a live instance made with
    /// `VK_KHR_surface` and [`Window::surface_extension`]. The surface is destroyed before the
    /// window is dropped.
    pub unsafe fn create_surface(
        &self,
        get: vk::PFN_vkGetInstanceProcAddr,
        instance: vk::Instance,
    ) -> Result<vk::SurfaceKHR, vk::Result> {
        /// The command `name` of the instance, as its type `F`.
        ///
        /// # Safety
        /// The caller's of `create_surface`; `F` is the command's type.
        unsafe fn command<F: Copy>(
            get: vk::PFN_vkGetInstanceProcAddr,
            instance: vk::Instance,
            name: &CStr,
        ) -> Result<F, vk::Result> {
            const { assert!(size_of::<F>() == size_of::<vk::PFN_vkVoidFunction>()) };
            // SAFETY: a live instance and a NUL-terminated name.
            let address = unsafe { get(instance, name.as_ptr()) };
            if address.is_none() {
                return Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT);
            }
            // SAFETY: a command pointer that is not null, of the type the caller names.
            Ok(unsafe { std::mem::transmute_copy::<vk::PFN_vkVoidFunction, F>(&address) })
        }

        let mut surface = vk::SurfaceKHR::null();
        let null = std::ptr::null();
        let result = match self.native() {
            NativeWindow::Wayland {
                display,
                surface: wl_surface,
            } => {
                let info = vk::WaylandSurfaceCreateInfoKHR {
                    display: display.cast(),
                    surface: wl_surface.cast(),
                    ..Default::default()
                };
                // SAFETY: the type of this command, and the caller's.
                let create = unsafe {
                    command::<vk::PFN_vkCreateWaylandSurfaceKHR>(
                        get,
                        instance,
                        c"vkCreateWaylandSurfaceKHR",
                    )
                }?;
                // SAFETY: the display and the surface live as long as the window.
                unsafe { create(instance, &info, null, &mut surface) }
            }
            NativeWindow::X11 { connection, window } => {
                let info = vk::XcbSurfaceCreateInfoKHR {
                    connection: connection.cast(),
                    window,
                    ..Default::default()
                };
                // SAFETY: the type of this command, and the caller's.
                let create = unsafe {
                    command::<vk::PFN_vkCreateXcbSurfaceKHR>(
                        get,
                        instance,
                        c"vkCreateXcbSurfaceKHR",
                    )
                }?;
                // SAFETY: the connection and the window live as long as the window here.
                unsafe { create(instance, &info, null, &mut surface) }
            }
        };
        if result != vk::Result::SUCCESS {
            return Err(result);
        }
        debug_assert!(!surface.is_null());
        Ok(surface)
    }
}
