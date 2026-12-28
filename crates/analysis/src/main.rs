#[cfg(any(feature = "zipformer", feature = "whisper"))]
mod engine;
mod text;
#[cfg(any(feature = "zipformer", feature = "whisper", test))]
mod trial;

use anyhow::{Result, ensure};
use clap::Parser;
use serde_json::json;
use std::path::PathBuf;

#[cfg(any(feature = "zipformer", feature = "whisper", test))]
const RATE: usize = 16_000;

#[cfg(any(feature = "zipformer", feature = "whisper", test))]
struct Word {
    s: String,
    ms: u32,
}

#[cfg(any(feature = "zipformer", feature = "whisper", test))]
trait Engine {
    fn infer(&mut self, inputs: &[&[f32]]) -> Result<Vec<Vec<Word>>>;
}

#[derive(Parser)]
#[command(about = "Local synthetic fixture trials only. No markers are published.")]
struct Args {
    epub: PathBuf,
    /// Mono signed little-endian 16-bit PCM at 16 kHz (up to 15 minutes).
    #[arg(long)]
    pcm: Option<PathBuf>,
    /// Directory with pinned INT8 Zipformer weights.
    #[arg(long)]
    zipformer: Option<PathBuf>,
    /// Pinned ggml-large-v3-turbo.bin. With Zipformer, retry unsupported windows once.
    #[arg(long)]
    whisper: Option<PathBuf>,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=8))]
    batch: u8,
    #[arg(long,default_value_t=1,value_parser=clap::value_parser!(u8).range(1..=5))]
    runs: u8,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let book = text::epub(&args.epub)?;
    println!(
        "{}",
        json!({"chapters":book.len(),"words":book.iter().map(Vec::len).sum::<usize>(),"text_sha256":text::fingerprint(&book)})
    );
    if args.pcm.is_none() {
        ensure!(
            args.zipformer.is_none() && args.whisper.is_none(),
            "missing --pcm"
        );
        return Ok(());
    }
    #[cfg(any(feature = "zipformer", feature = "whisper"))]
    return run(args, book);
    #[cfg(not(any(feature = "zipformer", feature = "whisper")))]
    anyhow::bail!("enable the zipformer, whisper or cuda feature to run inference")
}

#[cfg(any(feature = "zipformer", feature = "whisper"))]
fn run(args: Args, book: Vec<Vec<String>>) -> Result<()> {
    use anyhow::Context;
    use std::{fs::File, io::Read, time::Instant};
    let mut bytes = Vec::new();
    let limit = 2 * RATE * 900;
    File::open(args.pcm.context("missing PCM")?)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        (RATE * 2..=limit).contains(&bytes.len()) && bytes.len().is_multiple_of(2),
        "expected 1 to 900 seconds of 16 kHz mono s16le"
    );
    let pcm: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|v| i16::from_le_bytes(*v) as f32 / 32768.)
        .collect();
    drop(bytes);
    let timer = Instant::now();
    let mut engines: Vec<Box<dyn Engine>> = vec![];
    let zip = args.zipformer.is_some();
    if let Some(_dir) = args.zipformer {
        #[cfg(feature = "zipformer")]
        engines.push(engine::zipformer(&_dir)?);
        #[cfg(not(feature = "zipformer"))]
        anyhow::bail!("rebuild with zipformer");
    }
    if let Some(ref _path) = args.whisper {
        #[cfg(feature = "whisper")]
        engines.push(engine::whisper(_path)?);
        #[cfg(not(feature = "whisper"))]
        anyhow::bail!("rebuild with whisper or cuda");
    }
    let (primary, rest) = engines
        .split_first_mut()
        .context("specify --zipformer or --whisper")?;
    let seconds = if zip { 15 } else { 30 };
    println!(
        "{}",
        json!({"load_s":timer.elapsed().as_secs_f64(),"zipformer_cpu":zip,
        "whisper":args.whisper.is_some(),"cuda_requested":cfg!(feature="cuda") && args.whisper.is_some(),
        "window_s":seconds,"batch":args.batch})
    );
    for _ in 0..args.runs {
        let retry = rest.first_mut().map(|r| &mut **r as &mut dyn Engine);
        println!(
            "{}",
            trial::measure(
                &book,
                &pcm,
                &mut **primary,
                retry,
                seconds,
                args.batch as usize
            )?
        );
    }
    Ok(())
}
