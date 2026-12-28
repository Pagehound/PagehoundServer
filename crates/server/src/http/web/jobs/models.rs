//! The catalog can select a language but never a download address or filename.
use super::*;
use anyhow::Context;
use pagehound_trial::engine::{BASE_SHA, TURBO_SHA, ZIP_FILES};
use sha2::{Digest, Sha256};
use std::{
    io::{Read, Write},
    path::Path,
};
const ZIP: &str = "https://huggingface.co/csukuangfj/sherpa-onnx-streaming-zipformer-en-20M-2023-02-17/resolve/d42f2d9f7ca24806fb667456a18a9f1b60f70d16";
const WHISPER: &str =
    "https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1";
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Model {
    Zip,
    Base,
    Turbo,
}
fn verified_turbo(path: PathBuf) -> Result<PathBuf> {
    let mut hash = Sha256::new();
    std::io::copy(&mut fs::File::open(&path)?, &mut hash)?;
    ensure!(
        format!("{:x}", hash.finalize()) == TURBO_SHA,
        "Model verification failed"
    );
    Ok(path)
}
#[test]
fn invalid_override_is_a_model_error() {
    let f = tempfile::NamedTempFile::new().unwrap();
    assert!(verified_turbo(f.path().into()).is_err());
    let missing = f.path().to_owned();
    drop(f);
    assert!(verified_turbo(missing).is_err());
}
impl Model {
    pub(super) fn cpu(language: &str) -> Self {
        if language == "en" {
            Self::Zip
        } else {
            Self::Base
        }
    }
    pub(super) fn arg(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Base => "base",
            Self::Turbo => "gpu",
        }
    }
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Zip => "CPU · Zipformer INT8",
            Self::Base => "CPU · Whisper base",
            Self::Turbo => "NVIDIA · Whisper large-v3-turbo",
        }
    }
    pub(super) fn ready(self, j: &Job, lang: &str) -> Result<PathBuf> {
        // Jobs may share weights. Serialize population while allowing cancellation.
        static DOWNLOAD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = loop {
            match DOWNLOAD.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) => {
                    j.check()?;
                    std::thread::sleep(Duration::from_millis(200));
                }
            }
        };
        let dir = j.store.0.join("models");
        fs::create_dir_all(&dir)?;
        let fetch = |folder: &Path, name: &str, hash: &str, limit: u64| -> Result<()> {
            cached(
                folder,
                name,
                hash,
                limit,
                || j.check(),
                |bytes| {
                    j.profile(&format!(
                        "Downloading {} · {} MB",
                        self.label(),
                        bytes / 1_000_000
                    ))
                },
            )
        };
        let path = match self {
            Self::Zip => {
                let dest = dir.join("zipformer-en-20m");
                fs::create_dir_all(&dest)?;
                for (name, hash) in ZIP_FILES {
                    fetch(&dest, name, hash, 50_000_000)?;
                }
                dest
            }
            Self::Base => {
                let file = "ggml-base.bin";
                fetch(&dir, file, BASE_SHA, 148_000_000)?;
                dir.join(file)
            }
            Self::Turbo => {
                let file = "ggml-large-v3-turbo.bin";
                if let Some(path) = std::env::var_os("PAGEHOUND_MODEL") {
                    verified_turbo(PathBuf::from(path))?
                } else if j.store.0.join(file).is_file() {
                    verified_turbo(j.store.0.join(file))?
                } else {
                    fetch(&dir, file, TURBO_SHA, 1_625_000_000)?;
                    dir.join(file)
                }
            }
        };
        j.profile(&format!("{} · {lang}", self.label()))?;
        Ok(path)
    }
}
impl Job<'_> {
    pub(super) fn profile(&self, label: &str) -> Result<()> {
        ensure!(
            self.c.execute(
                "UPDATE work SET processor=? WHERE id=? AND claim=? AND state='running'",
                params![label, self.key, self.claim]
            )? == 1,
            "Interrupted"
        );
        Ok(())
    }
}

// The blocking HTTP client runs outside the job process. Cancellation and
// inactivity deadlines must release the cache lock even during DNS or a hung read.
struct Transfer(std::process::Child);
impl Drop for Transfer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
pub(crate) fn download() -> Result<()> {
    ensure!(std::env::var_os("PAGEHOUND_OFFLINE").is_none(), "Offline");
    let name = std::env::args().nth(2).context("Missing model")?;
    let (root, limit) = match name.as_str() {
        "ggml-large-v3-turbo.bin" => (WHISPER, 1_625_000_000u64),
        "ggml-base.bin" => (WHISPER, 148_000_000),
        f if ZIP_FILES.iter().any(|(file, _)| *file == f) => (ZIP, 50_000_000),
        _ => anyhow::bail!("Unknown model"),
    };
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .user_agent("Pagehound/0.1")
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(45)))
        .timeout_global(Some(Duration::from_secs(1200)))
        .max_redirects(5)
        .build()
        .into();
    let mut response = agent.get(format!("{root}/{name}")).call()?;
    ensure!(response.status() == 200, "Model download failed");
    let mut reader = response.body_mut().with_config().limit(limit + 1).reader();
    std::io::copy(&mut reader, &mut std::io::stdout().lock())?;
    Ok(())
}

fn cached(
    dir: &Path,
    name: &str,
    sha: &str,
    limit: u64,
    check: impl Fn() -> Result<()>,
    progress: impl Fn(u64) -> Result<()>,
) -> Result<()> {
    let dest = dir.join(name);
    check()?;
    if dest.is_file() {
        let mut hash = Sha256::new();
        std::io::copy(&mut fs::File::open(&dest)?.take(limit + 1), &mut hash)?;
        if format!("{:x}", hash.finalize()) == sha {
            return Ok(());
        }
    }
    ensure!(
        std::env::var_os("PAGEHOUND_OFFLINE").is_none(),
        "Model download disabled"
    );
    progress(0)?;
    let mut child = Transfer(
        Command::new(std::env::current_exe()?)
            .arg("__fetch_weights")
            .arg(name)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    );
    let mut pipe = child.0.stdout.take().context("No download stream")?;
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    thread::spawn(move || {
        let mut buf = vec![0; 131072];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut last_byte = std::time::Instant::now();
    let mut last_check = last_byte;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;

    let mut hasher = Sha256::new();
    let mut size = 0;
    let mut next = 0;
    loop {
        if last_check.elapsed() >= Duration::from_millis(500) {
            check()?;
            last_check = std::time::Instant::now();
        }
        let buf = match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(bytes) => bytes,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => {
                ensure!(
                    last_byte.elapsed() < Duration::from_secs(if size == 0 { 90 } else { 45 }),
                    "Model transfer stalled"
                );
                continue;
            }
        };
        last_byte = std::time::Instant::now();
        size += buf.len() as u64;
        ensure!(size <= limit, "Oversized model");
        if size >= next {
            check()?;
            progress(size)?;
            next = size + 4_000_000;
        }
        hasher.update(&buf);
        file.write_all(&buf)?;
    }
    ensure!(
        format!("{:x}", hasher.finalize()) == sha,
        "Model verification failed"
    );
    file.as_file().sync_all()?;
    check()?;
    file.persist(&dest).context("Could not save model")?;
    Ok(())
}
pub(super) fn language(audio: &Book, ebook: &Book, opf: Option<&str>) -> &'static str {
    [
        audio.info["language"].as_str(),
        ebook.info["language"].as_str(),
        opf,
    ]
    .into_iter()
    .flatten()
    .find_map(language_code)
    .unwrap_or("auto")
}

pub(super) fn gpu_available() -> bool {
    cfg!(feature = "cuda") && Path::new("/dev/nvidiactl").exists()
}
// Avoid allocating a CUDA context on a busy GPU. A race after this check is
// still handled by the isolated worker's fallback.
pub(super) fn free_mib() -> Option<usize> {
    Command::new("timeout")
        .args([
            "4",
            "nvidia-smi",
            "--query-gpu=memory.free",
            "--format=csv,noheader,nounits",
            "-i",
            "0",
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.trim().parse::<usize>().ok())
}
pub(super) fn room() -> bool {
    free_mib().is_some_and(|n| n >= MIN_FREE)
}
const MIN_FREE: usize = 3072;
fn low(measured: Option<usize>) -> bool {
    measured.is_some_and(|m| m < MIN_FREE)
}
// Only cache pressure, never a positive admission. Serialize model startup
// through the ready handshake across explicit and opportunistic launches.
static START: Mutex<()> = Mutex::new(());
pub(super) fn preflight() -> Option<GpuBusy> {
    static RETRY: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut retry) = RETRY.try_lock() else {
        return Some(GpuBusy::Starting);
    };
    if retry.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) {
        return Some(GpuBusy::Memory);
    }
    if START.try_lock().is_err() {
        return Some(GpuBusy::Starting);
    }
    let wait = low(free_mib());
    *retry = wait.then(Instant::now);
    wait.then_some(GpuBusy::Memory)
}
pub(super) fn admission(
    probe: impl FnOnce() -> Option<usize>,
) -> Result<std::sync::MutexGuard<'static, ()>> {
    let guard = START
        .try_lock()
        .map_err(|_| anyhow::anyhow!(GpuBusy::Starting))?;
    if low(probe()) {
        return Err(anyhow::anyhow!(GpuBusy::Memory));
    }
    Ok(guard)
}
pub(super) fn retry_auto(error: &anyhow::Error) -> bool {
    error.is::<GpuBusy>()
}
#[test]
fn admission_is_exclusive_and_requires_confirmed_pressure() {
    for n in [600, 3071] {
        assert!(admission(|| Some(n)).is_err());
    }
    let permit = admission(|| Some(3072)).unwrap();
    let contention = admission(|| Some(12000)).unwrap_err();
    assert!(retry_auto(&contention));
    assert!(retry_auto(&anyhow::anyhow!(GpuBusy::Memory)));
    assert!(!retry_auto(&anyhow::anyhow!("Model unavailable")));
    drop(permit);
    assert!(admission(|| None).is_ok());
}

#[test]
fn select_language_and_model() {
    for tag in ["en-US", "eng", "English", "EN_gb"] {
        assert_eq!(language_code(tag), Some("en"))
    }
    for tag in ["de", "German", "deu", "ger", "de-AT"] {
        assert_eq!(language_code(tag), Some("de"))
    }
    assert_eq!(language_code("unknown"), None);
    assert_eq!(Model::cpu("en"), Model::Zip);
    assert_eq!(Model::cpu("auto"), Model::Base);
    assert_eq!(Model::cpu("fr"), Model::Base);
}

// ISO 639 language aliases for the local recognizer. Ignore a BCP 47 region.
pub(super) fn language_code(raw: &str) -> Option<&'static str> {
    let tag = raw.trim().to_lowercase();
    Some(match tag.split(['-', '_']).next()? {
        "en" | "english" | "eng" | "english (us)" | "english (uk)" => "en",
        "zh" | "chinese" | "zho" | "chi" | "mandarin" | "cmn" => "zh",
        "de" | "german" | "deu" | "ger" => "de",
        "es" | "spanish" | "spa" => "es",
        "ru" | "russian" | "rus" => "ru",
        "ko" | "korean" | "kor" => "ko",
        "fr" | "french" | "fra" | "fre" => "fr",
        "ja" | "japanese" | "jpn" => "ja",
        "pt" | "portuguese" | "por" => "pt",
        "tr" | "turkish" | "tur" => "tr",
        "pl" | "polish" | "pol" => "pl",
        "ca" | "catalan" | "cat" => "ca",
        "nl" | "dutch" | "nld" | "dut" => "nl",
        "ar" | "arabic" | "ara" => "ar",
        "sv" | "swedish" | "swe" => "sv",
        "it" | "italian" | "ita" => "it",
        "id" | "indonesian" | "ind" => "id",
        "hi" | "hindi" | "hin" => "hi",
        "fi" | "finnish" | "fin" => "fi",
        "vi" | "vietnamese" | "vie" => "vi",
        "he" | "hebrew" | "heb" => "he",
        "uk" | "ukrainian" | "ukr" => "uk",
        "el" | "greek" | "ell" | "gre" => "el",
        "ms" | "malay" | "msa" | "may" => "ms",
        "cs" | "czech" | "ces" | "cze" => "cs",
        "ro" | "romanian" | "ron" | "rum" => "ro",
        "da" | "danish" | "dan" => "da",
        "hu" | "hungarian" | "hun" => "hu",
        "ta" | "tamil" | "tam" => "ta",
        "no" | "norwegian" | "nor" => "no",
        "th" | "thai" | "tha" => "th",
        "ur" | "urdu" | "urd" => "ur",
        "hr" | "croatian" | "hrv" => "hr",
        "bg" | "bulgarian" | "bul" => "bg",
        "lt" | "lithuanian" | "lit" => "lt",
        "la" | "latin" | "lat" => "la",
        "mi" | "maori" | "mri" | "mao" => "mi",
        "ml" | "malayalam" | "mal" => "ml",
        "cy" | "welsh" | "cym" | "wel" => "cy",
        "sk" | "slovak" | "slk" | "slo" => "sk",
        "te" | "telugu" | "tel" => "te",
        "fa" | "persian" | "fas" | "per" => "fa",
        "lv" | "latvian" | "lav" => "lv",
        "bn" | "bengali" | "ben" => "bn",
        "sr" | "serbian" | "srp" => "sr",
        "az" | "azerbaijani" | "aze" => "az",
        "sl" | "slovenian" | "slv" => "sl",
        "kn" | "kannada" | "kan" => "kn",
        "et" | "estonian" | "est" => "et",
        "mk" | "macedonian" | "mkd" | "mac" => "mk",
        "br" | "breton" | "bre" => "br",
        "eu" | "basque" | "eus" | "baq" => "eu",
        "is" | "icelandic" | "isl" | "ice" => "is",
        "hy" | "armenian" | "hye" | "arm" => "hy",
        "ne" | "nepali" | "nep" => "ne",
        "mn" | "mongolian" | "mon" => "mn",
        "bs" | "bosnian" | "bos" => "bs",
        "kk" | "kazakh" | "kaz" => "kk",
        "sq" | "albanian" | "sqi" | "alb" => "sq",
        "sw" | "swahili" | "swa" => "sw",
        "gl" | "galician" | "glg" => "gl",
        "mr" | "marathi" | "mar" => "mr",
        "pa" | "punjabi" | "pan" => "pa",
        "si" | "sinhala" | "sin" => "si",
        "km" | "khmer" | "khm" => "km",
        "sn" | "shona" | "sna" => "sn",
        "yo" | "yoruba" | "yor" => "yo",
        "so" | "somali" | "som" => "so",
        "af" | "afrikaans" | "afr" => "af",
        "oc" | "occitan" | "oci" => "oc",
        "ka" | "georgian" | "kat" | "geo" => "ka",
        "be" | "belarusian" | "bel" => "be",
        "tg" | "tajik" | "tgk" => "tg",
        "sd" | "sindhi" | "snd" => "sd",
        "gu" | "gujarati" | "guj" => "gu",
        "am" | "amharic" | "amh" => "am",
        "yi" | "yiddish" | "yid" => "yi",
        "lo" | "lao" => "lo",
        "uz" | "uzbek" | "uzb" => "uz",
        "fo" | "faroese" | "fao" => "fo",
        "ht" | "haitian creole" | "hat" => "ht",
        "ps" | "pashto" | "pus" => "ps",
        "tk" | "turkmen" | "tuk" => "tk",
        "nn" | "nynorsk" | "nno" => "nn",
        "mt" | "maltese" | "mlt" => "mt",
        "sa" | "sanskrit" | "san" => "sa",
        "lb" | "luxembourgish" | "ltz" => "lb",
        "my" | "myanmar" | "mya" | "bur" => "my",
        "bo" | "tibetan" | "bod" | "tib" => "bo",
        "tl" | "tagalog" | "tgl" => "tl",
        "mg" | "malagasy" | "mlg" => "mg",
        "as" | "assamese" | "asm" => "as",
        "tt" | "tatar" | "tat" => "tt",
        "haw" | "hawaiian" => "haw",
        "ln" | "lingala" | "lin" => "ln",
        "ha" | "hausa" | "hau" => "ha",
        "ba" | "bashkir" | "bak" => "ba",
        "jw" | "javanese" => "jw",
        "su" | "sundanese" | "sun" => "su",
        "yue" | "cantonese" => "yue",
        _ => return None,
    })
}
