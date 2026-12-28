use super::{Engine, RATE, Word, text};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs::File, path::Path};

#[cfg(feature = "whisper")]
pub const TURBO_SHA: &str = "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69";
#[cfg(feature = "whisper")]
pub const BASE_SHA: &str = "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe";

fn verified(path: &Path, digest: &str) -> Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == digest,
        "model digest mismatch"
    );
    Ok(path
        .to_str()
        .context("model path must be UTF-8")?
        .to_string())
}

#[derive(Default)]
struct Pieces {
    words: Vec<Word>,
    token: String,
    start: u32,
}

impl Pieces {
    fn push(&mut self, s: &str, ms: u32) {
        for c in s.chars() {
            if c.is_whitespace() || c == '▁' {
                self.flush();
            } else if text::unspaced(c) {
                self.flush();
                self.start = ms;
                self.token.push(c);
                self.flush();
            } else {
                if self.token.is_empty() {
                    self.start = ms;
                }
                self.token.push(c);
            }
        }
    }
    #[cfg(feature = "whisper")]
    fn push_bytes(&mut self, pending: &mut Vec<u8>, start: &mut u32, bytes: &[u8], ms: u32) {
        // Only a single incomplete UTF-8 scalar can span recognizer tokens.
        // A later scalar from the same buffer belongs to the current timestamp.
        for &byte in bytes {
            if pending.is_empty() {
                *start = ms
            }
            pending.push(byte);
            match std::str::from_utf8(pending) {
                Ok(piece) => {
                    self.push(piece, *start);
                    pending.clear()
                }
                Err(e) if e.error_len().is_none() => {}
                Err(_) => {
                    self.flush();
                    let retry =
                        pending.len() > 1 && (byte.is_ascii() || matches!(byte, 0xc2..=0xf4));
                    pending.clear();
                    if retry && byte.is_ascii() {
                        self.push(&(byte as char).to_string(), ms)
                    } else if retry {
                        *start = ms;
                        pending.push(byte);
                    }
                }
            }
        }
    }
    fn flush(&mut self) {
        self.words.extend(
            text::tokenize(&self.token)
                .into_iter()
                .map(|s| Word { s, ms: self.start }),
        );
        self.token.clear();
    }
    fn finish(mut self, len: usize) -> Option<Vec<Word>> {
        self.flush();
        self.words.retain(|w| (w.ms as usize) * (RATE / 1000) < len);
        self.words
            .windows(2)
            .all(|w| w[0].ms <= w[1].ms)
            .then_some(self.words)
    }
}

#[cfg(feature = "zipformer")]
pub const ZIP_FILES: [(&str, &str); 4] = [
    (
        "encoder-epoch-99-avg-1.int8.onnx",
        "3810755ce7c3ab26b42a8bcf39d191308fa27fb0f53358823ba46141d03b7eb3",
    ),
    (
        "decoder-epoch-99-avg-1.int8.onnx",
        "21e2a2acd961b3ac72f55be2f10f1a285e1b0b0ba010d7c0b6eab141411b163c",
    ),
    (
        "joiner-epoch-99-avg-1.int8.onnx",
        "e085d73b593cf9b0707f370dbd656d58327d3fe36d80d849202ef81df02cb01e",
    ),
    (
        "tokens.txt",
        "49e3c2646595fd907228b3c6787069658f67b17377c60aeb8619c4551b2316fb",
    ),
];
#[cfg(feature = "zipformer")]
fn zip_window(tokens: &[String], times: Option<&[f32]>, samples: usize) -> Result<Vec<Word>> {
    if tokens.is_empty() {
        return Ok(vec![]);
    }
    let times = times.context("no Zipformer timings")?;
    ensure!(times.len() == tokens.len(), "token timing count");
    // The recognizer receives a half-second of trailing silence. Drop a
    // mistimed window without moving its words into a neighboring passage.
    let end = (samples + RATE / 2) as f32 / RATE as f32;
    let mut last = 0.;
    let mut parts = Pieces::default();
    for (token, &t) in tokens.iter().zip(times) {
        if !(last..=end).contains(&t) {
            return Ok(vec![]);
        }
        parts.push(token, (t * 1000.).round() as u32);
        last = t;
    }
    Ok(parts.finish(samples).unwrap_or_default())
}

#[cfg(all(test, feature = "zipformer"))]
#[test]
fn zipformer_bad_time_only_skips_its_window() {
    let tokens = ["first".into(), " second".into()];
    for bad in [f32::NAN, f32::INFINITY, -1., 0.1, 10.] {
        assert!(
            zip_window(&tokens, Some(&[0.2, bad]), RATE)
                .unwrap()
                .is_empty()
        );
    }
    let words = zip_window(&tokens, Some(&[0.2, 0.4]), RATE).unwrap();
    assert_eq!(words.iter().map(|w| w.ms).collect::<Vec<_>>(), [200, 400]);
    assert!(zip_window(&tokens, None, RATE).is_err());
    assert!(zip_window(&tokens, Some(&[0.2]), RATE).is_err());
}

#[cfg(feature = "zipformer")]
pub fn zipformer(dir: &Path) -> Result<Box<dyn Engine>> {
    use sherpa_onnx::{OnlineRecognizer, OnlineRecognizerConfig};
    let mut cfg = OnlineRecognizerConfig::default();
    let model = &mut cfg.model_config;
    model.provider = Some("cpu".into());
    model.num_threads = 1;
    let file = |i: usize| verified(&dir.join(ZIP_FILES[i].0), ZIP_FILES[i].1);
    model.transducer.encoder = Some(file(0)?);
    model.transducer.decoder = Some(file(1)?);
    model.transducer.joiner = Some(file(2)?);
    model.tokens = Some(file(3)?);
    cfg.enable_endpoint = false;
    cfg.decoding_method = Some("greedy_search".into());
    struct Zip(OnlineRecognizer);
    impl Engine for Zip {
        fn infer(&mut self, inputs: &[&[f32]]) -> Result<Vec<Vec<Word>>> {
            let streams: Vec<_> = inputs
                .iter()
                .map(|samples| {
                    let s = self.0.create_stream();
                    s.accept_waveform(RATE as i32, samples);
                    s.accept_waveform(RATE as i32, &[0.; RATE / 2]);
                    s.input_finished();
                    s
                })
                .collect();
            loop {
                let ready: Vec<_> = streams.iter().filter(|s| self.0.is_ready(s)).collect();
                if ready.is_empty() {
                    break;
                }
                self.0.decode_multiple_streams(&ready);
            }
            streams
                .iter()
                .zip(inputs)
                .map(|(s, samples)| {
                    let r = self.0.get_result(s).context("no Zipformer result")?;
                    zip_window(&r.tokens, r.timestamps.as_deref(), samples.len())
                })
                .collect()
        }
    }
    Ok(Box::new(Zip(
        OnlineRecognizer::create(&cfg).context("Zipformer creation failed")?
    )))
}

// A bad token timestamp is local to this decode. Retry once in two shorter
// clips on the same worker. Never clamp bad times or bridge an unreliable
// half with invented anchors. Engine errors still reach the supervisor.
#[cfg(feature = "whisper")]
fn timed_window(
    samples: &[f32],
    mut decode: impl FnMut(&[f32]) -> Result<Option<Vec<Word>>>,
) -> Result<Vec<Word>> {
    if let Some(words) = decode(samples)? {
        return Ok(words);
    }
    // Split at a whole second so the second clip has an exact time origin.
    let seconds = samples.len() / RATE / 2;
    if seconds == 0 {
        return Ok(vec![]);
    }
    let (first, second) = samples.split_at(seconds * RATE);
    let Some(mut words) = decode(first)? else {
        return Ok(vec![]);
    };
    let Some(tail) = decode(second)? else {
        return Ok(vec![]);
    };
    words.extend(tail.into_iter().map(|mut word| {
        word.ms += (seconds * 1000) as u32;
        word
    }));
    Ok(words)
}

#[cfg(feature = "whisper")]
pub fn whisper(path: &Path) -> Result<Box<dyn Engine>> {
    whisper_on(path, cfg!(feature = "cuda"))
}
#[cfg(feature = "whisper")]
pub fn whisper_on(path: &Path, gpu: bool) -> Result<Box<dyn Engine>> {
    whisper_language(path, gpu, "en", false)
}

#[cfg(feature = "whisper")]
pub fn whisper_language(path: &Path, gpu: bool, lang: &str, base: bool) -> Result<Box<dyn Engine>> {
    use whisper_rs::{
        FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
    };
    let file = verified(path, if base { BASE_SHA } else { TURBO_SHA })?;
    let mut params = WhisperContextParameters::default();
    params.use_gpu(gpu && cfg!(feature = "cuda"));
    let ctx = WhisperContext::new_with_params(file, params)?;
    struct Whisper {
        state: WhisperState,
        eot: i32,
        lang: String,
    }
    impl Whisper {
        fn decode(&mut self, samples: &[f32]) -> Result<Option<Vec<Word>>> {
            let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            p.set_language(Some(&self.lang));
            p.set_n_threads(4);
            p.set_token_timestamps(true);
            p.set_no_context(true);
            p.set_temperature_inc(0.);
            p.set_print_realtime(false);
            p.set_print_progress(false);
            p.set_print_special(false);
            p.set_print_timestamps(false);
            self.state.full(p, samples)?;
            let mut parts = Pieces::default();
            for segment in self.state.as_iter() {
                parts.flush();
                let mut pending = Vec::new();
                let mut start = 0;
                for i in 0..segment.n_tokens() {
                    let token = segment.get_token(i).context("missing token")?;
                    if token.token_id() >= self.eot {
                        continue;
                    }
                    let ticks = token.token_data().t0;
                    if !(0..=3000).contains(&ticks) {
                        return Ok(None);
                    }
                    // A token boundary can fall inside a UTF-8 code point.
                    parts.push_bytes(
                        &mut pending,
                        &mut start,
                        token.to_bytes()?,
                        ticks as u32 * 10,
                    );
                }
            }
            Ok(parts.finish(samples.len()))
        }
    }
    impl Engine for Whisper {
        fn infer(&mut self, inputs: &[&[f32]]) -> Result<Vec<Vec<Word>>> {
            inputs
                .iter()
                .map(|samples| timed_window(samples, |s| self.decode(s)))
                .collect()
        }
    }
    Ok(Box::new(Whisper {
        state: ctx.create_state()?,
        eot: ctx.token_eot(),
        lang: lang.to_owned(),
    }))
}

#[test]
#[cfg(feature = "whisper")]
fn malformed_token_does_not_swallow_later_words() {
    let mut parts = Pieces::default();
    let mut buf = vec![];
    let mut start = 0;
    parts.push_bytes(&mut buf, &mut start, b"caf\xc3", 0);
    assert_eq!(buf, [0xc3]);
    parts.push_bytes(&mut buf, &mut start, b"\xa9 \xff next word", 120);
    assert!(buf.is_empty());
    parts.flush();
    assert!(parts.words.iter().any(|t| t.s == "next" && t.ms == 120));
}

#[test]
fn unspaced_recognizer_tokens_keep_distinct_times() {
    let mut p = Pieces::default();
    for (i, c) in "世界你好".chars().enumerate() {
        p.push(&c.to_string(), i as u32 * 200)
    }
    let words = p.finish(RATE).unwrap();
    assert_eq!(
        words.iter().map(|w| w.ms).collect::<Vec<_>>(),
        [0, 200, 400, 600]
    );
}

#[test]
#[cfg(feature = "whisper")]
fn split_char_and_next_token_keep_separate_timestamps() {
    let mut parts = Pieces::default();
    let (mut buf, mut start) = (vec![], 0);
    parts.push_bytes(&mut buf, &mut start, &"世".as_bytes()[..2], 180);
    parts.push_bytes(&mut buf, &mut start, &"世界".as_bytes()[2..], 240);
    assert_eq!(
        parts.words.iter().map(|w| w.ms).collect::<Vec<_>>(),
        [180, 240]
    );
}

#[cfg(all(test, feature = "whisper"))]
mod timing_tests {
    use super::*;

    #[test]
    fn invalid_window_is_recovered_on_the_original_timeline() {
        let mut samples = vec![0.; 26 * RATE];
        samples[13 * RATE] = 1.;
        let mut calls = 0;
        let words = timed_window(&samples, |clip| {
            calls += 1;
            if clip.len() == samples.len() {
                return Ok(None);
            }
            assert_eq!(clip.len(), 13 * RATE);
            Ok(Some(vec![Word {
                s: String::new(),
                ms: if clip[0] == 1. { 120 } else { 840 },
            }]))
        })
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(words.iter().map(|w| w.ms).collect::<Vec<_>>(), [840, 13120]);
    }
    #[test]
    fn bad_timing_is_bounded_and_inference_errors_are_fatal() {
        let input = vec![0.; RATE * 5];
        let mut calls = 0;
        let words = timed_window(&input, |_| {
            calls += 1;
            Ok((calls == 2).then(|| {
                vec![Word {
                    s: "test".into(),
                    ms: 0,
                }]
            }))
        })
        .unwrap();
        assert!(words.is_empty());
        assert_eq!(calls, 3);
        assert!(timed_window(&input, |_| anyhow::bail!("worker failed")).is_err());
        let mut parts = Pieces::default();
        parts.push("first", 500);
        parts.push(" second", 220);
        assert!(parts.finish(RATE).is_none());
    }
}
