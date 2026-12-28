use super::*;
#[cfg(not(feature = "speech"))]
pub(super) fn run(_: &Job) -> Result<&'static str> {
    anyhow::bail!("Model support disabled")
}

#[cfg(any(feature = "speech", test))]
mod matching {
    use pagehound_trial::Word;
    use std::collections::HashMap;
    pub struct Index<'a> {
        phrases: HashMap<&'a [String], Option<usize>>,
    }
    impl<'a> Index<'a> {
        pub fn new(words: &'a [String]) -> Self {
            let mut phrases = HashMap::new();
            for (n, phrase) in words.windows(5).enumerate() {
                phrases
                    .entry(phrase)
                    .and_modify(|p| *p = None)
                    .or_insert(Some(n));
            }
            Self { phrases }
        }
        // Only use unique, ordered phrases. Repeated refrains, omissions and
        // unsupported words contribute no interpolated reading positions.
        pub fn matches(&self, transcript: &[Word], after: usize) -> Vec<(usize, u32)> {
            let tokens: Vec<_> = transcript.iter().map(|w| w.s.clone()).collect();
            let mut hits = Vec::new();
            for (i, phrase) in tokens.windows(5).enumerate() {
                if let Some(&Some(pos)) = self.phrases.get(phrase)
                    && pos >= after
                {
                    hits.push((i, pos));
                }
            }
            let Some(&(_, center)) = hits
                .iter()
                .max_by_key(|(_, p)| hits.iter().filter(|(_, q)| p.abs_diff(*q) < 180).count())
            else {
                return vec![];
            };
            let mut result = vec![];
            let mut next = 0;
            for (i, pos) in hits {
                if pos.abs_diff(center) >= 180 {
                    continue;
                }
                for k in 0..5 {
                    if i + k >= next && result.last().is_none_or(|&(old, _)| pos + k > old) {
                        result.push((pos + k, transcript[i + k].ms));
                        next = i + k + 1;
                    }
                }
            }
            if result.windows(2).any(|w| w[1].0 - w[0].0 > 24)
                || result.len() < 6
                || result.len() * 100 < tokens.len() * 45
            {
                result.clear()
            }
            result
        }
    }
    #[test]
    fn requires_unique_ordered_support() {
        let sample = |s: &str| {
            s.split_whitespace()
                .enumerate()
                .map(|(i, s)| Word {
                    s: s.into(),
                    ms: i as u32 * 400,
                })
                .collect::<Vec<_>>()
        };
        let words = pagehound_trial::text::tokenize(
            "one two three four five six seven one two three four five six seven blue hills roll across the horizon",
        );
        let index = Index::new(&words);
        assert!(
            index
                .matches(&sample("one two three four five six seven"), 0)
                .is_empty()
        );
        assert!(
            index
                .matches(&sample("blue hills roll across the horizon"), 18)
                .is_empty()
        );
        assert_eq!(
            index
                .matches(&sample("blue hills roll across the horizon"), 0)
                .len(),
            6
        );
    }
}
#[cfg(any(feature = "speech", test))]
fn legacy_index(c: &Connection, job: &str, cursor: i64) -> Result<bool> {
    // Persist the version before checkpoint 1. A positive cursor without a
    // version was written by the original ASCII-only worker.
    c.execute(
        "INSERT OR IGNORE INTO word_indexes(job,version) VALUES(?,?)",
        params![job, if cursor > 0 { 1 } else { 2 }],
    )?;
    match c.query_row("SELECT version FROM word_indexes WHERE job=?", [job], |r| {
        r.get::<_, i64>(0)
    })? {
        1 => Ok(true),
        2 => Ok(false),
        _ => anyhow::bail!("Unknown word index"),
    }
}

#[cfg(any(feature = "speech", test))]
fn nearby(mut marks: Vec<(usize, u32)>, expected: f64, tolerance: f64) -> Vec<(usize, u32)> {
    if marks
        .first()
        .is_some_and(|(pos, _)| (*pos as f64 - expected).abs() > tolerance)
    {
        marks.clear()
    }
    marks
}
#[cfg(feature = "speech")]
pub(super) fn run(j: &Job) -> Result<&'static str> {
    use super::models::{self, Model};
    use super::speech::Worker;
    use anyhow::Context;
    use pagehound_trial::text::words_for_index;
    let ebook = j.ebook.as_ref().context("No pair")?;
    let mut epub = media::Package::open(ebook)?;
    let lang = models::language(&j.book, ebook, epub.language.as_deref());
    let device = config(j.c, "processor", "auto");
    let auto = device == "auto";
    let can_gpu = device != "cpu" && models::gpu_available();
    if !can_gpu && device == "nvidia" {
        anyhow::bail!("GPU not available")
    }
    let mut retry_gpu = can_gpu && auto && !models::room();
    let mut gpu = can_gpu && !retry_gpu;
    let mut checked = Instant::now();
    let cpu = Model::cpu(lang);
    let launch = |on_gpu| Worker::new(j, if on_gpu { Model::Turbo } else { cpu }, lang);
    let mut recognizer = launch(gpu)
        .or_else(|e| {
            if gpu && auto {
                j.check()?;
                retry_gpu = models::retry_auto(&e);
                gpu = false;
                launch(false)
            } else {
                Err(e)
            }
        })
        .map_err(|e| {
            if e.is::<GpuBusy>() || e.to_string().starts_with("Model preparation") {
                e
            } else if device == "nvidia" {
                e.context("GPU initialization failed")
            } else {
                e.context("Model initialization failed")
            }
        })?;
    let legacy = legacy_index(j.c, &j.key, j.cursor)?;
    let mut backup = None;
    let mut words = vec![];
    let mut loc = vec![];
    for part in 0..epub.spine.len() {
        for (para, line) in epub.paragraphs(part)?.into_iter().enumerate() {
            let tokens = words_for_index(&line, legacy);
            ensure!(words.len() + tokens.len() < 800000, "Book too large");
            loc.extend(std::iter::repeat_n((part, para), tokens.len()));
            words.extend(tokens);
        }
    }
    let index = matching::Index::new(&words);
    let mut last = j.c.query_row(
        "SELECT coalesce(max(last_word)+1,0) FROM windows WHERE job=?",
        [&j.key],
        |r| r.get::<_, u32>(0),
    )? as usize;
    let dir = tempfile::Builder::new()
        .prefix(".stage-")
        .tempdir_in(j.store.0.join("outputs"))?;
    let tmp = dir.path().join("samples");
    let mut offset = 0.;
    let mut seq = 0;
    for (i, t) in j.book.tracks.iter().enumerate() {
        let mut start = 0.;
        while start < t.secs {
            let seconds = (t.secs - start).min(26.);
            seq += 1;
            if seq > j.cursor {
                j.check()?;
                let mut cmd = ffmpeg();
                cmd.args(["-ss", &start.to_string()]);
                let _file = input(&mut cmd, &j.book, i)?;
                cmd.args([
                    "-t",
                    &seconds.to_string(),
                    "-map",
                    "0:a:0",
                    "-ar",
                    "16000",
                    "-ac",
                    "1",
                    "-f",
                    "f32le",
                    "-fs",
                    "1900000",
                ])
                .arg(&tmp);
                j.command(&mut cmd, 60)?;
                let bytes = fs::read(&tmp)?;
                ensure!(
                    (!bytes.is_empty() || seconds < 0.1)
                        && bytes.len() as f64
                            + if start + seconds >= t.secs {
                                96000.
                            } else {
                                32000.
                            }
                            >= seconds * 64000.,
                    "Short read"
                );
                let samples = bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|v| f32::from_le_bytes(*v))
                    .collect::<Vec<_>>();
                let voice = samples.iter().filter(|n| n.abs() > 0.008).count() > 640;
                let mut marks = vec![];
                if voice {
                    if retry_gpu && checked.elapsed() >= Duration::from_secs(90) {
                        checked = Instant::now();
                        if models::room() {
                            let next = launch(true);
                            retry_gpu = next.as_ref().is_err_and(models::retry_auto);
                            if let Ok(worker) = next {
                                recognizer = worker;
                                backup = None;
                                gpu = true;
                            } else {
                                j.check()?;
                                if backup.is_some() {
                                    j.profile("CPU · Zipformer INT8 + Whisper base · en")?
                                } else {
                                    j.profile(&format!("{} · {lang}", cpu.label()))?
                                }
                            }
                        }
                    }
                    let mut transcript = recognizer.infer(j, &bytes);
                    if transcript.is_err() && gpu && device == "auto" {
                        j.check()?;
                        gpu = false;
                        recognizer = launch(false).context("Model initialization failed")?;
                        transcript = recognizer.infer(j, &bytes);
                    }
                    let expected = words.len() as f64 * (offset + start) / j.book.duration();
                    let tolerance = (words.len() as f64 * 0.18).max(180.);
                    let validated = |mut spoken: Vec<pagehound_trial::Word>| {
                        if legacy && spoken.iter().any(|w| !w.s.is_ascii()) {
                            spoken = spoken
                                .into_iter()
                                .flat_map(|w| {
                                    words_for_index(&w.s, true)
                                        .into_iter()
                                        .map(move |s| pagehound_trial::Word { s, ms: w.ms })
                                })
                                .collect()
                        }
                        nearby(index.matches(&spoken, last), expected, tolerance)
                    };
                    marks = validated(transcript.context(if gpu {
                        "GPU inference failed"
                    } else {
                        "Model inference failed"
                    })?);
                    // Preserve the same matching thresholds on lighter models. Retry
                    // unsupported English speech once, never reuse timing guesses.
                    if !gpu && cpu == Model::Zip && marks.is_empty() && seconds >= 2. {
                        if backup.is_none() {
                            backup = Some(
                                Worker::new(j, Model::Base, lang)
                                    .context("Model initialization failed")?,
                            );
                            j.profile("CPU · Zipformer INT8 + Whisper base · en")?;
                        }
                        if let Some(worker) = backup.as_mut() {
                            marks = validated(
                                worker.infer(j, &bytes).context("Model inference failed")?,
                            );
                        }
                    }
                }
                let ms = ((offset + start) * 1000.) as i64;
                let tx = rusqlite::Transaction::new_unchecked(j.c, TransactionBehavior::Immediate)?;
                j.checkpoint(
                    ((offset + start + seconds) / j.book.duration() * 100.) as i64,
                    seq,
                )?;
                tx.execute(
                    "INSERT INTO windows VALUES(?,?,?,?,?,?)",
                    params![
                        j.key,
                        seq,
                        ms,
                        voice,
                        marks.first().map(|v| v.0 as i64),
                        marks.last().map(|v| v.0 as i64)
                    ],
                )?;
                for (n, at) in marks {
                    let (part, para) = loc[n];
                    tx.execute(
                        "INSERT OR IGNORE INTO cues VALUES(?,?,?,?)",
                        params![j.key, ms + i64::from(at), part as i64, para as i64],
                    )?;
                    last = n + 1;
                }
                tx.commit()?;
            }
            start += seconds;
        }
        offset += t.secs;
    }
    quality(j.c, &j.key, offset, words.len())
}
#[cfg(any(feature = "speech", test))]
fn quality(c: &Connection, key: &str, offset: f64, word_count: usize) -> Result<&'static str> {
    let (voice, matched) = c.query_row(
        "SELECT count(*),count(first_word) FROM windows WHERE job=? AND voice",
        [key],
        |r| Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?)),
    )?;
    let (lo,hi,support)=c.query_row("SELECT coalesce(min(first_word),0),coalesce(max(last_word),0),(SELECT count(*) FROM cues WHERE job=?1) FROM windows WHERE job=?1",[key],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?)))?;
    let count = word_count as i64;
    if voice == 0
        || count < 30
        || (hi - lo) * 10 < count * 6
        || support * 10 < count * 4
        || !(0.55..=6.5).contains(&(support as f64 / offset))
    {
        return Ok("mismatch");
    }
    let mut prior = -1;
    for n in 1..4 {
        let point = (offset * 250. * n as f64) as i64;
        let radius = (offset * 100.).min(78000.) as i64;
        let hit=c.query_row("SELECT c.ms FROM cues c JOIN windows w ON w.job=c.job AND c.ms>=w.ms AND c.ms<w.ms+26000
            WHERE c.job=?1 AND c.ms>?2 AND c.ms BETWEEN ?3-?4 AND ?3+?4 AND w.first_word IS NOT NULL
            AND abs((w.first_word+w.last_word)*0.5-?5) <= ?6 ORDER BY abs(c.ms-?3) LIMIT 1",
            params![key,prior,point,radius,count*n/4,count/5],|r|r.get::<_,i64>(0)).optional()?;
        let Some(seq) = hit else {
            return Ok("mismatch");
        };
        prior = seq;
    }
    Ok(if matched * 10 >= voice * 9 {
        "ready"
    } else {
        "mismatch"
    })
}

#[test]
fn publication_requires_distributed_matches() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE windows(job TEXT,seq INTEGER,ms INTEGER,voice INTEGER,first_word INTEGER,last_word INTEGER);
    CREATE TABLE cues(job TEXT, ms INTEGER);").unwrap();
    for n in 0..4 {
        c.execute(
            "INSERT INTO windows VALUES('a',?1,?1*26000,1,?1*100,?1*100+99)",
            [n],
        )
        .unwrap();
        for at in 0..6 {
            c.execute("INSERT INTO cues VALUES('a',?)", [26000 * n + at * 260])
                .unwrap();
        }
    }
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
    for n in 0..400 {
        c.execute("INSERT INTO cues VALUES('a',?)", [260 * n])
            .unwrap();
    }
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "ready");
    c.execute("DELETE FROM cues WHERE ms BETWEEN 41000 AND 63000", [])
        .unwrap();
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
    c.execute("UPDATE windows SET first_word=NULL,last_word=NULL", [])
        .unwrap();
    assert_eq!(quality(&c, "a", 104., 400).unwrap(), "mismatch");
}

#[test]
fn resume_keeps_original_word_offsets() {
    let c = Connection::open_in_memory().unwrap();
    c.execute_batch("CREATE TABLE word_indexes(job TEXT PRIMARY KEY,version INTEGER NOT NULL);")
        .unwrap();
    assert!(legacy_index(&c, "interrupted", 19).unwrap());
    assert!(!legacy_index(&c, "new", 0).unwrap());
    assert!(!legacy_index(&c, "new", 19).unwrap());
    assert!(nearby(vec![(901, 200)], 100., 180.).is_empty());
    assert_eq!(nearby(vec![(110, 200)], 100., 180.), vec![(110, 200)]);
}
#[cfg(feature = "speech")]
#[test]
fn interrupted_mixed_script_index() {
    use pagehound_trial::text::words_for_index;
    let paragraph = "one 世界 Москва second";
    assert_eq!(words_for_index(paragraph, true), ["one", "second"]);
    assert_eq!(
        words_for_index(paragraph, false),
        ["one", "世", "界", "москва", "second"]
    );
}
