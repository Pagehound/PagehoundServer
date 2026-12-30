//! Shared local recognition API. The fixture driver lives in the binary.
#[cfg(any(feature = "zipformer", feature = "whisper"))]
pub mod engine;
pub mod text;
pub mod waveform;
pub const RATE: usize = 16_000;
pub struct Word {
    pub s: String,
    pub ms: u32,
}
pub trait Engine {
    fn infer(&mut self, inputs: &[&[f32]]) -> anyhow::Result<Vec<Vec<Word>>>;
}
