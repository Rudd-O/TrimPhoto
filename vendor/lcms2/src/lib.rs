//! Vendored minimal Rust bindings for the Little CMS 2 C library.
//!
//! SPEC §11 exception: the crates.io lcms bindings are not packaged for
//! Fedora, and TrimPhoto needs real colour management (ICC profiles:
//! primaries + transfer functions) for wide-gamut sources, so this project
//! vendors its own thin FFI layer over the *system* lcms2 (MIT-style
//! licence, dynamically linked). Only the surface TrimPhoto uses is bound:
//! profile open/create/save/read-tag, transforms, and tone-curve
//! construction.
//!
//! Thread-safety: lcms2 is thread-safe for transform execution; profiles and
//! transforms are immutable after creation, so the safe wrappers below are
//! declared `Send + Sync` (documented per type).

// The vendored surface deliberately mirrors the C API's naming (cms*, X/Y/Z
// fields) so signatures stay recognisable against lcms2.h.
#![allow(non_camel_case_types, non_snake_case)]

use std::ffi::c_void;

pub type cmsUInt32Number = u32;
pub type cmsFloat64Number = f64;
pub type cmsBool = std::os::raw::c_int;

/// Opaque lcms tone-curve handle (never inspected from Rust). The
/// non-zero-sized private field makes it FFI-safe as an opaque type.
#[repr(C)]
pub struct cmsToneCurve {
    _private: std::ffi::c_void,
}

pub const TRUE: cmsBool = 1;

// Format constants, computed from the lcms2.h shift macros so they stay
// readable: FLOAT_SH(1)<<22 | COLORSPACE_SH(PT)<<16 | CHANNELS_SH(3)<<3 | BYTES_SH(n).
pub const TYPE_RGB_8: cmsUInt32Number = (4 << 16) | (3 << 3) | 1;
pub const TYPE_RGB_16: cmsUInt32Number = (4 << 16) | (3 << 3) | 2;

pub const INTENT_PERCEPTUAL: cmsUInt32Number = 0;
pub const INTENT_ABSOLUTE_COLORIMETRIC: cmsUInt32Number = 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct cmsCIExyY {
    pub x: cmsFloat64Number,
    pub y: cmsFloat64Number,
    pub Y: cmsFloat64Number,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct cmsCIEXYZ {
    pub X: cmsFloat64Number,
    pub Y: cmsFloat64Number,
    pub Z: cmsFloat64Number,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct cmsCIExyYTRIPLE {
    pub Red: cmsCIExyY,
    pub Green: cmsCIExyY,
    pub Blue: cmsCIExyY,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct cmsToneCurvePtrs {
    pub red: *const cmsToneCurve,
    pub green: *const cmsToneCurve,
    pub blue: *const cmsToneCurve,
}

// Tag signatures as 4cc packed big-endian ('rXYZ', 'gXYZ', 'bXYZ', 'wtpt').
pub const TAG_RXYZ: cmsUInt32Number = 0x7258595A;
pub const TAG_GXYZ: cmsUInt32Number = 0x6758595A;
pub const TAG_BXYZ: cmsUInt32Number = 0x6258595A;
pub const TAG_WTPT: cmsUInt32Number = 0x77747074;

#[link(name = "lcms2")]
extern "C" {
    pub fn cmsOpenProfileFromMem(MemPtr: *const c_void, dwSize: cmsUInt32Number) -> *mut c_void;
    pub fn cmsCloseProfile(hProfile: *mut c_void);
    pub fn cmsSaveProfileToMem(
        hProfile: *mut c_void,
        MemPtr: *mut c_void,
        BytesNeeded: *mut cmsUInt32Number,
    ) -> cmsBool;
    pub fn cmsCreateRGBProfile(
        WhitePoint: *const cmsCIExyY,
        Primaries: *const cmsCIExyYTRIPLE,
        TransferFunction: *const cmsToneCurvePtrs,
    ) -> *mut c_void;
    pub fn cmsBuildGamma(ContextID: *mut c_void, Gamma: cmsFloat64Number) -> *mut cmsToneCurve;
    pub fn cmsBuildTabulatedToneCurveFloat(
        ContextID: *mut c_void,
        nEntries: cmsUInt32Number,
        values: *const f32,
    ) -> *mut cmsToneCurve;
    pub fn cmsGetColorSpace(hProfile: *mut c_void) -> cmsUInt32Number;
    pub fn cmsReadTag(hProfile: *mut c_void, sig: cmsUInt32Number) -> *mut c_void;
    pub fn cmsXYZ2xyY(Dest: *mut cmsCIExyY, Source: *const cmsCIEXYZ);
    pub fn cmsCreateTransform(
        Input: *mut c_void,
        InputFormat: cmsUInt32Number,
        Output: *mut c_void,
        OutputFormat: cmsUInt32Number,
        Intent: cmsUInt32Number,
        Flags: cmsUInt32Number,
    ) -> *mut c_void;
    pub fn cmsDeleteTransform(hTransform: *mut c_void);
    pub fn cmsDoTransform(
        hTransform: *mut c_void,
        Input: *const c_void,
        Output: *mut c_void,
        Stride: cmsUInt32Number,
    );
    fn cmsFreeToneCurve(t: *mut cmsToneCurve);
}

/// An opened or created ICC profile. Immutable after construction; lcms2 is
/// thread-safe for use of profiles, hence `Send + Sync`.
pub struct Profile(*mut c_void);
unsafe impl Send for Profile {}
unsafe impl Sync for Profile {}

impl Profile {
    /// Open a profile from its ICC bytes. Returns `None` on malformed input.
    pub fn from_memory(bytes: &[u8]) -> Option<Profile> {
        let p = unsafe {
            cmsOpenProfileFromMem(bytes.as_ptr() as *const c_void, bytes.len() as cmsUInt32Number)
        };
        if p.is_null() {
            None
        } else {
            Some(Profile(p))
        }
    }

    /// Build a profile from primaries, white point and per-channel tone
    /// curves. lcms2 takes ownership of the curves, so hand them over with
    /// `std::mem::forget` on the Rust side.
    pub fn rgb(
        white: &cmsCIExyY,
        primaries: &cmsCIExyYTRIPLE,
        curves: &cmsToneCurvePtrs,
    ) -> Option<Profile> {
        let p = unsafe {
            cmsCreateRGBProfile(
                white as *const cmsCIExyY,
                primaries as *const cmsCIExyYTRIPLE,
                curves as *const cmsToneCurvePtrs,
            )
        };
        if p.is_null() {
            None
        } else {
            Some(Profile(p))
        }
    }

    /// Serialise the profile to memory (tests and the encoder's round-trips).
    pub fn save_to_memory(&self) -> Vec<u8> {
        let mut needed: cmsUInt32Number = 0;
        unsafe { cmsSaveProfileToMem(self.0, std::ptr::null_mut(), &mut needed) };
        if needed == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = unsafe {
            cmsSaveProfileToMem(self.0, buf.as_mut_ptr() as *mut c_void, &mut needed)
        };
        if ok == TRUE {
            buf.truncate(needed as usize);
            buf
        } else {
            Vec::new()
        }
    }

    /// The physical colour space signature (e.g. `RGB ` for RGB profiles).
    pub fn color_space(&self) -> cmsUInt32Number {
        unsafe { cmsGetColorSpace(self.0) }
    }

    pub fn as_raw(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        unsafe { cmsCloseProfile(self.0) };
    }
}

/// Read a colorant / white-point tag from a profile as `cmsCIEXYZ`.
pub fn read_xyz(profile: &Profile, sig: cmsUInt32Number) -> Option<cmsCIEXYZ> {
    let p = unsafe { cmsReadTag(profile.as_raw(), sig) };
    if p.is_null() {
        None
    } else {
        Some(unsafe { *(p as *const cmsCIEXYZ) })
    }
}

/// A lcms transform between two profiles / formats. Immutable after creation;
/// lcms2 executes transforms thread-safely, hence `Send + Sync`.
///
/// Every `run_*` helper treats the whole buffer as one stride of `pixels`
/// pixels, which is what lcms2's stride semantics allow for a single call.
pub struct Transform(*mut c_void);
unsafe impl Send for Transform {}
unsafe impl Sync for Transform {}

impl Transform {
    pub fn new(
        input: &Profile,
        input_format: cmsUInt32Number,
        output: &Profile,
        output_format: cmsUInt32Number,
        intent: cmsUInt32Number,
    ) -> Option<Transform> {
        let t = unsafe {
            cmsCreateTransform(
                input.as_raw(),
                input_format,
                output.as_raw(),
                output_format,
                intent,
                0,
            )
        };
        if t.is_null() {
            None
        } else {
            Some(Transform(t))
        }
    }

    fn run_raw(&self, input: *const c_void, output: *mut c_void, pixels: u32) {
        unsafe { cmsDoTransform(self.0, input, output, pixels) };
    }

    /// Packed 8-bit RGB in, packed 16-bit RGB out.
    pub fn run_rgb8_to_rgb16(&self, input: &[u8], output: &mut [u16], pixels: u32) {
        debug_assert_eq!(input.len(), pixels as usize * 3);
        debug_assert_eq!(output.len(), pixels as usize * 3);
        self.run_raw(
            input.as_ptr() as *const c_void,
            output.as_mut_ptr() as *mut c_void,
            pixels,
        );
    }

    /// Packed 16-bit RGB in, packed 16-bit RGB out.
    pub fn run_rgb16_to_rgb16(&self, input: &[u16], output: &mut [u16], pixels: u32) {
        debug_assert_eq!(input.len(), pixels as usize * 3);
        debug_assert_eq!(output.len(), pixels as usize * 3);
        self.run_raw(
            input.as_ptr() as *const c_void,
            output.as_mut_ptr() as *mut c_void,
            pixels,
        );
    }

    /// Packed 16-bit RGB in, packed 8-bit RGB out.
    pub fn run_rgb16_to_rgb8(&self, input: &[u16], output: &mut [u8], pixels: u32) {
        debug_assert_eq!(input.len(), pixels as usize * 3);
        debug_assert_eq!(output.len(), pixels as usize * 3);
        self.run_raw(
            input.as_ptr() as *const c_void,
            output.as_mut_ptr() as *mut c_void,
            pixels,
        );
    }

    /// Packed 8-bit RGB in, packed 8-bit RGB out.
    pub fn run_rgb8_to_rgb8(&self, input: &[u8], output: &mut [u8], pixels: u32) {
        debug_assert_eq!(input.len(), pixels as usize * 3);
        debug_assert_eq!(output.len(), pixels as usize * 3);
        self.run_raw(
            input.as_ptr() as *const c_void,
            output.as_mut_ptr() as *mut c_void,
            pixels,
        );
    }
}

impl Drop for Transform {
    fn drop(&mut self) {
        unsafe { cmsDeleteTransform(self.0) };
    }
}

/// A tone curve handle.
pub struct ToneCurve(*mut cmsToneCurve);

impl ToneCurve {
    /// Gamma `g` transfer curve on the default lcms context (`NULL`).
    pub fn gamma(g: cmsFloat64Number) -> Option<ToneCurve> {
        let c = unsafe { cmsBuildGamma(std::ptr::null_mut(), g) };
        if c.is_null() {
            None
        } else {
            Some(ToneCurve(c))
        }
    }

    /// A tabulated float tone curve from `values` (a uniform grid).
    pub fn tabulated(values: &[f32]) -> Option<ToneCurve> {
        let c = unsafe {
            cmsBuildTabulatedToneCurveFloat(
                std::ptr::null_mut(),
                values.len() as cmsUInt32Number,
                values.as_ptr(),
            )
        };
        if c.is_null() {
            None
        } else {
            Some(ToneCurve(c))
        }
    }

    pub fn as_raw(&self) -> *const cmsToneCurve {
        self.0
    }
}

impl Drop for ToneCurve {
    fn drop(&mut self) {
        unsafe { cmsFreeToneCurve(self.0) };
    }
}