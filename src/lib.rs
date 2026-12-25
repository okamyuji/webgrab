//! webgrab — LLM向けWeb情報取得ライブラリ（設計 docs/04-design.md v1.2）。

pub mod blockpage;
pub mod budget;
pub mod cli;
pub mod content_encoding;
pub mod convert;
pub mod decode;
pub mod error;
pub mod extract;
pub mod fetch;
pub mod links;
pub mod nesting;
pub mod netguard;
pub mod origin_headers;
pub mod output;
pub mod pipeline;
pub mod render;
pub mod renderproxy;
pub mod robots;
pub mod sitemap;
pub mod tokens;
