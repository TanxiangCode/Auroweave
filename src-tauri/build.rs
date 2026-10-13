fn main() {
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rerun-if-changed=src/system/macos_tray.m");
        // 不设时 cc 沿用 Xcode SDK 的默认部署目标（本机为 10.13），
        // 于是 10.15 才引入的 API 全部报可用性警告。10.15 也是 Tauri 2 的运行下限。
        std::env::set_var("MACOSX_DEPLOYMENT_TARGET", "10.15");
        cc::Build::new()
            .file("src/system/macos_tray.m")
            .compile("macos_tray");

    }
    tauri_build::build()
}

