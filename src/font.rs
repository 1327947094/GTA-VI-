//! Loads the bundled Noto Sans SC variable font through a DirectWrite custom
//! font collection. No font is installed into Windows and no registry key is
//! touched; the font exists only inside this process.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows::core::{implement, Error, Ref, Result as WinResult, BOOL, HSTRING, PCWSTR};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFontCollection, IDWriteFontCollectionLoader, IDWriteFontCollectionLoader_Impl,
    IDWriteFontFile, IDWriteFontFileEnumerator, IDWriteFontFileEnumerator_Impl,
};

#[implement(IDWriteFontCollectionLoader)]
struct PathCollectionLoader {
    paths: Vec<PathBuf>,
}

impl IDWriteFontCollectionLoader_Impl for PathCollectionLoader_Impl {
    fn CreateEnumeratorFromKey(
        &self,
        factory: Ref<IDWriteFactory>,
        _collectionkey: *const c_void,
        _collectionkeysize: u32,
    ) -> WinResult<IDWriteFontFileEnumerator> {
        unsafe {
            let factory = factory.ok()?;
            let mut files: Vec<IDWriteFontFile> = Vec::new();
            for path in &self.paths {
                let w = HSTRING::from(path.to_string_lossy().as_ref());
                files.push(factory.CreateFontFileReference(PCWSTR(w.as_ptr()), None)?);
            }
            Ok(FontFileEnumerator { files, index: AtomicUsize::new(0) }.into())
        }
    }
}

#[implement(IDWriteFontFileEnumerator)]
struct FontFileEnumerator {
    files: Vec<IDWriteFontFile>,
    index: AtomicUsize,
}

impl IDWriteFontFileEnumerator_Impl for FontFileEnumerator_Impl {
    fn MoveNext(&self) -> WinResult<BOOL> {
        let i = self.index.load(Ordering::SeqCst);
        if i < self.files.len() {
            self.index.store(i + 1, Ordering::SeqCst);
            Ok(BOOL(1))
        } else {
            Ok(BOOL(0))
        }
    }

    fn GetCurrentFontFile(&self) -> WinResult<IDWriteFontFile> {
        let i = self.index.load(Ordering::SeqCst);
        if i == 0 || i > self.files.len() {
            return Err(Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
        Ok(self.files[i - 1].clone())
    }
}

/// Returns a collection holding `path`, or an error if the font cannot be read.
pub fn load_font_collection(factory: &IDWriteFactory, path: &PathBuf) -> WinResult<IDWriteFontCollection> {
    let loader: IDWriteFontCollectionLoader = PathCollectionLoader { paths: vec![path.clone()] }.into();
    let key = b"veyrasub-bundled-noto-sans-sc";
    unsafe {
        factory.RegisterFontCollectionLoader(&loader)?;
        let result = factory.CreateCustomFontCollection(&loader, key.as_ptr() as *const c_void, key.len() as u32);
        let _ = factory.UnregisterFontCollectionLoader(&loader);
        result
    }
}
