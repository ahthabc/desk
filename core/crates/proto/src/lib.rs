//! 由 `proto/` 生成的消息类型。
//!
//! 其他 crate 通过 `desk_proto::prost` 使用 prost，不要单独依赖它，
//! 这样整个 workspace 只有一个 prost 版本。

pub use prost;

/// `desk.v1` 包里的全部消息和枚举。
pub mod v1 {
    include!(concat!(env!("OUT_DIR"), "/desk.v1.rs"));
}
