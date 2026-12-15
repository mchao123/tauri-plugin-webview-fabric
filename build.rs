fn main() {
    println!("cargo:rustc-check-cfg=cfg(fabric_texture)");
    println!("cargo:rerun-if-changed=src/texture.cpp");
    println!("cargo:rerun-if-changed=src/texture_abi.h");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let mut build = cc::Build::new();
        build
            .cpp(true)
            .flag("/std:c++20")
            .flag("/EHsc")
            .file("src/texture.cpp");
        match build.try_compile("fabric_texture") {
            Ok(()) => {
                println!("cargo:rustc-cfg=fabric_texture");
                for lib in ["windowsapp", "d3d11", "dxgi", "user32"] {
                    println!("cargo:rustc-link-lib={lib}");
                }
            }
            Err(error) => {
                println!("cargo:warning=Texture backend unavailable, using JPEG: {error}")
            }
        }
    }
    tauri_plugin::Builder::new(&[
        "acquire_page",
        "release_page",
        "dispatch_script",
        "init_script",
        "create_page",
        "clear_custom_profile",
        "clear_profile_cookies",
        "list_cookies",
        "get_cookie",
        "set_cookie",
        "delete_cookie",
        "get_page",
        "list_pages",
        "mount_page",
        "unmount_page",
        "close_page",
        "navigate_page",
        "get_history",
        "clear_history",
        "control_page",
        "screenshot",
        "manage_native",
        "clear_browsing_data",
        "apply_presentation",
        "capture_frame",
        "forward_mouse",
        "forward_keyboard",
        "subscribe",
        "set_hooks",
        "resolve_hook",
    ])
    .build();
}
