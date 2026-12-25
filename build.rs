//! Build script for VeyraSub.
//!
//! Packs `assets/icons/app.ico` into a standard Win32 binary resource file
//! (`.res`) at build time and hands it to the linker for the `veyrasub` GUI
//! binary only.  It replaces `rc.exe` / `embed-resource`: the resource compiler
//! toolchain is not available in this offline build environment, so the
//! `RESOURCEHEADER` stream that `rc.exe` would emit is written directly here.
//! `link.exe` does not read `.res` files directly (it reports LNK1136), so the
//! `.res` is then converted to a COFF object by `cvtres.exe`, which ships next
//! to `link.exe` in every MSVC toolchain; the object is what the linker gets.
//!
//! What gets embedded:
//!   * one `RT_ICON` (type 3) entry per image in `app.ico`, resource ids 1..=N;
//!   * one `RT_GROUP_ICON` (type 14) entry, resource id 1, pointing at them.
//!
//! `src/gui/icon.rs` loads the group icon by id 1 with `LoadImageW`; Windows
//! Explorer / the shell pick the same group for the executable's file icon.
//! `veyrasub-core` does not receive the resource (the directive is scoped with
//! `rustc-link-arg-bin`).
//!
//! `.res` layout used here (all little-endian, 32-bit aligned):
//!   RESOURCEHEADER (32 bytes)
//!     DWORD DataSize; DWORD HeaderSize (= 32); DWORD Type; DWORD Name;
//!     DWORD DataVersion; WORD MajorVersion; WORD MinorVersion;
//!     WORD Characteristics; WORD LanguageId; DWORD DataSize2 (= DataSize)
//!   <DataSize bytes of resource data, padded to a 4-byte boundary>
//!   ...
//!   empty RESOURCEHEADER (DataSize = 0, HeaderSize = 32, type/name = ordinal 0)
//!
//! An ordinal TYPE/NAME is stored as `0xFFFF | (id << 16)` (bytes `FF FF id id`).

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

/// RT_ICON: one icon image (DIB or PNG payload, exactly as stored in the ICO).
const RT_ICON: u32 = 3;
/// RT_GROUP_ICON: the directory that ties the icon images together.
const RT_GROUP_ICON: u32 = 14;
/// Resource id of the group icon (also the id `LoadImageW` asks for).
const APP_ICON_ID: u16 = 1;
/// Language id (en-US).  Windows' resource lookup is language-agnostic for
/// icon loading, so this does not affect any localized UI resources.
const LANG_ID: u16 = 0x0409;
/// Size of the RESOURCEHEADER we emit.
const HEADER_SIZE: u32 = 32;

struct IconImage {
    width: u32,
    height: u32,
    planes: u16,
    bit_count: u16,
    payload: Vec<u8>,
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        bytes[offset],
        bytes[offset + 1],
        bytes[offset + 2],
        bytes[offset + 3],
    ])
}

/// Parse the ICONDIR / ICONDIRENTRY table of a `.ico` file.
fn parse_ico(bytes: &[u8]) -> Vec<IconImage> {
    assert!(bytes.len() >= 6, "app.ico is truncated (no ICONDIR header)");
    let reserved = le16(bytes, 0);
    let kind = le16(bytes, 2);
    let count = le16(bytes, 4) as usize;
    assert_eq!(reserved, 0, "app.ico: bad reserved field");
    assert_eq!(kind, 1, "app.ico: not an icon file (idType != 1)");
    assert!(count > 0, "app.ico: contains no images");
    assert!(
        bytes.len() >= 6 + 16 * count,
        "app.ico: truncated ICONDIRENTRY table"
    );

    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let entry = &bytes[6 + 16 * index..6 + 16 * (index + 1)];
        let width = if entry[0] == 0 {
            256
        } else {
            u32::from(entry[0])
        };
        let height = if entry[1] == 0 {
            256
        } else {
            u32::from(entry[1])
        };
        let planes = le16(entry, 4);
        let bit_count = le16(entry, 6);
        let size = le32(entry, 8) as usize;
        let offset = le32(entry, 12) as usize;
        let end = offset
            .checked_add(size)
            .expect("app.ico: image offset overflow");
        assert!(
            size > 0 && end <= bytes.len(),
            "app.ico: image {index} ({width}x{height}) points outside the file"
        );
        images.push(IconImage {
            width,
            height,
            planes: if planes == 0 { 1 } else { planes },
            bit_count: if bit_count == 0 { 32 } else { bit_count },
            payload: bytes[offset..end].to_vec(),
        });
    }
    images
}

/// Encode an ordinal resource id/type as stored in a `.res` file.
fn ordinal(id: u32) -> u32 {
    0xFFFF | (id << 16)
}

/// Append one `RESOURCEHEADER` + payload (padded to 4 bytes) to `out`.
fn push_resource(out: &mut Vec<u8>, type_id: u32, name_id: u32, language: u16, data: &[u8]) {
    let data_size = u32::try_from(data.len()).expect("resource payload exceeds 4 GiB");
    out.extend_from_slice(&data_size.to_le_bytes()); // DataSize
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&ordinal(type_id).to_le_bytes()); // Type
    out.extend_from_slice(&ordinal(name_id).to_le_bytes()); // Name
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // MajorVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // MinorVersion
    out.extend_from_slice(&0u16.to_le_bytes()); // Characteristics
    out.extend_from_slice(&language.to_le_bytes()); // LanguageId
    out.extend_from_slice(&data_size.to_le_bytes()); // DataSize2 (duplicate)
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Append the empty `RESOURCEHEADER` that terminates a `.res` stream.
fn push_terminator(out: &mut Vec<u8>) {
    out.extend_from_slice(&0u32.to_le_bytes()); // DataSize
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&ordinal(0).to_le_bytes()); // Type: ordinal 0
    out.extend_from_slice(&ordinal(0).to_le_bytes()); // Name: ordinal 0
    out.resize(out.len() + HEADER_SIZE as usize - 16, 0);
}

/// Build the bytes of a `.res` file holding the icon images plus group icon.
fn build_res(images: &[IconImage]) -> Vec<u8> {
    assert!(
        images.len() < u16::MAX as usize,
        "app.ico: too many images for a GRPICONDIR"
    );

    let mut out = Vec::new();

    // RT_ICON entries: ids 1..=N, in ICO directory order.
    for (index, image) in images.iter().enumerate() {
        push_resource(
            &mut out,
            RT_ICON,
            u32::from(APP_ICON_ID) + index as u32,
            LANG_ID,
            &image.payload,
        );
    }

    // RT_GROUP_ICON: GRPICONDIR (6 bytes) + GRPICONDIRENTRY (14 bytes each).
    let mut group = Vec::with_capacity(6 + 14 * images.len());
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = icon
    group.extend_from_slice(&(images.len() as u16).to_le_bytes()); // idCount
    for (index, image) in images.iter().enumerate() {
        // bWidth / bHeight: 0 means 256 pixels.
        group.push(if image.width >= 256 {
            0
        } else {
            image.width as u8
        });
        group.push(if image.height >= 256 {
            0
        } else {
            image.height as u8
        });
        group.push(0); // bColorCount (0 = true colour / >= 8bpp)
        group.push(0); // bReserved
        group.extend_from_slice(&image.planes.to_le_bytes()); // wPlanes
        group.extend_from_slice(&image.bit_count.to_le_bytes()); // wBitCount
        group.extend_from_slice(&(image.payload.len() as u32).to_le_bytes()); // dwBytesInRes
        group.extend_from_slice(&(u16::from(APP_ICON_ID) + index as u16).to_le_bytes()); // nID
    }
    push_resource(
        &mut out,
        RT_GROUP_ICON,
        u32::from(APP_ICON_ID),
        LANG_ID,
        &group,
    );

    push_terminator(&mut out);
    out
}

/// Locate `cvtres.exe` from the MSVC toolchain.
///
/// `rustc` finds `link.exe` by itself, but a build script gets no path to it.
/// Try, in order: the `CVTRES` override, `PATH`, Visual Studio installations
/// reported by `vswhere.exe`, and the conventional install directories.
fn find_cvtres() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("CVTRES") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join("cvtres.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    let program_files_x86 = env::var_os("ProgramFiles(x86)").map(PathBuf::from);
    let program_files = env::var_os("ProgramFiles").map(PathBuf::from);
    let mut installs: Vec<PathBuf> = Vec::new();

    // vswhere is the canonical locator used by Visual Studio tooling.
    let mut vswhere_candidates = Vec::new();
    if let Some(root) = &program_files_x86 {
        vswhere_candidates.push(
            root.join("Microsoft Visual Studio")
                .join("Installer")
                .join("vswhere.exe"),
        );
    }
    if let Some(root) = &program_files {
        vswhere_candidates.push(
            root.join("Microsoft Visual Studio")
                .join("Installer")
                .join("vswhere.exe"),
        );
    }
    for vswhere in vswhere_candidates {
        if !vswhere.is_file() {
            continue;
        }
        let output = Command::new(&vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output();
        if let Ok(output) = output {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let line = line.trim();
                if !line.is_empty() {
                    installs.push(PathBuf::from(line));
                }
            }
        }
    }

    // Conventional install roots (covers vswhere being unavailable).
    for root in [program_files_x86.as_ref(), program_files.as_ref()]
        .into_iter()
        .flatten()
    {
        for year in ["2022", "2019", "2017"] {
            for edition in ["Community", "Professional", "Enterprise", "BuildTools"] {
                let dir = root
                    .join("Microsoft Visual Studio")
                    .join(year)
                    .join(edition);
                if dir.is_dir() {
                    installs.push(dir);
                }
            }
        }
    }

    // Newest MSVC toolset wins; any host/target pair of cvtres works because
    // the target machine is selected with /machine.
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    for install in installs {
        let tools_root = install.join("VC").join("Tools").join("MSVC");
        let Ok(versions) = fs::read_dir(&tools_root) else {
            continue;
        };
        for version in versions.flatten() {
            let key: Vec<u32> = version
                .file_name()
                .to_string_lossy()
                .split('.')
                .filter_map(|part| part.parse::<u32>().ok())
                .collect();
            'bins: for host in ["Hostx64", "Hostx86"] {
                for target in ["x64", "x86", "arm64"] {
                    let candidate = version
                        .path()
                        .join("bin")
                        .join(host)
                        .join(target)
                        .join("cvtres.exe");
                    if candidate.is_file() {
                        if best.as_ref().is_none_or(|(best_key, _)| key > *best_key) {
                            best = Some((key.clone(), candidate));
                        }
                        break 'bins;
                    }
                }
            }
        }
    }
    best.map(|(_, path)| path)
}

fn main() {
    // Re-run when the icon or this script changes; without these Cargo would
    // only watch the Rust sources and could reuse a stale resource.
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icons/app.ico");

    // Resources only exist in PE files; stay out of the way for other targets.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is not set"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR is not set"));
    let ico_path = manifest_dir.join("assets").join("icons").join("app.ico");
    let ico = fs::read(&ico_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", ico_path.display()));

    let images = parse_ico(&ico);
    let res = build_res(&images);

    let res_path = out_dir.join("veyrasub_icon.res");
    fs::write(&res_path, &res)
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", res_path.display()));

    // `link.exe` only accepts COFF objects, so turn the .res into one with the
    // MSVC resource-to-object converter (the same step `cvtres` performs when
    // rc.exe output is linked in a regular Visual Studio build).
    let cvtres = find_cvtres().unwrap_or_else(|| {
        panic!(
            "cvtres.exe was not found; install the MSVC build tools (it ships next to link.exe) \
             or point the CVTRES environment variable at it"
        )
    });
    let machine = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "X64",
        Ok("x86") => "X86",
        Ok("aarch64") => "ARM64",
        Ok(other) => panic!("unsupported Windows target architecture for resources: {other}"),
        Err(_) => "X64",
    };
    let obj_path = out_dir.join("veyrasub_icon.obj");
    let output = Command::new(&cvtres)
        .arg("/nologo")
        .arg(format!("/machine:{machine}"))
        .arg(format!("/out:{}", obj_path.display()))
        .arg(&res_path)
        .output()
        .unwrap_or_else(|err| panic!("failed to run {}: {err}", cvtres.display()));
    if !output.status.success() || !obj_path.is_file() {
        panic!(
            "cvtres failed to convert {} to COFF ({})\nstdout: {}\nstderr: {}",
            res_path.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // Scope the resource object to the GUI binary only; veyrasub-core stays
    // untouched.
    println!("cargo:rustc-link-arg-bin=veyrasub={}", obj_path.display());
    println!(
        "cargo:warning=veyrasub: embedded app icon {:?} ({} image(s), {} bytes .res, {} bytes .obj)",
        ico_path,
        images.len(),
        res.len(),
        fs::metadata(&obj_path).map(|meta| meta.len()).unwrap_or(0)
    );
}
