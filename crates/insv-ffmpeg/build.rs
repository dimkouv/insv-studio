//! Links the system FFmpeg libraries and generates bindings against their
//! headers, so the crate follows whatever FFmpeg version is installed.

use std::{env, path::PathBuf};

/// The libraries and their minimum versions. libva (VA-API 1.3: colour
/// properties for video processing) is used directly to scale frames on the
/// GPU; FFmpeg's VAAPI support needs it anyway.
const LIBS: [(&str, &str); 5] = [("libavcodec", "59"), ("libavformat", "59"), ("libavutil", "57"), ("libswresample", "4"), ("libva", "1.3")];

fn main() {
    println!("cargo:rerun-if-changed=wrapper.h");
    // macOS uses VideoToolbox / AudioToolbox; the crate is empty there.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        return;
    }
    let mut include = Vec::new();
    for (lib, min) in LIBS {
        let found = pkg_config::Config::new().atleast_version(min).probe(lib).unwrap_or_else(|e| {
            panic!("{lib} ≥ {min} not found ({e}); install FFmpeg's development files (Arch: ffmpeg, Debian/Ubuntu: libavcodec-dev libavformat-dev libavutil-dev libswresample-dev libva-dev)")
        });
        include.extend(found.include_paths);
    }
    let bindings = bindgen::Builder::default()
        .header("wrapper.h")
        .clang_args(include.iter().map(|p| format!("-I{}", p.display())))
        .allowlist_function("(av|avcodec|avformat|swr|av_hwdevice|av_hwframe|av_buffer)_.*")
        .allowlist_function(
            "va(CreateConfig|DestroyConfig|CreateContext|DestroyContext|CreateBuffer|DestroyBuffer|BeginPicture|RenderPicture|EndPicture)",
        )
        .allowlist_type("AV.*|VAProcPipelineParameterBuffer")
        .allowlist_var("(AV|FF)_.*|LIBAV.*|VA_(STATUS_SUCCESS|PROGRESSIVE|FILTER_SCALING_.*|SOURCE_RANGE_.*)")
        // Newtype enums: C may hand back values this build doesn't know.
        .default_enum_style(bindgen::EnumVariation::NewType { is_bitfield: false, is_global: false })
        .prepend_enum_name(false)
        .derive_default(true)
        .layout_tests(false)
        .generate_comments(false)
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()))
        .generate()
        .expect("generating FFmpeg bindings");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap()).join("bindings.rs");
    bindings.write_to_file(out).expect("writing FFmpeg bindings");
}
