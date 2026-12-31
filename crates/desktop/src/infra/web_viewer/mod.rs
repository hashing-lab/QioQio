//! Embedded Web Viewer backends (Linux/cross-platform CDP streaming & Static Reader fallback).

pub mod cdp_backend;
mod cdp_process;
pub mod cdp_protocol;
pub mod runtime;
pub mod static_reader;

pub use cdp_backend::CdpWebBackend;
pub use cdp_protocol::{decode_image_bytes_to_bgra, decode_image_bytes_to_bgra_and_png};
pub use runtime::{WebViewerCommand, WebViewerRuntime};
pub use static_reader::StaticReaderBackend;
