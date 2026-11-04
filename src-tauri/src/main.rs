// 在 Windows Release 构建下阻止控制台终端窗口弹出
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Auroweave — Rust 应用入口
/// 作者: TanXiang
///
/// 职责：初始化 Tauri Builder，注册所有 IPC 命令和插件
fn main() {
    auroweave_lib::run();
}
