//! Decode one HEIC/HEIF still image through the installed libheif ABI.
//! Dimension and pixel budgets are enforced before uncompressed memory is requested.
use crate::{Result, invalid, photos::DecodedHeif};
use libloading::Library;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
};

type Handle = *mut c_void;
type Release = unsafe extern "C" fn(Handle);
#[repr(C)]
struct Status {
    code: c_int,
    _subcode: c_int,
    _message: *const c_char,
}
impl Status {
    fn check(self) -> Result<()> {
        if self.code == 0 {
            Ok(())
        } else {
            Err(invalid("HEIF 圖片解碼失敗。"))
        }
    }
}
struct Owned {
    ptr: Handle,
    release: Release,
}
impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { (self.release)(self.ptr) }
    }
}
impl Owned {
    fn new(ptr: Handle, release: Release) -> Result<Self> {
        if ptr.is_null() {
            return Err(invalid("HEIF 圖片解碼失敗。"));
        }
        Ok(Self { ptr, release })
    }
}
pub fn decode(bytes: &[u8], per_image: u64, total: u64, used: u64) -> Result<DecodedHeif> {
    let budget = per_image.min(total.saturating_sub(used));
    if budget == 0 {
        return Err(invalid("HEIF 圖片超過像素上限。"));
    }
    // Symbols are resolved before acquiring their associated handles. Each Owned drops before
    // the library and input buffer, and no returned Rust reference points into native memory.
    unsafe {
        let lib =
            Library::new("libheif.so.1").map_err(|_| invalid("無法載入 libheif 圖片解碼服務。"))?;
        macro_rules! api {
            ($symbol:ident,$ty:ty) => {
                *lib.get::<$ty>(concat!(stringify!($symbol), "\0").as_bytes())?
            };
        }
        let mime = api!(
            heif_get_file_mime_type,
            unsafe extern "C" fn(*const u8, c_int) -> *const c_char
        )(bytes.as_ptr(), bytes.len().try_into()?);
        if mime.is_null()
            || !matches!(
                CStr::from_ptr(mime).to_bytes(),
                b"image/heic" | b"image/heif"
            )
        {
            return Err(invalid("僅支援單張靜態 HEIC／HEIF 照片。"));
        }
        let free = api!(heif_context_free, Release);
        let ctx = Owned::new(
            api!(heif_context_alloc, unsafe extern "C" fn() -> Handle)(),
            free,
        )?;
        let max_dim = budget.isqrt() + 1;
        api!(
            heif_context_set_maximum_image_size_limit,
            unsafe extern "C" fn(Handle, c_int)
        )(ctx.ptr, max_dim.try_into()?);
        api!(
            heif_context_read_from_memory_without_copy,
            unsafe extern "C" fn(Handle, *const u8, usize, *const c_void) -> Status
        )(ctx.ptr, bytes.as_ptr(), bytes.len(), ptr::null())
        .check()?;
        let count = api!(
            heif_context_get_number_of_top_level_images,
            unsafe extern "C" fn(Handle) -> c_int
        )(ctx.ptr);
        if count != 1 {
            return Err(invalid("僅支援單張靜態 HEIC／HEIF 照片。"));
        }
        let release = api!(heif_image_handle_release, Release);
        let mut handle = ptr::null_mut();
        api!(
            heif_context_get_primary_image_handle,
            unsafe extern "C" fn(Handle, *mut Handle) -> Status
        )(ctx.ptr, &mut handle)
        .check()?;
        let handle = Owned::new(handle, release)?;
        let width: u32 = api!(
            heif_image_handle_get_width,
            unsafe extern "C" fn(Handle) -> c_int
        )(handle.ptr)
        .try_into()?;
        let height: u32 = api!(
            heif_image_handle_get_height,
            unsafe extern "C" fn(Handle) -> c_int
        )(handle.ptr)
        .try_into()?;
        let area = u64::from(width) * u64::from(height);
        if area == 0 || area > budget {
            return Err(invalid("HEIF 圖片超過像素上限。"));
        }
        let release = api!(heif_image_release, Release);
        let mut image = ptr::null_mut();
        // RGB=1, interleaved RGBA=11, interleaved channel=10 in libheif/heif_image.h.
        api!(
            heif_decode_image,
            unsafe extern "C" fn(Handle, *mut Handle, c_int, c_int, *const c_void) -> Status
        )(handle.ptr, &mut image, 1, 11, ptr::null())
        .check()?;
        let image = Owned::new(image, release)?;
        let w = api!(
            heif_image_get_width,
            unsafe extern "C" fn(Handle, c_int) -> c_int
        )(image.ptr, 10);
        let h = api!(
            heif_image_get_height,
            unsafe extern "C" fn(Handle, c_int) -> c_int
        )(image.ptr, 10);
        let mut stride = 0;
        let pixels = api!(
            heif_image_get_plane_readonly,
            unsafe extern "C" fn(Handle, c_int, *mut c_int) -> *const u8
        )(image.ptr, 10, &mut stride);
        let row_bytes = width as usize * 4;
        if w != width as i32
            || h != height as i32
            || pixels.is_null()
            || stride < 0
            || (stride as usize) < row_bytes
        {
            return Err(invalid("HEIF 圖片像素配置無效。"));
        }
        let mut rgba = Vec::with_capacity(row_bytes * height as usize);
        for row in 0..height as usize {
            rgba.extend_from_slice(std::slice::from_raw_parts(
                pixels.add(row * stride as usize),
                row_bytes,
            ));
        }
        // libheif applies container rotation/mirroring during heif_decode_image.
        Ok(DecodedHeif {
            width,
            height,
            orientation: 1,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the deployment's libheif runtime"]
    fn decodes_heic_with_the_native_library_and_enforces_batch_pixel_limits() {
        let bytes = include_bytes!("../tests/fixtures/photo-2x3.heic");
        let image = decode(bytes, 1_000_000, 1_000_000, 0).unwrap();
        assert_eq!((image.width, image.height, image.rgba.len()), (2, 3, 24));
        assert!(decode(bytes, 1000, 1000, 995).is_err());
    }
}
