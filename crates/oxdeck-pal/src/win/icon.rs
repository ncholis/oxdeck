use super::WinJobContainer;
use crate::{Icon, IconExtractor, PalError, Result, resolve_application};
use std::{path::Path, ptr};
use windows::{
    Win32::{
        Graphics::Imaging::{
            CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
            WICConvertBitmapSource,
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize,
        },
        UI::{
            Shell::ExtractIconExW,
            WindowsAndMessaging::{DestroyIcon, HICON},
        },
    },
    core::HSTRING,
};

pub(super) struct Apartment;
impl Apartment {
    pub fn enter() -> Result<Self> {
        // SAFETY: initialization is balanced by Drop on the same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: paired on this thread with one successful CoInitializeEx.
        unsafe { CoUninitialize() };
    }
}

struct NativeIcon(HICON);
impl Drop for NativeIcon {
    fn drop(&mut self) {
        // SAFETY: ExtractIconExW transfers ownership of this non-shared icon.
        if let Err(e) = unsafe { DestroyIcon(self.0) } {
            eprintln!("Cannot release icon: {e}");
        }
    }
}

impl IconExtractor for WinJobContainer {
    fn icon(path: &Path) -> Result<Icon> {
        let path = HSTRING::from(resolve_application(path)?.as_os_str());
        let _apartment = Apartment::enter()?;
        let mut handle = HICON::default();
        // SAFETY: path is terminated and the output holds exactly one large icon.
        if unsafe { ExtractIconExW(&path, 0, Some(&mut handle), None, 1) } != 1
            || handle.is_invalid()
        {
            return Err(PalError::Icon);
        }
        let icon = NativeIcon(handle);
        // SAFETY: COM is initialized and all interfaces and the HICON outlive their users.
        let source = unsafe {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let bitmap = factory.CreateBitmapFromHICON(icon.0)?;
            WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &bitmap)?
        };
        let (mut width, mut height) = (0, 0);
        // SAFETY: both output pointers are valid and distinct.
        unsafe { source.GetSize(&mut width, &mut height)? };
        if !(1..=1024).contains(&width) || !(1..=1024).contains(&height) {
            return Err(PalError::Icon);
        }
        let mut rgba = vec![0; (width * height * 4) as usize];
        // SAFETY: the full RGBA image fits the checked buffer and stride.
        unsafe { source.CopyPixels(ptr::null(), width * 4, &mut rgba)? };
        Ok(Icon {
            size: [width as usize, height as usize],
            rgba,
        })
    }
}
