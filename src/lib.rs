//! Local video editing and conversion without FFmpeg or GPL code.
//!
//! Start with [`encode::convert`], which turns most phone, camera and downloaded files into the
//! constant-rate H.264/AAC MP4 that the other functions expect.
pub mod audio;
mod compress;
pub use compress::compress;
pub mod decode;
pub mod encode;
mod matroska;
pub mod mp4;
mod publish;
pub mod studio;
pub mod subtitles;
pub mod thumbnail;
mod tonemap;
#[cfg(feature = "webm")]
pub mod webm;
