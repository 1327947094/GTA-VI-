//! macOS 字体层：用 CoreText 以进程级作用域注册随包字体，并给出按字号/字重
//! 创建 `CTFont` 的入口。
//!
//! Windows 版 overlay 用 DirectWrite 的 `Noto Sans SC` 字体族（内置字体）或
//! 系统回退（`Microsoft YaHei UI`）绘制字幕与歌词。macOS 上等价做法：
//! - `CTFontManagerRegisterFontsForURL(..., Process, ...)` 注册 `.ttf`（无需安装）；
//! - 从 `CTFontManagerCreateFontDescriptorsFromURL` 取该文件的字体描述符，
//!   并核对字体族名是否为 `Noto Sans SC`；
//! - `NotoSansSC-VF.ttf` 是可变字体，默认实例是 Thin（wght 100），所以每个字重
//!   都必须显式写入 `wght` 轴（400 / 600 / 700），否则文字会非常细；
//! - 文件缺失或注册失败时回退到 `PingFang SC`（再不行用系统 UI 字体）。

use std::ffi::c_void;
use std::path::Path;
use std::ptr;
use std::ptr::NonNull;

use objc2_core_foundation::{
    kCFTypeDictionaryKeyCallBacks, kCFTypeDictionaryValueCallBacks, CFDictionary, CFError, CFNumber, CFRetained,
    CFString, CFURL,
};
use objc2_core_text::{
    kCTFontFamilyNameAttribute, kCTFontVariationAttribute, CTFont, CTFontDescriptor,
    CTFontManagerCreateFontDescriptorsFromURL, CTFontManagerRegisterFontsForURL, CTFontManagerScope,
    CTFontSymbolicTraits, CTFontUIFontType,
};

use super::log_line;

/// 内置字体文件在 name 表里的字体族名。
pub const BUNDLED_FAMILY: &str = "Noto Sans SC";
/// 系统回退首选的中文字体族。
pub const FALLBACK_FAMILY: &str = "PingFang SC";

/// `kCTFontManagerErrorAlreadyRegistered`：字体已在本进程注册过，视为成功。
const ERROR_ALREADY_REGISTERED: isize = 105;
/// 可变字体 `wght` 轴的 OpenType 标签（'wght'）。
const WGHT_TAG: i32 = 0x7767_6874;
/// CoreText 的粗体 symbolic trait 位（kCTFontTraitBold）。
const TRAIT_BOLD: u32 = 1 << 1;

/// Windows `draw_caption` / `draw_music` 用到的三档字重。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// 常规（DWRITE_FONT_WEIGHT_NORMAL = 400）
    Normal,
    /// 半粗（DWRITE_FONT_WEIGHT_SEMI_BOLD = 600）：标签、标题
    SemiBold,
    /// 粗体（DWRITE_FONT_WEIGHT_BOLD = 700）：字幕主行、歌词
    Bold,
}

impl Weight {
    /// `wght` 轴取值（与原 Windows 端 DirectWrite 字重数值一致）。
    pub const fn wght(self) -> f64 {
        match self {
            Weight::Normal => 400.0,
            Weight::SemiBold => 600.0,
            Weight::Bold => 700.0,
        }
    }

    /// 非可变字体的近似：常规不变，半粗/粗体走 Bold symbolic trait。
    fn symbolic(self) -> Option<CTFontSymbolicTraits> {
        match self {
            Weight::Normal => None,
            Weight::SemiBold | Weight::Bold => Some(CTFontSymbolicTraits(TRAIT_BOLD)),
        }
    }

}

/// 进程级注册字体文件；已注册过（错误 105）也返回 true。重复调用幂等。
pub fn register_bundled_font(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(url) = CFURL::from_file_path(path) else {
        return false;
    };
    let mut error: *mut CFError = ptr::null_mut();
    let ok = unsafe { CTFontManagerRegisterFontsForURL(&url, CTFontManagerScope::Process, &mut error) };
    if ok {
        return true;
    }
    if error.is_null() {
        return false;
    }
    let error = unsafe { CFRetained::from_raw(NonNull::new_unchecked(error)) };
    error.code() == ERROR_ALREADY_REGISTERED
}

/// 取 URL 指向字体文件的第一个字体描述符。
fn descriptor_from_url(path: &Path) -> Option<CFRetained<CTFontDescriptor>> {
    let url = CFURL::from_file_path(path)?;
    let descriptors = unsafe { CTFontManagerCreateFontDescriptorsFromURL(&url) }?;
    if descriptors.count() <= 0 {
        return None;
    }
    let ptr = unsafe { descriptors.value_at_index(0) } as *mut CTFontDescriptor;
    let ptr = NonNull::new(ptr)?;
    Some(unsafe { CFRetained::from_raw(ptr) })
}

/// 用裸 `CFDictionary`（CFType 键值回调）拼一个属性字典。
fn raw_dictionary(keys: &[*const c_void], values: &[*const c_void]) -> Option<CFRetained<CFDictionary>> {
    debug_assert_eq!(keys.len(), values.len());
    let mut key_ptrs: Vec<*const c_void> = keys.to_vec();
    let mut value_ptrs: Vec<*const c_void> = values.to_vec();
    unsafe {
        CFDictionary::new(
            None,
            key_ptrs.as_mut_ptr(),
            value_ptrs.as_mut_ptr(),
            keys.len() as isize,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        )
    }
}

fn cf_ptr<T: objc2_core_foundation::Type>(value: &CFRetained<T>) -> *const c_void {
    CFRetained::as_ptr(value).as_ptr() as *const c_void
}

fn family_descriptor(family: &str) -> Option<CFRetained<CTFontDescriptor>> {
    let name = CFString::from_str(family);
    let key = unsafe { kCTFontFamilyNameAttribute } as *const CFString as *const c_void;
    let dict = raw_dictionary(&[key], &[cf_ptr(&name)])?;
    Some(unsafe { CTFontDescriptor::with_attributes(&dict) })
}

/// 用「字体族 + `kCTFontVariationAttribute` 里显式写 `wght` 轴」构造描述符。
/// 这是 CoreText 使用可变字体的标准方式：`NotoSansSC-VF.ttf` 的默认实例是
/// Thin（wght 100），不写轴的话文字会细得不可读。
fn variation_descriptor(family: &str, wght: f64) -> Option<CFRetained<CTFontDescriptor>> {
    let family_cf = CFString::from_str(family);
    let axis = CFNumber::new_i32(WGHT_TAG);
    let value = CFNumber::new_f64(wght);
    let axes = raw_dictionary(&[cf_ptr(&axis)], &[cf_ptr(&value)])?;
    let keys = [
        unsafe { kCTFontFamilyNameAttribute } as *const CFString as *const c_void,
        unsafe { kCTFontVariationAttribute } as *const CFString as *const c_void,
    ];
    let attrs = raw_dictionary(&keys, &[cf_ptr(&family_cf), cf_ptr(&axes)])?;
    Some(unsafe { CTFontDescriptor::with_attributes(&attrs) })
}

/// 该描述符实际解析出来的字体族是否等于 `family`（用于确认字重变体生效、
/// 以及系统回退字体是否可用）。
fn family_matches(descriptor: &CTFontDescriptor, family: &str) -> bool {
    let probe = unsafe { CTFont::with_font_descriptor(descriptor, 24.0, ptr::null()) };
    unsafe { probe.family_name() }.to_string() == family
}

/// 该字体描述符是否携带可变轴（`NotoSansSC-VF.ttf` 的 `wght` 轴）。
fn is_variable(descriptor: &CTFontDescriptor) -> bool {
    let probe = unsafe { CTFont::with_font_descriptor(descriptor, 24.0, ptr::null()) };
    match unsafe { probe.variation_axes() } {
        Some(axes) => axes.count() > 0,
        None => false,
    }
}

/// 已解析的字体信息来源：内置 `Noto Sans SC`（可变或静态）或系统回退。
#[derive(Clone)]
pub struct FontBook {
    family: String,
    bundled: bool,
    variable: bool,
    /// 基础描述符（未指定字号/字重）。系统回退时是 `PingFang SC` 或系统 UI 字体。
    descriptors: [CFRetained<CTFontDescriptor>; 3],
}

impl std::fmt::Debug for FontBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FontBook")
            .field("family", &self.family)
            .field("bundled", &self.bundled)
            .field("variable", &self.variable)
            .finish()
    }
}

impl FontBook {
    /// 解析 `font_path`：优先注册并使用内置字体；失败时回退系统字体。
    pub fn load(font_path: &Path) -> Self {
        if let Some(book) = Self::try_bundled(font_path) {
            return book;
        }
        if font_path.is_file() {
            log_line(&format!(
                "叠加层字体: 内置字体 {} 不可用，回退系统字体",
                font_path.display()
            ));
        }
        Self::system()
    }

    fn try_bundled(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        if !register_bundled_font(path) {
            return None;
        }
        let base = descriptor_from_url(path)?;
        let family = {
            let font = unsafe { CTFont::with_font_descriptor(&base, 24.0, ptr::null()) };
            unsafe { font.family_name() }.to_string()
        };
        if family != BUNDLED_FAMILY {
            log_line(&format!(
                "叠加层字体: {} 的字体族是 {family:?}，不是 {BUNDLED_FAMILY:?}，改用系统字体",
                path.display()
            ));
            return None;
        }
        let variable = is_variable(&base);
        let mut descriptors: [Option<CFRetained<CTFontDescriptor>>; 3] = [None, None, None];
        if variable {
            let axis = CFNumber::new_i32(WGHT_TAG);
            for (slot, weight) in [Weight::Normal, Weight::SemiBold, Weight::Bold].into_iter().enumerate() {
                // 首选：字体族 + variation 属性字典（CoreText 可变字体的标准写法）。
                let by_family = variation_descriptor(&family, weight.wght())
                    .filter(|candidate| family_matches(candidate, &family));
                let chosen = match by_family {
                    Some(candidate) => candidate,
                    None => {
                        // 次选：直接对文件描述符 CopyWithVariation。
                        let varied = unsafe { base.copy_with_variation(&axis, weight.wght()) };
                        if family_matches(&varied, &family) { varied } else { base.clone() }
                    }
                };
                descriptors[slot] = Some(chosen);
            }
        } else {
            descriptors[0] = Some(base.clone());
            let bold = CTFontSymbolicTraits(TRAIT_BOLD);
            let bold_desc = unsafe { base.copy_with_symbolic_traits(bold, bold) };
            descriptors[1] = Some(bold_desc.clone().unwrap_or_else(|| base.clone()));
            descriptors[2] = Some(bold_desc.unwrap_or_else(|| base.clone()));
        }
        Some(Self {
            family,
            bundled: true,
            variable,
            descriptors: [
                descriptors[0].take()?,
                descriptors[1].take()?,
                descriptors[2].take()?,
            ],
        })
    }

    fn system() -> Self {
        // 优先 PingFang SC（macOS 的简体中文字体）；描述符无效时退回系统 UI 字体。
        let candidates = family_descriptor(FALLBACK_FAMILY).and_then(|desc| {
            let font = unsafe { CTFont::with_font_descriptor(&desc, 24.0, ptr::null()) };
            let family = unsafe { font.family_name() }.to_string();
            (family == FALLBACK_FAMILY).then_some((family, desc))
        });
        let (family, base) = match candidates {
            Some(pair) => pair,
            None => {
                let font = unsafe {
                    CTFont::new_ui_font_for_language(CTFontUIFontType::System, 24.0, None)
                }
                .unwrap_or_else(|| unsafe {
                    CTFont::with_name(&CFString::from_str("Helvetica"), 24.0, ptr::null())
                });
                let family = unsafe { font.family_name() }.to_string();
                (family, unsafe { font.font_descriptor() })
            }
        };
        let variable = is_variable(&base);
        let mut descriptors: [Option<CFRetained<CTFontDescriptor>>; 3] = [None, None, None];
        if variable {
            let axis = CFNumber::new_i32(WGHT_TAG);
            for (slot, weight) in [Weight::Normal, Weight::SemiBold, Weight::Bold].into_iter().enumerate() {
                descriptors[slot] = Some(unsafe { base.copy_with_variation(&axis, weight.wght()) });
            }
        } else {
            descriptors[0] = Some(base.clone());
            for (slot, weight) in [(1usize, Weight::SemiBold), (2usize, Weight::Bold)] {
                descriptors[slot] = Some(match weight.symbolic() {
                    Some(bold) => unsafe { base.copy_with_symbolic_traits(bold, bold) }.unwrap_or_else(|| base.clone()),
                    None => base.clone(),
                });
            }
        }
        Self {
            family,
            bundled: false,
            variable,
            descriptors: [
                descriptors[0].take().expect("descriptor 0"),
                descriptors[1].take().expect("descriptor 1"),
                descriptors[2].take().expect("descriptor 2"),
            ],
        }
    }

    /// 状态栏/设置页显示的字体描述，与 Windows 的 `font_description()` 同构：
    /// `Noto Sans SC（内置字体）` / `PingFang SC（系统回退）`。
    pub fn description(&self) -> String {
        format!("{}（{}）", self.family, if self.bundled { "内置字体" } else { "系统回退" })
    }

    /// 按逻辑字号（points）与字重创建 `CTFont`。
    pub fn font(&self, size: f32, weight: Weight) -> CFRetained<CTFont> {
        let index = match weight {
            Weight::Normal => 0,
            Weight::SemiBold => 1,
            Weight::Bold => 2,
        };
        let size = if size.is_finite() { size.max(1.0) } else { 12.0 } as f64;
        unsafe { CTFont::with_font_descriptor(&self.descriptors[index], size, ptr::null()) }
    }
}
