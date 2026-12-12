//! 构建时由 `proto/` 生成 Rust 代码。
//! protoc 用 `protoc-bin-vendored` 自带的二进制，不依赖系统里安装的 protoc。

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 本文件在 core/crates/proto/，仓库根目录在上三级。
    let proto_root = "../../../proto";
    let files: Vec<String> = ["common", "ticket", "signal", "channel"]
        .iter()
        .map(|name| format!("{proto_root}/desk/v1/{name}.proto"))
        .collect();

    for file in &files {
        println!("cargo:rerun-if-changed={file}");
    }

    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    config.compile_protos(&files, &[proto_root])?;
    Ok(())
}
