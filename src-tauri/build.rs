fn main() {
    tauri_build::build();

    // sherpa-onnx crate 会自动下载并链接预编译的静态库
    // 无需手动管理动态库，跨平台（macOS / Windows / Linux）开箱即用
}
