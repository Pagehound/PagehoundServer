//! Keep native model failures outside HTTP and the job supervisor. One
//! process serves one job. Audio and recognized words only traverse pipes.
use super::models::Model;
use super::*;
use pagehound_trial::{
    Word,
    engine::{whisper_language, zipformer},
};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin};
use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};

pub(crate) fn child() -> Result<()> {
    let mut args = std::env::args_os().skip(2);
    let path = PathBuf::from(args.next().ok_or_else(|| anyhow::anyhow!("model"))?);
    let model = args.next().unwrap_or_default();
    let lang = args
        .next()
        .and_then(|a| a.into_string().ok())
        .unwrap_or_default();
    let mut engine = if model == "zip" {
        zipformer(&path)?
    } else {
        ensure!(model == "base" || model == "gpu", "Unknown model");
        whisper_language(&path, model == "gpu", &lang, model == "base")?
    };
    let mut reader = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    writeln!(out, "ready")?;
    out.flush()?;
    let mut header = [0; 4];
    while reader.read_exact(&mut header).is_ok() {
        let size = u32::from_le_bytes(header) as usize;
        ensure!(
            size > 0 && size <= 1900000 && size.is_multiple_of(4),
            "Bad window"
        );
        let mut bytes = vec![0; size];
        reader.read_exact(&mut bytes)?;
        let samples = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect::<Vec<_>>();
        let words = engine.infer(&[&samples])?;
        let points = words[0].iter().map(|w| (&w.s, w.ms)).collect::<Vec<_>>();
        serde_json::to_writer(&mut out, &points)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
pub(super) struct Worker {
    child: Child,
    input: ChildStdin,
    output: Receiver<String>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Worker {
    pub(super) fn new(j: &Job, model: Model, lang: &str) -> Result<Self> {
        use anyhow::Context;
        let path = model.ready(j, lang).context("Model preparation failed")?;
        let _permit = if model == Model::Turbo {
            Some(models::admission(models::free_mib)?)
        } else {
            None
        };
        j.check()?;
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("__recognize")
            .arg(path)
            .arg(model.arg())
            .arg(lang)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if model != Model::Turbo {
            cmd.env("CUDA_VISIBLE_DEVICES", "");
        }
        let mut child = cmd.spawn()?;
        let input = child.stdin.take().unwrap();
        let out = child.stdout.take().unwrap();
        let (tx, output) = sync_channel(1);
        thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if line.len() > 524288 || tx.send(line).is_err() {
                    break;
                }
            }
        });
        let worker = Self {
            child,
            input,
            output,
        };
        ensure!(worker.receive(j)? == "ready", "Model did not start");
        Ok(worker)
    }
    fn receive(&self, j: &Job) -> Result<String> {
        let wait = Instant::now();
        loop {
            match self.output.recv_timeout(Duration::from_millis(500)) {
                Ok(line) => return Ok(line),
                Err(RecvTimeoutError::Timeout) if wait.elapsed().as_secs() < 360 => j.check()?,
                _ => anyhow::bail!("Model unavailable"),
            }
        }
    }
    pub(super) fn infer(&mut self, j: &Job, bytes: &[u8]) -> Result<Vec<Word>> {
        self.input.write_all(&(bytes.len() as u32).to_le_bytes())?;
        self.input.write_all(bytes)?;
        let points: Vec<(String, u32)> = serde_json::from_str(&self.receive(j)?)?;
        Ok(points.into_iter().map(|(s, ms)| Word { s, ms }).collect())
    }
}
